//! DB Desk's local backend, in Rust — B1 (SQLite, PostgreSQL) and B2 (MySQL/MariaDB, ClickHouse).
//!
//! The window, the browser client and the Hermes plugin all speak one JSON API to a sidecar on loopback.
//! Today that sidecar is Python and takes 1.3–1.5 s to answer its first request after launch. This is the
//! same API, same store, same vault format, in Rust: it starts in tens of milliseconds and it removes
//! CPython from the download.
//!
//! Engines live in `engine`: one module per engine, one shape out, and an engine that is not here yet says
//! so by name instead of returning an empty page.

#![forbid(unsafe_code)]
#![recursion_limit = "256"]

mod ai;
mod approvals;
mod bundle;
mod cassandra;
mod agent;
mod connections;
mod ddl;
mod decrypt;
mod engine;
mod filters;
mod mcp;
mod panels;
mod gateway;
mod mutate;
mod nosql;
#[cfg(feature = "oracle")]
mod oracle;
mod rest_http;
mod server_mode;
mod state;
mod ssh_config;
mod store;
mod tableplus;
mod timezone;
mod transfer;
mod tunnel;

use std::time::Instant;

use base64::Engine as _;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use engine::RowQuery;
use store::{Connection, Store};

// --------------------------------------------------------------------------- shapes

#[derive(Serialize, Clone, Debug)]
pub struct ColumnOut {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct TableOut {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub est_rows: i64,
}

#[derive(Debug)]
pub struct Page {
    pub columns: Vec<ColumnOut>,
    pub rows: Vec<Vec<Value>>,
    pub truncated: bool,
}

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "detail": self.1 }))).into_response()
    }
}

pub fn bad_request(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, message.into())
}

pub fn not_implemented(kind: &str) -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        format!(
            "{kind} is not served by the Rust backend yet — it still runs through the Python sidecar. \
             Engines here today: {}",
            engine::supported().join(", ")
        ),
    )
}

fn internal(error: String) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, error)
}

type Api<T> = Result<Json<T>, ApiError>;

#[derive(Clone)]
struct App {
    /// Open forwards and tunnel commands, by connection id. A tunnel is a thing that is running, so it lives
    /// here, not on disk.
    tunnels: std::sync::Arc<tokio::sync::Mutex<std::collections::HashMap<String, tunnel::Running>>>,
    store: Store,
    /// Server mode's sessions and login throttle. Present always; only enforced when `DBDESK_SERVER=1`.
    gate: std::sync::Arc<server_mode::ServerMode>,
}

// --------------------------------------------------------------------------- routes

async fn health() -> Json<Value> {
    Json(json!({
        "ok": true,
        "backend": "rust",
        "version": env!("CARGO_PKG_VERSION"),
        "engines": engine::supported(),
    }))
}

async fn connections(State(app): State<App>) -> Api<Value> {
    // the same shape a save returns: the list renders `http_url`, `mcp_url` and `ssh_host`, and a narrower
    // payload left those rows looking empty (a gateway whose address the client was never told)
    let list = app
        .store
        .all()
        .iter()
        .map(connections::public)
        .collect::<Vec<_>>();
    Ok(Json(json!({ "connections": list })))
}

#[derive(Deserialize)]
struct TreeQuery {
    #[serde(default)]
    database: String,
}

async fn tree(State(app): State<App>, Path(id): Path<String>, Query(query): Query<TreeQuery>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    let database = database_of(&connection, &query.database);
    let tables = engine::tree(&connection, &database).await?;
    let mut order: Vec<String> = Vec::new();
    let mut grouped: std::collections::BTreeMap<String, Vec<TableOut>> = Default::default();
    for table in tables {
        if !grouped.contains_key(&table.schema) {
            order.push(table.schema.clone());
        }
        grouped.entry(table.schema.clone()).or_default().push(table);
    }
    order.sort();
    let schemas: Vec<Value> = order
        .into_iter()
        .map(|name| {
            let tables = grouped.remove(&name).unwrap_or_default();
            json!({ "name": name, "tables": tables })
        })
        .collect();
    Ok(Json(json!({ "schemas": schemas })))
}

#[derive(Deserialize)]
struct ColumnsQuery {
    /// Optional: a bare table name is what the UI sends for a SQLite or MySQL table.
    #[serde(default)]
    schema: String,
    table: String,
    #[serde(default)]
    database: String,
}

async fn columns(State(app): State<App>, Path(id): Path<String>, Query(query): Query<ColumnsQuery>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    let database = database_of(&connection, &query.database);
    // an empty schema means "the one this engine uses by default", not "a database called empty string"
    let schema = default_schema(&connection, &query.schema);
    let columns = engine::columns(&connection, &database, &schema, &query.table).await?;
    Ok(Json(json!({ "columns": columns })))
}

#[derive(Deserialize)]
struct RowsBody {
    connection_id: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    schema: String,
    table: String,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default)]
    order_by: String,
    #[serde(default)]
    order_dir: String,
    #[serde(default)]
    filters: Vec<Value>,
}

async fn table_rows(State(app): State<App>, Json(body): Json<RowsBody>) -> Api<Value> {
    if body.table.is_empty() {
        return Err(bad_request("table is required"));
    }
    let connection = connectable(&app, &body.connection_id).await?;
    let database = database_of(&connection, &body.database);
    // no schema named: use the one this engine puts a bare table name in
    let schema = default_schema(&connection, &body.schema);
    let limit = body.limit.unwrap_or(100).clamp(1, engine::MAX_ROWS);
    let offset = body.offset.unwrap_or(0).max(0);
    let started = Instant::now();
    let where_sql = filters::where_clause(filters::dialect_for(&connection), &body.filters)?;
    let mut page = engine::rows(
        &connection,
        &RowQuery {
            database: &database,
            schema: &schema,
            table: &body.table,
            limit,
            offset,
            order_by: &body.order_by,
            order_dir: &body.order_dir,
            where_sql: &where_sql,
            filters: &body.filters,
        },
    )
    .await?;
    decrypt::apply(&connection, &mut page);
    timezone::apply(&connection, &mut page);
    Ok(Json(json!({
        "columns": page.columns,
        "rows": page.rows,
        "truncated": page.truncated,
        "offset": offset,
        "limit": limit,
        "duration_ms": started.elapsed().as_millis() as u64,
    })))
}



fn ai_error(error: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, format!("AI: {error}"))
}

#[derive(Deserialize)]
struct AiAskBody {
/// The shape of the database, as text: `schema.table(column type, …)`. The caller builds it; rows never
    /// leave the machine, and this handler could not send one if it wanted to.
    #[serde(default)]
    schema: String,
    question: String,
    #[serde(default)]
    dialect: String,
    #[serde(default)]
    connection_id: String,
}

// --------------------------------------------------------------------------- connections


async fn connection_save(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let object = body.as_object().cloned().unwrap_or_default();
    let mut store = app.store.snapshot();
    let saved = connections::save(&mut store, &object)?;
    app.store.reload();
    Ok(Json(json!({ "ok": true, "connection": saved })))
}

async fn connection_delete(State(app): State<App>, Path(id): Path<String>) -> Api<Value> {
    let mut store = app.store.snapshot();
    connections::delete(&mut store, &id)?;
    app.store.reload();
    Ok(Json(json!({ "ok": true })))
}

async fn tableplus_list() -> Api<Value> {
    Ok(Json(tableplus::list()?))
}

#[derive(Deserialize)]
struct TablePlusImportBody {
    #[serde(default)]
    ids: Vec<String>,
    /// Reading a TablePlus password makes macOS ask for permission once per item, so it is opt-in.
    #[serde(default)]
    passwords: bool,
}

async fn tableplus_import(State(app): State<App>, Json(body): Json<TablePlusImportBody>) -> Api<Value> {
    let mut store = app.store.snapshot();
    let answer = tableplus::import(&mut store, &body.ids, body.passwords).await?;
    app.store.reload();
    Ok(Json(answer))
}

async fn connection_test(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let object = body.as_object().cloned().unwrap_or_default();
    let id = object.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let existing = if id.is_empty() {
        None
    } else {
        Some(app.store.connection(&id).map_err(internal)?)
    };
    // Test the form on screen, not the version last saved: the draft's fields are laid over the stored ones.
    let mut connection = connections::prepare(existing.as_ref(), &object)?;
    if let Some((status, detail)) = server_mode::stored_connection_violation(&connection) {
        return Err(ApiError(status, detail));
    }
    if connection.kind == "mcp" && !connection.mcp_url.trim().is_empty() {
        match mcp::access_token(&app.store, &app.store.data_dir(), &connection.mcp_url).await {
            Ok(token) if !token.is_empty() => connection.token = Some(token),
            // A URL that changed since the draft opened must not keep the old server's token.
            Ok(_) if existing.as_ref().map(|saved| saved.mcp_url != connection.mcp_url).unwrap_or(false) => {
                connection.token = None;
            }
            Ok(_) => {}
            Err(error) => return Err(error),
        }
    }
    let tunnel_id = connection.id.clone();
    let connection = with_tunnel(&app, &tunnel_id, connection).await?;
    Ok(Json(connections::test(&connection).await?))
}

/// `POST /api/connections/{id}/password` — reveal the saved password after the window's explicit confirmation.
/// The value is returned once and never included in the connection list; the reveal is audited without it.
async fn connection_password(State(app): State<App>, Path(id): Path<String>) -> Api<Value> {
    let connection = app.store.connection(&id).map_err(internal)?;
    let password = connection.password.unwrap_or_default();
    let audit_path = app.store.data_dir().join("audit.log");
    let _ = approvals::audit(
        &audit_path,
        approvals::audit_entry(&id, "<reveal-password>", "revealed", None, ""),
    );
    Ok(Json(json!({ "password": password })))
}

async fn connection_clone(State(app): State<App>, Path(id): Path<String>) -> Api<Value> {
    let mut list = app.store.all();
    let Some(source) = list.iter().find(|connection| connection.id == id).cloned() else {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("connection '{id}' not found")));
    };
    let mut clone = source.clone();
    clone.id = state::fresh_id("c");
    clone.name = format!("{} (copy)", if source.name.is_empty() { "Connection" } else { &source.name })
        .chars()
        .take(120)
        .collect();
    list.push(clone.clone());
    let mut store = app.store.snapshot();
    store.save(list).map_err(bad_request)?;
    app.store.reload();
    Ok(Json(json!({ "connection": connections::public(&clone) })))
}

