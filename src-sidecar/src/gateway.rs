//! Gateways: a database behind someone else's tool.
//!
//! Two kinds of connection reach a database through a service instead of a socket:
//!
//! - `mcp` — an MCP server, spoken to with JSON-RPC (`initialize`, then `tools/call`).
//! - `http` — a plain HTTP endpoint that takes `{"sql": "..."}` and answers with rows.
//!
//! Both end in the same place: whatever JSON came back has to become columns and rows. That parsing is the
//! part worth testing, so it lives in `table_from_value` and the transport stays thin around it.

use serde_json::{Value, json};

use crate::engine::Quote;
use crate::{ApiError, ColumnOut, Page, bad_request};

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    crate::ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

/// A gateway needs quoting rules for the dialect it speaks; the connection records which.
pub fn quote_for(dialect: &str) -> Quote {
    match dialect.trim().to_ascii_lowercase().as_str() {
        "mysql" | "mariadb" | "clickhouse" => Quote::Backtick,
        _ => Quote::Double,
    }
}

// --------------------------------------------------------------------------- JSON → table

/// Turn whatever a gateway answered into columns and rows.
///
/// The shapes seen in the wild, in the order they are tried: a table object (`columns` + `rows`), an MCP
/// result (`structuredContent` / `content` text blocks), a bare array of objects, and an array of arrays.
pub fn table_from_value(value: &Value, limit: i64) -> Result<Page, ApiError> {
    let mut page = match value {
        Value::Object(map) => {
            if let Some(content) = map.get("structuredContent") {
                return table_from_value(content, limit);
            }
            if let Some(blocks) = map.get("content").and_then(Value::as_array) {
                let text = blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                    return table_from_value(&parsed, limit);
                }
            }
            if let Some(rows) = map.get("rows").and_then(Value::as_array) {
                let columns = map
                    .get("columns")
                    .and_then(Value::as_array)
                    .map(|columns| {
                        columns
                            .iter()
                            .map(|column| ColumnOut {
                                name: column
                                    .get("name")
                                    .or_else(|| column.as_str().map(|_| column))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                kind: column
                                    .get("type")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                rows_page(columns, rows, limit)
            } else if let Some(data) = map.get("data").and_then(Value::as_array) {
                rows_of_objects(data, limit)
            } else {
                return Err(bad_request("the gateway answered with no rows"));
            }
        }
        Value::Array(items) => rows_of_objects(items, limit),
        other => {
            return Err(bad_request(format!(
                "the gateway answered with {} instead of rows",
                type_name(other)
            )));
        }
    };
    if page.rows.len() as i64 > limit {
        page.rows.truncate(limit as usize);
        page.truncated = true;
    }
    Ok(page)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

fn rows_of_objects(items: &[Value], limit: i64) -> Page {
    let mut names: Vec<String> = Vec::new();
    for item in items {
        if let Value::Object(map) = item {
            for key in map.keys() {
                if !names.contains(key) {
                    names.push(key.clone());
                }
            }
        }
    }
    let columns: Vec<ColumnOut> = names
        .iter()
        .map(|name| ColumnOut { name: name.clone(), kind: String::new() })
        .collect();
    let rows: Vec<Vec<Value>> = items
        .iter()
        .take(limit as usize)
        .map(|item| {
            names
                .iter()
                .map(|name| item.get(name).cloned().unwrap_or(Value::Null))
                .collect()
        })
        .collect();
    let truncated = items.len() as i64 > limit;
    Page { columns, rows, truncated }
}

fn rows_page(columns: Vec<ColumnOut>, rows: &[Value], limit: i64) -> Page {
    // A server may answer with rows as *objects keyed by column name* — `{"rows":[{"name":"orders",…}]}`, which is
    // what a Postgres MCP gateway does. Treating such a row as one value put the whole JSON blob in a single cell,
    // which is how the table list came to read `{"est_rows":0,"kind":"table","name":"…` instead of a table name.
    let object_rows = rows.iter().any(|row| matches!(row, Value::Object(_)));
    if object_rows {
        // Declared columns set the order the server meant; anything else is appended in the order it appears.
        let mut names: Vec<String> = columns
            .iter()
            .map(|column| column.name.clone())
            .filter(|name| !name.is_empty())
            .collect();
        for row in rows {
            if let Value::Object(map) = row {
                for key in map.keys() {
                    if !names.iter().any(|name| name == key) {
                        names.push(key.clone());
                    }
                }
            }
        }
        let ordered: Vec<ColumnOut> = names
            .iter()
            .map(|name| {
                columns
                    .iter()
                    .find(|column| &column.name == name)
                    .cloned()
                    .unwrap_or_else(|| ColumnOut { name: name.clone(), kind: String::new() })
            })
            .collect();
        let data: Vec<Vec<Value>> = rows
            .iter()
            .take(limit as usize)
            .map(|row| match row {
                Value::Object(_) => names.iter().map(|name| row.get(name).cloned().unwrap_or(Value::Null)).collect(),
                other => vec![other.clone()],
            })
            .collect();
        return Page { columns: ordered, rows: data, truncated: rows.len() as i64 > limit };
    }

    let data: Vec<Vec<Value>> = rows
        .iter()
        .take(limit as usize)
        .map(|row| match row {
            Value::Array(values) => values.clone(),
            other => vec![other.clone()],
        })
        .collect();
    let truncated = rows.len() as i64 > limit;
    Page { columns, rows: data, truncated }
}

// --------------------------------------------------------------------------- transports

pub struct Gateway<'a> {
    pub url: &'a str,
    pub tool: &'a str,
    pub sql_argument: &'a str,
    pub extra: Option<&'a Value>,
    pub token: Option<&'a str>,
    pub headers: &'a [(String, String)],
    pub method: &'a str,
    pub body_mode: &'a str,
    pub timeout: std::time::Duration,
}

/// The `Name: value` block the HTTP gateway form stores. Header names that would change the request framing
/// are ignored, exactly like the ClickHouse client.
pub fn header_pairs(raw: &str) -> Vec<(String, String)> {
    const DENY: [&str; 4] = ["host", "content-length", "connection", "transfer-encoding"];
    raw.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (name, value) = line.split_once(':')?;
            let name = name.trim();
            if name.is_empty()
                || name.len() > 64
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                || DENY.contains(&name.to_ascii_lowercase().as_str())
            {
                return None;
            }
            Some((name.to_string(), value.trim().chars().take(4000).collect()))
        })
        .collect()
}

/// Speak MCP: one `initialize`, then `tools/call`, carrying the session id the server hands back.
pub async fn mcp_query(gateway: &Gateway<'_>, sql: &str) -> Result<Value, ApiError> {
    let client = reqwest::Client::builder()
        .timeout(gateway.timeout)
        .user_agent("DB Desk")
        .build()
        .map_err(|error| internal("MCP", error))?;
    let mut initialize = client
        .post(gateway.url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "dbdesk", "version": env!("CARGO_PKG_VERSION") },
            }
        }));
    if let Some(token) = gateway.token {
        initialize = initialize.bearer_auth(token);
    }
    for (name, value) in gateway.headers {
        initialize = initialize.header(name, value);
    }
    let response = initialize.send().await.map_err(|error| internal("MCP", error))?;
    let init_status = response.status();
    let session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let init_text = response.text().await.unwrap_or_default();
    if !init_status.is_success() {
        if let Some(message) = cloudflare_block("MCP", init_status.as_u16(), &init_text) {
            return Err(bad_request(message));
        }
        if init_status.as_u16() == 401 || init_status.as_u16() == 403 {
            return Err(bad_request(auth_failure("MCP", init_status.as_u16(), gateway.token.is_some())));
        }
        return Err(bad_request(format!("MCP: {}", first_line(&init_text))));
    }

    let mut arguments = json!({ gateway.sql_argument: sql });
    if let Some(Value::Object(extra)) = gateway.extra {
        for (key, value) in extra {
            arguments[key] = value.clone();
        }
    }
    let mut call = client
        .post(gateway.url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": "2",
            "method": "tools/call",
            "params": { "name": gateway.tool, "arguments": arguments }
        }));
    if let Some(token) = gateway.token {
        call = call.bearer_auth(token);
    }
    if let Some(session) = session {
        call = call.header("mcp-session-id", session);
    }
    for (name, value) in gateway.headers {
        call = call.header(name, value);
    }
    let response = call.send().await.map_err(|error| internal("MCP", error))?;
    let status = response.status();
    let text = response.text().await.map_err(|error| internal("MCP", error))?;
    if !status.is_success() {
        if let Some(message) = cloudflare_block("MCP", status.as_u16(), &text) {
            return Err(bad_request(message));
        }
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(bad_request(auth_failure("MCP", status.as_u16(), gateway.token.is_some())));
        }
        return Err(bad_request(format!("MCP: {}", first_line(&text))));
    }
    let envelope: Value = parse_envelope(&text)?;
    if let Some(error) = envelope.get("error") {
        return Err(bad_request(format!("MCP: {}", failure_message(&error.to_string()))));
    }
    let result = envelope.get("result").cloned().unwrap_or(Value::Null);
    if result.get("isError").and_then(Value::as_bool).unwrap_or(false) {
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        return Err(bad_request(failure_message(&text.chars().take(2000).collect::<String>())));
    }
    Ok(result)
}

