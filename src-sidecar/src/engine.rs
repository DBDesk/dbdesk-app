//! One place per engine, one shape out.
//!
//! Every engine answers the same four questions — what tables are there, what columns does a table have,
//! give me a page of rows, run this SQL — and the routes stay ignorant of which engine answered. Engines
//! arrive one at a time (B2); the ones that are not here yet say so by name.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::store::Connection;
#[cfg(feature = "oracle")]
use crate::oracle;
use crate::{cassandra, nosql, rest_http};
use crate::{ColumnOut, Page, TableOut, bad_request, not_implemented};

pub const MAX_ROWS: i64 = 200_000;

pub fn supported() -> &'static [&'static str] {
    &[
        "sqlite", "postgres", "mysql", "clickhouse", "duckdb", "mssql", "mcp", "http", "cassandra", "oracle",
        // the same wire protocol under a different name: no new code, only a name and a default port
        "redshift", "cockroachdb", "greenplum", "singlestore", "vertica",
        // an HTTP API rather than a database protocol
        "elasticsearch", "influxdb3", "libsql",
        // not tables at all: documents and keys
        "mongodb", "redis",
    ]
}

// --------------------------------------------------------------------------- dispatch

/// Kinds that are one of the engines we already speak, under another name.
///
/// Redshift, CockroachDB and Greenplum answer the PostgreSQL protocol; SingleStore answers MySQL; Vertica
/// speaks PostgreSQL too. The list is a claim about the wire, not about the product.
pub fn family(kind: &str) -> &str {
    match kind {
        "redshift" | "cockroachdb" | "greenplum" | "vertica" => "postgres",
        "singlestore" => "mysql",
        other => other,
    }
}

pub async fn tree(connection: &Connection, database: &str) -> Result<Vec<TableOut>, crate::ApiError> {
    match family(&connection.kind) {
        "sqlite" => sqlite::tree(connection),
        "postgres" => postgres::tree(connection, database).await,
        "mysql" => mysql::tree(connection, database).await,
        "clickhouse" => clickhouse::tree(connection, database).await,
        "duckdb" => duckdb_tree(connection),
        "mssql" => mssql::tree(connection).await,
        "mcp" | "http" => gateway_table(connection, database).await,
        "elasticsearch" => rest_http::elasticsearch::tree(&rest(connection)?).await,
        "influxdb3" => rest_http::influx::tree(&rest(connection)?).await,
        "libsql" => rest_http::libsql::tree(&rest(connection)?).await,
        "mongodb" => {
            let uri = nosql::mongo::uri_for(connection);
            nosql::mongo::tree(
                &uri,
                connection.port,
                &connection.user,
                connection.password.clone().unwrap_or_default().as_str(),
                &connection.dbname,
                20,
            )
            .await
        }
        "oracle" => oracle_tree(connection),
        "cassandra" => {
            cassandra::tree(
                &connection.host,
                connection.port,
                &connection.user,
                connection.password.clone().unwrap_or_default().as_str(),
            )
            .await
        }
        "redis" => nosql::redis_kind::tree(
            &connection.host,
            connection.port,
            connection.password.clone().unwrap_or_default().as_str(),
            20,
        )
        .await,
        other => Err(not_implemented(other)),
    }
}

pub async fn columns(
    connection: &Connection,
    database: &str,
    schema: &str,
    table: &str,
) -> Result<Vec<ColumnOut>, crate::ApiError> {
    match family(&connection.kind) {
        "sqlite" => sqlite::columns(connection, schema, table),
        "postgres" => postgres::columns(connection, database, schema, table).await,
        "mysql" => mysql::columns(connection, database, schema, table).await,
        "clickhouse" => clickhouse::columns(connection, database, schema, table).await,
        "duckdb" => duckdb_columns(connection, schema, table),
        "mssql" => mssql::columns(connection, schema, table).await,
        "elasticsearch" => rest_http::elasticsearch::columns(&rest(connection)?, table).await,
        "influxdb3" => rest_http::influx::columns(&rest(connection)?, schema, table).await,
        "libsql" => rest_http::libsql::columns(&rest(connection)?, table).await,
        "mongodb" => {
            let uri = nosql::mongo::uri_for(connection);
            nosql::mongo::columns(
                &uri,
                connection.port,
                &connection.user,
                connection.password.clone().unwrap_or_default().as_str(),
                &connection.dbname,
                table,
                20,
            )
            .await
        }
        "oracle" => oracle_columns(connection, schema, table),
        "cassandra" => {
            cassandra::columns(
                &connection.host,
                connection.port,
                &connection.user,
                connection.password.clone().unwrap_or_default().as_str(),
                schema,
                table,
            )
            .await
        }
        "redis" => Ok(nosql::redis_kind::columns().await),
        "mcp" | "http" => {
            let sql = format!(
                "SELECT column_name, data_type FROM information_schema.columns \
                 WHERE table_schema = '{}' AND table_name = '{}' ORDER BY ordinal_position",
                literal(schema),
                literal(table)
            );
            let page = gateway_run(connection, database, &sql, MAX_ROWS).await?;
            Ok(page
                .rows
                .into_iter()
                .map(|row| ColumnOut {
                    name: row.first().map(text_of).unwrap_or_default(),
                    kind: row.get(1).map(text_of).unwrap_or_default(),
                })
                .collect::<Vec<_>>())
        }
        other => Err(not_implemented(other)),
    }
}

pub struct RowQuery<'a> {
    pub database: &'a str,
    pub schema: &'a str,
    pub table: &'a str,
    pub limit: i64,
    pub offset: i64,
    pub order_by: &'a str,
    pub order_dir: &'a str,
    /// The grid's filters, already rendered for this dialect (empty means no WHERE).
    pub where_sql: &'a str,
    /// The same filters in their original form, for engines that do not speak SQL.
    pub filters: &'a [Value],
}

pub async fn rows(connection: &Connection, query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
    match family(&connection.kind) {
        "sqlite" => sqlite::rows(connection, query),
        "postgres" => postgres::rows(connection, query).await,
        "mysql" => mysql::rows(connection, query).await,
        "clickhouse" => clickhouse::rows(connection, query).await,
        "duckdb" => duckdb_rows(connection, query),
        "mssql" => mssql::rows(connection, query).await,
        "elasticsearch" => {
            let filter = query
                .filters
                .iter()
                .find_map(|item| item.get("raw").and_then(Value::as_str))
                .unwrap_or("");
            rest_http::elasticsearch::rows(&rest(connection)?, query.table, filter, query.limit, query.offset).await
        }
        "influxdb3" => rest_http::influx::rows(&rest(connection)?, query).await,
        "libsql" => rest_http::libsql::rows(&rest(connection)?, query).await,
        "mongodb" => {
            let filter = crate::filters::mongo_filter(query.filters)?;
            let uri = nosql::mongo::uri_for(connection);
            nosql::mongo::rows(
                &uri,
                connection.port,
                &connection.user,
                connection.password.clone().unwrap_or_default().as_str(),
                &connection.dbname,
                query.table,
                &filter,
                query.limit,
                query.offset,
                20,
            )
            .await
        }
        "oracle" => oracle_rows(connection, query),
        "cassandra" => {
            cassandra::rows(
                &connection.host,
                connection.port,
                &connection.user,
                connection.password.clone().unwrap_or_default().as_str(),
                query.schema,
                query.table,
                query.limit,
                query.offset,
            )
            .await
        }
        "redis" => {
            let pattern = crate::filters::redis_pattern(query.filters);
            let schema = if query.schema.trim().is_empty() {
                format!("db{}", connection.redis_db)
            } else {
                query.schema.to_string()
            };
            nosql::redis_kind::rows(
                &connection.host,
                connection.port,
                connection.password.clone().unwrap_or_default().as_str(),
                &schema,
                &pattern,
                query.limit,
                query.offset,
                20,
            )
            .await
        }
        "mcp" | "http" => {
            let quote = gateway_quote(connection);
            let mut sql = format!(
                "SELECT * FROM {}.{}",
                quote.of(query.schema),
                quote.of(query.table)
            );
            if !query.where_sql.is_empty() {
                sql.push_str(" WHERE ");
                sql.push_str(query.where_sql);
            }
            if !query.order_by.is_empty() {
                sql.push_str(&format!(" ORDER BY {} {}", quote.of(query.order_by), direction(query.order_dir)));
            }
            sql.push_str(&format!(" LIMIT {} OFFSET {}", query.limit + 1, query.offset));
            gateway_run(connection, query.database, &sql, query.limit).await
        }
        other => Err(not_implemented(other)),
    }
}

