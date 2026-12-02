//! Oracle, over OCI.
//!
//! There is no pure-Rust Oracle driver, and there is no Oracle wire protocol to speak instead: every client —
//! SQL*Plus, JDBC, Python's oracledb, this one — goes through Oracle's own client library. So this module links
//! the Oracle Instant Client, which is the same thing every other Oracle client does. Without it installed,
//! the error says exactly that rather than "connection refused".
//!
//! Oracle is also the engine where the catalogue is most verbose: `ALL_TABLES` and `ALL_TAB_COLUMNS` are where
//! SQL*Plus' `DESC` gets its answers, so that is where these answers come from.

use crate::{ApiError, ColumnOut, Page, TableOut, bad_request};

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

fn connect_string(host: &str, port: i64, service: &str) -> String {
    // an EZConnect string; a full descriptor in `host` is passed through untouched
    if host.contains('(') {
        return host.to_string();
    }
    if service.is_empty() {
        format!("{host}:{port}")
    } else {
        format!("{host}:{port}/{service}")
    }
}

fn session(
    host: &str,
    port: i64,
    user: &str,
    password: &str,
    service: &str,
) -> Result<oracle::Connection, ApiError> {
    let connect = connect_string(host, port, service);
    let user = if user.is_empty() { "system".to_string() } else { user.to_string() };
    oracle::Connection::connect(&user, password, &connect).map_err(|error| {
        let text = error.to_string();
        if text.to_lowercase().contains("instant client") || text.contains("DPI-1047") {
            // the one error worth spelling out: nothing else in the app needs a vendor client installed
            ApiError(
                axum::http::StatusCode::BAD_GATEWAY,
                format!(
                    "Oracle: the Oracle Instant Client is not installed on this machine (raw: {text}). Install \
                     Instant Client (basic) and reopen this connection."
                ),
            )
        } else {
            // ORA-12541 and friends mean different things; say which one it is
            bad_request(explain(&text))
        }
    })
}

fn text(row: &oracle::Row, index: usize) -> String {
    row.sql_values()
        .get(index)
        .map(|value| value.get::<String>().unwrap_or_default())
        .unwrap_or_default()
}

pub fn tree(
    host: &str,
    port: i64,
    user: &str,
    password: &str,
    service: &str,
) -> Result<Vec<TableOut>, ApiError> {
    let connection = session(host, port, user, password, service)?;
    let sql = "SELECT owner, table_name, 'table' FROM all_tables \
               WHERE owner NOT IN ('SYS','SYSTEM','XDB','MDSYS','CTXSYS','ORDSYS','DBSNMP','AUDSYS') \
               UNION ALL \
               SELECT owner, view_name, 'view' FROM all_views \
               WHERE owner NOT IN ('SYS','SYSTEM','XDB','MDSYS','CTXSYS','ORDSYS','DBSNMP','AUDSYS') \
               ORDER BY 1, 2";
    let rows = connection.query(sql, &[]).map_err(|error| internal("Oracle", error))?;
    let mut tables = Vec::new();
    for row in rows {
        let row = row.map_err(|error| internal("Oracle", error))?;
        tables.push(TableOut {
            schema: text(&row, 0),
            name: text(&row, 1),
            kind: text(&row, 2),
            est_rows: 0,
        });
    }
    Ok(tables)
}

pub fn columns(
    host: &str,
    port: i64,
    user: &str,
    password: &str,
    service: &str,
    schema: &str,
    table: &str,
) -> Result<Vec<ColumnOut>, ApiError> {
    let connection = session(host, port, user, password, service)?;
    let sql = "SELECT column_name, data_type || CASE WHEN data_length > 0 AND data_type LIKE '%CHAR%' \
               THEN '(' || data_length || ')' ELSE '' END \
               FROM all_tab_columns WHERE owner = :1 AND table_name = :2 ORDER BY column_id";
    let rows = connection
        .query(sql, &[&schema.to_uppercase(), &table.to_uppercase()])
        .map_err(|error| internal("Oracle", error))?;
    let mut columns = Vec::new();
    for row in rows {
        let row = row.map_err(|error| internal("Oracle", error))?;
        columns.push(ColumnOut { name: text(&row, 0), kind: text(&row, 1) });
    }
    Ok(columns)
}

