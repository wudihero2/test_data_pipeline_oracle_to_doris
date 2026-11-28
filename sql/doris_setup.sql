-- Auto analyze would start statistics jobs right after each load and run into the next one.
SET GLOBAL enable_auto_analyze = false;
CREATE DATABASE IF NOT EXISTS bench;
DROP TABLE IF EXISTS bench.bench_wide FORCE;
CREATE TABLE bench.bench_wide (
  id            BIGINT,
  cust_id       BIGINT,
  order_no      BIGINT,
  qty           INT,
  status_code   SMALLINT,
  region_id     INT,
  flag          TINYINT,
  amount        DECIMAL(18,4),
  price         DECIMAL(12,2),
  discount      DECIMAL(5,4),
  tax           DECIMAL(12,2),
  weight        DECIMAL(10,3),
  score         DECIMAL(10,6),
  cust_name     VARCHAR(100),
  email         VARCHAR(200),
  phone         VARCHAR(30),
  address       VARCHAR(400),
  city          VARCHAR(60),
  country       VARCHAR(60),
  product_code  VARCHAR(40),
  product_name  VARCHAR(200),
  category      VARCHAR(60),
  remark        VARCHAR(1000),
  tags          VARCHAR(200),
  currency      CHAR(3),
  order_date    DATETIME,
  ship_date     DATETIME,
  created_at    DATETIME(6),
  updated_at    DATETIME(6),
  delivered_at  DATETIME(6)
)
DUPLICATE KEY(id)
DISTRIBUTED BY HASH(id) BUCKETS 8
PROPERTIES ("replication_num" = "1");
