#!/usr/bin/env bash
# SSO end to end: cdc-console on 127.0.0.1:18080 started with --oidc-issuer
# http://127.0.0.1:8180/realms/doris-loader --oidc-redirect http://127.0.0.1:18080/login/callback
# and the dev Keycloak of dev/keycloak (realm doris-loader-realm.json) on
# 127.0.0.1:8180. curl plays the browser, including Keycloak's login form.
# BACKEND=doris|pg as in e2e.sh. WARNING: truncates sync_table, audit_log and change_request.
U=http://127.0.0.1:18080; KC=http://127.0.0.1:8180; O="Origin: $U"
pass=0; failn=0
ok() { if [ "$2" = "$3" ]; then pass=$((pass+1)); echo "ok   $1"; else failn=$((failn+1)); echo "FAIL $1: got [$2] want [$3]"; fi; }
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
BACKEND=${BACKEND:-doris}
if [ "$BACKEND" = pg ]; then
  sql() { docker exec -e PGOPTIONS='-c search_path=cdc_meta' doris-loader-pg-test psql -U postgres -tAqF $'\t' -c "$1"; }
else
  sql() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -r cdc_meta -e "$1"; }
fi
sql "TRUNCATE TABLE sync_table"; sql "TRUNCATE TABLE audit_log"; sql "TRUNCATE TABLE change_request"

# kc_login USER: /login/sso -> Keycloak login form -> credentials -> back to /login/callback.
# Leaves the callback URL in cb.txt and prints where the callback sends the browser.
kc_login() {
  rm -f "$1.jar" "kc-$1.jar"
  local to page action
  to=$(curl -s -o /dev/null -w '%{redirect_url}' -c "$1.jar" $U/login/sso)
  page=$(curl -s -c "kc-$1.jar" -b "kc-$1.jar" "$to")
  action=$(grep -o 'action="[^"]*"' <<<"$page" | head -1 | sed 's/^action="//; s/"$//; s/&amp;/\&/g')
  curl -s -o /dev/null -w '%{redirect_url}' -b "kc-$1.jar" -c "kc-$1.jar" --data-urlencode "username=$1" --data-urlencode "password=pass-$1-123456" "$action" > cb.txt
  curl -s -o /dev/null -w '%{redirect_url}' -b "$1.jar" -c "$1.jar" "$(cat cb.txt)"
}

ok "login page has the SSO button"   "$(curl -s $U/login | grep -c 'href="/login/sso"')" "1"
TO=$(curl -s -o /dev/null -w '%{redirect_url}' -D sso.hdr $U/login/sso)
ok "SSO goes to Keycloak with PKCE"  "$(grep -c "^$KC/realms/doris-loader/protocol/openid-connect/auth?response_type=code&client_id=doris-loader&.*code_challenge_method=S256" <<<"$TO")" "1"
ok "temporary cookie HttpOnly, Lax"  "$(grep -ci 'set-cookie: cdc_oidc=[0-9a-f.]*; Path=/; HttpOnly; SameSite=Lax; Max-Age=600' sso.hdr)" "1"
ok "CSP allows Keycloak for sign-out" "$(curl -s -D - -o /dev/null $U/login | grep -ci "form-action 'self' $KC")" "1"

ok "bob (editor group) signs in"     "$(kc_login bob)" "$U/"
ok "bob is an editor, shown as SSO"  "$(curl -s -b bob.jar $U/account | grep -c '我的權限（編輯者）')|$(curl -s -b bob.jar $U/ | grep -c '編輯者 · SSO')" "1|1"
ok "audit: login from oidc"          "$(sql "SELECT source FROM audit_log WHERE action='login' AND user_name='bob'")" "oidc"
ok "callback cannot be replayed"     "$(curl -s -o /dev/null -w '%{redirect_url}' -b bob.jar "$(cat cb.txt)")" "$U/login?err=sso"
ok "dave (admin group) is admin"     "$(kc_login dave)|$(code -b dave.jar $U/audit)" "$U/|200"
ok "erin (no group) refused"         "$(kc_login erin)" "$U/login?err=norole"
ok "refusal is audited"              "$(sql "SELECT source FROM audit_log WHERE action='login_failed' AND user_name='erin'")" "oidc"
ok "refusal message shown"           "$(curl -s "$U/login?err=norole" | grep -c '沒有 Doris Loader 的角色')" "1"

# a callback whose state is not the one in this browser's cookie
rm -f x.jar; curl -s -o /dev/null -c x.jar $U/login/sso
ok "forged state refused"            "$(curl -s -o /dev/null -w '%{redirect_url}' -b x.jar "$U/login/callback?code=abc&state=0000")" "$U/login?err=sso"
ok "no sign-in cookie refused"       "$(curl -s -o /dev/null -w '%{redirect_url}' "$U/login/callback?code=abc&state=abc")" "$U/login?err=sso"
ok "provider error refused"          "$(curl -s -o /dev/null -w '%{redirect_url}' "$U/login/callback?error=access_denied")" "$U/login?err=sso"

# approval with SSO accounts: bob asks, carol (approver group) approves
R=$(curl -s -o /dev/null -w '%{redirect_url}' -b bob.jar -H "$O" --data-urlencode is_new=1 --data-urlencode name=SSO.T1 --data-urlencode enabled=1 --data-urlencode opt_uk_cols=ID --data-urlencode opt_retention_days=30 --data-urlencode updated_at= $U/save | sed -n 's|.*/requests/\([0-9]*\)?msg=submitted$|\1|p')
ok "carol (approver) signs in"       "$(kc_login carol)" "$U/"
ok "carol approves bob's request"    "$(curl -s -o /dev/null -w '%{redirect_url}' -b carol.jar -H "$O" --data-urlencode decision=approve $U/requests/$R/decide)" "$U/requests/$R?msg=applied"
ok "change logged as bob (oidc)"     "$(sql "SELECT user_name, source FROM audit_log WHERE action='create' AND target='SSO.T1'" | tr '\t' ' ')" "bob oidc"

LOGOUT=$(curl -s -o /dev/null -w '%{redirect_url}' -b bob.jar -H "$O" -X POST $U/logout)
ok "SSO sign-out goes to Keycloak"   "$(grep -c "^$KC/realms/doris-loader/protocol/openid-connect/logout?client_id=doris-loader&post_logout_redirect_uri=http%3A%2F%2F127.0.0.1%3A18080%2Flogin$" <<<"$LOGOUT")" "1"
ok "session gone after sign-out"     "$(code -b bob.jar $U/)" "303"
ok "local accounts still work"       "$(curl -s -o /dev/null -c a.jar -H "$O" --data-urlencode user=admin1 --data-urlencode password=pass-admin1-123456 $U/login -w '%{redirect_url}')" "$U/"

echo "== $pass passed, $failn failed"
