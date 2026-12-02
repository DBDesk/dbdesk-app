//! Cassandra, over CQL.
//!
//! CQL looks like SQL and is not SQL: there is no join, no `ORDER BY` on a column that is not part of the
//! partition key, and `SELECT *` is the normal case. The catalogue lives in `system_schema`, which is where the
//! keyspaces and tables come from — the same place `cqlsh` gets them.
//!
//! A CQL row is a set of columns that are all named in the select, so the column order comes from the query
//! itself; `scylla` keeps the metadata on the result set.

use scylla::client::session::Session;
use scylla::client::session_builder::SessionBuilder;
use scylla::value::CqlValue;
use serde_json::{Value, json};

use crate::{ApiError, ColumnOut, Page, TableOut, bad_request};

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

async fn session(host: &str, port: i64, user: &str, password: &str) -> Result<Session, ApiError> {
    let mut builder = SessionBuilder::new().known_node(format!("{host}:{port}"));
    if !user.is_empty() {
        builder = builder.user(user.to_string(), password.to_string());
    }
    builder.build().await.map_err(|error| internal("Cassandra", error))
}

/// Keyspaces are the schemas here; a keyspace's tables are its tables.
pub async fn tree(host: &str, port: i64, user: &str, password: &str) -> Result<Vec<TableOut>, ApiError> {
    let session = session(host, port, user, password).await?;
    let query = session
        .query_unpaged(
            "SELECT keyspace_name, table_name FROM system_schema.tables",
            &[],
        )
        .await
        .map_err(|error| internal("Cassandra", error))?;
    let rows = query.into_rows_result().map_err(|error| internal("Cassandra", error))?;
    let mut tables = Vec::new();
    for row in rows.rows::<(String, String)>().map_err(|error| internal("Cassandra", error))? {
        let (keyspace, table) = row.map_err(|error| internal("Cassandra", error))?;
        if keyspace.starts_with("system") {
            continue;
        }
        tables.push(TableOut {
            schema: keyspace,
            name: table,
            kind: "table".to_string(),
            est_rows: 0,
        });
    }
    tables.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
    Ok(tables)
}

pub async fn columns(
    host: &str,
    port: i64,
    user: &str,
    password: &str,
    keyspace: &str,
    table: &str,
) -> Result<Vec<ColumnOut>, ApiError> {
    let session = session(host, port, user, password).await?;
    let query = session
        .query_unpaged(
            "SELECT column_name, kind, type FROM system_schema.columns \
             WHERE keyspace_name = ? AND table_name = ?",
            (keyspace, table),
        )
        .await
        .map_err(|error| internal("Cassandra", error))?;
    let rows = query.into_rows_result().map_err(|error| internal("Cassandra", error))?;
    let mut columns = Vec::new();
    for row in rows
        .rows::<(String, String, String)>()
        .map_err(|error| internal("Cassandra", error))?
    {
        let (name, kind, cql_type) = row.map_err(|error| internal("Cassandra", error))?;
        // `kind` is partition_key / clustering / regular — worth keeping, it explains why an ORDER BY fails
        columns.push(ColumnOut { name, kind: format!("{cql_type} · {kind}") });
    }
    Ok(columns)
}

pub async fn rows(
    host: &str,
    port: i64,
    user: &str,
    password: &str,
    keyspace: &str,
    table: &str,
    limit: i64,
    offset: i64,
) -> Result<Page, ApiError> {
    // Cassandra has no OFFSET; a page past the first needs a paging state, which is not a number
    if offset > 0 {
        return Err(bad_request(
            "Cassandra has no OFFSET: use LIMIT, or a WHERE on the partition key to narrow the rows",
        ));
    }
    let sql = format!(
        "SELECT * FROM {}.{} LIMIT {}",
        quote(keyspace),
        quote(table),
        limit.clamp(1, 10_000)
    );
    query(host, port, user, password, &sql, limit).await
}

pub async fn query(
    host: &str,
    port: i64,
    user: &str,
    password: &str,
    sql: &str,
    limit: i64,
) -> Result<Page, ApiError> {
    let session = session(host, port, user, password).await?;
    let answer = session
        .query_unpaged(sql.to_string(), &[])
        .await
        .map_err(|error| internal("Cassandra", error))?;
    let rows = answer.into_rows_result().map_err(|error| internal("Cassandra", error))?;
    let columns: Vec<ColumnOut> = rows
        .column_specs()
        .iter()
        .map(|spec| ColumnOut {
            name: spec.name().to_string(),
            kind: cql_type_name(&format!("{:?}", spec.typ())),
        })
        .collect();
    let width = columns.len();
    let mut out: Vec<Vec<Value>> = Vec::new();
    let mut typed = rows
        .rows::<scylla::value::Row>()
        .map_err(|error| internal("Cassandra", error))?;
    for row in &mut typed {
        let row = row.map_err(|error| internal("Cassandra", error))?;
        out.push(
            (0..width)
                .map(|index| cell(row.columns.get(index).and_then(|column| column.as_ref())))
                .collect(),
        );
        if out.len() as i64 > limit {
            break;
        }
    }
    let truncated = out.len() as i64 > limit;
    out.truncate(limit.max(1) as usize);
    Ok(Page { columns, rows: out, truncated })
}

