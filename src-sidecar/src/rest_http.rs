//! Engines that are an HTTP API rather than a database protocol.
//!
//! Elasticsearch, InfluxDB 3 and libSQL have no driver to link and no port to tunnel: each answers HTTPS with
//! its own vocabulary and its own JSON shape for a row. That is exactly why they are here and not in the SQL
//! engines — the only thing they share is how a request is made.
//!
//! Every function returns the same `Page`, so the grid does not care which of them it is looking at.

use std::time::Duration;

use serde_json::{Value, json};

use crate::{ColumnOut, Page, TableOut};
use crate::{ApiError, bad_request};

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

/// What a REST connection needs to be reached: the base URL and the bearer token, already unsealed.
pub struct Rest<'a> {
    pub base: String,
    pub token: &'a str,
    pub database: &'a str,
    pub timeout: Duration,
}

impl Rest<'_> {
    fn client(&self) -> Result<reqwest::Client, ApiError> {
        reqwest::Client::builder()
            .timeout(self.timeout)
            .build()
            .map_err(|error| internal("REST", error))
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<Value, ApiError> {
        let url = format!("{}{}", self.base.trim_end_matches('/'), path);
        let mut request = self.client()?.request(method, &url).header("accept", "application/json");
        if !self.token.trim().is_empty() {
            request = request.bearer_auth(self.token);
        }
        if let Some(body) = body {
            request = request.header("content-type", "application/json").json(&body);
        }
        let response = request.send().await.map_err(|_error| {
            // the request itself failed: the URL or the socket, and it is worth saying which
            ApiError(
                axum::http::StatusCode::BAD_GATEWAY,
                format!("{}: cannot reach {}", self.name(), url),
            )
        })?;
        let status = response.status();
        let text = response.text().await.map_err(|error| internal("REST", error))?;
        if !status.is_success() {
            return Err(bad_request(format!("{}: {}", self.name(), first_message(&text, status.as_u16()))));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text)
            .map_err(|_| bad_request(format!("{}: the API answered something that is not JSON", self.name())))
    }

    fn name(&self) -> &'static str {
        if self.base.contains("api/v3") || self.base.contains(":8181") {
            "InfluxDB"
        } else {
            "REST"
        }
    }
}

/// The API's own message, which is the part that tells you what to do.
fn first_message(text: &str, status: u16) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if let Some(error) = value.get("error") {
            if let Some(kind) = error.get("type").and_then(Value::as_str) {
                let reason = error.get("reason").and_then(Value::as_str).unwrap_or("");
                return format!("{kind}: {reason}");
            }
            if let Some(message) = error.as_str() {
                return message.to_string();
            }
        }
        if let Some(message) = value.get("message").and_then(Value::as_str) {
            return message.to_string();
        }
    }
    let line = text.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        format!("HTTP {status}")
    } else {
        line.chars().take(300).collect()
    }
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn number_of(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        .unwrap_or(0)
}

// --------------------------------------------------------------------------- Elasticsearch

/// Elasticsearch is index-shaped: indices are the tables, mapping fields are the columns.
pub mod elasticsearch {
    use super::*;

    pub async fn tree(rest: &Rest<'_>) -> Result<Vec<TableOut>, ApiError> {
        let listing = rest.call(reqwest::Method::GET, "/_cat/indices?format=json&h=index,docs.count", None).await?;
        let mut tables = Vec::new();
        for entry in listing.as_array().cloned().unwrap_or_default() {
            let name = entry.get("index").and_then(Value::as_str).unwrap_or_default();
            if name.is_empty() || name.starts_with('.') {
                continue; // the cluster's own bookkeeping indices are not the user's data
            }
            tables.push(TableOut {
                schema: String::new(),
                name: name.to_string(),
                kind: "index".to_string(),
                est_rows: entry.get("docs.count").map(number_of).unwrap_or(0),
            });
        }
        tables.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(tables)
    }

    pub async fn columns(rest: &Rest<'_>, index: &str) -> Result<Vec<ColumnOut>, ApiError> {
        let mapping = rest
            .call(reqwest::Method::GET, &format!("/{}/_mapping", url_escape(index)), None)
            .await?;
        let mut columns = Vec::new();
        for body in mapping.as_object().cloned().unwrap_or_default().values() {
            let fields = body
                .get("mappings")
                .and_then(|mapping| mapping.get("properties"))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for (name, spec) in fields {
                let kind = spec.get("type").and_then(Value::as_str).unwrap_or("object");
                if columns.iter().any(|column: &ColumnOut| column.name == name) {
                    continue;
                }
                columns.push(ColumnOut { name, kind: kind.to_string() });
            }
        }
        Ok(columns)
    }

