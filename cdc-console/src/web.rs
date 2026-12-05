//! Routes, the login check, role checks and the security headers.

use crate::audit::Fallback;
use crate::auth::{AuthSource, Identity, LoginLimiter, Role, Sessions, local};
use crate::diff;
use crate::store::{AUDIT_ACTIONS, AUDIT_SORTS, AuditFilter, AuditRow, Store, SyncRow, valid_date, valid_name};
use crate::i18n::{self, Lang, Texts, t};
use crate::meta::{MetaSource, TableMeta};
use crate::options::{self, Group, Kind, OPTIONS, Val};
use crate::transfer::{self, Change};
use askama::Template;
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;

pub struct App {
    /// Doris or PostgreSQL (--backend)
    pub store: Box<dyn Store>,
    /// Oracle dictionary lookups for the edit page (None = not configured)
    pub meta: Option<Box<dyn MetaSource>>,
    pub sessions: Sessions,
    /// per user name: a few wrong passwords lock that account for a while
    pub user_limiter: LoginLimiter,
    /// per client IP, with a much higher limit: many people can share one IP (NAT, proxy),
    /// so one person's typos must not lock everyone; this only stops one IP trying many accounts
    pub ip_limiter: LoginLimiter,
    pub verifier: local::Verifier,
    /// where audit events go when the Doris insert fails
    pub audit_fallback: Fallback,
    /// one write at a time: "does the name exist" + INSERT must not interleave
    pub write_lock: tokio::sync::Mutex<()>,
    pub cookie_secure: bool,
    pub trust_proxy: bool,
}

impl App {
    /// `__Host-` makes the browser refuse the cookie unless it is Secure, Path=/ and has no Domain.
    fn cookie_name(&self) -> &'static str {
        if self.cookie_secure { "__Host-cdc_session" } else { "cdc_session" }
    }
    fn secure_attr(&self) -> &'static str {
        if self.cookie_secure { "; Secure" } else { "" }
    }
}

type St = State<Arc<App>>;

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(list))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .route("/table", get(view_table))
        .route("/new", get(new_table))
        .route("/save", post(save))
        .route("/toggle", post(toggle))
        .route("/delete", post(delete))
        .route("/account", get(account))
        .route("/audit", get(audit_page))
        .route("/export", get(export_json))
        .route("/import", get(import_page).post(import_post))
        .route("/oracle/meta", get(oracle_meta))
        .route("/lang/{code}", get(set_lang))
        .route("/tz", get(set_tz))
        .route("/static/{file}", get(static_file))
        .route("/healthz", get(|| async { "ok" }))
        .layer(middleware::from_fn(same_origin_posts))
        .layer(middleware::from_fn(security_headers))
        // outermost: everything inside, error pages included, knows the language
        .layer(middleware::from_fn(i18n::middleware))
        .with_state(app)
}

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// set at start-up when an Oracle connection for the metadata lookup is configured
pub static ORACLE_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

const CSS_BOOTSTRAP: &[u8] = include_bytes!("../static/bootstrap.min.css");
const JS_BOOTSTRAP: &[u8] = include_bytes!("../static/bootstrap.bundle.min.js");
const CSS_APP: &[u8] = include_bytes!("../static/app.css");
const JS_APP: &[u8] = include_bytes!("../static/app.js");
const FAVICON: &[u8] = include_bytes!("../static/favicon.svg");

/// Hash of every static file, appended to their URLs as `?v=...`: a new build with changed
/// CSS / JS gets new URLs, so browsers never mix new pages with a cached old stylesheet.
pub fn asset_ver() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for f in [CSS_BOOTSTRAP, JS_BOOTSTRAP, CSS_APP, JS_APP, FAVICON] {
            f.hash(&mut h);
        }
        format!("{:012x}", h.finish() & 0xffff_ffff_ffff)
    })
}

/// Shown in the header on every page, e.g. 正式環境 / 測試環境 (from --env-label).
pub static ENV_LABEL: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn env_label() -> &'static str {
    ENV_LABEL.get().map(String::as_str).unwrap_or("")
}

/// Production gets a red label, anything else amber.
pub fn env_is_prod() -> bool {
    let l = env_label().to_lowercase();
    l.contains("prod") || l.contains("正式")
}

// ---------------------------------------------------------------------------------------------
// errors

pub enum AppError {
    /// not logged in (or session expired): go to the login page
    Login,
    Forbidden,
    NotFound,
    BadRequest(String),
    Internal(String),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            AppError::Login => return Redirect::to("/login").into_response(),
            AppError::Forbidden => (StatusCode::FORBIDDEN, t().err_forbidden.to_string()),
            AppError::NotFound => (StatusCode::NOT_FOUND, t().err_not_found.to_string()),
            AppError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            AppError::Internal(m) => {
                eprintln!("error: {m}");
                (StatusCode::INTERNAL_SERVER_ERROR, m)
            }
        };
        (status, page(ErrorPage { t: t(), nav: None, active: "", status: status.as_u16(), msg })).into_response()
    }
}

fn page<T: Template>(tpl: T) -> Response {
    match tpl.render() {
        Ok(s) => Html(s).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("template: {e}")).into_response(),
    }
}

/// Runs blocking work (Doris, argon2) off the async threads, keeping the request's language.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, AppError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(AppError::Internal)
}

// ---------------------------------------------------------------------------------------------
// who is calling

/// Extractor: the logged-in user. Missing / expired session -> redirect to /login.
pub struct Me {
    id: Identity,
    token: String,
    ip: String,
}

impl Me {
    fn require(&self, role: Role) -> Result<(), AppError> {
        if self.id.role >= role { Ok(()) } else { Err(AppError::Forbidden) }
    }
    fn can(&self, role: Role) -> bool {
        self.id.role >= role
    }
    fn nav(&self) -> Nav {
        let initial = self.id.user.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        Nav { tz: i18n::tz(), user: self.id.user.clone(), initial, role_label: t().role(self.id.role), sso: matches!(self.id.source, AuthSource::Oidc), can_edit: self.can(Role::Editor), is_admin: self.can(Role::Admin) }
    }
    async fn audit(&self, app: &Arc<App>, action: &str, name: &str, before: Option<Value>, after: Option<Value>) {
        audit(app, Event { action, user: &self.id.user, ip: &self.ip, source: self.id.source, target: Some(name), before, after }).await;
    }
    /// one "import" event with the counts (the per-table changes are logged as create / update)
    async fn audit_summary(&self, app: &Arc<App>, counts: Value) {
        audit(app, Event { action: "import", user: &self.id.user, ip: &self.ip, source: self.id.source, target: None, before: None, after: Some(counts) }).await;
    }
}

pub struct Event<'a> {
    action: &'a str,
    user: &'a str,
    ip: &'a str,
    source: AuthSource,
    target: Option<&'a str>,
    before: Option<Value>,
    after: Option<Value>,
}

