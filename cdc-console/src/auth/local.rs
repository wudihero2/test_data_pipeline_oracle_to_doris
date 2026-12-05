//! Local accounts: a text file, one account per line, `user:role:argon2-hash`.
//!
//!   # comment
//!   stan:admin:$argon2id$v=19$m=19456,t=2,p=1$...
//!   alice:editor:$argon2id$v=19$...
//!
//! The file is read again on every login attempt, so adding / removing an account or changing
//! a role needs no restart (sessions already open keep their role until they expire).
//! Make a hash with `cdc-console hash-password`.

use super::Role;
use argon2::password_hash::{SaltString, rand_core::OsRng};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use std::collections::HashMap;

struct Account {
    role: Role,
    hash: String,
}

fn load(path: &str) -> Result<HashMap<String, Account>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("users file {path}: {e}"))?;
    let mut out = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.splitn(3, ':');
        let (Some(user), Some(role), Some(hash)) = (it.next(), it.next(), it.next()) else {
            return Err(format!("{path}:{}: expected user:role:hash", i + 1));
        };
        let role = Role::parse(role).ok_or_else(|| format!("{path}:{}: role must be viewer, editor, approver or admin", i + 1))?;
        PasswordHash::new(hash).map_err(|e| format!("{path}:{}: bad hash: {e}", i + 1))?;
        out.insert(user.to_string(), Account { role, hash: hash.to_string() });
    }
    Ok(out)
}

/// Checks the file once at startup so a typo is reported before anyone tries to log in.
pub fn check_file(path: &str) -> Result<usize, String> {
    let n = load(path)?.len();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = std::fs::metadata(path)
            && m.permissions().mode() & 0o077 != 0 {
                eprintln!("warning: {path} is readable by other users; chmod 600 {path}");
            }
    }
    Ok(n)
}

pub struct Verifier {
    path: String,
    /// verified against when the user does not exist, so both cases take the same time
    dummy_hash: String,
}

impl Verifier {
    pub fn new(path: &str) -> Verifier {
        Verifier { path: path.to_string(), dummy_hash: hash_password("not-a-real-password") }
    }

    /// Slow on purpose (argon2): call from a blocking thread.
    /// Ok(None) = wrong user or password (the caller must not say which).
    pub fn verify(&self, user: &str, password: &str) -> Result<Option<Role>, String> {
        let accounts = load(&self.path)?;
        let (hash, role) = match accounts.get(user) {
            Some(a) => (a.hash.as_str(), Some(a.role)),
            None => (self.dummy_hash.as_str(), None),
        };
        let ok = PasswordHash::new(hash)
            .map(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
            .unwrap_or(false);
        Ok(if ok { role } else { None })
    }
}

pub fn hash_password(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default().hash_password(password.as_bytes(), &salt).expect("argon2").to_string()
}
