//! MCP servers: which tool runs SQL, and how to get an OAuth token for one.
//!
//! Two halves. The first is **inspection**: a server exposes a dozen tools and only one of them runs SQL, so the
//! scoring below ranks them and the window offers the best one. The second is **authorization**: OAuth 2.1 with
//! PKCE, dynamic client registration, a loopback listener for the redirect, and the tokens sealed in the same
//! vault as every other secret.
//!
//! The rule that shapes all of it: DB Desk never guesses a client secret. `token_endpoint_auth_method: none` is
//! the only method it registers, because a desktop app cannot keep one.

use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::store::Store;
use crate::{ApiError, bad_request};

/// This module reports its own failures; the shared `internal` takes one argument.
fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

fn client() -> Result<reqwest::Client, ApiError> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("DB Desk")
        .build()
        .map_err(|error| internal("MCP", error))
}

/// The OAuth endpoints an MCP server advertises.
#[derive(Debug, Clone)]
pub struct Meta {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: String,
    pub scope: String,
    pub resource: String,
    pub issuer: String,
}

/// Ask the server where its authorization server is, then ask that one where to send the user.
pub async fn discover(url: &str) -> Result<Meta, ApiError> {
    let parsed = reqwest::Url::parse(url).map_err(|_| bad_request("the MCP server URL must be http:// or https://"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(bad_request("the MCP server URL must be http:// or https://"));
    }
    let origin = format!("{}://{}", parsed.scheme(), parsed.host_str().unwrap_or(""));
    let origin = match parsed.port() {
        Some(port) => format!("{origin}:{port}"),
        None => origin,
    };
    let http = client()?;
    let mut resource = Value::Null;
    for candidate in [
        format!("{origin}/.well-known/oauth-protected-resource"),
        format!("{origin}/.well-known/oauth-protected-resource{}", parsed.path()),
    ] {
        if let Ok(response) = http.get(&candidate).send().await {
            if response.status().is_success() {
                if let Ok(body) = response.json::<Value>().await {
                    resource = body;
                    break;
                }
            }
        }
    }
    let mut issuer = origin.clone();
    let mut scope = "mcp".to_string();
    let mut resource_url = url.to_string();
    if let Some(object) = resource.as_object() {
        if let Some(list) = object.get("authorization_servers").and_then(Value::as_array) {
            if let Some(first) = list.first().and_then(Value::as_str) {
                issuer = first.to_string();
            }
        }
        if let Some(list) = object.get("scopes_supported").and_then(Value::as_array) {
            let joined = list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
            if !joined.is_empty() {
                scope = joined;
            }
        }
        if let Some(given) = object.get("resource").and_then(Value::as_str) {
            resource_url = given.to_string();
        }
    }
    let base = issuer.trim_end_matches('/').to_string();
    let mut metadata = Value::Null;
    for candidate in [
        format!("{base}/.well-known/oauth-authorization-server"),
        format!("{base}/.well-known/openid-configuration"),
    ] {
        if let Ok(response) = http.get(&candidate).send().await {
            if response.status().is_success() {
                if let Ok(body) = response.json::<Value>().await {
                    metadata = body;
                    break;
                }
            }
        }
    }
    let object = metadata
        .as_object()
        .ok_or_else(|| bad_request("could not discover OAuth endpoints for this MCP server"))?;
    let authorization_endpoint = object.get("authorization_endpoint").and_then(Value::as_str).unwrap_or("");
    let token_endpoint = object.get("token_endpoint").and_then(Value::as_str).unwrap_or("");
    if authorization_endpoint.is_empty() || token_endpoint.is_empty() {
        return Err(bad_request("could not discover OAuth endpoints for this MCP server"));
    }
    Ok(Meta {
        authorization_endpoint: authorization_endpoint.to_string(),
        token_endpoint: token_endpoint.to_string(),
        registration_endpoint: object.get("registration_endpoint").and_then(Value::as_str).unwrap_or("").to_string(),
        scope: object.get("scope").and_then(Value::as_str).unwrap_or(&scope).to_string(),
        resource: resource_url,
        issuer,
    })
}

/// Register DB Desk as a public client. No secret: a desktop app cannot keep one.
pub async fn register(meta: &Meta, redirect_uri: &str) -> Result<String, ApiError> {
    if meta.registration_endpoint.is_empty() {
        return Err(bad_request(
            "this MCP server does not support dynamic client registration; register a client by hand",
        ));
    }
    let response = client()?
        .post(&meta.registration_endpoint)
        .json(&json!({
            "client_name": "DB Desk",
            "redirect_uris": [redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "scope": meta.scope,
        }))
        .send()
        .await
        .map_err(|error| internal("MCP registration", error))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(bad_request(format!("MCP client registration refused: {status}")));
    }
    let client_id = body.get("client_id").and_then(Value::as_str).unwrap_or("");
    if client_id.is_empty() {
        return Err(ApiError(
            axum::http::StatusCode::BAD_GATEWAY,
            "MCP client registration returned no client_id".to_string(),
        ));
    }
    Ok(client_id.to_string())
}

// --------------------------------------------------------------------------- the token store

fn tokens_path() -> std::path::PathBuf {
    // the caller passes the data dir through the store; this is only used by the tests' helpers
    std::path::PathBuf::from("mcp_tokens.json")
}

#[derive(Debug, Default, Clone)]
pub struct Tokens {
    pub servers: serde_json::Map<String, Value>,
}

pub fn load_tokens(data_dir: &std::path::Path) -> Tokens {
    let path = if data_dir.as_os_str().is_empty() { tokens_path() } else { data_dir.join("mcp_tokens.json") };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Tokens::default();
    };
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let servers = parsed
        .get("servers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Tokens { servers }
}

pub fn save_tokens(data_dir: &std::path::Path, tokens: &Tokens) -> Result<(), ApiError> {
    let path = data_dir.join("mcp_tokens.json");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| internal("MCP tokens", error))?;
    }
    let temporary = path.with_extension("tmp");
    let text = serde_json::to_string_pretty(&json!({ "servers": tokens.servers }))
        .map_err(|error| internal("MCP tokens", error))?;
    std::fs::write(&temporary, text).map_err(|error| internal("MCP tokens", error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, &path).map_err(|error| internal("MCP tokens", error))
}

