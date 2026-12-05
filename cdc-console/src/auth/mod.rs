//! Who is logged in and what they may do.
//!
//! Login sources (local password file today, Keycloak OIDC later) only have to produce an
//! [`Identity`]; everything after that — the session, the role checks on every page — is the
//! same whichever source it came from. Pages check a [`Role`], never a user name.

pub mod local;
pub mod oidc;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Ordered: a higher role can do everything a lower one can.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// read the table list and each table's settings
    Viewer,
    /// also add tables, change settings, enable / disable
    Editor,
    /// also delete tables
    Admin,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "viewer" => Some(Role::Viewer),
            "editor" => Some(Role::Editor),
            "admin" => Some(Role::Admin),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum AuthSource {
    Local,
    /// reserved for Keycloak; see oidc.rs
    #[allow(dead_code)]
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

/// Server-side sessions in memory. The cookie holds only a random token, so logging out
/// (removing the entry) takes effect at once. A restart logs everyone out.
pub struct Sessions {
    map: Mutex<HashMap<String, Session>>,
    idle: Duration,
    max_age: Duration,
}

impl Sessions {
    pub fn new(idle: Duration, max_age: Duration) -> Sessions {
        Sessions { map: Mutex::new(HashMap::new()), idle, max_age }
    }

    pub fn max_age(&self) -> Duration {
        self.max_age
    }

    pub fn idle(&self) -> Duration {
        self.idle
    }

    /// New random token for this identity. Always a new token on login (no session fixation).
    pub fn create(&self, id: Identity) -> String {
        let mut b = [0u8; 32];
        OsRng.fill_bytes(&mut b);
        let token: String = b.iter().map(|x| format!("{x:02x}")).collect();
        let now = Instant::now();
        self.map.lock().unwrap().insert(token.clone(), Session { id, created: now, last_seen: now });
        token
    }

    pub fn get(&self, token: &str) -> Option<Identity> {
        let mut map = self.map.lock().unwrap();
        let now = Instant::now();
        let s = map.get_mut(token)?;
        if now - s.last_seen > self.idle || now - s.created > self.max_age {
            map.remove(token);
            return None;
        }
        s.last_seen = now;
        Some(s.id.clone())
    }

    pub fn remove(&self, token: &str) {
        self.map.lock().unwrap().remove(token);
    }

    pub fn purge(&self) {
        let now = Instant::now();
        self.map
            .lock()
            .unwrap()
            .retain(|_, s| now - s.last_seen <= self.idle && now - s.created <= self.max_age);
    }
}

/// Locks a key (user name or client IP) after too many failed logins in a row.
pub struct LoginLimiter {
    fails: Mutex<HashMap<String, (u32, Instant)>>,
    max_fails: u32,
    lock_for: Duration,
}

impl LoginLimiter {
    pub fn new(max_fails: u32, lock_for: Duration) -> LoginLimiter {
        LoginLimiter { fails: Mutex::new(HashMap::new()), max_fails, lock_for }
    }

    pub fn locked(&self, key: &str) -> bool {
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

    pub fn fail(&self, key: &str) {
        let mut m = self.fails.lock().unwrap();
        let e = m.entry(key.to_string()).or_insert((0, Instant::now()));
        e.0 += 1;
        e.1 = Instant::now();
    }

    pub fn clear(&self, key: &str) {
        self.fails.lock().unwrap().remove(key);
    }

    pub fn purge(&self) {
        let lock_for = self.lock_for;
        self.fails.lock().unwrap().retain(|_, (_, last)| last.elapsed() < lock_for);
    }
}
