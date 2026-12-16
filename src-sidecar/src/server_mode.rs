//! Server mode: the login gate the hosted build needs, in Rust.
//!
//! DB Desk is written as a local app — the API trusts anything that reaches 127.0.0.1. `DBDESK_SERVER=1` puts the
//! same process behind a password so it can be hosted in a container, and turns off the two things that are safe on
//! your own machine but not on a shared server: SSH tunnels (`DBDESK_ALLOW_TUNNELS=1` re-enables) and SQLite/local
//! files (`DBDESK_ALLOW_LOCAL_FILES=1`).
//!
//! This is a straight port of `backend/server_auth.py`, and that is deliberate in three places:
//!
//! - **the password format is unchanged** (`scrypt$n$r$p$salt$digest`), so a `server.json` written by the Python
//!   build keeps working after the upgrade — nobody has to reset their password because the engine changed;
//! - **the cookie names and TTLs are unchanged**, so a browser that was signed in stays signed in;
//! - **the login page is the same page**, byte for byte, because it is the first thing an operator sees.
//!
//! Threat model, stated plainly: one operator, one password, one session cookie. It is not multi-tenant — anyone
//! who can log in sees every connection.

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Json, Response};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;

pub const SESSION_COOKIE: &str = "dbdesk_session";
pub const CSRF_COOKIE: &str = "dbdesk_csrf";
pub const CSRF_HEADER: &str = "x-dbdesk-csrf";
pub const SESSION_TTL: u64 = 12 * 60 * 60;
pub const LOGIN_WINDOW: u64 = 15 * 60;
pub const LOGIN_MAX_FAILURES: usize = 10;

const TUNNEL_KEYS: [&str; 4] = ["ssh_host", "ssh_key", "ssh_user", "tunnel_command"];

/// Is this process the hosted build?
pub fn server_mode() -> bool {
    std::env::var("DBDESK_SERVER").map(|value| value == "1").unwrap_or(false)
}

pub fn tunnels_allowed() -> bool {
    std::env::var("DBDESK_ALLOW_TUNNELS").map(|value| value == "1").unwrap_or(false)
}

pub fn local_files_allowed() -> bool {
    std::env::var("DBDESK_ALLOW_LOCAL_FILES").map(|value| value == "1").unwrap_or(false)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|span| span.as_secs())
        .unwrap_or(0)
}

// --------------------------------------------------------------------------- password

/// `scrypt$16384$8$1$<salt hex>$<digest hex>` — the exact shape the Python build wrote.
pub fn hash_password(password: &str, n: u64, r: u32, p: u32) -> Result<String, String> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|error| format!("no randomness: {error}"))?;
    let digest = scrypt_raw(password.as_bytes(), &salt, n, r, p, 32)?;
    Ok(format!("scrypt${n}${r}${p}${}${}", hex(&salt), hex(&digest)))
}

pub fn hash_password_default(password: &str) -> Result<String, String> {
    hash_password(password, 2u64.pow(14), 8, 1)
}

fn scrypt_raw(password: &[u8], salt: &[u8], n: u64, r: u32, p: u32, len: usize) -> Result<Vec<u8>, String> {
    // scrypt 0.12 drops the output length from Params::new; the buffer below decides how many bytes are written,
    // and `out` is allocated at exactly `len`, so a stored hash of any length still verifies.
    let params = scrypt::Params::new((n as f64).log2() as u8, r, p)
        .map_err(|error| format!("scrypt parameters: {error}"))?;
    let mut out = vec![0u8; len];
    scrypt::scrypt(password, salt, &params, &mut out).map_err(|error| format!("scrypt: {error}"))?;
    Ok(out)
}

