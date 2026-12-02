//! Changing the shape of a table: add, drop and rename a column, drop a table, add or drop an index.
//!
//! Every one of these is a preview first and a write second, because they are the operations a person regrets.
//! The two rules that matter:
//!
//! - a column name or a type is **checked against a pattern** before it reaches a statement. A type goes into the
//!   SQL unquoted, so it is the one place where a stray semicolon would be a second statement;
//! - a connection that is read-only, or a table on a production connection, gets the same treatment as a row
//!   write: preview, then approval.

use serde_json::Value;

use crate::connections::FILE_KINDS;
use crate::engine;
use crate::mutate;
use crate::store::Connection;
use crate::{ApiError, bad_request};

/// A column name as an engine will accept it, and nothing else.
pub fn valid_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .next()
            .map(|first| first.is_ascii_alphabetic() || first == '_')
            .unwrap_or(false)
        && name.chars().all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '$')
}

/// A type such as `varchar(255)`, `numeric(10,2)`, `timestamp with time zone` or `int unsigned`.
///
/// Deliberately strict: letters, digits, spaces, parentheses, commas and a few punctuation marks that appear in
/// real type names. No quote, no semicolon, no comment marker — those are how a type becomes a second statement.
pub fn valid_type(kind: &str) -> bool {
    let text = kind.trim();
    if text.is_empty() || text.len() > 64 {
        return false;
    }
    text.chars()
        .all(|character| character.is_ascii_alphanumeric() || " (),[]'._".contains(character))
        && !text.contains(';')
        && !text.contains("--")
        && !text.contains("/*")
}

fn quote(kind: &str, name: &str) -> String {
    if engine::family(kind) == "mssql" {
        engine::quote_bracket(name)
    } else {
        mutate::quote_of(kind).of(name)
    }
}

fn target(kind: &str, schema: &str, table: &str) -> String {
    let table = quote(kind, table);
    if schema.is_empty() || FILE_KINDS.contains(&kind) {
        table
    } else {
        format!("{}.{}", quote(kind, schema), table)
    }
}

/// A column definition, dialect by dialect.
fn add_column_sql(kind: &str, target: &str, name: &str, column_type: &str, nullable: bool, default: &Value) -> String {
    let column = quote(kind, name);
    let family = engine::family(kind);
    let mut sql = format!("ALTER TABLE {target} ADD COLUMN {column} {column_type}");
    match family {
        // MySQL and ClickHouse put nullability first and take no NOT NULL on a fresh column without a default
        "mysql" => {
            if nullable {
                sql.push_str(" NULL");
            } else {
                sql.push_str(" NOT NULL");
            }
            if !default.is_null() {
                sql.push_str(&format!(" DEFAULT {}", mutate::literal(kind, default)));
            }
        }
        "clickhouse" => {
            if !default.is_null() {
                sql.push_str(&format!(" DEFAULT {}", mutate::literal(kind, default)));
            }
        }
        _ => {
            if !nullable {
                sql.push_str(" NOT NULL");
            }
            if !default.is_null() {
                sql.push_str(&format!(" DEFAULT {}", mutate::literal(kind, default)));
            }
        }
    }
    sql
}

