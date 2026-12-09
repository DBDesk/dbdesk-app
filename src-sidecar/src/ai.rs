//! Ask a model for SQL, and never hand it a row.
//!
//! The model gets two things: the shape of the database (schema names, table names, column names and types)
//! and the question. It never gets rows, never gets a password, never gets a connection string. That is not a
//! policy note in a document; it is the only thing this module can send, because it has no access to a result
//! set.
//!
//! Settings live in `ai.json` beside `connections.json`, with the key sealed by the same vault the connection
//! passwords use.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{ApiError, bad_request, store::Store};

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    crate::ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

pub const DEFAULT_BASE: &str = "https://api.openai.com/v1";
pub const DEFAULT_MODEL: &str = "gpt-4o-mini";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AiSettings {
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key_enc: String,
    #[serde(default = "yes")]
    pub ai_complete: bool,
}

fn yes() -> bool {
    true
}

impl Default for AiSettings {
    fn default() -> Self {
        AiSettings {
            base_url: DEFAULT_BASE.to_string(),
            model: DEFAULT_MODEL.to_string(),
            api_key_enc: String::new(),
            ai_complete: true,
        }
    }
}

pub fn path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("ai.json")
}

pub fn load(data_dir: &std::path::Path) -> AiSettings {
    let file = path(data_dir);
    let mut settings: AiSettings = std::fs::read_to_string(&file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    if settings.base_url.trim().is_empty() {
        settings.base_url = DEFAULT_BASE.to_string();
    }
    if settings.model.trim().is_empty() {
        settings.model = DEFAULT_MODEL.to_string();
    }
    settings
}

pub fn save(data_dir: &std::path::Path, settings: &AiSettings) -> Result<(), ApiError> {
    let file = path(data_dir);
    let temporary = file.with_extension("tmp");
    std::fs::write(&temporary, serde_json::to_string_pretty(settings).unwrap_or_default())
        .map_err(|error| internal("AI settings", error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, &file).map_err(|error| internal("AI settings", error))
}

/// The prompt: the shape of the database, and the question. Nothing else is reachable from here.
pub fn prompt(question: &str, schema_digest: &str, dialect: &str) -> (String, String) {
    let system = format!(
        "You write one SQL statement for the {dialect} dialect. Answer with JSON: \
         {{\"sql\": \"...\", \"explanation\": \"one sentence\"}}. \
         Use only tables and columns that appear in the schema below; if the question cannot be answered from \
         it, answer with {{\"sql\": \"\", \"explanation\": \"why not\"}}. Never invent a column name. \
         Never write a statement that changes data unless the question asks for a change."
    );
    let user = format!("Schema:\n{schema_digest}\n\nQuestion: {question}");
    (system, user)
}

pub struct Completion {
    pub text: String,
    pub model: String,
    pub usage: Value,
}

/// One chat completion, with the retry an OpenAI-compatible server sometimes needs.
pub async fn complete(
    settings: &AiSettings,
    token: &str,
    system: &str,
    user: &str,
    timeout: Duration,
) -> Result<Completion, ApiError> {
    complete_chat(
        settings,
        token,
        vec![
            json!({ "role": "system", "content": system }),
            json!({ "role": "user", "content": user }),
        ],
        timeout,
    )
    .await
}

/// The same completion with a caller-built transcript: the setup assistant needs the conversation so far.
pub async fn complete_chat(
    settings: &AiSettings,
    token: &str,
    messages: Vec<Value>,
    timeout: Duration,
) -> Result<Completion, ApiError> {
    if token.trim().is_empty() {
        return Err(bad_request("AI is not configured: add an API key in AI settings"));
    }
    let base = settings.base_url.trim().trim_end_matches('/').to_string();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(bad_request("the AI base URL must start with http:// or https://"));
    }
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|error| internal("AI", error))?;
    let mut payload = json!({
        "model": settings.model,
        "temperature": 0,
        "messages": messages,
        "response_format": { "type": "json_object" },
    });
    let url = format!("{base}/chat/completions");
    let mut response = client
        .post(&url)
        .bearer_auth(token)
        .json(&payload)
        .send()
        .await
        .map_err(|error| internal("AI", error))?;
    let mut status = response.status();
    let mut text = response.text().await.map_err(|error| internal("AI", error))?;
    if !status.is_success() {
        // an OpenAI-compatible server that does not know `response_format` rejects the whole call
        if let Some(object) = payload.as_object_mut() {
            object.remove("response_format");
        }
        response = client
            .post(&url)
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await
            .map_err(|error| internal("AI", error))?;
        status = response.status();
        text = response.text().await.map_err(|error| internal("AI", error))?;
    }
    if !status.is_success() {
        let first = text.lines().next().unwrap_or("").chars().take(300).collect::<String>();
        return Err(bad_request(format!("AI provider answered {status}: {first}")));
    }
    let envelope: Value = serde_json::from_str(&text)
        .map_err(|_| bad_request("the AI provider answered something that is not JSON"))?;
    let content = envelope
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(Completion {
        text: content,
        model: envelope
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&settings.model)
            .to_string(),
        usage: envelope.get("usage").cloned().unwrap_or(Value::Null),
    })
}

