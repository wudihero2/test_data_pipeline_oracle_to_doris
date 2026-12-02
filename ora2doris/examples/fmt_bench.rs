//! Format-stage microbenchmark (no Oracle): the values of a real ora2doris CSV file are turned
//! back into Oracle wire format (NUMBER internal bytes, text bytes in fetch-buffer slots), then
//! formatted; text with the old two-pass check and with the one-pass SIMD check. Prints ns/value and GB/s.
//!
//! usage: cargo run --release --example fmt_bench -- target/cmp/wide8.0.csv [rounds]
use std::time::Instant;

use ora2doris::convert::{self, OnInvalid, TextCodec};
use ora2doris::simd;

/// decimal text -> Oracle NUMBER internal bytes
fn encode_number(t: &str) -> Vec<u8> {
    let neg = t.starts_with('-');
    let t = t.trim_start_matches('-');
    let (ip, fp) = t.split_once('.').unwrap_or((t, ""));
    let ip = ip.trim_start_matches('0');
    if ip.is_empty() && fp.trim_end_matches('0').is_empty() {
        return vec![0x80];
    }
    // pad to whole base-100 pairs on both sides of the point
    let ip = if ip.len() % 2 == 1 { format!("0{ip}") } else { ip.to_string() };
    let fp = if fp.len() % 2 == 1 { format!("{fp}0") } else { fp.to_string() };
    let all: Vec<u8> = format!("{ip}{fp}").as_bytes().chunks(2).map(|c| (c[0] - b'0') * 10 + c[1] - b'0').collect();
    let mut exp = ip.len() as i32 / 2 - 1;
    let mut d: &[u8] = &all;
    while d.first() == Some(&0) {
        d = &d[1..];
        exp -= 1;
    }
    while d.last() == Some(&0) {
        d = &d[..d.len() - 1];
    }
    let mut b = Vec::new();
    if neg {
        b.push((62 - exp) as u8);
        b.extend(d.iter().map(|&x| 101 - x));
        if d.len() < 20 {
            b.push(102);
        }
    } else {
        b.push((exp + 193) as u8);
        b.extend(d.iter().map(|&x| x + 1));
    }
    b
}

/// One column laid out like an OCI fetch buffer: fixed-width slots + lengths + slack.
struct Col {
    width: usize,
    data: Vec<u8>,
    len: Vec<u16>,
}

fn column(vals: &[&[u8]], width: usize) -> Col {
    let mut data = vec![0u8; vals.len() * width + simd::PAD];
    let mut len = Vec::with_capacity(vals.len());
    for (i, v) in vals.iter().enumerate() {
        data[i * width..i * width + v.len()].copy_from_slice(v);
        len.push(v.len() as u16);
    }
    Col { width, data, len }
}

fn time<F: FnMut(&mut Vec<u8>)>(rounds: usize, mut f: F) -> (f64, usize) {
    let mut out = Vec::with_capacity(64 << 20);
    let mut best = f64::MAX;
    for _ in 0..rounds {
        out.clear();
        let t = Instant::now();
        f(&mut out);
        best = best.min(t.elapsed().as_secs_f64());
    }
    (best, out.len())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).map(String::as_str).unwrap_or("target/cmp/wide8.0.csv");
    let rounds: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(7);
    let csv = std::fs::read(path).expect("read csv");
    let rows: Vec<Vec<&[u8]>> = csv.split(|&b| b == b'\n').filter(|l| !l.is_empty()).map(|l| l.split(|&b| b == 1).collect()).collect();
    let ncol = rows[0].len();
    // bench_wide layout: 13 NUMBER columns, then 12 text columns
    let (num_cols, text_cols) = (0..13usize, 13..25usize.min(ncol));

    let nums: Vec<Col> = num_cols
        .clone()
        .map(|c| {
            let enc: Vec<Vec<u8>> = rows.iter().map(|r| encode_number(std::str::from_utf8(r[c]).unwrap())).collect();
            column(&enc.iter().map(Vec::as_slice).collect::<Vec<_>>(), 22)
        })
        .collect();
    let texts: Vec<Col> = text_cols
        .clone()
        .map(|c| {
            let w = rows.iter().map(|r| r[c].len()).max().unwrap_or(1).max(1);
            column(&rows.iter().map(|r| r[c]).collect::<Vec<_>>(), w)
        })
        .collect();
    let n = rows.len();
    let nv = n * nums.len();
    let tv = n * texts.len();
    println!("{path}: {n} rows; {nv} NUMBER values, {tv} text values; best of {rounds}");

    // correctness first: both paths give the same bytes
    let run_num = |out: &mut Vec<u8>| {
        for c in &nums {
            for r in 0..n {
                let off = r * c.width;
                let len = c.len[r] as usize;
                convert::write_number(out, &c.data[off..off + len]).unwrap();
                out.push(1);
            }
        }
    };
    let (s0, n0) = (1u8, b'\n');
    let k: simd::Needles = [s0, n0, s0, s0];
    let run_text_old = |out: &mut Vec<u8>| {
        for c in &texts {
            for r in 0..n {
                let v = &c.data[r * c.width..r * c.width + c.len[r] as usize];
                let start = out.len();
                convert::write_text(out, v, TextCodec::Utf8, OnInvalid::Error).unwrap();
                assert!(memchr::memchr2(s0, n0, &out[start..]).is_none());
                out.push(1);
            }
        }
    };
    let run_text_new = |out: &mut Vec<u8>| {
        for c in &texts {
            for r in 0..n {
                let off = r * c.width;
                let len = c.len[r] as usize;
                if simd::clean(&c.data[off..], len, k) {
                    out.extend_from_slice(&c.data[off..off + len]);
                } else {
                    let start = out.len();
                    convert::write_text(out, &c.data[off..off + len], TextCodec::Utf8, OnInvalid::Error).unwrap();
                    assert!(memchr::memchr2(s0, n0, &out[start..]).is_none());
                }
                out.push(1);
            }
        }
    };
    let (mut a, mut b) = (Vec::new(), Vec::new());
        // the CSV text is exactly what NUMBER formatting must reproduce
    for (ci, c) in num_cols.clone().enumerate() {
        let mut o = Vec::new();
        convert::write_number(&mut o, &nums[ci].data[..nums[ci].len[0] as usize]).unwrap();
        assert_eq!(o, rows[0][c], "column {c}");
    }
    a.clear();
    b.clear();
    run_text_old(&mut a);
    run_text_new(&mut b);
    assert_eq!(a, b, "text output differs");

    let report = |name: &str, (s, bytes): (f64, usize), values: usize| {
        println!("{name:<28}{:>8.2} ns/value{:>8.2} GB/s out{:>9.1} ms", s * 1e9 / values as f64, bytes as f64 / s / 1e9, s * 1e3);
        s
    };
    // NUMBER stays scalar: three SIMD variants were no faster (results/fmt_bench.log)
    report("NUMBER scalar LUT", time(rounds, |o| run_num(o)), nv);
    let a = report("text is_ascii+memchr2 (before)", time(rounds, run_text_old), tv);
    let b = report("text one SIMD pass (after)", time(rounds, run_text_new), tv);
    println!("  -> {:+.0}%", (b / a - 1.0) * 100.0);
}
