//! Sign-in through Keycloak (or any OpenID Connect provider): authorization code flow with PKCE.
//!
//! 1. `GET /login/sso`: [`Oidc::start`] makes a random state, nonce and PKCE verifier. They go
//!    into a short-lived HttpOnly cookie (so any replica can finish the sign-in) and the browser
//!    is sent to the provider's authorization endpoint.
//! 2. `GET /login/callback`: [`Oidc::finish`] checks that `state` matches the cookie, exchanges
//!    the code (+ client secret + PKCE verifier) at the token endpoint, and checks the ID token:
//!    `iss`, `aud` / `azp`, `exp` and `nonce`. The token comes straight from the token endpoint
//!    over the TLS connection this program opened, so its signature is not checked again
//!    (OpenID Connect Core 3.1.3.7 allows TLS server validation instead); use an https issuer.
//! 3. The role is the highest of the strings in the roles claim (default `roles`, a dotted path
//!    such as `resource_access.doris-loader.roles` also works) that [`Role::parse`] knows.
//!    No known role -> refused (deny by default). The user name is `preferred_username`.
//!
//! In Keycloak: a confidential client with standard flow and PKCE S256, client roles
//! viewer / editor / approver / admin given to groups, and a "User Client Role" mapper that
//! puts them into the ID token as `roles` (dev/keycloak/doris-loader-realm.json does all this).

use super::{AuthSource, Identity, Role};
use argon2::password_hash::rand_core::{OsRng, RngCore};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::Duration;

pub struct Config {
    /// e.g. https://sso.example.internal/realms/company
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    /// this program's callback as the browser reaches it: https://<host>/login/callback
    pub redirect: String,
    pub roles_claim: String,
}

#[derive(Clone)]
struct Endpoints {
    authorization: String,
    token: String,
    end_session: Option<String>,
}

pub struct Oidc {
    cfg: Config,
    /// from <issuer>/.well-known/openid-configuration, fetched once (again after a failure)
    endpoints: Mutex<Option<Endpoints>>,
    agent: ureq::Agent,
}

/// Why a sign-in did not work: `NoRole` is shown to the user as such, everything else as a
/// generic "SSO sign-in failed" (the detail goes to the log).
#[derive(Debug)]
pub enum Failure {
    NoRole(String),
    Invalid(String),
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// base64url without padding
pub fn b64url_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// base64url (padding and the standard alphabet's + / also accepted)
pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes().filter(|c| *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// percent-encoding for a query parameter value
pub fn qenc(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// the claim at a dotted path ("roles", "resource_access.doris-loader.roles")
fn claim<'a>(claims: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(claims, |v, k| v.get(k))
}

/// The ID token's payload. Its signature is not checked: see the module comment.
fn id_token_claims(jwt: &str) -> Result<Value, String> {
    let payload = jwt.split('.').nth(1).ok_or("ID token is not a JWT")?;
    let bytes = b64url_decode(payload).ok_or("ID token payload is not base64url")?;
    serde_json::from_slice(&bytes).map_err(|e| format!("ID token payload: {e}"))
}

/// Checks the claims against what this sign-in expects and turns them into an identity.
fn identity(claims: &Value, cfg: &Config, nonce: &str, now: u64) -> Result<Identity, Failure> {
    let bad = |m: String| Err(Failure::Invalid(m));
    if claims["iss"].as_str() != Some(cfg.issuer.as_str()) {
        return bad(format!("iss {} is not {}", claims["iss"], cfg.issuer));
    }
    let aud_ok = match &claims["aud"] {
        Value::String(a) => a == &cfg.client_id,
        Value::Array(a) => a.iter().any(|x| x.as_str() == Some(cfg.client_id.as_str())),
        _ => false,
    };
    if !aud_ok {
        return bad(format!("aud {} does not contain {}", claims["aud"], cfg.client_id));
    }
    if let Some(azp) = claims.get("azp").and_then(Value::as_str)
        && azp != cfg.client_id
    {
        return bad(format!("azp {azp} is not {}", cfg.client_id));
    }
    // a minute of leeway for clock differences
    if claims["exp"].as_u64().is_none_or(|exp| exp + 60 < now) {
        return bad("ID token expired".into());
    }
    if claims["nonce"].as_str() != Some(nonce) {
        return bad("nonce does not match".into());
    }
    let user = claims["preferred_username"].as_str().or(claims["sub"].as_str()).unwrap_or("").to_string();
    if user.is_empty() || user.len() > 128 {
        return bad("no user name in the ID token".into());
    }
    let role = claim(claims, &cfg.roles_claim)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| r.as_str().and_then(Role::parse))
        .max();
    match role {
        Some(role) => Ok(Identity { user, role, source: AuthSource::Oidc }),
        None => Err(Failure::NoRole(user)),
    }
}

impl Oidc {
    pub fn new(cfg: Config) -> Oidc {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build();
        Oidc { cfg: Config { issuer: cfg.issuer.trim_end_matches('/').to_string(), ..cfg }, endpoints: Mutex::new(None), agent }
    }

