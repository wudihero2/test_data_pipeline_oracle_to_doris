-- 30-column wide table, 1,000,000 rows (6 int, 6 decimal, 12 string, 5 date/timestamp + id)
WHENEVER SQLERROR CONTINUE
DROP TABLE bench_wide PURGE;
WHENEVER SQLERROR EXIT FAILURE
CREATE TABLE bench_wide (
  id            NUMBER(12) PRIMARY KEY,
  cust_id       NUMBER(10),
  order_no      NUMBER(12),
  qty           NUMBER(6),
  status_code   NUMBER(3),
  region_id     NUMBER(5),
  flag          NUMBER(1),
  amount        NUMBER(18,4),
  price         NUMBER(12,2),
  discount      NUMBER(5,4),
  tax           NUMBER(12,2),
  weight        NUMBER(10,3),
  score         NUMBER(10,6),
  cust_name     VARCHAR2(100),
  email         VARCHAR2(200),
  phone         VARCHAR2(30),
  address       VARCHAR2(400),
  city          VARCHAR2(60),
  country       VARCHAR2(60),
  product_code  VARCHAR2(40),
  product_name  VARCHAR2(200),
  category      VARCHAR2(60),
  remark        VARCHAR2(1000),
  tags          VARCHAR2(200),
  currency      CHAR(3),
  order_date    DATE,
  ship_date     DATE,
  created_at    TIMESTAMP(6),
  updated_at    TIMESTAMP(6),
  delivered_at  TIMESTAMP(6)
) NOLOGGING;

INSERT /*+ APPEND */ INTO bench_wide
WITH g AS (SELECT level l FROM dual CONNECT BY level <= 1000),
     s AS (SELECT (a.l - 1) * 1000 + b.l n FROM g a CROSS JOIN g b),
     t AS (SELECT n,
                  DATE '2020-01-01' + MOD(n, 2000) + MOD(n * 7, 86400) / 86400 od,
                  TIMESTAMP '2020-01-01 00:00:00' + NUMTODSINTERVAL(n * 37.123457, 'SECOND') ca
           FROM s)
SELECT n,
       MOD(n * 7919, 100000) + 1,
       100000000000 + n,
       MOD(n, 500) + 1,
       MOD(n, 7),
       MOD(n * 31, 2000),
       MOD(n, 2),
       ROUND(MOD(n * 1.37, 99999) + n / 10000, 4),
       ROUND(MOD(n * 3.17, 9999), 2),
       ROUND(MOD(n, 10000) / 10000, 4),
       ROUND(MOD(n * 0.83, 999), 2),
       ROUND(MOD(n * 2.71, 99999) / 7, 3),
       ROUND(MOD(n * 1.618, 1000) / 1000 * 99, 6),
       'Customer_' || n,
       'user' || n || '@example' || MOD(n, 100) || '.com',
       '+886-9' || LPAD(MOD(n * 13, 100000000), 8, '0'),
       'No.' || MOD(n, 999) || ', Section ' || MOD(n, 5) || ', ' || RPAD('Road', 20 + MOD(n, 60), 'x') || ' District ' || MOD(n, 40),
       'City_' || MOD(n, 300),
       CASE MOD(n, 5) WHEN 0 THEN 'Taiwan' WHEN 1 THEN 'Japan' WHEN 2 THEN 'USA' WHEN 3 THEN 'Germany' ELSE 'France' END,
       'P-' || LPAD(MOD(n * 17, 999999), 6, '0'),
       'Product ' || MOD(n * 17, 999999) || ' ' || RPAD('model', 10 + MOD(n, 30), 'z'),
       'Cat_' || MOD(n, 50),
       CASE WHEN MOD(n, 10) = 0 THEN NULL ELSE RPAD('remark ' || n, 50 + MOD(n, 200), 'r') END,
       'tag' || MOD(n, 10) || ';tag' || MOD(n, 13) || ';tag' || MOD(n, 17),
       CASE MOD(n, 3) WHEN 0 THEN 'TWD' WHEN 1 THEN 'USD' ELSE 'JPY' END,
       od,
       CASE WHEN MOD(n, 8) = 0 THEN NULL ELSE od + 3 END,
       ca,
       ca + NUMTODSINTERVAL(MOD(n, 100000) + 0.5, 'SECOND'),
       CASE WHEN MOD(n, 6) = 0 THEN NULL ELSE ca + INTERVAL '2' DAY END
FROM t;
COMMIT;
SELECT COUNT(*) AS row_count FROM bench_wide;
EXIT
