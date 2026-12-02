//! Writing rows: insert, update, delete, bulk delete and CSV import — with a preview, an approval for
//! production connections, and an audit line either way.
//!
//! The shape of every one of these is the same, because the UI treats them the same: post with `preview: true`
//! and get the exact statement back without running it; post again (with an `approval_id` when the connection is
//! production) and it runs. That is why the builders and the runner live together here.

use serde_json::{Value, json};

use crate::engine::{self, Quote};
use crate::store::Connection;
use crate::{ApiError, bad_request};


/// The quoting style of an engine family.
pub fn quote_of(kind: &str) -> Quote {
    match engine::family(kind) {
        "mysql" | "clickhouse" => Quote::Backtick,
        _ => Quote::Double,
    }
}

/// SQL Server's own bracket quoting.
fn ident(kind: &str, name: &str) -> String {
    if engine::family(kind) == "mssql" {
        crate::engine::quote_bracket(name)
    } else {
        quote_of(kind).of(name)
    }
}

/// The table name as this engine wants it written.
pub fn target_for(connection: &Connection, schema: &str, table: &str) -> String {
    target(&connection.kind, schema, table)
}

fn target(kind: &str, schema: &str, table: &str) -> String {
    let table = ident(kind, table);
    if schema.is_empty() || engine::family(kind) == "sqlite" || engine::family(kind) == "duckdb" {
        table
    } else {
        format!("{}.{}", ident(kind, schema), table)
    }
}

/// A JSON value as the literal that engine expects.
pub fn literal(kind: &str, value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_string(),
        Value::Bool(flag) => {
            if engine::family(kind) == "mssql" {
                if *flag { "1" } else { "0" }.to_string()
            } else {
                if *flag { "TRUE" } else { "FALSE" }.to_string()
            }
        }
        Value::Number(number) => number.to_string(),
        Value::String(text) => {
            let escaped = match engine::family(kind) {
                // MySQL and ClickHouse treat a backslash as an escape character inside a quoted string
                "mysql" | "clickhouse" => text.replace('\\', "\\\\").replace('\'', "''"),
                _ => text.replace('\'', "''"),
            };
            format!("'{escaped}'")
        }
        other => {
            let text = other.to_string();
            format!("'{}'", text.replace('\'', "''"))
        }
    }
}

fn pairs(kind: &str, map: &serde_json::Map<String, Value>) -> Vec<String> {
    map.iter()
        .map(|(column, value)| format!("{} = {}", ident(kind, column), literal(kind, value)))
        .collect()
}

/// `WHERE` from the primary key the grid sent.
fn where_pk(kind: &str, pk: &serde_json::Map<String, Value>) -> Result<String, ApiError> {
    if pk.is_empty() {
        return Err(bad_request("the row has no primary key to identify it by"));
    }
    let mut parts = Vec::new();
    for (column, value) in pk {
        parts.push(if value.is_null() {
            format!("{} IS NULL", ident(kind, column))
        } else {
            format!("{} = {}", ident(kind, column), literal(kind, value))
        });
    }
    Ok(parts.join(" AND "))
}

pub fn build_insert(
    connection: &Connection,
    schema: &str,
    table: &str,
    values: &serde_json::Map<String, Value>,
) -> Result<String, ApiError> {
    if values.is_empty() {
        return Err(bad_request("no values to insert"));
    }
    let kind = &connection.kind;
    let columns = values.keys().map(|column| ident(kind, column)).collect::<Vec<_>>().join(", ");
    let literals = values.values().map(|value| literal(kind, value)).collect::<Vec<_>>().join(", ");
    Ok(format!(
        "INSERT INTO {} ({columns}) VALUES ({literals})",
        target(kind, schema, table)
    ))
}

pub fn build_update(
    connection: &Connection,
    schema: &str,
    table: &str,
    pk: &serde_json::Map<String, Value>,
    changes: &serde_json::Map<String, Value>,
) -> Result<String, ApiError> {
    if changes.is_empty() {
        return Err(bad_request("no changes to write"));
    }
    let kind = &connection.kind;
    Ok(format!(
        "UPDATE {} SET {} WHERE {}",
        target(kind, schema, table),
        pairs(kind, changes).join(", "),
        where_pk(kind, pk)?
    ))
}

pub fn build_delete(
    connection: &Connection,
    schema: &str,
    table: &str,
    pk: &serde_json::Map<String, Value>,
) -> Result<String, ApiError> {
    let kind = &connection.kind;
    Ok(format!("DELETE FROM {} WHERE {}", target(kind, schema, table), where_pk(kind, pk)?))
}

/// Several rows in one statement, chunked so a statement does not grow past what an engine will parse.
pub fn build_insert_many(
    connection: &Connection,
    schema: &str,
    table: &str,
    columns: &[String],
    rows: &[Vec<Value>],
) -> Result<Vec<String>, ApiError> {
    if columns.is_empty() || rows.is_empty() {
        return Err(bad_request("columns and rows are required"));
    }
    let kind = &connection.kind;
    let names = columns.iter().map(|column| ident(kind, column)).collect::<Vec<_>>().join(", ");
    let mut statements = Vec::new();
    for chunk in rows.chunks(200) {
        let tuples = chunk
            .iter()
            .map(|row| {
                let values = row.iter().map(|value| literal(kind, value)).collect::<Vec<_>>().join(", ");
                format!("({values})")
            })
            .collect::<Vec<_>>()
            .join(", ");
        statements.push(format!("INSERT INTO {} ({names}) VALUES {tuples}", target(kind, schema, table)));
    }
    Ok(statements)
}