pub async fn run(connection: &Connection, database: &str, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
    match family(&connection.kind) {
        "sqlite" => sqlite::query(connection, sql, limit),
        "postgres" => postgres::query(connection, database, sql, limit).await,
        "mysql" => mysql::query(connection, database, sql, limit).await,
        "clickhouse" => clickhouse::query(connection, database, sql, limit).await,
        "duckdb" => duckdb_query(connection, sql, limit),
        "mssql" => mssql::query(connection, sql, limit).await,
        "elasticsearch" => rest_http::elasticsearch::query(&rest(connection)?, sql, limit).await,
        "influxdb3" => rest_http::influx::query(&rest(connection)?, sql, limit).await,
        "libsql" => rest_http::libsql::query(&rest(connection)?, sql, limit).await,
        "mongodb" => {
            let uri = nosql::mongo::uri_for(connection);
            nosql::mongo::query(
                &uri,
                connection.port,
                &connection.user,
                connection.password.clone().unwrap_or_default().as_str(),
                &connection.dbname,
                sql,
                limit,
                20,
            )
            .await
        }
        "oracle" => oracle_query(connection, sql, limit),
        "cassandra" => {
            cassandra::query(
                &connection.host,
                connection.port,
                &connection.user,
                connection.password.clone().unwrap_or_default().as_str(),
                sql,
                limit,
            )
            .await
        }
        "redis" => {
            nosql::redis_kind::query(
                &connection.host,
                connection.port,
                connection.password.clone().unwrap_or_default().as_str(),
                connection.redis_db,
                sql,
                limit,
                connection.readonly,
                20,
            )
            .await
        }
        "mcp" | "http" => gateway_run(connection, database, sql, limit).await,
        other => Err(not_implemented(other)),
    }
}

// --------------------------------------------------------------------------- shared helpers

/// The three quoting styles a SQL dialect needs; gateways ask for one by name.
#[derive(Clone, Copy)]
pub enum Quote {
    Double,
    Backtick,
}

impl Quote {
    pub fn of(self, name: &str) -> String {
        match self {
            Quote::Double => quote_double(name),
            Quote::Backtick => quote_backtick(name),
        }
    }
}

