CREATE DATABASE IF NOT EXISTS seg;
-- segment-4 round 2: table layouts (report2)
DROP TABLE IF EXISTS seg.w2_base FORCE;
CREATE TABLE seg.w2_base (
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
DROP TABLE IF EXISTS seg.w2_lz4 FORCE;
CREATE TABLE seg.w2_lz4 (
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
PROPERTIES ("replication_num" = "1","compression"="LZ4");
DROP TABLE IF EXISTS seg.w2_none FORCE;
CREATE TABLE seg.w2_none (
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
PROPERTIES ("replication_num" = "1","compression"="NO_COMPRESSION");
DROP TABLE IF EXISTS seg.w2_nokey FORCE;
CREATE TABLE seg.w2_nokey (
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

DISTRIBUTED BY HASH(id) BUCKETS 8
PROPERTIES ("replication_num" = "1","enable_duplicate_without_keys_by_default"="true");
DROP TABLE IF EXISTS seg.w2_rand FORCE;
CREATE TABLE seg.w2_rand (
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
DISTRIBUTED BY RANDOM BUCKETS 8
PROPERTIES ("replication_num" = "1");
DROP TABLE IF EXISTS seg.w2_randnk FORCE;
CREATE TABLE seg.w2_randnk (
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

DISTRIBUTED BY RANDOM BUCKETS 8
PROPERTIES ("replication_num" = "1","enable_duplicate_without_keys_by_default"="true");
DROP TABLE IF EXISTS seg.w2_nklz4 FORCE;
CREATE TABLE seg.w2_nklz4 (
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

DISTRIBUTED BY HASH(id) BUCKETS 8
PROPERTIES ("replication_num" = "1","enable_duplicate_without_keys_by_default"="true","compression"="LZ4");