pub fn status(data_dir: &std::path::Path, url: &str) -> Value {
    let tokens = load_tokens(data_dir);
    let entry = tokens.servers.get(url).cloned().unwrap_or(Value::Null);
    let flow = flows()
        .lock()
        .ok()
        .and_then(|entries| entries.get(url).cloned())
        .and_then(|flow| flow.lock().ok().map(|flow| flow.clone()))
        .unwrap_or_default();
    let has_access = entry
        .get("access_enc")
        .and_then(Value::as_str)
        .map(|text| !text.is_empty())
        .unwrap_or(false);
    let refreshable = entry
        .get("refresh_enc")
        .and_then(Value::as_str)
        .map(|text| !text.is_empty())
        .unwrap_or(false);
    let expires_at = entry.get("expires_at").and_then(Value::as_i64).unwrap_or(0);
    // An expired access token is only a usable authorization while a refresh token can replace it. Reporting
    // `authorized` for a token that can never be refreshed is the green label the user saw over a 401.
    let expired = has_access && expires_at > 0 && expires_at <= crate::approvals::epoch() as i64;
    json!({
        "authorized": has_access && (!expired || refreshable),
        "expired": expired,
        "expires_at": entry.get("expires_at").cloned().unwrap_or(Value::Null),
        "scope": entry.get("scope").and_then(Value::as_str).unwrap_or(""),
        // "waiting in the browser" and "that failed" are different answers, and the window shows both
        "pending": flow.pending,
        "error": flow.error,
        "started_at": flow.started,
    })
}

pub fn logout(data_dir: &std::path::Path, url: &str) -> Result<(), ApiError> {
    let mut tokens = load_tokens(data_dir);
    tokens.servers.remove(url);
    save_tokens(data_dir, &tokens)
}

/// Store what the token endpoint returned, sealed.
pub fn remember(
    store: &Store,
    data_dir: &std::path::Path,
    url: &str,
    meta: &Meta,
    client_id: &str,
    payload: &Value,
) -> Result<(), ApiError> {
    let mut tokens = load_tokens(data_dir);
    let mut entry = tokens.servers.get(url).and_then(Value::as_object).cloned().unwrap_or_default();
    let access = payload.get("access_token").and_then(Value::as_str).unwrap_or("");
    if access.is_empty() {
        return Err(ApiError(
            axum::http::StatusCode::BAD_GATEWAY,
            "the token endpoint returned no access_token".to_string(),
        ));
    }
    let seal = |text: &str| store.seal(text).map_err(|error| internal("MCP vault", error));
    entry.insert("client_id".into(), json!(client_id));
    entry.insert("token_endpoint".into(), json!(meta.token_endpoint));
    entry.insert("resource".into(), json!(meta.resource));
    entry.insert("scope".into(), json!(meta.scope));
    entry.insert("access_enc".into(), json!(seal(access)?));
    let expires_in = payload.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    entry.insert("expires_at".into(), json!(crate::approvals::epoch() as i64 + expires_in));
    if let Some(refresh) = payload.get("refresh_token").and_then(Value::as_str) {
        entry.insert("refresh_enc".into(), json!(seal(refresh)?));
    }
    tokens.servers.insert(url.to_string(), Value::Object(entry));
    save_tokens(data_dir, &tokens)
}

/// One refresh at a time.
///
/// A rotating refresh token is single-use: two parallel refreshes with the same token make the second look like
/// reuse, and the server revokes the whole family. The window opens several requests at once (tree, status,
/// columns), and on a cold start all of them can see the same expired access token — which is why an update
/// looked like it had logged the person out. The fast path below stays lock-free; only the refresh is serialized.
static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A still-valid access token, or `None` when it is missing or about to expire. Pure read: no network.
fn valid_access_token(store: &Store, data_dir: &std::path::Path, url: &str) -> Result<Option<String>, ApiError> {
    let tokens = load_tokens(data_dir);
    let Some(entry) = tokens.servers.get(url).and_then(Value::as_object) else {
        return Ok(None);
    };
    let Some(sealed) = entry.get("access_enc").and_then(Value::as_str).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let expires_at = entry.get("expires_at").and_then(Value::as_i64).unwrap_or(0);
    if expires_at > crate::approvals::epoch() as i64 + 60 {
        return store
            .decrypt(sealed)
            .map(Some)
            .map_err(|error| internal("MCP vault", error));
    }
    Ok(None)
}

