"""Oracle -> Doris stream load benchmark (python-oracledb thin / thick, rows / Arrow).

Stages run sequentially (no overlap) so each one can be timed on its own:
  oracle_read : execute + fetch (network + decode into Python objects or Arrow arrays)
  transform   : rows / Arrow batches -> CSV bytes
  compress    : gzip level 1
  stream_load : HTTP PUT to Doris BE until it returns Success

With WORKERS > 1 the id range is split evenly; each thread has its own Oracle connection,
HTTP session and stream loads. Stage times are summed over threads, total_s is wall clock.
"""
import argparse
import concurrent.futures
import multiprocessing as mp
import queue
import threading
import gzip
import io
import json
import os
import time
import uuid

import oracledb
import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.csv as pa_csv
import requests

ORACLE_USER = os.environ.get("ORACLE_USER", "app")
ORACLE_PASSWORD = os.environ.get("ORACLE_PASSWORD", "app")
ORACLE_DSN = os.environ.get("ORACLE_DSN", "oracle:1521/FREEPDB1")
DORIS_LOAD_URL = os.environ.get("DORIS_LOAD_URL", "http://doris-be:8040/api/bench/bench_wide/_stream_load")
ARRAY_SIZE = int(os.environ.get("ARRAY_SIZE", "10000"))
LOAD_BATCH_ROWS = int(os.environ.get("LOAD_BATCH_ROWS", "100000"))
GZIP_LEVEL = int(os.environ.get("GZIP_LEVEL", "1"))
WORKERS = int(os.environ.get("WORKERS", "1"))
QUERY = "SELECT * FROM bench_wide WHERE id BETWEEN :lo AND :hi"

SEP = "\x01"
NULL = "\\N"
CSV_OPTIONS = pa_csv.WriteOptions(include_header=False, delimiter=SEP, quoting_style="none")


class Timer:
    def __init__(self):
        self.connect = self.read = self.transform = self.compress = self.load = 0.0
        self.rows_read = self.rows_loaded = self.loads = 0
        self.csv_bytes = self.gz_bytes = 0


def stream_load(session, body, label):
    resp = session.put(
        DORIS_LOAD_URL,
        data=body,
        headers={
            "label": label,
            "format": "csv",
            "compress_type": "gz",
            "column_separator": "\\x01",
            "line_delimiter": "\\n",
        },
        auth=("root", ""),
    )
    result = resp.json()
    if result.get("Status") != "Success":
        raise RuntimeError(f"stream load failed: {result}")
    return result["NumberLoadedRows"]


def compress_and_load(t, session, csv_body, run_id):
    t0 = time.perf_counter()
    gz_body = gzip.compress(csv_body, compresslevel=GZIP_LEVEL, mtime=0)
    t1 = time.perf_counter()
    t.rows_loaded += stream_load(session, gz_body, f"{run_id}_{t.loads}")
    t2 = time.perf_counter()
    t.compress += t1 - t0
    t.load += t2 - t1
    t.csv_bytes += len(csv_body)
    t.gz_bytes += len(gz_body)
    t.loads += 1


def run_rows(conn, t, session, run_id, lo, hi):
    cursor = conn.cursor()
    cursor.arraysize = ARRAY_SIZE
    cursor.prefetchrows = ARRAY_SIZE
    pending = []

    def flush():
        t0 = time.perf_counter()
        body = ("\n".join(pending) + "\n").encode()
        t.transform += time.perf_counter() - t0
        compress_and_load(t, session, body, run_id)
        pending.clear()

    t0 = time.perf_counter()
    cursor.execute(QUERY, lo=lo, hi=hi)
    t.read += time.perf_counter() - t0
    while True:
        t0 = time.perf_counter()
        rows = cursor.fetchmany()
        t1 = time.perf_counter()
        t.read += t1 - t0
        if not rows:
            break
        t.rows_read += len(rows)
        pending.extend(SEP.join(NULL if v is None else str(v) for v in row) for row in rows)
        t.transform += time.perf_counter() - t1
        if len(pending) >= LOAD_BATCH_ROWS:
            flush()
    if pending:
        flush()


def batch_to_csv(batch):
    # Every column becomes text with NULL -> \N, since pyarrow's CSV writer has no null marker option.
    cols = [pc.fill_null(pc.cast(col, pa.string()), NULL) for col in batch.columns]
    buf = io.BytesIO()
    pa_csv.write_csv(pa.RecordBatch.from_arrays(cols, names=batch.schema.names), buf, CSV_OPTIONS)
    return buf.getvalue()