    pub async fn rows(rest: &Rest<'_>, index: &str, filter: &str, limit: i64, offset: i64) -> Result<Page, ApiError> {
        let search = if filter.trim().is_empty() {
            json!({ "match_all": {} })
        } else {
            let parsed: Value = serde_json::from_str(filter)
                .map_err(|_| bad_request("an Elasticsearch filter must be a JSON query object"))?;
            if !parsed.is_object() {
                return Err(bad_request("an Elasticsearch filter must be a JSON query object"));
            }
            parsed
        };
        let body = json!({ "size": limit + 1, "from": offset, "query": search });
        let answer = rest
            .call(reqwest::Method::POST, &format!("/{}/_search", url_escape(index)), Some(body))
            .await?;
        let hits = answer
            .pointer("/hits/hits")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut names: Vec<String> = vec!["_id".to_string()];
        for hit in &hits {
            if let Some(source) = hit.get("_source").and_then(Value::as_object) {
                for key in source.keys() {
                    if !names.contains(key) {
                        names.push(key.clone());
                    }
                }
            }
        }
        let columns: Vec<ColumnOut> = if names.len() == 1 {
            columns(rest, index).await?
        } else {
            names.iter().map(|name| ColumnOut { name: name.clone(), kind: String::new() }).collect()
        };
        let mut rows: Vec<Vec<Value>> = hits
            .iter()
            .map(|hit| {
                names
                    .iter()
                    .map(|name| {
                        if name == "_id" {
                            hit.get("_id").cloned().unwrap_or(Value::Null)
                        } else {
                            hit.get("_source").and_then(|source| source.get(name)).cloned().unwrap_or(Value::Null)
                        }
                    })
                    .collect()
            })
            .collect();
        let truncated = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        Ok(Page { columns, rows, truncated })
    }

    /// Elasticsearch has a SQL endpoint on some distributions; when it is missing, it says so plainly.
    pub async fn query(rest: &Rest<'_>, sql: &str, limit: i64) -> Result<Page, ApiError> {
        let body = json!({ "query": sql, "fetch_size": limit });
        let answer = rest.call(reqwest::Method::POST, "/_sql?format=json", Some(body)).await?;
        let columns: Vec<ColumnOut> = answer
            .get("columns")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|column| ColumnOut {
                name: column.get("name").map(text_of).unwrap_or_default(),
                kind: column.get("type").map(text_of).unwrap_or_default(),
            })
            .collect();
        let mut rows: Vec<Vec<Value>> = answer
            .get("rows")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .map(|row| row.as_array().cloned().unwrap_or_else(|| vec![row.clone()]))
                    .collect()
            })
            .unwrap_or_default();
        let truncated = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        Ok(Page { columns, rows, truncated })
    }
}

// --------------------------------------------------------------------------- InfluxDB 3

/// InfluxDB 3 answers SQL over HTTP, which makes it the easiest of the three to model as a table.
pub mod influx {
    use super::*;

    pub async fn tree(rest: &Rest<'_>) -> Result<Vec<TableOut>, ApiError> {
        let sql = "SELECT table_schema, table_name, table_type FROM information_schema.tables \
                   WHERE table_schema NOT IN ('information_schema','system') ORDER BY 1, 2";
        let page = sql_query(rest, sql, 500).await?;
        Ok(page
            .rows
            .into_iter()
            .map(|row| TableOut {
                schema: row.first().map(|value| text_of(value)).unwrap_or_else(|| "iox".into()),
                name: row.get(1).map(|value| text_of(value)).unwrap_or_default(),
                kind: row.get(2).map(|value| text_of(value)).unwrap_or_else(|| "table".into()),
                est_rows: 0,
            })
            .collect())
    }

