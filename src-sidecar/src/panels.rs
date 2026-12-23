//! The read-only side panels: what the server is doing, what a table's DDL and indexes are, what a Redis key
//! holds, and which database is which WordPress site.
//!
//! None of these change anything, and none of them pretend: an engine that cannot answer says why in a `note`
//! rather than an empty list that reads like "nothing is happening".

use serde_json::{Value, json};

use crate::engine;
use crate::store::Connection;
use crate::{ApiError, bad_request};

fn text(row: &[Value], index: usize) -> String {
    row.get(index).and_then(Value::as_str).unwrap_or("").to_string()
}

/// Running statements on the server, per engine. Empty list means the account cannot see them, which is
/// different from "nothing is running" — hence the note the caller adds.
pub async fn activity(connection: &Connection) -> Result<Value, ApiError> {
    let family = engine::family(&connection.kind);
    let (sql, note) = match family {
        "postgres" => (
            "SELECT pid, usename, application_name, client_addr::text, state, \
             EXTRACT(EPOCH FROM (now() - query_start))::int, left(query, 300) \
             FROM pg_stat_activity WHERE state <> 'idle' AND pid <> pg_backend_pid() \
             ORDER BY query_start NULLS LAST LIMIT 100",
            "Visibility depends on the account's privileges (pg_monitor or the same role).",
        ),
        "mysql" => (
            "SELECT ID, USER, HOST, DB, COMMAND, TIME, LEFT(INFO, 300) FROM information_schema.PROCESSLIST \
             WHERE COMMAND <> 'Sleep' ORDER BY TIME DESC LIMIT 100",
            "MySQL only shows other sessions to an account with PROCESS.",
        ),
        "mssql" => (
            "SELECT session_id, login_name, host_name, status, DB_NAME(database_id), \
             DATEDIFF(SECOND, last_request_start_time, GETDATE()), LEFT(COALESCE(CAST(sql_handle AS VARCHAR(4000)), ''), 300) \
             FROM sys.dm_exec_sessions WHERE is_user_process = 1 ORDER BY session_id",
            "Session visibility needs VIEW SERVER STATE.",
        ),
        "clickhouse" => (
            "SELECT query_id, user, address, elapsed, left(query, 300) FROM system.processes",
            "ClickHouse shows running queries only.",
        ),
        "mongodb" | "redis" | "elasticsearch" | "influxdb3" | "libsql" => ("", "This engine has no SQL session table."),
        "sqlite" | "duckdb" => ("", "A local file has no server sessions to monitor."),
        _ => ("", "This engine does not expose sessions."),
    };
    if sql.is_empty() {
        return Ok(json!({ "queries": [], "count": 0, "note": note }));
    }
    let page = engine::run(connection, &connection.dbname, sql, 100).await?;
    Ok(json!({ "queries": page.rows, "count": page.rows.len(), "note": note }))
}

/// The statements that would rebuild a table, as the server itself would print them.
pub async fn ddl(connection: &Connection, schema: &str, table: &str) -> Result<Value, ApiError> {
    if table.is_empty() {
        return Err(bad_request("table is required"));
    }
    let family = engine::family(&connection.kind);
    let sql = match family {
        "postgres" => format!(
            "SELECT 'CREATE TABLE ' || quote_ident(c.relname) || ' (' || string_agg(quote_ident(a.attname) || ' ' || \
             format_type(a.atttypid, a.atttypmod), ', ' ORDER BY a.attnum) || ');' \
             FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid \
             WHERE c.relname = {} AND a.attnum > 0 AND NOT a.attisdropped \
             GROUP BY c.relname",
            engine::quote_double(table)
        ),
        "mysql" => format!("SHOW CREATE TABLE {}.{}", engine::quote_backtick(schema), engine::quote_backtick(table)),
        "sqlite" | "duckdb" => format!(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = {}",
            engine::quote_double(table)
        ),
        "clickhouse" => format!("SHOW CREATE TABLE {}.{}", engine::quote_backtick(schema), engine::quote_backtick(table)),
        "mssql" => format!(
            "SELECT OBJECT_DEFINITION(OBJECT_ID('{}.{}'))",
            schema.replace('\'', "''"),
            table.replace('\'', "''")
        ),
        _ => return Ok(json!({ "ddl": "", "note": "This engine has no textual table definition." })),
    };
    let page = engine::run(connection, &connection.dbname, &sql, 5).await?;
    // MySQL answers with two columns (name, statement); everything else with one
    let text = page
        .rows
        .first()
        .map(|row| {
            if row.len() > 1 {
                text(row, row.len() - 1)
            } else {
                text(row, 0)
            }
        })
        .unwrap_or_default();
    Ok(json!({ "ddl": text }))
}