/// A live access token, refreshed when it is about to expire. Empty means "not authorized".
pub async fn access_token(store: &Store, data_dir: &std::path::Path, url: &str) -> Result<String, ApiError> {
    if let Some(token) = valid_access_token(store, data_dir, url)? {
        return Ok(token);
    }
    let _guard = REFRESH_LOCK.lock().await;
    // While this request waited, another one may have refreshed and saved the new pair. Read again before
    // spending the refresh token; this is the whole point of the lock.
    if let Some(token) = valid_access_token(store, data_dir, url)? {
        return Ok(token);
    }
    let mut tokens = load_tokens(data_dir);
    let Some(entry) = tokens.servers.get(url).and_then(Value::as_object).cloned() else {
        return Ok(String::new());
    };
    if entry.get("access_enc").and_then(Value::as_str).filter(|text| !text.is_empty()).is_none() {
        return Ok(String::new());
    }
    let Some(refresh_enc) = entry.get("refresh_enc").and_then(Value::as_str) else {
        return Err(expired_authorization());
    };
    let refresh = store.decrypt(refresh_enc).map_err(|error| internal("MCP vault", error))?;
    let token_endpoint = entry.get("token_endpoint").and_then(Value::as_str).unwrap_or("");
    let client_id = entry.get("client_id").and_then(Value::as_str).unwrap_or("");
    let resource = entry.get("resource").and_then(Value::as_str).unwrap_or(url);
    let response = client()?
        .post(token_endpoint)
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
            ("client_id", client_id),
            ("resource", resource),
        ])
        .send()
        .await
        .map_err(|error| internal("MCP token refresh", error))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        if let Some(message) = crate::gateway::cloudflare_block("MCP", status.as_u16(), &text) {
            return Err(bad_request(message));
        }
        let payload: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let code = payload.get("error").and_then(Value::as_str).unwrap_or("");
        let description = payload.get("error_description").and_then(Value::as_str).unwrap_or("");
        // A refresh the server will never honour again is a dead authorization. Forgetting it is what makes the
        // drawer say "Not authorized yet" instead of leaving a green "Authorized" over a session that can no
        // longer produce a token. Transient failures keep the entry: the next attempt may succeed.
        if matches!(code, "invalid_grant" | "invalid_token" | "unauthorized_client") {
            tokens.servers.remove(url);
            save_tokens(data_dir, &tokens)?;
            return Err(expired_authorization());
        }
        let detail = if description.is_empty() {
            code.to_string()
        } else if code.is_empty() {
            description.to_string()
        } else {
            format!("{code}: {description}")
        };
        // A plain HTML/edge answer has no OAuth error fields; keep its first line so the message is not empty.
        let detail = if detail.is_empty() {
            text.lines().next().unwrap_or("").trim().chars().take(200).collect::<String>()
        } else {
            detail
        };
        return Err(internal(
            "MCP token refresh",
            format!(
                "the server answered {status}{}",
                if detail.is_empty() { String::new() } else { format!(" ({detail})") }
            ),
        ));
    }
    let payload: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let Some(fresh) = payload.get("access_token").and_then(Value::as_str) else {
        return Err(internal("MCP token refresh", "the server returned no access_token"));
    };
    let mut updated = entry.clone();
    updated.insert("access_enc".into(), json!(store.seal(fresh).map_err(|error| internal("MCP vault", error))?));
    if let Some(refresh) = payload.get("refresh_token").and_then(Value::as_str) {
        updated.insert("refresh_enc".into(), json!(store.seal(refresh).map_err(|error| internal("MCP vault", error))?));
    }
    let expires_in = payload.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    updated.insert("expires_at".into(), json!(crate::approvals::epoch() as i64 + expires_in));
    tokens.servers.insert(url.to_string(), Value::Object(updated));
    save_tokens(data_dir, &tokens)?;
    Ok(fresh.to_string())
}

/// The one sentence for "there is a saved authorization, but it can no longer produce a token".
fn expired_authorization() -> ApiError {
    bad_request(
        "MCP: the saved authorization has expired and could not be refreshed. Open the connection's settings and \
         press Authorize, then try again.",
    )
}

// --------------------------------------------------------------------------- tools

/// Every tool the server lists, following the cursor.
pub async fn tools(url: &str, token: &str) -> Result<Vec<Value>, ApiError> {
    let http = client()?;
    let mut initialize = http
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0", "id": "1", "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "dbdesk", "version": env!("CARGO_PKG_VERSION") },
            }
        }));
    if !token.is_empty() {
        initialize = initialize.bearer_auth(token);
    }
    let response = initialize.send().await.map_err(|error| internal("MCP", error))?;
    let session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let _ = response.text().await;

    let mut found = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..8 {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let mut request = http
            .post(url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&json!({ "jsonrpc": "2.0", "id": "2", "method": "tools/list", "params": params }));
        if !token.is_empty() {
            request = request.bearer_auth(token);
        }
        if let Some(session) = &session {
            request = request.header("mcp-session-id", session.as_str());
        }
        let response = request.send().await.map_err(|error| internal("MCP", error))?;
        let status = response.status();
        let text = response.text().await.map_err(|error| internal("MCP", error))?;
        if !status.is_success() {
            // a firewall in front of the server is not an OAuth failure; name the edge, with its Ray ID
            if let Some(message) = crate::gateway::cloudflare_block("MCP", status.as_u16(), &text) {
                return Err(bad_request(message));
            }
            // same rule as the query path: an auth rejection names the fix, anything else keeps the server's words
            if status.as_u16() == 401 || status.as_u16() == 403 {
                return Err(bad_request(crate::gateway::auth_failure("MCP", status.as_u16(), !token.is_empty())));
            }
            return Err(bad_request(format!("MCP: {}", text.chars().take(200).collect::<String>())));
        }
        let body: Value = crate::gateway::parse_envelope(&text)?;
        let result = body.get("result").cloned().unwrap_or(Value::Null);
        if let Some(list) = result.get("tools").and_then(Value::as_array) {
            found.extend(list.iter().cloned());
        }
        cursor = result.get("nextCursor").and_then(Value::as_str).map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(found)
}