/// Constant-time check against a stored hash. A malformed hash is a *false*, never a panic.
pub fn verify_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 6 || parts[0] != "scrypt" {
        return false;
    }
    let (Ok(n), Ok(r), Ok(p)) = (parts[1].parse::<u64>(), parts[2].parse::<u32>(), parts[3].parse::<u32>()) else {
        return false;
    };
    let (Some(salt), Some(expected)) = (unhex(parts[4]), unhex(parts[5])) else {
        return false;
    };
    if expected.is_empty() {
        return false;
    }
    match scrypt_raw(password.as_bytes(), &salt, n, r, p, expected.len()) {
        Ok(digest) => digest.ct_eq(&expected).into(),
        Err(_) => false,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

// --------------------------------------------------------------------------- state on disk

fn home() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("DBDESK_HOME").unwrap_or_else(|_| ".".into()))
}

fn load_state_at(home: &std::path::Path) -> Value {
    std::fs::read_to_string(home.join("server.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| json!({}))
}

fn save_state_at(home: &std::path::Path, state: &Value) -> Result<(), String> {
    let path = home.join("server.json");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let temporary = path.with_extension("tmp");
    let text = serde_json::to_string_pretty(state).map_err(|error| format!("server.json: {error}"))?;
    std::fs::write(&temporary, text).map_err(|error| format!("{}: {error}", temporary.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, &path).map_err(|error| format!("{}: {error}", path.display()))
}

/// An explicit hash wins, then one on disk, then a plain password from the environment (hashed once and written, so
/// a container restart does not log everybody out).
pub fn configured_password_hash() -> String {
    let explicit = std::env::var("DBDESK_SERVER_PASSWORD_HASH").unwrap_or_default();
    let plain = std::env::var("DBDESK_SERVER_PASSWORD").unwrap_or_default();
    let home = home();
    resolve_password_hash(&explicit, &home, &plain)
}

/// The decision, with its inputs handed in: an explicit hash wins, then one on disk, then a plain password which is
/// hashed once and written so a restart does not invalidate every session.
pub fn resolve_password_hash(explicit: &str, home: &std::path::Path, plain: &str) -> String {
    if !explicit.trim().is_empty() {
        return explicit.trim().to_string();
    }
    let state = load_state_at(home);
    if let Some(stored) = state.get("password_hash").and_then(Value::as_str).filter(|text| !text.is_empty()) {
        return stored.to_string();
    }
    if plain.is_empty() {
        return String::new();
    }
    let Ok(hashed) = hash_password_default(plain) else {
        return String::new();
    };
    let mut state = state;
    state["password_hash"] = json!(hashed);
    let _ = save_state_at(home, &state);
    hashed
}

// --------------------------------------------------------------------------- sessions and throttle

#[derive(Default)]
pub struct Sessions {
    expires: Mutex<HashMap<String, u64>>,
}

impl Sessions {
    pub fn issue(&self) -> String {
        let mut bytes = [0u8; 32];
        let _ = getrandom::fill(&mut bytes);
        let token = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes);
        if let Ok(mut map) = self.expires.lock() {
            map.insert(token.clone(), now() + SESSION_TTL);
        }
        token
    }

    pub fn valid(&self, token: Option<&str>) -> bool {
        let Some(token) = token.filter(|text| !text.is_empty()) else {
            return false;
        };
        let Ok(mut map) = self.expires.lock() else { return false };
        match map.get(token) {
            None => false,
            Some(&expiry) if expiry < now() => {
                map.remove(token);
                false
            }
            Some(_) => true,
        }
    }

    pub fn drop_token(&self, token: Option<&str>) {
        if let (Some(token), Ok(mut map)) = (token, self.expires.lock()) {
            map.remove(token);
        }
    }
}

#[derive(Default)]
pub struct Throttle {
    failures: Mutex<HashMap<String, Vec<u64>>>,
}

impl Throttle {
    fn recent(&self, key: &str) -> Vec<u64> {
        let Ok(mut map) = self.failures.lock() else { return Vec::new() };
        let cutoff = now().saturating_sub(LOGIN_WINDOW);
        let kept: Vec<u64> = map.get(key).map(|stamps| stamps.iter().copied().filter(|t| *t > cutoff).collect()).unwrap_or_default();
        if kept.is_empty() {
            map.remove(key);
        } else {
            map.insert(key.to_string(), kept.clone());
        }
        kept
    }

    pub fn blocked(&self, key: &str) -> bool {
        self.recent(key).len() >= LOGIN_MAX_FAILURES
    }

    pub fn record_failure(&self, key: &str) {
        if let Ok(mut map) = self.failures.lock() {
            map.entry(key.to_string()).or_default().push(now());
        }
    }

    pub fn reset(&self, key: &str) {
        if let Ok(mut map) = self.failures.lock() {
            map.remove(key);
        }
    }
}

/// Everything server mode needs, shared by the middleware and the auth routes.
#[derive(Default)]
pub struct ServerMode {
    pub sessions: Sessions,
    pub throttle: Throttle,
}

impl ServerMode {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

// --------------------------------------------------------------------------- request helpers

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key.trim() == name).then(|| value.trim().to_string())
    })
}