/// A plain HTTP gateway: GET a query parameter or POST JSON/raw SQL, and take the JSON back.
pub async fn http_query(gateway: &Gateway<'_>, sql: &str) -> Result<Value, ApiError> {
    let client = reqwest::Client::builder()
        .timeout(gateway.timeout)
        .build()
        .map_err(|error| internal("HTTP gateway", error))?;
    let mut request = if gateway.method.eq_ignore_ascii_case("get") {
        client.get(gateway.url).query(&[(gateway.sql_argument, sql)])
    } else if gateway.body_mode.eq_ignore_ascii_case("raw") {
        client
            .post(gateway.url)
            .header("content-type", "text/plain; charset=utf-8")
            .body(sql.to_string())
    } else {
        client
            .post(gateway.url)
            .header("content-type", "application/json")
            .json(&json!({ gateway.sql_argument: sql }))
    };
    if let Some(token) = gateway.token {
        request = request.bearer_auth(token);
    }
    for (name, value) in gateway.headers {
        request = request.header(name, value);
    }
    let response = request.send().await.map_err(|error| internal("HTTP gateway", error))?;
    let status = response.status();
    let text = response.text().await.map_err(|error| internal("HTTP gateway", error))?;
    if !status.is_success() {
        if let Some(message) = cloudflare_block("HTTP gateway", status.as_u16(), &text) {
            return Err(bad_request(message));
        }
        return Err(bad_request(format!("HTTP gateway: {}", first_line(&text))));
    }
    parse_envelope(&text)
}

