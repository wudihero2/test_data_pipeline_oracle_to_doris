mod audit;
mod diff;
mod auth;
mod store;
mod i18n;
mod meta;
#[cfg(feature = "oracle")]
mod oracle;
mod options;
mod transfer;
mod web;

use std::io::{BufRead, IsTerminal, Write};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

const HELP: &str = "\
Doris Loader (cdc-console): web page to edit the CDC runner's table list (Doris cdc_meta.sync_table)

USAGE
  cdc-console [serve] [options]     run the web server
  cdc-console hash-password         read a password from stdin, print its argon2 hash
                                    (for a line `user:role:hash` in the users file)

OPTIONS
  --listen ADDR             default 127.0.0.1:8080 (put nginx with HTTPS in front)
  --backend doris|pg        where settings and audit log live (default doris; pg needs a
                            build with --features pg)
  --pg HOSTPORT             PostgreSQL host[:port] (default 127.0.0.1:5432)
  --pg-db NAME              database (default postgres)
  --pg-user USER            default postgres; password from env PG_PASSWORD
  --oracle-dsn DSN          Oracle host:port/service for the 'look up in Oracle' button
                            (build with --features oracle; Instant Client at run time)
  --oracle-user USER        password from env ORACLE_PASSWORD
  --doris-host HOST         default 127.0.0.1
  --doris-port PORT         default 9030
  --doris-user USER         default root; password from env DORIS_PASSWORD
  --table DB.TABLE          default cdc_meta.sync_table (for pg: schema.table)
  --users FILE              default users.txt; lines `user:role:hash`, role = viewer|editor|admin
  --audit-table DB.TABLE    audit log table, default <db of --table>.audit_log
  --audit-log FILE          fallback file for audit events Doris did not accept
                            (default audit-fallback.log, JSON lines)
  --idle-minutes N          log out after N idle minutes (default 30)
  --max-hours N             log out N hours after login at the latest (default 8)
  --trust-proxy             client IP from X-Forwarded-For (only when behind your reverse proxy)
  --insecure-cookie         session cookie without Secure: plain-HTTP testing only
  --default-time-zone TZ    display time zone until a user picks one in the page, e.g.
                            Asia/Taipei (default UTC). Doris always stores UTC.
  --env-label TEXT          label in the header, e.g. 正式環境 (red if it says 正式/prod) or 測試環境
";

struct Args {
    listen: String,
    backend: String,
    oracle_dsn: String,
    oracle_user: String,
    pg: String,
    pg_db: String,
    pg_user: String,
    doris_host: String,
    doris_port: u16,
    doris_user: String,
    table: String,
    users: String,
    audit_log: String,
    audit_table: String,
    idle_minutes: u64,
    max_hours: u64,
    trust_proxy: bool,
    insecure_cookie: bool,
    env_label: String,
    default_tz: String,
}

fn parse_args() -> Result<Option<Args>, lexopt::Error> {
    use lexopt::prelude::*;
    let mut a = Args {
        listen: "127.0.0.1:8080".into(),
        backend: "doris".into(),
        oracle_dsn: String::new(),
        oracle_user: String::new(),
        pg: "127.0.0.1:5432".into(),
        pg_db: "postgres".into(),
        pg_user: "postgres".into(),
        doris_host: "127.0.0.1".into(),
        doris_port: 9030,
        doris_user: "root".into(),
        table: "cdc_meta.sync_table".into(),
        users: "users.txt".into(),
        audit_log: "audit-fallback.log".into(),
        audit_table: String::new(),
        idle_minutes: 30,
        max_hours: 8,
        trust_proxy: false,
        insecure_cookie: false,
        env_label: String::new(),
        default_tz: "UTC".into(),
    };
    let mut p = lexopt::Parser::from_env();
    while let Some(arg) = p.next()? {
        match arg {
            Value(v) if v == "serve" => {}
            Value(v) if v == "hash-password" => return Ok(None),
            Long("listen") => a.listen = p.value()?.parse()?,
            Long("backend") => a.backend = p.value()?.parse()?,
            Long("oracle-dsn") => a.oracle_dsn = p.value()?.parse()?,
            Long("oracle-user") => a.oracle_user = p.value()?.parse()?,
            Long("pg") => a.pg = p.value()?.parse()?,
            Long("pg-db") => a.pg_db = p.value()?.parse()?,
            Long("pg-user") => a.pg_user = p.value()?.parse()?,
            Long("doris-host") => a.doris_host = p.value()?.parse()?,
            Long("doris-port") => a.doris_port = p.value()?.parse()?,
            Long("doris-user") => a.doris_user = p.value()?.parse()?,
            Long("table") => a.table = p.value()?.parse()?,
            Long("users") => a.users = p.value()?.parse()?,
            Long("audit-log") => a.audit_log = p.value()?.parse()?,
            Long("audit-table") => a.audit_table = p.value()?.parse()?,
            Long("idle-minutes") => a.idle_minutes = p.value()?.parse()?,
            Long("max-hours") => a.max_hours = p.value()?.parse()?,
            Long("trust-proxy") => a.trust_proxy = true,
            Long("insecure-cookie") => a.insecure_cookie = true,
            Long("env-label") => a.env_label = p.value()?.parse()?,
            Long("default-time-zone") => a.default_tz = p.value()?.parse()?,
            Short('h') | Long("help") => {
                print!("{HELP}");
                std::process::exit(0);
            }
            _ => return Err(arg.unexpected()),
        }
    }
    Ok(Some(a))
}

