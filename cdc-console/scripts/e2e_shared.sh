#!/usr/bin/env bash
# Two replicas sharing one PostgreSQL: cdc-console --backend pg --shared-sessions
# on 127.0.0.1:18080 (A) and 127.0.0.1:18081 (B), PostgreSQL in the container doris-loader-pg-test.
# Accounts as in e2e_approval.sh. RESTART_A="command" (optional) restarts replica A for the
# "session survives a restart" check. Run from a scratch directory.
# WARNING: truncates cdc_meta.sync_table, audit_log, change_request, web_session, login_failure.
A=http://127.0.0.1:18080; B=http://127.0.0.1:18081
OA="Origin: $A"; OB="Origin: $B"
pass=0; failn=0
ok() { if [ "$2" = "$3" ]; then pass=$((pass+1)); echo "ok   $1"; else failn=$((failn+1)); echo "FAIL $1: got [$2] want [$3]"; fi; }
sql() { docker exec -e PGOPTIONS='-c search_path=cdc_meta' doris-loader-pg-test psql -U postgres -tAqF $'\t' -c "$1"; }
for t in sync_table audit_log change_request web_session login_failure; do sql "TRUNCATE TABLE $t"; done
login() { curl -s -o /dev/null -c "$2.jar" -H "Origin: $1" --data-urlencode "user=$2" --data-urlencode "password=${3:-pass-$2-123456}" $1/login -w '%{redirect_url}'; }
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }

ok "sign in on A"                    "$(login $A editor1)" "$A/"
ok "same cookie works on B"          "$(code -b editor1.jar $B/)" "200"
TOKEN=$(awk '$6 ~ /cdc_session/ {print $7}' editor1.jar)
ok "token stored only as a hash"     "$(sql "SELECT count(*) FROM web_session WHERE token_hash = '$TOKEN'")|$(sql "SELECT count(*) FROM web_session WHERE token_hash = encode(sha256('$TOKEN'::bytea), 'hex')")" "0|1"
curl -s -o /dev/null -b editor1.jar -H "$OB" -X POST $B/logout
ok "sign out on B ends it on A"      "$(code -b editor1.jar $A/)" "303"

for i in 1 2 3 4 5; do login $A viewer1 wrong >/dev/null; done
ok "5 failures on A lock on B"       "$(login $B viewer1)" "$B/login?err=locked"
ok "failures counted once per try"   "$(sql "SELECT fails FROM login_failure WHERE key = 'user:viewer1'")" "5"

ok "approver signs in on B"          "$(login $B approver1)" "$B/"
ok "admin signs in on A"             "$(login $A admin1)" "$A/"
login $A editor1 >/dev/null
# the same new table requested on both replicas at the same moment
new() { curl -s -o /dev/null -w '%{redirect_url}' -b editor1.jar -H "Origin: $1" --data-urlencode is_new=1 --data-urlencode name=ERP.RACE --data-urlencode enabled=1 --data-urlencode opt_uk_cols=ID --data-urlencode opt_retention_days=30 --data-urlencode updated_at= $1/save; }
new $A > ra.txt & new $B > rb.txt & wait
RA=$(sed -n 's|.*/requests/\([0-9]*\)?msg=submitted$|\1|p' ra.txt); RB=$(sed -n 's|.*/requests/\([0-9]*\)?msg=submitted$|\1|p' rb.txt)
ok "both requests stored, distinct ids" "$([ -n "$RA" ] && [ -n "$RB" ] && [ "$RA" != "$RB" ] && echo y)" "y"
# two approvers approve the same request on two replicas at once: it applies once
dec() { curl -s -o /dev/null -w '%{http_code}' -b "$2.jar" -H "Origin: $1" --data-urlencode decision=approve "$1/requests/$3/decide"; }
dec $B approver1 $RA > da.txt & dec $A admin1 $RA > db.txt & wait
ok "parallel approvals: one wins"    "$(printf '%s\n%s\n' "$(cat da.txt)" "$(cat db.txt)" | sort | tr '\n' ' ')" "303 400 "
ok "applied once"                    "$(sql "SELECT count(*) FROM audit_log WHERE action='create' AND target='ERP.RACE'")|$(sql "SELECT status FROM change_request WHERE id=$RA")" "1|applied"
ok "the other request is now stale"  "$(dec $B approver1 $RB)|$(sql "SELECT status FROM change_request WHERE id=$RB")" "303|failed"

if [ -n "$RESTART_A" ]; then
  login $A admin1 >/dev/null
  eval "$RESTART_A"
  ok "session survives a restart of A" "$(code -b admin1.jar $A/)" "200"
fi
echo "== $pass passed, $failn failed"
