-- Encoding / type edge-case table. VARCHAR2 columns hold *non-UTF-8 bytes* (Big5, GBK),
-- the way a legacy database declared US7ASCII/WE8ISO8859P1 ends up storing them.
-- Rows are inserted by scripts/gen_enc_test.py.
WHENEVER SQLERROR CONTINUE
DROP TABLE enc_test PURGE;
WHENEVER SQLERROR EXIT FAILURE
CREATE TABLE enc_test (
  id          NUMBER(10) PRIMARY KEY,
  name_big5   VARCHAR2(200),      -- Big5 bytes (incl. ETEN extension chars)
  addr_gbk    VARCHAR2(200),      -- GBK bytes
  bad_big5    VARCHAR2(50),       -- sometimes broken Big5 (lone lead bytes)
  note_utf8   VARCHAR2(200),      -- normal UTF-8 text
  nname       NVARCHAR2(50),      -- national charset
  code_char   CHAR(8),            -- blank padded
  bin16       RAW(16),            -- real binary -> hex
  n_any       NUMBER,             -- wide range, negative, tiny, huge
  n_money     NUMBER(18,4),
  n_int       NUMBER(18),
  f_double    BINARY_DOUBLE,
  d_date      DATE,
  ts9         TIMESTAMP(9),
  ts_tz       TIMESTAMP(6) WITH TIME ZONE
);
EXIT