/// JSON, or an SSE-framed `data:` line, which is what MCP servers stream even when asked for JSON.
/// What to show when a gateway reports an error *inside* a successful call — "tool errors", the shape MCP servers
/// use for `query: Error 1049 (42000): Unknown database '0'`.
///
/// These arrive as a JSON object in a text block, and pasting that object at a person produced the banner
/// `{"code":"db_unavailable","message":"query: Error 1049 (42000): Unknown database '0'"}` — the message they need,
/// wrapped in the punctuation they do not. The words are extracted; the code is kept beside them because it is
/// what a search or a colleague would recognise.
pub fn failure_message(text: &str) -> String {
    let trimmed = text.trim();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        let text_of = |key: &str| map.get(key).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
        // a nested `error` may itself be an object with a message
        let nested = map
            .get("error")
            .and_then(|error| error.as_object())
            .and_then(|inner| inner.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let message = text_of("message")
            .or(nested.clone())
            .or_else(|| text_of("detail"))
            .or_else(|| text_of("error"));
        if let Some(message) = message {
            // a code can sit on the outer object or inside the nested `error`; either is worth keeping
            let code = text_of("code").or_else(|| {
                map.get("error")
                    .and_then(|error| error.as_object())
                    .and_then(|inner| inner.get("code"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            });
            return match code {
                Some(code) => format!("{message} ({code})"),
                None => message.to_string(),
            };
        }
    }
    first_line(trimmed)
}

pub fn parse_envelope(text: &str) -> Result<Value, ApiError> {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Ok(value);
    }
    for line in text.lines() {
        if let Some(payload) = line.strip_prefix("data:") {
            if let Ok(value) = serde_json::from_str::<Value>(payload.trim()) {
                return Ok(value);
            }
        }
    }
    Err(bad_request(format!("the gateway answered something that is not JSON: {}", first_line(text))))
}

/// A Cloudflare edge block is not an OAuth failure and not a database error: it is a firewall in front of
/// the endpoint. The page names a Ray ID, which is the only thing the server owner can use to find the rule.
pub fn cloudflare_block(what: &str, status: u16, body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    let edge = lower.contains("cloudflare")
        && (lower.contains("attention required") || lower.contains("you have been blocked"));
    let access = lower.contains("cloudflare access") || lower.contains("cf-access");
    if !edge && !access {
        return None;
    }
    let ray = ray_id(body);
    let ray = if ray.is_empty() { String::new() } else { format!(", Ray ID {ray}") };
    let hint = if access {
        "Cloudflare Access denied the request. If this endpoint uses a service token, add its CF-Access-Client-Id and CF-Access-Client-Secret headers, or ask the server owner to allow this client."
    } else {
        "Cloudflare blocked the request. This is the server's firewall, not DB Desk's token; ask the server owner to allow this client, then try again."
    };
    Some(format!("{what}: {hint} ({status}{ray})"))
}

fn ray_id(body: &str) -> String {
    let Some(rest) = body.split("Ray ID:").nth(1) else {
        return String::new();
    };
    rest.trim_start().chars().take_while(|c| c.is_ascii_alphanumeric()).collect()
}

/// What to say when a gateway server rejects the request as unauthorized.
///
/// The raw body used to be pasted after "MCP: " — so the banner read `MCP: {"error":"unauthorized"}`, which tells a
/// person nothing they can act on and hides the real question: does DB Desk *have* a token, or does it need one?
/// Those are different problems with different fixes, so they get different sentences.
pub fn auth_failure(kind: &str, status: u16, had_token: bool) -> String {
    if had_token {
        format!(
            "{kind}: this server rejected DB Desk's token ({status}). Press Authorize in the connection's settings \
             to replace it, then try again."
        )
    } else {
        format!(
            "{kind}: this server needs authorization and DB Desk has no token for it (it answered {status}). Open \
             the connection's settings and press Authorize, then try again."
        )
    }
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    line.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_object_becomes_columns_and_rows() {
        let value = json!({
            "columns": [{"name": "id", "type": "int"}, "name"],
            "rows": [[1, "Ali"], [2, "Siti"]]
        });
        let page = table_from_value(&value, 10).expect("table");
        assert_eq!(page.columns.len(), 2);
        assert_eq!(page.columns[0].kind, "int");
        assert_eq!(page.columns[1].name, "name");
        assert_eq!(page.rows, vec![vec![json!(1), json!("Ali")], vec![json!(2), json!("Siti")]]);
    }

    #[test]
    fn an_mcp_result_is_unwrapped_through_structured_content() {
        let value = json!({
            "structuredContent": {
                "columns": [{"name": "n", "type": "bigint"}],
                "rows": [[200000]]
            }
        });
        let page = table_from_value(&value, 10).expect("table");
        assert_eq!(page.columns[0].name, "n");
        assert_eq!(page.rows[0][0], json!(200000));
    }

    #[test]
    fn mcp_text_content_holding_json_is_parsed() {
        let value = json!({
            "content": [{ "type": "text", "text": "{\"columns\":[{\"name\":\"x\"}],\"rows\":[[7]]}" }]
        });
        let page = table_from_value(&value, 10).expect("table");
        assert_eq!(page.rows[0][0], json!(7));
    }

    #[test]
    fn a_bare_array_of_objects_gets_its_columns_from_the_keys() {
        let value = json!([{ "id": 1, "name": "Ali" }, { "id": 2, "name": "Siti", "extra": true }]);
        let page = table_from_value(&value, 10).expect("table");
        assert_eq!(
            page.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            vec!["id", "name", "extra"]
        );
        assert_eq!(page.rows[1][2], json!(true), "a field missing from earlier rows still gets a column");
    }

    #[test]
    fn limits_are_kept_and_the_cut_is_announced() {
        let value = json!({ "columns": [{"name": "i"}], "rows": [[1], [2], [3]] });
        let page = table_from_value(&value, 2).expect("table");
        assert_eq!(page.rows.len(), 2);
        assert!(page.truncated);
    }

    #[test]
    fn a_non_table_answer_is_refused_with_its_shape() {
        let error = table_from_value(&json!("not rows"), 10).expect_err("refused");
        assert!(error.1.contains("a string"), "{}", error.1);
    }

    #[test]
    fn sse_framing_is_understood() {
        let envelope = parse_envelope("event: message\ndata: {\"result\":{\"ok\":true}}\n")
            .expect("parses");
        assert_eq!(envelope["result"]["ok"], json!(true));
    }
}

#[cfg(test)]
mod gateway_tests {
    use super::*;

    #[test]
    fn an_unauthorized_answer_without_a_token_asks_for_authorization() {
        let message = auth_failure("MCP", 401, false);
        assert!(message.contains("needs authorization"), "{message}");
        assert!(message.contains("Authorize"), "it must name the button that fixes it: {message}");
        assert!(!message.contains("unauthorized\""), "the server's raw body is not an instruction: {message}");
    }

    #[test]
    fn a_rejected_token_says_the_token_is_the_problem() {
        let message = auth_failure("MCP", 403, true);
        assert!(message.contains("rejected DB Desk's token"), "{message}");
        assert!(message.contains("403"), "the status stays visible: {message}");
        assert!(message.contains("Authorize"), "{message}");
    }

    #[test]
    fn the_two_situations_do_not_read_the_same() {
        assert_ne!(auth_failure("MCP", 401, false), auth_failure("MCP", 401, true));
    }
}

#[cfg(test)]
mod row_shape_tests {
    use super::*;
    use serde_json::json;

    /// What a Postgres MCP gateway answers: rows as objects, not arrays.
    #[test]
    fn object_rows_keep_their_column_names() {
        let value = json!({
            "columns": [{"name": "schema_name"}, {"name": "name"}, {"name": "kind"}, {"name": "est_rows"}],
            "rows": [
                {"schema_name": "public", "name": "orders", "kind": "table", "est_rows": 0},
                {"schema_name": "public", "name": "customers", "kind": "view", "est_rows": 0}
            ]
        });
        let page = table_from_value(&value, 10).expect("parses");
        let names: Vec<&str> = page.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["schema_name", "name", "kind", "est_rows"], "the server's column order wins");
        assert_eq!(page.rows[0][1], json!("orders"), "a name must be a name, not the whole row");
        assert_eq!(page.rows[1][2], json!("view"));
    }

    /// The bug exactly as it shipped: one cell holding `{"est_rows":0,"kind":"table","name":"…`.
    #[test]
    fn a_row_object_never_becomes_a_single_cell() {
        let value = json!({ "rows": [{"name": "orders"}, {"name": "customers"}] });
        let page = table_from_value(&value, 10).expect("parses");
        assert_eq!(page.columns.len(), 1);
        assert_eq!(page.columns[0].name, "name");
        assert_eq!(page.rows[0].len(), 1, "one cell per column, never a serialised row");
        assert_eq!(page.rows[0][0], json!("orders"));
    }

    /// Keys the server did not declare still get a column, in the order they appear.
    #[test]
    fn undeclared_keys_are_appended_after_the_declared_ones() {
        let value = json!({
            "columns": [{"name": "name"}],
            "rows": [{"name": "orders", "schema_name": "public"}]
        });
        let page = table_from_value(&value, 10).expect("parses");
        let names: Vec<&str> = page.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["name", "schema_name"]);
        assert_eq!(page.rows[0][1], json!("public"));
    }

    /// Array rows keep working untouched.
    #[test]
    fn array_rows_are_still_taken_as_they_come() {
        let value = json!({ "rows": [[1, "Ali"], [2, "Siti"]] });
        let page = table_from_value(&value, 10).expect("parses");
        assert_eq!(page.rows[0], vec![json!(1), json!("Ali")]);
    }
}

