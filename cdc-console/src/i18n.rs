//! Two languages: Traditional Chinese (default) and English.
//!
//! Every text is a field of [`Texts`]; ZH and EN are two values of that struct, so a text
//! missing in one language is a compile error. Texts with values in them are methods.
//!
//! The language of a request: the `lang` cookie (set by /lang/{code}), else the browser's first
//! Accept-Language preference (en* -> English), else Chinese. The middleware stores it in a
//! task-local for the request, so templates, handlers and error pages all read it with [`t()`].

use axum::extract::Request;
use axum::http::{HeaderMap, header};
use axum::middleware::Next;
use axum::response::Response;
use std::borrow::Borrow;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-TW",
            Lang::En => "en",
        }
    }
    pub fn parse(s: &str) -> Option<Lang> {
        match s {
            "zh-TW" => Some(Lang::Zh),
            "en" => Some(Lang::En),
            _ => None,
        }
    }
}

tokio::task_local! {
    static LANG: Lang;
    static TZ: &'static str;
}

/// Display time zones offered in the page. Doris stores UTC; pages convert with Doris's
/// CONVERT_TZ (IANA rules, so daylight saving is right). A whitelist keeps the value safe to
/// put into SQL and keeps the menu short.
pub const ZONES: &[&str] = &[
    "UTC",
    "Asia/Taipei",
    "Asia/Shanghai",
    "Asia/Hong_Kong",
    "Asia/Tokyo",
    "Asia/Singapore",
    "Asia/Kolkata",
    "Europe/London",
    "Europe/Berlin",
    "America/New_York",
    "America/Chicago",
    "America/Los_Angeles",
    "Australia/Sydney",
];

pub const TZ_COOKIE: &str = "tz";

/// --default-time-zone, used until the user picks one
pub static DEFAULT_TZ: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

pub fn zone(s: &str) -> Option<&'static str> {
    ZONES.iter().copied().find(|z| *z == s)
}

/// The display time zone of the current request.
pub fn tz() -> &'static str {
    TZ.try_with(|z| *z).unwrap_or_else(|_| DEFAULT_TZ.get().copied().unwrap_or("UTC"))
}

pub fn current() -> Lang {
    LANG.try_with(|l| *l).unwrap_or(Lang::Zh)
}

/// The texts of the current request's language.
pub fn t() -> &'static Texts {
    match current() {
        Lang::Zh => &ZH,
        Lang::En => &EN,
    }
}

pub const COOKIE: &str = "lang";

fn cookie<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

fn from_headers(h: &HeaderMap) -> Lang {
    if let Some(l) = cookie(h, COOKIE).and_then(Lang::parse) {
        return l;
    }
    let first = h
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if first.starts_with("en") { Lang::En } else { Lang::Zh }
}

pub async fn middleware(req: Request, next: Next) -> Response {
    let lang = from_headers(req.headers());
    let tz = cookie(req.headers(), TZ_COOKIE)
        .map(|v| v.replace("%2F", "/"))
        .and_then(|v| zone(&v))
        .unwrap_or_else(|| DEFAULT_TZ.get().copied().unwrap_or("UTC"));
    LANG.scope(lang, TZ.scope(tz, next.run(req))).await
}

