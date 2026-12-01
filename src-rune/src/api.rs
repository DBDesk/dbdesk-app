//! The sidecar, over HTTP.
//!
//! Phase 2 of the Rune move: the window talks to the Python sidecar that already serves the shipped app, so
//! the transport is proven before any of it is rewritten in Rust. Every call here mirrors a route the Qt
//! app's JavaScript uses (`/api/connections`, `/api/connections/{id}/tree`, `/api/table/rows`).

use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

/// Fields the window does not read yet are kept (and allow(dead_code) explains why): the sidecar sends
/// them, and dropping them here would only mean digging the schema out again next phase.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize)]
pub struct Connection {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub dbname: String,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub production: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TableRef {
    pub schema: String,
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub est_rows: i64,
}

#[allow(dead_code)] // the schema name is only a container here; each table carries its own
#[derive(Clone, Debug, Deserialize)]
struct Schema {
    name: String,
    #[serde(default)]
    tables: Vec<TableRef>,
}

#[derive(Clone, Debug, Deserialize)]
struct TreeResponse {
    #[serde(default)]
    schemas: Vec<Schema>,
}

#[derive(Clone, Debug, Deserialize)]
struct ConnectionsResponse {
    #[serde(default)]
    connections: Vec<Connection>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ColumnMeta {
    pub name: String,
    #[serde(default, rename = "type")]
    pub kind: String,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize)]
pub struct RowPage {
    #[serde(default)]
    pub columns: Vec<ColumnMeta>,
    #[serde(default)]
    pub rows: Vec<Vec<Value>>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub duration_ms: u64,
}

#[derive(Clone, Debug)]
pub struct RowRequest {
    pub connection: String,
    pub database: String,
    pub schema: String,
    pub table: String,
    pub limit: u32,
    pub offset: u32,
}

pub struct Client {
    base: String,
    agent: ureq::Agent,
}

impl Client {
    pub fn new(port: u16) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .into();
        Client { base: format!("http://127.0.0.1:{port}"), agent }
    }

    fn get_text(&self, path: &str) -> Result<String, String> {
        let url = format!("{}{}", self.base, path);
        let mut response = self
            .agent
            .get(&url)
            .call()
            .map_err(|error| describe(&url, error))?;
        response
            .body_mut()
            .read_to_string()
            .map_err(|error| format!("{path}: {error}"))
    }

    /// Ready when the sidecar answers; the window can then show real data instead of a spinner.
    pub fn health(&self) -> Result<(), String> {
        self.get_text("/api/health").map(|_| ())
    }

    pub fn connections(&self) -> Result<Vec<Connection>, String> {
        let text = self.get_text("/api/connections")?;
        let parsed: ConnectionsResponse =
            serde_json::from_str(&text).map_err(|error| format!("/api/connections: {error}"))?;
        Ok(parsed.connections)
    }

    pub fn tree(&self, connection: &str, database: &str) -> Result<Vec<TableRef>, String> {
        let path = format!(
            "/api/connections/{}/tree?database={}",
            encode(connection),
            encode(database)
        );
        let text = self.get_text(&path)?;
        let parsed: TreeResponse = serde_json::from_str(&text).map_err(|error| format!("tree: {error}"))?;
        Ok(parsed
            .schemas
            .into_iter()
            .flat_map(|schema| {
                schema.tables.into_iter().map(move |mut table| {
                    if table.kind.is_empty() {
                        table.kind = "table".into();
                    }
                    table
                })
            })
            .collect())
    }

    pub fn rows(&self, request: &RowRequest) -> Result<RowPage, String> {
        let body = serde_json::json!({
            "connection_id": request.connection,
            "database": request.database,
            "schema": request.schema,
            "table": request.table,
            "limit": request.limit,
            "offset": request.offset,
            "filters": [],
        });
        let url = format!("{}/api/table/rows", self.base);
        let mut response = self
            .agent
            .post(&url)
            .header("content-type", "application/json")
            .send(body.to_string())
            .map_err(|error| describe(&url, error))?;
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|error| format!("rows: {error}"))?;
        serde_json::from_str(&text).map_err(|error| format!("rows: {error}"))
    }
}

fn describe(url: &str, error: ureq::Error) -> String {
    let text = error.to_string();
    if text.contains("connection refused") || text.contains("Connection refused") {
        return format!("the sidecar is not answering on {url} — start the app's backend first");
    }
    // the sidecar answers failures as {"detail": "..."} — that sentence is the useful part
    if let Some(rest) = text.find('{') {
        if let Ok(value) = serde_json::from_str::<Value>(&text[rest..]) {
            if let Some(detail) = value.get("detail").and_then(Value::as_str) {
                return detail.to_string();
            }
        }
    }
    text
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// A cell as the grid draws it: NULL, or the value's text.
pub fn cell_text(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

pub fn is_numeric(value: &Value) -> bool {
    matches!(value, Value::Number(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rows_page_parses_the_shape_the_sidecar_sends() {
        let text = r#"{
            "columns": [{"name": "id", "type": "integer"}, {"name": "note", "type": "text"}],
            "rows": [[1, "hello"], [2, null]],
            "truncated": true,
            "duration_ms": 12
        }"#;
        let page: RowPage = serde_json::from_str(text).expect("parses");
        assert_eq!(page.columns.len(), 2);
        assert_eq!(page.columns[0].kind, "integer");
        assert_eq!(cell_text(&page.rows[0][1]), "hello");
        assert_eq!(cell_text(&page.rows[1][1]), "NULL");
        assert!(page.truncated);
        assert_eq!(page.duration_ms, 12);
    }

    #[test]
    fn a_tree_flattens_to_tables_across_schemas() {
        let text = r#"{"schemas": [
            {"name": "public", "tables": [{"schema": "public", "name": "users", "kind": "table", "est_rows": 2}]},
            {"name": "audit", "tables": [{"schema": "audit", "name": "events", "kind": "view", "est_rows": 0}]}
        ]}"#;
        let parsed: TreeResponse = serde_json::from_str(text).expect("parses");
        let tables: Vec<TableRef> = parsed
            .schemas
            .into_iter()
            .flat_map(|schema| schema.tables)
            .collect();
        assert_eq!(tables.len(), 2);
        assert_eq!(tables[1].schema, "audit");
        assert_eq!(tables[1].kind, "view");
    }

    #[test]
    fn values_are_indexed_by_name_not_by_guess() {
        let page: RowPage = serde_json::from_str(
            r#"{"columns":[{"name":"n","type":"text"}],"rows":[["x"]]}"#,
        )
        .expect("parses");
        assert_eq!(page.columns[0].name, "n");
        assert!(!is_numeric(&page.rows[0][0]));
    }
}