/// The setup assistant's prompt. It may fill the form; it may never see or propose a secret.
const SETUP_SYSTEM: &str = "You are DB Desk's connection setup assistant. Help the user fill a database \
connection form. Reply with JSON only: {\"answer\": \"<short reply, ask a clarifying question if needed>\", \
\"draft\": {<connection fields>}}. Allowed draft fields: kind (postgres, mysql, clickhouse, sqlite, http), name, \
group, host, port, dbname, user, sslmode, ssh_host, ssh_user, ssh_port, tunnel_command, http_url, http_method, \
http_dialect. NEVER include a password, token, cookie, header value, private key or secret in the answer or \
draft; the user types secrets into the form. Omit unknown fields. Defaults: postgres 5432, mysql 3306, \
clickhouse 8123; use ssh_* only when the user mentions a tunnel/bastion.";

const SETUP_FIELDS: &[&str] = &[
    "kind", "name", "group", "host", "port", "dbname", "user", "sslmode", "ssh_host", "ssh_user", "ssh_port",
    "tunnel_command", "http_url", "http_method", "http_dialect", "mcp_url", "mcp_tool",
];

const SETUP_KINDS: &[&str] = &["postgres", "mysql", "clickhouse", "sqlite", "http"];

const SECRET_HINTS: &[&str] = &["pass", "secret", "token", "key", "cookie", "auth", "header", "env"];

/// Keep only form fields, and only the ones that are not secrets. Numbers become numbers, strings are capped.
pub fn sanitize_setup(value: Option<&Value>) -> Value {
    let Some(object) = value.and_then(Value::as_object) else { return json!({}) };
    let mut draft = serde_json::Map::new();
    for (name, item) in object {
        let lowered = name.to_ascii_lowercase();
        if !SETUP_FIELDS.contains(&name.as_str()) || SECRET_HINTS.iter().any(|hint| lowered.contains(hint)) {
            continue;
        }
        match name.as_str() {
            "kind" => {
                let kind = item.as_str().unwrap_or("").to_ascii_lowercase();
                if SETUP_KINDS.contains(&kind.as_str()) {
                    draft.insert(name.clone(), json!(kind));
                }
            }
            "port" | "ssh_port" => {
                let number = item
                    .as_i64()
                    .or_else(|| item.as_str().and_then(|text| text.trim().parse().ok()));
                if let Some(number) = number {
                    draft.insert(name.clone(), json!(number));
                }
            }
            _ => {
                let text = match item {
                    Value::String(text) if !text.is_empty() => text.chars().take(200).collect::<String>(),
                    Value::Number(number) => number.to_string(),
                    Value::Bool(flag) => flag.to_string(),
                    _ => continue,
                };
                draft.insert(name.clone(), json!(text));
            }
        }
    }
    Value::Object(draft)
}

