#!/usr/bin/env python3
"""Runs oradq on every table of the ora2doris test_case.json suite (Oracle TC_* vs Doris tc.tc_*,
as left by ora2doris/scripts/run_test_cases.py) and checks the verdict against the case:
exact/null/exact_from_oracle -> the load kept every value, so oradq must say OK (exit 0);
reject/plan_error -> nothing was loaded, so oradq must report the row missing (exit 1).
Run on the host: python3 oradq/scripts/tc_suite.py   (uses oradq/dev.sh)
Extra oradq options from $ORADQ_ARGS, e.g. ORADQ_ARGS="--pk ID,C --force-key-scan": the value
column becomes part of a hash key and every row goes through the key scan and by-key fetch."""
import json, os, re, shlex, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = json.load(open(os.path.join(ROOT, "..", "ora2doris", "test_case.json")))
PASS_ON = ("--encoding", "--col-encoding", "--eudc-map", "--client-charset", "--nchar-charset", "--on-invalid",
           "--lob-max-bytes", "--tz")
lines = ["set +e"]
cases = []
for c in spec["cases"]:
    if len(sys.argv) > 1 and not any(c["id"].startswith(p) for p in sys.argv[1:]):
        continue
    t = "TC_" + c["id"].replace("-", "_")
    opts = dict(spec["conventions"]["default_tool_args"])
    opts.update(c.get("tool_args") or {})
    args = []
    for k, v in opts.items():
        if k in PASS_ON:
            v = v.replace("<COL>", "C")
            if k == "--eudc-map":
                v = "/work/ora2doris/" + v
            args += [k, v]
    if "extract_sql" in c:
        cases.append((c, None))
        continue
    cmd = ["./target/release/oradq", "--dsn", "oracle:1521/FREEPDB1", "--user", "app", "--password", "app",
           "--table", t, "--doris-host", "doris-fe", "--doris-table", "tc." + t.lower(), "--recheck-delay", "0",
           "--workers", "1", "--quiet"] + args + shlex.split(os.environ.get("ORADQ_ARGS", ""))
    lines.append(f"echo '@@@ {c['id']}'; {shlex.join(cmd)} 2>&1; echo \"@@rc $?\"")
    cases.append((c, cmd))
p = subprocess.run([os.path.join(ROOT, "dev.sh"), "\n".join(lines)], capture_output=True, text=True)
out = {}
for blk in p.stdout.split("@@@ ")[1:]:
    cid, body = blk.split("\n", 1)
    rc = int(re.search(r"@@rc (\d+)", body).group(1))
    out[cid.strip()] = (rc, body.rsplit("@@rc", 1)[0])
ok = bad = skip = 0
for c, cmd in cases:
    if cmd is None:
        skip += 1
        print(f"SKIP {c['id']}: extract_sql case (custom select list)")
        continue
    rc, body = out.get(c["id"], (99, "no output"))
    loaded = c["expect"] in ("exact", "null", "exact_from_oracle")
    want = 0 if loaded else 1
    if rc == want:
        ok += 1
    else:
        bad += 1
        print(f"FAIL {c['id']} ({c['oracle_type']} -> {c['doris_type']}, expect {c['expect']}): exit {rc}, wanted {want}")
        print("   " + body.strip().replace("\n", "\n   ")[:3000])
print(f"\n{ok} as expected, {bad} not, {skip} skipped (of {len(cases)})")
