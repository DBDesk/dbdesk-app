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

mod ai;
mod approvals;
mod cassandra;
mod engine;
mod gateway;
mod nosql;
mod oracle;
mod rest_http;
mod state;
mod store;
mod transfer;
mod tunnel;

use std::time::{Duration, Instant};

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
    /// Approvals live in memory: an approval should not survive the process that granted it.
    approvals: std::sync::Arc<approvals::Approvals>,
    /// Open SSH forwards, by connection id. A tunnel is a thing that is running, so it lives here, not on disk.
    tunnels: std::sync::Arc<tokio::sync::Mutex<std::collections::HashMap<String, u16>>>,
    store: Store,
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
    let list = app.store.public_connections().map_err(internal)?;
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
    schema: String,
    table: String,
    #[serde(default)]
    database: String,
}

async fn columns(State(app): State<App>, Path(id): Path<String>, Query(query): Query<ColumnsQuery>) -> Api<Value> {
    let connection = connectable(&app, &id).await?;
    let database = database_of(&connection, &query.database);
    let columns = engine::columns(&connection, &database, &query.schema, &query.table).await?;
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
    let page = engine::rows(
        &connection,
        &RowQuery {
            database: &database,
            schema: &schema,
            table: &body.table,
            limit,
            offset,
            order_by: &body.order_by,
            order_dir: &body.order_dir,
        },
    )
    .await?;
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



#[derive(Deserialize)]
struct TunnelBody {
    connection_id: String,
}

/// `POST /api/tunnel` — log in to the bastion, forward a loopback port, and remember which connection it
/// belongs to. Later calls for that connection are sent to the forward instead of the real address.
async fn open_tunnel(State(app): State<App>, Json(body): Json<TunnelBody>) -> Api<Value> {
    let connection = connectable(&app, &body.connection_id).await?;
    if connection.ssh_host.trim().is_empty() {
        return Err(bad_request(format!(
            "{} has no SSH bastion configured",
            connection.name
        )));
    }
    let started = Instant::now();
    let tunnel = tunnel::open(tunnel::Bastion {
        host: connection.ssh_host.clone(),
        port: if connection.ssh_port == 0 { 22 } else { connection.ssh_port },
        user: connection.ssh_user.clone(),
        password: connection.ssh_password.clone().unwrap_or_default(),
        target_host: connection.host.clone(),
        target_port: connection.port.clamp(1, 65_535) as u16,
    })
    .await?;
    let port = tunnel.port;
    let answers = tunnel::reachable(port).await;
    app.tunnels.lock().await.insert(body.connection_id.clone(), port);
    // the accept loop runs until the process ends; dropping the join handle detaches it rather than killing it
    let task = tunnel.task;
    drop(task);
    Ok(Json(json!({
        "port": port,
        "listening": answers,
        "duration_ms": started.elapsed().as_millis() as u64,
    })))
}

/// The connection as it should be reached right now: through the forward when one is open.
async fn connectable(app: &App, id: &str) -> Result<Connection, ApiError> {
    let mut connection = app.store.connection(id).map_err(internal)?;
    if let Some(port) = app.tunnels.lock().await.get(id).copied() {
        connection.host = "127.0.0.1".to_string();
        connection.port = i64::from(port);
    }
    Ok(connection)
}

#[derive(Deserialize)]
struct WriteBody {
    connection_id: String,
    #[serde(default)]
    database: String,
    sql: String,
    /// The token from `POST /api/approvals`. Without it a write does not happen.
    approval: String,
}

#[derive(Deserialize)]
struct ApprovalBody {
    connection_id: String,
    sql: String,
    /// Seconds the approval stays usable; a write asked for now is approved for now.
    #[serde(default)]
    ttl: Option<u64>,
}

/// `POST /api/approvals` — the human half of a write: it names one statement and hands back a token.
async fn approve(State(app): State<App>, Json(body): Json<ApprovalBody>) -> Api<Value> {
    let statement = body.sql.trim().trim_end_matches(';').to_string();
    if statement.is_empty() {
        return Err(bad_request("sql is required"));
    }
    if body.connection_id.is_empty() {
        return Err(bad_request("connection_id is required"));
    }
    let connection = connectable(&app, &body.connection_id).await?;
    if connection.readonly {
        return Err(bad_request(format!(
            "{} is a read-only connection: there is nothing to approve",
            connection.name
        )));
    }
    let ttl = Duration::from_secs(body.ttl.unwrap_or(300).clamp(5, 3_600));
    let approval = app.approvals.issue(&body.connection_id, &statement, ttl);
    Ok(Json(json!({
        "token": approval.token,
        "digest": approval.digest,
        "expires_at": approval.expires_at,
        "ttl": ttl.as_secs(),
    })))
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
    if let Err(reason) = app.approvals.claim(&body.approval, &body.connection_id, &statement) {
        let _ = approvals::audit(
            &audit_path,
            approvals::audit_entry(&body.connection_id, &statement, "refused-no-approval", None, &reason),
        );
        return Err(bad_request(reason));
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
    let page = if query.sql.trim().is_empty() {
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
            },
        )
        .await?
    } else {
        engine::run(&connection, &database, query.sql.trim(), limit).await?
    };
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
    let page = engine::run(&connection, &database, &sql, limit).await?;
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

// --------------------------------------------------------------------------- main

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("DBDESK_PORT").ok().and_then(|value| value.parse().ok()).unwrap_or(8946);
    let store = match Store::open() {
        Ok(store) => store,
        Err(error) => {
            eprintln!("dbdesk-sidecar: {error}");
            std::process::exit(1);
        }
    };
    let app = App {
        store,
        approvals: std::sync::Arc::new(approvals::Approvals::default()),
        tunnels: std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
    };
    let router = Router::new()
        .route("/api/health", get(health))
        .route("/api/prefs", get(get_prefs).post(set_prefs))
        .route("/api/ui-state", get(get_ui_state).post(set_ui_state))
        .route("/api/connection-drafts", get(list_drafts))
        .route("/api/connection-drafts/{id}/{action}", post(decide_draft))
        .route("/api/views", get(list_views).post(save_view))
        .route("/api/views/{id}", post(save_view).delete(delete_view))
        .route("/api/queries/history", get(query_history).delete(clear_history))
        .route("/api/queries/saved", get(saved_queries).post(save_query))
        .route("/api/queries/saved/{id}", delete(delete_query))

        .route("/api/connections", get(connections))
        .route("/api/connections/{id}/tree", get(tree))
        .route("/api/connections/{id}/columns", get(columns))
        .route("/api/table/rows", post(table_rows))
        .route("/api/query", post(run_query))
        .route("/api/export", get(export))
        .route("/api/import", post(import))
        .route("/api/ai/config", get(ai_config).post(ai_config_save))
        .route("/api/ai/models", post(ai_models))
        .route("/api/ai/sql", post(ai_ask))
        .route("/api/approvals", post(approve))
        .route("/api/write", post(run_write))
        .route("/api/tunnel", post(open_tunnel))
        .with_state(app);
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let listener = match tokio::net::TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("dbdesk-sidecar: cannot bind {address}: {error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = axum::serve(listener, router).await {
        eprintln!("dbdesk-sidecar: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
        assert_eq!(database_of(&connection, ""), "app");
        assert_eq!(database_of(&connection, "other"), "other");
    }
}