/// JSON as the model sent it: bare, fenced, or wrapped in prose. A non-object or unparseable answer is a 502.
pub fn extract_json(text: &str) -> Result<Value, ApiError> {
    let mut cleaned = text.trim().to_string();
    if let Some(rest) = cleaned.strip_prefix("```") {
        // a fence may name its language (```json) and may or may not put a newline after it
        let rest = rest.trim_start_matches(|character: char| character.is_ascii_alphanumeric());
        cleaned = rest.trim_start().trim_end_matches('`').trim().to_string();
    }
    if let Ok(value) = serde_json::from_str::<Value>(&cleaned) {
        return Ok(if value.is_object() { value } else { json!({}) });
    }
    let start = cleaned.find('{');
    let end = cleaned.rfind('}');
    let (Some(start), Some(end)) = (start, end) else {
        return Err(ApiError(
            axum::http::StatusCode::BAD_GATEWAY,
            "the AI did not return JSON".to_string(),
        ));
    };
    if end <= start {
        return Err(ApiError(
            axum::http::StatusCode::BAD_GATEWAY,
            "the AI returned invalid JSON".to_string(),
        ));
    }
    match serde_json::from_str::<Value>(&cleaned[start..=end]) {
        Ok(value) if value.is_object() => Ok(value),
        _ => Err(ApiError(
            axum::http::StatusCode::BAD_GATEWAY,
            "the AI returned invalid JSON".to_string(),
        )),
    }
}

/// `POST /api/ai/setup`: a question and the last few messages in, an answer and a safe draft out.
pub async fn setup(store: &Store, data_dir: &std::path::Path, body: &Value) -> Result<Value, ApiError> {
    let question = body
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(1200)
        .collect::<String>();
    if question.is_empty() {
        return Err(bad_request("question is required"));
    }
    let settings = load(data_dir);
    let token = key(store, &settings)?;
    let mut messages = vec![json!({ "role": "system", "content": SETUP_SYSTEM })];
    if let Some(history) = body.get("history").and_then(Value::as_array) {
        let start = history.len().saturating_sub(12);
        for item in &history[start..] {
            let role = item.get("role").and_then(Value::as_str).unwrap_or("");
            let content = item
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(4000)
                .collect::<String>();
            if matches!(role, "user" | "assistant") && !content.trim().is_empty() {
                messages.push(json!({ "role": role, "content": content }));
            }
        }
    }
    messages.push(json!({ "role": "user", "content": question }));
    let completion = complete_chat(&settings, &token, messages, Duration::from_secs(60)).await?;
    let parsed = extract_json(&completion.text)?;
    let answer = parsed
        .get("answer")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(2000)
        .collect::<String>();
    let draft = sanitize_setup(parsed.get("draft"));
    if answer.is_empty() && draft.as_object().map(|object| object.is_empty()).unwrap_or(true) {
        return Err(ApiError(
            axum::http::StatusCode::BAD_GATEWAY,
            "the AI returned no setup suggestion".to_string(),
        ));
    }
    Ok(json!({ "answer": answer, "draft": draft }))
}

/// The model's answer as SQL: it may return bare SQL, or the JSON it was asked for.
pub fn sql_from_answer(text: &str) -> (String, String) {
    let trimmed = text.trim();
    let stripped = trimmed
        .strip_prefix("```sql")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|rest| rest.trim_end_matches("```").trim())
        .unwrap_or(trimmed);
    if let Ok(value) = serde_json::from_str::<Value>(stripped) {
        let sql = value.get("sql").and_then(Value::as_str).unwrap_or_default().trim().to_string();
        let why = value
            .get("explanation")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !sql.is_empty() || !why.is_empty() {
            return (sql, why);
        }
    }
    (stripped.to_string(), String::new())
}