fn schema_of(tool: &Value) -> serde_json::Map<String, Value> {
    tool.get("inputSchema")
        .or_else(|| tool.get("input_schema"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

pub fn properties(tool: &Value) -> Vec<String> {
    let mut names: Vec<String> = schema_of(tool)
        .get("properties")
        .and_then(Value::as_object)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

/// Which argument carries the SQL.
pub fn sql_argument(tool: &Value) -> String {
    let Some(properties) = schema_of(tool).get("properties").and_then(Value::as_object).cloned() else {
        return String::new();
    };
    for name in ["sql", "query", "statement", "sql_query", "query_text", "q"] {
        if properties.contains_key(name) {
            return name.to_string();
        }
    }
    for (name, spec) in &properties {
        let text = format!(
            "{} {}",
            spec.get("description").and_then(Value::as_str).unwrap_or(""),
            name
        )
        .to_lowercase();
        if text.contains("sql") {
            return name.clone();
        }
    }
    String::new()
}

/// Which dialect the tool speaks, from its name, its description, and its siblings' descriptions.
pub fn dialect(tool: &Value, tools: &[Value]) -> String {
    let name = tool.get("name").and_then(Value::as_str).unwrap_or("").to_lowercase();
    let mut text = format!("{name} {}", tool.get("description").and_then(Value::as_str).unwrap_or("").to_lowercase());
    if let Some((prefix, _)) = name.split_once('_') {
        for sibling in tools {
            let other = sibling.get("name").and_then(Value::as_str).unwrap_or("").to_lowercase();
            if other.starts_with(&format!("{prefix}_")) {
                text.push(' ');
                text.push_str(&sibling.get("description").and_then(Value::as_str).unwrap_or("").to_lowercase());
            }
        }
    }
    if text.contains("clickhouse") {
        return "clickhouse".into();
    }
    if text.contains("mysql") || text.contains("mariadb") {
        return "mysql".into();
    }
    if text.contains("postgres") || text.contains("psql") {
        return "postgres".into();
    }
    String::new()
}

/// The database a tool is named after: `demo_query` is the query tool for `demo`.
pub fn database(tool: &Value) -> String {
    let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
    for suffix in ["_query", "_sql", "_execute", "_select"] {
        if name.to_lowercase().ends_with(suffix) {
            return name[..name.len() - suffix.len()].to_string();
        }
    }
    String::new()
}

/// How likely this tool is the one that runs a read-only query.
pub fn score(tool: &Value) -> i32 {
    let name = tool.get("name").and_then(Value::as_str).unwrap_or("").to_lowercase();
    let description = tool.get("description").and_then(Value::as_str).unwrap_or("").to_lowercase();
    let mut score = 0;
    if !sql_argument(tool).is_empty() {
        score += 6;
    }
    if name == "query" || name.ends_with("_query") {
        score += 10;
    } else if name.ends_with("_sql") || name.ends_with("_execute") {
        score += 6;
    } else if name.contains("query") {
        score += 3;
    }
    if description.contains("read-only sql") || description.contains("sql query") || description.contains("run a sql") {
        score += 4;
    }
    if description.contains("execute") || description.contains("run a ") {
        score += 1;
    }
    for bad in [
        "list_", "describe_", "get_", "create", "insert", "update", "delete", "drop", "alter", "schema", "table",
        "database", "backup", "restore", "admin", "search_",
    ] {
        if name.contains(bad) {
            score -= 6;
        }
    }
    score
}

/// Rank the tools and describe the one that should be used.
pub fn inspect(tools: &[Value]) -> Value {
    let mut candidates = Vec::new();
    for tool in tools {
        let rank = score(tool);
        if rank <= 0 {
            continue;
        }
        candidates.push(json!({
            "name": tool.get("name").cloned().unwrap_or(Value::Null),
            "description": tool.get("description").and_then(Value::as_str).unwrap_or("").chars().take(280).collect::<String>(),
            "sql_arg": sql_argument(tool),
            "dialect": dialect(tool, tools),
            "database": database(tool),
            "properties": properties(tool),
            "score": rank,
        }));
    }
    candidates.sort_by(|left, right| {
        let rank = |value: &Value| value.get("score").and_then(Value::as_i64).unwrap_or(0);
        let name = |value: &Value| value.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        rank(right).cmp(&rank(left)).then_with(|| name(left).cmp(&name(right)))
    });
    let mut seen = std::collections::HashSet::new();
    let mut query_tools = Vec::new();
    for candidate in &candidates {
        let name = candidate.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        if !seen.insert(name) {
            continue;
        }
        query_tools.push(candidate.clone());
        if query_tools.len() >= 20 {
            break;
        }
    }
    let suggested = query_tools.first().cloned().unwrap_or(json!({
        "name": "query", "sql_arg": "sql", "dialect": "postgres", "database": "", "properties": ["sql"],
    }));
    let all = tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.get("name").cloned().unwrap_or(Value::Null),
                "description": tool.get("description").and_then(Value::as_str).unwrap_or("").chars().take(140).collect::<String>(),
                "properties": properties(tool),
                "sql_arg": sql_argument(tool),
                "dialect": dialect(tool, tools),
                "database": database(tool),
            })
        })
        .collect::<Vec<_>>();
    json!({ "tool_count": tools.len(), "query_tools": query_tools, "suggested": suggested, "tools": all })
}

