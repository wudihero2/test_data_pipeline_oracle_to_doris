"""Pipe ora2doris stdout+stderr (with /usr/bin/time line) in; prints one summary line."""
import json, sys
label = sys.argv[1] if len(sys.argv) > 1 else ""
out = [label]
for l in sys.stdin:
    if l.startswith("{"):
        d = json.loads(l)
        t = d["total_s"]
        out.append("total %.3fs  %s rows/s  %s MB/s" % (t, format(int(d["rows_read"] / t), ","), format(int(d["csv_bytes"] / t / 1e6), ",")))
    elif "cpu" in l:
        out.append(l.strip())
print("  ".join(out))