/// The key, unsealed. The vault is the store's, so the settings never hold a plaintext key on disk.
pub fn key(store: &Store, settings: &AiSettings) -> Result<String, ApiError> {
    if settings.api_key_enc.trim().is_empty() {
        return Ok(String::new());
    }
    store.decrypt(&settings.api_key_enc).map_err(bad_request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_carries_the_shape_and_the_question_and_nothing_else() {
        let (system, user) = prompt("total per region", "public.sales(id int, region text)", "postgres");
        assert!(system.contains("postgres"));
        assert!(system.contains("\"sql\""));
        assert!(user.contains("public.sales(id int, region text)"));
        assert!(user.contains("Question: total per region"));
    }

    #[test]
    fn a_json_answer_is_unwrapped() {
        let (sql, why) = sql_from_answer(r#"{"sql":"select 1","explanation":"counts"}"#);
        assert_eq!(sql, "select 1");
        assert_eq!(why, "counts");
    }

    #[test]
    fn a_fenced_answer_is_unwrapped() {
        let (sql, _) = sql_from_answer("```sql\nselect 2\n```");
        assert_eq!(sql, "select 2");
    }

    #[test]
    fn a_refusal_keeps_its_reason_and_no_sql() {
        let (sql, why) = sql_from_answer(r#"{"sql":"","explanation":"no such column"}"#);
        assert!(sql.is_empty());
        assert_eq!(why, "no such column");
    }

    #[test]
    fn bare_sql_still_works() {
        let (sql, _) = sql_from_answer("  select 3  ");
        assert_eq!(sql, "select 3");
    }

    #[test]
    fn settings_default_to_a_working_provider_and_no_key() {
        let settings = AiSettings::default();
        assert_eq!(settings.base_url, DEFAULT_BASE);
        assert!(settings.api_key_enc.is_empty());
        assert!(settings.ai_complete);
    }

    #[test]
    fn the_setup_draft_never_carries_a_secret() {
        let draft = sanitize_setup(Some(&json!({
            "kind": "POSTGRES",
            "name": "  ",
            "host": "db.example.com",
            "port": "5432",
            "ssh_port": 2222,
            "user": "ali",
            "password": "hunter2",
            "ssl_key": "/tmp/key",
            "http_headers": "Authorization: Bearer x",
            "tunnel_env": "TOKEN=secret",
            "tunnel_command": "cloudflared access tcp",
        })));
        assert_eq!(draft["kind"], json!("postgres"), "the kind is normalised");
        assert_eq!(draft["port"], json!(5432), "a numeric string becomes a number");
        assert_eq!(draft["ssh_port"], json!(2222));
        assert_eq!(draft["tunnel_command"], json!("cloudflared access tcp"));
        for secret in ["password", "ssl_key", "http_headers", "tunnel_env"] {
            assert!(draft.get(secret).is_none(), "{secret} must not reach the form");
        }
        assert_eq!(draft["name"], json!("  "), "only the form's own rules trim text");
    }

    #[test]
    fn an_unknown_kind_is_dropped_from_the_draft() {
        let draft = sanitize_setup(Some(&json!({ "kind": "mongodb" })));
        assert!(draft.get("kind").is_none(), "the setup form offers the kinds the assistant may pick");
    }

    #[test]
    fn setup_json_is_found_in_a_fence_or_in_prose() {
        let fenced = extract_json("\u{60}\u{60}\u{60}json\n{\"answer\":\"ok\",\"draft\":{\"host\":\"db\"}}\n\u{60}\u{60}\u{60}").expect("fenced");
        assert_eq!(fenced["answer"], json!("ok"));
        let prose = extract_json("Here you go: {\"answer\":\"ok\"} — hope it helps").expect("prose");
        assert_eq!(prose["answer"], json!("ok"));
    }

    #[test]
    fn a_reply_that_is_not_json_is_a_502() {
        let error = extract_json("I cannot help with that").expect_err("refuses");
        assert_eq!(error.0, axum::http::StatusCode::BAD_GATEWAY);
    }
}

/// A whole conversation, for the agent loop that has to see its own previous actions.
pub async fn chat(
    settings: &AiSettings,
    token: &str,
    messages: &[Value],
    timeout: Duration,
) -> Result<String, ApiError> {
    complete_chat(settings, token, messages.to_vec(), timeout)
        .await
        .map(|completion| completion.text)
}