    pub fn issuer(&self) -> &str {
        &self.cfg.issuer
    }

    /// Discovery (blocking). Cached once it worked.
    pub fn endpoints_ok(&self) -> Result<(), String> {
        self.endpoints().map(|_| ())
    }

    fn endpoints(&self) -> Result<Endpoints, String> {
        if let Some(e) = self.endpoints.lock().unwrap().clone() {
            return Ok(e);
        }
        let url = format!("{}/.well-known/openid-configuration", self.cfg.issuer);
        let doc: Value = self
            .agent
            .get(&url)
            .call()
            .map_err(|e| format!("OIDC discovery {url}: {e}"))?
            .into_string()
            .map_err(|e| format!("OIDC discovery {url}: {e}"))
            .and_then(|s| serde_json::from_str(&s).map_err(|e| format!("OIDC discovery {url}: {e}")))?;
        if doc["issuer"].as_str() != Some(self.cfg.issuer.as_str()) {
            return Err(format!("OIDC discovery: issuer {} is not --oidc-issuer {}", doc["issuer"], self.cfg.issuer));
        }
        let field = |k: &str| doc[k].as_str().map(str::to_string).ok_or_else(|| format!("OIDC discovery: no {k}"));
        let e = Endpoints { authorization: field("authorization_endpoint")?, token: field("token_endpoint")?, end_session: doc["end_session_endpoint"].as_str().map(str::to_string) };
        *self.endpoints.lock().unwrap() = Some(e.clone());
        Ok(e)
    }

    /// Where to send the browser, and the value for the temporary cookie ("state.nonce.verifier").
    pub fn start(&self) -> Result<(String, String), String> {
        let e = self.endpoints()?;
        let (state, nonce, verifier) = (random_hex(16), random_hex(16), random_hex(32));
        let challenge = b64url_encode(&Sha256::digest(verifier.as_bytes()));
        let url = format!(
            "{}?response_type=code&client_id={}&redirect_uri={}&scope=openid&state={state}&nonce={nonce}&code_challenge={challenge}&code_challenge_method=S256",
            e.authorization,
            qenc(&self.cfg.client_id),
            qenc(&self.cfg.redirect)
        );
        Ok((url, format!("{state}.{nonce}.{verifier}")))
    }

