#!/usr/bin/env bash
# End-to-end checks against a running cdc-console on 127.0.0.1:18080 and the local Doris
# (docker container doris-fe). Needs accounts admin1 / approver1 / editor1 / viewer1 with passwords
# pass-<user>-123456. Every change is a change request; approver1 approves them (ap below). Run from a scratch directory (writes *.jar).
# BACKEND=pg runs the same checks against PostgreSQL.
# WARNING: truncates cdc_meta.sync_table, audit_log and change_request, and leaves editor1 locked for 15 minutes.
U=http://127.0.0.1:18080; O="Origin: http://127.0.0.1:18080"
curl -s --retry 20 --retry-connrefused --retry-delay 1 -o /dev/null $U/healthz
pass=0; failn=0
ok() { if [ "$2" = "$3" ]; then pass=$((pass+1)); echo "ok   $1"; else failn=$((failn+1)); echo "FAIL $1: got [$2] want [$3]"; fi; }
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
loc() { curl -s -o /dev/null -w '%{redirect_url}' "$@"; }
login() { curl -s -o /dev/null -c "$1.jar" -H "$O" --data-urlencode "user=$1" --data-urlencode "password=$2" $U/login -w '%{redirect_url}'; }
# BACKEND=doris (default; container doris-fe) or BACKEND=pg (container doris-loader-pg-test,
# the server started with --backend pg). Expected values that differ are written as B doris pg.
BACKEND=${BACKEND:-doris}
if [ "$BACKEND" = pg ]; then
  sql() { docker exec -e PGOPTIONS='-c search_path=cdc_meta' doris-loader-pg-test psql -U postgres -tAqF $'\t' -c "$1"; }
  CFG='cfg::text'; EN='enabled::int'; UPD="to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US')"
else
  sql() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -r cdc_meta -e "$1"; }
  CFG='CAST(cfg AS STRING)'; EN='enabled'; UPD='CAST(_doris_updated_at AS STRING)'
fi
B() { if [ "$BACKEND" = pg ]; then printf '%s' "$2"; else printf '%s' "$1"; fi; }
sql "TRUNCATE TABLE sync_table"
sql "TRUNCATE TABLE audit_log"
sql "TRUNCATE TABLE change_request"

ok "no session -> login"            "$(loc $U/)"                                  "$U/login"
ok "wrong password"                 "$(login viewer1 nope)"                        "$U/login?err=bad"
ok "unknown user same message"      "$(login ghost nope)"                          "$U/login?err=bad"
ok "admin login"                    "$(login admin1 pass-admin1-123456)"            "$U/"
ok "editor login"                   "$(login editor1 pass-editor1-123456)"          "$U/"
ok "viewer login"                   "$(login viewer1 pass-viewer1-123456)"          "$U/"
ok "approver login"                 "$(login approver1 pass-approver1-123456)"      "$U/"

# A write answers with a redirect to /requests/<id>?msg=submitted. ap (a filter) approves that
# request as approver1 and prints "<code> <result>" (result: applied | failed), or just the
# result when the input had no status code; an answer that is not a request passes unchanged.
ap() {
  local r id d; r=$(cat)
  id=$(sed -n 's|.*/requests/\([0-9]*\)?msg=submitted$|\1|p' <<<"$r")
  if [ -z "$id" ]; then printf '%s' "$r"; return; fi
  d=$(curl -s -o /dev/null -w '%{redirect_url}' -b approver1.jar -H "$O" --data-urlencode decision=approve "$U/requests/$id/decide")
  case "$r" in *' '*) printf '%s %s' "${r%% *}" "${d##*msg=}" ;; *) printf '%s' "${d##*msg=}" ;; esac
}

