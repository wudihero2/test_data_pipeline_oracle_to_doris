-- Doris Loader: which tables the CDC runner syncs, and how; plus the audit log of every
-- sign-in and change made in Doris Loader. Run once as an admin user.
--
-- replication_num is left to the cluster default (normally 3). On a single-BE test cluster
-- add "replication_num" = "1" to both tables' PROPERTIES, and for audit_log also
-- "dynamic_partition.replication_num" = "1".

CREATE DATABASE IF NOT EXISTS cdc_meta;

-- One row = one table the runner syncs.
-- Fixed columns are only the key and what the runner filters on; every other setting
-- goes into cfg, so new settings need no ALTER TABLE.
CREATE TABLE IF NOT EXISTS cdc_meta.sync_table (
    name               VARCHAR(256) NOT NULL COMMENT 'source table, e.g. ERP.ORDERS',
    enabled            BOOLEAN      NOT NULL COMMENT 'runner reads only enabled rows',
    cfg                VARIANT      NOT NULL COMMENT 'all other settings, e.g. {"tgt":"ods.orders","keys":["ORDER_ID"]}',
    _doris_updated_at  DATETIME(6)  NOT NULL DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6)
                                    COMMENT 'UTC, set by Doris on every INSERT / UPDATE (writers must connect with time_zone +00:00)'
)
UNIQUE KEY (name)
DISTRIBUTED BY HASH (name) BUCKETS 1
PROPERTIES ("enable_unique_key_merge_on_write" = "true");

-- Times are stored in UTC. CURRENT_TIMESTAMP follows the session time zone, so anything that
-- writes these tables must first run: SET time_zone = '+00:00' (Doris Loader always does).
-- Write: leave _doris_updated_at out of the column list and Doris fills it.
--   INSERT INTO cdc_meta.sync_table (name, enabled, cfg)
--   VALUES ('ERP.ORDERS', true, '{"tgt":"ods.orders","keys":["ORDER_ID"]}');
--
-- What the runner runs at the start of every run:
--   SELECT name, cfg FROM cdc_meta.sync_table WHERE enabled ORDER BY name;

-- Audit log: every sign-in (also failed / locked) and every change made in Doris Loader.
-- Written by Doris Loader only (one INSERT per event); viewed on its Audit log page (admin).
-- before_cfg / after_cfg are JSON, not VARIANT: VARIANT turns true/false into 1/0 and drops
-- null values, and the audit must keep the settings exactly as they were.
-- Monthly partitions, kept 24 months: Doris drops a month's partition once it is more than
-- 24 months old (dynamic_partition.start = -24). To change it on an existing table:
--   ALTER TABLE cdc_meta.audit_log SET ("dynamic_partition.start" = "-36");
CREATE TABLE IF NOT EXISTS cdc_meta.audit_log (
    event_time  DATETIME(6)   NOT NULL DEFAULT CURRENT_TIMESTAMP(6) COMMENT 'UTC, filled by Doris (Doris Loader connects with time_zone +00:00)',
    action      VARCHAR(32)   NOT NULL COMMENT 'login | login_failed | login_locked | logout | create | update | enable | disable | delete | import',
    user_name   VARCHAR(128)  NOT NULL COMMENT 'local user name or SSO subject; for failed sign-ins whatever was typed',
    client_ip   VARCHAR(64)   NOT NULL,
    source      VARCHAR(16)   NOT NULL COMMENT 'local | oidc',
    target      VARCHAR(256)  NULL     COMMENT 'sync_table.name the action changed',
    before_cfg  JSON          NULL     COMMENT '{"enabled":..,"cfg":{..}} before the change',
    after_cfg   JSON          NULL     COMMENT '{"enabled":..,"cfg":{..}} after the change'
)
DUPLICATE KEY (event_time, action)
PARTITION BY RANGE (event_time) ()
DISTRIBUTED BY RANDOM BUCKETS 1
PROPERTIES (
    "dynamic_partition.enable"    = "true",
    "dynamic_partition.time_unit" = "MONTH",
    "dynamic_partition.start"     = "-24",
    "dynamic_partition.end"       = "2",
    "dynamic_partition.prefix"    = "p",
    "dynamic_partition.buckets"   = "1"
);

-- Change requests: an editor's change waits here until
-- another person with the approver role approves it. ops = the changes (JSON), each with the
-- row version it was made against; applying re-checks every version. Ids are assigned by
-- Doris Loader (max + 1 under its write lock: run one replica).
CREATE TABLE IF NOT EXISTS cdc_meta.change_request (
    id          BIGINT         NOT NULL,
    created_at  DATETIME(6)    NOT NULL DEFAULT CURRENT_TIMESTAMP(6) COMMENT 'UTC',
    requester   VARCHAR(128)   NOT NULL,
    source      VARCHAR(16)    NOT NULL COMMENT 'local | oidc',
    client_ip   VARCHAR(64)    NOT NULL,
    status      VARCHAR(16)    NOT NULL COMMENT 'pending | approved | applied | failed | rejected | withdrawn',
    kind        VARCHAR(16)    NOT NULL COMMENT 'save | toggle | delete | restore | import',
    summary     VARCHAR(1024)  NOT NULL COMMENT 'the tables it touches',
    ops         JSON           NOT NULL,
    decided_by  VARCHAR(128)   NULL,
    decided_at  DATETIME(6)    NULL     COMMENT 'UTC',
    note        VARCHAR(1024)  NULL,
    result      VARCHAR(2048)  NULL
)
UNIQUE KEY (id)
DISTRIBUTED BY HASH (id) BUCKETS 1
PROPERTIES ("enable_unique_key_merge_on_write" = "true");

-- ---------------------------------------------------------------------------
-- Accounts (verified on Doris 4.1.5). Replace the passwords.
-- ---------------------------------------------------------------------------
-- Doris Loader: read / add / change / delete settings, write and read the audit log.
-- No DROP / ALTER, so it cannot remove or change the tables themselves.
CREATE USER IF NOT EXISTS 'doris_loader'@'%' IDENTIFIED BY '<password>';
GRANT SELECT_PRIV, LOAD_PRIV ON cdc_meta.* TO 'doris_loader'@'%';

-- CDC runner: only reads the settings; cannot change them and cannot see the audit log.
CREATE USER IF NOT EXISTS 'cdc_runner_cfg'@'%' IDENTIFIED BY '<password>';
GRANT SELECT_PRIV ON cdc_meta.sync_table TO 'cdc_runner_cfg'@'%';
-- If the runner already has an account for writing the target tables, grant this to that
-- account instead of creating a new one.

-- Note: Doris has no separate INSERT-only privilege (LOAD_PRIV also allows DELETE), so the
-- doris_loader account could in principle delete audit rows. Doris Loader itself only ever
-- INSERTs into audit_log; keep its password limited to the server it runs on.