pub fn quote_double(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// `schema.table`, or just `table` when the caller named no schema — `""."t"` is not a table name in any engine.
pub fn target(schema: &str, table: &str, quote: Quote) -> String {
    if schema.is_empty() {
        quote.of(table)
    } else {
        format!("{}.{}", quote.of(schema), quote.of(table))
    }
}

/// SQL Server's identifier quotes.
/// A single-quoted string literal, for the places a panel has to name a schema or table inside a query.
pub fn quote_single(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

pub fn quote_bracket(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

pub fn quote_backtick(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

pub fn direction(order_dir: &str) -> &'static str {
    if order_dir.eq_ignore_ascii_case("desc") { "DESC" } else { "ASC" }
}

pub fn internal(kind: &str, error: impl std::fmt::Display) -> crate::ApiError {
    crate::ApiError(StatusCode::BAD_REQUEST, format!("{kind}: {error}"))
}

// --------------------------------------------------------------------------- gateways (MCP, HTTP)

fn gateway_quote(connection: &Connection) -> Quote {
    let dialect = if connection.kind == "mcp" { &connection.mcp_dialect } else { &connection.http_dialect };
    crate::gateway::quote_for(dialect)
}

fn literal(value: &str) -> String {
    value.replace('\'', "''")
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

async fn gateway_run(
    connection: &Connection,
    database: &str,
    sql: &str,
    limit: i64,
) -> Result<Page, crate::ApiError> {
    let url = if connection.kind == "mcp" { &connection.mcp_url } else { &connection.http_url };
    if url.trim().is_empty() {
        return Err(bad_request(format!(
            "this {} connection has no URL configured",
            connection.kind
        )));
    }
    let extra: Option<Value> = if connection.mcp_extra_args.trim().is_empty() {
        None
    } else {
        let parsed: Value = serde_json::from_str(&connection.mcp_extra_args)
            .map_err(|_| bad_request("MCP extra arguments must be a JSON object"))?;
        if !parsed.is_object() {
            return Err(bad_request("MCP extra arguments must be a JSON object"));
        }
        Some(parsed)
    };
    let http_headers = if connection.kind == "http" {
        crate::gateway::header_pairs(&connection.http_headers)
    } else {
        Vec::new()
    };
    let method = if connection.kind == "http" && connection.http_method.eq_ignore_ascii_case("get") {
        "GET"
    } else {
        "POST"
    };
    let body_mode = if connection.kind == "http" { connection.http_body_mode.as_str() } else { "json" };
    let timeout = if connection.kind == "http" {
        std::time::Duration::from_secs(connection.http_timeout.clamp(5, 120) as u64)
    } else {
        std::time::Duration::from_secs(60)
    };
    let gateway = crate::gateway::Gateway {
        url,
        tool: if connection.mcp_tool.trim().is_empty() { "query" } else { &connection.mcp_tool },
        sql_argument: if connection.kind == "mcp" {
            if connection.mcp_sql_arg.trim().is_empty() { "sql" } else { &connection.mcp_sql_arg }
        } else if connection.http_sql_field.trim().is_empty() {
            "sql"
        } else {
            &connection.http_sql_field
        },
        extra: extra.as_ref(),
        token: connection.token.as_deref(),
        headers: &http_headers,
        method,
        body_mode,
        timeout,
    };
    let value = if connection.kind == "mcp" {
        crate::gateway::mcp_query(&gateway, sql).await?
    } else {
        crate::gateway::http_query(&gateway, sql).await?
    };
    let mut page = crate::gateway::table_from_value(&value, limit)?;
    // the gateway may not say what a column holds; its own catalogue did, in the columns route
    if page.columns.iter().all(|column| column.kind.is_empty()) {
        let _ = database;
    }
    page.rows.truncate(limit as usize);
    Ok(page)
}

/// A gateway connection has no catalogue of its own: ask it, in its dialect.
async fn gateway_table(connection: &Connection, database: &str) -> Result<Vec<TableOut>, crate::ApiError> {
    let sql = if connection.kind == "mcp" && connection.mcp_dialect.eq_ignore_ascii_case("clickhouse") {
        "SELECT database AS schema, name, engine AS kind, total_rows AS est_rows \
         FROM system.tables WHERE database NOT IN ('system') ORDER BY 1, 2"
            .to_string()
    } else {
        "SELECT table_schema AS schema_name, table_name AS name, \
            CASE table_type WHEN 'VIEW' THEN 'view' ELSE 'table' END AS kind, 0 AS est_rows \
         FROM information_schema.tables \
         WHERE table_schema NOT IN ('mysql','information_schema','performance_schema','sys','pg_catalog') \
         ORDER BY 1, 2"
            .to_string()
    };
    let page = gateway_run(connection, database, &sql, MAX_ROWS).await?;
    Ok(tables_from_page(page))
}

/// Turn a gateway's answer into the table list, **by column name**.
///
/// Reading the columns by position assumed the server returns them in the order the query asked for. A gateway
/// that answers object rows with no declared `columns` hands its keys back sorted — EST_ROWS, KIND, NAME,
/// SCHEMA_NAME — so position 0 was `est_rows`, and a MySQL gateway was then asked for `SELECT * FROM `0`.`table``,
/// which is the "Unknown database '0'" the user saw. The names we ask for are the contract; the positions are not.
pub fn tables_from_page(page: Page) -> Vec<TableOut> {
    let index = |candidates: &[&str], fallback: usize| -> usize {
        page.columns
            .iter()
            .position(|column| candidates.iter().any(|name| column.name.eq_ignore_ascii_case(name)))
            .unwrap_or(fallback)
    };
    let schema_at = index(&["schema_name", "schema", "table_schema", "database"], 0);
    let name_at = index(&["name", "table_name"], 1);
    let kind_at = index(&["kind", "table_type", "engine"], 2);
    let rows_at = index(&["est_rows", "rows", "total_rows"], 3);
    page.rows
        .into_iter()
        .filter(|row| !row.is_empty())
        .map(|row| TableOut {
            schema: row.get(schema_at).map(text_of).unwrap_or_default(),
            name: row.get(name_at).map(text_of).unwrap_or_default(),
            kind: row.get(kind_at).map(text_of).map(|kind| kind.to_ascii_lowercase()).unwrap_or_else(|| "table".into()),
            est_rows: row.get(rows_at).and_then(Value::as_i64).unwrap_or(0),
        })
        .collect()
}

// --------------------------------------------------------------------------- REST plumbing

/// The base URL of an HTTP-shaped engine: `host` may already be a full URL (Turso, a hosted cluster).
pub fn rest(connection: &Connection) -> Result<crate::rest_http::Rest<'_>, crate::ApiError> {
    let host = connection.host.trim().trim_end_matches('/');
    if host.is_empty() {
        return Err(bad_request(format!("{} needs a host or a URL", connection.name)));
    }
    let default_port = match connection.kind.as_str() {
        "influxdb3" => 8181,
        "libsql" => 443,
        _ => 9200,
    };
    let base = if host.starts_with("http://") || host.starts_with("https://") {
        host.to_string()
    } else if host.starts_with("libsql://") {
        format!("https://{}", &host["libsql://".len()..])
    } else {
        let port = if connection.port == 0 { default_port } else { connection.port };
        let secure = connection.sslmode == "require" || port == 443;
        if secure && port == 443 {
            format!("https://{host}")
        } else if secure {
            format!("https://{host}:{port}")
        } else {
            format!("http://{host}:{port}")
        }
    };
    Ok(crate::rest_http::Rest {
        base,
        token: connection.password.as_deref().unwrap_or(""),
        database: &connection.dbname,
        timeout: std::time::Duration::from_secs(30),
    })
}

// --------------------------------------------------------------------------- DuckDB

#[cfg(feature = "duckdb")]
pub mod duckdb_kind {
    use super::*;
    use duckdb::types::Value as Duck;

    fn open(connection: &Connection) -> Result<duckdb::Connection, crate::ApiError> {
        // read-only through the config: a database browser must not be able to write by accident
        let config = duckdb::Config::default()
            .access_mode(duckdb::AccessMode::ReadOnly)
            .map_err(|error| internal("DuckDB", error))?;
        duckdb::Connection::open_with_flags(&connection.dbname, config)
            .map_err(|error| internal("DuckDB", error))
    }

    pub fn tree(connection: &Connection) -> Result<Vec<TableOut>, crate::ApiError> {
        let db = open(connection)?;
        let mut statement = db
            .prepare(
                "SELECT table_schema, table_name, table_type FROM information_schema.tables \
                 WHERE table_schema NOT IN ('information_schema','pg_catalog') ORDER BY 1, 2",
            )
            .map_err(|error| internal("DuckDB", error))?;
        let rows = statement
            .query_map([], |row| {
                let schema: String = row.get(0)?;
                let name: String = row.get(1)?;
                let kind: String = row.get(2)?;
                Ok(TableOut {
                    schema,
                    name,
                    kind: if kind.to_ascii_lowercase().contains("view") { "view".into() } else { "table".into() },
                    est_rows: 0,
                })
            })
            .map_err(|error| internal("DuckDB", error))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| internal("DuckDB", error))
    }

    pub fn columns(connection: &Connection, schema: &str, table: &str) -> Result<Vec<ColumnOut>, crate::ApiError> {
        let db = open(connection)?;
        // DuckDB has no schema-qualified PRAGMA; its catalogue view is the documented way in
        let sql = format!(
            "SELECT column_name, data_type FROM information_schema.columns \
             WHERE table_schema = '{}' AND table_name = '{}' ORDER BY ordinal_position",
            literal(schema),
            literal(table)
        );
        let mut statement = db.prepare(&sql).map_err(|error| internal("DuckDB", error))?;
        let rows = statement
            .query_map([], |row| {
                let name: String = row.get(0)?;
                let kind: String = row.get(1)?;
                Ok(ColumnOut { name, kind })
            })
            .map_err(|error| internal("DuckDB", error))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| internal("DuckDB", error))
    }

    pub fn rows(connection: &Connection, query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
        let mut sql = format!("SELECT * FROM {}", target(query.schema, query.table, Quote::Double));
        if !query.where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(query.where_sql);
        }
        if !query.order_by.is_empty() {
            sql.push_str(&format!(" ORDER BY {} {}", quote_double(query.order_by), direction(query.order_dir)));
        }
        sql.push_str(&format!(" LIMIT {} OFFSET {}", query.limit + 1, query.offset));
        let mut page = run(&open(connection)?, &sql, query.limit)?;
        if page.columns.is_empty() {
            page.columns = columns(connection, query.schema, query.table)?;
        }
        Ok(page)
    }

    pub fn query(connection: &Connection, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
        run(&open(connection)?, sql, limit)
    }

    fn run(db: &duckdb::Connection, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
        let mut statement = db.prepare(sql).map_err(|error| internal("DuckDB", error))?;
        // DuckDB binds lazily: asking a statement for its columns before it ran is a panic inside the crate,
        // not an error we can return. Run it, then read the columns off the executed statement.
        let mut cursor = statement.query([]).map_err(|error| internal("DuckDB", error))?;
        let executed = cursor.as_ref();
        let columns: Vec<ColumnOut> = executed
            .map(|statement| {
                statement
                    .column_names()
                    .iter()
                    .enumerate()
                    .map(|(index, name)| ColumnOut {
                        name: name.to_string(),
                        kind: format!("{:?}", statement.column_type(index)).to_lowercase(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let width = columns.len();
        let mut rows = Vec::new();
        while let Some(row) = cursor.next().map_err(|error| internal("DuckDB", error))? {
            let mut values = Vec::with_capacity(width);
            for index in 0..width {
                let value: Duck = row.get(index).map_err(|error| internal("DuckDB", error))?;
                values.push(duck_value(value));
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

    fn duck_value(value: Duck) -> Value {
        use duckdb::types::Value as D;
        match value {
            D::Null => Value::Null,
            D::Boolean(flag) => json!(flag),
            D::TinyInt(number) => json!(number),
            D::SmallInt(number) => json!(number),
            D::Int(number) => json!(number),
            D::BigInt(number) => json!(number),
            D::HugeInt(number) => json!(number),
            D::UTinyInt(number) => json!(number),
            D::USmallInt(number) => json!(number),
            D::UInt(number) => json!(number),
            D::UBigInt(number) => json!(number),
            D::Float(number) => json!(number),
            D::Double(number) => json!(number),
            D::Text(text) => json!(text),
            D::Blob(bytes) => json!(format!("<{} bytes>", bytes.len())),
            // a decimal keeps every digit the database kept: format it, never round it through f64
            D::Decimal(decimal) => json!(decimal_text(decimal.width(), decimal.scale(), &decimal.value())),
            D::Timestamp(unit, value) => json!(timestamp_text(unit, value)),
            D::Date32(days) => json!(date_text(days)),
            D::Time64(unit, value) => json!(time_text(unit, value)),
            other => json!(format!("{other:?}")),
        }
    }

    fn decimal_text(width: u8, scale: u8, value: &i128) -> String {
        let _ = width;
        let negative = *value < 0;
        let digits = value.unsigned_abs().to_string();
        let scale = scale as usize;
        let mut text = if digits.len() > scale {
            let split = digits.len() - scale;
            format!("{}.{}", &digits[..split], &digits[split..])
        } else {
            format!("0.{}{}", "0".repeat(scale - digits.len()), digits)
        };
        if scale == 0 {
            text = digits;
        }
        if negative { format!("-{text}") } else { text }
    }

    fn timestamp_text(unit: duckdb::types::TimeUnit, value: i64) -> String {
        use duckdb::types::TimeUnit as U;
        let (seconds, nanos) = match unit {
            U::Second => (value, 0),
            U::Millisecond => (value.div_euclid(1_000), (value.rem_euclid(1_000) * 1_000_000) as u32),
            U::Microsecond => (value.div_euclid(1_000_000), (value.rem_euclid(1_000_000) * 1_000) as u32),
            U::Nanosecond => (value.div_euclid(1_000_000_000), value.rem_euclid(1_000_000_000) as u32),
        };
        match chrono::DateTime::from_timestamp(seconds, nanos) {
            Some(moment) => {
                let base = moment.format("%Y-%m-%d %H:%M:%S").to_string();
                if nanos == 0 { base } else { format!("{base}.{:06}", nanos / 1_000) }
            }
            None => value.to_string(),
        }
    }

    fn date_text(days: i32) -> String {
        match chrono::NaiveDate::from_ymd_opt(1970, 1, 1) {
            Some(epoch) => (epoch + chrono::Duration::days(days as i64))
                .format("%Y-%m-%d")
                .to_string(),
            None => days.to_string(),
        }
    }

    fn time_text(unit: duckdb::types::TimeUnit, value: i64) -> String {
        use duckdb::types::TimeUnit as U;
        let micros = match unit {
            U::Second => value * 1_000_000,
            U::Millisecond => value * 1_000,
            U::Microsecond => value,
            U::Nanosecond => value / 1_000,
        };
        let seconds = micros.div_euclid(1_000_000);
        let fraction = micros.rem_euclid(1_000_000);
        let text = format!(
            "{:02}:{:02}:{:02}",
            seconds / 3_600,
            (seconds % 3_600) / 60,
            seconds % 60
        );
        if fraction == 0 { text } else { format!("{text}.{fraction:06}") }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use duckdb::types::TimeUnit;

        #[test]
        fn a_decimal_keeps_the_digits_it_was_stored_with() {
            assert_eq!(decimal_text(10, 2, &12050), "120.50", "not 120.5, not 120");
            assert_eq!(decimal_text(10, 2, &9999), "99.99");
            assert_eq!(decimal_text(10, 2, &5), "0.05");
            assert_eq!(decimal_text(10, 0, &12050), "12050");
            assert_eq!(decimal_text(10, 2, &-12050), "-120.50");
        }

        #[test]
        fn timestamps_read_as_the_database_prints_them() {
            let micros = 1_796_119_200_000_000;
            assert_eq!(timestamp_text(TimeUnit::Microsecond, micros), "2026-12-01 10:00:00");
            assert_eq!(timestamp_text(TimeUnit::Second, 1_796_119_200), "2026-12-01 10:00:00");
            assert_eq!(timestamp_text(TimeUnit::Millisecond, 1_796_119_200_500), "2026-12-01 10:00:00.500000");
        }

        #[test]
        fn dates_and_times_are_not_raw_numbers() {
            assert_eq!(date_text(0), "1970-01-01");
            assert_eq!(date_text(20_697), "2026-09-01");
            assert_eq!(time_text(TimeUnit::Microsecond, 36_000_000), "00:00:36");
            assert_eq!(time_text(TimeUnit::Microsecond, 3_661_500_000), "01:01:01.500000");
        }
    }
}


// --------------------------------------------------------------------------- SQL Server

/// SQL Server over TDS, with `FOR JSON PATH` doing the type work.
///
/// TDS hands back one strongly-typed value per column, and every type needs its own reader; asking SQL Server
/// to serialise the result set as JSON instead means one reader, and the dates, decimals and GUIDs arrive as
/// the text SQL Server itself would print. `serde_json` keeps the key order (`preserve_order`), so the columns
/// stay in the order the query asked for.
pub mod mssql {
    use super::*;
    use tiberius::{AuthMethod, Client, Config};
    use tokio::net::TcpStream;
    use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

    async fn connect(connection: &Connection) -> Result<Client<Compat<TcpStream>>, crate::ApiError> {
        let mut config = Config::new();
        config.host(&connection.host);
        config.port(connection.port.clamp(1, 65_535) as u16);
        config.authentication(AuthMethod::sql_server(
            &connection.user,
            connection.password.clone().unwrap_or_default(),
        ));
        // a self-signed certificate on a LAN server is the normal case; the connection is still encrypted
        config.trust_cert();
        match connection.encryption.to_ascii_lowercase().as_str() {
            "off" => config.encryption(tiberius::EncryptionLevel::NotSupported),
            "request" => config.encryption(tiberius::EncryptionLevel::On),
            "require" => config.encryption(tiberius::EncryptionLevel::Required),
            _ => {}
        }
        if !connection.database.is_empty() {
            config.database(&connection.database);
        }
        let tcp = TcpStream::connect(config.get_addr())
            .await
            .map_err(|error| internal("SQL Server", error))?;
        tcp.set_nodelay(true).map_err(|error| internal("SQL Server", error))?;
        Client::connect(config, tcp.compat_write())
            .await
            .map_err(|error| internal("SQL Server", error))
    }

    /// SQL Server leaves a NULL out of the JSON object unless it is told not to, so a column that is NULL in
    /// every row of the page used to vanish from the grid — the table would be drawn without a column it has.
    /// `INCLUDE_NULL_VALUES` is what keeps the shape of the row equal to the shape of the query.
    pub const JSON_SUFFIX: &str = " FOR JSON PATH, INCLUDE_NULL_VALUES";

    /// One JSON document per query: `FOR JSON PATH` makes SQL Server the one that formats every type.
    async fn json_rows(connection: &Connection, sql: &str) -> Result<String, crate::ApiError> {
        let mut client = connect(connection).await?;
        let statement = format!("{sql}{JSON_SUFFIX}");
        let stream = client
            .simple_query(statement)
            .await
            .map_err(|error| internal("SQL Server", error))?;
        let rows = stream
            .into_first_result()
            .await
            .map_err(|error| internal("SQL Server", error))?;
        let text = rows
            .first()
            .and_then(|row| row.get::<&str, _>(0))
            .unwrap_or("[]")
            .to_string();
        Ok(text)
    }

    pub fn page_from_json(text: &str, limit: i64) -> Result<Page, crate::ApiError> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed == "null" {
            return Ok(Page { columns: Vec::new(), rows: Vec::new(), truncated: false });
        }
        let parsed: Value = serde_json::from_str(trimmed)
            .map_err(|error| bad_request(format!("SQL Server answered something that is not JSON: {error}")))?;
        crate::gateway::table_from_value(&parsed, limit)
    }

    pub async fn tree(connection: &Connection) -> Result<Vec<TableOut>, crate::ApiError> {
        let sql = "SELECT TABLE_SCHEMA AS schema_name, TABLE_NAME AS name, \
             CASE TABLE_TYPE WHEN 'VIEW' THEN 'view' ELSE 'table' END AS kind, 0 AS est_rows \
             FROM INFORMATION_SCHEMA.TABLES ORDER BY TABLE_SCHEMA, TABLE_NAME";
        let page = page_from_json(&json_rows(connection, sql).await?, MAX_ROWS)?;
        Ok(page
            .rows
            .into_iter()
            .map(|row| TableOut {
                schema: row.first().map(text_of).unwrap_or_default(),
                name: row.get(1).map(text_of).unwrap_or_default(),
                kind: row.get(2).map(text_of).unwrap_or_else(|| "table".into()),
                est_rows: row.get(3).and_then(Value::as_i64).unwrap_or(0),
            })
            .collect())
    }

    pub async fn columns(
        connection: &Connection,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ColumnOut>, crate::ApiError> {
        let schema = if schema.is_empty() { "dbo" } else { schema };
        let sql = format!(
            "SELECT COLUMN_NAME AS name, DATA_TYPE AS kind FROM INFORMATION_SCHEMA.COLUMNS \
             WHERE TABLE_SCHEMA = '{}' AND TABLE_NAME = '{}' ORDER BY ORDINAL_POSITION",
            literal(schema),
            literal(table)
        );
        let page = page_from_json(&json_rows(connection, &sql).await?, MAX_ROWS)?;
        Ok(page
            .rows
            .into_iter()
            .map(|row| ColumnOut {
                name: row.first().map(text_of).unwrap_or_default(),
                kind: row.get(1).map(text_of).unwrap_or_default(),
            })
            .collect())
    }

    pub async fn rows(connection: &Connection, query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
        let schema = if query.schema.is_empty() { "dbo" } else { query.schema };
        let mut sql = format!(
            "SELECT * FROM {}.{}",
            quote_bracket(schema),
            quote_bracket(query.table)
        );
        if !query.where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(query.where_sql);
        }
        let order = if query.order_by.is_empty() {
            "(SELECT NULL)".to_string()
        } else {
            quote_bracket(query.order_by)
        };
        sql.push_str(&format!(
            " ORDER BY {order} {} OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
            direction(query.order_dir),
            query.offset,
            query.limit + 1
        ));
        let mut page = page_from_json(&json_rows(connection, &sql).await?, query.limit)?;
        if page.columns.is_empty() {
            // a page with no rows still has columns; the catalogue knows them
            page.columns = columns(connection, schema, query.table).await?;
        } else if page.columns.iter().any(|column| column.kind.is_empty()) {
            // JSON carries the values, not the declared types: the catalogue has the real ones
            let catalogue = columns(connection, schema, query.table).await?;
            for column in page.columns.iter_mut() {
                if let Some(found) = catalogue.iter().find(|entry| entry.name == column.name) {
                    column.kind = found.kind.clone();
                }
            }
        }
        Ok(page)
    }

    pub async fn query(connection: &Connection, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
        // `FOR JSON PATH` cannot follow a subquery that ends in ORDER BY; a plain read does not need one
        let statement = if reads_only_sql(sql) {
            sql.to_string()
        } else {
            format!("SELECT TOP ({}) * FROM ({sql}) AS dbdesk_page", limit + 1)
        };
        let mut page = page_from_json(&json_rows(connection, &statement).await?, limit)?;
        infer_kinds(&mut page);
        Ok(page)
    }

    /// For a query nobody declared a shape for, the values are the best evidence there is.
    pub fn infer_kinds(page: &mut Page) {
        for (index, column) in page.columns.iter_mut().enumerate() {
            if !column.kind.is_empty() {
                continue;
            }
            let first = page.rows.iter().find_map(|row| row.get(index)).filter(|value| !value.is_null());
            column.kind = match first {
                Some(Value::Bool(_)) => "bit",
                Some(Value::Number(number)) if number.is_i64() || number.is_u64() => "int",
                Some(Value::Number(_)) => "decimal",
                Some(Value::String(_)) => "text",
                Some(Value::Array(_)) | Some(Value::Object(_)) => "json",
                Some(Value::Null) | None => "",
            }
            .to_string();
        }
    }

    fn reads_only_sql(sql: &str) -> bool {
        let lower = sql.trim_start().to_ascii_lowercase();
        lower.starts_with("select") || lower.starts_with("with") || lower.starts_with("exec")
    }
}

#[cfg(test)]
fn mssql_page(text: &str, limit: i64) -> Page {
    mssql::page_from_json(text, limit).expect("parses")
}

#[cfg(test)]
mod mssql_tests {
    use super::mssql::*;

    #[test]
    fn server_json_becomes_columns_in_the_order_it_was_asked_for() {
        let text = r#"[{"id":1,"name":"Ali","amount":120.50,"at":"2026-12-01T10:00:00"},{"id":2,"name":"Siti","amount":99.99,"at":"2026-12-01T11:00:00"}]"#;
        let page = super::mssql_page(text, 10);
        let names: Vec<&str> = page.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["id", "name", "amount", "at"], "column order is the query's, not a sort");
        assert_eq!(page.rows[0][0], serde_json::json!(1));
        assert_eq!(page.rows[1][2], serde_json::json!(99.99));
    }

    #[test]
    fn an_empty_result_set_is_an_empty_page_rather_than_an_error() {
        assert!(super::mssql_page("", 10).rows.is_empty());
        assert!(super::mssql_page("null", 10).rows.is_empty());
        assert!(super::mssql_page("[]", 10).rows.is_empty());
    }

    #[test]
    fn a_query_without_a_catalogue_still_names_the_shape_of_its_values() {
        let text = r#"[{"id":1,"amount":12.5,"flag":true,"name":"Ali"}]"#;
        let mut page = super::mssql_page(text, 10);
        infer_kinds(&mut page);
        let kinds: Vec<&str> = page.columns.iter().map(|c| c.kind.as_str()).collect();
        assert_eq!(kinds, vec!["int", "decimal", "bit", "text"]);
    }

    #[test]
    fn an_all_null_column_stays_in_the_grid_instead_of_vanishing() {
        // what `INCLUDE_NULL_VALUES` produces: the key is present, its value is null
        let page = super::mssql_page(r#"[{"id":1,"note":null},{"id":2,"note":null}]"#, 10);
        let names: Vec<&str> = page.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["id", "note"], "a column the query asked for must be drawn");
        assert_eq!(page.rows[0].len(), 2, "and every row must stay as wide as the header");
        assert!(page.rows[0][1].is_null());
    }

    #[test]
    fn the_statement_asks_for_nulls_to_be_included() {
        assert!(JSON_SUFFIX.contains("FOR JSON PATH"));
        assert!(JSON_SUFFIX.contains("INCLUDE_NULL_VALUES"), "without it SQL Server drops NULL keys");
    }

    #[test]
    fn an_all_null_column_claims_no_type_rather_than_guessing_one() {
        let mut page = super::mssql_page(r#"[{"x":null}]"#, 10);
        infer_kinds(&mut page);
        assert_eq!(page.columns[0].kind, "");
    }

    #[test]
    fn a_limit_that_cut_rows_says_so() {
        let text = r#"[{"id":1},{"id":2},{"id":3}]"#;
        assert!(super::mssql_page(text, 2).truncated);
    }
}

// --------------------------------------------------------------------------- SQLite

pub mod sqlite {
    use super::*;
    use rusqlite::OpenFlags;

    fn open(connection: &Connection) -> Result<rusqlite::Connection, crate::ApiError> {
        let db = rusqlite::Connection::open_with_flags(
            &connection.dbname,
            if connection.readonly {
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI
            } else {
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI
            },
        )
        .map_err(|error| internal("SQLite", error))?;
        db.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|error| internal("SQLite", error))?;
        Ok(db)
    }

    pub fn tree(connection: &Connection) -> Result<Vec<TableOut>, crate::ApiError> {
        let db = open(connection)?;
        let mut statement = db
            .prepare(
                "SELECT type, name FROM sqlite_master \
                 WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .map_err(|error| internal("SQLite", error))?;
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
            .map_err(|error| internal("SQLite", error))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| internal("SQLite", error))
    }

    pub fn columns(connection: &Connection, schema: &str, table: &str) -> Result<Vec<ColumnOut>, crate::ApiError> {
        let db = open(connection)?;
        let sql = format!("PRAGMA {}.table_info({})", quote_double(schema), quote_double(table));
        let mut statement = db.prepare(&sql).map_err(|error| internal("SQLite", error))?;
        let rows = statement
            .query_map([], |row| {
                let name: String = row.get(1)?;
                let kind: String = row.get(2)?;
                Ok(ColumnOut { name, kind })
            })
            .map_err(|error| internal("SQLite", error))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| internal("SQLite", error))
    }

    pub fn rows(connection: &Connection, query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
        let db = open(connection)?;
        let target = target(query.schema, query.table, Quote::Double);
        let mut sql = format!("SELECT * FROM {target}");
        if !query.where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(query.where_sql);
        }
        if !query.order_by.is_empty() {
            sql.push_str(&format!(" ORDER BY {} {}", quote_double(query.order_by), direction(query.order_dir)));
        }
        sql.push_str(&format!(" LIMIT {} OFFSET {}", query.limit + 1, query.offset));
        let mut page = run(&db, &sql, query.limit)?;
        if page.columns.is_empty() {
            page.columns = columns(connection, query.schema, query.table)?;
        }
        Ok(page)
    }

    pub fn query(connection: &Connection, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
        let db = open(connection)?;
        run(&db, sql, limit)
    }

    fn run(db: &rusqlite::Connection, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
        let mut statement = db.prepare(sql).map_err(|error| internal("SQLite", error))?;
        let columns: Vec<ColumnOut> = statement
            .columns()
            .into_iter()
            .map(|column| ColumnOut {
                name: column.name().to_string(),
                kind: column.decl_type().unwrap_or("").to_string(),
            })
            .collect();
        let width = columns.len();
        let mut rows = Vec::new();
        let mut cursor = statement.query([]).map_err(|error| internal("SQLite", error))?;
        while let Some(row) = cursor.next().map_err(|error| internal("SQLite", error))? {
            let mut values = Vec::with_capacity(width);
            for index in 0..width {
                values.push(cell(row, index));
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

    fn cell(row: &rusqlite::Row<'_>, index: usize) -> Value {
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
}

// --------------------------------------------------------------------------- PostgreSQL

pub mod postgres {
    use super::*;
    use tokio_postgres::Client;

    async fn client(connection: &Connection, database: &str) -> Result<Client, crate::ApiError> {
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
        let (client, task) = config
            .connect(tokio_postgres::NoTls)
            .await
            .map_err(|error| internal("PostgreSQL", error))?;
        tokio::spawn(async move {
            let _ = task.await;
        });
        client
            .batch_execute("SET default_transaction_read_only = on")
            .await
            .map_err(|error| internal("PostgreSQL", error))?;
        Ok(client)
    }

    pub async fn tree(connection: &Connection, database: &str) -> Result<Vec<TableOut>, crate::ApiError> {
        let client = client(connection, database).await?;
        let rows = client
            .query(
                "SELECT n.nspname AS schema, c.relname AS name, \
                    CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' ELSE 'table' END, \
                    GREATEST(c.reltuples, 0)::bigint \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind IN ('r','p','v','m','f') \
                   AND n.nspname NOT IN ('pg_catalog','information_schema') \
                 ORDER BY 1, 2",
                &[],
            )
            .await
            .map_err(|error| internal("PostgreSQL", error))?;
        Ok(rows
            .into_iter()
            .map(|row| TableOut {
                schema: row.get(0),
                name: row.get(1),
                kind: row.get(2),
                est_rows: row.get(3),
            })
            .collect())
    }

    pub async fn columns(
        connection: &Connection,
        database: &str,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ColumnOut>, crate::ApiError> {
        let client = client(connection, database).await?;
        let rows = client
            .query(
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod) \
                 FROM pg_attribute a \
                 JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped \
                 ORDER BY a.attnum",
                &[&schema, &table],
            )
            .await
            .map_err(|error| internal("PostgreSQL", error))?;
        Ok(rows
            .into_iter()
            .map(|row| ColumnOut { name: row.get(0), kind: row.get(1) })
            .collect())
    }

    pub async fn rows(connection: &Connection, query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
        let mut sql = format!("SELECT * FROM {}.{}", quote_double(query.schema), quote_double(query.table));
        if !query.where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(query.where_sql);
        }
        if !query.order_by.is_empty() {
            sql.push_str(&format!(" ORDER BY {} {}", quote_double(query.order_by), direction(query.order_dir)));
        }
        sql.push_str(&format!(" LIMIT {} OFFSET {}", query.limit + 1, query.offset));
        self::query(connection, query.database, &sql, query.limit).await
    }

    /// One `to_json` per row instead of a decode arm per type: the server formats its own values, so
    /// `numeric`, `timestamptz`, arrays and `jsonb` arrive as themselves instead of a quiet NULL.
    pub async fn query(connection: &Connection, database: &str, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
        let client = client(connection, database).await?;
        let prepared = client.prepare(sql).await.map_err(|error| internal("PostgreSQL", error))?;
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
            .map_err(|error| internal("PostgreSQL", error))?;
        let truncated = rows.len() as i64 > limit;
        let mut out = Vec::new();
        for row in rows.iter().take(limit as usize) {
            let value: Value = row.try_get(0).map_err(|error| internal("PostgreSQL", error))?;
            let mut values = Vec::with_capacity(columns.len());
            match value {
                Value::Object(map) => {
                    for column in &columns {
                        values.push(map.get(&column.name).cloned().unwrap_or(Value::Null));
                    }
                }
                other => values.push(other),
            }
            out.push(values);
        }
        Ok(Page { columns, rows: out, truncated })
    }
}

// --------------------------------------------------------------------------- MySQL / MariaDB

pub mod mysql {
    use super::*;
    use mysql_async::prelude::*;

    async fn pool(connection: &Connection, database: &str) -> Result<mysql_async::Pool, crate::ApiError> {
        let opts = mysql_async::OptsBuilder::default()
            .ip_or_hostname(connection.host.clone())
            .tcp_port(connection.port as u16)
            .user(Some(connection.user.clone()))
            .pass(connection.password.clone())
            .db_name(Some(database.to_string()))
            .prefer_socket(false);
        Ok(mysql_async::Pool::new(opts))
    }

    async fn run(
        connection: &Connection,
        database: &str,
        sql: &str,
        params: Option<mysql_async::Params>,
        limit: i64,
    ) -> Result<Page, crate::ApiError> {
        let pool = pool(connection, database).await?;
        let mut conn = pool.get_conn().await.map_err(|error| internal("MySQL", error))?;
        // read-only at the session level too: a stray statement must not be able to write
        conn.query_drop("SET SESSION TRANSACTION READ ONLY")
            .await
            .map_err(|error| internal("MySQL", error))?;
        // one protocol path for both shapes: `exec_iter` with empty params is the same round trip
        let params = params.unwrap_or(mysql_async::Params::Empty);
        let result = conn
            .exec_iter(sql, params)
            .await
            .map_err(|error| internal("MySQL", error))?;
        let columns: Vec<ColumnOut> = result
            .columns()
            .as_ref()
            .map(|columns| {
                columns
                    .iter()
                    .map(|column| ColumnOut {
                        name: column.name_str().to_string(),
                        kind: mysql_type(column.column_type()).to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let width = columns.len();
        let mut page: Vec<mysql_async::Row> = result
            .collect_and_drop::<mysql_async::Row>()
            .await
            .map_err(|error| internal("MySQL", error))?;
        let truncated = page.len() as i64 > limit;
        page.truncate(limit as usize);
        let rows: Vec<Vec<Value>> = page
            .iter()
            .map(|row| (0..width).map(|index| mysql_cell(row, index)).collect())
            .collect();
        drop(conn);
        pool.disconnect().await.map_err(|error| internal("MySQL", error))?;
        Ok(Page { columns, rows, truncated })
    }

    pub async fn tree(connection: &Connection, database: &str) -> Result<Vec<TableOut>, crate::ApiError> {
        let sql = "SELECT table_schema, table_name, \
                CASE table_type WHEN 'VIEW' THEN 'view' ELSE 'table' END AS kind, \
                COALESCE(table_rows, 0) \
             FROM information_schema.tables \
             WHERE table_schema NOT IN ('mysql','information_schema','performance_schema','sys') \
             ORDER BY 1, 2";
        let page = run(connection, database, sql, None, MAX_ROWS).await?;
        Ok(page
            .rows
            .into_iter()
            .map(|row| TableOut {
                schema: text_at(&row, 0),
                name: text_at(&row, 1),
                kind: text_at(&row, 2),
                est_rows: row.get(3).and_then(|value| match value {
                    Value::Number(number) => number.as_i64(),
                    _ => None,
                }).unwrap_or(0),
            })
            .collect())
    }

    pub async fn columns(
        connection: &Connection,
        database: &str,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ColumnOut>, crate::ApiError> {
        // in MySQL the schema *is* the database, so an unnamed schema means the one we are connected to
        let schema = if schema.is_empty() { database } else { schema };
        let sql = "SELECT column_name, column_type FROM information_schema.columns \
             WHERE table_schema = ? AND table_name = ? ORDER BY ordinal_position";
        let params = mysql_async::Params::Positional(vec![schema.into(), table.into()]);
        let page = run(connection, database, sql, Some(params), MAX_ROWS).await?;
        Ok(page
            .rows
            .into_iter()
            .map(|row| ColumnOut { name: text_at(&row, 0), kind: text_at(&row, 1) })
            .collect())
    }

    pub async fn rows(connection: &Connection, query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
        // an unnamed schema is the database we are connected to, not a database called ""
        let schema = if query.schema.is_empty() { query.database } else { query.schema };
        let mut sql = format!("SELECT * FROM {}.{}", quote_backtick(schema), quote_backtick(query.table));
        if !query.where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(query.where_sql);
        }
        if !query.order_by.is_empty() {
            sql.push_str(&format!(" ORDER BY {} {}", quote_backtick(query.order_by), direction(query.order_dir)));
        }
        sql.push_str(&format!(" LIMIT {} OFFSET {}", query.limit + 1, query.offset));
        let mut page = run(connection, query.database, &sql, None, query.limit).await?;
        if page.columns.is_empty() {
            page.columns = columns(connection, query.database, query.schema, query.table).await?;
        }
        Ok(page)
    }

    pub async fn query(connection: &Connection, database: &str, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
        run(connection, database, sql, None, limit).await
    }

    fn text_at(row: &Vec<Value>, index: usize) -> String {
        match row.get(index) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        }
    }

    fn mysql_cell(row: &mysql_async::Row, index: usize) -> Value {
        use mysql_async::Value as My;
        match row.as_ref(index) {
            None => Value::Null,
            Some(My::NULL) => Value::Null,
            Some(My::Int(number)) => json!(number),
            Some(My::UInt(number)) => json!(number),
            Some(My::Float(number)) => json!(number),
            Some(My::Double(number)) => json!(number),
            Some(My::Bytes(bytes)) => json!(String::from_utf8_lossy(bytes)),
            // a `datetime` decoded into a tuple would otherwise reach the grid as `Date("...")`
            Some(My::Date(year, month, day, hour, minute, second, micro)) => json!(format!(
                "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}{}",
                if *micro > 0 { format!(".{micro:06}") } else { String::new() }
            )),
            Some(My::Time(negative, days, hours, minutes, seconds, micro)) => json!(format!(
                "{}{:02}:{:02}:{:02}{}",
                if *negative { "-" } else { "" },
                (*days * 24) + *hours as u32,
                minutes,
                seconds,
                if *micro > 0 { format!(".{micro:06}") } else { String::new() }
            )),
        }
    }

    /// The names MySQL itself uses, so a header reads `decimal(8,2)` and not `mysql_type_newdecimal`.
    fn mysql_type(kind: mysql_async::consts::ColumnType) -> &'static str {
        use mysql_async::consts::ColumnType as T;
        match kind {
            T::MYSQL_TYPE_TINY => "tinyint",
            T::MYSQL_TYPE_SHORT => "smallint",
            T::MYSQL_TYPE_LONG => "int",
            T::MYSQL_TYPE_LONGLONG => "bigint",
            T::MYSQL_TYPE_INT24 => "mediumint",
            T::MYSQL_TYPE_FLOAT => "float",
            T::MYSQL_TYPE_DOUBLE => "double",
            T::MYSQL_TYPE_NEWDECIMAL | T::MYSQL_TYPE_DECIMAL => "decimal",
            T::MYSQL_TYPE_DATE | T::MYSQL_TYPE_NEWDATE => "date",
            T::MYSQL_TYPE_DATETIME | T::MYSQL_TYPE_DATETIME2 => "datetime",
            T::MYSQL_TYPE_TIMESTAMP | T::MYSQL_TYPE_TIMESTAMP2 => "timestamp",
            T::MYSQL_TYPE_TIME | T::MYSQL_TYPE_TIME2 => "time",
            T::MYSQL_TYPE_YEAR => "year",
            T::MYSQL_TYPE_BIT => "bit",
            T::MYSQL_TYPE_JSON => "json",
            T::MYSQL_TYPE_BLOB => "blob",
            T::MYSQL_TYPE_TINY_BLOB => "tinyblob",
            T::MYSQL_TYPE_MEDIUM_BLOB => "mediumblob",
            T::MYSQL_TYPE_LONG_BLOB => "longblob",
            T::MYSQL_TYPE_VARCHAR | T::MYSQL_TYPE_VAR_STRING => "varchar",
            T::MYSQL_TYPE_STRING => "char",
            T::MYSQL_TYPE_ENUM => "enum",
            T::MYSQL_TYPE_SET => "set",
            T::MYSQL_TYPE_GEOMETRY => "geometry",
            _ => "text",
        }
    }
}

// --------------------------------------------------------------------------- ClickHouse (HTTP)

pub mod clickhouse {
    use super::*;

    /// The same browser-shaped user agent the Python backend sent. Cloudflare in front of a ClickHouse
    /// endpoint (and its Access policy) treats a bare client differently, and this is not a browser either way.
    const BROWSER_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
        (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

    fn base(connection: &Connection) -> String {
        let scheme = if connection.ssl() { "https" } else { "http" };
        let port = if connection.port == 0 { 8123 } else { connection.port };
        let path = connection.ch_path.trim();
        if path.is_empty() || path == "/" {
            return format!("{scheme}://{}:{port}/", connection.host);
        }
        if path.starts_with('/') {
            format!("{scheme}://{}:{port}{path}", connection.host)
        } else {
            format!("{scheme}://{}:{port}/{path}", connection.host)
        }
    }

    /// Lines of `Name: value`, the shape the connection form stores. Header names that would change the
    /// request framing are ignored, exactly like the Python backend.
    fn custom_headers(raw: Option<&str>) -> Vec<(String, String)> {
        const DENY: [&str; 4] = ["host", "content-length", "connection", "transfer-encoding"];
        raw.unwrap_or("")
            .lines()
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

    /// ClickHouse answers JSON over its HTTP interface; no driver binary, no protocol to reimplement.
    async fn post(connection: &Connection, database: &str, sql: &str) -> Result<Value, crate::ApiError> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|error| internal("ClickHouse", error))?;
        let mut request = client
            .post(format!("{}?default_format=JSON", base(connection)))
            .header("User-Agent", BROWSER_UA)
            .header("Accept", "*/*")
            .header("Content-Type", "text/plain; charset=utf-8")
            .body(sql.to_string());
        for (name, value) in custom_headers(connection.ch_headers.as_deref()) {
            request = request.header(name, value);
        }
        if !database.is_empty() {
            request = request.query(&[("database", database)]);
        }
        if !connection.user.is_empty() {
            request = request.basic_auth(connection.user.clone(), connection.password.clone());
        }
        let response = request.send().await.map_err(|error| internal("ClickHouse", error))?;
        let status = response.status();
        let text = response.text().await.map_err(|error| internal("ClickHouse", error))?;
        if !status.is_success() {
            if let Some(message) = crate::gateway::cloudflare_block("ClickHouse", status.as_u16(), &text) {
                return Err(bad_request(message));
            }
            return Err(bad_request(format!("ClickHouse: {}", first_line(&text))));
        }
        match serde_json::from_str(&text) {
            Ok(value) => Ok(value),
            Err(_) => {
                if let Some(message) = crate::gateway::cloudflare_block("ClickHouse", status.as_u16(), &text) {
                    return Err(bad_request(message));
                }
                Err(bad_request(format!("ClickHouse: answered non-JSON: {}", first_line(&text))))
            }
        }
    }

    fn first_line(text: &str) -> String {
        text.lines().next().unwrap_or("").trim().to_string()
    }

    fn page_of(value: &Value, limit: i64) -> Page {
        let columns: Vec<ColumnOut> = value
            .get("meta")
            .and_then(Value::as_array)
            .map(|meta| {
                meta.iter()
                    .map(|entry| ColumnOut {
                        name: entry.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                        kind: entry.get("type").and_then(Value::as_str).unwrap_or("").to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut rows: Vec<Vec<Value>> = value
            .get("data")
            .and_then(Value::as_array)
            .map(|data| {
                data.iter()
                    .map(|entry| {
                        columns
                            .iter()
                            .map(|column| entry.get(&column.name).cloned().unwrap_or(Value::Null))
                            .collect()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let truncated = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        Page { columns, rows, truncated }
    }

    pub async fn tree(connection: &Connection, database: &str) -> Result<Vec<TableOut>, crate::ApiError> {
        let sql = "SELECT database AS schema, name, engine AS kind, total_rows AS est_rows \
             FROM system.tables \
             WHERE database NOT IN ('system','INFORMATION_SCHEMA','information_schema') \
             ORDER BY database, name FORMAT JSON";
        let value = post(connection, database, sql).await?;
        let page = page_of(&value, MAX_ROWS);
        Ok(page
            .rows
            .into_iter()
            .map(|row| TableOut {
                schema: row.first().and_then(|v| v.as_str()).unwrap_or("").to_string(),
                name: row.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string(),
                kind: row.get(2).and_then(|v| v.as_str()).unwrap_or("").to_string(),
                est_rows: row.get(3).and_then(Value::as_i64).unwrap_or(0),
            })
            .collect())
    }

    pub async fn columns(
        connection: &Connection,
        database: &str,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ColumnOut>, crate::ApiError> {
        let sql = format!(
            "SELECT name, type FROM system.columns WHERE database = '{}' AND table = '{}' \
             ORDER BY position FORMAT JSON",
            escape(schema),
            escape(table)
        );
        let value = post(connection, database, &sql).await?;
        Ok(page_of(&value, MAX_ROWS)
            .rows
            .into_iter()
            .map(|row| ColumnOut {
                name: row.first().and_then(|v| v.as_str()).unwrap_or("").to_string(),
                kind: row.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string(),
            })
            .collect())
    }

    pub async fn rows(connection: &Connection, query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
        let mut sql = format!("SELECT * FROM {}.{}", quote_backtick(query.schema), quote_backtick(query.table));
        if !query.where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(query.where_sql);
        }
        if !query.order_by.is_empty() {
            sql.push_str(&format!(" ORDER BY {} {}", quote_backtick(query.order_by), direction(query.order_dir)));
        }
        sql.push_str(&format!(" LIMIT {} OFFSET {} FORMAT JSON", query.limit + 1, query.offset));
        let value = post(connection, query.database, &sql).await?;
        let mut page = page_of(&value, query.limit);
        if page.columns.is_empty() {
            page.columns = columns(connection, query.database, query.schema, query.table).await?;
        }
        Ok(page)
    }

    pub async fn query(connection: &Connection, database: &str, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
        let cleaned = if sql.to_ascii_lowercase().contains("format json") {
            sql.to_string()
        } else {
            format!("{} FORMAT JSON", sql.trim_end_matches(';'))
        };
        let value = post(connection, database, &cleaned).await?;
        Ok(page_of(&value, limit))
    }

    fn escape(value: &str) -> String {
        value.replace('\\', "\\\\").replace('\'', "\\'")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn the_http_endpoint_gets_the_path_and_saved_headers() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let app = axum::Router::new().route(
                "/ch",
                axum::routing::post(
                    |headers: axum::http::HeaderMap, uri: axum::http::Uri| async move {
                        assert_eq!(
                            headers.get("cf-access-client-id").and_then(|value| value.to_str().ok()),
                            Some("id")
                        );
                        assert_eq!(
                            headers.get("cf-access-client-secret").and_then(|value| value.to_str().ok()),
                            Some("secret")
                        );
                        assert!(uri.query().unwrap_or("").contains("database=blogdb"), "{uri}");
                        axum::Json(json!({ "meta": [], "data": [] }))
                    },
                ),
            );
            tokio::spawn(async move { axum::serve(listener, app).await });

            let mut connection = Connection::blank();
            connection.kind = "clickhouse".into();
            connection.host = "127.0.0.1".into();
            connection.port = i64::from(port);
            connection.ch_path = "/ch".into();
            connection.ch_headers =
                Some("CF-Access-Client-Id: id\nCF-Access-Client-Secret: secret".into());
            let value = post(&connection, "blogdb", "SELECT 1").await.expect("request");
            assert_eq!(value["data"], json!([]));
        }
    }
}

#[cfg(test)]
mod gateway_table_tests {
    use super::*;
    use crate::gateway::table_from_value;
    use serde_json::json;

    /// The exact shape a MySQL/Postgres MCP proxy answers with: object rows, no declared columns, sorted keys.
    #[test]
    fn gateway_tables_are_read_by_name_not_by_position() {
        let value = json!({
            "rows": [
                {"EST_ROWS": 0, "KIND": "table", "NAME": "orders", "SCHEMA_NAME": "blogdb"},
                {"EST_ROWS": 0, "KIND": "view", "NAME": "order_totals", "SCHEMA_NAME": "blogdb"}
            ]
        });
        let page = table_from_value(&value, 100).expect("parses");
        let tables = tables_from_page(page);
        assert_eq!(tables[0].schema, "blogdb", "position 0 was est_rows, not the schema");
        assert_eq!(tables[0].name, "orders");
        assert_eq!(tables[0].kind, "table");
        assert_eq!(tables[1].name, "order_totals");
        assert_eq!(tables[1].kind, "view");
    }

    /// A server that declares its columns in the order we asked for must keep working.
    #[test]
    fn a_declared_order_still_maps_correctly() {
        let value = json!({
            "columns": [{"name": "schema_name"}, {"name": "name"}, {"name": "kind"}, {"name": "est_rows"}],
            "rows": [{"schema_name": "public", "name": "customers", "kind": "table", "est_rows": 12}]
        });
        let page = table_from_value(&value, 100).expect("parses");
        let tables = tables_from_page(page);
        assert_eq!((tables[0].schema.as_str(), tables[0].name.as_str()), ("public", "customers"));
        assert_eq!(tables[0].est_rows, 12);
    }

    /// Array rows keep their positional meaning.
    #[test]
    fn array_rows_still_work() {
        let value = json!({ "rows": [["public", "orders", "table", 3]] });
        let page = table_from_value(&value, 100).expect("parses");
        let tables = tables_from_page(page);
        assert_eq!(tables[0].schema, "public");
        assert_eq!(tables[0].name, "orders");
        assert_eq!(tables[0].est_rows, 3);
    }
}

// --------------------------------------------------------------------------- engines left out of this build

// On a build without the engine the connection still exists — it was made on a desktop — so the answer is a
// sentence naming the reason, not a panic and not an empty grid.
#[cfg(feature = "duckdb")]
fn duckdb_tree(connection: &Connection) -> Result<Vec<TableOut>, crate::ApiError> {
    duckdb_kind::tree(connection)
}
#[cfg(not(feature = "duckdb"))]
fn duckdb_tree(_connection: &Connection) -> Result<Vec<TableOut>, crate::ApiError> {
    Err(missing("DuckDB"))
}

#[cfg(feature = "duckdb")]
fn duckdb_columns(connection: &Connection, schema: &str, table: &str) -> Result<Vec<ColumnOut>, crate::ApiError> {
    duckdb_kind::columns(connection, schema, table)
}
#[cfg(not(feature = "duckdb"))]
fn duckdb_columns(_connection: &Connection, _schema: &str, _table: &str) -> Result<Vec<ColumnOut>, crate::ApiError> {
    Err(missing("DuckDB"))
}

#[cfg(feature = "duckdb")]
fn duckdb_rows(connection: &Connection, query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
    duckdb_kind::rows(connection, query)
}
#[cfg(not(feature = "duckdb"))]
fn duckdb_rows(_connection: &Connection, _query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
    Err(missing("DuckDB"))
}

#[cfg(feature = "duckdb")]
fn duckdb_query(connection: &Connection, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
    duckdb_kind::query(connection, sql, limit)
}
#[cfg(not(feature = "duckdb"))]
fn duckdb_query(_connection: &Connection, _sql: &str, _limit: i64) -> Result<Page, crate::ApiError> {
    Err(missing("DuckDB"))
}

#[cfg(feature = "oracle")]
fn oracle_tree(connection: &Connection) -> Result<Vec<TableOut>, crate::ApiError> {
    oracle::tree(
        &connection.host,
        connection.port,
        &connection.user,
        connection.password.clone().unwrap_or_default().as_str(),
        &connection.dbname,
    )
}
#[cfg(not(feature = "oracle"))]
fn oracle_tree(_connection: &Connection) -> Result<Vec<TableOut>, crate::ApiError> {
    Err(missing("Oracle"))
}

#[cfg(feature = "oracle")]
fn oracle_columns(connection: &Connection, schema: &str, table: &str) -> Result<Vec<ColumnOut>, crate::ApiError> {
    oracle::columns(
        &connection.host,
        connection.port,
        &connection.user,
        connection.password.clone().unwrap_or_default().as_str(),
        &connection.dbname,
        schema,
        table,
    )
}
#[cfg(not(feature = "oracle"))]
fn oracle_columns(_connection: &Connection, _schema: &str, _table: &str) -> Result<Vec<ColumnOut>, crate::ApiError> {
    Err(missing("Oracle"))
}

#[cfg(feature = "oracle")]
fn oracle_rows(connection: &Connection, query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
    oracle::rows(
        &connection.host,
        connection.port,
        &connection.user,
        connection.password.clone().unwrap_or_default().as_str(),
        &connection.dbname,
        query.schema,
        query.table,
        query.limit,
        query.offset,
    )
}
#[cfg(not(feature = "oracle"))]
fn oracle_rows(_connection: &Connection, _query: &RowQuery<'_>) -> Result<Page, crate::ApiError> {
    Err(missing("Oracle"))
}

#[cfg(feature = "oracle")]
fn oracle_query(connection: &Connection, sql: &str, limit: i64) -> Result<Page, crate::ApiError> {
    oracle::query(
        &connection.host,
        connection.port,
        &connection.user,
        connection.password.clone().unwrap_or_default().as_str(),
        &connection.dbname,
        sql,
        limit,
    )
}
#[cfg(not(feature = "oracle"))]
fn oracle_query(_connection: &Connection, _sql: &str, _limit: i64) -> Result<Page, crate::ApiError> {
    Err(missing("Oracle"))
}

#[cfg(not(all(feature = "duckdb", feature = "oracle")))]
fn missing(engine: &str) -> crate::ApiError {
    not_implemented(&format!("{engine} is not built into this edition"))
}
