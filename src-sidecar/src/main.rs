//! DB Desk's local backend, in Rust — phase B1.
//!
//! The window, the browser client and the Hermes plugin all speak one JSON API to a sidecar on loopback.
//! Today that sidecar is Python and takes 1.3–1.5 s to answer its first request after launch. This is the
//! same API, same store, same vault format, in Rust: it can start in tens of milliseconds and it removes
//! CPython from the download.
//!
//! Covered in B1: health, connections, the table tree, rows and a SQL runner for SQLite and PostgreSQL.
//! Every other engine still lives in the Python sidecar until B2 — the routes say so instead of guessing.

#![forbid(unsafe_code)]

mod store;

use std::collections::BTreeMap;
use std::time::Instant;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use store::{Connection, Store};

const MAX_ROWS: i64 = 200_000;

#[derive(Clone)]
struct App {
    store: Store,
}

// --------------------------------------------------------------------------- error surface

/// The app shows `detail` verbatim, so every failure here is a sentence someone can act on.
struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "detail": self.1 }))).into_response()
    }
}

fn bad_request(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, message.into())
}

fn not_implemented(kind: &str) -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        format!(
            "{kind} is still served by the Python sidecar — the Rust backend covers SQLite and PostgreSQL in this phase"
        ),
    )
}

type Api<T> = Result<Json<T>, ApiError>;

// --------------------------------------------------------------------------- routes

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "backend": "rust", "version": env!("CARGO_PKG_VERSION") }))
}

async fn connections(State(app): State<App>) -> Api<Value> {
    let list = app.store.public_connections().map_err(internal)?;
    Ok(Json(json!({ "connections": list })))
}

async fn tree(State(app): State<App>, Path(id): Path<String>, Query(query): Query<TreeQuery>) -> Api<Value> {
    let connection = app.store.connection(&id).map_err(internal)?;
    let database = if query.database.is_empty() { connection.dbname.clone() } else { query.database };
    let tables = match connection.kind.as_str() {
        "sqlite" => sqlite_tree(&connection)?,
        "postgres" => postgres_tree(&connection, &database).await?,
        other => return Err(not_implemented(other)),
    };
    let mut by_schema: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for table in tables {
        by_schema
            .entry(table.schema.clone())
            .or_default()
            .push(serde_json::to_value(table).unwrap_or(Value::Null));
    }
    let schemas: Vec<Value> = by_schema
        .into_iter()
        .map(|(name, tables)| json!({ "name": name, "tables": tables }))
        .collect();
    Ok(Json(json!({ "schemas": schemas })))
}

#[derive(Deserialize)]
struct TreeQuery {
    #[serde(default)]
    database: String,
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
    let database = if body.database.is_empty() { connection.dbname.clone() } else { body.database };
    let limit = body.limit.unwrap_or(100).clamp(1, MAX_ROWS);
    let offset = body.offset.unwrap_or(0).max(0);
    let started = Instant::now();
    let page = match connection.kind.as_str() {
        "sqlite" => sqlite_rows(&connection, &body.schema, &body.table, limit, offset, &body.order_by, &body.order_dir)?,
        "postgres" => {
            postgres_rows(&connection, &database, &body.schema, &body.table, limit, offset, &body.order_by, &body.order_dir)
                .await?
        }
        other => return Err(not_implemented(other)),
    };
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
    let database = if body.database.is_empty() { connection.dbname.clone() } else { body.database };
    let limit = body.limit.unwrap_or(1000).clamp(1, MAX_ROWS);
    let started = Instant::now();
    let page = match connection.kind.as_str() {
        "sqlite" => sqlite_query(&connection, &sql, limit)?,
        "postgres" => postgres_query(&connection, &database, &sql, limit).await?,
        other => return Err(not_implemented(other)),
    };
    Ok(Json(json!({
        "columns": page.columns,
        "rows": page.rows,
        "truncated": page.truncated,
        "duration_ms": started.elapsed().as_millis() as u64,
    })))
}

/// One statement, and it only reads. The Python sidecar is stricter (it parses); this is the floor.
fn reads_only(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    let starts_read = matches!(first, "select" | "with" | "show" | "explain" | "pragma" | "describe");
    let forbidden = ["insert ", "update ", "delete ", "drop ", "alter ", "create ", "truncate ", "grant "];
    starts_read && !forbidden.iter().any(|word| lower.contains(word))
}

// --------------------------------------------------------------------------- result shapes

#[derive(Serialize, Clone)]
struct ColumnOut {
    name: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Serialize, Clone)]
struct TableOut {
    schema: String,
    name: String,
    kind: String,
    est_rows: i64,
}