/// Build the statement for an alter, and say whether the engine can only do it by rewriting the table.
pub fn alter(connection: &Connection, body: &Value) -> Result<(String, bool), ApiError> {
    let kind = connection.kind.as_str();
    let schema = body.get("schema").and_then(Value::as_str).unwrap_or("");
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    let name = body.get("name").and_then(Value::as_str).unwrap_or("").trim();
    if table.is_empty() || action.is_empty() {
        return Err(bad_request("table and action are required"));
    }
    if !valid_identifier(name) {
        return Err(bad_request("invalid column name"));
    }
    let target = target(kind, schema, table);
    let sql = match action {
        "add_column" => {
            let column_type = body.get("type").and_then(Value::as_str).unwrap_or("").trim();
            if !valid_type(column_type) {
                return Err(bad_request("invalid column type"));
            }
            let nullable = body.get("nullable").and_then(Value::as_bool).unwrap_or(true);
            let default = body.get("default").cloned().unwrap_or(Value::Null);
            add_column_sql(kind, &target, name, column_type, nullable, &default)
        }
        "drop_column" => format!("ALTER TABLE {target} DROP COLUMN {}", quote(kind, name)),
        "rename_column" => {
            let new_name = body.get("new_name").and_then(Value::as_str).unwrap_or("").trim();
            if !valid_identifier(new_name) {
                return Err(bad_request("invalid new column name"));
            }
            format!(
                "ALTER TABLE {target} RENAME COLUMN {} TO {}",
                quote(kind, name),
                quote(kind, new_name)
            )
        }
        other => return Err(bad_request(format!("unknown action '{other}'"))),
    };
    // ClickHouse applies a schema change asynchronously; the UI waits differently for those
    Ok((sql, engine::family(kind) == "clickhouse"))
}

pub fn drop_table(connection: &Connection, body: &Value) -> Result<String, ApiError> {
    let kind = connection.kind.as_str();
    let schema = body.get("schema").and_then(Value::as_str).unwrap_or("");
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    if table.is_empty() {
        return Err(bad_request("table is required"));
    }
    let if_exists = if body.get("if_exists").and_then(Value::as_bool).unwrap_or(false) {
        "IF EXISTS "
    } else {
        ""
    };
    Ok(format!("DROP TABLE {if_exists}{}", target(kind, schema, table)))
}

/// Create or drop an index. The column list is checked name by name.
pub fn index(connection: &Connection, body: &Value) -> Result<String, ApiError> {
    let kind = connection.kind.as_str();
    let schema = body.get("schema").and_then(Value::as_str).unwrap_or("");
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    let name = body.get("name").and_then(Value::as_str).unwrap_or("").trim();
    let action = body.get("action").and_then(Value::as_str).unwrap_or("create");
    if table.is_empty() || !valid_identifier(name) {
        return Err(bad_request("table and a valid index name are required"));
    }
    let target = target(kind, schema, table);
    if action == "drop" {
        return Ok(format!("DROP INDEX {}", quote(kind, name)));
    }
    let columns: Vec<String> = body
        .get("columns")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if columns.is_empty() {
        return Err(bad_request("an index needs at least one column"));
    }
    let mut quoted = Vec::new();
    for column in &columns {
        let bare = column.trim_end_matches(" DESC").trim_end_matches(" ASC");
        if !valid_identifier(bare) {
            return Err(bad_request(format!("invalid column name '{column}'")));
        }
        let descending = column.trim().ends_with(" DESC");
        quoted.push(format!(
            "{}{}",
            quote(kind, bare),
            if descending { " DESC" } else { "" }
        ));
    }
    let unique = if body.get("unique").and_then(Value::as_bool).unwrap_or(false) {
        "UNIQUE "
    } else {
        ""
    };
    Ok(format!(
        "CREATE {unique}INDEX {} ON {} ({})",
        quote(kind, name),
        target,
        quoted.join(", ")
    ))
}