fn header_text(headers: &HeaderMap, name: &str) -> String {
    headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or("").trim().to_string()
}

/// Forwarded client headers are only believable when the request came through a proxy on this machine or a
/// private network. A directly exposed server sees the attacker's own public socket; trusting a
/// `CF-Connecting-IP` header there let a password guesser rotate the throttle key on every attempt.
fn trust_forwarded(socket: Option<std::net::SocketAddr>) -> bool {
    if std::env::var("DBDESK_TRUST_PROXY").map(|value| value == "1").unwrap_or(false) {
        return true;
    }
    socket
        .map(|addr| match addr.ip() {
            std::net::IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
            std::net::IpAddr::V6(ip) => ip.is_loopback(),
        })
        .unwrap_or(false)
}

/// Who the login throttle counts against. Behind Cloudflare the socket address is cloudflared's, so
/// `CF-Connecting-IP` (set by Cloudflare, not spoofable through it) wins, then `X-Real-IP`, then the last
/// `X-Forwarded-For` hop — the one our own proxy appended.
pub fn client_key(headers: &HeaderMap, socket: Option<std::net::SocketAddr>) -> String {
    client_key_with(headers, socket, trust_forwarded(socket))
}

pub fn client_key_with(headers: &HeaderMap, socket: Option<std::net::SocketAddr>, forwarded: bool) -> String {
    if forwarded {
        for name in ["cf-connecting-ip", "x-real-ip"] {
            let value = header_text(headers, name);
            if !value.is_empty() {
                return value;
            }
        }
        let forwarded = header_text(headers, "x-forwarded-for");
        if let Some(last) = forwarded.split(',').filter(|part| !part.trim().is_empty()).last() {
            return last.trim().to_string();
        }
    }
    socket.map(|addr| addr.ip().to_string()).unwrap_or_else(|| "unknown".into())
}

fn is_secure(headers: &HeaderMap) -> bool {
    header_text(headers, "x-forwarded-proto").eq_ignore_ascii_case("https")
}

/// A `Set-Cookie` value with the flags the hosted build needs.
fn set_cookie(name: &str, value: &str, http_only: bool, secure: bool) -> HeaderValue {
    let mut cookie = format!("{name}={value}; Path=/; Max-Age={SESSION_TTL}; SameSite=Lax");
    if http_only {
        cookie.push_str("; HttpOnly");
    }
    if secure {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie).unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn clear_cookie(name: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("{name}=; Path=/; Max-Age=0; SameSite=Lax")).unwrap()
}

// --------------------------------------------------------------------------- feature gates

/// The two things a hosted build must not let an authenticated stranger do.
pub fn connection_violation(body: &Value) -> Option<(StatusCode, String)> {
    connection_violation_with(body, tunnels_allowed(), local_files_allowed())
}

/// The same policy against a *stored* connection, not a request body. A partial save omits `kind`, and an
/// existing SQLite or tunnel connection could otherwise keep working after the hosted build disabled it.
pub fn stored_connection_violation(connection: &crate::store::Connection) -> Option<(StatusCode, String)> {
    if !server_mode() {
        return None;
    }
    if connection.kind == "sqlite" && !local_files_allowed() {
        return Some((
            StatusCode::FORBIDDEN,
            "SQLite connections are disabled on this server (DBDESK_ALLOW_LOCAL_FILES=1 enables them)".to_string(),
        ));
    }
    if (!connection.ssh_host.trim().is_empty() || !connection.tunnel_command.trim().is_empty())
        && !tunnels_allowed()
    {
        return Some((
            StatusCode::FORBIDDEN,
            "SSH tunnels and custom tunnel commands are disabled on this server \
             (DBDESK_ALLOW_TUNNELS=1 enables them)"
                .to_string(),
        ));
    }
    None
}

