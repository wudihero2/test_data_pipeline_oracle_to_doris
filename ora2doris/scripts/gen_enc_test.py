"""Fill ENC_TEST with N rows of deterministic pseudo-random data (python-oracledb thin)."""
import datetime as dt, decimal, os, random, sys
import oracledb

N = int(sys.argv[1]) if len(sys.argv) > 1 else 200_000
rnd = random.Random(42)
TW = "台灣臺北市信義區忠孝東路高雄中正資料測試編碼轉換客戶名稱王陳林黃張李吳劉蔡楊許鄭謝郭洪曾邱廖賴徐周葉蘇莊呂江何蕭羅高潘簡朱鍾彭游詹胡施沈余趙盧梁顏柯孫魏翁戴范宋方鄧杜傅侯曹薛丁卓阮馬董温唐藍蔣石古紀姚連馮歐程湯黃田康姜汪白鄒尤巫鐘黎涂龔嚴韓袁金童陸夏柳凃邵錢伍倪溫于譚駱熊任甘秦顧毛章史官萬俞雷粘饒張碁銹裏墻恒粧嫺"
CN = "北京上海广东深圳杭州南京成都重庆武汉西安天津苏州长沙郑州青岛沈阳宁波东莞无锡佛山合肥大连福州厦门哈尔滨济南温州长春石家庄常州泉州南宁贵阳南昌南通金华徐州太原嘉兴烟台惠州保定台州中山绍兴乌鲁木齐潍坊兰州路号楼室区县镇村街道"
def encodable(alpha, enc):
    out = []
    for c in dict.fromkeys(alpha):
        try:
            c.encode(enc); out.append(c)
        except UnicodeEncodeError:
            pass
    return "".join(out)
TW, CN = encodable(TW, "cp950"), encodable(CN, "gbk")
ASCII = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 -_.,#()/"

def s(alpha, lo, hi):
    return "".join(rnd.choice(alpha) for _ in range(rnd.randint(lo, hi)))

def num_any():
    k = rnd.random()
    if k < 0.15: return None
    if k < 0.25: return decimal.Decimal(rnd.randint(-10**15, 10**15))
    if k < 0.35: return decimal.Decimal(rnd.randint(-999999, 999999)).scaleb(-rnd.randint(1, 10))
    if k < 0.45: return decimal.Decimal(rnd.choice(["0", "1", "-1", "0.5", "-0.5", "0.01", "-0.01", "100", "1000000",
                                                      "0.0000000001", "-0.0000000001", "12345678901234567890.123456789"]))
    return decimal.Decimal(rnd.randint(-10**9, 10**9)).scaleb(-rnd.randint(0, 6))

def row(i):
    big5 = (s(TW, 1, 12) + rnd.choice(["", " ", "-", s(ASCII, 0, 5)]) + s(TW, 0, 6)).encode("cp950")
    gbk = (s(CN, 2, 15) + str(rnd.randint(1, 999)) + "号").encode("gbk")
    bad = s(TW, 1, 4).encode("cp950")
    if rnd.random() < 0.05:   # lone lead byte -> invalid Big5
        bad = bad + b"\xa4 x"
    note = rnd.choice([None, s(ASCII, 1, 40), "混合 mixed 日本語 ✓ " + s(ASCII, 0, 10), "emoji 😀 " + str(i)])
    base = dt.datetime(1990, 1, 1) + dt.timedelta(seconds=rnd.randint(0, 40 * 365 * 86400))
    return [
        i,
        big5 if rnd.random() > 0.05 else None,
        gbk,
        bad,
        note,
        rnd.choice([None, "王小明", "Ωmega", s(TW, 1, 8)]),
        rnd.choice([None, "A1", "ZZ-9", "中文"]),
        bytes(rnd.getrandbits(8) for _ in range(rnd.randint(1, 16))) if rnd.random() > 0.1 else None,
        num_any(),
        decimal.Decimal(rnd.randint(-10**13, 10**13)).scaleb(-4),
        rnd.choice([None, rnd.randint(-10**17, 10**17), 0]),
        rnd.choice([None, rnd.uniform(-1e6, 1e6), 0.1, 1e-300, 1.7976931348623157e308, -2.5]),
        base,
        base + dt.timedelta(microseconds=rnd.randint(0, 999999)) if rnd.random() > 0.1 else None,
        base.replace(tzinfo=dt.timezone(dt.timedelta(hours=8))) if rnd.random() > 0.1 else None,
    ]

conn = oracledb.connect(user="app", password="app", dsn=os.environ.get("ORA_DSN", "oracle:1521/FREEPDB1"))
cur = conn.cursor()
cur.setinputsizes(None, oracledb.DB_TYPE_RAW, oracledb.DB_TYPE_RAW, oracledb.DB_TYPE_RAW, None, oracledb.DB_TYPE_NVARCHAR,
                  None, oracledb.DB_TYPE_RAW, None, None, None, oracledb.DB_TYPE_BINARY_DOUBLE, oracledb.DB_TYPE_DATE,
                  oracledb.DB_TYPE_TIMESTAMP, oracledb.DB_TYPE_TIMESTAMP_TZ)
sql = """INSERT INTO enc_test VALUES (:1, UTL_RAW.CAST_TO_VARCHAR2(:2), UTL_RAW.CAST_TO_VARCHAR2(:3),
         UTL_RAW.CAST_TO_VARCHAR2(:4), :5, :6, :7, :8, :9, :10, :11, :12, :13, :14, :15)"""
batch = []
for i in range(1, N + 1):
    batch.append(row(i))
    if len(batch) == 5000:
        cur.executemany(sql, batch); batch = []
if batch:
    cur.executemany(sql, batch)
# a few hand-picked extremes
cur.execute("UPDATE enc_test SET ts9 = TIMESTAMP '2024-02-29 23:59:59.123456789', n_any = 9.99999999999999999999999999999999999999E125 WHERE id = 1")
cur.execute("UPDATE enc_test SET n_any = -1E-130, d_date = DATE '0001-01-01' WHERE id = 2")
cur.execute("UPDATE enc_test SET n_any = 1E-130, d_date = DATE '9999-12-31' + 86399/86400 WHERE id = 3")
conn.commit()
print("rows:", cur.execute("select count(*) from enc_test").fetchone()[0])
