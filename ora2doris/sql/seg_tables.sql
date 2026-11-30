CREATE DATABASE IF NOT EXISTS seg;
DROP TABLE IF EXISTS seg.w_base FORCE;
CREATE TABLE seg.w_base (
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

DROP TABLE IF EXISTS seg.w_lz4 FORCE;
CREATE TABLE seg.w_lz4 (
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
PROPERTIES ("replication_num" = "1", "compression" = "LZ4");

DROP TABLE IF EXISTS seg.w_zstd FORCE;
CREATE TABLE seg.w_zstd (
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
PROPERTIES ("replication_num" = "1", "compression" = "ZSTD");

DROP TABLE IF EXISTS seg.w_b4 FORCE;
CREATE TABLE seg.w_b4 (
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
DISTRIBUTED BY HASH(id) BUCKETS 4
PROPERTIES ("replication_num" = "1");

DROP TABLE IF EXISTS seg.w_b16 FORCE;
CREATE TABLE seg.w_b16 (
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
DISTRIBUTED BY HASH(id) BUCKETS 16
PROPERTIES ("replication_num" = "1");

