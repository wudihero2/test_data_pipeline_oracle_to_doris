#!/usr/bin/env bash
# End-to-end checks of the approval flow: a cdc-console on 127.0.0.1:18080.
# Accounts admin1 / approver1 / editor1 / viewer1, password pass-<user>-123456.
# BACKEND=doris (default) or pg, as in e2e.sh. Run from a scratch directory (writes *.jar).
# WARNING: truncates cdc_meta.sync_table, audit_log and change_request.
U=http://127.0.0.1:18080; O="Origin: http://127.0.0.1:18080"
curl -s --retry 20 --retry-connrefused --retry-delay 1 -o /dev/null $U/healthz
pass=0; failn=0
ok() { if [ "$2" = "$3" ]; then pass=$((pass+1)); echo "ok   $1"; else failn=$((failn+1)); echo "FAIL $1: got [$2] want [$3]"; fi; }
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
login() { curl -s -o /dev/null -c "$1.jar" -H "$O" --data-urlencode "user=$1" --data-urlencode "password=pass-$1-123456" $U/login -w '%{redirect_url}'; }
BACKEND=${BACKEND:-doris}
if [ "$BACKEND" = pg ]; then
  sql() { docker exec -e PGOPTIONS='-c search_path=cdc_meta' doris-loader-pg-test psql -U postgres -tAqF $'\t' -c "$1"; }
  UPD="to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US')"
  jv() { sql "SELECT cfg->>'$1' FROM sync_table WHERE name='$2'"; }
else
  sql() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -r cdc_meta -e "$1"; }
  UPD='CAST(_doris_updated_at AS STRING)'
  jv() { sql "SELECT json_extract_string(cfg, '\$.$1') FROM sync_table WHERE name='$2'"; }
fi
sql "TRUNCATE TABLE sync_table"; sql "TRUNCATE TABLE audit_log"; sql "TRUNCATE TABLE change_request"
for u in admin1 approver1 editor1 viewer1; do ok "$u login" "$(login $u)" "$U/"; done

# a request answers with a redirect to /requests/<id>?msg=submitted; rid() prints the id
rid() { sed -n 's|.*/requests/\([0-9]*\)?msg=submitted$|\1|p'; }
save() { curl -s -o /dev/null -w '%{redirect_url}' -b "$1.jar" -H "$O" --data-urlencode "is_new=$2" --data-urlencode "name=$3" --data-urlencode enabled=1 --data-urlencode opt_uk_cols=ID --data-urlencode "opt_retention_days=$4" --data-urlencode "updated_at=$5" $U/save; }
decide() { curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -b "$1.jar" -H "$O" --data-urlencode "decision=$3" --data-urlencode "note=$4" "$U/requests/$2/decide"; }
status() { sql "SELECT status FROM change_request WHERE id = $1"; }
rows() { sql "SELECT count(*) FROM sync_table WHERE name='$1'"; }

ok "edit page button sends a request" "$(curl -s -b editor1.jar $U/new | grep -c '>送出申請</button>')" "1"
ok "menu has change requests"       "$(curl -s -b editor1.jar $U/ | grep -c 'href="/requests"')" "1"
ok "viewer: no requests page"       "$(code -b viewer1.jar $U/requests)" "403"
R1=$(save editor1 1 ERP.A 30 "" | rid)
ok "create becomes a request"       "$([ -n "$R1" ] && echo y)|$(rows ERP.A)|$(status $R1)" "y|0|pending"
ok "requests list shows it"         "$(curl -s -b approver1.jar $U/requests | grep -c "href=\"/requests/$R1\"")" "1"
ok "approver gets a review button"   "$(curl -s -b approver1.jar $U/requests | grep -c "btn-primary\" href=\"/requests/$R1\" data-modal>審核")|$(curl -s -b editor1.jar $U/requests | grep -c "btn-outline-primary\" href=\"/requests/$R1\" data-modal>檢視")" "1|1"
ok "request page shows the diff"    "$(curl -s -b approver1.jar $U/requests/$R1 | grep -c 'class="cc-d-add"')" "11"
ok "editor cannot approve"          "$(decide editor1 $R1 approve | cut -c1-3)" "403"
ok "viewer cannot approve"          "$(decide viewer1 $R1 approve | cut -c1-3)" "403"
ok "approver approves -> applied"   "$(decide approver1 $R1 approve 'looks good')|$(rows ERP.A)|$(status $R1)" "303 $U/requests/$R1?msg=applied|1|applied"
ok "approved twice refused"         "$(decide admin1 $R1 approve | cut -c1-3)" "400"
ok "audit: change by requester, approve by approver" "$(sql "SELECT action, user_name FROM audit_log WHERE action IN ('request','create','approve') ORDER BY action" | tr '\t\n' ': ')" "approve:approver1 create:editor1 request:editor1 "

# four eyes: an approver's own request needs someone else
V=$(sql "SELECT $UPD FROM sync_table WHERE name='ERP.A'")
R2=$(save approver1 0 ERP.A 60 "$V" | rid)
ok "own request: no approve button"  "$(curl -s -b approver1.jar $U/requests/$R2 | grep -c 'id="req-approve"')" "0"
ok "own request: approve refused"    "$(decide approver1 $R2 approve | cut -c1-3)" "403"
ok "admin approves it"               "$(decide admin1 $R2 approve | cut -c1-3)|$(jv retention_days ERP.A)" "303|60"