/// The same rule with its switches handed in, so a test does not have to touch the process environment.
pub fn connection_violation_with(body: &Value, tunnels_ok: bool, local_files_ok: bool) -> Option<(StatusCode, String)> {
    if !tunnels_ok {
        for key in TUNNEL_KEYS {
            let value = match body.get(key) {
                Some(Value::String(text)) => text.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            if !value.trim().is_empty() {
                return Some((
                    StatusCode::FORBIDDEN,
                    "SSH tunnels and custom tunnel commands are disabled on this server \
                     (DBDESK_ALLOW_TUNNELS=1 enables them)"
                        .to_string(),
                ));
            }
        }
    }
    if !local_files_ok && body.get("kind").and_then(Value::as_str) == Some("sqlite") {
        return Some((
            StatusCode::FORBIDDEN,
            "SQLite connections are disabled on this server (DBDESK_ALLOW_LOCAL_FILES=1 enables them)".to_string(),
        ));
    }
    None
}

// --------------------------------------------------------------------------- the middleware

/// Wrap every request: the API needs a session, writes need the CSRF token, and `/` shows the login page.
pub async fn guard(State(mode): State<Arc<ServerMode>>, request: Request<Body>, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let headers = request.headers().clone();
    let token = cookie(&headers, SESSION_COOKIE);
    let authed = mode.sessions.valid(token.as_deref());

    // The API is the thing worth protecting; the static shell is the bundle anyone can download, and the login
    // screen has to load before a session exists at all.
    let protected = path.starts_with("/api/") && !path.starts_with("/api/auth/");
    if protected {
        if !authed {
            return (StatusCode::UNAUTHORIZED, Json(json!({ "detail": "authentication required" }))).into_response();
        }
        let safe = matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS);
        if !safe {
            let sent = header_text(&headers, CSRF_HEADER);
            let expected = cookie(&headers, CSRF_COOKIE).unwrap_or_default();
            if expected.is_empty() || sent.as_bytes().ct_eq(expected.as_bytes()).unwrap_u8() != 1 {
                return (StatusCode::FORBIDDEN, Json(json!({ "detail": "CSRF token missing or invalid" }))).into_response();
            }
            if path == "/api/connections" || path == "/api/connections/save" {
                // the body is read here, so it has to be handed back down to the handler. The alias is a second
                // door to the same save handler; checking only one left the tunnel/local-file policy bypassable.
                let (parts, body) = request.into_parts();
                let bytes = match axum::body::to_bytes(body, 1024 * 1024).await {
                    Ok(bytes) => bytes,
                    Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({ "detail": "unreadable body" }))).into_response(),
                };
                let parsed: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                if let Some((status, detail)) = connection_violation(&parsed) {
                    return (status, Json(json!({ "detail": detail }))).into_response();
                }
                return next.run(Request::from_parts(parts, Body::from(bytes))).await;
            }
        }
    }

    if matches!(path.as_str(), "/" | "/index.html") && !authed {
        return (StatusCode::OK, Html(LOGIN_HTML)).into_response();
    }

    next.run(request).await
}

// --------------------------------------------------------------------------- the auth routes