#[cfg(test)]
mod http_gateway_tests {
    use super::*;

    #[tokio::test]
    async fn an_http_gateway_can_be_a_get_with_saved_headers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let app = axum::Router::new().route(
            "/q",
            axum::routing::get(
                |axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
                 headers: axum::http::HeaderMap| async move {
                    assert_eq!(params.get("q").map(String::as_str), Some("SELECT 1"));
                    assert_eq!(
                        headers.get("cf-access-client-id").and_then(|value| value.to_str().ok()),
                        Some("id")
                    );
                    axum::Json(serde_json::json!({ "ok": true }))
                },
            ),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });

        let url = format!("http://127.0.0.1:{port}/q");
        let headers = header_pairs("CF-Access-Client-Id: id");
        let gateway = Gateway {
            url: &url,
            tool: "",
            sql_argument: "q",
            extra: None,
            token: None,
            headers: &headers,
            method: "GET",
            body_mode: "json",
            timeout: std::time::Duration::from_secs(10),
        };
        let value = http_query(&gateway, "SELECT 1").await.expect("answered");
        assert_eq!(value["ok"], serde_json::json!(true));
    }
}

#[cfg(test)]
mod failure_message_tests {
    use super::*;

    #[test]
    fn a_tool_error_is_read_as_a_sentence() {
        let text = r#"{"code":"db_unavailable","message":"query: Error 1049 (42000): Unknown database '0'"}"#;
        assert_eq!(
            failure_message(text),
            "query: Error 1049 (42000): Unknown database '0' (db_unavailable)",
            "the message without the braces, with the code kept beside it"
        );
    }