    /// The callback: `code` and `state` from the query, `cookie` from [`Oidc::start`].
    pub fn finish(&self, code: &str, state: &str, cookie: &str) -> Result<Identity, Failure> {
        let invalid = |m: String| Failure::Invalid(m);
        let mut parts = cookie.split('.');
        let (Some(c_state), Some(nonce), Some(verifier)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(invalid("no sign-in in progress (cookie missing or expired)".into()));
        };
        // compare without an early exit, so timing says nothing about the state
        if c_state.len() != state.len() || c_state.bytes().zip(state.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) != 0 {
            return Err(invalid("state does not match".into()));
        }
        let e = self.endpoints().map_err(invalid)?;
        let resp = self.agent.post(&e.token).send_form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &self.cfg.redirect),
            ("client_id", &self.cfg.client_id),
            ("client_secret", &self.cfg.client_secret),
            ("code_verifier", verifier),
        ]);
        let body = match resp {
            Ok(r) => r.into_string().map_err(|e| invalid(format!("token response: {e}")))?,
            Err(ureq::Error::Status(code, r)) => {
                let text: String = r.into_string().unwrap_or_default().chars().take(300).collect();
                return Err(invalid(format!("token endpoint answered {code}: {text}")));
            }
            Err(e) => return Err(invalid(format!("token endpoint: {e}"))),
        };
        let tokens: Value = serde_json::from_str(&body).map_err(|e| invalid(format!("token response: {e}")))?;
        let jwt = tokens["id_token"].as_str().ok_or_else(|| invalid("no id_token in the token response".into()))?;
        let claims = id_token_claims(jwt).map_err(invalid)?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        identity(&claims, &self.cfg, nonce, now)
    }

    /// The provider's logout page, coming back to `back` (None = the provider has none).
    pub fn logout_url(&self, back: &str) -> Option<String> {
        let e = self.endpoints.lock().unwrap().clone()?;
        Some(format!("{}?client_id={}&post_logout_redirect_uri={}", e.end_session?, qenc(&self.cfg.client_id), qenc(back)))
    }

    /// this program's sign-in page, from the callback URL (…/login/callback -> …/login)
    pub fn login_page_url(&self) -> String {
        self.cfg.redirect.strip_suffix("/callback").unwrap_or(&self.cfg.redirect).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg() -> Config {
        Config { issuer: "https://kc/realms/r".into(), client_id: "dl".into(), client_secret: String::new(), redirect: "https://dl/login/callback".into(), roles_claim: "roles".into() }
    }

    #[test]
    fn base64url() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", &[0xfb, 0xff, 0xfe]] {
            assert_eq!(b64url_decode(&b64url_encode(data)).unwrap(), data);
        }
        assert_eq!(b64url_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(b64url_encode(&[0xfb, 0xff]), "-_8");
        // RFC 7636 appendix B
        assert_eq!(b64url_encode(&Sha256::digest(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn claims_checked() {
        let good = json!({"iss":"https://kc/realms/r","aud":"dl","azp":"dl","exp":2000,"nonce":"n","preferred_username":"bob","roles":["viewer","editor","other"]});
        let id = identity(&good, &cfg(), "n", 1000).unwrap();
        assert_eq!((id.user.as_str(), id.role), ("bob", Role::Editor));
        let with = |k: &str, v: Value| {
            let mut c = good.clone();
            c[k] = v;
            identity(&c, &cfg(), "n", 1000)
        };
        assert!(matches!(with("iss", json!("https://evil")), Err(Failure::Invalid(_))));
        assert!(matches!(with("aud", json!(["x"])), Err(Failure::Invalid(_))));
        assert!(with("aud", json!(["x", "dl"])).is_ok());
        assert!(matches!(with("azp", json!("x")), Err(Failure::Invalid(_))));
        assert!(matches!(with("exp", json!(900)), Err(Failure::Invalid(_))));
        assert!(matches!(with("nonce", json!("other")), Err(Failure::Invalid(_))));
        assert!(matches!(with("roles", json!(["other"])), Err(Failure::NoRole(u)) if u == "bob"));
        let nested = json!({"iss":"https://kc/realms/r","aud":"dl","exp":2000,"nonce":"n","sub":"u1","resource_access":{"dl":{"roles":["admin"]}}});
        let c = Config { roles_claim: "resource_access.dl.roles".into(), ..cfg() };
        assert_eq!(identity(&nested, &c, "n", 1000).unwrap().role, Role::Admin);
    }
}