pub async fn login(
    State(mode): State<Arc<ServerMode>>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    body: String,
) -> Response {
    // The real peer, not a client header. `X-DBDesk-Socket`/`X-Forwarded-For` are only consulted when that peer
    // is a loopback/private proxy; a direct client cannot rotate its throttle key.
    let key = client_key(&headers, Some(peer));
    if mode.throttle.blocked(&key) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, LOGIN_WINDOW.to_string())],
            Json(json!({ "detail": "too many attempts — wait a few minutes" })),
        )
            .into_response();
    }
    let password = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|payload| payload.get("password").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    let expected = configured_password_hash();
    if expected.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "detail": "server has no password configured — set DBDESK_SERVER_PASSWORD" })),
        )
            .into_response();
    }
    if !verify_password(&password, &expected) {
        mode.throttle.record_failure(&key);
        return (StatusCode::UNAUTHORIZED, Json(json!({ "detail": "wrong password" }))).into_response();
    }

    mode.throttle.reset(&key);
    let session = mode.sessions.issue();
    let mut random = [0u8; 24];
    let _ = getrandom::fill(&mut random);
    let csrf = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, random);
    let secure = is_secure(&headers);

    let mut response = Json(json!({ "ok": true, "csrf": csrf })).into_response();
    let cookies = response.headers_mut();
    // The CSRF token must be readable by the page that sends it back, so it is not HttpOnly.
    cookies.append(header::SET_COOKIE, set_cookie(SESSION_COOKIE, &session, true, secure));
    cookies.append(header::SET_COOKIE, set_cookie(CSRF_COOKIE, &csrf, false, secure));
    response
}

pub async fn logout(State(mode): State<Arc<ServerMode>>, headers: HeaderMap) -> Response {
    mode.sessions.drop_token(cookie(&headers, SESSION_COOKIE).as_deref());
    let mut response = Json(json!({ "ok": true })).into_response();
    let cookies = response.headers_mut();
    cookies.append(header::SET_COOKIE, clear_cookie(SESSION_COOKIE));
    cookies.append(header::SET_COOKIE, clear_cookie(CSRF_COOKIE));
    response
}

pub async fn session(State(mode): State<Arc<ServerMode>>, headers: HeaderMap) -> Response {
    let authed = mode.sessions.valid(cookie(&headers, SESSION_COOKIE).as_deref());
    Json(json!({ "authenticated": authed })).into_response()
}

pub async fn login_form(State(mode): State<Arc<ServerMode>>, headers: HeaderMap) -> Response {
    if mode.sessions.valid(cookie(&headers, SESSION_COOKIE).as_deref()) {
        return (StatusCode::SEE_OTHER, [(header::LOCATION, "/")], "").into_response();
    }
    Html(LOGIN_HTML).into_response()
}