/// A CQL value as JSON, with the types CQL does not share with JSON written the way the server prints them.
fn cell(value: Option<&CqlValue>) -> Value {
    match value {
        None | Some(CqlValue::Empty) => Value::Null,
        Some(CqlValue::Text(text)) => json!(text),
        Some(CqlValue::Ascii(text)) => json!(text),
        Some(CqlValue::Boolean(flag)) => json!(flag),
        Some(CqlValue::TinyInt(number)) => json!(number),
        Some(CqlValue::SmallInt(number)) => json!(number),
        Some(CqlValue::Int(number)) => json!(number),
        Some(CqlValue::BigInt(number)) => json!(number),
        Some(CqlValue::Float(number)) => json!(number),
        Some(CqlValue::Double(number)) => json!(number),
        Some(CqlValue::Counter(counter)) => json!(counter.0),
        Some(CqlValue::Blob(bytes)) => json!(format!("<{} bytes>", bytes.len())),
        Some(CqlValue::Uuid(id)) => json!(id.to_string()),
        Some(CqlValue::Timeuuid(id)) => json!(id.to_string()),
        Some(CqlValue::Date(days)) => json!(days.0 as i64),
        // a timestamp is milliseconds since the epoch; print it the way cqlsh does, not as a bare number
        Some(CqlValue::Timestamp(millis)) => json!(chrono::DateTime::from_timestamp_millis(millis.0)
            .map(|moment| moment.format("%Y-%m-%d %H:%M:%S%.3f").to_string())
            .unwrap_or_else(|| millis.0.to_string())),
        Some(CqlValue::Time(nanos)) => json!(format!(
            "{:02}:{:02}:{:02}.{:09}",
            nanos.0 / 3_600_000_000_000,
            (nanos.0 / 60_000_000_000) % 60,
            (nanos.0 / 1_000_000_000) % 60,
            nanos.0 % 1_000_000_000
        )),
        Some(CqlValue::Inet(address)) => json!(address.to_string()),
        Some(CqlValue::Varint(number)) => json!(format!("{number:?}")),
        Some(CqlValue::Decimal(decimal)) => json!(format!("{decimal:?}")),
        Some(CqlValue::List(values)) => Value::Array(values.iter().map(|value| cell_value(value)).collect()),
        Some(CqlValue::Set(values)) => Value::Array(values.iter().map(|value| cell_value(value)).collect()),
        Some(other) => json!(format!("{other:?}")),
    }
}

fn cell_value(value: &CqlValue) -> Value {
    cell(Some(value))
}

/// `Native(Int)` and `native(int)` are the same type; the grid should read `int`.
fn cql_type_name(debug: &str) -> String {
    let lower = debug.to_lowercase();
    let inner = lower
        .strip_prefix("native(")
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(&lower);
    inner.trim().to_string()
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_column_comes_back_as_text_not_as_debug_output() {
        assert_eq!(cell(Some(&CqlValue::Text("Ali".into()))), json!("Ali"));
    }

    #[test]
    fn a_counter_reads_as_its_number() {
        assert_eq!(cell(Some(&CqlValue::Counter(scylla::value::Counter(7)))), json!(7));
    }

    #[test]
    fn an_empty_cell_is_null_rather_than_the_word_empty() {
        assert_eq!(cell(None), Value::Null);
        assert_eq!(cell(Some(&CqlValue::Empty)), Value::Null);
    }

    #[test]
    fn a_cql_type_reads_as_its_name_and_not_as_the_crates_debug_output() {
        assert_eq!(cql_type_name("Native(Int)"), "int");
        assert_eq!(cql_type_name("Native(Text)"), "text");
        assert_eq!(cql_type_name("List(Native(Int))"), "list(native(int))");
    }

    #[test]
    fn a_keyspace_with_a_quote_in_it_cannot_break_the_statement() {
        assert_eq!(quote(r#"we"ird"#), r#""we""ird""#);
    }

    #[test]
    fn a_timestamp_is_a_moment_not_a_bare_number() {
        // 2026-01-02T03:04:05Z in milliseconds
        let millis = 1_767_323_045_000i64;
        let text = cell(Some(&CqlValue::Timestamp(scylla::value::CqlTimestamp(millis))));
        assert_eq!(text, json!("2026-01-02 03:04:05.000"));
    }
}