/// Stores one audit event in Doris before the request answers; if Doris refuses, the event goes
/// to the fallback file instead (an audit failure never blocks the user's action).
async fn audit(app: &Arc<App>, e: Event<'_>) {
    let source = match e.source {
        AuthSource::Local => "local",
        AuthSource::Oidc => "oidc",
    };
    let (before, after) = (e.before.map(|v| v.to_string()), e.after.map(|v| v.to_string()));
    let (a, action, user, ip, target, b, af) =
        (app.clone(), e.action.to_string(), e.user.to_string(), e.ip.to_string(), e.target.map(str::to_string), before.clone(), after.clone());
    let res = tokio::task::spawn_blocking(move || a.store.insert_audit(&action, &user, &ip, source, target.as_deref(), b.as_deref(), af.as_deref()))
        .await
        .map_err(|err| err.to_string())
        .and_then(|r| r);
    if let Err(err) = res {
        let parse = |s: Option<String>| s.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
        let rec = serde_json::json!({
            "action": e.action, "user": e.user, "ip": e.ip, "source": source, "target": e.target,
            "before": parse(before), "after": parse(after),
        });
        app.audit_fallback.write(rec, &err);
    }
}

fn login_event<'a>(action: &'a str, user: &'a str, ip: &'a str) -> Event<'a> {
    Event { action, user, ip, source: AuthSource::Local, target: None, before: None, after: None }
}

impl FromRequestParts<Arc<App>> for Me {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, AppError> {
        let token = cookie(&parts.headers, app.cookie_name()).ok_or(AppError::Login)?;
        let id = app.sessions.get(&token).ok_or(AppError::Login)?;
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
        Ok(Me { id, token, ip: client_ip(app, &parts.headers, peer) })
    }
}

fn cookie(h: &HeaderMap, name: &str) -> Option<String> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// The peer address, or with --trust-proxy the address our reverse proxy appended last to
/// X-Forwarded-For (earlier entries can be forged by the client).
fn client_ip(app: &App, h: &HeaderMap, peer: Option<SocketAddr>) -> String {
    if app.trust_proxy
        && let Some(ip) = h
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return ip.to_string();
    }
    peer.map(|p| p.ip().to_string()).unwrap_or_else(|| "?".into())
}

// ---------------------------------------------------------------------------------------------
// middleware

/// CSRF defence (together with SameSite=Strict): a POST must carry an Origin header whose
/// host is our own Host header. A form on another site sends its own origin and is refused.
/// Behind nginx keep `proxy_set_header Host $host;`.
async fn same_origin_posts(req: Request, next: Next) -> Response {
    if req.method() == Method::POST {
        let h = req.headers();
        let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
        let origin_host = h
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .and_then(|o| o.split_once("://"))
            .map(|(_, rest)| rest);
        match (host, origin_host) {
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => {}
            _ => return (StatusCode::FORBIDDEN, "cross-origin POST refused").into_response(),
        }
    }
    next.run(req).await
}

async fn security_headers(req: Request, next: Next) -> Response {
    let is_static = req.uri().path().starts_with("/static/");
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        h.insert(k, HeaderValue::from_static(v));
    };
    // only our own scripts and styles; Bootstrap's CSS uses data: SVGs for form controls
    set(h, "content-security-policy",
        "default-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'");
    set(h, "x-frame-options", "DENY");
    set(h, "x-content-type-options", "nosniff");
    set(h, "referrer-policy", "same-origin");
    // static URLs carry ?v=<content hash> (asset_ver), so they can be cached for good
    set(h, "cache-control", if is_static { "public, max-age=31536000, immutable" } else { "no-store" });
    res
}

// ---------------------------------------------------------------------------------------------
// templates: every page has `t` (texts), `nav` (None = not logged in) and `active` (sidebar item)

