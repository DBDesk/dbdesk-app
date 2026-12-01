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

mod engine;
mod gateway;
mod store;

use std::time::Instant;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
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
    let connection = app.store.connection(&id).map_err(internal)?;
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
    let connection = app.store.connection(&id).map_err(internal)?;
    let database = database_of(&connection, &query.database);
    let columns = engine::columns(&connection, &database, &query.schema, &query.table).await?;
    Ok(Json(json!({ "columns": columns })))
}

#[derive(Deserialize)]
struct RowsBody {
    connection_id: String,
    #[serde(default)]
    database: String,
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
    if body.schema.is_empty() || body.table.is_empty() {
        return Err(bad_request("schema and table are required"));
    }
    let connection = app.store.connection(&body.connection_id).map_err(internal)?;
    let database = database_of(&connection, &body.database);
    let limit = body.limit.unwrap_or(100).clamp(1, engine::MAX_ROWS);
    let offset = body.offset.unwrap_or(0).max(0);
    let started = Instant::now();
    let page = engine::rows(
        &connection,
        &RowQuery {
            database: &database,
            schema: &body.schema,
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
    if !reads_only(&sql) {
        return Err(bad_request(
            "the Rust backend runs read-only SQL in this phase; writes still go through the Python sidecar",
        ));
    }
    let connection = app.store.connection(&body.connection_id).map_err(internal)?;
    let database = database_of(&connection, &body.database);
    let limit = body.limit.unwrap_or(1000).clamp(1, engine::MAX_ROWS);
    let started = Instant::now();
    let page = engine::run(&connection, &database, &sql, limit).await?;
    Ok(Json(json!({
        "columns": page.columns,
        "rows": page.rows,
        "truncated": page.truncated,
        "duration_ms": started.elapsed().as_millis() as u64,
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
    let app = App { store };
    let router = Router::new()
        .route("/api/health", get(health))
        .route("/api/connections", get(connections))
        .route("/api/connections/{id}/tree", get(tree))
        .route("/api/connections/{id}/columns", get(columns))
        .route("/api/table/rows", post(table_rows))
        .route("/api/query", post(run_query))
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
            token: None,
        };
        assert_eq!(database_of(&connection, ""), "app");
        assert_eq!(database_of(&connection, "other"), "other");
    }
}
