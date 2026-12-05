//! Who is logged in and what they may do.
//!
//! Login sources (local password file today, Keycloak OIDC later) only have to produce an
//! [`Identity`]; everything after that — the session, the role checks on every page — is the
//! same whichever source it came from. Pages check a [`Role`], never a user name.

pub mod local;
pub mod oidc;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Sessions and sign-in failures kept in the database instead of memory (--shared-sessions,
/// PostgreSQL), so several replicas behind one Service share them. Every call blocks: callers
/// run it on a blocking thread.
pub trait Shared: Send + Sync {
    /// `token_hash` = SHA-256 of the cookie token: a copy of the table gives no usable cookies
    fn session_put(&self, token_hash: &str, id: &Identity) -> Result<(), String>;
    /// the identity, if the session exists and is within both limits (also marks it used now)
    fn session_get(&self, token_hash: &str, idle_secs: u64, max_secs: u64) -> Result<Option<Identity>, String>;
    fn session_delete(&self, token_hash: &str) -> Result<(), String>;
    fn session_purge(&self, idle_secs: u64, max_secs: u64) -> Result<(), String>;
    /// failures of `key` within the last `lock_secs` have reached `max`
    fn fail_locked(&self, key: &str, max: u32, lock_secs: u64) -> Result<bool, String>;
    /// one more failure (counting restarts after `lock_secs` without one)
    fn fail_add(&self, key: &str, lock_secs: u64) -> Result<(), String>;
    fn fail_clear(&self, key: &str) -> Result<(), String>;
    fn fail_purge(&self, lock_secs: u64) -> Result<(), String>;
    /// One writer across all replicas: held until the returned value is dropped.
    fn lock_writes(&self) -> Result<Box<dyn std::any::Any + Send>, String>;
}

pub fn hash_token(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

async fn on_db<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

/// Ordered: a higher role can do everything a lower one can.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// read the table list and each table's settings
    Viewer,
    /// also add tables, change settings, enable / disable
    Editor,
    /// also approve other people's change requests
    Approver,
    /// also delete tables
    Admin,
}

impl Role {
    /// as stored in the shared session table (PostgreSQL only)
    #[cfg_attr(not(feature = "pg"), allow(dead_code))]
    pub fn code(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Editor => "editor",
            Role::Approver => "approver",
            Role::Admin => "admin",
        }
    }
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "viewer" => Some(Role::Viewer),
            "editor" => Some(Role::Editor),
            "approver" => Some(Role::Approver),
            "admin" => Some(Role::Admin),
            _ => None,
        }
    }
}