fn hash_password_cmd() {
    let tty = std::io::stdin().is_terminal();
    let stty = |arg: &str| {
        let _ = std::process::Command::new("stty").arg(arg).stdin(std::process::Stdio::inherit()).status();
    };
    if tty {
        eprint!("password: ");
        let _ = std::io::stderr().flush();
        stty("-echo");
    }
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if tty {
        stty("echo");
        eprintln!();
    }
    let pw = line.trim_end_matches(['\r', '\n']);
    if read.is_err() || pw.len() < 12 {
        eprintln!("error: use a password of at least 12 characters");
        std::process::exit(2);
    }
    println!("{}", auth::local::hash_password(pw));
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("error: {msg}");
    std::process::exit(1);
}

#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(Some(a)) => a,
        Ok(None) => return hash_password_cmd(),
        Err(e) => fail(format!("{e}\n\n{HELP}")),
    };
    if !store::valid_table_ref(&args.table) {
        fail("--table must be db.table");
    }
    let audit_table = if args.audit_table.is_empty() {
        format!("{}.audit_log", args.table.split('.').next().unwrap())
    } else {
        args.audit_table.clone()
    };
    if !store::valid_table_ref(&audit_table) {
        fail("--audit-table must be db.table");
    }
    let Some(default_tz) = i18n::zone(&args.default_tz) else {
        fail(format!("--default-time-zone must be one of: {}", i18n::ZONES.join(", ")));
    };
    let _ = i18n::DEFAULT_TZ.set(default_tz);
    let n = auth::local::check_file(&args.users).unwrap_or_else(|e| fail(e));
    if n == 0 {
        fail(format!("{} has no accounts; add one with `cdc-console hash-password`", args.users));
    }
    // connect inside a blocking thread (the postgres client runs its own small runtime), and
    // fail at startup, not on the first page view, if the database or a table is not reachable
    let a2 = (args.backend.clone(), args.pg.clone(), args.pg_db.clone(), args.pg_user.clone(), args.doris_host.clone(), args.doris_port, args.doris_user.clone(), args.table.clone(), audit_table.clone());
    let store: Box<dyn store::Store> = tokio::task::spawn_blocking(move || {
        let (backend, pg, pg_db, pg_user, doris_host, doris_port, doris_user, table, audit_table) = a2;
        let s: Box<dyn store::Store> = match backend.as_str() {
            "doris" => {
                let password = std::env::var("DORIS_PASSWORD").unwrap_or_default();
                Box::new(store::doris::Doris::open(&doris_host, doris_port, &doris_user, &password, &table, &audit_table)?)
            }
            #[cfg(feature = "pg")]
            "pg" => {
                let password = std::env::var("PG_PASSWORD").unwrap_or_default();
                Box::new(store::pg::Pg::open(&pg, &pg_db, &pg_user, &password, &table, &audit_table)?)
            }
            #[cfg(not(feature = "pg"))]
            "pg" => {
                let _ = (pg, pg_db, pg_user);
                return Err("--backend pg: this binary was built without PostgreSQL support; rebuild with --features pg".to_string());
            }
            other => return Err(format!("--backend must be doris or pg, not {other}")),
        };
        s.list("UTC")?;
        s.count_audit(&store::AuditFilter::default()).map_err(|e| format!("audit table: {e}"))?;
        Ok::<_, String>(s)
    })
    .await
    .unwrap()
    .unwrap_or_else(|e| fail(e));
    let meta: Option<Box<dyn meta::MetaSource>> = if args.oracle_dsn.is_empty() {
        None
    } else {
        #[cfg(feature = "oracle")]
        {
            let (dsn, user) = (args.oracle_dsn.clone(), args.oracle_user.clone());
            let o = tokio::task::spawn_blocking(move || oracle::Oracle::open(&dsn, &user, &std::env::var("ORACLE_PASSWORD").unwrap_or_default()))
                .await
                .unwrap()
                .unwrap_or_else(|e| fail(e));
            Some(Box::new(o))
        }
        #[cfg(not(feature = "oracle"))]
        fail("--oracle-dsn: this binary was built without Oracle support; rebuild with --features oracle")
    };
    let _ = web::ORACLE_ON.set(meta.is_some());
    let _ = web::ENV_LABEL.set(args.env_label.clone());
    if args.insecure_cookie {
        eprintln!("warning: --insecure-cookie: the session cookie can travel over plain HTTP");
    }

    let app = Arc::new(web::App {
        store,
        meta,
        sessions: auth::Sessions::new(Duration::from_secs(args.idle_minutes * 60), Duration::from_secs(args.max_hours * 3600)),
        user_limiter: auth::LoginLimiter::new(5, Duration::from_secs(15 * 60)),
        ip_limiter: auth::LoginLimiter::new(30, Duration::from_secs(15 * 60)),
        verifier: auth::local::Verifier::new(&args.users),
        audit_fallback: audit::Fallback::open(&args.audit_log).unwrap_or_else(|e| fail(e)),
        write_lock: tokio::sync::Mutex::new(()),
        cookie_secure: !args.insecure_cookie,
        trust_proxy: args.trust_proxy,
    });

    // drop expired sessions and old login failures
    let bg = app.clone();
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(300));
        loop {
            t.tick().await;
            bg.sessions.purge();
            bg.user_limiter.purge();
            bg.ip_limiter.purge();
        }
    });

    let listener = tokio::net::TcpListener::bind(&args.listen).await.unwrap_or_else(|e| fail(format!("{}: {e}", args.listen)));
    eprintln!("Doris Loader on http://{} ({} accounts in {}, {} table {}, audit {})", args.listen, n, args.users, app.store.backend(), args.table, audit_table);
    axum::serve(listener, web::router(app).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .unwrap_or_else(|e| fail(e));
    eprintln!("Doris Loader stopped");
}

/// Ctrl-C, or SIGTERM (what Kubernetes and `docker stop` send): finish open requests, then exit.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).unwrap_or_else(|e| fail(format!("SIGTERM handler: {e}")));
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
