"""Independent check of ora2doris CSV output for ENC_TEST against python-oracledb + Python codecs.
usage: python verify_enc.py 'csvglob'"""
import collections, datetime as dt, decimal, glob, sys
import oracledb

oracledb.defaults.fetch_decimals = True
conn = oracledb.connect(user="app", password="app", dsn="oracle:1521/FREEPDB1")
cur = conn.cursor()
cur.arraysize = 5000
cur.execute("""SELECT id, UTL_RAW.CAST_TO_RAW(name_big5), UTL_RAW.CAST_TO_RAW(addr_gbk), UTL_RAW.CAST_TO_RAW(bad_big5),
                      note_utf8, nname, code_char, bin16, n_any, n_money, n_int, f_double, d_date, ts9, ts_tz
               FROM enc_test""")
ref = {r[0]: r for r in cur}

def plain(d):
    if d is None: return None
    s = format(d, "f")
    if "." in s: s = s.rstrip("0").rstrip(".")
    return "0" if s in ("-0", "") else s

def ts(v):
    if v is None: return None
    v = v.replace(tzinfo=None)
    return str(v)  # same rule: fraction only when non-zero, microseconds

def _pua(l, t):
    """Windows cp950 user-defined (造字) areas -> PUA U+E000..U+F848 (incl. C6A1-C8FE, which
    Python's cp950 decodes as ETEN kana/cyrillic instead)."""
    ti = t - 0x40 if 0x40 <= t <= 0x7E else t - 0xA1 + 63 if 0xA1 <= t <= 0xFE else None
    if ti is None: return None
    if 0xFA <= l <= 0xFE: return 0xE000 + (l - 0xFA) * 157 + ti
    if 0x8E <= l <= 0xA0: return 0xE311 + (l - 0x8E) * 157 + ti
    if 0x81 <= l <= 0x8D: return 0xEEB8 + (l - 0x81) * 157 + ti
    if l == 0xC6 and t >= 0xA1: return 0xF6B1 + ti - 63
    if l == 0xC7: return 0xF6B1 + 94 + ti
    if l == 0xC8: return 0xF6B1 + 251 + ti
    return None

def cp950_windows(b):
    out, i = [], 0
    while i < len(b):
        c = b[i]
        if c < 0x80: out.append(chr(c)); i += 1; continue
        if i + 1 < len(b):
            p = _pua(c, b[i + 1])
            if p is not None: out.append(chr(p)); i += 2; continue
            try: out.append(b[i:i + 2].decode("cp950")); i += 2; continue
            except UnicodeDecodeError: pass
        out.append("\ufffd"); i += 1
    return "".join(out)

def dec(b, enc):
    if b is None: return None
    return cp950_windows(b) if enc == "cp950" else b.decode(enc, errors="replace")

mism = collections.Counter(); examples = {}
seen = 0
for f in glob.glob(sys.argv[1]):
    for line in open(f, "rb"):
        cols = [None if c == b"\\N" else c.decode() for c in line.rstrip(b"\n").split(b"\x01")]
        r = ref[int(cols[0])]; seen += 1
        exp = [str(r[0]), dec(r[1], "cp950"), dec(r[2], "gbk"), dec(r[3], "cp950"), r[4], r[5], r[6],
               None if r[7] is None else r[7].hex().upper(), plain(r[8]), plain(r[9]), plain(r[10]),
               r[11], ts(r[12]), ts(r[13]), ts(r[14])]
        for i, (got, want) in enumerate(zip(cols, exp)):
            if i == 11:   # double: compare values, text style differs (1e308 vs 1e+308)
                ok = (got is None and want is None) or (got is not None and want is not None and float(got) == want)
            else:
                ok = got == want
            if not ok:
                mism[i] += 1
                examples.setdefault(i, (cols[0], got, want))
names = "id name_big5 addr_gbk bad_big5 note_utf8 nname code_char bin16 n_any n_money n_int f_double d_date ts9 ts_tz".split()
print(f"rows checked: {seen} / {len(ref)}")
for i, n in sorted(mism.items()):
    print(f"  MISMATCH {names[i]}: {n} rows, e.g. id={examples[i][0]} got={examples[i][1]!r} want={examples[i][2]!r}")
if not mism: print("  all columns match")
