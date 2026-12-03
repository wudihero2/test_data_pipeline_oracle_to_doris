//! The search: per-segment checksums on both sides, split the segments that differ, fetch the
//! small ones row by row, compare, and fetch the differing ones again after a delay.
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use ora2doris::config::{Config, Output};

use crate::cli::Opts;
use crate::db::{BoxError, Doris, Oracle, Rows};
use crate::normalize;
use crate::sqlgen::{Grid, KeyMode, Plan};

/// segment id -> (rows, checksum)
type Agg = BTreeMap<i128, (i128, i128)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    MissingInDoris,
    ExtraInDoris,
    DuplicateInDoris,
    ValueDiff,
}

impl Kind {
    pub fn name(&self) -> &'static str {
        match self {
            Kind::MissingInDoris => "MISSING_IN_DORIS",
            Kind::ExtraInDoris => "EXTRA_IN_DORIS",
            Kind::DuplicateInDoris => "DUPLICATE_IN_DORIS",
            Kind::ValueDiff => "VALUE_DIFF",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Diff {
    pub kind: Kind,
    /// key values as text, in key column order
    pub key: Vec<String>,
    /// (column, oracle value, doris value); for VALUE_DIFF the differing columns
    pub cols: Vec<(String, Option<String>, Option<String>)>,
    /// DUPLICATE_IN_DORIS: number of Doris rows with this key
    pub copies: usize,
}

#[derive(Default, Debug, Clone)]
pub struct SampleStats {
    pub from_oracle: usize,
    pub from_doris: usize,
    /// distinct sampled keys
    pub keys: usize,
    /// keys that cannot be written as literals on both sides (e.g. NULL key part in Doris)
    pub unusable: usize,
    /// keys with the same checksum on both sides
    pub equal: usize,
    /// keys compared row by row
    pub candidates: usize,
    /// Oracle row count is the optimizer statistic (NUM_ROWS), not a count
    pub oracle_rows_estimated: bool,
}

#[derive(Default, Debug)]
pub struct Outcome {
    pub sample: Option<SampleStats>,
    pub oracle_rows: i128,
    pub doris_rows: i128,
    pub segments: usize,
    pub segments_diff: usize,
    pub levels: usize,
    pub leaf_segments: usize,
    pub rows_fetched_oracle: usize,
    pub rows_fetched_doris: usize,
    /// drilling stopped at --max-fetch-rows: these differing segments were not fetched
    pub undrilled_segments: usize,
    pub undrilled_rows_est: i128,
    pub first_pass: usize,
    pub resolved_on_recheck: usize,
    pub diffs: Vec<Diff>,
    /// the first Oracle value the loader's conversion refused (those rows were compared on
    /// the SQL canonical text)
    pub refused: Option<String>,
    pub oracle_s: f64,
    pub doris_s: f64,
    pub fetch_s: f64,
    /// Oracle full table scans this run made (each counted once however many ROWID parts)
    pub ora_full_scans: usize,
    /// hash keys: the key scan of the differing segments
    pub key_scan: Option<KeyScan>,
}

#[derive(Default, Debug, Clone)]
pub struct KeyScan {
    pub segments: usize,
    pub oracle_rows: usize,
    pub doris_rows: usize,
    /// keys whose checksum (or row count) differs: these are fetched by key
    pub keys_differ: usize,
    /// why the key scan's differing keys could not be fetched by key (segments fetched instead)
    pub fallback: Option<String>,
}

#[derive(Default)]
struct Fetched {
    o: Vec<Vec<Option<Vec<u8>>>>,
    d: Vec<Vec<Option<Vec<u8>>>>,
    /// fallback (canonical) rows
    co: Rows,
    cd: Rows,
    refused: Option<String>,
}

pub struct Engine<'a> {
    pub plan: &'a Plan,
    pub ora: &'a Oracle,
    pub doris: &'a Doris,
    pub opts: &'a Opts,
    /// ROWID ranges for parallel full scans (empty: one query)
    pub rowids: Vec<(String, String)>,
    /// ora2doris settings for the row fetch (decoding exactly as when loading)
    pub ora_cfg: Config,
    pub out: Outcome,
}

fn num(s: &Option<String>) -> Result<i128, BoxError> {
    let s = s.as_deref().unwrap_or("0").trim();
    s.parse::<i128>().map_err(|_| format!("unexpected number from the database: {s:?}").into())
}

fn add_rows(agg: &mut Agg, rows: &Rows) -> Result<(), BoxError> {
    for r in rows {
        let e = agg.entry(num(&r[0])?).or_insert((0, 0));
        e.0 += num(&r[1])?;
        e.1 += num(&r[2])?;
    }
    Ok(())
}

/// Parses ora2doris CSV (separator 0x01, '\n', "..." with \ escapes, \N = NULL).
pub fn parse_csv(data: &[u8], ncols: usize) -> Result<Vec<Vec<Option<Vec<u8>>>>, String> {
    let mut rows = Vec::new();
    let mut i = 0;
    let n = data.len();
    while i < n {
        let mut row = Vec::with_capacity(ncols);
        for c in 0..ncols {
            let last = c + 1 == ncols;
            let end_ch = if last { b'\n' } else { 1u8 };
            if i < n && data[i] == b'"' {
                let mut v = Vec::new();
                i += 1;
                loop {
                    if i >= n {
                        return Err("unterminated quoted field".into());
                    }
                    match data[i] {
                        b'\\' if i + 1 < n => {
                            v.push(data[i + 1]);
                            i += 2;
                        }
                        b'"' => {
                            i += 1;
                            break;
                        }
                        b => {
                            v.push(b);
                            i += 1;
                        }
                    }
                }
                if i < n && data[i] != end_ch {
                    return Err(format!("bad CSV after quoted field at byte {i}"));
                }
                i += 1;
                row.push(Some(v));
            } else {
                let start = i;
                while i < n && data[i] != end_ch {
                    if data[i] == b'\n' && !last {
                        return Err(format!("row with too few fields at byte {i}"));
                    }
                    i += 1;
                }
                let f = &data[start..i];
                i += 1;
                row.push(if f == b"\\N" { None } else { Some(f.to_vec()) });
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

fn show(v: Option<&[u8]>) -> Option<String> {
    v.map(|b| {
        let s = String::from_utf8_lossy(b);
        if s.chars().count() > 300 { format!("{}…({} bytes)", s.chars().take(300).collect::<String>(), b.len()) } else { s.into_owned() }
    })
}

impl Engine<'_> {
    fn say(&self, m: &str) {
        if !self.opts.quiet {
            eprintln!("{m}");
        }
    }

    /// Checksums of one grid level on both sides, in parallel.
    fn agg_level(&mut self, g: &Grid, parent: Option<(&Grid, &[i128])>) -> Result<(Agg, Agg), BoxError> {
        let plan = self.plan;
        // full scans (level 0, or any level with a hash key) are split by ROWID range; with a
        // hash key every segment goes in one statement (one scan, not one per chunk)
        let full_scan = parent.is_none() || plan.ctx.key == KeyMode::Hash;
        let id_chunks: Vec<Option<(&Grid, &[i128])>> = match parent {
            None => vec![None],
            Some((pg, ids)) if full_scan => vec![Some((pg, ids))],
            Some((pg, ids)) => ids.chunks(500).map(|c| Some((pg, c))).collect(),
        };
        if full_scan {
            self.out.ora_full_scans += 1;
        }
        let mut ora_sql = Vec::new();
        for p in &id_chunks {
            if full_scan && !self.rowids.is_empty() {
                for r in &self.rowids {
                    ora_sql.push(plan.ora_agg(g, *p, Some(r)));
                }
            } else {
                ora_sql.push(plan.ora_agg(g, *p, None));
            }
        }
        let doris_sql: Vec<String> = id_chunks.iter().map(|p| plan.doris_agg(g, *p)).collect();
        let workers = self.opts.workers;
        let (ora_res, doris_res) = std::thread::scope(|sc| {
            let o = sc.spawn(|| {
                let t = Instant::now();
                let r = self.ora.query_all(&ora_sql, workers);
                (r, t.elapsed().as_secs_f64())
            });
            let t = Instant::now();
            let d: Result<Vec<Rows>, BoxError> = doris_sql.iter().map(|s| self.doris.query(s)).collect();
            let ds = t.elapsed().as_secs_f64();
            (o.join().expect("oracle thread"), (d, ds))
        });
        self.out.oracle_s += ora_res.1;
        self.out.doris_s += doris_res.1;
        let mut oa = Agg::new();
        let mut da = Agg::new();
        for r in ora_res.0? {
            add_rows(&mut oa, &r)?;
        }
        for r in doris_res.0? {
            add_rows(&mut da, &r)?;
        }
        Ok((oa, da))
    }

    /// Segment search; returns the leaf segments to fetch, per grid.
    fn search(&mut self, g0: Grid) -> Result<Vec<(Grid, Vec<i128>)>, BoxError> {
        let f = self.opts.fanout as i128;
        let (oa, da) = self.agg_level(&g0, None)?;
        self.out.oracle_rows = oa.values().map(|v| v.0).sum();
        self.out.doris_rows = da.values().map(|v| v.0).sum();
        self.out.segments = oa.keys().chain(da.keys()).collect::<std::collections::BTreeSet<_>>().len();
        let mut leaves = Vec::new();
        let mut fetch_est: i128 = 0;
        let mut level = (g0, oa, da);
        let mut depth = 0;
        loop {
            let (g, oa, da) = &level;
            let ids: std::collections::BTreeSet<i128> = oa.keys().chain(da.keys()).copied().collect();
            let mut fetch: Vec<(i128, i128)> = Vec::new();
            let mut refine: Vec<i128> = Vec::new();
            let mut refine_rows: i128 = 0;
            // lower bound of differing rows: the count difference of each segment
            let mut min_diff: i128 = 0;
            for id in ids {
                let a = oa.get(&id).copied().unwrap_or((0, 0));
                let b = da.get(&id).copied().unwrap_or((0, 0));
                if a == b {
                    continue;
                }
                min_diff += (a.0 - b.0).abs();
                let rows = a.0.max(b.0);
                if rows as u64 <= self.opts.fetch_rows || g.w == 1 {
                    fetch.push((id, rows));
                } else {
                    refine.push(id);
                    refine_rows += rows;
                }
            }
            if depth == 0 {
                self.out.segments_diff = fetch.len() + refine.len();
            }
            self.say(&format!(
                "  level {depth}: segment width {}, {} differ -> fetch {}, split {}",
                g.w,
                fetch.len() + refine.len(),
                fetch.len(),
                refine.len()
            ));
            let budget = self.opts.max_fetch_rows as i128;
            if fetch_est + min_diff > budget {
                // more differing rows than --max-fetch-rows: report the counts, fetch nothing more
                self.out.undrilled_segments += fetch.len() + refine.len();
                self.out.undrilled_rows_est += fetch.iter().map(|x| x.1).sum::<i128>() + refine_rows;
                self.say("  too many differences to fetch row by row (--max-fetch-rows); stopping here");
                self.out.levels = depth + 1;
                return Ok(leaves);
            }
            let mut kept = Vec::new();
            for (id, rows) in fetch {
                if fetch_est + rows <= budget {
                    fetch_est += rows;
                    kept.push(id);
                } else {
                    self.out.undrilled_segments += 1;
                    self.out.undrilled_rows_est += rows;
                }
            }
            if !kept.is_empty() {
                leaves.push((g.clone(), kept));
            }
            if refine.is_empty() {
                self.out.levels = depth + 1;
                return Ok(leaves);
            }
            let child = Grid { lo: g.lo, w: (g.w / f).max(1) };
            let (coa, cda) = self.agg_level(&child, Some((g, &refine)))?;
            level = (child, coa, cda);
            depth += 1;
        }
    }

    /// Hash keys. Every level is a full scan of both tables, so drill only while the
    /// differing segments hold more than --key-scan-rows rows; then one key scan returns
    /// (key, row checksum) of every row in them, and only the keys that differ are fetched,
    /// by key (index lookups), for the row compare and the recheck.
    fn search_hash(&mut self, g0: Grid) -> Result<Option<(Grid, Vec<i128>)>, BoxError> {
        let f = self.opts.fanout as i128;
        let (oa, da) = self.agg_level(&g0, None)?;
        self.out.oracle_rows = oa.values().map(|v| v.0).sum();
        self.out.doris_rows = da.values().map(|v| v.0).sum();
        self.out.segments = oa.keys().chain(da.keys()).collect::<std::collections::BTreeSet<_>>().len();
        let (mut g, mut oa, mut da) = (g0, oa, da);
        let mut depth = 0;
        loop {
            let ids: std::collections::BTreeSet<i128> = oa.keys().chain(da.keys()).copied().collect();
            let mut differ: Vec<(i128, i128)> = Vec::new();
            let mut min_diff: i128 = 0;
            for id in ids {
                let a = oa.get(&id).copied().unwrap_or((0, 0));
                let b = da.get(&id).copied().unwrap_or((0, 0));
                if a != b || (depth == 0 && self.opts.force_key_scan) {
                    min_diff += (a.0 - b.0).abs();
                    differ.push((id, a.0.max(b.0)));
                }
            }
            if depth == 0 {
                self.out.segments_diff = differ.len();
            }
            let total: i128 = differ.iter().map(|x| x.1).sum();
            self.out.levels = depth + 1;
            let scan_budget = self.opts.key_scan_rows as i128;
            let key_scan = total <= scan_budget || g.w == 1;
            self.say(&format!(
                "  level {depth}: segment width {}, {} differ ({} rows) -> {}",
                g.w,
                differ.len(),
                total,
                if differ.is_empty() { "done" } else if key_scan { "key scan" } else { "split" }
            ));
            if differ.is_empty() {
                return Ok(None);
            }
            if min_diff > self.opts.max_fetch_rows as i128 {
                // more differing rows than --max-fetch-rows: report the counts, look no further
                self.out.undrilled_segments += differ.len();
                self.out.undrilled_rows_est += total;
                self.say("  too many differences to fetch row by row (--max-fetch-rows); stopping here");
                return Ok(None);
            }
            if key_scan {
                // at most --key-scan-rows rows (the first segment always)
                let mut kept = Vec::new();
                let mut acc: i128 = 0;
                for (id, rows) in differ {
                    if kept.is_empty() || acc + rows <= scan_budget {
                        acc += rows;
                        kept.push(id);
                    } else {
                        self.out.undrilled_segments += 1;
                        self.out.undrilled_rows_est += rows;
                    }
                }
                return Ok(Some((g, kept)));
            }
            let parent: Vec<i128> = differ.iter().map(|x| x.0).collect();
            let child = Grid { lo: g.lo, w: (g.w / f).max(1) };
            let (coa, cda) = self.agg_level(&child, Some((&g, &parent)))?;
            (g, oa, da) = (child, coa, cda);
            depth += 1;
        }
    }

    /// (key, checksum) of every row in these hash segments on both sides; returns the
    /// row-compare targets: by key when possible, else the segments themselves.
    /// The third value: rows the by-key fetch must find (Oracle, Doris).
    fn key_scan(&mut self, g: &Grid, ids: &[i128]) -> Result<(Vec<(String, String)>, bool, (usize, usize)), BoxError> {
        let plan = self.plan;
        let ora_sql: Vec<String> = if self.rowids.is_empty() {
            vec![plan.ora_key_scan(g, ids, None)]
        } else {
            self.rowids.iter().map(|r| plan.ora_key_scan(g, ids, Some(r))).collect()
        };
        let doris_sql = plan.doris_key_scan(g, ids);
        self.out.ora_full_scans += 1;
        let t = Instant::now();
        let workers = self.opts.workers;
        let (ora_res, doris_res) = std::thread::scope(|sc| {
            let o = sc.spawn(|| {
                let t = Instant::now();
                (self.ora.query_all(&ora_sql, workers), t.elapsed().as_secs_f64())
            });
            let t = Instant::now();
            let d = self.doris.query(&doris_sql);
            (o.join().expect("oracle thread"), (d, t.elapsed().as_secs_f64()))
        });
        self.out.oracle_s += ora_res.1;
        self.out.doris_s += doris_res.1;
        let ora_rows = ora_res.0?;
        let doris_rows = vec![doris_res.0?];
        let mut ks = KeyScan {
            segments: ids.len(),
            oracle_rows: ora_rows.iter().map(|r| r.len()).sum(),
            doris_rows: doris_rows[0].len(),
            ..Default::default()
        };
        let (om, dm, unkeyed) = crate::sample::key_hashes(plan, ora_rows, doris_rows);
        let mut lits = Vec::new();
        let mut unusable = 0;
        let mut expect = (0, 0);
        let keys: std::collections::BTreeSet<&crate::sample::Key> = om.keys().chain(dm.keys()).collect();
        for k in keys {
            if !crate::sample::same(om.get(k), dm.get(k)) {
                ks.keys_differ += 1;
                expect.0 += om.get(k).map_or(0, |v| v.len());
                expect.1 += dm.get(k).map_or(0, |v| v.len());
                match plan.key_lits(k) {
                    Some(l) => lits.push(l),
                    None => unusable += 1,
                }
            }
        }
        self.say(&format!(
            "  key scan of {} segment(s): {} Oracle / {} Doris rows, {} key(s) differ, {:.1} s",
            ids.len(),
            ks.oracle_rows,
            ks.doris_rows,
            ks.keys_differ,
            t.elapsed().as_secs_f64()
        ));
        // a key with a NULL part, or one no literal can express, cannot be fetched by key:
        // fetch the segments instead (full scans, but correct)
        ks.fallback = if unkeyed > 0 {
            Some(format!("{unkeyed} row(s) with a NULL key part"))
        } else if unusable > 0 {
            Some(format!("{unusable} key(s) not expressible as literals"))
        } else {
            None
        };
        let res = if ks.fallback.is_some() {
            (self.segment_targets(g, ids), true, expect)
        } else {
            (lits.chunks(500).map(|c| plan.key_filters(c, true)).collect(), false, expect)
        };
        self.out.key_scan = Some(ks);
        Ok(res)
    }

    fn segment_targets(&self, g: &Grid, ids: &[i128]) -> Vec<(String, String)> {
        ids.chunks(1000).map(|c| (self.plan.ora_rows_filter(g, c), self.plan.doris_rows_filter(g, c))).collect()
    }

    fn fetch_oracle(&self, filter: &str, ncols: usize) -> Result<Vec<Vec<Option<Vec<u8>>>>, BoxError> {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let mut cfg = self.ora_cfg.clone();
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let prefix = std::env::temp_dir().join(format!("oradq_{}_{n}", std::process::id()));
        let prefix = prefix.to_string_lossy().into_owned();
        cfg.output = Output::Csv(prefix.clone());
        cfg.filter = Some(filter.to_string());
        cfg.split = false;
        cfg.quiet = true;
        cfg.workers = 1;
        cfg.pick = Some(self.plan.pairs.iter().map(|p| p.ora.name.clone()).collect());
        let path = format!("{prefix}.0.csv");
        let res = ora2doris::run::run(&cfg);
        let data = std::fs::read(&path);
        let _ = std::fs::remove_file(&path);
        res.map_err(|e| format!("Oracle row fetch: {e}"))?;
        Ok(parse_csv(&data?, ncols)?)
    }

    /// Fetches rows on both sides, one (Oracle filter, Doris filter) pair at a time. Rows are
    /// read through ora2doris (exactly the text that was loaded); where it refuses a value (one
    /// the load would have rejected), that part is compared on the SQL canonical text instead
    /// (per-column MD5 on both sides).
    /// `full_scan`: the Oracle filters cannot use an index (hash segments); counted.
    fn fetch(&mut self, targets: &[(String, String)], full_scan: bool) -> Result<Fetched, BoxError> {
        let t = Instant::now();
        if full_scan {
            self.out.ora_full_scans += targets.len();
        }
        let ncols = self.plan.pairs.len();
        let mut f = Fetched::default();
        for (of, df) in targets {
            let (or, dr) = std::thread::scope(|sc| {
                let h = sc.spawn(|| self.fetch_oracle(of, ncols));
                let dr = self.doris.query_raw(&self.plan.doris_rows(df));
                (h.join().expect("fetch thread"), dr)
            });
            match or {
                Ok(o) => {
                    f.o.extend(o);
                    f.d.extend(dr?);
                }
                Err(e) => {
                    if f.refused.is_none() {
                        f.refused = Some(e.to_string());
                    }
                    f.co.extend(self.ora.query(&self.plan.ora_canon_rows(of), &[])?);
                    f.cd.extend(self.doris.query(&self.plan.doris_canon_rows(df))?);
                }
            }
        }
        self.out.fetch_s += t.elapsed().as_secs_f64();
        Ok(f)
    }

    /// Fallback compare: rows are [md5s, text] per column; keys match on their MD5s.
    fn compare_canon(&self, o: &Rows, d: &Rows) -> Vec<Diff> {
        let pairs = &self.plan.pairs;
        let nk = pairs.iter().filter(|p| p.is_pk).count();
        let key = |r: &Vec<Option<String>>| -> String { (0..nk).map(|i| r[2 * i].clone().unwrap_or_default().to_ascii_uppercase()).collect::<Vec<_>>().join("|") };
        // canonical field 'N' = NULL, 'V...' = value
        let text = |v: &Option<String>| -> Option<String> { v.as_deref().and_then(|s| s.strip_prefix('V')).map(|s| s.to_string()) };
        let key_vals = |r: &Vec<Option<String>>| -> Vec<String> { (0..nk).map(|i| text(&r[2 * i + 1]).unwrap_or_else(|| "NULL".into())).collect() };
        let mut dm: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in d.iter().enumerate() {
            dm.entry(key(r)).or_default().push(i);
        }
        let mut seen = std::collections::HashSet::new();
        let mut diffs = Vec::new();
        for r in o {
            let k = key(r);
            if !seen.insert(k.clone()) {
                continue;
            }
            match dm.get(&k) {
                None => diffs.push(Diff { kind: Kind::MissingInDoris, key: key_vals(r), cols: Vec::new(), copies: 0 }),
                Some(idx) => {
                    if idx.len() > 1 {
                        diffs.push(Diff { kind: Kind::DuplicateInDoris, key: key_vals(r), cols: Vec::new(), copies: idx.len() });
                    }
                    let dr = &d[idx[0]];
                    let cols: Vec<_> = (nk..pairs.len())
                        .filter(|&i| r[2 * i].as_deref().map(str::to_ascii_uppercase) != dr[2 * i].as_deref().map(str::to_ascii_uppercase))
                        .map(|i| (pairs[i].ora.name.clone(), text(&r[2 * i + 1]), text(&dr[2 * i + 1])))
                        .collect();
                    if !cols.is_empty() {
                        diffs.push(Diff { kind: Kind::ValueDiff, key: key_vals(r), cols, copies: 0 });
                    }
                }
            }
        }
        for (k, idx) in &dm {
            if !seen.contains(k) {
                diffs.push(Diff { kind: Kind::ExtraInDoris, key: key_vals(&d[idx[0]]), cols: Vec::new(), copies: idx.len() });
            }
        }
        diffs
    }

    fn compare_all(&mut self, f: &Fetched) -> Vec<Diff> {
        let mut diffs = self.compare(&f.o, &f.d);
        diffs.extend(self.compare_canon(&f.co, &f.cd));
        diffs.sort_by(|a, b| (a.kind, &a.key).cmp(&(b.kind, &b.key)));
        diffs
    }

    fn compare(&self, o: &[Vec<Option<Vec<u8>>>], d: &[Vec<Option<Vec<u8>>>]) -> Vec<Diff> {
        let pairs = &self.plan.pairs;
        let nk = pairs.iter().filter(|p| p.is_pk).count();
        let key = |r: &Vec<Option<Vec<u8>>>| -> Vec<u8> {
            let mut k = Vec::new();
            for (i, p) in pairs.iter().enumerate().take(nk) {
                if i > 0 {
                    k.push(0x1f);
                }
                k.extend(normalize::key_text(p.canon, r[i].as_deref()));
            }
            k
        };
        let key_vals = |r: &Vec<Option<Vec<u8>>>| -> Vec<String> {
            (0..nk).map(|i| show(r[i].as_deref()).unwrap_or_else(|| "NULL".into())).collect()
        };
        let mut dm: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
        for (i, r) in d.iter().enumerate() {
            dm.entry(key(r)).or_default().push(i);
        }
        let mut seen: HashMap<Vec<u8>, ()> = HashMap::new();
        let mut diffs = Vec::new();
        for r in o {
            let k = key(r);
            if seen.insert(k.clone(), ()).is_some() {
                continue;
            }
            match dm.get(&k) {
                None => diffs.push(Diff { kind: Kind::MissingInDoris, key: key_vals(r), cols: Vec::new(), copies: 0 }),
                Some(idx) => {
                    if idx.len() > 1 {
                        diffs.push(Diff { kind: Kind::DuplicateInDoris, key: key_vals(r), cols: Vec::new(), copies: idx.len() });
                    }
                    let dr = &d[idx[0]];
                    let mut cols = Vec::new();
                    for (i, p) in pairs.iter().enumerate().skip(nk) {
                        let a = normalize::norm(p.canon, r[i].as_deref());
                        let b = normalize::norm(p.canon, dr[i].as_deref());
                        if !normalize::equal(&a, &b, self.opts.float_tol) {
                            cols.push((p.ora.name.clone(), show(r[i].as_deref()), show(dr[i].as_deref())));
                        }
                    }
                    if !cols.is_empty() {
                        diffs.push(Diff { kind: Kind::ValueDiff, key: key_vals(r), cols, copies: 0 });
                    }
                }
            }
        }
        for (k, idx) in &dm {
            if !seen.contains_key(k) {
                let r = &d[idx[0]];
                diffs.push(Diff { kind: Kind::ExtraInDoris, key: key_vals(r), cols: Vec::new(), copies: idx.len() });
            }
        }
        diffs
    }

    pub fn run(&mut self, g0: Grid) -> Result<(), BoxError> {
        if self.plan.ctx.key == KeyMode::Hash {
            let Some((g, ids)) = self.search_hash(g0)? else { return Ok(()) };
            self.out.leaf_segments = ids.len();
            let (targets, full_scan, expect) = self.key_scan(&g, &ids)?;
            if full_scan || self.compare_rows_expect(&targets, false, Some(expect))? {
                return if full_scan { self.compare_rows(&targets, true) } else { Ok(()) };
            }
            // a key the scan saw was not found again by key: its value does not survive the
            // trip to a literal and back (a BC date, broken multibyte text, a character Oracle
            // converts differently from the loader). Fetch the segments instead.
            let (o, d) = (self.out.rows_fetched_oracle, self.out.rows_fetched_doris);
            let why = format!("by-key fetch found {o} of {} Oracle / {d} of {} Doris rows", expect.0, expect.1);
            self.say(&format!("  {why}: fetching the segments instead"));
            if let Some(ks) = self.out.key_scan.as_mut() {
                ks.fallback = Some(why);
            }
            let targets = self.segment_targets(&g, &ids);
            return self.compare_rows(&targets, true);
        }
        let leaves = self.search(g0)?;
        self.out.leaf_segments = leaves.iter().map(|l| l.1.len()).sum();
        let mut targets = Vec::new();
        for (g, ids) in &leaves {
            for chunk in ids.chunks(1000) {
                targets.push((self.plan.ora_rows_filter(g, chunk), self.plan.doris_rows_filter(g, chunk)));
            }
        }
        self.compare_rows(&targets, false)
    }

    /// Fetches the targets on both sides, compares row by row, and after --recheck-delay
    /// fetches them again: only differences seen both times are kept.
    pub fn compare_rows(&mut self, targets: &[(String, String)], full_scan: bool) -> Result<(), BoxError> {
        self.compare_rows_expect(targets, full_scan, None).map(|_| ())
    }

    /// As compare_rows; with `expect`, returns false (and compares nothing) when the first fetch
    /// finds fewer rows than that on either side.
    fn compare_rows_expect(&mut self, targets: &[(String, String)], full_scan: bool, expect: Option<(usize, usize)>) -> Result<bool, BoxError> {
        if targets.is_empty() {
            return Ok(true);
        }
        let leaves = targets;
        let f = self.fetch(leaves, full_scan)?;
        self.out.rows_fetched_oracle = f.o.len() + f.co.len();
        self.out.rows_fetched_doris = f.d.len() + f.cd.len();
        self.out.refused = f.refused.clone();
        if let Some((eo, ed)) = expect {
            if self.out.rows_fetched_oracle < eo || self.out.rows_fetched_doris < ed {
                return Ok(false);
            }
        }
        let first = self.compare_all(&f);
        self.out.first_pass = first.len();
        self.say(&format!("  fetched {} Oracle / {} Doris rows: {} differences", self.out.rows_fetched_oracle, self.out.rows_fetched_doris, first.len()));
        if first.is_empty() || self.opts.recheck_delay == 0 {
            self.out.diffs = first;
            return Ok(true);
        }
        // rows changed in Oracle after the scan and not yet loaded show up as differences:
        // look again later, keep only what is still different
        self.say(&format!("  rechecking in {} s", self.opts.recheck_delay));
        std::thread::sleep(Duration::from_secs(self.opts.recheck_delay));
        let f2 = self.fetch(leaves, full_scan)?;
        let second = self.compare_all(&f2);
        let firsts: std::collections::HashSet<(Kind, Vec<String>)> = first.iter().map(|x| (x.kind, x.key.clone())).collect();
        let persistent: Vec<Diff> = second.into_iter().filter(|x| firsts.contains(&(x.kind, x.key.clone()))).collect();
        self.out.resolved_on_recheck = first.len() - persistent.len().min(first.len());
        self.out.diffs = persistent;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv() {
        let data = b"1\x01a\x01\\N\n2\x01\"x\\\"y\x01z\\\\\"\x01\"\\\\N\"\n";
        let r = parse_csv(data, 3).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], vec![Some(b"1".to_vec()), Some(b"a".to_vec()), None]);
        assert_eq!(r[1], vec![Some(b"2".to_vec()), Some(b"x\"y\x01z\\".to_vec()), Some(b"\\N".to_vec())]);
    }
}