    pub async fn columns(rest: &Rest<'_>, schema: &str, table: &str) -> Result<Vec<ColumnOut>, ApiError> {
        let sql = format!(
            "SELECT column_name, data_type FROM information_schema.columns \
             WHERE table_name = '{}' {} ORDER BY ordinal_position",
            literal(table),
            if schema.is_empty() { String::new() } else { format!("AND table_schema = '{}'", literal(schema)) }
        );
        let page = sql_query(rest, &sql, 500).await?;
        Ok(page
            .rows
            .into_iter()
            .map(|row| ColumnOut {
                name: row.first().map(|value| text_of(value)).unwrap_or_default(),
                kind: row.get(1).map(|value| text_of(value)).unwrap_or_default(),
            })
            .collect())
    }

    pub async fn rows(rest: &Rest<'_>, query: &crate::engine::RowQuery<'_>) -> Result<Page, ApiError> {
        let mut sql = format!("SELECT * FROM {}", crate::engine::quote_double(query.table));
        if !query.order_by.is_empty() {
            sql.push_str(&format!(
                " ORDER BY {} {}",
                crate::engine::quote_double(query.order_by),
                crate::engine::direction(query.order_dir)
            ));
        }
        sql.push_str(&format!(" LIMIT {} OFFSET {}", query.limit + 1, query.offset));
        let mut page = sql_query(rest, &sql, query.limit).await?;
        if page.columns.is_empty() {
            page.columns = columns(rest, query.schema, query.table).await?;
        }
        Ok(page)
    }

    pub async fn query(rest: &Rest<'_>, sql: &str, limit: i64) -> Result<Page, ApiError> {
        sql_query(rest, sql, limit).await
    }

    async fn sql_query(rest: &Rest<'_>, sql: &str, limit: i64) -> Result<Page, ApiError> {
        let database = if rest.database.is_empty() { "public" } else { rest.database };
        let body = json!({ "db": database, "q": sql, "format": "json" });
        let answer = rest.call(reqwest::Method::POST, "/api/v3/query_sql", Some(body)).await?;
        // InfluxDB answers an array of objects, one per row
        let items = answer.as_array().cloned().unwrap_or_default();
        let mut names: Vec<String> = Vec::new();
        for item in &items {
            if let Some(map) = item.as_object() {
                for key in map.keys() {
                    if !names.contains(key) {
                        names.push(key.clone());
                    }
                }
            }
        }
        let columns: Vec<ColumnOut> = names
            .iter()
            .map(|name| ColumnOut {
                name: name.clone(),
                kind: items
                    .first()
                    .and_then(|item| item.get(name))
                    .map(kind_of)
                    .unwrap_or_default()
                    .to_string(),
            })
            .collect();
        let mut rows: Vec<Vec<Value>> = items
            .iter()
            .map(|item| names.iter().map(|name| item.get(name).cloned().unwrap_or(Value::Null)).collect())
            .collect();
        let truncated = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        Ok(Page { columns, rows, truncated })
    }

    fn kind_of(value: &Value) -> &'static str {
        match value {
            Value::Number(number) if number.is_i64() => "int",
            Value::Number(_) => "float",
            Value::Bool(_) => "bool",
            Value::String(_) => "string",
            _ => "",
        }
    }

    fn literal(text: &str) -> String {
        text.replace('\'', "''")
    }
}

// --------------------------------------------------------------------------- libSQL / Turso

/// libSQL over Hrana: one `execute`, then `close`. Every value comes back as `{type, value}`.
pub mod libsql {
    use super::*;

    pub async fn tree(rest: &Rest<'_>) -> Result<Vec<TableOut>, ApiError> {
        let page = run(rest, "SELECT name, type FROM sqlite_master WHERE type IN ('table','view') ORDER BY name").await?;
        Ok(page
            .rows
            .into_iter()
            .map(|row| TableOut {
                schema: String::new(),
                name: row.first().map(|value| text_of(value)).unwrap_or_default(),
                kind: if row.get(1).map(|value| text_of(value)).unwrap_or_default() == "view" { "view" } else { "table" }.to_string(),
                est_rows: 0,
            })
            .collect())
    }

    pub async fn columns(rest: &Rest<'_>, table: &str) -> Result<Vec<ColumnOut>, ApiError> {
        let page = run(rest, &format!("PRAGMA table_info({})", crate::engine::quote_double(table))).await?;
        Ok(page
            .rows
            .into_iter()
            .map(|row| ColumnOut {
                name: row.get(1).map(|value| text_of(value)).unwrap_or_default(),
                kind: row.get(2).map(|value| text_of(value)).unwrap_or_default(),
            })
            .collect())
    }