struct Page {
    columns: Vec<ColumnOut>,
    rows: Vec<Vec<Value>>,
    truncated: bool,
}

// --------------------------------------------------------------------------- SQLite

fn sqlite_connection(connection: &Connection) -> Result<rusqlite::Connection, ApiError> {
    let path = connection.dbname.clone();
    let db = rusqlite::Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|error| bad_request(format!("SQLite: {error}")))?;
    db.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| bad_request(format!("SQLite: {error}")))?;
    Ok(db)
}

fn quote_sqlite(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn sqlite_tree(connection: &Connection) -> Result<Vec<TableOut>, ApiError> {
    let db = sqlite_connection(connection)?;
    let mut statement = db
        .prepare(
            "SELECT type, name FROM sqlite_master \
             WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .map_err(|error| bad_request(format!("SQLite: {error}")))?;
    let rows = statement
        .query_map([], |row| {
            let kind: String = row.get(0)?;
            let name: String = row.get(1)?;
            Ok(TableOut {
                schema: "main".into(),
                name,
                kind: if kind == "view" { "view".into() } else { "table".into() },
                est_rows: 0,
            })
        })
        .map_err(|error| bad_request(format!("SQLite: {error}")))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| bad_request(format!("SQLite: {error}")))
}

fn sqlite_columns(db: &rusqlite::Connection, schema: &str, table: &str) -> Result<Vec<ColumnOut>, ApiError> {
    let sql = format!("PRAGMA {}.table_info({})", quote_sqlite(schema), quote_sqlite(table));
    let mut statement = db
        .prepare(&sql)
        .map_err(|error| bad_request(format!("SQLite: {error}")))?;
    let rows = statement
        .query_map([], |row| {
            let name: String = row.get(1)?;
            let kind: String = row.get(2)?;
            Ok(ColumnOut { name, kind })
        })
        .map_err(|error| bad_request(format!("SQLite: {error}")))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| bad_request(format!("SQLite: {error}")))
}

fn sqlite_rows(
    connection: &Connection,
    schema: &str,
    table: &str,
    limit: i64,
    offset: i64,
    order_by: &str,
    order_dir: &str,
) -> Result<Page, ApiError> {
    let db = sqlite_connection(connection)?;
    let target = format!("{}.{}", quote_sqlite(schema), quote_sqlite(table));
    let mut sql = format!("SELECT * FROM {target}");
    if !order_by.is_empty() {
        let direction = if order_dir.eq_ignore_ascii_case("desc") { "DESC" } else { "ASC" };
        sql.push_str(&format!(" ORDER BY {} {direction}", quote_sqlite(order_by)));
    }
    sql.push_str(&format!(" LIMIT {} OFFSET {}", limit + 1, offset));
    let mut page = sqlite_run(&db, &sql, limit)?;
    if page.columns.is_empty() {
        page.columns = sqlite_columns(&db, schema, table)?;
    }
    Ok(page)
}

fn sqlite_query(connection: &Connection, sql: &str, limit: i64) -> Result<Page, ApiError> {
    let db = sqlite_connection(connection)?;
    sqlite_run(&db, sql, limit)
}

fn sqlite_run(db: &rusqlite::Connection, sql: &str, limit: i64) -> Result<Page, ApiError> {
    let mut statement = db
        .prepare(sql)
        .map_err(|error| bad_request(format!("SQLite: {error}")))?;
    // `Column` carries the declared type (the feature is on for exactly this); the declared type is
    // empty for expressions, which is why a query result still shows a blank kind for `count(*)`.
    let columns: Vec<ColumnOut> = statement
        .columns()
        .iter()
        .map(|column| ColumnOut {
            name: column.name().to_string(),
            kind: column.decl_type().unwrap_or("").to_string(),
        })
        .collect();
    let width = columns.len();
    let mut rows = Vec::new();
    let mut cursor = statement
        .query([])
        .map_err(|error| bad_request(format!("SQLite: {error}")))?;
    while let Some(row) = cursor.next().map_err(|error| bad_request(format!("SQLite: {error}")))? {
        let mut values = Vec::with_capacity(width);
        for index in 0..width {
            values.push(sqlite_value(row, index));
        }
        rows.push(values);
        if rows.len() as i64 > limit {
            break;
        }
    }
    let truncated = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    Ok(Page { columns, rows, truncated })
}

fn sqlite_value(row: &rusqlite::Row<'_>, index: usize) -> Value {
    use rusqlite::types::ValueRef;
    match row.get_ref(index) {
        Ok(ValueRef::Null) => Value::Null,
        Ok(ValueRef::Integer(number)) => json!(number),
        Ok(ValueRef::Real(number)) => json!(number),
        Ok(ValueRef::Text(bytes)) => json!(String::from_utf8_lossy(bytes)),
        Ok(ValueRef::Blob(bytes)) => json!(format!("<{} bytes>", bytes.len())),
        Err(_) => Value::Null,
    }
}