pub struct Texts {
    pub lang: Lang,
    pub html_lang: &'static str,
    // shell
    pub app_name: &'static str,
    pub app_sub: &'static str,
    pub logout: &'static str,
    pub menu: &'static str,
    pub footer_notice: &'static str,
    pub nav_sync: &'static str,
    pub nav_tables: &'static str,
    pub nav_new: &'static str,
    pub nav_system: &'static str,
    pub nav_account: &'static str,
    pub language: &'static str,
    pub time_zone: &'static str,
    pub role_viewer: &'static str,
    pub role_editor: &'static str,
    pub role_approver: &'static str,
    pub role_admin: &'static str,
    // error page
    pub error_title: &'static str,
    pub error_code: &'static str,
    pub back_to_list: &'static str,
    // login
    pub login_page: &'static str,
    pub login_lead: &'static str,
    pub login_title: &'static str,
    pub login_hint: &'static str,
    pub user: &'static str,
    pub password: &'static str,
    pub sign_in: &'static str,
    pub or: &'static str,
    pub sso_button: &'static str,
    pub login_notice: &'static str,
    pub err_bad_login: &'static str,
    pub err_locked: &'static str,
    pub err_sso: &'static str,
    pub err_sso_norole: &'static str,
    // list
    pub new_button: &'static str,
    pub stat_total: &'static str,
    pub stat_enabled: &'static str,
    pub stat_disabled: &'static str,
    pub all: &'static str,
    pub filter: &'static str,
    pub apply: &'static str,
    pub clear_one: &'static str,
    pub filters_label: &'static str,
    pub clear_filters: &'static str,
    pub filter_text: &'static str,
    pub sort_hint: &'static str,
    pub show_changes: &'static str,
    pub col_status: &'static str,
    pub col_name: &'static str,
    pub col_updated: &'static str,
    pub col_actions: &'static str,
    pub edit: &'static str,
    pub view: &'static str,
    pub enable: &'static str,
    pub disable: &'static str,
    pub status_on: &'static str,
    pub status_off: &'static str,
    pub empty: &'static str,
    // edit
    pub desc_view: &'static str,
    pub back: &'static str,
    pub sec_basic: &'static str,
    pub field_name: &'static str,
    pub name_placeholder: &'static str,
    pub name_fixed_hint: &'static str,
    pub name_help: &'static str,
    pub enabled_short: &'static str,
    pub enabled_help: &'static str,
    pub field_status: &'static str,
    pub cancel: &'static str,
    pub sec_record: &'static str,
    pub sec_help: &'static str,
    pub sec_options: &'static str,
    pub sec_target: &'static str,
    pub days_unit: &'static str,
    pub oracle_lookup: &'static str,
    pub oracle_title: &'static str,
    pub oracle_off: &'static str,
    pub oracle_loading: &'static str,
    pub close: &'static str,
    pub use_as_uk: &'static str,
    pub meta_columns: &'static str,
    pub meta_keys: &'static str,
    pub meta_indexes: &'static str,
    pub meta_partitions: &'static str,
    pub meta_none: &'static str,
    pub meta_not_found: &'static str,
    pub meta_name: &'static str,
    pub meta_type: &'static str,
    pub meta_cols: &'static str,
    pub meta_part_by: &'static str,
    pub meta_part_count: &'static str,
    pub meta_part_key: &'static str,
    pub meta_not_partitioned: &'static str,
    pub yes: &'static str,
    pub no: &'static str,
    pub help_options: &'static str,
    pub help_conflict: &'static str,
    pub help_audit: &'static str,
    pub sec_delete: &'static str,
    pub delete_hint: &'static str,
    pub delete_button: &'static str,
    // account
    pub sec_identity: &'static str,
    pub field_role: &'static str,
    pub field_source: &'static str,
    pub source_local: &'static str,
    pub source_oidc: &'static str,
    pub field_session: &'static str,
    pub sec_perms: &'static str,
    pub perm_view: &'static str,
    pub perm_edit: &'static str,
    pub perm_delete: &'static str,
    pub your_role: &'static str,
    pub perm_audit: &'static str,
    pub perm_approve: &'static str,
    pub sec_my_perms: &'static str,
    pub perm_allowed: &'static str,
    pub perm_denied: &'static str,
    // audit log page
    pub nav_audit: &'static str,
    pub f_action: &'static str,
    pub f_target: &'static str,
    pub f_from: &'static str,
    pub f_to: &'static str,
    pub col_time: &'static str,
    pub col_ip: &'static str,
    pub col_detail: &'static str,
    pub prev: &'static str,
    pub first: &'static str,
    pub last: &'static str,
    pub per_page: &'static str,
    pub per_page_unit: &'static str,
    pub go_to: &'static str,
    pub page_unit: &'static str,
    pub go: &'static str,
    pub next: &'static str,
    pub audit_empty: &'static str,
    pub audit_note: &'static str,
    // results and errors from handlers
    pub nav_requests: &'static str,
    pub msg_submitted: &'static str,
    pub msg_applied: &'static str,
    pub msg_rejected: &'static str,
    pub msg_withdrawn: &'static str,
    pub err_request_decided: &'static str,
    pub tab_pending: &'static str,
    pub tab_all: &'static str,
    pub col_id: &'static str,
    pub col_requester: &'static str,
    pub col_kind: &'static str,
    pub col_tables: &'static str,
    pub col_decided_by: &'static str,
    pub requests_empty: &'static str,
    pub requests_note: &'static str,
    pub approve: &'static str,
    pub reject: &'static str,
    pub withdraw: &'static str,
    pub note_label: &'static str,
    pub own_request: &'static str,
    pub approve_confirm: &'static str,
    pub approval_banner: &'static str,
    pub submit_request: &'static str,
    pub request_result: &'static str,
    pub request_note: &'static str,
    pub request_decided: &'static str,
    pub msg_restore_same: &'static str,
    pub history: &'static str,
    pub history_note: &'static str,
    pub history_gone: &'static str,
    pub history_empty: &'static str,
    pub history_more: &'static str,
    pub restore_before: &'static str,
    pub restore_after: &'static str,
    pub restore_confirm: &'static str,
    pub err_restore_missing: &'static str,
    pub col_by: &'static str,
    pub export_button: &'static str,
    pub import_button: &'static str,
    pub import_title: &'static str,
    pub import_help: &'static str,
    pub import_file: &'static str,
    pub import_paste: &'static str,
    pub import_preview: &'static str,
    pub import_apply: &'static str,
    pub import_confirm: &'static str,
    pub import_back: &'static str,
    pub import_errors: &'static str,
    pub import_nothing: &'static str,
    pub import_stale: &'static str,
    pub import_format: &'static str,
    pub import_summary_new: &'static str,
    pub import_summary_update: &'static str,
    pub import_summary_same: &'static str,
    pub import_show_same: &'static str,
    pub import_row_changed: &'static str,
    pub err_forbidden: &'static str,
    pub err_not_found: &'static str,
    pub err_bad_name: &'static str,
    pub err_name_format: &'static str,
}