# form fields: is_new, name, enabled (present = on), opt_<key> (present = on), updated_at
# UK columns and retention days are required: new() sends ID / 30 unless the extra args give others
new() { curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -b "$1.jar" -H "$O" --data-urlencode is_new=1 --data-urlencode "name=$2" --data-urlencode enabled=1 ${3:---data-urlencode opt_uk_cols=ID --data-urlencode opt_retention_days=30} --data-urlencode updated_at= $U/save; }
jv() { sql "SELECT $(B "json_extract_string(cfg, '\$.$1')" "cfg->>'$1'") FROM sync_table WHERE name='$2'"; }
ok "create without UK refused"      "$(new editor1 ERP.NOUK '--data-urlencode opt_uk_cols= --data-urlencode opt_retention_days=30' | cut -c1-3)" "400"
ok "create with bad UK refused"     "$(new editor1 ERP.BADUK '--data-urlencode opt_uk_cols=A;DROP --data-urlencode opt_retention_days=30' | cut -c1-3)" "400"
ok "retention 0 refused"            "$(new editor1 ERP.BADDAYS '--data-urlencode opt_uk_cols=ID --data-urlencode opt_retention_days=0' | cut -c1-3)" "400"
ok "editor create (ignore delete on)" "$(new editor1 ERP.ORDERS '--data-urlencode opt_ignore_delete=1 --data-urlencode opt_uk_cols=ORDER_ID,LINE_NO --data-urlencode opt_retention_days=30' | ap)" "303 applied"
ok "create duplicate refused"       "$(new editor1 ERP.ORDERS | cut -c1-3)"          "400"
ok "injection in name refused"      "$(new editor1 "ERP.X' OR '1'='1" | cut -c1-3)"  "400"
ok "viewer cannot create"           "$(new viewer1 ERP.Y | cut -c1-3)"               "403"
ok "viewer cannot open /new"        "$(code -b viewer1.jar $U/new)"                  "403"
ok "option stored in cfg"           "$(jv ignore_delete ERP.ORDERS)"                 "$(B 1 true)"
ok "UK columns stored as array"     "$(jv uk_cols ERP.ORDERS | tr -d ' ')"           '["ORDER_ID","LINE_NO"]'
ok "retention days stored"          "$(jv retention_days ERP.ORDERS)"                "30"
ok "model stored"                   "$(jv model ERP.ORDERS)"                         "unique"
ok "create with option off"         "$(new editor1 ERP.ITEMS | ap)"              "303 applied"
ok "option off stored"              "$(jv ignore_delete ERP.ITEMS)"                  "$(B 0 false)"
ok "retention required"             "$(new editor1 ERP.NODAYS '--data-urlencode opt_uk_cols=ID --data-urlencode opt_retention_days=' | cut -c1-3)" "400"
ok "retention over a year refused"  "$(new editor1 ERP.LONGDAYS '--data-urlencode opt_uk_cols=ID --data-urlencode opt_retention_days=366' | cut -c1-3)" "400"
# a key the form does not know (written by someone else) must survive a save; also used for the XSS check
sql "INSERT INTO sync_table (name, enabled, cfg) VALUES ('HR.EMP', false, '{\"extra\":\"<script>alert(1)</script>\",\"ignore_delete\":true}')"

PAGE=$(curl -s -b viewer1.jar "$U/table?name=HR.EMP")
ok "script tag never in page"       "$(curl -s -b viewer1.jar $U/ | grep -c '<script>alert'; grep -c '<script>alert' <<<"$PAGE")" "$(printf '0\n0')"
ok "list shows option as yes"       "$(curl -s -b viewer1.jar $U/ | grep -c 'cc-yes-pill')" "2"
ok "edit page switch is on"         "$(grep -c 'name="opt_ignore_delete" value="1" checked' <<<"$PAGE")" "1"
ok "viewer sees no save button"     "$(grep -c '>儲存<' <<<"$PAGE")"                 "0"
ok "viewer list has no new button"        "$(curl -s -b viewer1.jar $U/ | grep -c 'href="/new"')" "0"
ok "editor list has the new button"   "$(curl -s -b editor1.jar $U/ | grep -c 'href="/new"')" "1"