/// `POST /api/connections/export`: a portable bundle, optionally encrypted, with the passwords inside.
async fn bundle_export(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let ids = body
        .get("ids")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .filter(|id| !id.trim().is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let include = body.get("include_secrets").and_then(Value::as_bool).unwrap_or(false);
    let passphrase = body.get("passphrase").and_then(Value::as_str).unwrap_or("");
    Ok(Json(bundle::export_connections(&app.store, &ids, include, passphrase)?))
}

async fn bundle_import(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let bundle = body.get("bundle").and_then(Value::as_str).unwrap_or("");
    let passphrase = body.get("passphrase").and_then(Value::as_str).unwrap_or("");
    let preview = body.get("preview").and_then(Value::as_bool).unwrap_or(false);
    let mut store = app.store.snapshot();
    let answer = bundle::import_connections(&mut store, bundle, passphrase, preview)?;
    app.store.reload();
    Ok(Json(answer))
}

/// `POST /api/backup/export`: every connection, plus views and saved queries.
async fn backup_export(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let include = body.get("include_secrets").and_then(Value::as_bool).unwrap_or(false);
    let passphrase = body.get("passphrase").and_then(Value::as_str).unwrap_or("");
    Ok(Json(bundle::export_backup(&app.store, include, passphrase)?))
}

async fn backup_import(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let bundle = body.get("bundle").and_then(Value::as_str).unwrap_or("");
    let passphrase = body.get("passphrase").and_then(Value::as_str).unwrap_or("");
    let preview = body.get("preview").and_then(Value::as_bool).unwrap_or(false);
    let mut store = app.store.snapshot();
    let answer = bundle::import_backup(&mut store, bundle, passphrase, preview)?;
    app.store.reload();
    Ok(Json(answer))
}

async fn ssh_config_hosts() -> Api<Value> {
    let hosts = ssh_config::read_config();
    Ok(Json(json!({ "hosts": hosts })))
}

async fn connection_databases_draft(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let mut object = body.as_object().cloned().unwrap_or_default();
    let id = object.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let existing = if id.is_empty() {
        None
    } else {
        Some(app.store.connection(&id).map_err(internal)?)
    };
    // A draft that has not named a database cannot be listed without one, so the probe connects to the
    // maintenance database the family provides. Saving still requires a name; this only reads the list.
    let family = object
        .get("kind")
        .and_then(Value::as_str)
        .map(engine::family)
        .unwrap_or("postgres");
    // Engines with no list to give answer with an empty one instead of a validation error.
    if !matches!(family, "postgres" | "mysql" | "mssql" | "clickhouse") {
        return Ok(Json(json!({ "databases": [] })));
    }
    let named = object.get("dbname").and_then(Value::as_str).map(|name| !name.trim().is_empty()).unwrap_or(false);
    if !named {
        let maintenance = match family {
            "postgres" => "postgres",
            "clickhouse" => "default",
            "mssql" => "master",
            // SHOW DATABASES needs no schema, but the connection still has to name one: `mysql` always exists.
            "mysql" => "mysql",
            _ => "",
        };
        if !maintenance.is_empty() {
            object.insert("dbname".to_string(), Value::String(maintenance.to_string()));
        }
    }
    let connection = connections::prepare(existing.as_ref(), &object)?;
    if let Some((status, detail)) = server_mode::stored_connection_violation(&connection) {
        return Err(ApiError(status, detail));
    }
    let databases = connections::databases(&connection).await?;
    Ok(Json(json!({ "databases": databases })))
}

async fn connection_databases(State(app): State<App>, Path(id): Path<String>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    let databases = connections::databases(&connection).await?;
    Ok(Json(json!({ "databases": databases })))
}

// --------------------------------------------------------------------------- changing a table's shape

async fn table_alter(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let connection_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("");
    let database = body.get("database").and_then(Value::as_str).unwrap_or("");
    let connection = connectable(&app, connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!("{} is read-only: nothing was changed", connection.name)));
    }
    let (sql, asynchronous) = ddl::alter(&connection, &body)?;
    if body.get("preview").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(Json(json!({ "ok": true, "preview": true, "sql": format!("{sql};"), "asynchronous": asynchronous })));
    }
    mutation_run(&app, &connection, database, &body, &sql, "alter").await
}

async fn table_drop(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let connection_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("");
    let database = body.get("database").and_then(Value::as_str).unwrap_or("");
    let connection = connectable(&app, connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!("{} is read-only: nothing was dropped", connection.name)));
    }
    let sql = ddl::drop_table(&connection, &body)?;
    mutation_run(&app, &connection, database, &body, &sql, "drop_table").await
}

async fn table_index(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let connection_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("");
    let database = body.get("database").and_then(Value::as_str).unwrap_or("");
    let connection = connectable(&app, connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!("{} is read-only: nothing was changed", connection.name)));
    }
    let sql = ddl::index(&connection, &body)?;
    mutation_run(&app, &connection, database, &body, &sql, "index").await
}

/// The grid's statement, spelled out — the same SQL the rows query would run.
async fn table_sql(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let connection_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("");
    let connection = connectable(&app, connection_id).await?;
    let sql = ddl::query_preview(&connection, &body)?;
    Ok(Json(json!({ "sql": sql })))
}

// --------------------------------------------------------------------------- autocomplete and table export

/// The context autocomplete is allowed to send: dialect, database, table names, and the columns of the tables the
/// statement already mentions. Never a row, never a key.
async fn complete_context(connection: &Connection, database: &str, sql: &str) -> String {
    let dialect = engine::family(&connection.kind);
    let db = if database.is_empty() { connection.dbname.clone() } else { database.to_string() };
    let mut lines = vec![format!("Dialect: {dialect}"), format!("Database: {db}")];
    let tree = engine::tree(connection, &db).await.unwrap_or_default();
    let names = tree
        .iter()
        .map(|node| format!("{}.{}", node.schema, node.name))
        .take(80)
        .collect::<Vec<_>>();
    if !names.is_empty() {
        lines.push(format!("Tables: {}", names.join(", ")));
    }
    // which tables the person is already writing about, so the columns sent are the relevant ones
    let lower = sql.to_lowercase();
    let mut referenced: Vec<String> = Vec::new();
    for keyword in ["from ", "join ", "update ", "into "] {
        let mut from = 0;
        while let Some(index) = lower[from..].find(keyword) {
            let start = from + index + keyword.len();
            let token = lower[start..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|character: char| !(character.is_alphanumeric() || character == '_' || character == '.'))
                .to_string();
            if !token.is_empty() && !referenced.contains(&token) {
                referenced.push(token);
            }
            from = start;
        }
    }
    for reference in referenced.iter().take(4) {
        // a bare name still has a schema: it is the one the tree says the table lives in
        let mut schema = String::new();
        let table = match reference.split_once('.') {
            Some((schema_of, table)) => {
                schema = schema_of.to_string();
                table.to_string()
            }
            None => reference.clone(),
        };
        if schema.is_empty() {
            if let Some(found) = tree.iter().find(|node| node.name == table) {
                schema = found.schema.clone();
            }
        }
        if table.is_empty() {
            continue;
        }
        let columns = engine::columns(connection, &db, &schema, &table).await.unwrap_or_default();
        if columns.is_empty() {
            continue;
        }
        let listed = columns
            .iter()
            .map(|column| format!("{} {}", column.name, column.kind).trim().to_string())
            .take(40)
            .collect::<Vec<_>>()
            .join(", ");
        let label = if schema.is_empty() { table } else { format!("{schema}.{table}") };
        lines.push(format!("Columns {label}: {listed}"));
    }
    lines
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Trim the model's answer to the one line that belongs at the caret.
pub fn clean_completion(text: &str) -> String {
    let mut value = text.trim().to_string();
    if value.is_empty() {
        return String::new();
    }
    if value.starts_with("```") {
        value = value.trim_start_matches("```").to_string();
        if let Some(space) = value.find('\n') {
            value = value[space + 1..].to_string();
        }
        value = value.trim_end_matches("```").trim().to_string();
    }
    let value = value.trim_matches('`').trim();
    value
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(200)
        .collect()
}

async fn ai_complete(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let settings = ai::load(&app.store.data_dir());
    if !settings.ai_complete {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "AI autocomplete is off. Enable it in Settings > AI provider.".to_string(),
        ));
    }
    let connection_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("");
    if connection_id.is_empty() {
        return Err(bad_request("connection_id is required"));
    }
    let sql = body.get("sql").and_then(Value::as_str).unwrap_or("");
    if sql.trim().is_empty() {
        return Ok(Json(json!({ "suggestion": "" })));
    }
    let connection = connectable(&app, connection_id).await?;
    let database = database_of(&connection, body.get("database").and_then(Value::as_str).unwrap_or(""));
    let context = complete_context(&connection, &database, sql).await;
    let caret = body
        .get("caret")
        .and_then(Value::as_u64)
        .map(|position| position as usize)
        .unwrap_or(sql.len())
        .min(sql.len());
    let before = &sql[..caret];
    let after = &sql[caret..];
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let current_line = &before[line_start..];
    let system = "You complete SQL for a database browser. Output ONLY the text that should be inserted at the \
caret: one short line, no markdown fences, no quotes around it, no explanation. Use only the tables and columns \
in the schema context; never invent identifiers. If nothing useful fits, output an empty string.";
    let user = format!(
        "{context}\n\nSQL (the marker CARET shows where the cursor is):\n{before}CARET{after}\n\nText on the current line before CARET: {current_line}\nReturn only the continuation."
    );
    let token = ai::key(&app.store, &settings)?;
    let answer = ai::chat(&settings, &token, &[json!({"role": "system", "content": system}), json!({"role": "user", "content": user})], std::time::Duration::from_secs(25)).await?;
    Ok(Json(json!({ "suggestion": clean_completion(&answer) })))
}

