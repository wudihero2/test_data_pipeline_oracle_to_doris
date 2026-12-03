//! Sample mode: instead of checksumming every row, take N random keys from Oracle and N from
//! Doris, look every sampled key up on both sides (index lookups by key), and compare the
//! row checksums of just those rows. Keys that differ go to the exact row compare.
//!
//! Oracle -> Doris finds rows missing in Doris; Doris -> Oracle finds extra rows in Doris;
//! both find wrong values and duplicates.
use std::collections::BTreeMap;
use std::time::Instant;

use crate::cli::SampleFrom;
use crate::compare::{Engine, SampleStats};
use crate::db::{BoxError, Rows};
use crate::normalize;
use crate::schema::Canon;

/// One key: normalized value text per key column (normalize::key_text).
pub type Key = Vec<Vec<u8>>;

/// key -> row checksums seen for it (more than one: duplicate key)
pub type KeyHashes = BTreeMap<Key, Vec<String>>;

/// Rows [key exports.., checksum] of both sides (from ora_lookup / doris_lookup) as key ->
/// checksums. Also returns how many rows had a key that cannot be matched (a NULL part).
pub fn key_hashes(plan: &crate::sqlgen::Plan, ora: Vec<Rows>, doris: Vec<Rows>) -> (KeyHashes, KeyHashes, usize) {
    let canons = plan.key_canons();
    let hex = plan.key_hex();
    let nk = canons.len();
    let mut unkeyed = 0;
    let mut om = KeyHashes::new();
    let mut dm = KeyHashes::new();
    for (rows, m, h) in [(ora, &mut om, Some(&hex[..])), (doris, &mut dm, None)] {
        for r in rows.into_iter().flatten() {
            match row_key(&r, &canons, h) {
                Some(k) => m.entry(k).or_default().push(r[nk].clone().unwrap_or_default()),
                None => unkeyed += 1,
            }
        }
    }
    (om, dm, unkeyed)
}