# two requests made against the same version: the second one is stale once the first applied
V=$(sql "SELECT $UPD FROM sync_table WHERE name='ERP.A'")
R3=$(save editor1 0 ERP.A 90 "$V" | rid); R4=$(save editor1 0 ERP.A 120 "$V" | rid)
ok "stale form version refused at submit" "$(curl -s -o /dev/null -w '%{http_code}' -b editor1.jar -H "$O" --data-urlencode is_new=0 --data-urlencode name=ERP.A --data-urlencode enabled=1 --data-urlencode opt_uk_cols=ID --data-urlencode opt_retention_days=7 --data-urlencode 'updated_at=2000-01-01 00:00:00' $U/save)" "400"
ok "first applies"                   "$(decide approver1 $R3 approve | cut -c1-3)|$(jv retention_days ERP.A)" "303|90"
ok "second fails, nothing written"   "$(decide approver1 $R4 approve)|$(status $R4)|$(jv retention_days ERP.A)" "303 $U/requests/$R4?msg=failed|failed|90"
ok "failed request explains why"     "$(curl -s -b editor1.jar $U/requests/$R4 | grep -c '在申請之後被修改過')" "1"

# reject and withdraw
R5=$(curl -s -o /dev/null -w '%{redirect_url}' -b editor1.jar -H "$O" -d name=ERP.A -d enabled=0 $U/toggle | rid)
ok "toggle becomes a request"        "$(status $R5)|$(sql "SELECT count(*) FROM sync_table WHERE name='ERP.A' AND enabled")" "pending|1"
ok "reject with a note"              "$(decide approver1 $R5 reject 'not now' | cut -c1-3)|$(status $R5)|$(sql "SELECT note FROM change_request WHERE id=$R5")" "303|rejected|not now"
R6=$(curl -s -o /dev/null -w '%{redirect_url}' -b editor1.jar -H "$O" -d name=ERP.A -d enabled=0 $U/toggle | rid)
ok "someone else cannot withdraw"    "$(decide approver1 $R6 withdraw | cut -c1-3)" "403"
ok "requester withdraws"             "$(decide editor1 $R6 withdraw | cut -c1-3)|$(status $R6)" "303|withdrawn"
ok "withdrawn cannot be approved"    "$(decide approver1 $R6 approve | cut -c1-3)" "400"

# delete (admin asks), import and restore also go through requests
ok "editor still cannot ask to delete" "$(code -b editor1.jar -H "$O" -d name=ERP.A $U/delete)" "403"
R7=$(curl -s -o /dev/null -w '%{redirect_url}' -b admin1.jar -H "$O" -d name=ERP.A $U/delete | rid)
ok "delete request applied"          "$(rows ERP.A)|$(decide approver1 $R7 approve | cut -c1-3)|$(rows ERP.A)" "1|303|0"
printf '%s' '{"tables":[{"name":"IMP.ONE","enabled":true,"cfg":{"uk_cols":["ID"],"retention_days":5}},{"name":"IMP.TWO","enabled":false,"cfg":{"uk_cols":["ID"],"retention_days":6}}]}' > appr.json
curl -s -o imp.html -b editor1.jar -H "$O" --data-urlencode step=preview --data-urlencode json@appr.json $U/import
TOKEN=$(grep -o 'name="token" value="[0-9a-f]*"' imp.html | sed 's/.*value="//; s/"//')
R8=$(curl -s -o /dev/null -w '%{redirect_url}' -b editor1.jar -H "$O" --data-urlencode step=apply --data-urlencode json@appr.json --data-urlencode "token=$TOKEN" $U/import | rid)
ok "import request holds both"       "$(rows IMP.ONE)|$(curl -s -b approver1.jar $U/requests/$R8 | grep -c 'cc-tone-change')" "0|2"
ok "import request applied"          "$(decide approver1 $R8 approve | cut -c1-3)|$(rows IMP.ONE)$(rows IMP.TWO)" "303|11"
AT=$(sql "SELECT $(if [ "$BACKEND" = pg ]; then echo "to_char(event_time AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US')"; else echo "CAST(event_time AS STRING)"; fi) FROM audit_log WHERE action='delete' AND target='ERP.A'")
R9=$(curl -s -o /dev/null -w '%{redirect_url}' -b editor1.jar -H "$O" --data-urlencode name=ERP.A --data-urlencode action=delete --data-urlencode "at=$AT" --data-urlencode side=before $U/restore | rid)
ok "restore request applied"         "$(rows ERP.A)|$(decide approver1 $R9 approve | cut -c1-3)|$(jv retention_days ERP.A)" "0|303|90"
ok "pending tab empty at the end"    "$(curl -s -b approver1.jar $U/requests | grep -c 'href="/requests/[0-9]')" "0"
ok "all tab lists every request"     "$(curl -s -b approver1.jar "$U/requests?status=all" | grep -o 'primary" href="/requests/[0-9]*"' | wc -l | tr -d ' ')" "9"
ok "account page: approver role"     "$(curl -s -b approver1.jar $U/account | grep -c '我的權限（核准者）')" "1"

echo "== $pass passed, $failn failed"