    pub async fn rows(rest: &Rest<'_>, query: &crate::engine::RowQuery<'_>) -> Result<Page, ApiError> {
        let mut sql = format!("SELECT * FROM {}", crate::engine::quote_double(query.table));
        if !query.order_by.is_empty() {
            sql.push_str(&format!(
                " ORDER BY {} {}",
                crate::engine::quote_double(query.order_by),
                crate::engine::direction(query.order_dir)
            ));
        }
        sql.push_str(&format!(" LIMIT {} OFFSET {}", query.limit + 1, query.offset));
        let mut page = run(rest, &sql).await?;
        if page.columns.is_empty() {
            page.columns = columns(rest, query.table).await?;
        }
        Ok(page)
    }

    pub async fn query(rest: &Rest<'_>, sql: &str, limit: i64) -> Result<Page, ApiError> {
        let mut page = run(rest, sql).await?;
        page.truncated = page.rows.len() as i64 > limit;
        page.rows.truncate(limit as usize);
        Ok(page)
    }

    async fn run(rest: &Rest<'_>, sql: &str) -> Result<Page, ApiError> {
        let body = json!({
            "requests": [
                { "type": "execute", "stmt": { "sql": sql, "args": [] } },
                { "type": "close" }
            ]
        });
        let answer = rest.call(reqwest::Method::POST, "/v2/pipeline", Some(body)).await?;
        let first = answer
            .get("results")
            .and_then(Value::as_array)
            .and_then(|results| results.first())
            .cloned()
            .unwrap_or(Value::Null);
        if first.get("type").and_then(Value::as_str) == Some("error") {
            let message = first
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("query failed");
            return Err(bad_request(format!("libSQL: {message}")));
        }
        let result = first.pointer("/response/result").cloned().unwrap_or(Value::Null);
        let columns: Vec<ColumnOut> = result
            .get("cols")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|column| ColumnOut {
                name: column.get("name").map(text_of).unwrap_or_default(),
                kind: String::new(),
            })
            .collect();
        let rows: Vec<Vec<Value>> = result
            .get("rows")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|row| row.as_array().cloned().unwrap_or_default().iter().map(cell).collect())
            .collect();
        Ok(Page { columns, rows, truncated: false })
    }

    /// libSQL wraps every cell; the grid wants the value and the type it really is.
    pub(super) fn cell(value: &Value) -> Value {
        let Some(kind) = value.get("type").and_then(Value::as_str) else { return value.clone() };
        match kind {
            "null" => Value::Null,
            "integer" => value
                .get("value")
                .and_then(|inner| inner.as_str())
                .and_then(|text| text.parse::<i64>().ok())
                .map(|number| json!(number))
                .unwrap_or(Value::Null),
            "float" => value.get("value").and_then(Value::as_f64).map(|number| json!(number)).unwrap_or(Value::Null),
            _ => value.get("value").cloned().unwrap_or(Value::Null),
        }
    }
}

fn url_escape(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => character.to_string(),
            other => other
                .to_string()
                .as_bytes()
                .iter()
                .map(|byte| format!("%{byte:02X}"))
                .collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_api_error_keeps_the_engines_own_words() {
        let text = r#"{"error":{"type":"index_not_found_exception","reason":"no such index [nope]"}}"#;
        let message = first_message(text, 404);
        assert!(message.contains("index_not_found_exception"), "{message}");
        assert!(message.contains("no such index"), "{message}");
    }

    #[test]
    fn a_plain_text_error_is_still_readable() {
        assert_eq!(first_message("upstream timeout", 504), "upstream timeout");
        assert_eq!(first_message("", 500), "HTTP 500");
    }

    #[test]
    fn a_libsql_cell_is_unwrapped_with_its_type() {
        assert_eq!(libsql::cell(&json!({"type": "integer", "value": "42"})), json!(42));
        assert_eq!(libsql::cell(&json!({"type": "float", "value": 1.5})), json!(1.5));
        assert_eq!(libsql::cell(&json!({"type": "null"})), Value::Null);
        assert_eq!(libsql::cell(&json!({"type": "text", "value": "Ali"})), json!("Ali"));
    }

    #[test]
    fn an_index_name_with_a_dot_is_escaped_not_guessed() {
        assert_eq!(url_escape("logs-2026.12"), "logs-2026.12");
        assert_eq!(url_escape("a b"), "a%20b");
    }
}