impl AuthSource {
    #[cfg_attr(not(feature = "pg"), allow(dead_code))]
    pub fn code(self) -> &'static str {
        match self {
            AuthSource::Local => "local",
            AuthSource::Oidc => "oidc",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum AuthSource {
    Local,
    /// Keycloak (OIDC); see oidc.rs
    Oidc,
}

/// The result of a successful login, whatever the source.
#[derive(Clone, Debug)]
pub struct Identity {
    /// stable id for the audit log: the local user name, or Keycloak's `sub` later
    pub user: String,
    pub role: Role,
    pub source: AuthSource,
}

struct Session {
    id: Identity,
    created: Instant,
    last_seen: Instant,
}

/// Server-side sessions, in memory (a restart logs everyone out) or in the database with
/// --shared-sessions. The cookie holds only a random token, so logging out (removing the
/// entry) takes effect at once.
pub struct Sessions {
    map: Mutex<HashMap<String, Session>>,
    idle: Duration,
    max_age: Duration,
    /// Some = sessions live in the database (shared by replicas), not in `map`
    shared: Option<Arc<dyn Shared>>,
}

impl Sessions {
    pub fn new(idle: Duration, max_age: Duration, shared: Option<Arc<dyn Shared>>) -> Sessions {
        Sessions { map: Mutex::new(HashMap::new()), idle, max_age, shared }
    }

    pub fn max_age(&self) -> Duration {
        self.max_age
    }

    pub fn idle(&self) -> Duration {
        self.idle
    }

    /// New random token for this identity. Always a new token on login (no session fixation).
    pub async fn create(&self, id: Identity) -> Result<String, String> {
        let mut b = [0u8; 32];
        OsRng.fill_bytes(&mut b);
        let token: String = b.iter().map(|x| format!("{x:02x}")).collect();
        if let Some(sh) = self.shared.clone() {
            let h = hash_token(&token);
            on_db(move || sh.session_put(&h, &id)).await?;
            return Ok(token);
        }
        let now = Instant::now();
        self.map.lock().unwrap().insert(token.clone(), Session { id, created: now, last_seen: now });
        Ok(token)
    }

    pub async fn get(&self, token: &str) -> Result<Option<Identity>, String> {
        if let Some(sh) = self.shared.clone() {
            let (h, idle, max) = (hash_token(token), self.idle.as_secs(), self.max_age.as_secs());
            return on_db(move || sh.session_get(&h, idle, max)).await;
        }
        let mut map = self.map.lock().unwrap();
        let now = Instant::now();
        let Some(s) = map.get_mut(token) else { return Ok(None) };
        if now - s.last_seen > self.idle || now - s.created > self.max_age {
            map.remove(token);
            return Ok(None);
        }
        s.last_seen = now;
        Ok(Some(s.id.clone()))
    }

    pub async fn remove(&self, token: &str) -> Result<(), String> {
        if let Some(sh) = self.shared.clone() {
            let h = hash_token(token);
            return on_db(move || sh.session_delete(&h)).await;
        }
        self.map.lock().unwrap().remove(token);
        Ok(())
    }

    pub async fn purge(&self) -> Result<(), String> {
        if let Some(sh) = self.shared.clone() {
            let (idle, max) = (self.idle.as_secs(), self.max_age.as_secs());
            return on_db(move || sh.session_purge(idle, max)).await;
        }
        let now = Instant::now();
        self.map
            .lock()
            .unwrap()
            .retain(|_, s| now - s.last_seen <= self.idle && now - s.created <= self.max_age);
        Ok(())
    }
}

/// Locks a key (user name or client IP) after too many failed logins in a row.
pub struct LoginLimiter {
    fails: Mutex<HashMap<String, (u32, Instant)>>,
    max_fails: u32,
    lock_for: Duration,
    /// Some = counted in the database; keys get `kind` in front ("user:", "ip:")
    shared: Option<Arc<dyn Shared>>,
    kind: &'static str,
}

impl LoginLimiter {
    pub fn new(kind: &'static str, max_fails: u32, lock_for: Duration, shared: Option<Arc<dyn Shared>>) -> LoginLimiter {
        LoginLimiter { fails: Mutex::new(HashMap::new()), max_fails, lock_for, shared, kind }
    }

    pub async fn locked(&self, key: &str) -> Result<bool, String> {
        if let Some(sh) = self.shared.clone() {
            let (k, max, lock) = (format!("{}:{key}", self.kind), self.max_fails, self.lock_for.as_secs());
            return on_db(move || sh.fail_locked(&k, max, lock)).await;
        }
        Ok(self.locked_mem(key))
    }

    pub async fn fail(&self, key: &str) -> Result<(), String> {
        if let Some(sh) = self.shared.clone() {
            let (k, lock) = (format!("{}:{key}", self.kind), self.lock_for.as_secs());
            return on_db(move || sh.fail_add(&k, lock)).await;
        }
        self.fail_mem(key);
        Ok(())
    }

    pub async fn clear(&self, key: &str) -> Result<(), String> {
        if let Some(sh) = self.shared.clone() {
            let k = format!("{}:{key}", self.kind);
            return on_db(move || sh.fail_clear(&k)).await;
        }
        self.fails.lock().unwrap().remove(key);
        Ok(())
    }

    pub async fn purge(&self) -> Result<(), String> {
        if let Some(sh) = self.shared.clone() {
            let lock = self.lock_for.as_secs();
            return on_db(move || sh.fail_purge(lock)).await;
        }
        let lock_for = self.lock_for;
        self.fails.lock().unwrap().retain(|_, (_, last)| last.elapsed() < lock_for);
        Ok(())
    }

    fn locked_mem(&self, key: &str) -> bool {
        let mut m = self.fails.lock().unwrap();
        match m.get(key) {
            Some(&(_, last)) if last.elapsed() >= self.lock_for => {
                m.remove(key);
                false
            }
            Some(&(n, _)) => n >= self.max_fails,
            None => false,
        }
    }

    fn fail_mem(&self, key: &str) {
        let mut m = self.fails.lock().unwrap();
        let e = m.entry(key.to_string()).or_insert((0, Instant::now()));
        e.0 += 1;
        e.1 = Instant::now();
    }
}