/// The grid's export: the same rows the window shows, as CSV, JSON or INSERT statements.
async fn table_export(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let connection_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("");
    let connection = connectable(&app, connection_id).await?;
    let database = database_of(&connection, body.get("database").and_then(Value::as_str).unwrap_or(""));
    let schema = default_schema(&connection, body.get("schema").and_then(Value::as_str).unwrap_or(""));
    let table = body.get("table").and_then(Value::as_str).unwrap_or("").to_string();
    if table.is_empty() {
        return Err(bad_request("schema and table are required"));
    }
    let format = transfer::Format::parse(body.get("format").and_then(Value::as_str).unwrap_or("csv"))
        .ok_or_else(|| bad_request("format must be csv, json or sql"))?;
    let limit = body.get("limit").and_then(Value::as_i64).unwrap_or(50_000).clamp(1, 200_000);
    let order_by = body.get("order_by").and_then(Value::as_str).unwrap_or("");
    let order_dir = body.get("order_dir").and_then(Value::as_str).unwrap_or("");
    let filters_value = body
        .get("filters")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let where_sql = filters::where_clause(filters::dialect_for(&connection), &filters_value)?;
    let mut page = engine::rows(
        &connection,
        &RowQuery {
            database: &database,
            schema: &schema,
            table: &table,
            limit: limit + 1,
            offset: 0,
            order_by,
            order_dir,
            where_sql: &where_sql,
            filters: &filters_value,
        },
    )
    .await?;
    decrypt::apply(&connection, &mut page);
    timezone::apply(&connection, &mut page);
    let truncated = page.rows.len() as i64 > limit;
    let rows: Vec<Vec<Value>> = page.rows.into_iter().take(limit as usize).collect();
    let names: Vec<String> = page.columns.iter().map(|column| column.name.clone()).collect();
    let content = match format {
        transfer::Format::Csv => transfer::to_csv(&names, &rows),
        transfer::Format::Json => transfer::to_json(&names, &rows),
        transfer::Format::Sql => transfer::to_sql(&qualified(&schema, &table), &names, &rows, 250),
    };
    Ok(Json(json!({
        "content": content,
        "filename": format!("{schema}.{table}.{}", format.extension()),
        "mime": format.content_type(),
        "rows": rows.len(),
        "truncated": truncated,
    })))
}

