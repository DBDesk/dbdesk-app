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
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user },
        ],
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
}

/// A whole conversation, for the agent loop that has to see its own previous actions.
pub async fn chat(
    settings: &AiSettings,
    token: &str,
    messages: &[Value],
    timeout: Duration,
) -> Result<String, ApiError> {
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
    let url = format!("{base}/chat/completions");
    let mut payload = json!({
        "model": settings.model,
        "temperature": 0,
        "messages": messages,
        "response_format": { "type": "json_object" },
    });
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
        // not every OpenAI-compatible server knows `response_format`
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
    Ok(envelope
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string())
}