/// The index list for one PostgreSQL table.
///
/// Pulled out so a test can hold it: it used to say `x.indisunique && true`, which is JavaScript, not SQL — Postgres
/// answered `operator does not exist: boolean && boolean` and the panel showed "PostgreSQL: db error" with no
/// indexes. The schema filter went in at the same time: relname alone matches a table of the same name in another
/// schema. Both names are string literals, so they are single-quoted; "order" in double quotes is a column name.
fn postgres_index_sql(schema: &str, table: &str) -> String {
    let schema = if schema.is_empty() { "public" } else { schema };
    format!(
        "SELECT i.relname, pg_get_indexdef(x.indexrelid), x.indisunique \
         FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid JOIN pg_class t ON t.oid = x.indrelid \
         JOIN pg_namespace n ON n.oid = t.relnamespace \
         WHERE t.relname = {} AND n.nspname = {} ORDER BY i.relname",
        engine::quote_single(table),
        engine::quote_single(schema)
    )
}

/// Indexes on one table, with their columns.
pub async fn indexes(connection: &Connection, schema: &str, table: &str) -> Result<Value, ApiError> {
    if table.is_empty() {
        return Err(bad_request("table is required"));
    }
    let family = engine::family(&connection.kind);
    let sql = match family {
        "postgres" => postgres_index_sql(schema, table),
        "mysql" => format!(
            "SELECT INDEX_NAME, GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX), NOT NON_UNIQUE \
             FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} \
             GROUP BY INDEX_NAME, NON_UNIQUE ORDER BY INDEX_NAME",
            engine::quote_single(schema),
            engine::quote_single(table)
        ),
        "sqlite" | "duckdb" => format!(
            "SELECT name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name = {} ORDER BY name",
            engine::quote_double(table)
        ),
        "clickhouse" => format!(
            "SELECT name, expr, type FROM system.data_skipping_indices WHERE table = {}",
            engine::quote_single(table)
        ),
        _ => return Ok(json!({ "indexes": [], "note": "Index listing is not implemented for this engine." })),
    };
    let page = engine::run(connection, &connection.dbname, &sql, 200).await?;
    let indexes = page
        .rows
        .into_iter()
        .map(|row| {
            json!({
                "name": row.first().cloned().unwrap_or(Value::Null),
                "definition": row.get(1).cloned().unwrap_or(Value::Null),
                "unique": row.get(2).cloned().unwrap_or(Value::Null),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "indexes": indexes }))
}

/// A Redis key's type, size, and value — the panel behind double-clicking a key.
pub async fn redis_value(connection: &Connection, key: &str) -> Result<Value, ApiError> {
    if key.is_empty() {
        return Err(bad_request("key is required"));
    }
    if engine::family(&connection.kind) != "redis" {
        return Err(bad_request("this connection is not Redis"));
    }
    let quoted = engine::quote_double(key);
    let kind = engine::run(connection, &connection.dbname, &format!("TYPE {quoted}"), 1).await?;
    let key_type = kind.rows.first().map(|row| text(row, 0)).unwrap_or_default();
    let read = match key_type.as_str() {
        "string" => format!("GET {quoted}"),
        "list" => format!("LRANGE {quoted} 0 199"),
        "set" => format!("SMEMBERS {quoted}"),
        "zset" => format!("ZRANGE {quoted} 0 199 WITHSCORES"),
        "hash" => format!("HGETALL {quoted}"),
        "stream" => format!("XRANGE {quoted} - + COUNT 50"),
        "none" => return Ok(json!({ "key": key, "type": "none", "note": "That key does not exist." })),
        other => return Ok(json!({ "key": key, "type": other, "value": Value::Null })),
    };
    let page = engine::run(connection, &connection.dbname, &read, 200).await?;
    let ttl = engine::run(connection, &connection.dbname, &format!("TTL {quoted}"), 1).await?;
    Ok(json!({
        "key": key,
        "type": key_type,
        "value": page.rows,
        "columns": page.columns.iter().map(|column| column.name.clone()).collect::<Vec<_>>(),
        "ttl_seconds": ttl.rows.first().and_then(|row| row.first()).cloned().unwrap_or(Value::Null),
    }))
}

/// The stored routines, for the SQL editor's completion and quick-open. An engine with no catalogue of functions
/// says so instead of returning an empty list that reads like "this database has none".
pub async fn functions(connection: &Connection, database: &str) -> Result<Value, ApiError> {
    let family = engine::family(&connection.kind);
    let (sql, note) = match family {
        "postgres" => (
            "SELECT n.nspname, p.proname, pg_get_function_identity_arguments(p.oid) \
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2",
            "",
        ),
        "mysql" => (
            "SELECT ROUTINE_SCHEMA, ROUTINE_NAME, COALESCE(ROUTINE_TYPE, '') \
             FROM information_schema.ROUTINES ORDER BY 1, 2",
            "",
        ),
        "mssql" => (
            "SELECT SCHEMA_NAME(schema_id), name, type_desc FROM sys.objects \
             WHERE type IN ('FN', 'IF', 'TF', 'P') ORDER BY 1, 2",
            "",
        ),
        _ => ("", "This engine has no stored functions to list."),
    };
    if sql.is_empty() {
        return Ok(json!({ "functions": [], "note": note }));
    }
    let page = engine::run(connection, database, sql, 2000).await?;
    let functions = page
        .rows
        .into_iter()
        .map(|row| {
            json!({
                "schema": row.first().cloned().unwrap_or(Value::Null),
                "name": row.get(1).cloned().unwrap_or(Value::Null),
                "args": row.get(2).cloned().unwrap_or(Value::Null),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "functions": functions }))
}

/// Names for the database picker: a WordPress database gets its site's host, the rest stay as they are.
pub async fn database_hints(connection: &Connection) -> Result<Value, ApiError> {
    if engine::family(&connection.kind) != "mysql" {
        return Ok(json!({ "hints": {} }));
    }
    let list = engine::run(connection, &connection.dbname, "SHOW DATABASES", 200).await?;
    let system = ["information_schema", "performance_schema", "mysql", "sys"];
    let names = list
        .rows
        .iter()
        .map(|row| text(row, 0))
        .filter(|name| !name.is_empty() && !system.contains(&name.as_str()))
        .take(40)
        .collect::<Vec<_>>();

    let mut hints = serde_json::Map::new();
    for name in names {
        let find = format!(
            "SELECT table_name FROM information_schema.tables WHERE table_schema = {} \
             AND (table_name = 'options' OR table_name LIKE '%options') \
             ORDER BY CHAR_LENGTH(table_name), table_name LIMIT 1",
            engine::quote_single(&name)
        );
        let Ok(found) = engine::run(connection, &connection.dbname, &find, 1).await else {
            continue;
        };
        let Some(table) = found.rows.first().map(|row| text(row, 0)).filter(|t| !t.is_empty()) else {
            continue;
        };
        let read = format!(
            "SELECT option_value FROM {}.{} WHERE option_name IN ('siteurl', 'home') LIMIT 1",
            engine::quote_backtick(&name),
            engine::quote_backtick(&table)
        );
        let Ok(value) = engine::run(connection, &connection.dbname, &read, 1).await else {
            continue;
        };
        let url = value.rows.first().map(|row| text(row, 0)).unwrap_or_default();
        if url.is_empty() {
            continue;
        }
        let host = url
            .split("//")
            .nth(1)
            .unwrap_or(&url)
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
        if !host.is_empty() {
            hints.insert(name, json!(host));
        }
    }
    Ok(json!({ "hints": Value::Object(hints) }))
}

/// WordPress facts for the site panel: version, site URL, plugin and theme counts.
pub async fn wp_info(connection: &Connection, database: &str) -> Result<Value, ApiError> {
    if engine::family(&connection.kind) != "mysql" {
        return Ok(json!({ "wordpress": false }));
    }
    let db = if database.is_empty() { connection.dbname.clone() } else { database.to_string() };
    let options = format!("{}.wp_options", engine::quote_backtick(&db));
    let read = format!(
        "SELECT option_name, option_value FROM {options} WHERE option_name IN ('siteurl', 'home', 'blogname', 'db_version')"
    );
    let page = match engine::run(connection, &connection.dbname, &read, 10).await {
        Ok(page) => page,
        Err(_) => return Ok(json!({ "wordpress": false })),
    };
    let mut facts = serde_json::Map::new();
    for row in &page.rows {
        facts.insert(text(row, 0), json!(text(row, 1)));
    }
    if facts.is_empty() {
        return Ok(json!({ "wordpress": false }));
    }
    Ok(json!({
        "wordpress": true,
        "siteurl": facts.get("siteurl").cloned().unwrap_or(Value::Null),
        "home": facts.get("home").cloned().unwrap_or(Value::Null),
        "blogname": facts.get("blogname").cloned().unwrap_or(Value::Null),
        "db_version": facts.get("db_version").cloned().unwrap_or(Value::Null),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_file_says_it_has_no_sessions_instead_of_an_empty_table() {
        let mut connection = Connection::blank();
        connection.kind = "sqlite".into();
        let answer = tauri_block_on(activity(&connection)).expect("answered");
        assert_eq!(answer["count"], json!(0));
        assert!(
            answer["note"].as_str().unwrap_or_default().contains("local file"),
            "{}",
            answer["note"]
        );
    }

    #[test]
    fn hints_are_empty_for_every_engine_that_is_not_mysql() {
        let mut connection = Connection::blank();
        connection.kind = "postgres".into();
        let answer = tauri_block_on(database_hints(&connection)).expect("answered");
        assert_eq!(answer, json!({ "hints": {} }));
    }

    #[test]
    fn the_postgres_index_query_is_sql_and_names_the_schema() {
        let sql = postgres_index_sql("public", "settlement_notifications");
        assert!(!sql.contains("&&"), "JavaScript in SQL: {sql}");
        assert!(sql.contains("'settlement_notifications'"), "{sql}");
        assert!(sql.contains("n.nspname = 'public'"), "{sql}");
        assert!(postgres_index_sql("", "orders").contains("n.nspname = 'public'"), "empty schema is public");
    }

    /// The tests need to await; the runtime is the same one axum runs on.
    fn tauri_block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }
}