impl Texts {
    fn zh(&self) -> bool {
        self.lang == Lang::Zh
    }
    pub fn role(&self, r: crate::auth::Role) -> &'static str {
        use crate::auth::Role::*;
        match r {
            Viewer => self.role_viewer,
            Editor => self.role_editor,
            Approver => self.role_approver,
            Admin => self.role_admin,
        }
    }
    // templates pass arguments by reference, Rust code by value: Borrow takes both
    /// label for an audit action code (unknown codes are shown as they are)
    pub fn action_label<'a>(&self, code: &'a str) -> &'a str {
        let zh = self.zh();
        match code {
            "login" => if zh { "登入" } else { "Sign in" },
            "login_failed" => if zh { "登入失敗" } else { "Sign-in failed" },
            "login_locked" => if zh { "登入被鎖定" } else { "Sign-in locked" },
            "logout" => if zh { "登出" } else { "Sign out" },
            "create" => if zh { "新增" } else { "Create" },
            "update" => if zh { "修改" } else { "Update" },
            "enable" => if zh { "啟用" } else { "Enable" },
            "disable" => if zh { "停用" } else { "Disable" },
            "delete" => if zh { "刪除" } else { "Delete" },
            "import" => if zh { "匯入" } else { "Import" },
            "restore" => if zh { "還原" } else { "Restore" },
            "request" => if zh { "送出申請" } else { "Request" },
            "approve" => if zh { "核准" } else { "Approve" },
            "reject" => if zh { "退回" } else { "Reject" },
            "withdraw" => if zh { "撤回" } else { "Withdraw" },
            other => other,
        }
    }

    pub fn request_status(&self, s: &str) -> &'static str {
        let zh = self.zh();
        match s {
            "pending" => if zh { "待核准" } else { "Pending" },
            "approved" => if zh { "套用中" } else { "Applying" },
            "applied" => if zh { "已套用" } else { "Applied" },
            "failed" => if zh { "套用失敗" } else { "Failed" },
            "rejected" => if zh { "已退回" } else { "Rejected" },
            "withdrawn" => if zh { "已撤回" } else { "Withdrawn" },
            _ => "?",
        }
    }

    pub fn request_kind(&self, k: &str) -> &'static str {
        let zh = self.zh();
        match k {
            "save" => if zh { "新增 / 修改" } else { "Create / edit" },
            "toggle" => if zh { "啟用 / 停用" } else { "Enable / disable" },
            "delete" => if zh { "刪除" } else { "Delete" },
            "restore" => if zh { "還原" } else { "Restore" },
            "import" => if zh { "匯入" } else { "Import" },
            _ => "?",
        }
    }

    pub fn request_applied(&self, n: usize) -> String {
        if self.zh() { format!("已套用 {n} 項變更。") } else { format!("{n} change(s) applied.") }
    }

    pub fn request_stale(&self, name: &str) -> String {
        if self.zh() { format!("{name} 在申請之後被修改過（或已新增 / 刪除），整個申請都沒有套用。請重新送出。") } else { format!("{name} changed after the request (or was created / deleted), so nothing was applied. Please send it again.") }
    }

    pub fn request_title(&self, id: impl Borrow<i64>) -> String {
        if self.zh() { format!("變更申請 #{}", id.borrow()) } else { format!("Change request #{}", id.borrow()) }
    }

    pub fn err_restore_invalid(&self, why: &str) -> String {
        if self.zh() { format!("這個版本不符合目前的規則，無法直接還原：{why} 請改用編輯頁修改。") } else { format!("This version does not pass today's checks, so it cannot be restored as it is: {why} Edit the table instead.") }
    }

    pub fn import_partial(&self, done: usize, name: &str, err: &str) -> String {
        if self.zh() { format!("匯入中斷：前 {done} 張已寫入，{name} 失敗：{err}") } else { format!("Import stopped: {done} table(s) written, then {name} failed: {err}") }
    }

    /// "第 51–100 筆，共 1,234 筆" (numbers already formatted)
    pub fn range(&self, from: &str, to: &str, total: &str) -> String {
        if self.zh() { format!("第 {from}–{to} 筆，共 {total} 筆") } else { format!("{from}–{to} of {total}") }
    }

    pub fn shown(&self, n: impl Borrow<usize>, total: impl Borrow<usize>) -> String {
        let (n, total) = (*n.borrow(), *total.borrow());
        if self.zh() { format!("顯示 {n} 筆，共 {total} 筆") } else { format!("Showing {n} of {total}") }
    }
    pub fn confirm_toggle(&self, enable: impl Borrow<bool>, name: &str) -> String {
        match (self.zh(), *enable.borrow()) {
            (true, true) => format!("確定要啟用 {name}？"),
            (true, false) => format!("確定要停用 {name}？"),
            (false, true) => format!("Enable {name}?"),
            (false, false) => format!("Disable {name}?"),
        }
    }
    pub fn confirm_delete(&self, name: &str) -> String {
        if self.zh() {
            format!("確定刪除 {name}？此操作無法復原（稽核紀錄保有刪除前的設定）。")
        } else {
            format!("Delete {name}? This cannot be undone (the audit log keeps the settings it had).")
        }
    }
    pub fn session_policy(&self, idle_min: u64, max_h: u64) -> String {
        if self.zh() {
            format!("閒置 {idle_min} 分鐘，或登入 {max_h} 小時後，自動登出")
        } else {
            format!("Signed out after {idle_min} minutes idle, or {max_h} hours after sign-in")
        }
    }
    pub fn err_exists(&self, name: &str) -> String {
        if self.zh() { format!("{name} 已經存在，請改用編輯。") } else { format!("{name} already exists; edit it instead.") }
    }
    pub fn err_gone(&self, name: &str) -> String {
        if self.zh() { format!("{name} 已經被刪除。") } else { format!("{name} has been deleted.") }
    }
    pub fn err_conflict(&self, ts: &str) -> String {
        if self.zh() {
            format!("這筆設定在你開啟後已被修改（{ts}），本次未儲存。請重新載入頁面後再修改一次。")
        } else {
            format!("Someone changed this row after you opened it ({ts}); nothing was saved. Reload the page and make your change again.")
        }
    }
}