pub fn rows(
    host: &str,
    port: i64,
    user: &str,
    password: &str,
    service: &str,
    schema: &str,
    table: &str,
    limit: i64,
    offset: i64,
) -> Result<Page, ApiError> {
    // Oracle 12c and later can page; `OFFSET … FETCH NEXT` is the syntax the server itself documents
    let sql = format!(
        "SELECT * FROM {}.{} ORDER BY 1 OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
        quote(schema),
        quote(table),
        offset.max(0),
        limit.clamp(1, 10_000) + 1
    );
    let mut page = query(host, port, user, password, service, &sql, limit)?;
    if page.columns.is_empty() {
        // an empty table has no row to carry the metadata; the catalogue still knows the columns
        page.columns = columns(host, port, user, password, service, schema, table)?;
    }
    Ok(page)
}

pub fn query(
    host: &str,
    port: i64,
    user: &str,
    password: &str,
    service: &str,
    sql: &str,
    limit: i64,
) -> Result<Page, ApiError> {
    let connection = session(host, port, user, password, service)?;
    let rows = connection
        .query(sql, &[])
        .map_err(|error| bad_request(explain(&error.to_string())))?;
    let mut columns: Vec<ColumnOut> = Vec::new();
    let mut out: Vec<Vec<serde_json::Value>> = Vec::new();
    for row in rows {
        let row = row.map_err(|error| internal("Oracle", error))?;
        if columns.is_empty() {
            // the row carries the statement's own column metadata; a Statement does not expose it
            columns = row
                .column_info()
                .iter()
                .map(|info| ColumnOut {
                    name: info.name().to_string(),
                    kind: info.oracle_type().to_string(),
                })
                .collect();
        }
        out.push(
            (0..columns.len())
                .map(|index| match row.sql_values().get(index) {
                    None => serde_json::Value::Null,
                    // every value as text: Oracle's NUMBER has more precision than f64, and text loses none
                    Some(value) => serde_json::json!(value.get::<String>().unwrap_or_default()),
                })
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

fn quote(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The name of the one error a user can act on without reading Oracle's documentation.
pub fn explain(error: &str) -> String {
    let lower = error.to_lowercase();
    if lower.contains("ora-12541") {
        return "Oracle: nothing is listening on that host and port (ORA-12541)".to_string();
    }
    if lower.contains("ora-01017") {
        return "Oracle: the user name or password is wrong (ORA-01017)".to_string();
    }
    if lower.contains("ora-12514") {
        return "Oracle: the listener is there but has no such service (ORA-12514)".to_string();
    }
    if lower.contains("dpi-1047") {
        return bad_request("Oracle: the Instant Client library could not be loaded (DPI-1047)").1;
    }
    format!("Oracle: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ezconnect_string_is_host_port_and_service() {
        assert_eq!(connect_string("db.example.com", 1521, "FREEPDB1"), "db.example.com:1521/FREEPDB1");
        assert_eq!(connect_string("db.example.com", 1521, ""), "db.example.com:1521");
    }

    #[test]
    fn a_full_descriptor_is_left_alone() {
        let descriptor = "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=h)(PORT=1521)))";
        assert_eq!(connect_string(descriptor, 1521, "X"), descriptor);
    }

    #[test]
    fn the_errors_worth_naming_are_named() {
        assert!(explain("ORA-12541: TNS:no listener").contains("nothing is listening"));
        assert!(explain("ORA-01017: invalid username/password").contains("wrong"));
        assert!(explain("ORA-12514: TNS:no service").contains("no such service"));
        assert!(explain("something else").starts_with("Oracle: something else"));
    }

    #[test]
    fn an_identifier_with_a_quote_in_it_cannot_break_the_statement() {
        assert_eq!(quote(r#"we"ird"#), r#""we""ird""#);
        assert_eq!(quote(""), "");
    }
}
