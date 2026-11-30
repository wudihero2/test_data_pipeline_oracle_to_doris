CREATE DATABASE IF NOT EXISTS bench;
DROP TABLE IF EXISTS bench.enc_test FORCE;
CREATE TABLE bench.enc_test (
  id          BIGINT,
  name_big5   VARCHAR(600),
  addr_gbk    VARCHAR(600),
  bad_big5    VARCHAR(150),
  note_utf8   VARCHAR(200),
  nname       VARCHAR(150),
  code_char   CHAR(8),
  bin16       VARCHAR(32),
  n_any       DECIMAL(38,10),
  n_money     DECIMAL(18,4),
  n_int       BIGINT,
  f_double    DOUBLE,
  d_date      DATETIME,
  ts9         DATETIME(6),
  ts_tz       DATETIME(6)
)
DUPLICATE KEY(id)
DISTRIBUTED BY HASH(id) BUCKETS 4
PROPERTIES ("replication_num" = "1");