    #[test]
    fn a_nested_error_object_is_unwrapped() {
        assert_eq!(failure_message(r#"{"error":{"message":"permission denied","code":"forbidden"}}"#), "permission denied (forbidden)");
        assert_eq!(failure_message(r#"{"error":"timeout"}"#), "timeout");
        assert_eq!(failure_message(r#"{"detail":"no such table"}"#), "no such table");
    }

    #[test]
    fn plain_text_is_left_alone() {
        assert_eq!(failure_message("connection refused"), "connection refused");
        assert_eq!(failure_message(""), "");
    }

    #[test]
    fn a_cloudflare_block_names_the_edge_and_the_ray_id() {
        let page = "<html><title>Attention Required! | Cloudflare</title>\n\
            Sorry, you have been blocked ... Cloudflare Ray ID: a6527e089d773e42</html>";
        let message = cloudflare_block("MCP", 403, page).expect("recognised");
        assert!(message.contains("Cloudflare"), "{message}");
        assert!(message.contains("a6527e089d773e42"), "the server owner needs the Ray ID: {message}");
        assert!(message.contains("firewall"), "{message}");
        assert!(!message.contains("rejected DB Desk's token"), "it is not an OAuth rejection: {message}");
    }

    #[test]
    fn an_ordinary_auth_answer_is_not_a_cloudflare_block() {
        assert!(cloudflare_block("MCP", 401, r#"{"error":"unauthorized"}"#).is_none());
        assert!(cloudflare_block("MCP", 500, "upstream failed").is_none());
    }
}