pub const LOGIN_HTML: &str = include_str!("login.html");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_round_trips_through_the_hash() {
        let stored = hash_password_default("correct horse").expect("hashes");
        assert!(stored.starts_with("scrypt$16384$8$1$"), "{stored}");
        assert!(verify_password("correct horse", &stored));
        assert!(!verify_password("wrong horse", &stored));
    }

    #[test]
    fn the_hash_format_is_the_one_the_python_build_wrote() {
        // `scrypt$n$r$p$<salt hex>$<digest hex>` — the shape must survive the port or every hosted operator has to
        // reset their password on upgrade
        let stored = hash_password("hunter2", 2u64.pow(14), 8, 1).expect("hashes");
        let parts: Vec<&str> = stored.split('$').collect();
        assert_eq!(parts.len(), 6, "{stored}");
        assert_eq!(&parts[..4], &["scrypt", "16384", "8", "1"], "{stored}");
        assert_eq!(parts[4].len(), 32, "16-byte salt, hex");
        assert_eq!(parts[5].len(), 64, "32-byte digest, hex");
        assert!(verify_password("hunter2", &stored));
        assert!(!verify_password("hunter3", &stored));
    }

    #[test]
    fn a_malformed_hash_is_a_no_not_a_panic() {
        for broken in ["", "scrypt", "scrypt$x$8$1$aa$bb", "bcrypt$1$2$3$4$5", "scrypt$16384$8$1$zz$zz"] {
            assert!(!verify_password("anything", broken), "{broken}");
        }
    }

    #[test]
    fn a_session_is_valid_until_it_is_dropped() {
        let sessions = Sessions::default();
        let token = sessions.issue();
        assert!(sessions.valid(Some(&token)));
        assert!(!sessions.valid(Some("not-a-token")));
        assert!(!sessions.valid(None));
        sessions.drop_token(Some(&token));
        assert!(!sessions.valid(Some(&token)), "a dropped session must not come back");
    }

    #[test]
    fn the_throttle_counts_failures_per_address() {
        let throttle = Throttle::default();
        for _ in 0..LOGIN_MAX_FAILURES {
            assert!(!throttle.blocked("1.2.3.4"));
            throttle.record_failure("1.2.3.4");
        }
        assert!(throttle.blocked("1.2.3.4"));
        assert!(!throttle.blocked("5.6.7.8"), "one attacker must not lock the operator out");
        throttle.reset("1.2.3.4");
        assert!(!throttle.blocked("1.2.3.4"));
    }

    #[test]
    fn the_client_key_prefers_the_header_cloudflare_sets() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-connecting-ip", HeaderValue::from_static("9.9.9.9"));
        headers.insert("x-forwarded-for", HeaderValue::from_static("1.1.1.1, 2.2.2.2"));
        assert_eq!(client_key_with(&headers, None, true), "9.9.9.9");

        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("1.1.1.1, 2.2.2.2"));
        assert_eq!(
            client_key_with(&headers, None, true),
            "2.2.2.2",
            "the hop our own proxy appended, not the client's"
        );

        assert_eq!(client_key(&HeaderMap::new(), None), "unknown");
    }

    #[test]
    fn a_direct_client_cannot_spoof_the_throttle_key() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-connecting-ip", HeaderValue::from_static("9.9.9.9"));
        headers.insert("x-forwarded-for", HeaderValue::from_static("1.1.1.1, 2.2.2.2"));
        let attacker: std::net::SocketAddr = "203.0.113.5:4242".parse().unwrap();
        assert_eq!(client_key(&headers, Some(attacker)), "203.0.113.5");
    }

    #[test]
    fn tunnels_and_local_files_are_refused_unless_switched_on() {
        let tunnel = connection_violation_with(&json!({ "name": "x", "ssh_host": "bastion" }), false, false);
        assert_eq!(tunnel.map(|(status, _)| status), Some(StatusCode::FORBIDDEN));

        let sqlite = connection_violation_with(&json!({ "name": "x", "kind": "sqlite" }), false, false);
        assert!(sqlite.expect("refused").1.contains("SQLite connections are disabled"));

        assert!(connection_violation_with(&json!({ "name": "x", "kind": "postgres" }), false, false).is_none());
        assert!(connection_violation_with(&json!({ "name": "x", "ssh_host": "bastion" }), true, false).is_none());
        assert!(connection_violation_with(&json!({ "name": "x", "kind": "sqlite" }), false, true).is_none());
    }

    #[test]
    fn a_plain_password_from_the_environment_is_hashed_once_and_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = resolve_password_hash("", dir.path(), "s3cret");
        assert!(first.starts_with("scrypt$"));
        assert!(verify_password("s3cret", &first));
        let second = resolve_password_hash("", dir.path(), "s3cret");
        assert_eq!(first, second, "the hash is reused, so a restart does not log everyone out");
        // and a stored hash outranks a new plain password, which is how an operator changes it deliberately
        assert_eq!(resolve_password_hash("", dir.path(), "different"), first);
        assert_eq!(resolve_password_hash("scrypt$1$1$1$aa$bb", dir.path(), "s3cret"), "scrypt$1$1$1$aa$bb");
    }

    #[test]
    fn an_unconfigured_server_says_so_instead_of_letting_anyone_in() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(resolve_password_hash("", dir.path(), ""), "");
    }

    #[test]
    fn the_login_page_is_the_page_the_python_build_served() {
        assert!(LOGIN_HTML.contains("DB Desk — sign in"));
        assert!(LOGIN_HTML.contains("/api/auth/login"));
        assert!(LOGIN_HTML.contains("name=\"viewport\""));
        assert!(LOGIN_HTML.contains("serviceWorker"), "installable straight from the sign-in screen");
    }
}
