//! Reserved for Keycloak (OIDC). Nothing here is wired up yet.
//!
//! Plan, so the rest of the program does not change when this is added:
//!
//! 1. Keycloak: a confidential client `cdc-console` (standard flow + PKCE S256) with client
//!    roles `viewer` / `editor` / `admin`, assigned to groups. A "User Client Role" mapper puts
//!    them into the ID token as `roles`.
//! 2. Two routes in web.rs:
//!    - `GET /login/sso`: make state, nonce and a PKCE verifier (keep them in a short-lived
//!      server-side map keyed by state), redirect to Keycloak's authorization endpoint.
//!    - `GET /login/callback`: check state, exchange the code (+ client secret, + PKCE
//!      verifier) for tokens, verify the ID token (signature from JWKS, iss, aud, exp, nonce).
//! 3. Turn the ID token into an [`Identity`](super::Identity): `user` = `sub` (or
//!    `preferred_username`), `role` = the highest of `roles` mapped with [`Role::parse`](super::Role::parse),
//!    `source` = `AuthSource::Oidc`. No known role → refuse (deny by default).
//! 4. Call `Sessions::create` exactly like the password login does. Logout additionally
//!    redirects to Keycloak's end_session_endpoint with `id_token_hint`.
//!
//! Endpoints come from `<issuer>/.well-known/openid-configuration`; settings would be
//! `--oidc-issuer`, `--oidc-client-id`, `--oidc-redirect` and the `OIDC_CLIENT_SECRET` env var.
//! Keep at least one local admin account as a way in when Keycloak is down.