def run_arrow(conn, t, session, run_id, lo, hi):
    pending, pending_rows = [], 0
    batches = conn.fetch_df_batches(QUERY, {"lo": lo, "hi": hi}, size=ARRAY_SIZE, fetch_decimals=True)
    while True:
        t0 = time.perf_counter()
        odf = next(batches, None)
        if odf is not None:
            batch = pa.table(odf).combine_chunks().to_batches()[0]
        t1 = time.perf_counter()
        t.read += t1 - t0
        if odf is None:
            break
        t.rows_read += batch.num_rows
        pending.append(batch_to_csv(batch))
        pending_rows += batch.num_rows
        t.transform += time.perf_counter() - t1
        if pending_rows >= LOAD_BATCH_ROWS:
            t2 = time.perf_counter()
            body = b"".join(pending)
            t.transform += time.perf_counter() - t2
            compress_and_load(t, session, body, run_id)
            pending, pending_rows = [], 0
    if pending:
        t2 = time.perf_counter()
        body = b"".join(pending)
        t.transform += time.perf_counter() - t2
        compress_and_load(t, session, body, run_id)


def worker(fetch, run_id, lo, hi):
    t = Timer()
    t0 = time.perf_counter()
    conn = oracledb.connect(user=ORACLE_USER, password=ORACLE_PASSWORD, dsn=ORACLE_DSN)
    t.connect = time.perf_counter() - t0
    with requests.Session() as session:
        (run_arrow if fetch == "arrow" else run_rows)(conn, t, session, run_id, lo, hi)
    conn.close()
    return t


# ---------------------------------------------------------------------------------------------
# --fast: processes instead of threads (no GIL), ROWID ranges instead of id BETWEEN (no repeated
# full scans), fetch / CSV / HTTP overlapped through a bounded queue and one chunked Stream Load
# per process, no gzip, 2 MB SDU. Stage times are busy time and overlap; they don't sum to total_s.
RANGES_SQL = """
SELECT ROWIDTOCHAR(DBMS_ROWID.ROWID_CREATE(1, o.data_object_id, e.relative_fno, e.block_id, 0)),
       ROWIDTOCHAR(DBMS_ROWID.ROWID_CREATE(1, o.data_object_id, e.relative_fno, e.block_id + e.blocks - 1, 32767)),
       e.relative_fno, e.blocks
FROM sys.dba_extents e
JOIN sys.dba_objects o ON o.owner = e.owner AND o.object_name = e.segment_name AND o.object_type = 'TABLE'
WHERE e.owner = USER AND e.segment_name = 'BENCH_WIDE'
ORDER BY e.relative_fno, e.block_id"""
FAST_QUERY = "SELECT * FROM bench_wide WHERE ROWID BETWEEN CHARTOROWID(:lo) AND CHARTOROWID(:hi)"
SDU = int(os.environ.get("SDU", "2097152"))


