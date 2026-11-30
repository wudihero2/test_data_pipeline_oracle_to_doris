"""Doris ingest ceiling: stream-load pre-made CSV files concurrently (no Oracle involved).
usage: python doris_only.py URL chunk_bytes [--seg MB] file...   (chunk_bytes 0 = Content-Length body)
--seg MB: cut each file at line ends into MB-sized loads, sent one after another per thread."""
import http.client, json, os, sys, threading, time, uuid
FORMAT = os.environ.get("FORMAT", "csv")
EXTRA = dict(kv.split(":", 1) for kv in os.environ.get("HDRS", "").split(",") if kv)
url, chunk, files = sys.argv[1], int(sys.argv[2]), sys.argv[3:]
seg = 0
if files[0] == "--seg":
    seg, files = int(files[1]) << 20, files[2:]
host, path = url[len("http://"):].split("/", 1)
res = []
def pieces(data):
    if not seg:
        yield data; return
    i = 0
    while i < len(data):
        j = data.find(b"\n", min(i + seg, len(data) - 1)) + 1 or len(data)
        yield data[i:j]; i = j
def load(f):
    for p in pieces(open(f, "rb").read()):
        load1(p)
def load1(data):
    c = http.client.HTTPConnection(host, timeout=600)
    h = {"Authorization": "Basic cm9vdDo=", "label": "do_" + uuid.uuid4().hex, "group_commit": "off_mode", "Expect": "100-continue"}
    h.update({"format": "arrow"} if FORMAT == "arrow" else {"column_separator": "\\x01"})
    h.update(EXTRA)
    if chunk:
        body = (data[i:i + chunk] for i in range(0, len(data), chunk))
        c.request("PUT", "/" + path, body=body, headers=dict(h, **{"Transfer-Encoding": "chunked"}), encode_chunked=True)
    else:
        c.request("PUT", "/" + path, body=data, headers=h)
    res.append(json.loads(c.getresponse().read()))
t = time.time()
ts = [threading.Thread(target=load, args=(f,)) for f in files]
[x.start() for x in ts]; [x.join() for x in ts]
wall = time.time() - t
rows = sum(r.get("NumberLoadedRows", 0) for r in res)
mb = sum(r.get("LoadBytes", 0) for r in res) / 1e6
ok = all(r["Status"] == "Success" for r in res)
avg = lambda k: sum(r.get(k, 0) for r in res) / len(res)
print(f"streams={len(files)} loads={len(res)} chunk={chunk or 'content-length'} ok={ok} wall={wall:.3f}s rows/s={rows/wall:,.0f} MB/s={mb/wall:,.0f} | avg ms: read={avg('ReadDataTimeMs'):.0f} write={avg('WriteDataTimeMs'):.0f} receive={avg('ReceiveDataTimeMs'):.0f} commit={avg('CommitAndPublishTimeMs'):.0f}")