pub struct Nav {
    /// display time zone of this request, for the footer menu
    tz: &'static str,
    user: String,
    /// first letter for the avatar circle
    initial: String,
    role_label: &'static str,
    sso: bool,
    can_edit: bool,
    is_admin: bool,
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage {
    t: &'static Texts,
    nav: Option<Nav>,
    active: &'static str,
    status: u16,
    msg: String,
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    t: &'static Texts,
    error: Option<&'static str>,
    /// reserved: shows the Keycloak button once oidc.rs is implemented
    sso_enabled: bool,
}

struct ListRow {
    name: String,
    enabled: bool,
    /// one per entry of options::OPTIONS
    opts: Vec<OptCell>,
    updated_at: String,
}

/// one option in a list row
struct OptCell {
    is_bool: bool,
    on: bool,
    text: String,
    val: Val,
}

/// one option field in the form
struct OptView {
    key: &'static str,
    /// "bool" | "columns" | "days"
    kind: &'static str,
    target: bool,
    required: bool,
    label: &'static str,
    help: &'static str,
    placeholder: &'static str,
    on: bool,
    text: String,
}

/// A column header: click the title to sort (again to reverse); the funnel opens its filter.
pub struct Th {
    label: String,
    url: String,
    /// "▲" / "▼" on the column the table is sorted by, "" elsewhere
    arrow: &'static str,
    /// aria-sort value
    aria: &'static str,
    filter: Option<FilterUi>,
}

/// The filter of one column, shown in a small drop-down under its funnel icon.
pub struct FilterUi {
    /// "select" | "text" | "dates"
    kind: &'static str,
    /// query parameter (for dates: the "from" one; "to" is `name2`)
    name: String,
    name2: String,
    value: String,
    value2: String,
    /// select: (value, label)
    choices: Vec<(String, String)>,
    active: bool,
    /// what the active filter shows in the chip above the table
    chip: String,
    /// the page without this filter (other filters and the sort kept)
    clear_url: String,
    /// the other filters and the sort, sent along as hidden fields when this one is applied
    hidden: Vec<(String, String)>,
}

fn f_select(name: &str, value: &str, choices: Vec<(String, String)>) -> FilterUi {
    let chip = choices.iter().find(|(v, _)| v == value).map(|(_, l)| l.clone()).unwrap_or_default();
    FilterUi { kind: "select", name: name.into(), name2: String::new(), value: value.into(), value2: String::new(), active: !value.is_empty(), chip, choices, clear_url: String::new(), hidden: vec![] }
}

fn f_text(name: &str, value: &str) -> FilterUi {
    FilterUi { kind: "text", name: name.into(), name2: String::new(), value: value.into(), value2: String::new(), active: !value.is_empty(), chip: format!("\u{201c}{value}\u{201d}"), choices: vec![], clear_url: String::new(), hidden: vec![] }
}

fn f_dates(from: &str, to: &str) -> FilterUi {
    FilterUi {
        kind: "dates",
        name: "from".into(),
        name2: "to".into(),
        value: from.into(),
        value2: to.into(),
        active: !from.is_empty() || !to.is_empty(),
        chip: format!("{} ~ {}", if from.is_empty() { "…" } else { from }, if to.is_empty() { "…" } else { to }),
        choices: vec![],
        clear_url: String::new(),
        hidden: vec![],
    }
}

/// "k=v&k2=v2" of the non-empty filters, leaving out `skip`
fn qs(params: &[(String, String)], skip: &[&str]) -> String {
    params
        .iter()
        .filter(|(k, v)| !v.is_empty() && !skip.contains(&k.as_str()))
        .map(|(k, v)| format!("{}={}", qenc(k), qenc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Headers with sort links and filter drop-downs. `cols` = (sort key, label, filter);
/// `params` = the current filters.
fn table_heads(path: &str, params: &[(String, String)], cols: Vec<(String, String, Option<FilterUi>)>, sort: &str, asc: bool) -> Vec<Th> {
    let dir = if asc { "asc" } else { "desc" };
    cols.into_iter()
        .map(|(key, label, filter)| {
            let on = key == sort;
            let next_asc = !(on && asc);
            let filter = filter.map(|mut f| {
                f.clear_url = format!("{path}?{}&sort={sort}&dir={dir}", qs(params, &[f.name.as_str(), f.name2.as_str()]));
                f.hidden = params.iter().filter(|(k, v)| !v.is_empty() && *k != f.name && *k != f.name2).cloned().collect();
                f.hidden.push(("sort".into(), sort.to_string()));
                f.hidden.push(("dir".into(), dir.to_string()));
                f
            });
            Th {
                url: format!("{path}?{}&sort={}&dir={}", qs(params, &[]), qenc(&key), if next_asc { "asc" } else { "desc" }),
                arrow: if !on { "" } else if asc { "▲" } else { "▼" },
                aria: if !on { "none" } else if asc { "ascending" } else { "descending" },
                label,
                filter,
            }
        })
        .collect()
}

/// one option's current filter value on the list page
struct OptFilter {
    key: &'static str,
    /// Bool: "" (all), "yes" or "no"; others: text the shown value must contain
    value: String,
}

#[derive(Template)]
#[template(path = "list.html")]
struct ListPage {
    t: &'static Texts,
    nav: Option<Nav>,
    active: &'static str,
    msg: Option<String>,
    rows: Vec<ListRow>,
    heads: Vec<Th>,
    /// the page with no filters (sort kept)
    clear_all: String,
    filtered: bool,
    total: usize,
    enabled_count: usize,
    can_edit: bool,
}

#[derive(Template)]
#[template(path = "edit.html")]
struct EditPage {
    t: &'static Texts,
    nav: Option<Nav>,
    active: &'static str,
    msg: Option<&'static str>,
    error: Option<String>,
    is_new: bool,
    name: String,
    enabled: bool,
    opts: Vec<OptView>,
    /// shows the "look up in Oracle" button (built with --features oracle and --oracle-dsn given)
    oracle_enabled: bool,
    /// full precision: the optimistic-lock version sent back on save
    updated_at: String,
    updated_at_shown: String,
    can_edit: bool,
    can_delete: bool,
}

#[derive(Template)]
#[template(path = "account.html")]
struct AccountPage {
    t: &'static Texts,
    nav: Option<Nav>,
    active: &'static str,
    user: String,
    role_label: &'static str,
    source_label: &'static str,
    session: String,
    /// admins see every role's column; others only whether they may do each thing
    all_roles: bool,
    /// role columns (admin view)
    cols: Vec<PermCol>,
    rows: Vec<PermRow>,
}

struct PermCol {
    label: &'static str,
    mine: bool,
}

struct PermRow {
    label: &'static str,
    /// one per role in `cols` (admin view)
    cells: Vec<bool>,
    /// for the signed-in role
    mine: bool,
}

/// What each role may do; the minimum role per row, as the handlers check it.
fn perm_rows(t: &Texts, mine: Role) -> Vec<PermRow> {
    [(t.perm_view, Role::Viewer), (t.perm_edit, Role::Editor), (t.perm_delete, Role::Admin), (t.perm_audit, Role::Admin)]
        .into_iter()
        .map(|(label, need)| PermRow { label, cells: ROLES.iter().map(|r| *r >= need).collect(), mine: mine >= need })
        .collect()
}

const ROLES: [Role; 3] = [Role::Viewer, Role::Editor, Role::Admin];

/// Fixed messages selected by a code in the URL (never echo free text from the URL).
fn msg_text(code: Option<&str>) -> Option<&'static str> {
    let t = t();
    Some(match code? {
        "created" => t.msg_created,
        "saved" => t.msg_saved,
        "enabled" => t.msg_enabled,
        "disabled" => t.msg_disabled,
        "deleted" => t.msg_deleted,
        _ => return None,
    })
}

/// Percent-encode a validated name for a URL (only `$` and `#` need it).
fn enc(name: &str) -> String {
    name.replace('$', "%24").replace('#', "%23")
}

/// "2026-12-05 01:30:34.526601" -> "2026-12-05 01:30:34" for display (the full value stays
/// in the form as the optimistic-lock version).
fn to_seconds(ts: &str) -> String {
    ts.get(..19).unwrap_or(ts).to_string()
}

fn opt_views(values: &[Val]) -> Vec<OptView> {
    OPTIONS
        .iter()
        .zip(values)
        .map(|(o, v)| OptView {
            key: o.key,
            kind: o.kind_name(),
            target: o.group == Group::Target,
            required: o.required,
            label: o.label(),
            help: o.help(),
            placeholder: o.placeholder(),
            on: v.on(),
            text: v.text().to_string(),
        })
        .collect()
}

fn opt_cells(values: Vec<Val>) -> Vec<OptCell> {
    OPTIONS.iter().zip(values).map(|(o, v)| OptCell { is_bool: o.kind == Kind::Bool, on: v.on(), text: o.display(&v), val: v }).collect()
}

// ---------------------------------------------------------------------------------------------
// language

/// Sets the language cookie and goes back to the page the link was clicked on (same site only).
async fn set_lang(State(app): St, Path(code): Path<String>, headers: HeaderMap) -> Response {
    let Some(lang) = Lang::parse(&code) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let back = back_path(&headers).unwrap_or_else(|| "/".into());
    let cookie = format!("{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000{}", i18n::COOKIE, lang.code(), app.secure_attr());
    ([(header::SET_COOKIE, cookie)], Redirect::to(&back)).into_response()
}

#[derive(Deserialize)]
struct TzQuery {
    tz: String,
}

/// Sets the display time zone cookie and goes back to the page (like set_lang).
async fn set_tz(State(app): St, Query(q): Query<TzQuery>, headers: HeaderMap) -> Response {
    let Some(zone) = i18n::zone(&q.tz) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let back = back_path(&headers).unwrap_or_else(|| "/".into());
    let cookie = format!("{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000{}", i18n::TZ_COOKIE, zone.replace('/', "%2F"), app.secure_attr());
    ([(header::SET_COOKIE, cookie)], Redirect::to(&back)).into_response()
}

/// The path of the Referer when it is our own site; never an absolute URL (no open redirect).
fn back_path(h: &HeaderMap) -> Option<String> {
    let host = h.get(header::HOST)?.to_str().ok()?;
    let referer = h.get(header::REFERER)?.to_str().ok()?;
    let rest = referer.split_once("://")?.1;
    let path = rest.strip_prefix(host)?;
    if !path.starts_with('/') || path.starts_with("//") {
        return None;
    }
    // only pages that open with GET: after a failed save the Referer is /save (POST only)
    let route = path.split(['?', '#']).next().unwrap_or("");
    matches!(route, "/" | "/table" | "/new" | "/account" | "/audit" | "/login").then(|| path.to_string())
}

// ---------------------------------------------------------------------------------------------
// login / logout

#[derive(Deserialize)]
struct LoginQuery {
    err: Option<String>,
}

async fn login_page(Query(q): Query<LoginQuery>) -> Response {
    let t = t();
    let error = match q.err.as_deref() {
        Some("bad") => Some(t.err_bad_login),
        Some("locked") => Some(t.err_locked),
        _ => None,
    };
    page(LoginPage { t, error, sso_enabled: false })
}

#[derive(Deserialize)]
struct LoginForm {
    user: String,
    password: String,
}

async fn login(State(app): St, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Form(f): Form<LoginForm>) -> Result<Response, AppError> {
    let ip = client_ip(&app, &headers, Some(peer));
    let user = f.user.trim().to_string();
    if user.is_empty() || user.len() > 64 || f.password.len() > 1024 {
        return Ok(Redirect::to("/login?err=bad").into_response());
    }
    if app.user_limiter.locked(&user) || app.ip_limiter.locked(&ip) {
        audit(&app, login_event("login_locked", &user, &ip)).await;
        return Ok(Redirect::to("/login?err=locked").into_response());
    }
    let role = {
        let (app, user) = (app.clone(), user.clone());
        blocking(move || app.verifier.verify(&user, &f.password)).await?
    };
    let Some(role) = role else {
        app.user_limiter.fail(&user);
        app.ip_limiter.fail(&ip);
        audit(&app, login_event("login_failed", &user, &ip)).await;
        return Ok(Redirect::to("/login?err=bad").into_response());
    };
    // only the account's counter: a valid login must not reset the IP counter, or one known
    // account would let an attacker keep guessing other accounts from the same IP
    app.user_limiter.clear(&user);
    audit(&app, login_event("login", &user, &ip)).await;
    let token = app.sessions.create(Identity { user, role, source: AuthSource::Local });
    let cookie = format!(
        "{}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        app.cookie_name(),
        app.sessions.max_age().as_secs(),
        app.secure_attr()
    );
    Ok(([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response())
}

async fn logout(State(app): St, me: Me) -> Response {
    app.sessions.remove(&me.token);
    audit(&app, Event { action: "logout", user: &me.id.user, ip: &me.ip, source: me.id.source, target: None, before: None, after: None }).await;
    let cookie = format!("{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{}", app.cookie_name(), app.secure_attr());
    ([(header::SET_COOKIE, cookie)], Redirect::to("/login")).into_response()
}

// ---------------------------------------------------------------------------------------------
// pages

/// GET / — filters: name, status (on|off), opt_<key> (yes|no), from / to (YYYY-MM-DD in the
/// display zone); sort = status | name | opt_<key> | updated, dir = asc | desc.
async fn list(State(app): St, me: Me, Query(q): Query<std::collections::HashMap<String, String>>) -> Result<Response, AppError> {
    me.require(Role::Viewer)?;
    let t = t();
    let get = |k: &str| q.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    let rows = {
        let app = app.clone();
        let tz = i18n::tz();
        blocking(move || app.store.list(tz)).await?
    };
    let total = rows.len();
    let enabled_count = rows.iter().filter(|r| r.enabled).count();

    let f_name: String = get("name").chars().take(256).collect();
    let f_status = match get("status").as_str() { "on" => "on", "off" => "off", _ => "" }.to_string();
    let f_opts: Vec<OptFilter> = OPTIONS
        .iter()
        .map(|o| {
            let raw = get(&format!("opt_{}", o.key));
            let value = if o.kind == Kind::Bool { match raw.as_str() { "yes" => "yes", "no" => "no", _ => "" }.to_string() } else { raw.chars().take(128).collect() };
            OptFilter { key: o.key, value }
        })
        .collect();
    let f_from = Some(get("from")).filter(|d| valid_date(d)).unwrap_or_default();
    let f_to = Some(get("to")).filter(|d| valid_date(d)).unwrap_or_default();

    let name_l = f_name.to_lowercase();
    let mut rows: Vec<ListRow> = rows
        .into_iter()
        .map(|r| ListRow { opts: opt_cells(options::values(&options::parse(&r.cfg))), updated_at: to_seconds(&r.updated_local), name: r.name, enabled: r.enabled })
        .filter(|r| {
            let day = r.updated_at.get(..10).unwrap_or("");
            (name_l.is_empty() || r.name.to_lowercase().contains(&name_l))
                && (f_status.is_empty() || (f_status == "on") == r.enabled)
                && f_opts.iter().zip(&r.opts).all(|(f, c)| {
                    f.value.is_empty() || if c.is_bool { (f.value == "yes") == c.on } else { c.text.to_lowercase().contains(&f.value.to_lowercase()) }
                })
                && (f_from.is_empty() || day >= f_from.as_str())
                && (f_to.is_empty() || day <= f_to.as_str())
        })
        .collect();

    let mut sort = get("sort");
    let opt_index = |s: &str| OPTIONS.iter().position(|o| s == format!("opt_{}", o.key));
    if !matches!(sort.as_str(), "status" | "name" | "updated") && opt_index(&sort).is_none() {
        sort = "name".into();
    }
    let asc = get("dir") != "desc";
    match sort.as_str() {
        "status" => rows.sort_by(|a, b| b.enabled.cmp(&a.enabled).then_with(|| a.name.cmp(&b.name))),
        "updated" => rows.sort_by(|a, b| a.updated_at.cmp(&b.updated_at).then_with(|| a.name.cmp(&b.name))),
        "name" => rows.sort_by(|a, b| a.name.cmp(&b.name)),
        s => {
            let k = opt_index(s).unwrap();
            let o = &OPTIONS[k];
            rows.sort_by(|a, b| o.sort_key(&a.opts[k].val).cmp(&o.sort_key(&b.opts[k].val)).then_with(|| a.name.cmp(&b.name)))
        }
    }
    if !asc {
        rows.reverse();
    }

    let mut params: Vec<(String, String)> =
        vec![("name".into(), f_name.clone()), ("status".into(), f_status.clone()), ("from".into(), f_from.clone()), ("to".into(), f_to.clone())];
    for f in &f_opts {
        params.push((format!("opt_{}", f.key), f.value.clone()));
    }
    let yes_no = || vec![("yes".to_string(), t.yes.to_string()), ("no".to_string(), t.no.to_string())];
    let mut cols = vec![
        ("status".to_string(), t.col_status.to_string(), Some(f_select("status", &f_status, vec![("on".into(), t.status_on.into()), ("off".into(), t.status_off.into())]))),
        ("name".to_string(), t.col_name.to_string(), Some(f_text("name", &f_name))),
    ];
    for (o, f) in OPTIONS.iter().zip(&f_opts) {
        let name = format!("opt_{}", o.key);
        let filter = if o.kind == Kind::Bool { f_select(&name, &f.value, yes_no()) } else { f_text(&name, &f.value) };
        cols.push((name.clone(), o.label().to_string(), Some(filter)));
    }
    cols.push(("updated".to_string(), t.col_updated.to_string(), Some(f_dates(&f_from, &f_to))));
    let filtered = params.iter().any(|(_, v)| !v.is_empty());
    Ok(page(ListPage {
        t,
        nav: Some(me.nav()),
        active: "tables",
        msg: if get("msg") == "imported" {
            let n = |k: &str| get(k).parse::<usize>().unwrap_or(0);
            Some(t.import_done(n("created"), n("updated")))
        } else {
            msg_text(q.get("msg").map(String::as_str)).map(String::from)
        },
        heads: table_heads("/", &params, cols, &sort, asc),
        clear_all: format!("/?sort={sort}&dir={}", if asc { "asc" } else { "desc" }),
        rows,
        filtered,
        total,
        enabled_count,
        can_edit: me.can(Role::Editor),
    }))
}

#[derive(Template)]
#[template(path = "oracle_meta.html")]
struct OracleMetaFrag {
    t: &'static Texts,
    name: String,
    m: Option<TableMeta>,
    error: Option<String>,
    /// the form has a UK columns field to fill
    can_fill: bool,
}

/// GET /oracle/meta?name=OWNER.TABLE — an HTML fragment for the edit page's dialog.
async fn oracle_meta(State(app): St, me: Me, Query(q): Query<std::collections::HashMap<String, String>>) -> Result<Response, AppError> {
    me.require(Role::Viewer)?;
    if app.meta.is_none() {
        return Err(AppError::NotFound);
    }
    let name = q.get("name").map(|n| n.trim().to_string()).unwrap_or_default();
    let t = t();
    if !valid_name(&name) {
        return Ok(page(OracleMetaFrag { t, name, m: None, error: Some(t.err_name_format.into()), can_fill: false }));
    }
    let (owner, table) = name.split_once('.').map(|(a, b)| (a.to_string(), b.to_string())).unwrap();
    let res = {
        let a = app.clone();
        tokio::task::spawn_blocking(move || a.meta.as_ref().unwrap().table_meta(&owner, &table)).await.map_err(|e| AppError::Internal(e.to_string()))?
    };
    let (m, error) = match res {
        Ok(Some(m)) => (Some(m), None),
        Ok(None) => (None, Some(t.meta_not_found.to_string())),
        Err(e) => (None, Some(e)),
    };
    Ok(page(OracleMetaFrag { t, name, m, error, can_fill: me.can(Role::Editor) }))
}

#[derive(Deserialize)]
struct NameQuery {
    name: String,
    msg: Option<String>,
}

/// `opts`: the options' values (from cfg, or from the submitted form when re-showing it)
fn edit_page(me: &Me, row: SyncRow, opts: &[Val], is_new: bool, error: Option<String>, msg: Option<&'static str>) -> EditPage {
    EditPage {
        t: t(),
        nav: Some(me.nav()),
        active: if is_new { "new" } else { "tables" },
        msg,
        error,
        is_new,
        name: row.name,
        enabled: row.enabled,
        opts: opt_views(opts),
        oracle_enabled: ORACLE_ON.get().copied().unwrap_or(false) && me.can(Role::Viewer),
        updated_at_shown: to_seconds(&row.updated_local),
        updated_at: row.updated_at,
        can_edit: me.can(Role::Editor),
        can_delete: me.can(Role::Admin) && !is_new,
    }
}

async fn view_table(State(app): St, me: Me, Query(q): Query<NameQuery>) -> Result<Response, AppError> {
    me.require(Role::Viewer)?;
    if !valid_name(&q.name) {
        return Err(AppError::NotFound);
    }
    let row = {
        let (app, name) = (app.clone(), q.name.clone());
        let tz = i18n::tz();
        blocking(move || app.store.get(&name, tz)).await?
    };
    let row = row.ok_or(AppError::NotFound)?;
    let opts = options::values(&options::parse(&row.cfg));
    Ok(page(edit_page(&me, row, &opts, false, None, msg_text(q.msg.as_deref()))))
}

async fn new_table(me: Me) -> Result<Response, AppError> {
    me.require(Role::Editor)?;
    let row = SyncRow { name: String::new(), enabled: false, cfg: String::new(), updated_at: String::new(), updated_local: String::new() };
    let defaults: Vec<Val> = OPTIONS.iter().map(|o| o.default()).collect();
    Ok(page(edit_page(&me, row, &defaults, true, None, None)))
}

async fn account(State(app): St, me: Me) -> Result<Response, AppError> {
    let t = t();
    Ok(page(AccountPage {
        t,
        nav: Some(me.nav()),
        active: "account",
        user: me.id.user.clone(),
        role_label: t.role(me.id.role),
        all_roles: me.id.role == Role::Admin,
        cols: ROLES.iter().map(|r| PermCol { label: t.role(*r), mine: *r == me.id.role }).collect(),
        rows: perm_rows(t, me.id.role),
        source_label: match me.id.source {
            AuthSource::Local => t.source_local,
            AuthSource::Oidc => t.source_oidc,
        },
        session: t.session_policy(app.sessions.idle().as_secs() / 60, app.sessions.max_age().as_secs() / 3600),
    }))
}

struct AuditView {
    time: String,
    action: String,
    action_label: String,
    /// css class for the action badge
    tone: &'static str,
    user: String,
    ip: String,
    sso: bool,
    target: String,
    /// git-style line diff of the snapshot before and after (empty for sign-ins)
    diff: Vec<diff::Line>,
    adds: usize,
    dels: usize,
}

#[derive(Template)]
#[template(path = "audit.html")]
struct AuditPage {
    t: &'static Texts,
    nav: Option<Nav>,
    active: &'static str,
    rows: Vec<AuditView>,
    heads: Vec<Th>,
    clear_all: String,
    filtered: bool,
    pager: Pager,
}

/// rows per page offered on the audit page
const PAGE_SIZES: &[u64] = &[25, 50, 100, 200];

/// One entry of the page-number bar.
pub struct PageLink {
    label: String,
    /// None = the current page or an ellipsis
    url: Option<String>,
    current: bool,
}

pub struct Pager {
    /// "51–100 of 1,234"
    range: String,
    page: u64,
    pages: u64,
    size: u64,
    first_url: Option<String>,
    prev_url: Option<String>,
    next_url: Option<String>,
    last_url: Option<String>,
    links: Vec<PageLink>,
    /// (size, selected)
    sizes: Vec<(u64, bool)>,
    /// filters + sort as hidden fields for the size and go-to-page forms
    hidden: Vec<(String, String)>,
}

/// 1234567 -> "1,234,567"
// `% 3 == 0` instead of is_multiple_of: that needs Rust 1.87, the company toolchain may be older
#[allow(clippy::manual_is_multiple_of)]
fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Page bar for `total` rows: first, last, and two pages on each side of the current one.
fn make_pager(t: &Texts, base: &str, hidden: Vec<(String, String)>, total: u64, page: u64, size: u64) -> Pager {
    let pages = total.div_ceil(size).max(1);
    let url = |p: u64| format!("{base}&size={size}&page={p}");
    let mut nums: Vec<u64> = vec![1, pages];
    nums.extend(page.saturating_sub(2).max(1)..=(page + 2).min(pages));
    nums.sort_unstable();
    nums.dedup();
    let mut links = Vec::new();
    let mut prev = 0;
    for n in nums {
        if n > prev + 1 {
            links.push(PageLink { label: "…".into(), url: None, current: false });
        }
        links.push(PageLink { label: thousands(n), url: (n != page).then(|| url(n)), current: n == page });
        prev = n;
    }
    let first_row = if total == 0 { 0 } else { (page - 1) * size + 1 };
    let last_row = (page * size).min(total);
    Pager {
        range: t.range(&thousands(first_row), &thousands(last_row), &thousands(total)),
        page,
        pages,
        size,
        first_url: (page > 1).then(|| url(1)),
        prev_url: (page > 1).then(|| url(page - 1)),
        next_url: (page < pages).then(|| url(page + 1)),
        last_url: (page < pages).then(|| url(pages)),
        links,
        sizes: PAGE_SIZES.iter().map(|s| (*s, *s == size)).collect(),
        hidden,
    }
}

/// percent-encode a query value
fn qenc(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// GET /audit — filters: user, action, ip, target, from / to; sort = time | action | user |
/// ip | target, dir = asc | desc (default: time, newest first); page, size (rows per page).
async fn audit_page(State(app): St, me: Me, Query(q): Query<std::collections::HashMap<String, String>>) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    let t = t();
    let get = |k: &str, max: usize| q.get(k).map(|v| v.trim().chars().take(max).collect::<String>()).unwrap_or_default();
    let size = get("size", 4).parse::<u64>().ok().filter(|s| PAGE_SIZES.contains(s)).unwrap_or(50);
    let wanted_page = get("page", 9).parse::<u64>().unwrap_or(1).max(1);
    let (user, ip, target) = (get("user", 128), get("ip", 64), get("target", 256));
    let action = Some(get("action", 32)).filter(|a| AUDIT_ACTIONS.contains(&a.as_str())).unwrap_or_default();
    let from = Some(get("from", 10)).filter(|d| valid_date(d)).unwrap_or_default();
    let to = Some(get("to", 10)).filter(|d| valid_date(d)).unwrap_or_default();
    let sort = Some(get("sort", 16)).filter(|s| AUDIT_SORTS.iter().any(|(k, _)| k == s)).unwrap_or_else(|| "time".into());
    let asc = get("dir", 4) == "asc";
    let mut filter = AuditFilter {
        user: user.clone(),
        action: action.clone(),
        target: target.clone(),
        ip: ip.clone(),
        from: from.clone(),
        to: to.clone(),
        tz: i18n::tz().to_string(),
        sort: sort.clone(),
        asc,
        offset: 0,
        limit: size,
    };
    // count first, so a page number past the end shows the last page instead of nothing
    let (rows, total, page_no): (Vec<AuditRow>, u64, u64) = {
        let a = app.clone();
        blocking(move || {
            let total = a.store.count_audit(&filter)?;
            let page_no = wanted_page.min(total.div_ceil(size).max(1));
            filter.offset = (page_no - 1) * size;
            Ok((a.store.query_audit(&filter)?, total, page_no))
        })
        .await?
    };
    let params: Vec<(String, String)> = vec![
        ("size".into(), if size == 50 { String::new() } else { size.to_string() }),
        ("user".into(), user.clone()),
        ("action".into(), action.clone()),
        ("ip".into(), ip.clone()),
        ("target".into(), target.clone()),
        ("from".into(), from.clone()),
        ("to".into(), to.clone()),
    ];
    let dir = if asc { "asc" } else { "desc" };
    let paged = format!("/audit?{}&sort={sort}&dir={dir}", qs(&params, &["size"]));
    let mut hidden: Vec<(String, String)> = params.iter().filter(|(k, v)| !v.is_empty() && k != "size").cloned().collect();
    hidden.push(("sort".into(), sort.clone()));
    hidden.push(("dir".into(), dir.into()));
    let pager = make_pager(t, &paged, hidden, total, page_no, size);
    let rows = rows
        .into_iter()
        .map(|r| {
            let diff = if r.before.is_empty() && r.after.is_empty() {
                vec![]
            } else {
                diff::diff(&diff::canonical_lines(&r.before), &diff::canonical_lines(&r.after))
            };
            AuditView {
                action_label: t.action_label(&r.action).to_string(),
                tone: match r.action.as_str() {
                    "delete" | "login_failed" | "login_locked" => "cc-tone-danger",
                    "create" | "update" | "enable" | "disable" | "import" => "cc-tone-change",
                    _ => "cc-tone-muted",
                },
                sso: r.source == "oidc",
                adds: diff.iter().filter(|l| l.kind == diff::Kind::Add).count(),
                dels: diff.iter().filter(|l| l.kind == diff::Kind::Del).count(),
                diff,
                time: to_seconds(&r.time),
                action: r.action,
                user: r.user,
                ip: r.ip,
                target: r.target,
            }
        })
        .collect();
    let actions: Vec<(String, String)> = AUDIT_ACTIONS.iter().map(|a| (a.to_string(), t.action_label(a).to_string())).collect();
    let cols = vec![
        ("time".to_string(), t.col_time.to_string(), Some(f_dates(&from, &to))),
        ("action".to_string(), t.f_action.to_string(), Some(f_select("action", &action, actions))),
        ("user".to_string(), t.user.to_string(), Some(f_text("user", &user))),
        ("ip".to_string(), t.col_ip.to_string(), Some(f_text("ip", &ip))),
        ("target".to_string(), t.f_target.to_string(), Some(f_text("target", &target))),
    ];
    let filtered = params.iter().any(|(k, v)| !v.is_empty() && k != "size");
    Ok(page(AuditPage {
        t,
        nav: Some(me.nav()),
        active: "audit",
        rows,
        heads: table_heads("/audit", &params, cols, &sort, asc),
        clear_all: format!("/audit?sort={sort}&dir={dir}&size={size}"),
        filtered,
        pager,
    }))
}

/// The form: is_new, name, enabled, updated_at, and `opt_<key>` for each ticked option switch.
type SaveForm = std::collections::HashMap<String, String>;

async fn save(State(app): St, me: Me, Form(f): Form<SaveForm>) -> Result<Response, AppError> {
    me.require(Role::Editor)?;
    let t = t();
    let field = |k: &str| f.get(k).map(String::as_str).unwrap_or("");
    let is_new = field("is_new") == "1";
    let name = field("name").trim().to_string();
    let enabled = f.contains_key("enabled");
    let updated_at = field("updated_at").to_string();
    let form_opts: Vec<Val> = OPTIONS.iter().map(|o| o.parse_form(f.get(&format!("opt_{}", o.key)).map(String::as_str))).collect();
    // re-show the form with what the user picked and an error
    let again = |err: String| {
        let row = SyncRow { name: name.clone(), enabled, cfg: String::new(), updated_at: updated_at.clone(), updated_local: String::new() };
        let mut res = page(edit_page(&me, row, &form_opts, is_new, Some(err), None));
        *res.status_mut() = StatusCode::BAD_REQUEST;
        Ok(res)
    };
    if !valid_name(&name) {
        return again(t.err_name_format.into());
    }
    // check the options before touching the database (base keys do not matter for the check)
    if let Err(errs) = options::apply(serde_json::Map::new(), &form_opts) {
        return again(errs.join(" "));
    }

    let _guard = app.write_lock.lock().await;
    let before = {
        let (app, name) = (app.clone(), name.clone());
        let tz = i18n::tz();
        blocking(move || app.store.get(&name, tz)).await?
    };
    if is_new {
        if before.is_some() {
            return again(t.err_exists(&name));
        }
        let cfg = Value::Object(options::apply(serde_json::Map::new(), &form_opts).map_err(|e| AppError::BadRequest(e.join(" ")))?);
        let compact = cfg.to_string();
        let (a, n, c) = (app.clone(), name.clone(), compact.clone());
        blocking(move || a.store.insert(&n, enabled, &c)).await?;
        me.audit(&app, "create", &name, None, Some(with_enabled(&cfg, enabled))).await;
        return Ok(Redirect::to(&format!("/table?name={}&msg=created", enc(&name))).into_response());
    }
    let Some(before) = before else {
        return again(t.err_gone(&name));
    };
    // only the options change; other keys already in cfg are kept
    let cfg = Value::Object(options::apply(options::parse(&before.cfg), &form_opts).map_err(|e| AppError::BadRequest(e.join(" ")))?);
    let compact = cfg.to_string();
    let ok = {
        let (a, n, c, ts) = (app.clone(), name.clone(), compact.clone(), updated_at.clone());
        blocking(move || a.store.update(&n, enabled, &c, &ts)).await?
    };
    if !ok {
        return again(t.err_conflict(&to_seconds(&before.updated_local)));
    }
    let before_v = serde_json::from_str::<Value>(&before.cfg).unwrap_or(Value::Null);
    me.audit(&app, "update", &name, Some(with_enabled(&before_v, before.enabled)), Some(with_enabled(&cfg, enabled))).await;
    Ok(Redirect::to(&format!("/table?name={}&msg=saved", enc(&name))).into_response())
}

/// what the audit log stores: the whole row's settings
fn with_enabled(cfg: &Value, enabled: bool) -> Value {
    serde_json::json!({ "enabled": enabled, "cfg": cfg })
}

#[derive(Deserialize)]
struct ToggleForm {
    name: String,
    enabled: String,
}

async fn toggle(State(app): St, me: Me, Form(f): Form<ToggleForm>) -> Result<Response, AppError> {
    me.require(Role::Editor)?;
    if !valid_name(&f.name) {
        return Err(AppError::BadRequest(t().err_bad_name.into()));
    }
    let enabled = f.enabled == "1";
    let _guard = app.write_lock.lock().await;
    let ok = {
        let (a, n) = (app.clone(), f.name.clone());
        blocking(move || a.store.set_enabled(&n, enabled)).await?
    };
    if !ok {
        return Err(AppError::NotFound);
    }
    me.audit(&app, if enabled { "enable" } else { "disable" }, &f.name, None, None).await;
    Ok(Redirect::to(if enabled { "/?msg=enabled" } else { "/?msg=disabled" }).into_response())
}

#[derive(Deserialize)]
struct NameForm {
    name: String,
}

async fn delete(State(app): St, me: Me, Form(f): Form<NameForm>) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    if !valid_name(&f.name) {
        return Err(AppError::BadRequest(t().err_bad_name.into()));
    }
    let _guard = app.write_lock.lock().await;
    let before = {
        let (a, n) = (app.clone(), f.name.clone());
        blocking(move || a.store.get(&n, "UTC")).await?
    };
    let before = before.ok_or(AppError::NotFound)?;
    {
        let (a, n) = (app.clone(), f.name.clone());
        blocking(move || a.store.delete(&n)).await?;
    }
    let before_v = serde_json::from_str::<Value>(&before.cfg).unwrap_or(Value::Null);
    me.audit(&app, "delete", &f.name, Some(with_enabled(&before_v, before.enabled)), None).await;
    Ok(Redirect::to("/?msg=deleted").into_response())
}

// ---------------------------------------------------------------------------------------------
// JSON export / import (transfer.rs has the format and the checks)

async fn export_json(State(app): St, me: Me) -> Result<Response, AppError> {
    me.require(Role::Viewer)?;
    let rows = {
        let app = app.clone();
        blocking(move || app.store.list("UTC")).await?
    };
    let (iso, short) = transfer::utc_now();
    let body = transfer::export(&rows, &iso);
    let disposition = format!("attachment; filename=\"doris-loader-{short}.json\"");
    Ok((
        [(header::CONTENT_TYPE, "application/json; charset=utf-8".to_string()), (header::CONTENT_DISPOSITION, disposition)],
        body,
    )
        .into_response())
}

struct ImportItem {
    name: String,
    /// "new" | "update" | "same"
    change: &'static str,
    label: &'static str,
    enabled: bool,
    diff: Vec<diff::Line>,
}

#[derive(Template)]
#[template(path = "import.html")]
struct ImportPage {
    t: &'static Texts,
    nav: Option<Nav>,
    active: &'static str,
    /// the JSON as typed / uploaded
    json: String,
    /// true = show the comparison (step 2); false = the input form (step 1)
    preview: bool,
    errors: Vec<String>,
    /// the preview was redone because the table changed after the first one
    stale: bool,
    token: String,
    changes: Vec<ImportItem>,
    same: Vec<String>,
    n_new: usize,
    n_update: usize,
    example: String,
}

impl ImportPage {
    fn new(me: &Me, json: String) -> ImportPage {
        let example = serde_json::to_string_pretty(&serde_json::json!({
            "format": transfer::FORMAT,
            "tables": [{ "name": "ERP.ORDERS", "enabled": true, "cfg": { "uk_cols": ["ORDER_ID"], "retention_days": 30, "ignore_delete": false } }]
        }))
        .unwrap_or_default();
        ImportPage { t: t(), nav: Some(me.nav()), active: "tables", json, preview: false, errors: vec![], stale: false, token: String::new(), changes: vec![], same: vec![], n_new: 0, n_update: 0, example }
    }
    /// step 2: the comparison with the current rows
    fn with_plan(mut self, plan: &[transfer::Planned], token: String) -> ImportPage {
        let t = t();
        self.preview = true;
        self.token = token;
        for p in plan {
            match p.change {
                Change::Same => self.same.push(p.name.clone()),
                c => self.changes.push(ImportItem {
                    name: p.name.clone(),
                    change: if c == Change::New { "new" } else { "update" },
                    label: if c == Change::New { t.import_summary_new } else { t.import_summary_update },
                    enabled: p.enabled,
                    diff: p.diff(),
                }),
            }
        }
        self.n_new = plan.iter().filter(|p| p.change == Change::New).count();
        self.n_update = plan.iter().filter(|p| p.change == Change::Update).count();
        self
    }
}

async fn import_page(me: Me) -> Result<Response, AppError> {
    me.require(Role::Editor)?;
    Ok(page(ImportPage::new(&me, String::new())))
}

/// The import form: step = "preview" (check + compare), "apply" (write) or "edit" (back to the
/// text box). Apply recomputes everything under the write lock; it never trusts the preview.
type ImportForm = std::collections::HashMap<String, String>;

async fn import_post(State(app): St, me: Me, Form(f): Form<ImportForm>) -> Result<Response, AppError> {
    me.require(Role::Editor)?;
    let t = t();
    let json = f.get("json").cloned().unwrap_or_default();
    let step = f.get("step").map(String::as_str).unwrap_or("preview");
    let bad = |mut p: ImportPage| {
        let mut res = page({
            p.preview = false;
            p
        });
        *res.status_mut() = StatusCode::BAD_REQUEST;
        Ok(res)
    };
    if step == "edit" {
        return Ok(page(ImportPage::new(&me, json)));
    }
    let entries = match transfer::parse(&json) {
        Ok(e) => e,
        Err(errors) => return bad(ImportPage { errors, ..ImportPage::new(&me, json) }),
    };
    let _guard = if step == "apply" { Some(app.write_lock.lock().await) } else { None };
    let current = {
        let app = app.clone();
        blocking(move || app.store.list("UTC")).await?
    };
    let token = transfer::version_token(&current);
    let plan = transfer::plan(entries, &current);
    if step != "apply" || f.get("token") != Some(&token) {
        let stale = step == "apply";
        let mut p = ImportPage::new(&me, json).with_plan(&plan, token);
        p.stale = stale;
        return Ok(page(p));
    }
    let (mut created, mut updated) = (0usize, 0usize);
    for p in plan.iter().filter(|p| p.change != Change::Same) {
        let cfg = Value::Object(p.cfg.clone()).to_string();
        let (a, n, en) = (app.clone(), p.name.clone(), p.enabled);
        let res = match &p.before {
            None => blocking(move || a.store.insert(&n, en, &cfg).map(|()| true)).await,
            Some(b) => {
                let ts = b.updated_at.clone();
                blocking(move || a.store.update(&n, en, &cfg, &ts)).await
            }
        };
        let err = match res {
            Ok(true) => None,
            Ok(false) => Some(t.import_row_changed.to_string()),
            Err(AppError::Internal(e)) => Some(e),
            Err(_) => Some(String::from("?")),
        };
        if let Some(e) = err {
            me.audit_summary(&app, serde_json::json!({ "created": created, "updated": updated, "failed": p.name, "error": e })).await;
            return Err(AppError::Internal(t.import_partial(created + updated, &p.name, &e)));
        }
        if p.before.is_none() {
            created += 1;
            me.audit(&app, "create", &p.name, None, Some(p.after_snapshot())).await;
        } else {
            updated += 1;
            me.audit(&app, "update", &p.name, p.before_snapshot(), Some(p.after_snapshot())).await;
        }
    }
    let unchanged = plan.len() - created - updated;
    me.audit_summary(&app, serde_json::json!({ "created": created, "updated": updated, "unchanged": unchanged })).await;
    Ok(Redirect::to(&format!("/?msg=imported&created={created}&updated={updated}")).into_response())
}

// ---------------------------------------------------------------------------------------------
// static files, compiled into the binary

async fn static_file(Path(file): Path<String>) -> Response {
    let (body, ct): (&'static [u8], &str) = match file.as_str() {
        "bootstrap.min.css" => (CSS_BOOTSTRAP, "text/css; charset=utf-8"),
        "bootstrap.bundle.min.js" => (JS_BOOTSTRAP, "text/javascript; charset=utf-8"),
        "app.js" => (JS_APP, "text/javascript; charset=utf-8"),
        "app.css" => (CSS_APP, "text/css; charset=utf-8"),
        "favicon.svg" => (FAVICON, "image/svg+xml"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, ct)], body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=1; __Host-cdc_session=abc; b=2"));
        assert_eq!(cookie(&h, "__Host-cdc_session").as_deref(), Some("abc"));
        assert_eq!(cookie(&h, "cdc_session"), None);
    }

    #[test]
    fn back_paths() {
        let mk = |host: &'static str, referer: &'static str| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_static(host));
            h.insert(header::REFERER, HeaderValue::from_static(referer));
            back_path(&h)
        };
        assert_eq!(mk("a.corp:8080", "https://a.corp:8080/table?name=X.Y").as_deref(), Some("/table?name=X.Y"));
        assert_eq!(mk("a.corp", "https://evil.example/"), None);
        assert_eq!(mk("a.corp", "https://a.corp.evil.example/x"), None);
        assert_eq!(mk("a.corp", "https://a.corp//evil.example"), None);
        assert_eq!(mk("a.corp", "https://a.corp/save"), None);
        assert_eq!(mk("a.corp", "https://a.corp/lang/en"), None);
        assert_eq!(mk("a.corp", "https://a.corp/login?err=bad").as_deref(), Some("/login?err=bad"));
    }
}