// --------------------------------------------------------------------------- authorization

/// 64 random bytes from the OS, base64url'd — the PKCE verifier.
fn pkce() -> (String, String) {
    let mut bytes = [0u8; 64];
    // the OS is the only acceptable source: a predictable verifier defeats the point of PKCE
    let _ = getrandom::fill(&mut bytes);
    let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

fn state_token() -> String {
    let mut bytes = [0u8; 24];
    let _ = getrandom::fill(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The page the browser lands on when the callback comes back.
fn page(message: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><title>DB Desk</title>\
         <style>body{{font:14px -apple-system,BlinkMacSystemFont,sans-serif;display:grid;place-items:center;\
         height:100vh;margin:0;color:#1f2328}}div{{max-width:380px;text-align:center;line-height:1.5}}</style>\
         <div><h2>DB Desk</h2><p>{message}</p></div>"
    )
}

/// Run the whole flow: discover, register, send the browser, catch the redirect, exchange, seal.
///
/// The listener is bound to 127.0.0.1 on a port the OS picks, so nothing outside this machine can complete it.
pub async fn authorize(store: &Store, data_dir: &std::path::Path, url: &str) -> Result<Value, ApiError> {
    let meta = discover(url).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| internal("MCP callback", error))?;
    let port = listener.local_addr().map_err(|error| internal("MCP callback", error))?.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let client_id = register(&meta, &redirect).await?;
    let state = state_token();
    let (verifier, challenge) = pkce();

    let expected = state.clone();
    let callback_meta = meta.clone();
    let callback_client = client_id.clone();
    let callback_redirect = redirect.clone();
    let callback_url = url.to_string();
    let vault = store.clone();
    let data = data_dir.to_path_buf();
    let (sender, receiver) = tokio::sync::oneshot::channel::<Result<(), String>>();
    let sender = std::sync::Arc::new(tokio::sync::Mutex::new(Some(sender)));

    let router = axum::Router::new().route(
        "/callback",
        axum::routing::get({
            let sender = sender.clone();
            move |axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| {
                let sender = sender.clone();
                let expected = expected.clone();
                let meta = callback_meta.clone();
                let client_id = callback_client.clone();
                let redirect = callback_redirect.clone();
                let url = callback_url.clone();
                let verifier = verifier.clone();
                let vault = vault.clone();
                let data = data.clone();
                async move {
                    if params.get("state").map(String::as_str) != Some(expected.as_str()) {
                        if let Some(guard) = sender.lock().await.take() {
                            let _ = guard.send(Err("state mismatch: start again".into()));
                        }
                        return axum::response::Html(page("State mismatch. Start the authorization again."));
                    }
                    if let Some(error) = params.get("error") {
                        if let Some(guard) = sender.lock().await.take() {
                            let _ = guard.send(Err(format!("authorization failed: {error}")));
                        }
                        return axum::response::Html(page("Authorization was refused."));
                    }
                    let code = params.get("code").cloned().unwrap_or_default();
                    let Ok(http) = client() else {
                        return axum::response::Html(page("Could not reach the token endpoint."));
                    };
                    let response = http
                        .post(&meta.token_endpoint)
                        .form(&[
                            ("grant_type", "authorization_code"),
                            ("code", code.as_str()),
                            ("redirect_uri", redirect.as_str()),
                            ("client_id", client_id.as_str()),
                            ("code_verifier", verifier.as_str()),
                            ("resource", meta.resource.as_str()),
                        ])
                        .send()
                        .await;
                    let outcome = match response {
                        Ok(response) => {
                            let payload: Value = response.json().await.unwrap_or(Value::Null);
                            remember(&vault, &data, &url, &meta, &client_id, &payload).map(|_| ())
                        }
                        Err(error) => Err(internal("MCP token exchange", error)),
                    };
                    if let Some(guard) = sender.lock().await.take() {
                        let _ = guard.send(outcome.map_err(|error| error.1));
                    }
                    axum::response::Html(page("Connected. You can close this window and return to DB Desk."))
                }
            }
        }),
    );

    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut auth_url = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256",
        meta.authorization_endpoint,
        urlencode(&client_id),
        urlencode(&redirect),
        urlencode(&state),
        urlencode(&challenge)
    );
    if !meta.scope.is_empty() {
        auth_url.push_str(&format!("&scope={}", urlencode(&meta.scope)));
    }
    if !meta.resource.is_empty() {
        auth_url.push_str(&format!("&resource={}", urlencode(&meta.resource)));
    }

    // The request must come back now, not in five minutes. The window shows "Opening browser…" while this call is
    // outstanding, so a handler that waits for the callback leaves the app looking stuck and — worse — nobody has
    // been sent to the authorization page yet. Hand back the URL, open it, and keep listening in the background;
    // the window already polls /mcp/oauth/status every two seconds and will see the tokens arrive.
    let pending = std::sync::Arc::new(std::sync::Mutex::new(Flow {
        pending: true,
        error: String::new(),
        started: crate::approvals::epoch(),
    }));
    if let Ok(mut flows) = flows().lock() {
        flows.insert(url.to_string(), pending.clone());
    }
    open_browser(&auth_url);

    let flows_for_task = flows();
    let key = url.to_string();
    let pending_for_task = pending.clone();
    tokio::spawn(async move {
        let answer = tokio::time::timeout(std::time::Duration::from_secs(300), receiver).await;
        server.abort();
        let outcome = match answer {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(reason))) => Err(reason),
            Ok(Err(_)) => Err("the authorization window closed without an answer".to_string()),
            Err(_) => Err("no answer after five minutes; open the link again".to_string()),
        };
        if let Ok(mut entry) = pending_for_task.lock() {
            entry.pending = false;
            if let Err(reason) = &outcome {
                entry.error = reason.clone();
            }
        }
        let _ = outcome;
        // a finished flow stays visible for one poll, then the token store is the answer
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        if let Ok(mut entries) = flows_for_task.lock() {
            entries.remove(&key);
        }
    });

    Ok(json!({
        "ok": true,
        "authorized": false,
        "pending": true,
        "auth_url": auth_url,
        "issuer": meta.issuer,
        "url": url,
    }))
}