def rowid_ranges(conn, n):
    ext = conn.cursor().execute(RANGES_SQL).fetchall()
    target = -(-sum(e[3] for e in ext) // n)
    out, start, acc = [], 0, 0
    for i, e in enumerate(ext):
        acc += e[3]
        if acc >= target or i + 1 == len(ext) or ext[i + 1][2] != e[2]:
            out.append((ext[start][0], e[1]))
            start, acc = i + 1, 0
    return out


def fast_worker(args):
    ranges_q, label = args
    t = Timer()
    t0 = time.perf_counter()
    conn = oracledb.connect(user=ORACLE_USER, password=ORACLE_PASSWORD, dsn=ORACLE_DSN, sdu=SDU)
    t.connect = time.perf_counter() - t0
    body_q = queue.Queue(maxsize=8)
    result = {}

    def body():
        while (chunk := body_q.get()) is not None:
            yield chunk

    def http():
        with requests.Session() as session:  # generator body -> chunked transfer encoding
            r = session.put(DORIS_LOAD_URL, data=body(), auth=("root", ""), headers={
                "label": label, "format": "csv", "column_separator": "\\x01", "line_delimiter": "\\n"})
            result["resp"], result["at"] = r.json(), time.perf_counter()

    th = threading.Thread(target=http)
    th.start()
    while True:
        try:
            lo, hi = ranges_q.get_nowait()
        except queue.Empty:
            break
        batches = conn.fetch_df_batches(FAST_QUERY, {"lo": lo, "hi": hi}, size=ARRAY_SIZE, fetch_decimals=True)
        while True:
            t0 = time.perf_counter()
            odf = next(batches, None)
            t1 = time.perf_counter()
            t.read += t1 - t0
            if odf is None:
                break
            batch = pa.table(odf).combine_chunks().to_batches()[0]
            csv = batch_to_csv(batch)
            t.transform += time.perf_counter() - t1
            t.rows_read += batch.num_rows
            t.csv_bytes += len(csv)
            body_q.put(csv)
    body_q.put(None)
    done = time.perf_counter()
    th.join()
    conn.close()
    resp = result["resp"]
    if resp.get("Status") != "Success":
        raise RuntimeError(f"stream load failed: {resp}")
    t.rows_loaded, t.loads, t.gz_bytes = resp["NumberLoadedRows"], 1, t.csv_bytes
    t.load = result["at"] - done
    return t


def main_fast(t_start):
    per = int(os.environ.get("CHUNKS_PER_WORKER", "4"))
    with oracledb.connect(user=ORACLE_USER, password=ORACLE_PASSWORD, dsn=ORACLE_DSN) as conn:
        ranges = rowid_ranges(conn, WORKERS * per)
    ctx = mp.get_context("fork")
    mgr = ctx.Manager()
    ranges_q = mgr.Queue()
    for r in ranges:
        ranges_q.put(r)
    run_id = f"python-fast_{uuid.uuid4().hex[:8]}"
    with ctx.Pool(WORKERS) as pool:
        timers = pool.map(fast_worker, [(ranges_q, f"{run_id}_p{i}") for i in range(WORKERS)])
    return "python-fast", timers, time.perf_counter() - t_start


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--mode", choices=["thin", "thick"], required=True)
    parser.add_argument("--fetch", choices=["rows", "arrow"], default="rows")
    parser.add_argument("--fast", action="store_true")
    args = parser.parse_args()

    oracledb.defaults.arraysize = ARRAY_SIZE
    oracledb.defaults.prefetchrows = ARRAY_SIZE

    t_start = time.perf_counter()
    if args.fast:
        impl, timers, total_s = main_fast(t_start)
        return report(impl, args, timers, total_s)
    if args.mode == "thick":
        oracledb.init_oracle_client()
    with oracledb.connect(user=ORACLE_USER, password=ORACLE_PASSWORD, dsn=ORACLE_DSN) as conn:
        min_id, max_id = conn.cursor().execute("SELECT MIN(id), MAX(id) FROM bench_wide").fetchone()
    chunk = (max_id - min_id + WORKERS) // WORKERS
    ranges = [(min_id + i * chunk, min(min_id + (i + 1) * chunk - 1, max_id)) for i in range(WORKERS)]

    impl = f"python-{args.mode}" + ("-arrow" if args.fetch == "arrow" else "")
    run_id = f"{impl}_{uuid.uuid4().hex[:8]}"
    with concurrent.futures.ThreadPoolExecutor(WORKERS) as pool:
        timers = list(pool.map(lambda r: worker(args.fetch, f"{run_id}_w{r[0]}", *r), ranges))
    total_s = time.perf_counter() - t_start
    report(impl, args, timers, total_s)


def report(impl, args, timers, total_s):
    def total(attr):
        return sum(getattr(t, attr) for t in timers)

    print(json.dumps({
        "impl": impl,
        "driver": f"oracledb {oracledb.__version__}" + (f", pyarrow {pa.__version__}" if args.fetch == "arrow" or args.fast else ""),
        "workers": WORKERS,
        "array_size": ARRAY_SIZE,
        "load_batch_rows": LOAD_BATCH_ROWS,
        "gzip_level": GZIP_LEVEL,
        "rows_read": total("rows_read"),
        "rows_loaded": total("rows_loaded"),
        "stream_loads": total("loads"),
        "csv_mb": round(total("csv_bytes") / 1e6, 1),
        "gz_mb": round(total("gz_bytes") / 1e6, 1),
        "connect_s": round(total("connect"), 3),
        "oracle_read_s": round(total("read"), 3),
        "transform_s": round(total("transform"), 3),
        "compress_s": round(total("compress"), 3),
        "stream_load_s": round(total("load"), 3),
        "total_s": round(total_s, 3),
    }))


if __name__ == "__main__":
    main()
