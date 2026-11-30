"""ora2doris CSV (\\x01, \\N) -> Arrow IPC stream files with the Doris bench_wide types."""
import sys, pyarrow as pa, pyarrow.csv as pc
i64, i32, i16, i8 = pa.int64(), pa.int32(), pa.int16(), pa.int8()
d = pa.decimal128
s = pa.string()
cols = [("id", i64), ("cust_id", i64), ("order_no", i64), ("qty", i32), ("status_code", i16), ("region_id", i32), ("flag", i8),
        ("amount", d(18, 4)), ("price", d(12, 2)), ("discount", d(5, 4)), ("tax", d(12, 2)), ("weight", d(10, 3)), ("score", d(10, 6)),
        ("cust_name", s), ("email", s), ("phone", s), ("address", s), ("city", s), ("country", s), ("product_code", s),
        ("product_name", s), ("category", s), ("remark", s), ("tags", s), ("currency", s),
        ("order_date", pa.timestamp("s")), ("ship_date", pa.timestamp("s")),
        ("created_at", pa.timestamp("us")), ("updated_at", pa.timestamp("us")), ("delivered_at", pa.timestamp("us"))]
schema = pa.schema(cols)
for f in sys.argv[1:]:
    t = pc.read_csv(f, read_options=pc.ReadOptions(column_names=[c for c, _ in cols], block_size=1 << 24),
                    parse_options=pc.ParseOptions(delimiter="\x01", quote_char=False),
                    convert_options=pc.ConvertOptions(column_types=dict(cols), null_values=["\\N"], strings_can_be_null=True,
                                                      timestamp_parsers=["%Y-%m-%d %H:%M:%S", pc.ISO8601]))
    with pa.ipc.new_stream(f.replace(".csv", ".arrow"), schema) as w:
        for b in t.to_batches(max_chunksize=8192):
            w.write_batch(b)
    print(f, t.num_rows)
