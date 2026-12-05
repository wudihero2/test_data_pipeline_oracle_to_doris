-- Doris Loader on PostgreSQL 18 (tested on 18.7; nothing here needs more than 12): the CDC runner's settings and the audit log.
-- Same tables and meaning as sql/schema.sql (Doris); run Doris Loader with --backend pg.
-- Run once as a superuser or the schema owner.
--
-- Differences from the Doris version:
--   * cfg is JSONB: true / false stay booleans (Doris VARIANT gives 1 / 0).
--   * updated_at is set by a trigger (PostgreSQL has no ON UPDATE CURRENT_TIMESTAMP).
--   * Times are timestamptz: absolute instants, independent of any session time zone.
--   * Doris Loader may only INSERT into audit_log (no UPDATE / DELETE), so the audit cannot be
--     altered through its account; old rows are removed by the retention job below.

CREATE SCHEMA IF NOT EXISTS cdc_meta;

-- One row = one table the runner syncs.
CREATE TABLE IF NOT EXISTS cdc_meta.sync_table (
    name        varchar(256) PRIMARY KEY,               -- source table, e.g. ERP.ORDERS
    enabled     boolean      NOT NULL,                  -- the runner reads only enabled rows
    cfg         jsonb        NOT NULL DEFAULT '{}',     -- options set in the page, e.g. {"ignore_delete": true}
    updated_at  timestamptz  NOT NULL DEFAULT clock_timestamp()  -- also the optimistic-lock version
);

CREATE OR REPLACE FUNCTION cdc_meta.touch_updated_at() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.updated_at := clock_timestamp();
    RETURN NEW;
END $$;

DROP TRIGGER IF EXISTS sync_table_touch ON cdc_meta.sync_table;
CREATE TRIGGER sync_table_touch BEFORE UPDATE ON cdc_meta.sync_table
    FOR EACH ROW EXECUTE FUNCTION cdc_meta.touch_updated_at();

-- What the runner runs at the start of every run:
--   SELECT name, cfg FROM cdc_meta.sync_table WHERE enabled ORDER BY name;
--   (cfg->>'ignore_delete' is 'true' / 'false'; a missing key means the default, false)

-- Audit log: every sign-in (also failed / locked) and every change made in Doris Loader.
CREATE TABLE IF NOT EXISTS cdc_meta.audit_log (
    id          bigint       GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    event_time  timestamptz  NOT NULL DEFAULT clock_timestamp(),
    action      varchar(32)  NOT NULL,  -- login | login_failed | login_locked | logout | create | update | enable | disable | delete | import
    user_name   varchar(128) NOT NULL,  -- local user name or SSO subject; for failed sign-ins whatever was typed
    client_ip   varchar(64)  NOT NULL,
    source      varchar(16)  NOT NULL,  -- local | oidc
    target      varchar(256),           -- sync_table.name the action changed
    before_cfg  jsonb,                  -- {"enabled":..,"cfg":{..}} before the change
    after_cfg   jsonb                   -- {"enabled":..,"cfg":{..}} after the change
);
-- the page shows newest first and filters by these columns
CREATE INDEX IF NOT EXISTS audit_log_time   ON cdc_meta.audit_log (event_time DESC);
CREATE INDEX IF NOT EXISTS audit_log_target ON cdc_meta.audit_log (target, event_time DESC);
CREATE INDEX IF NOT EXISTS audit_log_user   ON cdc_meta.audit_log (user_name, event_time DESC);
CREATE INDEX IF NOT EXISTS audit_log_action ON cdc_meta.audit_log (action, event_time DESC);

-- Retention, 24 months: once a day run, as the doris_loader_retention account below,
--   cdc-console purge-audit --backend pg --pg HOST:PORT --pg-user doris_loader_retention --keep-months 24
-- (the Helm chart does it with a CronJob: auditRetention in values.yaml). It runs
--   DELETE FROM cdc_meta.audit_log WHERE event_time < now() - make_interval(months => 24);
-- With pg_cron the same DELETE can be scheduled inside the database instead.

-- Change requests: an editor's change waits here until
-- another person with the approver role approves it. ops = the changes, each with the row
-- version it was made against; applying re-checks every version.
CREATE TABLE IF NOT EXISTS cdc_meta.change_request (
    id          bigint        GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    created_at  timestamptz   NOT NULL DEFAULT clock_timestamp(),
    requester   varchar(128)  NOT NULL,
    source      varchar(16)   NOT NULL,   -- local | oidc
    client_ip   varchar(64)   NOT NULL,
    status      varchar(16)   NOT NULL,   -- pending | approved | applied | failed | rejected | withdrawn
    kind        varchar(16)   NOT NULL,   -- save | toggle | delete | restore | import
    summary     varchar(1024) NOT NULL,   -- the tables it touches
    ops         jsonb         NOT NULL,
    decided_by  varchar(128),
    decided_at  timestamptz,
    note        varchar(1024),
    result      varchar(2048)
);
CREATE INDEX IF NOT EXISTS change_request_status ON cdc_meta.change_request (status, id DESC);

-- Sessions and sign-in failures shared by several replicas (only with --shared-sessions).
-- token_hash is the SHA-256 of the cookie token, so reading this table gives no usable cookie.
CREATE TABLE IF NOT EXISTS cdc_meta.web_session (
    token_hash  char(64)      PRIMARY KEY,
    user_name   varchar(128)  NOT NULL,
    role        varchar(16)   NOT NULL,
    source      varchar(16)   NOT NULL,
    created_at  timestamptz   NOT NULL DEFAULT clock_timestamp(),
    last_seen   timestamptz   NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE IF NOT EXISTS cdc_meta.login_failure (
    key         varchar(200)  PRIMARY KEY,   -- "user:<name>" or "ip:<address>"
    fails       integer       NOT NULL,
    last_at     timestamptz   NOT NULL
);

-- ---------------------------------------------------------------------------
-- Accounts. Replace the passwords.
-- ---------------------------------------------------------------------------
-- Doris Loader: read / add / change / delete settings; audit log insert + read only.
CREATE ROLE doris_loader LOGIN PASSWORD '<password>';
GRANT USAGE ON SCHEMA cdc_meta TO doris_loader;
GRANT SELECT, INSERT, UPDATE, DELETE ON cdc_meta.sync_table TO doris_loader;
GRANT SELECT, INSERT ON cdc_meta.audit_log TO doris_loader;
GRANT SELECT, INSERT, UPDATE ON cdc_meta.change_request TO doris_loader;
GRANT SELECT, INSERT, UPDATE, DELETE ON cdc_meta.web_session, cdc_meta.login_failure TO doris_loader;

-- Audit retention job (purge-audit): may only read and delete audit events.
CREATE ROLE doris_loader_retention LOGIN PASSWORD '<password>';
GRANT USAGE ON SCHEMA cdc_meta TO doris_loader_retention;
GRANT SELECT, DELETE ON cdc_meta.audit_log TO doris_loader_retention;

-- CDC runner: only reads the settings; cannot change them and cannot see the audit log.
CREATE ROLE cdc_runner_cfg LOGIN PASSWORD '<password>';
GRANT USAGE ON SCHEMA cdc_meta TO cdc_runner_cfg;
GRANT SELECT ON cdc_meta.sync_table TO cdc_runner_cfg;