TS=$(sql "SELECT $UPD FROM sync_table WHERE name='HR.EMP'")
upd() { curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -b editor1.jar -H "$O" --data-urlencode is_new=0 --data-urlencode name=HR.EMP --data-urlencode opt_uk_cols=EMP_ID --data-urlencode opt_retention_days=30 $1 --data-urlencode "updated_at=$2" $U/save; }
ok "update with current version"    "$(upd '--data-urlencode enabled=1' "$TS" | ap)" "303 applied"
ok "update kept the unknown key"    "$(jv extra HR.EMP)|$(jv ignore_delete HR.EMP)|$(sql "SELECT $EN FROM sync_table WHERE name='HR.EMP'")" "<script>alert(1)</script>|$(B 0 false)|1"
ok "update with stale version"      "$(upd '--data-urlencode opt_ignore_delete=1' "$TS" | cut -c1-3)" "400"
ok "stale update did not apply"     "$(sql "SELECT $(B "json_extract(cfg, '\$.ignore_delete')" "cfg->>'ignore_delete'") FROM sync_table WHERE name='HR.EMP'")" "$(B 0 false)"

ok "editor toggle"                  "$(loc -b editor1.jar -H "$O" -d name=ERP.ORDERS -d enabled=1 $U/toggle | ap)" "applied"
ok "viewer toggle refused"          "$(code -b viewer1.jar -H "$O" -d name=ERP.ORDERS -d enabled=0 $U/toggle)" "403"
ok "editor delete refused"          "$(code -b editor1.jar -H "$O" -d name=ERP.ORDERS $U/delete)" "403"
ok "POST without Origin refused"    "$(code -b admin1.jar -d name=ERP.ORDERS $U/delete)" "403"
ok "POST from other site refused"   "$(code -b admin1.jar -H 'Origin: http://evil.example' -d name=ERP.ORDERS $U/delete)" "403"
ok "admin delete"                   "$(loc -b admin1.jar -H "$O" -d name=ERP.ORDERS $U/delete | ap)" "applied"
ok "row gone"                       "$(sql "SELECT count(*) FROM sync_table WHERE name='ERP.ORDERS'")" "0"

H=$(curl -s -D - -o /dev/null -b viewer1.jar $U/)
ok "CSP header"                     "$(grep -ci "^content-security-policy: default-src 'self'" <<<"$H")" "1"
ok "no-store on pages"              "$(grep -ci '^cache-control: no-store' <<<"$H")" "1"
ok "frame deny"                     "$(grep -ci '^x-frame-options: DENY' <<<"$H")"   "1"
C=$(curl -s -D - -o /dev/null -H "$O" --data-urlencode user=viewer1 --data-urlencode password=pass-viewer1-123456 $U/login | grep -i '^set-cookie')
ok "cookie HttpOnly+Strict"         "$(grep -c 'HttpOnly; SameSite=Strict' <<<"$C")" "1"
ok "static css served"              "$(code $U/static/bootstrap.min.css)"            "200"
ok "unknown static 404"             "$(code $U/static/..%2Fsrc%2Fmain.rs)"           "404"

# list: filter and sort (rows now: ERP.ITEMS on/no, HR.EMP on/no -- after the update above)
sql "INSERT INTO sync_table (name, enabled, cfg) VALUES ('AAA.OFF', false, '{\"ignore_delete\":true}'), ('ZZZ.ON', true, '{\"ignore_delete\":false}')"
names() { curl -s -b viewer1.jar "$U/$1" | grep -o 'class="cc-name">[^<]*' | sed 's/.*>//' | tr '\n' ' '; }
ok "list: default sort by name"     "$(names '')"                                   "AAA.OFF ERP.ITEMS HR.EMP ZZZ.ON "
ok "list: sort name desc"           "$(names '?sort=name&dir=desc')"                "ZZZ.ON HR.EMP ERP.ITEMS AAA.OFF "
ok "list: filter status off"        "$(names '?status=off')"                         "AAA.OFF "
ok "list: filter option yes"        "$(names '?opt_ignore_delete=yes')"              "AAA.OFF "
ok "list: filter name contains"     "$(names '?name=erp')"                           "ERP.ITEMS "
ok "list: filter + sort together"   "$(names '?status=on&sort=name&dir=desc')"      "ZZZ.ON HR.EMP ERP.ITEMS "
ok "list: future date filter empty" "$(names '?from=2999-01-01')"                    ""
ok "list: bad sort falls back"      "$(names '?sort=x;DROP&dir=up')"                 "AAA.OFF ERP.ITEMS HR.EMP ZZZ.ON "
sql "UPDATE sync_table SET cfg = '{\"uk_cols\":[\"Z1\"],\"retention_days\":7}' WHERE name = 'ZZZ.ON'"
ok "list: filter days text"         "$(names '?opt_retention_days=7')"              "ZZZ.ON "
ok "list: filter UK columns text"   "$(names '?opt_uk_cols=z1')"                     "ZZZ.ON "
ok "list: sort by days (forever last)" "$(names '?sort=opt_retention_days&dir=asc' | cut -d' ' -f1)" "ZZZ.ON"
ok "list: header shows sort arrow"  "$(curl -s -b viewer1.jar "$U/?sort=updated&dir=desc" | grep -c 'aria-sort="descending"')" "1"