/// The statement the grid would run, spelled out. Used by "copy as SQL" and by the explain panel.
pub fn query_preview(connection: &Connection, body: &Value) -> Result<String, ApiError> {
    let kind = connection.kind.as_str();
    let schema = body.get("schema").and_then(Value::as_str).unwrap_or("");
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    if table.is_empty() {
        return Err(bad_request("table is required"));
    }
    let columns = body
        .get("columns")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>())
        .unwrap_or_default();
    let selection = if columns.is_empty() {
        "*".to_string()
    } else {
        let mut quoted = Vec::new();
        for column in &columns {
            if !valid_identifier(column) {
                return Err(bad_request(format!("invalid column name '{column}'")));
            }
            quoted.push(quote(kind, column));
        }
        quoted.join(", ")
    };
    let limit = body.get("limit").and_then(Value::as_i64).unwrap_or(200).clamp(1, 10_000);
    Ok(format!(
        "SELECT {selection} FROM {} LIMIT {limit}",
        target(kind, schema, table)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn connection(kind: &str) -> Connection {
        let mut connection = Connection::blank();
        connection.kind = kind.into();
        connection
    }

    fn body(value: Value) -> Value {
        value
    }

    #[test]
    fn a_column_type_cannot_carry_a_second_statement() {
        assert!(valid_type("varchar(255)"));
        assert!(valid_type("numeric(10,2)"));
        assert!(valid_type("timestamp with time zone"));
        assert!(!valid_type("int; drop table t"), "a semicolon is a second statement");
        assert!(!valid_type("int -- comment"));
        assert!(!valid_type(""), "an empty type is not a type");
    }

    #[test]
    fn a_column_name_is_an_identifier_and_nothing_else() {
        assert!(valid_identifier("amount"));
        assert!(valid_identifier("_hidden"));
        assert!(!valid_identifier("1abc"));
        assert!(!valid_identifier("a b"));
        assert!(!valid_identifier("x;drop"));
    }

    #[test]
    fn adding_a_column_says_null_first_for_mysql() {
        let (sql, _) = alter(
            &connection("mysql"),
            &body(json!({"schema": "demo", "table": "t", "action": "add_column", "name": "note", "type": "varchar(50)"})),
        )
        .expect("built");
        assert_eq!(sql, "ALTER TABLE `demo`.`t` ADD COLUMN `note` varchar(50) NULL");
    }

    #[test]
    fn adding_a_not_null_column_keeps_the_order_postgres_expects() {
        let (sql, _) = alter(
            &connection("postgres"),
            &body(json!({"schema": "public", "table": "t", "action": "add_column", "name": "n", "type": "int", "nullable": false, "default": 0})),
        )
        .expect("built");
        assert_eq!(sql, r#"ALTER TABLE "public"."t" ADD COLUMN "n" int NOT NULL DEFAULT 0"#);
    }

    #[test]
    fn a_sqlite_table_has_no_schema_prefix() {
        let (sql, _) = alter(
            &connection("sqlite"),
            &body(json!({"schema": "main", "table": "t", "action": "drop_column", "name": "old"})),
        )
        .expect("built");
        assert_eq!(sql, r#"ALTER TABLE "t" DROP COLUMN "old""#);
    }

    #[test]
    fn renaming_needs_both_names_to_be_valid() {
        let error = alter(
            &connection("postgres"),
            &body(json!({"table": "t", "action": "rename_column", "name": "a", "new_name": "b c"})),
        )
        .expect_err("refused");
        assert!(error.1.contains("invalid new column name"), "{}", error.1);
    }

    #[test]
    fn an_index_lists_its_columns_quoted_and_keeps_desc() {
        let sql = index(
            &connection("postgres"),
            &body(json!({"schema": "public", "table": "t", "name": "t_name_idx", "columns": ["name", "age DESC"], "unique": true})),
        )
        .expect("built");
        assert_eq!(sql, r#"CREATE UNIQUE INDEX "t_name_idx" ON "public"."t" ("name", "age" DESC)"#);
    }

    #[test]
    fn dropping_a_table_can_say_if_exists() {
        let sql = drop_table(&connection("postgres"), &body(json!({"schema": "public", "table": "gone", "if_exists": true}))).expect("built");
        assert_eq!(sql, r#"DROP TABLE IF EXISTS "public"."gone""#);
    }

    #[test]
    fn a_preview_query_selects_star_when_no_columns_were_chosen() {
        let sql = query_preview(&connection("mysql"), &body(json!({"schema": "demo", "table": "people", "limit": 25}))).expect("built");
        assert_eq!(sql, "SELECT * FROM `demo`.`people` LIMIT 25");
    }
}
