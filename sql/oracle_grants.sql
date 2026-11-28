-- Run as SYSDBA (the *-fast impls split work by ROWID ranges read from the extent map):
--   docker exec -i oracle sqlplus -s / as sysdba < sql/oracle_grants.sql
ALTER SESSION SET CONTAINER = FREEPDB1;
GRANT SELECT ON sys.dba_extents TO app;
GRANT SELECT ON sys.dba_objects TO app;
EXIT