ok "audit: create stored"   "$(sql "SELECT count(*) FROM audit_log WHERE action='create' AND user_name='editor1' AND target='ERP.ORDERS'")" "1"
ok "audit: update keeps before/after" "$(sql "SELECT $(B "json_extract(before_cfg, '\$.cfg.ignore_delete'), json_extract(after_cfg, '\$.cfg.ignore_delete'), json_extract(after_cfg, '\$.enabled')" "before_cfg#>>'{cfg,ignore_delete}', after_cfg#>>'{cfg,ignore_delete}', after_cfg->>'enabled'") FROM audit_log WHERE action='update' AND target='HR.EMP'")" "$(B "$(printf '1\tfalse\ttrue')" "$(printf 'true\tfalse\ttrue')")"
ok "audit: failed login recorded"   "$(sql "SELECT count(*) FROM audit_log WHERE action='login_failed' AND user_name='ghost'")" "1"
ok "audit: delete recorded"         "$(sql "SELECT count(*) FROM audit_log WHERE action='delete' AND user_name='admin1'")" "1"
ok "audit page: viewer refused"     "$(code -b viewer1.jar $U/audit)"               "403"
ok "audit page: editor refused"     "$(code -b editor1.jar $U/audit)"               "403"
ok "audit page: admin sees deletes" "$(curl -s -b admin1.jar "$U/audit?action=delete" | grep -c 'cc-tone-danger" title="delete"')" "1"
ok "audit page: git diff of update" "$(curl -s -b admin1.jar "$U/audit?action=update&target=HR.EMP" | grep -c 'class="cc-d-del"\|class="cc-d-add"')" "9"
ok "audit page: sort by user asc"   "$(curl -s -b admin1.jar "$U/audit?sort=user&dir=asc" | grep -o '<td class="fw-semibold">[a-z0-9]*' | head -1 | sed 's/.*>//')" "admin1"
ok "audit page: filter by ip"       "$(curl -s -b admin1.jar "$U/audit?ip=10.9.9.9" | grep -c 'cc-tone ')" "0"
# pagination: 130 extra events from one user
VALS=$(for i in $(seq 1 130); do printf "%s('login','pager','10.0.0.1','local')" "$([ "$i" -gt 1 ] && echo ,)"; done)
sql "INSERT INTO audit_log (action, user_name, client_ip, source) VALUES $VALS"
pg() { curl -s -b admin1.jar "$U/audit?user=pager&$1"; }
ok "pager: first page range"        "$(pg '' | grep -o '第 1–50 筆，共 130 筆' | head -1)"       "第 1–50 筆，共 130 筆"
ok "pager: page 2"                  "$(pg 'page=2' | grep -o '第 51–100 筆' | head -1)"          "第 51–100 筆"
ok "pager: rows on last page"       "$(pg 'page=3' | grep -c 'cc-tone ')"                        "30"
ok "pager: page past the end"       "$(pg 'page=99' | grep -o '第 101–130 筆' | head -1)"        "第 101–130 筆"
ok "pager: size 25 -> 6 pages"      "$(pg 'size=25' | grep -o 'max="[0-9]*"' | head -1)"         'max="6"'
ok "pager: bad size falls back"     "$(pg 'size=7' | grep -c 'cc-tone ')"                        "50"
ok "pager: links keep the filter"   "$(pg '' | grep -o 'href="/audit?user=pager[^"]*page=2"' | head -1 | grep -c 'user=pager')" "1"
ok "audit page: bad filter ignored" "$(code -b admin1.jar "$U/audit?from=2026-01-01'%20OR%201=1&action=x")" "200"

ok "stored time is UTC"             "$(sql "$(B "SELECT abs(timestampdiff(SECOND, max(event_time), utc_timestamp())) < 120 FROM audit_log" "SELECT (abs(extract(epoch FROM now() - max(event_time))) < 120)::int FROM audit_log")")" "1"
ok "tz switch sets cookie"         "$(curl -s -D - -o /dev/null -H "Referer: $U/" "$U/tz?tz=America/New_York" | grep -ci '^set-cookie: tz=America%2FNew_York')" "1"
ok "tz switch rejects unknown zone" "$(code "$U/tz?tz=Mars/Base")"                "404"
TSU=$(sql "$(B "SELECT CAST(max(event_time) AS STRING)" "SELECT to_char(max(event_time) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')") FROM audit_log WHERE action='delete'")
TSL=$(sql "$(B "SELECT CAST(CONVERT_TZ(max(event_time), '+00:00', 'Asia/Tokyo') AS STRING)" "SELECT to_char(max(event_time) AT TIME ZONE 'Asia/Tokyo', 'YYYY-MM-DD HH24:MI:SS')") FROM audit_log WHERE action='delete'")
ok "page shows chosen zone"        "$(curl -s -b admin1.jar -b 'tz=Asia%2FTokyo' "$U/audit?action=delete" | grep -c "${TSL:0:19}")" "1"
ok "UTC zone shows stored value"   "$(curl -s -b admin1.jar -b 'tz=UTC' "$U/audit?action=delete" | grep -c "${TSU:0:19}")" "1"

# JSON export / import (rows now: AAA.OFF without UK or days, ERP.ITEMS, HR.EMP with an extra key, ZZZ.ON)
EXP=$(curl -s -D exp.hdr -b viewer1.jar $U/export)
ok "export: viewer may download"    "$(grep -ci '^content-disposition: attachment; filename="doris-loader-' exp.hdr)" "1"
ok "export: every table, format tag" "$(python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["format"], len(d["tables"]))' <<<"$EXP")" "doris-loader/v1 4"
ok "export: no keys the page does not own" "$(grep -c 'extra\|model' <<<"$EXP")" "0"
imp() { curl -s -o imp.html -w '%{http_code}' -b "$1.jar" -H "$O" --data-urlencode "step=$2" --data-urlencode "json@$3" ${4:+--data-urlencode "token=$4"} $U/import; }
printf '%s' "$EXP" > exp.json
ok "import: viewer refused"         "$(imp viewer1 preview exp.json)"               "403"
ok "import: viewer has no page"     "$(code -b viewer1.jar $U/import)"              "403"
ok "import: row without UK reported" "$(imp editor1 preview exp.json)|$(grep -o '第 1 筆（AAA.OFF）' imp.html | wc -l | tr -d ' ')" "400|2"
# drop AAA.OFF, change ZZZ.ON to 14 days, add NEW.T1; ERP.ITEMS and HR.EMP stay the same
python3 -c '
import json,sys
d=json.load(open("exp.json")); d["tables"]=[t for t in d["tables"] if t["name"]!="AAA.OFF"]
for t in d["tables"]:
    if t["name"]=="ZZZ.ON": t["cfg"]["retention_days"]=14
d["tables"].append({"name":"NEW.T1","enabled":False,"cfg":{"uk_cols":["K1","K2"],"retention_days":90,"ignore_delete":True}})
json.dump(d,open("imp.json","w"))'
ok "import: preview"                "$(imp editor1 preview imp.json)|$(grep -o 'cc-stat-value">[0-9]*' imp.html | sed 's/.*>//' | tr '\n' ' ')" "200|1 1 2 "
ok "import: preview writes nothing" "$(sql "SELECT count(*) FROM sync_table WHERE name='NEW.T1'")" "0"
TOKEN=$(grep -o 'name="token" value="[0-9a-f]*"' imp.html | sed 's/.*value="//; s/"//')
ok "import: stale token re-previews" "$(imp editor1 apply imp.json 0000000000000000)|$(grep -c 'alert-warning' imp.html)|$(sql "SELECT count(*) FROM sync_table WHERE name='NEW.T1'")" "200|1|0"
ok "import: apply"                  "$(curl -s -o /dev/null -w '%{redirect_url}' -b editor1.jar -H "$O" --data-urlencode step=apply --data-urlencode json@imp.json --data-urlencode "token=$TOKEN" $U/import | ap)" "applied"
ok "import: new row stored"         "$(jv retention_days NEW.T1)|$(jv uk_cols NEW.T1 | tr -d ' ')|$(jv model NEW.T1)|$(sql "SELECT $EN FROM sync_table WHERE name='NEW.T1'")" '90|["K1","K2"]|unique|0'
ok "import: changed row stored"     "$(jv retention_days ZZZ.ON)"                   "14"
ok "import: extra key kept, others untouched" "$(jv extra HR.EMP)|$(sql "SELECT count(*) FROM sync_table WHERE name='AAA.OFF'")" "<script>alert(1)</script>|1"
ok "import: audit per table, as the requester" "$(sql "SELECT action FROM audit_log WHERE user_name='editor1' AND target IN ('NEW.T1','ZZZ.ON') ORDER BY action, target" | tr '\n' ' ')" "create update "
ok "import: same file again = nothing to do" "$(imp editor1 preview imp.json)|$(grep -c 'import-apply' imp.html)" "200|0"
printf '%s' '{"tables":[{"name":"A.B","enabled":"true","cfg":{"uk_cols":"ID","retention_days":"30","uk_col":1}}]}' > bad.json
ok "import: wrong types + typo all reported" "$(imp editor1 preview bad.json)|$(grep -o '<li>第 1 筆' imp.html | wc -l | tr -d ' ')" "400|4"
printf '{"tables": [' > bad.json
ok "import: broken JSON"            "$(imp editor1 preview bad.json)|$(grep -c '不是合法的 JSON' imp.html)" "400|1"

# history and restore (ZZZ.ON was 7 days before the import made it 14; ERP.ORDERS was deleted)
H=$(curl -s -b viewer1.jar "$U/table/history?name=ZZZ.ON")
ok "history: viewer sees changes"   "$(grep -c 'cc-tone-change' <<<"$H")|$(grep -c 'action="/restore"' <<<"$H")" "1|0"
H=$(curl -s -b editor1.jar "$U/table/history?name=ZZZ.ON")
AT=$(grep -o 'name="at" value="[^"]*"' <<<"$H" | head -1 | sed 's/.*value="//; s/"//')
rst() { curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -b "$1.jar" -H "$O" --data-urlencode "name=$2" --data-urlencode "action=$3" --data-urlencode "at=$4" --data-urlencode "side=$5" $U/restore; }
ok "restore: viewer refused"        "$(rst viewer1 ZZZ.ON update "$AT" before | cut -c1-3)" "403"
ok "restore: bad time refused"      "$(rst editor1 ZZZ.ON update "x' OR 1=1" before | cut -c1-3)" "400"
ok "restore: unknown event"         "$(rst editor1 ZZZ.ON update 2000-01-01 00:00:00 before | cut -c1-3)" "400"
ok "restore: version before import" "$(rst editor1 ZZZ.ON update "$AT" before | ap)|$(jv retention_days ZZZ.ON)" "303 applied|7"
ok "restore: same version again"    "$(rst editor1 ZZZ.ON update "$AT" before)" "303 $U/table?name=ZZZ.ON&msg=restore_same"
ok "restore: audited with before/after" "$(sql "SELECT $(B "json_extract(before_cfg, '\$.cfg.retention_days'), json_extract(after_cfg, '\$.cfg.retention_days')" "before_cfg#>>'{cfg,retention_days}', after_cfg#>>'{cfg,retention_days}'") FROM audit_log WHERE action='restore' AND target='ZZZ.ON'")" "$(printf '14\t7')"
ok "restore: back to the import's version" "$(rst editor1 ZZZ.ON update "$AT" after | ap)|$(jv retention_days ZZZ.ON)" "303 applied|14"
H=$(curl -s -b editor1.jar "$U/table/history?name=ERP.ORDERS")
ok "history: deleted table noted"   "$(grep -c 'alert-warning' <<<"$H")" "1"
ATD=$(sql "SELECT $(B "CAST(event_time AS STRING)" "to_char(event_time AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US')") FROM audit_log WHERE action='delete' AND target='ERP.ORDERS'")
ok "restore: deleted table re-created" "$(rst editor1 ERP.ORDERS delete "$ATD" before | ap)|$(jv uk_cols ERP.ORDERS | tr -d ' ')|$(jv ignore_delete ERP.ORDERS)|$(sql "SELECT $EN FROM sync_table WHERE name='ERP.ORDERS'")" "303 applied|[\"ORDER_ID\",\"LINE_NO\"]|$(B 1 true)|1"
ok "toggle keeps before/after"      "$(sql "SELECT count(*) FROM audit_log WHERE action='enable' AND target='ERP.ORDERS' AND before_cfg IS NOT NULL AND after_cfg IS NOT NULL")" "1"
ATH=$(sql "SELECT $(B "CAST(event_time AS STRING)" "to_char(event_time AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US')") FROM audit_log WHERE action='update' AND target='HR.EMP'")
ok "restore: version failing today's checks" "$(rst editor1 HR.EMP update "$ATH" before | cut -c1-3)|$(jv retention_days HR.EMP)" "400|30"
ok "audit page links to history"    "$(curl -s -b admin1.jar "$U/audit?action=restore" | grep -c 'href="/table/history?name=')" "3"

ok "default language Chinese"      "$(curl -s $U/login | grep -c '系統登入')"            "1"
ok "Accept-Language en -> English" "$(curl -s -H 'Accept-Language: en-US,en;q=0.9' $U/login | grep -c '>Sign in</h2>')" "1"
ok "lang switch sets cookie"       "$(curl -s -D - -o /dev/null -H "Referer: $U/account" $U/lang/en | grep -ci '^set-cookie: lang=en')" "1"
ok "lang switch goes back"         "$(loc -H "Referer: $U/account" $U/lang/en)"   "$U/account"
ok "lang switch no open redirect"  "$(loc -H 'Referer: http://evil.example/x' $U/lang/en)" "$U/"
ok "cookie beats Accept-Language"  "$(curl -s -b 'lang=zh-TW' -H 'Accept-Language: en' $U/login | grep -c '系統登入')" "1"
ok "English error page"            "$(curl -s -b viewer1.jar -b 'lang=en' $U/new | grep -c 'Your role is not allowed')" "1"
ok "account page shows own perms"   "$(curl -s -b viewer1.jar $U/account | grep -c '我的權限（檢視者）')" "1"
ok "account: viewer sees no other roles" "$(curl -s -b viewer1.jar $U/account | grep -c '管理者\|編輯者')" "0"
ok "account: admin sees every role" "$(curl -s -b admin1.jar $U/account | grep -o '<th class="text-center[^"]*">[^<]*' | sed 's/.*>//' | tr '\n' ' ')" "檢視者 編輯者 核准者 管理者 "
ok "sidebar on pages"              "$(curl -s -b viewer1.jar $U/ | grep -c 'id="cc-sidebar"')" "1"
ok "tour button and steps"        "$(curl -s -b editor1.jar $U/ | grep -c 'data-tour-start')|$(curl -s -b editor1.jar $U/ | grep -o 'data-tour="[0-9]*"' | sort -u | wc -l | tr -d ' ')|$(curl -s $U/login | grep -c 'data-tour-start')" "1|7|0"

curl -s -o /dev/null -b viewer1.jar -H "$O" -X POST $U/logout
ok "old cookie after logout"        "$(loc -b viewer1.jar $U/)"                     "$U/login"

for i in 1 2 3 4 5; do login editor1 wrong >/dev/null; done
ok "locked after 5 failures"        "$(login editor1 pass-editor1-123456)"          "$U/login?err=locked"
ok "other account, same IP, still ok" "$(login admin1 pass-admin1-123456)"          "$U/"

echo "== $pass passed, $failn failed"