pub static ZH: Texts = Texts {
    lang: Lang::Zh,
    html_lang: "zh-Hant",
    app_name: "Doris Loader",
    app_sub: "資料同步管理平台",
    logout: "登出",
    menu: "選單",
    footer_notice: "內部系統，僅限授權人員使用；所有登入與異動皆留有稽核紀錄。",
    nav_sync: "資料同步",
    nav_tables: "同步表管理",
    nav_new: "新增同步表",
    nav_system: "系統",
    nav_account: "帳號資訊",
    language: "語言",
    time_zone: "時區",
    role_viewer: "檢視者",
    role_editor: "編輯者",
    role_approver: "核准者",
    role_admin: "管理者",
    error_title: "無法完成操作",
    error_code: "錯誤代碼",
    back_to_list: "返回同步表管理",
    login_page: "登入",
    login_lead: "管理 Oracle 至 Doris 的 CDC 同步設定。異動於排程下一輪執行時生效，並完整記錄於稽核紀錄。",
    login_title: "系統登入",
    login_hint: "請輸入您的帳號與密碼。",
    user: "帳號",
    password: "密碼",
    sign_in: "登入",
    or: "或",
    sso_button: "使用公司帳號登入（SSO）",
    login_notice: "本系統僅限授權人員使用。登入及所有操作均會記錄帳號、時間與來源 IP。連續輸入錯誤將暫時鎖定帳號。",
    err_bad_login: "帳號或密碼錯誤。",
    err_locked: "嘗試失敗太多次，請稍後再試。",
    err_sso: "SSO 登入失敗，請再試一次；持續失敗請聯絡系統管理員。",
    err_sso_norole: "你的公司帳號沒有 Doris Loader 的角色，請向管理者申請加入對應的群組。",
    new_button: "＋ 新增同步表",
    stat_total: "設定總數",
    stat_enabled: "啟用中",
    stat_disabled: "已停用",
    all: "全部",
    filter: "篩選",
    apply: "套用",
    clear_one: "清除",
    filters_label: "篩選條件",
    clear_filters: "清除篩選",
    filter_text: "包含…",
    sort_hint: "點欄位標題排序",
    show_changes: "差異",
    col_status: "狀態",
    col_name: "來源表",
    col_updated: "最後異動",
    col_actions: "操作",
    edit: "編輯",
    view: "檢視",
    enable: "啟用",
    disable: "停用",
    status_on: "啟用中",
    status_off: "已停用",
    empty: "尚無同步表",
    desc_view: "您的角色為檢視者，僅可查看。",
    back: "返回清單",
    sec_basic: "基本資料",
    field_name: "來源表",
    name_placeholder: "例：ERP.ORDERS",
    name_fixed_hint: "來源表為主鍵，不可修改；如需更名請新增一筆後刪除舊設定。",
    name_help: "Oracle 的 OWNER.TABLE，例如 ERP.ORDERS；只能有英數字與 _ $ #，建立後不可修改。",
    enabled_short: "啟用",
    enabled_help: "runner 只讀取啟用的設定；停用後，下一輪起不再同步這張表。",
    field_status: "狀態",
    cancel: "取消",
    sec_record: "紀錄資訊",
    sec_help: "填寫說明",
    sec_options: "同步選項",
    sec_target: "Doris 目標表",
    days_unit: "天",
    oracle_lookup: "查詢 Oracle",
    oracle_title: "Oracle 表資訊",
    oracle_off: "此環境未設定 Oracle 連線（啟動時需 --oracle-dsn、--oracle-user），無法查詢。",
    oracle_loading: "查詢中…",
    close: "關閉",
    use_as_uk: "帶入為 UK 欄位",
    meta_columns: "欄位",
    meta_keys: "主鍵與唯一鍵",
    meta_indexes: "索引",
    meta_partitions: "分區",
    meta_none: "無",
    meta_not_found: "Oracle 找不到這張表，或連線帳號沒有權限讀取它的資訊。",
    meta_name: "名稱",
    meta_type: "型別",
    meta_cols: "欄位",
    meta_part_by: "分區方式",
    meta_part_count: "分區數",
    meta_part_key: "分區欄位",
    meta_not_partitioned: "非分區表",
    yes: "是",
    no: "否",
    help_options: "儲存後，runner 下一輪執行時套用新的設定。",
    help_conflict: "若他人在您開啟頁面後已修改此設定，儲存將被拒絕，以免覆蓋他人的修改。",
    help_audit: "所有異動皆記錄於稽核紀錄（含修改前後內容）。",
    sec_delete: "刪除設定",
    delete_hint: "刪除後 runner 下一輪起不再同步此表，且無法復原。若只是暫停，請改用「停用」。",
    delete_button: "刪除此設定",
    sec_identity: "登入身分",
    field_role: "角色",
    field_source: "登入方式",
    source_local: "本機帳號",
    source_oidc: "公司帳號（SSO）",
    field_session: "登入時效",
    sec_perms: "角色權限",
    perm_view: "檢視清單與設定",
    perm_edit: "新增、修改、啟用與停用",
    perm_delete: "刪除設定",
    your_role: "您的角色",
    perm_audit: "檢視稽核紀錄",
    perm_approve: "核准別人的變更申請",
    sec_my_perms: "我的權限",
    perm_allowed: "可以",
    perm_denied: "不可以",
    nav_audit: "稽核紀錄",
    f_action: "動作",
    f_target: "設定名稱",
    f_from: "起日",
    f_to: "迄日",
    col_time: "時間",
    col_ip: "來源 IP",
    col_detail: "異動內容",
    prev: "上一頁",
    first: "第一頁",
    last: "最後一頁",
    per_page: "每頁",
    per_page_unit: "筆",
    go_to: "跳至第",
    page_unit: "頁",
    go: "前往",
    next: "下一頁",
    audit_empty: "沒有符合條件的紀錄",
    audit_note: "登入與所有異動都會記錄，預設新的在前。",
    nav_requests: "變更申請",
    msg_submitted: "已送出變更申請，等待核准者核准後才會生效。",
    msg_applied: "已核准並套用。",
    msg_rejected: "已退回。",
    msg_withdrawn: "已撤回。",
    err_request_decided: "這個申請已經被處理過了（可能別人剛核准或退回）。",
    tab_pending: "待核准",
    tab_all: "全部",
    col_id: "編號",
    col_requester: "申請人",
    col_kind: "類型",
    col_tables: "同步表",
    col_decided_by: "處理人",
    requests_empty: "沒有變更申請。",
    requests_note: "開啟了核准流程：每個變更都要由另一位核准者（或管理者）核准才會生效，不能核准自己的申請。核准時會再檢查每張表在申請之後有沒有被改過，有的話就不套用。",
    approve: "核准並套用",
    reject: "退回",
    withdraw: "撤回申請",
    note_label: "備註（選填）",
    own_request: "這是你自己送出的申請，需要由另一位核准者核准。",
    approve_confirm: "確定核准並立即套用這些變更嗎？",
    approval_banner: "此環境需要核准：按下按鈕會送出變更申請，核准後才會生效。",
    submit_request: "送出申請",
    request_result: "結果",
    request_note: "備註",
    request_decided: "處理時間",
    msg_restore_same: "目前的設定已經是這個版本，沒有變更。",
    history: "變更歷史",
    history_note: "這張表的每一次變更（最新的在前）。可以把表還原成任一次變更「之前」或「之後」的版本；還原也會記一筆稽核。",
    history_gone: "這張表目前不存在（已刪除）。還原任一版本會重新建立它。",
    history_empty: "沒有變更紀錄（超過稽核保留期的紀錄已被清除）。",
    history_more: "只列出最近 200 筆，更早的請到稽核紀錄查詢。",
    restore_before: "還原成修改前",
    restore_after: "還原成這一版",
    restore_confirm: "確定要把設定還原成這個版本嗎？",
    err_restore_missing: "找不到這筆紀錄或它沒有可還原的版本（可能已超過稽核保留期）。",
    col_by: "操作者",
    export_button: "匯出 JSON",
    import_button: "匯入 JSON",
    import_title: "匯入 JSON",
    import_help: "選擇檔案或貼上 JSON，先預覽差異，確認後才會寫入。檔案裡的表會新增或更新；檔案裡沒有的表不會被刪除或停用。只要有一個錯誤，整份都不會套用。",
    import_file: "選擇 JSON 檔",
    import_paste: "JSON 內容",
    import_preview: "預覽變更",
    import_apply: "確認匯入",
    import_confirm: "確定要套用這些變更嗎？",
    import_back: "返回修改",
    import_errors: "檔案有錯誤，修正後再預覽（以下都不會套用）：",
    import_nothing: "跟目前的設定完全相同，沒有需要變更的表。",
    import_stale: "預覽之後有人修改了同步表，以下是重新比對的結果，請再確認一次。",
    import_format: "格式（與「匯出 JSON」的檔案相同）",
    import_summary_new: "新增",
    import_summary_update: "修改",
    import_summary_same: "不變",
    import_show_same: "列出不變的表",
    import_row_changed: "這張表剛被別人修改",
    err_forbidden: "您的角色沒有執行此操作的權限。",
    err_not_found: "找不到這筆設定。",
    err_bad_name: "名稱格式錯誤。",
    err_name_format: "名稱必須是 OWNER.TABLE，只能包含英數字與 _ $ #。",
};