#[derive(Deserialize)]
struct TableCsvQuery {
    #[serde(default)]
    schema: String,
    #[serde(default)]
    table: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /connections/{id}/table/csv` — the older download route, kept for clients that predate
/// `POST /table/export`. Same JSON shape as Python: the CSV text, a filename, a row count and the truncation flag.
async fn table_csv(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<TableCsvQuery>,
) -> Api<Value> {
    let schema = query.schema.trim().to_string();
    let table = query.table.trim().to_string();
    if schema.is_empty() || table.is_empty() {
        return Err(bad_request("schema and table are required"));
    }
    let connection = connectable(&app, &id).await?;
    let database = database_of(&connection, &query.database);
    let cap = query.limit.unwrap_or(50_000).clamp(1, 200_000);
    let mut page = engine::rows(
        &connection,
        &RowQuery {
            database: &database,
            schema: &schema,
            table: &table,
            limit: cap + 1,
            offset: 0,
            order_by: "",
            order_dir: "ASC",
            where_sql: "",
            filters: &[],
        },
    )
    .await?;
    timezone::apply(&connection, &mut page);
    let truncated = page.rows.len() as i64 > cap;
    let rows: Vec<Vec<Value>> = page.rows.into_iter().take(cap as usize).collect();
    let names: Vec<String> = page.columns.iter().map(|column| column.name.clone()).collect();
    Ok(Json(json!({
        "csv": transfer::to_csv(&names, &rows),
        "filename": format!("{schema}.{table}.csv"),
        "rows": rows.len(),
        "truncated": truncated,
    })))
}

// --------------------------------------------------------------------------- the AI agent

async fn ai_agent(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    Ok(Json(agent::run(&app.store, &app.store.data_dir(), &body, 6).await?))
}

async fn ai_setup(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    Ok(Json(ai::setup(&app.store, &app.store.data_dir(), &body).await?))
}

async fn ai_catalog(State(app): State<App>) -> Api<Value> {
    let catalog = agent::scope(&app.store, None)
        .iter()
        .map(agent::catalog_entry)
        .collect::<Vec<_>>();
    Ok(Json(json!({ "connections": catalog })))
}

// --------------------------------------------------------------------------- MCP servers

async fn mcp_inspect(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let url = body.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if url.is_empty() {
        return Err(bad_request("the MCP server URL is required"));
    }
    let token = mcp::access_token(&app.store, &app.store.data_dir(), &url).await?;
    let tools = mcp::tools(&url, &token).await?;
    if tools.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            "MCP server returned no tools".to_string(),
        ));
    }
    Ok(Json(mcp::inspect(&tools)))
}

async fn mcp_authorize(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let url = body.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if url.is_empty() {
        return Err(bad_request("the MCP server URL is required"));
    }
    Ok(Json(mcp::authorize(&app.store, &app.store.data_dir(), &url).await?))
}

async fn mcp_status(State(app): State<App>, Query(query): Query<TableQuery>) -> Api<Value> {
    let url = if query.url.trim().is_empty() { query.key.trim() } else { query.url.trim() };
    // Try the refresh before reporting. When it cannot produce a token, authorized must stop being green:
    // a saved token is not a working server, and the drawer should show the firewall error and Ray ID.
    let mut answer = mcp::status(&app.store.data_dir(), url);
    if !url.is_empty() {
        if let Err(error) = mcp::access_token(&app.store, &app.store.data_dir(), url).await {
            if let Some(object) = answer.as_object_mut() {
                object.insert("authorized".into(), json!(false));
                object.insert("error".into(), json!(error.1));
            }
        }
    }
    Ok(Json(answer))
}

async fn mcp_logout(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let url = body.get("url").and_then(Value::as_str).unwrap_or("").trim();
    if !url.is_empty() {
        mcp::logout(&app.store.data_dir(), url)?;
    }
    Ok(Json(json!({ "ok": true })))
}

// --------------------------------------------------------------------------- read-only panels

async fn connection_functions(State(app): State<App>, Path(id): Path<String>, Query(query): Query<TableQuery>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    let database = database_of(&connection, &query.database);
    Ok(Json(panels::functions(&connection, &database).await?))
}

async fn connection_activity(State(app): State<App>, Path(id): Path<String>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    Ok(Json(panels::activity(&connection).await?))
}

#[derive(Deserialize)]
struct TableQuery {
    #[serde(default)]
    schema: String,
    /// The MCP status route is called with `?url=` by the window and `?key=` by older callers; both are accepted
    /// so a rename can never leave the drawer saying "Not authorized yet" after a successful authorization.
    #[serde(default)]
    url: String,
    #[serde(default)]
    table: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    key: String,
}

async fn connection_ddl(State(app): State<App>, Path(id): Path<String>, Query(query): Query<TableQuery>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    Ok(Json(panels::ddl(&connection, &query.schema, &query.table).await?))
}

/// A file handed to the system browser, alive for five minutes.
///
/// The Android WebView has no download manager: `<a download>` on a blob URL does nothing there, so "Export CSV"
/// answered with silence. On a phone the page posts the text here and points Chrome — which does download — at the
/// loopback URL. One token per file, loopback only, ten minutes.
struct Handoff {
    filename: String,
    mime: String,
    text: String,
    at: Instant,
}

fn handoffs() -> &'static std::sync::Mutex<std::collections::HashMap<String, Handoff>> {
    static FILES: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Handoff>>> =
        std::sync::OnceLock::new();
    FILES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

async fn export_handoff_post(Json(body): Json<Value>) -> Api<Value> {
    let text = body.get("text").and_then(Value::as_str).unwrap_or("").to_string();
    if text.is_empty() {
        return Err(bad_request("nothing to export"));
    }
    if text.len() > 64 * 1024 * 1024 {
        return Err(bad_request("the export is too large to hand over"));
    }
    let filename = body
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or("export.csv")
        .to_string();
    let mime = body
        .get("mime")
        .and_then(Value::as_str)
        .unwrap_or("text/csv;charset=utf-8")
        .to_string();
    let mut raw = [0u8; 18];
    let _ = getrandom::fill(&mut raw);
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    if let Ok(mut files) = handoffs().lock() {
        files.retain(|_, file| file.at.elapsed().as_secs() < 600);
        files.insert(
            token.clone(),
            Handoff { filename, mime, text, at: Instant::now() },
        );
    }
    Ok(Json(json!({ "path": format!("/api/export/handoff/{token}") })))
}

async fn export_handoff_get(Path(token): Path<String>) -> Response {
    let file = handoffs().lock().ok().and_then(|files| {
        files.get(&token).and_then(|file| {
            (file.at.elapsed().as_secs() < 600).then(|| Handoff {
                filename: file.filename.clone(),
                mime: file.mime.clone(),
                text: file.text.clone(),
                at: file.at,
            })
        })
    });
    let Some(file) = file else {
        return (StatusCode::NOT_FOUND, "no such export (or it has expired)").into_response();
    };
    let safe: String = file
        .filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    (
        [
            (header::CONTENT_TYPE, file.mime),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{safe}\"")),
        ],
        file.text,
    )
        .into_response()
}

async fn connection_indexes(State(app): State<App>, Path(id): Path<String>, Query(query): Query<TableQuery>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    Ok(Json(panels::indexes(&connection, &query.schema, &query.table).await?))
}

async fn connection_db_hints(State(app): State<App>, Path(id): Path<String>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    Ok(Json(panels::database_hints(&connection).await?))
}

async fn connection_wp_info(State(app): State<App>, Path(id): Path<String>, Query(query): Query<TableQuery>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    Ok(Json(panels::wp_info(&connection, &query.database).await?))
}

async fn connection_redis_value(State(app): State<App>, Path(id): Path<String>, Query(query): Query<TableQuery>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    Ok(Json(panels::redis_value(&connection, &query.key).await?))
}

#[derive(Deserialize)]
struct RedisCommandBody {
    connection_id: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    limit: Option<i64>,
    /// The window's console runs reads through here; a write must come back with this false and go through the
    /// approval path, exactly as the Python route did.
    #[serde(default)]
    readonly: bool,
    #[serde(default)]
    preview: bool,
    #[serde(default)]
    approval_id: String,
    #[serde(default)]
    approval: Option<String>,
}

/// `POST /redis/command` — the older Redis console route, kept beside `POST /query`.
async fn redis_command(State(app): State<App>, Json(body): Json<RedisCommandBody>) -> Api<Value> {
    let mut connection = connectable(&app, &body.connection_id).await?;
    let command = body.command.trim().to_string();
    if command.is_empty() {
        return Err(bad_request(if body.readonly {
            "enter a Redis command, e.g. GET user:1"
        } else {
            "command is required"
        }));
    }
    if engine::family(&connection.kind) != "redis" {
        return Err(bad_request("this route runs Redis commands; pick a Redis connection"));
    }
    connection.redis_db = nosql::redis_kind::db_index(connection.redis_db, &body.database);
    let (name, preview) = nosql::redis_kind::preview(&command)?;
    let started = Instant::now();

    if body.readonly {
        if !nosql::redis_kind::READ_COMMANDS.contains(&name.as_str()) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                format!("read-only connection: {name} is not a read command"),
            ));
        }
        let mut read = connection.clone();
        read.readonly = true;
        let cap = body.limit.unwrap_or(500).clamp(1, engine::MAX_ROWS);
        let page = engine::run(&read, &read.dbname, &preview, cap).await?;
        return Ok(Json(json!({
            "columns": page.columns,
            "rows": page.rows,
            "truncated": page.truncated,
            "command": name,
            "readonly": true,
            "duration_ms": started.elapsed().as_millis() as u64,
        })));
    }

    if connection.readonly {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "this connection is read-only; turn off read-only in its settings".to_string(),
        ));
    }
    if body.preview {
        return Ok(Json(json!({ "ok": true, "preview": true, "sql": preview })));
    }
    let approval = if body.approval_id.trim().is_empty() {
        body.approval.clone().unwrap_or_default()
    } else {
        body.approval_id.clone()
    };
    let data_dir = app.store.data_dir();
    mutate::require_approval(&connection, &json!({ "approval_id": approval }), &preview, &data_dir)?;
    let audit_path = data_dir.join("audit.log");
    let page = match engine::run(&connection, &connection.dbname, &preview, 200).await {
        Ok(page) => page,
        Err(error) => {
            let _ = approvals::audit(
                &audit_path,
                approvals::audit_entry(&connection.id, &preview, "redis-failed", None, &error.1),
            );
            return Err(error);
        }
    };
    let rows: Vec<Vec<Value>> = page.rows.into_iter().take(200).collect();
    let _ = approvals::audit(
        &audit_path,
        approvals::audit_entry(&connection.id, &preview, "redis", Some(rows.len()), ""),
    );
    Ok(Json(json!({
        "ok": true,
        "sql": preview,
        "result": rows,
        "columns": page.columns,
    })))
}

/// The audit trail the window shows: what was written, when, and whether it failed.
async fn audit_trail(State(app): State<App>, Query(query): Query<HistoryQuery>) -> Api<Value> {
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let lines = approvals::audit_tail(&app.store.data_dir().join("audit.log"), limit);
    Ok(Json(json!({ "entries": lines })))
}

// --------------------------------------------------------------------------- writes, with a preview and an approval

fn mutation_body(body: &Value) -> (String, String, String, serde_json::Map<String, Value>, serde_json::Map<String, Value>) {
    let connection_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("").to_string();
    let database = body.get("database").and_then(Value::as_str).unwrap_or("").to_string();
    let schema = body.get("schema").and_then(Value::as_str).unwrap_or("").to_string();
    let object = |key: &str| body.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
    (connection_id, database, schema, object("pk"), object("changes"))
}

async fn rows_insert(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let (connection_id, database, schema, _, _) = mutation_body(&body);
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    let values = body.get("values").and_then(Value::as_object).cloned().unwrap_or_default();
    let connection = connectable(&app, &connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!("{} is read-only: nothing was written", connection.name)));
    }
    let sql = mutate::build_insert(&connection, &schema, table, &values)?;
    mutation_run(&app, &connection, &database, &body, &sql, "insert").await
}

async fn rows_update(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let (connection_id, database, schema, pk, changes) = mutation_body(&body);
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    let connection = connectable(&app, &connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!("{} is read-only: nothing was written", connection.name)));
    }
    let sql = mutate::build_update(&connection, &schema, table, &pk, &changes)?;
    mutation_run(&app, &connection, &database, &body, &sql, "update").await
}

async fn rows_delete(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let (connection_id, database, schema, pk, _) = mutation_body(&body);
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    let connection = connectable(&app, &connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!("{} is read-only: nothing was written", connection.name)));
    }
    let sql = mutate::build_delete(&connection, &schema, table, &pk)?;
    mutation_run(&app, &connection, &database, &body, &sql, "delete").await
}

/// The exact statement, without running it — or the run itself, once the approval checks out.
async fn mutation_run(
    app: &App,
    connection: &Connection,
    database: &str,
    body: &Value,
    sql: &str,
    action: &str,
) -> Api<Value> {
    if body.get("preview").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(Json(mutate::preview(sql)));
    }
    mutate::require_approval(connection, body, sql, &app.store.data_dir())?;
    mutate::run_statement(connection, database, sql, action, &app.store.data_dir()).await?;
    Ok(Json(json!({ "ok": true, "sql": format!("{sql};") })))
}


async fn rows_delete_bulk(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let (connection_id, database, schema, _, _) = mutation_body(&body);
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    let pks = body.get("pks").and_then(Value::as_array).cloned().unwrap_or_default();
    if pks.is_empty() {
        return Err(bad_request("pks is required"));
    }
    if pks.len() > 500 {
        return Err(bad_request("too many rows selected (500 max per bulk delete)"));
    }
    let connection = connectable(&app, &connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!("{} is read-only: nothing was written", connection.name)));
    }
    // one statement with several keys; every key has to be complete, or one row would be missed silently
    let mut clauses = Vec::new();
    for pk in &pks {
        let object = pk.as_object().cloned().unwrap_or_default();
        let sql = mutate::build_delete(&connection, &schema, table, &object)?;
        clauses.push(sql.split(" WHERE ").nth(1).unwrap_or_default().to_string());
    }
    let sql = format!(
        "DELETE FROM {} WHERE ({})",
        mutate::target_for(&connection, &schema, table),
        clauses.join(") OR (")
    );
    mutation_run(&app, &connection, &database, &body, &sql, "delete_bulk").await
}

async fn rows_import(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let (connection_id, database, schema, _, _) = mutation_body(&body);
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    let columns: Vec<String> = body
        .get("columns")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let rows: Vec<Vec<Value>> = body
        .get("rows")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|row| row.as_array().cloned())
                .collect()
        })
        .unwrap_or_default();
    if columns.is_empty() || rows.is_empty() {
        return Err(bad_request("columns and rows are required"));
    }
    if rows.iter().any(|row| row.len() != columns.len()) {
        return Err(bad_request("every row must have the same number of columns"));
    }
    if rows.len() > 5000 {
        return Err(bad_request("too many rows (5000 max per import)"));
    }
    let connection = connectable(&app, &connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!("{} is read-only: nothing was written", connection.name)));
    }
    let statements = mutate::build_insert_many(&connection, &schema, table, &columns, &rows)?;
    if body.get("preview").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(Json(json!({
            "ok": true,
            "preview": true,
            "sql": format!("{};", statements[0]),
            "statements": statements.len(),
            "rows": rows.len(),
        })));
    }
    let joined = statements.join(";\n");
    mutate::require_approval(&connection, &body, &statements[0], &app.store.data_dir())?;
    for statement in &statements {
        mutate::run_statement(&connection, &database, statement, "import", &app.store.data_dir()).await?;
    }
    let _ = joined;
    Ok(Json(json!({ "ok": true, "rows": rows.len(), "statements": statements.len() })))
}

/// Mongo has no SQL: a document change is its own shape, and an empty filter is refused.
#[derive(Deserialize)]
struct MongoDocBody {
    connection_id: String,
    #[serde(default)]
    database: String,
    collection: String,
    #[serde(default)]
    filter: Value,
    #[serde(default)]
    changes: Value,
    #[serde(default)]
    document: Value,
    #[serde(default)]
    preview: bool,
    #[serde(default)]
    rows: Vec<Value>,
}

async fn mongo_docs(State(app): State<App>, Path(action): Path<String>, Json(body): Json<MongoDocBody>) -> Api<Value> {
    let filter = body.filter.as_object().cloned().unwrap_or_default();
    let changes = body.changes.as_object().cloned().unwrap_or_default();
    let preview_sql = json!({
        "collection": body.collection,
        "action": action,
        "filter": Value::Object(filter.clone()),
        "changes": Value::Object(changes.clone()),
        "document": body.document,
    })
    .to_string();
    if body.preview {
        return Ok(Json(json!({ "ok": true, "preview": true, "sql": preview_sql })));
    }
    if action != "insert" {
        mutate::mongo_filter(&filter)?;
    }
    let connection = connectable(&app, &body.connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!("{} is read-only: nothing was written", connection.name)));
    }
    mutate::require_approval(&connection, &json!({}), &preview_sql, &app.store.data_dir())?;
    let database = if body.database.is_empty() { connection.dbname.clone() } else { body.database.clone() };
    let affected = nosql::mongo::change(
        &connection.host,
        connection.port,
        &connection.user,
        connection.password.clone().unwrap_or_default().as_str(),
        &database,
        &body.collection,
        &action,
        &filter,
        &changes,
        &body.document,
        &body.rows,
        20,
    )
    .await?;
    let _ = approvals::audit(
        &app.store.data_dir().join("audit.log"),
        approvals::audit_entry(&connection.id, &preview_sql, &action, Some(affected as usize), ""),
    );
    Ok(Json(json!({ "ok": true, "modified": affected })))
}

async fn approvals_queue(State(app): State<App>, Query(query): Query<HistoryQuery>) -> Api<Value> {
    let entries = approvals::queue_list(&app.store.data_dir(), query.limit.unwrap_or(50));
    Ok(Json(json!({ "approvals": entries })))
}

async fn approval_request(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let connection_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("");
    let connection = connectable(&app, connection_id).await?;
    let sql = body.get("sql").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if sql.is_empty() {
        return Err(bad_request("sql is required"));
    }
    let action = body.get("action").and_then(Value::as_str).unwrap_or("write");
    let entry = approvals::queue_request(&app.store.data_dir(), &connection, &body, &sql, action)
        .map_err(bad_request)?;
    Ok(Json(json!({ "approval": entry })))
}

async fn approval_decision(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Api<Value> {
    let decision = body.get("decision").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    let entry = approvals::queue_decide(&app.store.data_dir(), &id, &decision).map_err(bad_request)?;
    Ok(Json(json!({ "approval": entry })))
}

/// Cancelling a running statement: the engines that support it already take a token; this answers honestly
/// rather than pretending every engine can be interrupted.
async fn cancel_query(Path(_token): Path<String>) -> Api<Value> {
    Ok(Json(json!({ "cancelled": false, "detail": "this backend has no statement to cancel" })))
}

// --------------------------------------------------------------------------- the app's own memory

async fn get_prefs(State(app): State<App>) -> Api<Value> {
    let prefs = state::prefs(&app.store.data_dir());
    Ok(Json(json!({
        "notifications": prefs.notifications,
        "appearance": prefs.appearance,
        "query_timeout": prefs.query_timeout,
    })))
}

async fn set_prefs(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let map = body.as_object().cloned().unwrap_or_default();
    let prefs = state::save_prefs(&app.store.data_dir(), &map)?;
    Ok(Json(json!({
        "notifications": prefs.notifications,
        "appearance": prefs.appearance,
        "query_timeout": prefs.query_timeout,
    })))
}

async fn get_ui_state(State(app): State<App>) -> Api<Value> {
    let value = state::read("ui-state.json", &app.store.data_dir());
    Ok(Json(if value.is_object() { value } else { json!({}) }))
}

async fn set_ui_state(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let map = body.as_object().cloned().unwrap_or_default();
    Ok(Json(state::merge_ui_state(&app.store.data_dir(), &map)?))
}

async fn list_drafts(State(app): State<App>) -> Api<Value> {
    Ok(Json(json!({ "drafts": state::drafts(&app.store.data_dir()) })))
}

async fn decide_draft(State(app): State<App>, Path((id, action)): Path<(String, String)>) -> Api<Value> {
    let draft = state::decide_draft(&app.store.data_dir(), &id, &action)?;
    Ok(Json(json!({ "draft": draft })))
}

async fn list_views(State(app): State<App>) -> Api<Value> {
    Ok(Json(json!({ "views": state::views(&app.store.data_dir()) })))
}

async fn save_view(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let map = body.as_object().cloned().unwrap_or_default();
    Ok(Json(json!({ "view": state::save_view(&app.store.data_dir(), &map)? })))
}

async fn delete_view(State(app): State<App>, Path(id): Path<String>) -> Api<Value> {
    state::delete_view(&app.store.data_dir(), &id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn query_history(State(app): State<App>, Query(query): Query<HistoryQuery>) -> Api<Value> {
    let items = state::history(&app.store.data_dir(), query.limit.unwrap_or(100).min(500));
    Ok(Json(json!({ "history": items })))
}

async fn clear_history(State(app): State<App>) -> Api<Value> {
    state::clear_history(&app.store.data_dir())?;
    Ok(Json(json!({ "ok": true })))
}

async fn saved_queries(State(app): State<App>) -> Api<Value> {
    Ok(Json(json!({ "saved": state::saved(&app.store.data_dir()) })))
}

async fn save_query(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let map = body.as_object().cloned().unwrap_or_default();
    Ok(Json(json!({ "saved": state::save_query(&app.store.data_dir(), &map)? })))
}

async fn delete_query(State(app): State<App>, Path(id): Path<String>) -> Api<Value> {
    state::delete_saved(&app.store.data_dir(), &id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn ai_config(State(app): State<App>) -> Api<Value> {
    let settings = ai::load(&app.store.data_dir());
    Ok(Json(json!({
        "base_url": settings.base_url,
        "model": settings.model,
        "configured": !settings.api_key_enc.is_empty(),
        "ai_complete": settings.ai_complete,
    })))
}

#[derive(Deserialize)]
struct AiConfigBody {
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    ai_complete: Option<bool>,
}

async fn ai_config_save(State(app): State<App>, Json(body): Json<AiConfigBody>) -> Api<Value> {
    let data_dir = app.store.data_dir();
    let mut settings = ai::load(&data_dir);
    if let Some(base) = body.base_url.filter(|value| !value.trim().is_empty()) {
        settings.base_url = base.trim().to_string();
    }
    if let Some(model) = body.model.filter(|value| !value.trim().is_empty()) {
        settings.model = model.trim().to_string();
    }
    if let Some(flag) = body.ai_complete {
        settings.ai_complete = flag;
    }
    if let Some(key) = body.api_key.filter(|value| !value.is_empty()) {
        settings.api_key_enc = app.store.seal(&key).map_err(internal)?;
    }
    ai::save(&data_dir, &settings)?;
    Ok(Json(json!({
        "ok": true,
        "configured": !settings.api_key_enc.is_empty(),
        "base_url": settings.base_url,
        "model": settings.model,
        "ai_complete": settings.ai_complete,
    })))
}

#[derive(Deserialize)]
struct AiModelsBody {
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
}

async fn ai_models(State(app): State<App>, Json(body): Json<AiModelsBody>) -> Api<Value> {
    let data_dir = app.store.data_dir();
    let settings = ai::load(&data_dir);
    let base = body
        .base_url
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| settings.base_url.clone())
        .trim()
        .trim_end_matches('/')
        .to_string();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(bad_request("the base URL must start with http:// or https://"));
    }
    let token = match body.api_key.filter(|value| !value.trim().is_empty()) {
        Some(key) => key,
        None => ai::key(&app.store, &settings)?,
    };
    if token.trim().is_empty() {
        return Err(bad_request("add an API key first, then detect models"));
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(25))
        .build()
        .map_err(|error| ai_error(error))?;
    let response = client
        .get(format!("{base}/models"))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|error| ai_error(error))?;
    let status = response.status();
    let text = response.text().await.map_err(|error| ai_error(error))?;
    if !status.is_success() {
        let first = text.lines().next().unwrap_or("").chars().take(300).collect::<String>();
        return Err(bad_request(format!("the provider answered {status}: {first}")));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| bad_request("the provider answered something that is not JSON"))?;
    let mut models: Vec<String> = Vec::new();
    if let Some(items) = value.get("data").or_else(|| value.get("models")).and_then(Value::as_array) {
        for item in items {
            let name = item
                .get("id")
                .or_else(|| item.get("name"))
                .or_else(|| item.get("model"))
                .and_then(Value::as_str);
            if let Some(name) = name {
                models.push(name.to_string());
            }
        }
    }
    models.sort();
    models.dedup();
    Ok(Json(json!({ "models": models, "count": models.len() })))
}

async fn ai_ask(State(app): State<App>, Json(body): Json<AiAskBody>) -> Api<Value> {
    if body.question.trim().is_empty() {
        return Err(bad_request("a question is required"));
    }
    let settings = ai::load(&app.store.data_dir());
    let token = ai::key(&app.store, &settings)?;
    let dialect = if body.dialect.trim().is_empty() {
        if body.connection_id.is_empty() {
            "sql".to_string()
        } else {
            app.store
                .connection(&body.connection_id)
                .map(|connection| connection.kind)
                .unwrap_or_else(|_| "sql".to_string())
        }
    } else {
        body.dialect.clone()
    };
    let (system, user) = ai::prompt(&body.question, &body.schema, &dialect);
    let started = Instant::now();
    let completion = ai::complete(
        &settings,
        &token,
        &system,
        &user,
        std::time::Duration::from_secs(90),
    )
    .await?;
    let (sql, explanation) = ai::sql_from_answer(&completion.text);
    Ok(Json(json!({
        "sql": sql,
        "explanation": explanation,
        "model": completion.model,
        "usage": completion.usage,
        "duration_ms": started.elapsed().as_millis() as u64,
    })))
}



/// `POST /ai/ask` — the pre-`/ai/sql` planner, which also runs the statement it proposed. Kept for older
/// clients; `/ai/sql` is the planner-only route the window uses.
async fn ai_ask_legacy(State(app): State<App>, Json(body): Json<Value>) -> Api<Value> {
    let question = body
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(2000)
        .collect::<String>();
    if question.is_empty() {
        return Err(bad_request("question is required"));
    }
    let connection_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("");
    let connection = connectable(&app, connection_id).await?;
    if matches!(connection.kind.as_str(), "mcp" | "http") {
        return Err(bad_request(
            "AI queries work on PostgreSQL, MySQL/MariaDB, ClickHouse and SQLite connections",
        ));
    }
    let database = database_of(&connection, body.get("database").and_then(Value::as_str).unwrap_or(""));
    let schema = body.get("schema").and_then(Value::as_str).unwrap_or("");
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");

    // The context is built here, from the connection: the model sees table and column names, never rows.
    let lowered = question.to_ascii_lowercase();
    let mut focus: Vec<String> = Vec::new();
    if !table.is_empty() {
        focus.push(if schema.is_empty() { table.to_string() } else { format!("{schema}.{table}") });
    }
    if let Ok(tree) = engine::tree(&connection, &database).await {
        for node in tree {
            if focus.len() >= 3 {
                break;
            }
            let name = node.name.to_ascii_lowercase();
            let stem = name.strip_suffix('s').unwrap_or(&name);
            if lowered.contains(&name) || lowered.split(|c: char| !c.is_ascii_alphanumeric()).any(|token| token == stem) {
                let wanted = format!("{}.{}", node.schema, node.name);
                if !focus.contains(&wanted) {
                    focus.push(wanted);
                }
            }
        }
    }
    let context = agent::describe(&connection, &focus).await;
    let dialect = connection.kind.clone();
    let (system, user) = ai::prompt(&question, &context, &dialect);
    let settings = ai::load(&app.store.data_dir());
    let token = ai::key(&app.store, &settings)?;
    let completion = ai::complete(&settings, &token, &system, &user, std::time::Duration::from_secs(90)).await?;
    let parsed = ai::extract_json(&completion.text)?;
    let mut sql = parsed.get("sql").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let explanation = parsed
        .get("explanation")
        .or_else(|| parsed.get("answer"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(1000)
        .collect::<String>();
    if sql.is_empty() {
        return Ok(Json(json!({ "sql": "", "explanation": explanation })));
    }
    sql = agent::check_read(&sql).map_err(bad_request)?;
    if body.get("execute").and_then(Value::as_bool) == Some(false) {
        return Ok(Json(json!({ "sql": sql, "explanation": explanation })));
    }
    let mut readonly = connection.clone();
    readonly.readonly = true;
    let mut retried = false;
    let started = Instant::now();
    let page = match engine::run(&readonly, &database, &sql, 500).await {
        Ok(page) => page,
        Err(first_error) => {
            // One retry, with the database's own complaint: the same second chance Python gave it.
            let previous = sql.clone();
            let retry_user = format!(
                "{question}\n\nMy previous SQL was:\n{previous}\n\nThat failed with:\n{}\n\
                 Return a corrected JSON object using only the listed tables and columns.",
                first_error.1.chars().take(1200).collect::<String>()
            );
            let retry = ai::complete(&settings, &token, &system, &retry_user, std::time::Duration::from_secs(90)).await?;
            let parsed = ai::extract_json(&retry.text)?;
            let retry_sql = parsed.get("sql").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if retry_sql.is_empty() {
                return Err(first_error);
            }
            sql = agent::check_read(&retry_sql).map_err(bad_request)?;
            retried = true;
            engine::run(&readonly, &database, &sql, 500).await?
        }
    };
    Ok(Json(json!({
        "sql": sql,
        "explanation": explanation,
        "retried": retried,
        "columns": page.columns,
        "rows": page.rows,
        "truncated": page.truncated,
        "duration_ms": started.elapsed().as_millis() as u64,
    })))
}

#[derive(Deserialize)]
struct TunnelBody {
    connection_id: String,
}

/// Open the tunnel a connection names: its custom command when set, otherwise its SSH bastion.
async fn open_connection_tunnel(connection: &Connection) -> Result<tunnel::Running, ApiError> {
    if server_mode::server_mode() && !server_mode::tunnels_allowed() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "SSH tunnels and custom tunnel commands are disabled on this server".to_string(),
        ));
    }
    if !connection.tunnel_command.trim().is_empty() {
        return tunnel::command(connection).await;
    }
    if connection.ssh_host.trim().is_empty() {
        return Err(bad_request(format!(
            "{} has no SSH bastion or custom tunnel command configured",
            connection.name
        )));
    }
    let bastion = tunnel::Bastion {
        host: connection.ssh_host.clone(),
        port: if connection.ssh_port == 0 { 22 } else { connection.ssh_port },
        user: connection.ssh_user.clone(),
        password: connection.ssh_password.clone().unwrap_or_default(),
        key_path: connection.ssh_key.clone(),
        key_passphrase: connection.ssh_key_passphrase.clone().unwrap_or_default(),
        target_host: connection.host.clone(),
        target_port: connection.port.clamp(1, 65_535) as u16,
    };
    if bastion.key_path.trim().is_empty() && bastion.password.is_empty() {
        tunnel::ssh_cli(&bastion).await
    } else {
        tunnel::open(bastion).await
    }
}

/// `POST /api/tunnel` — open the forward for a connection and remember it. Later calls for that connection are
/// sent through it.
async fn open_tunnel(State(app): State<App>, Json(body): Json<TunnelBody>) -> Api<Value> {
    let connection = app.store.connection(&body.connection_id).map_err(internal)?;
    let started = Instant::now();
    let running = open_connection_tunnel(&connection).await?;
    let port = running.port;
    let answers = tunnel::reachable(port).await;
    app.tunnels.lock().await.insert(body.connection_id.clone(), running);
    Ok(Json(json!({
        "port": port,
        "listening": answers,
        "duration_ms": started.elapsed().as_millis() as u64,
    })))
}

/// A tunnel is opened once per connection, even when the window asks for the tree, columns and rows at the same
/// moment. The check, a second check after the lock, and the insert all live together so two requests cannot
/// each start an SSM session for the same connection.
static TUNNEL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A registered tunnel is only reusable while something is still listening. An SSM session can end, a command
/// can exit, or the port can be taken by a manual forward; without this check the app would keep a dead entry
/// and never run the command again until it restarted.
async fn live_tunnel(app: &App, id: &str, connection: &Connection) -> Option<(u16, bool)> {
    let (port, via_loopback) = {
        let tunnels = app.tunnels.lock().await;
        tunnels.get(id).map(|running| (running.port, running.via_loopback))?
    };
    let host = if via_loopback || connection.host.trim().is_empty() {
        "127.0.0.1"
    } else {
        connection.host.trim()
    };
    if tunnel::reachable_at(host, port).await {
        Some((port, via_loopback))
    } else {
        app.tunnels.lock().await.remove(id);
        None
    }
}

async fn with_tunnel(app: &App, id: &str, mut connection: Connection) -> Result<Connection, ApiError> {
    if matches!(connection.kind.as_str(), "mcp" | "http" | "sqlite" | "duckdb")
        || (connection.ssh_host.trim().is_empty() && connection.tunnel_command.trim().is_empty())
    {
        return Ok(connection);
    }
    if server_mode::server_mode() && !server_mode::tunnels_allowed() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "SSH tunnels and custom tunnel commands are disabled on this server".to_string(),
        ));
    }
    let (port, via_loopback) = match live_tunnel(app, id, &connection).await {
        Some(info) => info,
        None => {
            let _guard = TUNNEL_LOCK.lock().await;
            match live_tunnel(app, id, &connection).await {
                Some(info) => info,
                None => {
                    let running = open_connection_tunnel(&connection).await?;
                    let info = (running.port, running.via_loopback);
                    app.tunnels.lock().await.insert(id.to_string(), running);
                    info
                }
            }
        }
    };
    if via_loopback {
        connection.host = "127.0.0.1".to_string();
        connection.port = i64::from(port);
    }
    Ok(connection)
}

/// The connection as it should be reached right now: through the forward when one is open.
async fn connectable(app: &App, id: &str) -> Result<Connection, ApiError> {
    let mut connection = app.store.connection(id).map_err(internal)?;
    if let Some((status, detail)) = server_mode::stored_connection_violation(&connection) {
        return Err(ApiError(status, detail));
    }
    // An MCP access token expires (usually after an hour), and `Store::connection` is synchronous, so it only
    // hands back a still-valid one. Resolving it here — on the request path, where awaiting is allowed — is what
    // makes "Authorize once — tokens refresh automatically" true. Without this the expired token was dropped,
    // the request went out unauthenticated, and a 401 was reported as "DB Desk has no token" while the drawer
    // still said Authorized.
    if connection.token.is_none() && connection.kind == "mcp" && !connection.mcp_url.trim().is_empty() {
        let fresh = mcp::access_token(&app.store, &app.store.data_dir(), &connection.mcp_url).await?;
        if !fresh.is_empty() {
            connection.token = Some(fresh);
        }
    }
    with_tunnel(app, id, connection).await
}

#[derive(Deserialize)]
struct WriteBody {
    connection_id: String,
    #[serde(default)]
    database: String,
    sql: String,
    /// The id of an approved entry from the queue. A production write without one does not happen.
    #[serde(default)]
    approval: Option<String>,
}

/// `POST /api/write` — the approved statement, once, logged either way.
async fn run_write(State(app): State<App>, Json(body): Json<WriteBody>) -> Api<Value> {
    let statement = body.sql.trim().trim_end_matches(';').to_string();
    if statement.is_empty() {
        return Err(bad_request("sql is required"));
    }
    let connection = connectable(&app, &body.connection_id).await?;
    let audit_path = app.store.data_dir().join("audit.log");
    if connection.readonly {
        let _ = approvals::audit(
            &audit_path,
            approvals::audit_entry(&body.connection_id, &statement, "refused-read-only", None, ""),
        );
        return Err(bad_request(format!(
            "{} is a read-only connection: nothing was written",
            connection.name
        )));
    }
    if let Some(approval_id) = body.approval.as_deref().filter(|id| !id.is_empty()) {
        let payload = json!({ "approval_id": approval_id });
        if let Err(error) = mutate::require_approval(&connection, &payload, &statement, &app.store.data_dir()) {
            let _ = approvals::audit(
                &audit_path,
                approvals::audit_entry(&body.connection_id, &statement, "refused-no-approval", None, &error.1),
            );
            return Err(error);
        }
    } else if connection.production {
        let _ = approvals::audit(
            &audit_path,
            approvals::audit_entry(&body.connection_id, &statement, "refused-no-approval", None, "production write without approval"),
        );
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "approval_required: this production write needs an approval".to_string(),
        ));
    }
    let database = database_of(&connection, &body.database);
    let started = Instant::now();
    match engine::run(&connection, &database, &statement, 0).await {
        Ok(page) => {
            let _ = approvals::audit(
                &audit_path,
                approvals::audit_entry(&body.connection_id, &statement, "written", Some(0), ""),
            );
            Ok(Json(json!({
                "ok": true,
                "columns": page.columns,
                "rows": page.rows,
                "duration_ms": started.elapsed().as_millis() as u64,
            })))
        }
        Err(error) => {
            let _ = approvals::audit(
                &audit_path,
                approvals::audit_entry(&body.connection_id, &statement, "failed", None, &error.1),
            );
            Err(error)
        }
    }
}

#[derive(Deserialize)]
struct ExportQuery {
    connection_id: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    schema: String,
    #[serde(default)]
    table: String,
    #[serde(default)]
    sql: String,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /api/export` — the rows the grid is showing, as a file someone can open.
async fn export(State(app): State<App>, Query(query): Query<ExportQuery>) -> Response {
    match export_body(&app, query).await {
        Ok((body, format)) => (
            [
                (header::CONTENT_TYPE, format.content_type()),
                (
                    header::CONTENT_DISPOSITION,
                    Box::leak(
                        format!("attachment; filename=\"dbdesk-export.{}\"", format.extension())
                            .into_boxed_str(),
                    ) as &'static str,
                ),
            ],
            body,
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

async fn export_body(app: &App, query: ExportQuery) -> Result<(String, transfer::Format), ApiError> {
    let format = transfer::Format::parse(query.format.as_deref().unwrap_or("csv"))
        .ok_or_else(|| bad_request("format must be csv, json or sql"))?;
    let connection = connectable(app, &query.connection_id).await?;
    let database = database_of(&connection, &query.database);
    let limit = query.limit.unwrap_or(10_000).clamp(1, 1_000_000);
    let mut page = if query.sql.trim().is_empty() {
        if query.table.is_empty() {
            return Err(bad_request("either sql or table is required"));
        }
        let schema = default_schema(&connection, &query.schema);
        engine::rows(
            &connection,
            &RowQuery {
                database: &database,
                schema: &schema,
                table: &query.table,
                limit,
                offset: 0,
                order_by: "",
                order_dir: "",
                where_sql: "",
                filters: &[],
            },
        )
        .await?
    } else {
        engine::run(&connection, &database, query.sql.trim(), limit).await?
    };
    decrypt::apply(&connection, &mut page);
    timezone::apply(&connection, &mut page);
    let names: Vec<String> = page.columns.iter().map(|column| column.name.clone()).collect();
    let body = match format {
        transfer::Format::Csv => transfer::to_csv(&names, &page.rows),
        transfer::Format::Json => transfer::to_json(&names, &page.rows),
        transfer::Format::Sql => {
            let schema = default_schema(&connection, &query.schema);
            let table = if query.table.is_empty() { "exported".to_string() } else { query.table.clone() };
            transfer::to_sql(&qualified(&schema, &table), &names, &page.rows, 250)
        }
    };
    Ok((body, format))
}

#[derive(Deserialize)]
struct ImportBody {
    connection_id: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    schema: String,
    table: String,
    #[serde(default)]
    format: Option<String>,
    text: String,
    /// False by default: an import that runs without saying so is how a table gets filled twice.
    #[serde(default)]
    commit: bool,
}

/// `POST /api/import` — CSV in; the statements are built first, and only run when `commit` is true.
async fn import(State(app): State<App>, Json(body): Json<ImportBody>) -> Api<Value> {
    let format = transfer::Format::parse(body.format.as_deref().unwrap_or("csv"))
        .ok_or_else(|| bad_request("format must be csv"))?;
    if format != transfer::Format::Csv {
        return Err(bad_request("only CSV import is supported"));
    }
    let connection = connectable(&app, &body.connection_id).await?;
    let parsed = transfer::parse_csv(&body.text).map_err(bad_request)?;
    let database = database_of(&connection, &body.database);
    let schema = default_schema(&connection, &body.schema);
    let target = qualified(&schema, &body.table);
    const BATCH: usize = 250;
    let statements = transfer::csv_to_sql(&target, &parsed, BATCH);
    let batches = statements.matches("INSERT INTO").count();
    if !body.commit {
        return Ok(Json(json!({
            "dry_run": true,
            "columns": parsed.columns,
            "rows": parsed.rows.len(),
            "batches": batches,
            "preview": statements.chars().take(600).collect::<String>(),
        })));
    }
    if connection.readonly {
        return Err(bad_request(format!(
            "{} is a read-only connection: nothing was written",
            connection.name
        )));
    }
    let started = Instant::now();
    let mut written = 0usize;
    for statement in statements.split_inclusive(";\n") {
        let trimmed = statement.trim();
        if trimmed.is_empty() {
            continue;
        }
        engine::run(&connection, &database, trimmed, 0).await?;
        written += 1;
    }
    Ok(Json(json!({
        "dry_run": false,
        "rows": parsed.rows.len(),
        "batches": written,
        "duration_ms": started.elapsed().as_millis() as u64,
    })))
}

/// The schema a bare table name lives in, when the caller did not name one.
fn default_schema(connection: &Connection, requested: &str) -> String {
    if !requested.is_empty() {
        return requested.to_string();
    }
    match connection.kind.as_str() {
        "postgres" => "public".to_string(),
        "sqlite" => "main".to_string(),
        "duckdb" => "main".to_string(),
        _ => String::new(),
    }
}

/// A table name the way its engine wants it written.
fn qualified(schema: &str, table: &str) -> String {
    if schema.is_empty() {
        format!("\"{}\"", table.replace('"', "\"\""))
    } else {
        format!(
            "\"{}\".\"{}\"",
            schema.replace('"', "\"\""),
            table.replace('"', "\"\"")
        )
    }
}

#[derive(Deserialize)]
struct QueryBody {
    connection_id: String,
    #[serde(default)]
    database: String,
    sql: String,
    #[serde(default)]
    limit: Option<i64>,
}

async fn run_query(State(app): State<App>, Json(body): Json<QueryBody>) -> Api<Value> {
    let sql = body.sql.trim().trim_end_matches(';').to_string();
    if sql.is_empty() {
        return Err(bad_request("sql is required"));
    }
    let connection = connectable(&app, &body.connection_id).await?;
    // The read-only floor is for SQL. A document store and a key-value store speak commands, and each of those
    // engines enforces its own read-only rule (Redis refuses a verb that is not a read) — so the floor applies
    // where it means something instead of turning every MongoDB `find` into "read-only SQL".
    if matches!(engine::family(&connection.kind), k if k != "mongodb" && k != "redis") && !reads_only(&sql) {
        return Err(bad_request(
            "the Rust backend runs read-only SQL in this phase; writes still go through the Python sidecar",
        ));
    }
    let database = database_of(&connection, &body.database);
    let limit = body.limit.unwrap_or(1000).clamp(1, engine::MAX_ROWS);
    let started = Instant::now();
    let mut page = engine::run(&connection, &database, &sql, limit).await?;
    decrypt::apply(&connection, &mut page);
    timezone::apply(&connection, &mut page);
    let elapsed = started.elapsed().as_millis() as u64;
    // the history panel is built from what was actually run, not from what was typed and abandoned
    let _ = state::push_history(
        &app.store.data_dir(),
        json!({
            "sql": sql,
            "connection_id": body.connection_id,
            "connection_name": connection.name,
            "database": database,
            "rows": page.rows.len(),
            "duration_ms": elapsed,
            "at": approvals::epoch(),
        }),
        200,
    );
    Ok(Json(json!({
        "columns": page.columns,
        "rows": page.rows,
        "truncated": page.truncated,
        "duration_ms": elapsed,
    })))
}

fn database_of(connection: &Connection, requested: &str) -> String {
    if !requested.is_empty() {
        return requested.to_string();
    }
    if !connection.database.is_empty() {
        return connection.database.clone();
    }
    connection.dbname.clone()
}

/// One statement, and it only reads. The Python sidecar parses; this is the floor, and it refuses loudly.
fn reads_only(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    let starts_read = matches!(first, "select" | "with" | "show" | "explain" | "pragma" | "describe" | "desc");
    let forbidden = ["insert ", "update ", "delete ", "drop ", "alter ", "create ", "truncate ", "grant "];
    starts_read && !forbidden.iter().any(|word| lower.contains(word))
}

/// Every route, in one place, so a duplicate method/route pair fails at build time instead of at launch.
fn router(app: App) -> Router {
    let gate = app.gate.clone();
    let everything = api_routes(app);
    if !server_mode::server_mode() {
        return everything;
    }
    // Server mode: the API is behind a login, writes need the CSRF token, and `/` serves the sign-in page. The
    // guard wraps the *whole* table — the static shell included — because the sign-in page has to be what an
    // unauthenticated visitor gets at `/`, exactly as the Python build did. `/api/auth/*` is exempt inside the
    // guard, which is how a session comes into being in the first place.
    Router::new()
        .merge(auth_routes(gate.clone()))
        .merge(everything.layer(axum::middleware::from_fn_with_state(gate, server_mode::guard)))
}

/// The sign-in surface. These four are public by design: they are how a session comes into being.
fn auth_routes(gate: std::sync::Arc<server_mode::ServerMode>) -> Router {
    Router::new()
        .route("/api/auth/login", post(server_mode::login))
        .route("/api/auth/logout", post(server_mode::logout))
        .route("/api/auth/session", get(server_mode::session))
        .route("/login", get(server_mode::login_form))
        .with_state(gate)
}

fn api_routes(app: App) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/export/handoff", post(export_handoff_post))
        .route("/api/export/handoff/{token}", get(export_handoff_get))
        // The container's HEALTHCHECK cannot hold a session, so this one path stays public in server mode.
        .route("/health", get(health))
        .route("/api/prefs", get(get_prefs).post(set_prefs))
        .route("/api/ui-state", get(get_ui_state).post(set_ui_state))
        .route("/api/connection-drafts", get(list_drafts))
        .route("/api/connection-drafts/{id}/{action}", post(decide_draft))
        .route("/api/views", get(list_views).post(save_view))
        .route("/api/views/{id}", post(save_view).delete(delete_view))
        .route("/api/queries/history", get(query_history).delete(clear_history))
        .route("/api/queries/saved", get(saved_queries).post(save_query))
        .route("/api/queries/saved/{id}", delete(delete_query))

        .route("/api/connections/{id}/tree", get(tree))
        .route("/api/connections/{id}/columns", get(columns))
        .route("/api/table/rows", post(table_rows))
        .route("/api/query", post(run_query))
        .route("/api/export", get(export))
        .route("/api/import", post(import))
        .route("/api/import/tableplus", get(tableplus_list).post(tableplus_import))
        .route("/api/ai/config", get(ai_config).post(ai_config_save))
        .route("/api/ai/models", post(ai_models))
        .route("/api/ai/sql", post(ai_ask))
        .route("/api/approvals", get(approvals_queue).post(approval_request))
        // the window saves with POST /api/connections; /connections/save stays as an alias for scripts
        .route("/api/connections", get(connections).post(connection_save))
        .route("/api/connections/save", post(connection_save))
        .route("/api/connections/{id}", delete(connection_delete))
        .route("/api/connections/{id}/password", post(connection_password))
        .route("/api/connections/{id}/clone", post(connection_clone))
        .route("/api/connections/export", post(bundle_export))
        .route("/api/connections/import", post(bundle_import))
        .route("/api/backup/export", post(backup_export))
        .route("/api/backup/import", post(backup_import))
        .route("/api/ssh/config", get(ssh_config_hosts))
        .route("/api/connections/test", post(connection_test))
        .route("/api/connections/databases", post(connection_databases_draft))
        .route("/api/connections/{id}/databases", get(connection_databases))
        .route("/api/connections/{id}/activity", get(connection_activity))
        .route("/api/connections/{id}/ddl", get(connection_ddl))
        .route("/api/connections/{id}/indexes", get(connection_indexes))
        .route("/api/connections/{id}/db-hints", get(connection_db_hints))
        .route("/api/connections/{id}/functions", get(connection_functions))
        .route("/api/connections/{id}/wp-info", get(connection_wp_info))
        .route("/api/connections/{id}/redis/value", get(connection_redis_value))
        .route("/api/redis/command", post(redis_command))
        .route("/api/connections/{id}/table/csv", get(table_csv))
        .route("/api/ai/setup", post(ai_setup))
        .route("/api/ai/ask", post(ai_ask_legacy))
        .route("/api/ai/complete", post(ai_complete))
        .route("/api/ai/agent", post(ai_agent))
        .route("/api/table/export", post(table_export))
        .route("/api/ai/catalog", get(ai_catalog))
        .route("/api/mcp/inspect", post(mcp_inspect))
        .route("/api/mcp/authorize", post(mcp_authorize))
        .route("/api/mcp/oauth/status", get(mcp_status))
        .route("/api/mcp/logout", post(mcp_logout))
        .route("/api/audit", get(audit_trail))
        .route("/api/table/alter", post(table_alter))
        .route("/api/table/drop", post(table_drop))
        .route("/api/table/index", post(table_index))
        .route("/api/table/sql", post(table_sql))
        .route("/api/rows/insert", post(rows_insert))
        .route("/api/rows/update", post(rows_update))
        .route("/api/rows/delete", post(rows_delete))
        .route("/api/rows/delete_bulk", post(rows_delete_bulk))
        .route("/api/rows/import", post(rows_import))
        .route("/api/mongo/docs/{action}", post(mongo_docs))
        .route("/api/approvals/queue", get(approvals_queue))
        .route("/api/approvals/{id}/decision", post(approval_decision))
        .route("/api/cancel/{token}", post(cancel_query))

        .route("/api/write", post(run_write))
        .fallback(static_file)
        .route("/api/tunnel", post(open_tunnel))
        .with_state(app)
}

// --------------------------------------------------------------------------- the window itself

/// The UI, compiled into the binary.
///
/// The desktop ships ui/ next to the sidecar and reads it from disk. A phone has no such directory — and its APK
/// assets are not files at all — so the same files are embedded here and served from memory when the directory is
/// missing. That is what makes one sidecar work for both.
static EMBEDDED_UI: include_dir::Dir<'static> = include_dir::include_dir!("$CARGO_MANIFEST_DIR/../ui/dist");

fn embedded_file(path: &str) -> Option<&'static [u8]> {
    EMBEDDED_UI.get_file(path).map(|file| file.contents())
}

/// Where the built UI sits. The bundle puts it beside the binary; development has it in `ui/dist`.
fn ui_dir() -> std::path::PathBuf {
    if let Ok(explicit) = std::env::var("DBDESK_UI_DIR") {
        return std::path::PathBuf::from(explicit);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join("ui");
            if beside.join("index.html").is_file() {
                return beside;
            }
            // the staged layout: sidecar/dbdesk-server/dbdesk-server next to sidecar/ui
            let staged = dir.parent().map(|parent| parent.join("ui")).unwrap_or_default();
            if staged.join("index.html").is_file() {
                return staged;
            }
        }
    }
    std::path::PathBuf::from("ui/dist")
}

fn content_type(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|value| value.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "txt" | "map" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// The UI, and only the UI. A path that escapes the folder is refused rather than followed.
async fn static_file(uri: axum::http::Uri) -> Response {
    let root = ui_dir();
    let requested = uri.path().trim_start_matches('/');
    let requested = if requested.is_empty() { "index.html" } else { requested };
    if requested.split('/').any(|part| part == "..") {
        return (StatusCode::FORBIDDEN, "not here").into_response();
    }
    let mut path = root.join(requested);
    if path.is_dir() {
        path = path.join("index.html");
    }
    if !path.is_file() {
        // A build with no UI directory (the phone) answers from the copy compiled into the binary.
        if let Some(bytes) = embedded_file(requested) {
            return ([(header::CONTENT_TYPE, content_type(&path))], bytes).into_response();
        }
        // a single-page app: an unknown route is the app, not a 404
        if let Some(bytes) = embedded_file("index.html") {
            let index = root.join("index.html");
            if !index.is_file() {
                return ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], bytes).into_response();
            }
        }
        let index = root.join("index.html");
        if !index.is_file() {
            return (
                StatusCode::NOT_FOUND,
                "the window assets are not installed next to the engine",
            )
                .into_response();
        }
        return match tokio::fs::read(&index).await {
            Ok(bytes) => ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], bytes).into_response(),
            Err(_) => (StatusCode::NOT_FOUND, "index.html could not be read").into_response(),
        };
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, content_type(&path))], bytes).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