/// Same row on both sides: one row each, same checksum (or gone from both).
pub fn same(o: Option<&Vec<String>>, d: Option<&Vec<String>>) -> bool {
    match (o, d) {
        (None, None) => true,
        (Some(a), Some(b)) => a.len() == 1 && b.len() == 1 && a[0].trim() == b[0].trim(),
        _ => false,
    }
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// Key of a row whose first columns are the key exports (Oracle: hex text) or values (Doris).
fn row_key(r: &[Option<String>], canons: &[Canon], hex: Option<&[bool]>) -> Option<Key> {
    let mut k = Vec::with_capacity(canons.len());
    for (i, c) in canons.iter().enumerate() {
        let v = r[i].as_deref()?; // a NULL key part matches nothing
        let bytes = match hex {
            Some(h) if h[i] => unhex(v)?,
            _ => v.as_bytes().to_vec(),
        };
        k.push(normalize::key_text(*c, Some(&bytes)));
    }
    Some(k)
}

/// Deterministic shuffle (xorshift) so a seed reproduces the same sample.
fn shuffle<T>(v: &mut [T], seed: u64) {
    let mut x = seed | 1;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

fn first_num(rows: &Rows) -> Option<f64> {
    rows.first().and_then(|r| r[0].as_deref()).and_then(|s| s.trim().parse().ok())
}

pub fn run(eng: &mut Engine, n: usize, from: SampleFrom, block: bool, seed: u64) -> Result<(), BoxError> {
    let plan = eng.plan;
    let say = |m: &str| {
        if !eng.opts.quiet {
            eprintln!("{m}");
        }
    };
    let canons = plan.key_canons();
    let hex = plan.key_hex();
    let mut st = SampleStats::default();
    let t0 = Instant::now();

    // 1. how many rows: statistics first (no scan), COUNT(*) when there are none or a filter
    let (owner, table) = crate::db::split_oracle(&plan.ctx.ora_table);
    let ora_est = if plan.ctx.ora_where.is_none() {
        first_num(&eng.ora.query(
            "SELECT TO_CHAR(num_rows) FROM all_tables WHERE owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND table_name = :2",
            &[&owner, &table],
        )?)
        .filter(|v| *v > 0.0)
    } else {
        None
    };
    let ora_est = match ora_est {
        Some(v) => v,
        None => {
            let w = plan.ctx.ora_where.as_ref().map(|w| format!(" WHERE {w}")).unwrap_or_default();
            first_num(&eng.ora.query(&format!("SELECT TO_CHAR(COUNT(*)) FROM {} t{w}", plan.ctx.ora_table), &[])?).unwrap_or(0.0)
        }
    };
    let w = plan.ctx.doris_where.as_ref().map(|w| format!(" WHERE {w}")).unwrap_or_default();
    let doris_cnt = first_num(&eng.doris.query(&format!("SELECT COUNT(*) FROM {} t{w}", plan.ctx.doris_table))?).unwrap_or(0.0);
    eng.out.oracle_rows = ora_est as i128;
    eng.out.doris_rows = doris_cnt as i128;
    st.oracle_rows_estimated = plan.ctx.ora_where.is_none();

    // 2. random keys from each side (30% extra, then cut to n)
    let mut keys: BTreeMap<Key, u8> = BTreeMap::new();
    if matches!(from, SampleFrom::Both | SampleFrom::Oracle) && ora_est > 0.0 {
        let pct = n as f64 * 1.3 / ora_est * 100.0;
        let pct = if pct >= 100.0 { None } else { Some(pct.max(0.000001)) };
        let mut rows = eng.ora.query(&plan.ora_sample(pct, block, seed), &[])?;
        // block samples vary (and statistics can be stale): short by >10%, draw once more at
        // the observed yield
        if let Some(p) = pct {
            if rows.len() < n * 9 / 10 {
                let p2 = p * (n as f64 * 1.3) / (rows.len().max(1) as f64);
                let p2 = if p2 >= 100.0 { None } else { Some(p2) };
                rows = eng.ora.query(&plan.ora_sample(p2, block, seed.wrapping_add(1)), &[])?;
            }
        }
        shuffle(&mut rows, seed);
        for r in rows.iter().take(n) {
            if let Some(k) = row_key(r, &canons, Some(&hex)) {
                *keys.entry(k).or_default() |= 1;
                st.from_oracle += 1;
            }
        }
    }
    if matches!(from, SampleFrom::Both | SampleFrom::Doris) && doris_cnt > 0.0 {
        let frac = n as f64 * 1.3 / doris_cnt;
        let frac = if frac >= 1.0 { None } else { Some(frac) };
        let mut rows = eng.doris.query(&plan.doris_sample(frac, (n as f64 * 1.3) as usize + 10))?;
        shuffle(&mut rows, seed ^ 0x9e37_79b9);
        for r in rows.iter().take(n) {
            if let Some(k) = row_key(r, &canons, None) {
                *keys.entry(k).or_default() |= 2;
                st.from_doris += 1;
            }
        }
    }
    st.keys = keys.len();
    say(&format!(
        "  sampled {} keys from Oracle (~{} rows), {} from Doris ({} rows): {} distinct, {:.1} s",
        st.from_oracle,
        ora_est as u64,
        st.from_doris,
        doris_cnt as u64,
        st.keys,
        t0.elapsed().as_secs_f64()
    ));

    // 3. look every key up on both sides; compare checksums
    let mut lits = Vec::new();
    let mut usable: Vec<&Key> = Vec::new();
    for k in keys.keys() {
        match plan.key_lits(k) {
            Some(l) => {
                lits.push(l);
                usable.push(k);
            }
            None => st.unusable += 1,
        }
    }
    // Oracle: one bound statement for every batch (one cursor in the shared pool, no hard
    // parse per batch); keys that cannot be bound go in literal statements. At most 1000
    // values per IN list either way. Doris turns an IN list into short-key index ranges only
    // up to max_pushdown_conditions_per_column (default 1024) values.
    let bound_sql = plan.ora_lookup_bound();
    let mut bind_sets: Vec<Vec<String>> = Vec::new();
    let mut literal_keys = Vec::new();
    {
        let mut cur: Vec<String> = Vec::new();
        let mut last: Vec<String> = Vec::new();
        let mut n_in = 0;
        for (k, l) in usable.iter().zip(&lits) {
            match (&bound_sql, plan.ora_bind_values(k)) {
                (Some(_), Some(v)) => {
                    cur.extend(v.iter().cloned());
                    last = v;
                    n_in += 1;
                    if n_in == crate::sqlgen::Plan::ORA_BATCH {
                        bind_sets.push(std::mem::take(&mut cur));
                        n_in = 0;
                    }
                }
                _ => literal_keys.push(l.clone()),
            }
        }
        if n_in > 0 {
            for _ in n_in..crate::sqlgen::Plan::ORA_BATCH {
                cur.extend(last.iter().cloned());
            }
            bind_sets.push(cur);
        }
    }
    let ora_sql: Vec<String> = literal_keys.chunks(500).map(|c| plan.ora_lookup(&plan.key_filters(c, false).0)).collect();
    let doris_sql: Vec<String> = lits.chunks(1000).map(|c| plan.doris_lookup(&plan.key_filters(c, false).1)).collect();
    if eng.opts.show_plans {
        let show = |title: &str, lines: Result<Vec<String>, BoxError>| {
            println!("  plan: {title}");
            match lines {
                Ok(l) => l.iter().filter(|x| !x.trim().is_empty()).for_each(|x| println!("  | {x}")),
                Err(e) => println!("  | (no plan: {})", e.to_string().lines().next().unwrap_or("")),
            }
        };
        let block = eng.opts.sample_block;
        show("Oracle sample", eng.ora.explain(&plan.ora_sample(Some(1.0), block, seed)));
        match (&bound_sql, ora_sql.first()) {
            (Some(q), _) if !bind_sets.is_empty() => show(&format!("Oracle lookup ({} keys per query, bind variables)", crate::sqlgen::Plan::ORA_BATCH), eng.ora.explain(q)),
            (_, Some(q)) => show(&format!("Oracle lookup ({} keys per query, literals)", literal_keys.len().min(500)), eng.ora.explain(q)),
            _ => {}
        }
        let http = eng.opts.doris_http.clone().unwrap_or_else(|| format!("http://{}:8030", eng.opts.doris_host));
        show("Doris sample", eng.doris.explain(&plan.doris_sample(Some(0.01), 10), None));
        if let Some(q) = doris_sql.first() {
            show(
                &format!("Doris lookup ({} keys per query)", lits.len().min(1000)),
                eng.doris.explain(q, Some((&http, &eng.opts.doris_user, &eng.opts.doris_password))),
            );
        }
    }
    let t1 = Instant::now();
    let workers = eng.opts.workers;
    let (ora_res, doris_res) = std::thread::scope(|sc| {
        let o = sc.spawn(|| {
            let t = Instant::now();
            let r = (|| -> Result<Vec<Rows>, BoxError> {
                let mut rows = match &bound_sql {
                    Some(q) if !bind_sets.is_empty() => eng.ora.query_bound(q, &bind_sets, workers)?,
                    _ => Vec::new(),
                };
                rows.extend(eng.ora.query_all(&ora_sql, workers)?);
                Ok(rows)
            })();
            (r, t.elapsed().as_secs_f64())
        });
        let t = Instant::now();
        let d = eng.doris.query_all(&doris_sql, workers.max(4));
        (o.join().expect("oracle thread"), (d, t.elapsed().as_secs_f64()))
    });
    eng.out.oracle_s += ora_res.1;
    eng.out.doris_s += doris_res.1;
    let (om, dm, _) = key_hashes(plan, ora_res.0?, doris_res.0?);
    let mut cand: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    let mut lost = 0;
    for (k, l) in usable.iter().zip(&lits) {
        // drawn from a side but not found there again by key: the value does not survive the
        // trip to a literal and back (a BC date, broken multibyte text, ...), or the row was
        // deleted meanwhile. Not verified: counted as unusable, never as equal.
        let from = keys.get(*k).copied().unwrap_or(0);
        if (from & 1 != 0 && !om.contains_key(*k)) || (from & 2 != 0 && !dm.contains_key(*k)) {
            lost += 1;
            continue;
        }
        if !same(om.get(*k), dm.get(*k)) {
            cand.push(l.clone());
        }
    }
    st.unusable += lost;
    st.equal = usable.len() - cand.len() - lost;
    st.candidates = cand.len();
    say(&format!(
        "  looked up {} keys on both sides in {:.1} s ({} bound Oracle statements, {} with literals): {} equal, {} to compare row by row, {} not found again on their own side",
        usable.len(),
        t1.elapsed().as_secs_f64(),
        bind_sets.len(),
        ora_sql.len(),
        st.equal,
        cand.len(),
        lost
    ));
    eng.out.sample = Some(st);

    // 4. exact row compare (and recheck) of the keys that differ
    let targets: Vec<(String, String)> = cand.chunks(500).map(|c| plan.key_filters(c, true)).collect();
    eng.compare_rows(&targets, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex() {
        assert_eq!(unhex("E4B8AD41").unwrap(), "中A".as_bytes());
        assert!(unhex("E4B").is_none());
    }
}