pub static EN: Texts = Texts {
    lang: Lang::En,
    html_lang: "en",
    app_name: "Doris Loader",
    app_sub: "Data Sync Management",
    logout: "Sign out",
    menu: "Menu",
    footer_notice: "Internal system for authorized staff only. Every sign-in and change is audited.",
    nav_sync: "Data sync",
    nav_tables: "Sync tables",
    nav_new: "New sync table",
    nav_system: "System",
    nav_account: "My account",
    language: "Language",
    time_zone: "Time zone",
    role_viewer: "Viewer",
    role_editor: "Editor",
    role_approver: "Approver",
    role_admin: "Admin",
    error_title: "Unable to complete the request",
    error_code: "Error code",
    back_to_list: "Back to sync tables",
    login_page: "Sign in",
    login_lead: "Manage the CDC sync settings from Oracle to Doris. Changes take effect on the next scheduled run and are fully audited.",
    login_title: "Sign in",
    login_hint: "Enter your username and password.",
    user: "Username",
    password: "Password",
    sign_in: "Sign in",
    or: "or",
    sso_button: "Sign in with company account (SSO)",
    login_notice: "For authorized staff only. Every sign-in and action is logged with user, time and source IP. Repeated failures lock the account for a while.",
    err_bad_login: "Wrong username or password.",
    err_locked: "Too many failed attempts. Try again later.",
    err_sso: "SSO sign-in failed. Try again; if it keeps failing, contact the administrator.",
    err_sso_norole: "Your company account has no Doris Loader role. Ask an administrator to add you to the right group.",
    new_button: "+ New sync table",
    stat_total: "Total",
    stat_enabled: "Enabled",
    stat_disabled: "Disabled",
    all: "All",
    filter: "Filter",
    apply: "Apply",
    clear_one: "Clear",
    filters_label: "Filters",
    clear_filters: "Clear filters",
    filter_text: "Contains…",
    sort_hint: "Click a column title to sort",
    show_changes: "Diff",
    col_status: "Status",
    col_name: "Source table",
    col_updated: "Last changed",
    col_actions: "Actions",
    edit: "Edit",
    view: "View",
    enable: "Enable",
    disable: "Disable",
    status_on: "Enabled",
    status_off: "Disabled",
    empty: "No sync tables yet",
    desc_view: "Your role is Viewer: read only.",
    back: "Back to list",
    sec_basic: "General",
    field_name: "Source table",
    name_placeholder: "e.g. ERP.ORDERS",
    name_fixed_hint: "The source table is the key and cannot change; to rename, add a new row and delete the old one.",
    name_help: "Oracle OWNER.TABLE, e.g. ERP.ORDERS; letters, digits and _ $ # only; cannot change once created.",
    enabled_short: "Enabled",
    enabled_help: "The runner reads enabled rows only; once disabled, the table is not synced from the next run on.",
    field_status: "Status",
    cancel: "Cancel",
    sec_record: "Record",
    sec_help: "Notes",
    sec_options: "Sync options",
    sec_target: "Doris target table",
    days_unit: "days",
    oracle_lookup: "Look up in Oracle",
    oracle_title: "Oracle table",
    oracle_off: "No Oracle connection is set up here (start with --oracle-dsn and --oracle-user), so lookup is unavailable.",
    oracle_loading: "Loading…",
    close: "Close",
    use_as_uk: "Use as UK columns",
    meta_columns: "Columns",
    meta_keys: "Primary and unique keys",
    meta_indexes: "Indexes",
    meta_partitions: "Partitions",
    meta_none: "None",
    meta_not_found: "Oracle has no such table, or the connecting account may not read its details.",
    meta_name: "Name",
    meta_type: "Type",
    meta_cols: "Columns",
    meta_part_by: "Partitioned by",
    meta_part_count: "Partitions",
    meta_part_key: "Partition key",
    meta_not_partitioned: "Not partitioned",
    yes: "Yes",
    no: "No",
    help_options: "After saving, the runner applies the new settings on its next run.",
    help_conflict: "If someone changed this row after you opened it, saving is refused so their change is not overwritten.",
    help_audit: "Every change is written to the audit log, with the settings before and after.",
    sec_delete: "Delete",
    delete_hint: "From the next run on, the runner stops syncing this table. This cannot be undone; to pause, use Disable instead.",
    delete_button: "Delete this setting",
    sec_identity: "Signed in as",
    field_role: "Role",
    field_source: "Sign-in method",
    source_local: "Local account",
    source_oidc: "Company account (SSO)",
    field_session: "Session",
    sec_perms: "Role permissions",
    perm_view: "View list and settings",
    perm_edit: "Add, change, enable, disable",
    perm_delete: "Delete settings",
    your_role: "Your role",
    perm_audit: "View audit log",
    perm_approve: "Approve other people's change requests",
    sec_my_perms: "My permissions",
    perm_allowed: "Allowed",
    perm_denied: "Not allowed",
    nav_audit: "Audit log",
    f_action: "Action",
    f_target: "Setting",
    f_from: "From",
    f_to: "To",
    col_time: "Time",
    col_ip: "Source IP",
    col_detail: "Change",
    prev: "Previous",
    first: "First",
    last: "Last",
    per_page: "Show",
    per_page_unit: "per page",
    go_to: "Page",
    page_unit: "",
    go: "Go",
    next: "Next",
    audit_empty: "No matching records",
    audit_note: "Every sign-in and change is recorded; newest first by default.",
    nav_requests: "Change requests",
    msg_submitted: "Change request sent. It takes effect once an approver approves it.",
    msg_applied: "Approved and applied.",
    msg_rejected: "Rejected.",
    msg_withdrawn: "Withdrawn.",
    err_request_decided: "This request was already decided (someone may have just approved or rejected it).",
    tab_pending: "Pending",
    tab_all: "All",
    col_id: "No.",
    col_requester: "Requested by",
    col_kind: "Kind",
    col_tables: "Tables",
    col_decided_by: "Decided by",
    requests_empty: "No change requests.",
    requests_note: "Approval is on: every change takes effect only after another approver (or admin) approves it; nobody approves their own. On approval each table is checked again: if it changed after the request, nothing is applied.",
    approve: "Approve and apply",
    reject: "Reject",
    withdraw: "Withdraw",
    note_label: "Note (optional)",
    own_request: "This is your own request: another approver has to approve it.",
    approve_confirm: "Approve and apply these changes now?",
    approval_banner: "This environment needs approval: the button sends a change request, which takes effect once approved.",
    submit_request: "Send request",
    request_result: "Result",
    request_note: "Note",
    request_decided: "Decided at",
    msg_restore_same: "The settings already are this version; nothing changed.",
    history: "History",
    history_note: "Every change to this table, newest first. You can put the table back to the version before or after any change; a restore is logged too.",
    history_gone: "This table does not exist now (deleted). Restoring a version creates it again.",
    history_empty: "No changes recorded (events older than the audit retention are gone).",
    history_more: "Only the latest 200 are listed; see the audit log for older ones.",
    restore_before: "Restore the version before",
    restore_after: "Restore this version",
    restore_confirm: "Put the settings back to this version?",
    err_restore_missing: "That event, or a version to restore in it, was not found (it may be older than the audit retention).",
    col_by: "By",
    export_button: "Export JSON",
    import_button: "Import JSON",
    import_title: "Import JSON",
    import_help: "Choose a file or paste JSON, check the preview, then confirm; nothing is written before that. Tables in the file are created or updated; tables not in the file are never deleted or disabled. One error anywhere and nothing is applied.",
    import_file: "Choose a JSON file",
    import_paste: "JSON",
    import_preview: "Preview changes",
    import_apply: "Import",
    import_confirm: "Apply these changes?",
    import_back: "Edit JSON",
    import_errors: "The file has errors; fix them and preview again (nothing below is applied):",
    import_nothing: "Same as the current settings: no table needs a change.",
    import_stale: "Someone changed the sync tables after the preview. This is the new comparison; please check it again.",
    import_format: "Format (the same as an \"Export JSON\" file)",
    import_summary_new: "New",
    import_summary_update: "Changed",
    import_summary_same: "Unchanged",
    import_show_same: "List unchanged tables",
    import_row_changed: "someone changed this table just now",
    err_forbidden: "Your role is not allowed to do this.",
    err_not_found: "This setting does not exist.",
    err_bad_name: "Malformed name.",
    err_name_format: "The name must be OWNER.TABLE, with letters, digits and _ $ # only.",
};