/// A production connection needs an approval that names *this* statement, and it is spent by running it.
pub fn require_approval(connection: &Connection, body: &Value, sql: &str, data_dir: &std::path::Path) -> Result<(), ApiError> {
    if !connection.production {
        return Ok(());
    }
    let approval_id = body.get("approval_id").and_then(Value::as_str).unwrap_or("");
    if approval_id.is_empty() {
        return Err(ApiError(
            axum::http::StatusCode::FORBIDDEN,
            "approval_required: this production write needs an approval".to_string(),
        ));
    }
    let digest = crate::approvals::digest(&connection.id, sql);
    crate::approvals::queue_consume(data_dir, approval_id, &connection.id, &digest).map_err(|reason| {
        ApiError(axum::http::StatusCode::FORBIDDEN, format!("approval_invalid: {reason}"))
    })
}

/// Run one statement and write the audit line. An error is audited too: the attempt is the thing worth knowing.
pub async fn run_statement(
    connection: &Connection,
    database: &str,
    statement: &str,
    action: &str,
    data_dir: &std::path::Path,
) -> Result<(), ApiError> {
    let audit_path = data_dir.join("audit.log");
    match engine::run(connection, database, statement, 0).await {
        Ok(page) => {
            let _ = crate::approvals::audit(
                &audit_path,
                crate::approvals::audit_entry(&connection.id, statement, action, Some(page.rows.len()), ""),
            );
            Ok(())
        }
        Err(error) => {
            let _ = crate::approvals::audit(
                &audit_path,
                crate::approvals::audit_entry(&connection.id, statement, &format!("{action}-failed"), None, &error.1),
            );
            Err(ApiError(error.0, error.1))
        }
    }
}

/// The preview every mutation answers with before it runs.
pub fn preview(statement: &str) -> Value {
    json!({ "ok": true, "preview": true, "sql": format!("{statement};") })
}

/// Mongo has no SQL: a document change is its own shape.
pub fn mongo_filter(filter: &serde_json::Map<String, Value>) -> Result<(), ApiError> {
    if filter.is_empty() {
        return Err(bad_request("a document change needs a filter: an empty one would touch every document"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn connection(kind: &str, production: bool) -> Connection {
        Connection {
            id: "c1".into(),
            name: "t".into(),
            kind: kind.into(),
            host: "127.0.0.1".into(),
            port: 1,
            dbname: "db".into(),
            user: "u".into(),
            password: None,
            password_enc: String::new(),
            sslmode: "prefer".into(),
            readonly: false,
            production,
            ..Connection::blank()
        }
    }

    fn map(value: Value) -> serde_json::Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn an_insert_quotes_identifiers_and_escapes_the_values() {
        let sql = build_insert(&connection("postgres", false), "public", "people", &map(json!({"name": "Siti's", "age": 28})))
            .expect("built");
        assert!(sql.starts_with(r#"INSERT INTO "public"."people""#), "{sql}");
        assert!(sql.contains("'Siti''s'"), "an apostrophe is doubled: {sql}");
        assert!(sql.contains("28"), "a number is not quoted: {sql}");
    }

    #[test]
    fn a_backslash_is_escaped_for_the_engines_that_treat_it_as_one() {
        let mysql = literal("mysql", &json!(r"C:\temp"));
        assert_eq!(mysql, r"'C:\\temp'");
        let postgres = literal("postgres", &json!(r"C:\temp"));
        assert_eq!(postgres, r"'C:\temp'", "PostgreSQL does not need it doubled");
    }

    #[test]
    fn an_update_needs_a_primary_key_and_says_so() {
        let error = build_update(&connection("postgres", false), "public", "people", &map(json!({})), &map(json!({"a": 1})))
            .expect_err("refused");
        assert!(error.1.contains("primary key"), "{}", error.1);
    }

    #[test]
    fn a_null_primary_key_part_becomes_is_null_not_equals_null() {
        let sql = build_delete(&connection("postgres", false), "public", "t", &map(json!({"a": 1, "b": null}))).expect("built");
        assert!(sql.contains(r#""b" IS NULL"#), "{sql}");
        assert!(sql.contains(r#""a" = 1"#), "{sql}");
    }

    #[test]
    fn sql_server_gets_its_own_brackets_and_booleans() {
        let sql = build_insert(&connection("mssql", false), "dbo", "t", &map(json!({"flag": true}))).expect("built");
        assert!(sql.contains("[dbo].[t]"), "{sql}");
        assert!(sql.contains("1"), "SQL Server has no TRUE literal: {sql}");
    }

    #[test]
    fn an_import_is_chunked_instead_of_one_enormous_statement() {
        let rows: Vec<Vec<Value>> = (0..450).map(|index| vec![json!(index)]).collect();
        let statements = build_insert_many(&connection("postgres", false), "public", "t", &["id".to_string()], &rows).expect("built");
        assert_eq!(statements.len(), 3, "450 rows in chunks of 200");
    }

    #[test]
    fn a_production_write_without_an_approval_is_refused_before_anything_runs() {
        let dir = tempfile::tempdir().expect("temp");
        let error = require_approval(&connection("postgres", true), &json!({}), "delete from t", dir.path()).expect_err("refused");
        assert!(error.1.contains("approval_required"), "{}", error.1);
    }

    #[test]
    fn a_non_production_write_needs_no_approval() {
        let dir = tempfile::tempdir().expect("temp");
        assert!(require_approval(&connection("postgres", false), &json!({}), "delete from t", dir.path()).is_ok());
    }

    #[test]
    fn an_empty_mongo_filter_is_refused_because_it_would_match_everything() {
        assert!(mongo_filter(&map(json!({}))).is_err());
        assert!(mongo_filter(&map(json!({"_id": "x"}))).is_ok());
    }
}