// --------------------------------------------------------------------------- PostgreSQL

async fn postgres_client(connection: &Connection, database: &str) -> Result<tokio_postgres::Client, ApiError> {
    let password = connection.password.clone().unwrap_or_default();
    let mut config = tokio_postgres::Config::new();
    config
        .host(&connection.host)
        .port(connection.port as u16)
        .user(&connection.user)
        .dbname(database)
        .application_name("dbdesk-rust");
    if !password.is_empty() {
        config.password(&password);
    }
    config.connect_timeout(std::time::Duration::from_secs(10));
    let (client, connection_task) = config
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(|error| bad_request(format!("PostgreSQL: {error}")))?;
    tokio::spawn(async move {
        let _ = connection_task.await;
    });
    // The window promises read-only on these connections; the server is told so too.
    client
        .batch_execute("SET default_transaction_read_only = on")
        .await
        .map_err(|error| bad_request(format!("PostgreSQL: {error}")))?;
    Ok(client)
}

async fn postgres_tree(connection: &Connection, database: &str) -> Result<Vec<TableOut>, ApiError> {
    let client = postgres_client(connection, database).await?;
    let rows = client
        .query(
            "SELECT n.nspname AS schema, c.relname AS name, \
                CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' ELSE 'table' END AS kind, \
                GREATEST(c.reltuples, 0)::bigint AS est_rows \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('r','p','v','m','f') \
               AND n.nspname NOT IN ('pg_catalog','information_schema') \
             ORDER BY 1, 2",
            &[],
        )
        .await
        .map_err(|error| bad_request(format!("PostgreSQL: {error}")))?;
    Ok(rows
        .into_iter()
        .map(|row| TableOut {
            schema: row.get::<_, String>(0),
            name: row.get::<_, String>(1),
            kind: row.get::<_, String>(2),
            est_rows: row.get::<_, i64>(3),
        })
        .collect())
}

async fn postgres_rows(
    connection: &Connection,
    database: &str,
    schema: &str,
    table: &str,
    limit: i64,
    offset: i64,
    order_by: &str,
    order_dir: &str,
) -> Result<Page, ApiError> {
    let mut sql = format!("SELECT * FROM {}.{}", quote_pg(schema), quote_pg(table));
    if !order_by.is_empty() {
        let direction = if order_dir.eq_ignore_ascii_case("desc") { "DESC" } else { "ASC" };
        sql.push_str(&format!(" ORDER BY {} {direction}", quote_pg(order_by)));
    }
    sql.push_str(&format!(" LIMIT {} OFFSET {}", limit + 1, offset));
    postgres_query(connection, database, &sql, limit).await
}

/// One `to_json` per row instead of a decode arm per type.
///
/// Postgres will not hand a `NUMERIC`, an array or an interval to a driver that has no mapping for it, and
/// writing a decode arm per type is how a browser quietly shows NULL for money. The server formats its own
/// values into JSON here — numbers as numbers, timestamps as ISO strings — and the column list comes from
/// preparing the query, so the order is still the query's, not the JSON object's.
async fn postgres_query(connection: &Connection, database: &str, sql: &str, limit: i64) -> Result<Page, ApiError> {
    let client = postgres_client(connection, database).await?;
    let prepared = client
        .prepare(sql)
        .await
        .map_err(|error| bad_request(format!("PostgreSQL: {error}")))?;
    let columns: Vec<ColumnOut> = prepared
        .columns()
        .iter()
        .map(|column| ColumnOut {
            name: column.name().to_string(),
            kind: column.type_().name().to_string(),
        })
        .collect();
    let wrapped = format!("SELECT to_json(t) AS dbdesk_row FROM ({sql}) t LIMIT {}", limit + 1);
    let rows = client
        .query(&wrapped, &[])
        .await
        .map_err(|error| bad_request(format!("PostgreSQL: {error}")))?;
    let truncated = rows.len() as i64 > limit;
    let mut out = Vec::new();
    for row in rows.iter().take(limit as usize) {
        let mut values = Vec::with_capacity(columns.len());
        match row.try_get::<_, Value>(0) {
            Ok(Value::Object(map)) => {
                for column in &columns {
                    values.push(map.get(&column.name).cloned().unwrap_or(Value::Null));
                }
            }
            Ok(other) => values.push(other),
            Err(error) => return Err(bad_request(format!("PostgreSQL: {error}"))),
        }
        out.push(values);
    }
    Ok(Page { columns, rows: out, truncated })
}

fn quote_pg(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn internal(error: String) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, error)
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