/// Set by a test so the run does not launch a browser on the machine running it.
static BROWSER_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One authorization in progress, so the window can tell "waiting" from "failed".
#[derive(Clone, Default)]
pub struct Flow {
    pub pending: bool,
    pub error: String,
    pub started: u64,
}

fn flows() -> &'static std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<std::sync::Mutex<Flow>>>> {
    static FLOWS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<std::sync::Mutex<Flow>>>>,
    > = std::sync::OnceLock::new();
    FLOWS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Hand the URL to the person's browser. This is the app's own machine, so the platform opener is the right tool;
/// `DBDESK_NO_BROWSER=1` keeps a test (or a headless server) from launching anything.
fn open_browser(url: &str) {
    if BROWSER_OFF.load(std::sync::atomic::Ordering::Relaxed) || std::env::var("DBDESK_NO_BROWSER").is_ok() {
        return;
    }
    let mut command = if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    } else if cfg!(target_os = "windows") {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "start", ""]).arg(url);
        command
    } else {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    let _ = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn urlencode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// The bug this guards: the handler waited for the callback, so the window sat on "Opening browser…" for five
    /// minutes and no browser was ever opened. It must answer at once and keep listening in the background.
    #[tokio::test]
    async fn authorization_answers_immediately_instead_of_waiting_for_the_callback() {
        use axum::routing::{get, post};

        // the metadata must name this fixture's own port, or registration reaches nothing
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let base = format!("http://127.0.0.1:{port}");
        let as_meta = json!({
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "registration_endpoint": format!("{base}/register"),
        });
        let resource_meta = json!({
            "resource": format!("{base}/mcp"),
            "authorization_servers": [],
            "scopes_supported": ["mcp"],
        });

        let app = axum::Router::new()
            .route(
                "/.well-known/oauth-protected-resource",
                get({
                    let resource_meta = resource_meta.clone();
                    move || {
                        let resource_meta = resource_meta.clone();
                        async move { axum::Json(resource_meta) }
                    }
                }),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get({
                    let as_meta = as_meta.clone();
                    move || {
                        let as_meta = as_meta.clone();
                        async move { axum::Json(as_meta) }
                    }
                }),
            )
            .route(
                "/register",
                post(|| async { axum::Json(json!({ "client_id": "dbdesk-test" })) }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await });

        // a browser must not open during a test run
        BROWSER_OFF.store(true, std::sync::atomic::Ordering::Relaxed);
        let dir = tempfile::tempdir().expect("temp");
        let store = Store::open_at(dir.path().to_path_buf()).expect("store");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).expect("data");

        let started = std::time::Instant::now();
        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            authorize(&store, &data, &format!("http://127.0.0.1:{port}/mcp")),
        )
        .await
        .expect("the call must not wait for a human")
        .expect("answered");
        let elapsed = started.elapsed();

        assert!(elapsed < std::time::Duration::from_secs(4), "answered in {elapsed:?}");
        assert_eq!(answer["pending"], json!(true), "the window needs to know it is still waiting");
        assert_eq!(answer["authorized"], json!(false));
        let auth_url = answer["auth_url"].as_str().unwrap_or_default();
        assert!(auth_url.starts_with(&format!("{base}/authorize?")), "{auth_url}");
        assert!(auth_url.contains("code_challenge_method=S256"), "{auth_url}");
        assert!(auth_url.contains("state="), "{auth_url}");

        // and the status endpoint reports the wait rather than pretending nothing is happening
        let answer = self::status(&data, &format!("http://127.0.0.1:{port}/mcp"));
        assert_eq!(answer["pending"], json!(true), "{answer}");
        assert_eq!(answer["authorized"], json!(false));
        // a URL with no flow of its own is not pending
        assert_eq!(status(&data, "https://elsewhere.example/mcp")["pending"], json!(false));
    }

    use super::*;
    use serde_json::json;

    fn tool(name: &str, description: &str, sql_arg: Option<&str>) -> Value {
        let mut tool = json!({ "name": name, "description": description });
        if let Some(argument) = sql_arg {
            tool["inputSchema"] = json!({ "type": "object", "properties": { argument: { "type": "string" } } });
        }
        tool
    }

    #[test]
    fn the_query_tool_outranks_the_admin_tools() {
        let query = tool("demo_query", "Run a read-only SQL query", Some("sql"));
        let list = tool("demo_list_tables", "List the tables in the database", None);
        let admin = tool("demo_backup", "Back up the database", None);
        assert!(score(&query) > score(&list));
        assert!(score(&query) > score(&admin));
        assert!(score(&admin) < 0, "a backup tool is not a query tool");
    }

    #[test]
    fn the_sql_argument_is_found_even_when_it_is_not_called_sql() {
        let found = sql_argument(&tool("q", "run it", Some("statement")));
        assert_eq!(found, "statement");
        assert_eq!(sql_argument(&tool("q", "run it", None)), "");
    }

    #[test]
    fn the_dialect_is_taken_from_the_description_or_a_sibling() {
        let query = tool("shop_query", "Run a query", Some("sql"));
        let sibling = tool("shop_list_tables", "List tables on the MySQL server", None);
        assert_eq!(dialect(&query, &[query.clone(), sibling]), "mysql");
        let postgres = tool("pg_query", "Run a read-only SQL query against PostgreSQL", Some("sql"));
        assert_eq!(dialect(&postgres, &[postgres.clone()]), "postgres");
    }

    #[test]
    fn the_database_name_comes_from_the_tool_name() {
        assert_eq!(database(&tool("demo_query", "", None)), "demo");
        assert_eq!(database(&tool("query", "", None)), "");
    }

    #[test]
    fn inspection_suggests_the_best_tool_and_lists_every_one() {
        let tools = vec![
            tool("demo_query", "Run a read-only SQL query", Some("sql")),
            tool("demo_list_tables", "List tables", None),
            tool("demo_backup", "Back up", None),
        ];
        let answer = inspect(&tools);
        assert_eq!(answer["tool_count"], json!(3));
        assert_eq!(answer["suggested"]["name"], json!("demo_query"));
        assert_eq!(answer["suggested"]["sql_arg"], json!("sql"));
        assert_eq!(answer["tools"].as_array().map(Vec::len), Some(3), "every tool is listed, not only the likely ones");
        assert_eq!(answer["query_tools"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn a_pkce_pair_is_a_verifier_and_its_hash() {
        let (verifier, challenge) = pkce();
        assert!(verifier.len() >= 43, "PKCE wants at least 43 characters");
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
        assert_ne!(pkce().0, verifier, "two runs must not produce the same verifier");
    }

    #[test]
    fn a_query_string_is_percent_encoded_the_way_the_authorization_server_expects() {
        assert_eq!(urlencode("http://127.0.0.1:1/callback"), "http%3A%2F%2F127.0.0.1%3A1%2Fcallback");
        assert_eq!(urlencode("a b"), "a%20b");
    }

    #[test]
    fn a_status_for_an_unknown_server_is_not_authorized() {
        let dir = tempfile::tempdir().expect("temp");
        let answer = status(dir.path(), "https://mcp.example/mcp");
        assert_eq!(answer["authorized"], json!(false));
        assert_eq!(answer["scope"], json!(""));
    }

    #[test]
    fn an_expired_token_without_a_refresh_token_is_not_called_authorized() {
        let dir = tempfile::tempdir().expect("temp");
        let url = "https://mcp.example/mcp";
        let expired = crate::approvals::epoch() as i64 - 3600;
        std::fs::write(
            dir.path().join("mcp_tokens.json"),
            serde_json::to_string(&json!({
                "servers": { url: { "access_enc": "sealed", "expires_at": expired } }
            }))
            .unwrap(),
        )
        .unwrap();
        let answer = status(dir.path(), url);
        assert_eq!(answer["authorized"], json!(false), "a dead token is not an authorization: {answer}");
        assert_eq!(answer["expired"], json!(true));
    }

    #[test]
    fn an_expired_token_with_a_refresh_token_stays_authorized() {
        let dir = tempfile::tempdir().expect("temp");
        let url = "https://mcp.example/mcp";
        let expired = crate::approvals::epoch() as i64 - 3600;
        std::fs::write(
            dir.path().join("mcp_tokens.json"),
            serde_json::to_string(&json!({
                "servers": { url: { "access_enc": "sealed", "refresh_enc": "sealed", "expires_at": expired } }
            }))
            .unwrap(),
        )
        .unwrap();
        let answer = status(dir.path(), url);
        assert_eq!(answer["authorized"], json!(true), "a refresh token can replace it: {answer}");
        assert_eq!(answer["expired"], json!(true));
    }

    fn store_with_tokens(expired: bool, refresh: Option<&str>) -> (tempfile::TempDir, Store, std::path::PathBuf, String) {
        let dir = tempfile::tempdir().expect("temp");
        let store = Store::open_at(dir.path().to_path_buf()).expect("store");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).expect("data");
        std::fs::write(data.join("vault.key"), [7u8; 32]).expect("key");
        let url = "https://mcp.example/mcp".to_string();
        let mut entry = json!({
            "access_enc": store.seal("stale").unwrap(),
            "expires_at": if expired {
                crate::approvals::epoch() as i64 - 3600
            } else {
                crate::approvals::epoch() as i64 + 3600
            },
            "client_id": "dbdesk-test",
            "resource": url,
        });
        if let Some(refresh) = refresh {
            entry["refresh_enc"] = json!(store.seal(refresh).unwrap());
        }
        std::fs::write(
            data.join("mcp_tokens.json"),
            serde_json::to_string(&json!({ "servers": { url.clone(): entry } })).unwrap(),
        )
        .unwrap();
        (dir, store, data, url)
    }

    #[tokio::test]
    async fn an_expired_token_that_cannot_be_refreshed_asks_for_authorization() {
        let (_dir, store, data, url) = store_with_tokens(true, None);
        let error = access_token(&store, &data, &url).await.expect_err("no token can be produced");
        assert!(error.1.contains("expired"), "{}", error.1);
        assert!(error.1.contains("Authorize"), "it must name the button that fixes it: {}", error.1);
    }

    #[tokio::test]
    async fn a_refresh_the_server_refuses_forgets_the_dead_authorization() {
        use axum::routing::post;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let app = axum::Router::new().route(
            "/token",
            post(|| async {
                (
                    axum::http::StatusCode::BAD_REQUEST,
                    axum::Json(json!({ "error": "invalid_grant", "error_description": "refresh token reuse detected" })),
                )
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });

        let (_dir, store, data, url) = store_with_tokens(true, Some("dead-refresh"));
        let mut tokens: Value = serde_json::from_str(&std::fs::read_to_string(data.join("mcp_tokens.json")).unwrap()).unwrap();
        tokens["servers"][&url]["token_endpoint"] = json!(format!("http://127.0.0.1:{port}/token"));
        std::fs::write(data.join("mcp_tokens.json"), serde_json::to_string(&tokens).unwrap()).unwrap();

        let error = access_token(&store, &data, &url).await.expect_err("refresh is refused");
        assert!(error.1.contains("expired"), "{}", error.1);
        assert!(load_tokens(&data).servers.get(&url).is_none(), "a refused refresh is not a saved authorization");
    }

    #[tokio::test]
    async fn an_expired_token_is_refreshed_and_the_new_one_is_saved() {
        use axum::routing::post;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let app = axum::Router::new().route(
            "/token",
            post(|| async {
                axum::Json(json!({ "access_token": "fresh", "refresh_token": "rotated", "expires_in": 3600 }))
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });

        let (_dir, store, data, url) = store_with_tokens(true, Some("old-refresh"));
        let mut tokens: Value = serde_json::from_str(&std::fs::read_to_string(data.join("mcp_tokens.json")).unwrap()).unwrap();
        tokens["servers"][&url]["token_endpoint"] = json!(format!("http://127.0.0.1:{port}/token"));
        std::fs::write(data.join("mcp_tokens.json"), serde_json::to_string(&tokens).unwrap()).unwrap();

        assert_eq!(access_token(&store, &data, &url).await.expect("refreshed"), "fresh");
        let saved = load_tokens(&data);
        let entry = saved.servers.get(&url).expect("still saved");
        assert!(
            entry["expires_at"].as_i64().unwrap_or(0) > crate::approvals::epoch() as i64,
            "the new lifetime must replace the stale one"
        );
        let sealed = entry["access_enc"].as_str().expect("sealed");
        assert_eq!(store.decrypt(sealed).expect("unseals"), "fresh");
    }

    #[tokio::test]
    async fn parallel_requests_refresh_a_rotating_token_only_once() {
        use axum::routing::post;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let counter = Arc::clone(&calls);
        let app = axum::Router::new().route(
            "/token",
            post(move || {
                let counter = Arc::clone(&counter);
                async move {
                    // The second call is exactly what a rotating refresh token treats as reuse.
                    if counter.fetch_add(1, Ordering::SeqCst) > 0 {
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "error": "invalid_grant",
                                "error_description": "refresh token reuse detected"
                            })),
                        );
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    (
                        axum::http::StatusCode::OK,
                        axum::Json(json!({
                            "access_token": "fresh",
                            "refresh_token": "rotated",
                            "expires_in": 3600
                        })),
                    )
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });

        let (_dir, store, data, url) = store_with_tokens(true, Some("old-refresh"));
        let mut tokens: Value =
            serde_json::from_str(&std::fs::read_to_string(data.join("mcp_tokens.json")).unwrap()).unwrap();
        tokens["servers"][&url]["token_endpoint"] = json!(format!("http://127.0.0.1:{port}/token"));
        std::fs::write(data.join("mcp_tokens.json"), serde_json::to_string(&tokens).unwrap()).unwrap();

        // A window opens tree + status + columns at once; all three see the same expired access token.
        let (first, second) = tokio::join!(
            access_token(&store, &data, &url),
            access_token(&store, &data, &url)
        );
        assert_eq!(first.expect("first"), "fresh");
        assert_eq!(second.expect("second"), "fresh");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the refresh token was spent once");
        assert!(load_tokens(&data).servers.get(&url).is_some(), "the rotated pair was saved");
    }
}