// --------------------------------------------------------------------------- main

/// Start the sidecar's HTTP server in this process.
///
/// The desktop binary calls this from `main()`. The Android app calls it directly: Android forbids executing a binary
/// from the app's own storage, so the backend has to live in the same process as the UI.
pub async fn serve(port: u16) -> Result<(), String> {
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let store = Store::open().map_err(|error| error.to_string())?;
    let app = App {
        store,
        tunnels: std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
        gate: server_mode::ServerMode::new(),
    };
    let router = router(app);
    let ip = host.parse::<std::net::IpAddr>().unwrap_or(std::net::IpAddr::from([127, 0, 0, 1]));
    let address = std::net::SocketAddr::from((ip, port));
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot bind {address}: {error}"))?;
    axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .await
        .map_err(|error| error.to_string())
}

#[tokio::main]
async fn main() {
    // the Tauri shell passes PORT; DBDESK_PORT is for running the engine on its own
    let port: u16 = std::env::var("DBDESK_PORT")
        .or_else(|_| std::env::var("PORT"))
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8946);
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let store = match Store::open() {
        Ok(store) => store,
        Err(error) => {
            eprintln!("dbdesk-sidecar: {error}");
            std::process::exit(1);
        }
    };
    let app = App {
        store,
        tunnels: std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
        gate: server_mode::ServerMode::new(),
    };
    // A custom tunnel is a child process. Tauri stops the sidecar with SIGTERM on quit; without this the SSM
    // session outlives the app. Kill what we started, then let the process exit normally.
    let shutdown = app.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut term = signal(SignalKind::terminate()).ok();
            let mut int = signal(SignalKind::interrupt()).ok();
            tokio::select! {
                _ = async {
                    if let Some(signal) = term.as_mut() { signal.recv().await; } else { std::future::pending::<()>().await; }
                } => {}
                _ = async {
                    if let Some(signal) = int.as_mut() { signal.recv().await; } else { std::future::pending::<()>().await; }
                } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let mut tunnels = shutdown.tunnels.lock().await;
        for running in tunnels.values_mut() {
            if let Some(child) = running.child.as_mut() {
                let _ = child.kill().await;
            }
        }
    });
    drop(app);
    if let Err(error) = serve(port).await {
        eprintln!("dbdesk-sidecar: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_handoff_is_one_file_with_an_attachment_header() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        runtime.block_on(async {
            let made = export_handoff_post(Json(json!({
                "filename": "my orders.csv",
                "mime": "text/csv;charset=utf-8",
                "text": "id\n1\n"
            })))
            .await
            .expect("posted");
            let path = made.0["path"].as_str().unwrap_or_default().to_string();
            assert!(path.starts_with("/api/export/handoff/"), "{path}");
            let token = path.rsplit('/').next().unwrap_or_default().to_string();
            let response = export_handoff_get(Path(token)).await;
            assert_eq!(response.status(), StatusCode::OK);
            let disposition = response
                .headers()
                .get(header::CONTENT_DISPOSITION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            // a space in a filename must not break the header or smuggle a second one
            assert!(disposition.starts_with("attachment; filename=\""), "{disposition}");
            assert!(!disposition.contains('\n'), "{disposition}");
            assert_eq!(
                export_handoff_get(Path("not-a-token".to_string())).await.status(),
                StatusCode::NOT_FOUND
            );
        });
    }

    #[test]
    fn only_reading_statements_get_through() {
        assert!(reads_only("select * from t"));
        assert!(reads_only("  WITH x AS (select 1) select * from x"));
        assert!(reads_only("show tables"));
        assert!(!reads_only("delete from t"));
        assert!(!reads_only("update t set a = 1"));
        assert!(!reads_only("select * from t; drop table t"));
    }

    #[test]
    fn the_database_defaults_to_what_the_connection_records() {
        let connection = Connection {
            id: "x".into(),
            name: "X".into(),
            kind: "postgres".into(),
            host: "127.0.0.1".into(),
            port: 5432,
            dbname: "app".into(),
            user: "app".into(),
            database: String::new(),
            readonly: true,
            production: false,
            group: String::new(),
            password_enc: String::new(),
            password: None,
            sslmode: "prefer".into(),
            mcp_dialect: String::new(),
            mcp_url: String::new(),
            mcp_tool: String::new(),
            mcp_sql_arg: String::new(),
            mcp_extra_args: String::new(),
            mcp_token_enc: String::new(),
            http_url: String::new(),
            http_dialect: String::new(),
            http_headers_enc: String::new(),
            http_sql_arg: String::new(),
            ssh_host: String::new(),
            ssh_port: 0,
            ssh_user: String::new(),
            ssh_password_enc: String::new(),
            ssh_password: None,
            token: None,
            ..Connection::blank()
        };
        assert_eq!(database_of(&connection, ""), "app");
        assert_eq!(database_of(&connection, "other"), "other");
    }
}

#[cfg(test)]
mod completion_tests {
    use super::clean_completion;

    #[test]
    fn a_completion_is_one_clean_line() {
        assert_eq!(clean_completion("  where id = 1\n"), "where id = 1");
        assert_eq!(clean_completion("```sql\norder by name\n```"), "order by name");
        assert_eq!(clean_completion("`group by country`"), "group by country");
        assert_eq!(clean_completion(""), "");
        let long = "x".repeat(400);
        assert_eq!(clean_completion(&long).len(), 200, "a runaway answer is cut, not pasted");
    }
}

#[cfg(test)]
mod router_tests {
    use super::*;

    /// Building the table is what catches a duplicate `METHOD /path`: axum panics on overlap, and it panics at
    /// launch — which is where the last one was found, by a person pressing Save.
    #[test]
    fn the_route_table_builds() {
        let dir = tempfile::tempdir().expect("temp");
        std::fs::create_dir_all(dir.path().join("data")).expect("data");
        let store = Store::open_at(dir.path().to_path_buf()).expect("store");
        let app = App {
            store,
            tunnels: std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
            gate: server_mode::ServerMode::new(),
        };
        let _ = router(app);
    }
}
