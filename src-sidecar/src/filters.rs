//! The grid's filters, as SQL.
//!
//! The window sends up to eight filters, each either a column/op/value row or a raw expression. The Python
//! backend built these clauses per dialect; this is the Rust port of that rule. The clause is appended to the
//! same `SELECT * FROM ...` the row reader already uses, so a filter cannot change which table is read.

use serde_json::{Value, json};

use crate::store::Connection;
use crate::{ApiError, bad_request};

/// The SQL dialect a connection actually speaks. A gateway's transport (`mcp`/`http`) says nothing about the
/// dialect, so the connection's own dialect field is the one that matters.
pub fn dialect_for(connection: &Connection) -> &str {
    match connection.kind.as_str() {
        "mcp" => {
            if connection.mcp_dialect.trim().is_empty() {
                "postgres"
            } else {
                connection.mcp_dialect.as_str()
            }
        }
        "http" => {
            if connection.http_dialect.trim().is_empty() {
                "postgres"
            } else {
                connection.http_dialect.as_str()
            }
        }
        other => other,
    }
}

fn quote(dialect: &str, name: &str) -> String {
    match dialect.to_ascii_lowercase().as_str() {
        "mysql" | "mariadb" | "clickhouse" => format!("`{}`", name.replace('`', "``")),
        "mssql" | "sqlserver" => format!("[{}]", name.replace(']', "]]")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

fn literal(dialect: &str, value: &str) -> String {
    let escaped = match dialect.to_ascii_lowercase().as_str() {
        "mysql" | "mariadb" | "clickhouse" => value.replace('\\', "\\\\").replace('\'', "''"),
        _ => value.replace('\'', "''"),
    };
    format!("'{escaped}'")
}

/// `in` takes a comma-separated list, optionally wrapped in parentheses. Quotes around a value are a visual
/// affordance, not part of the value: `('Ali', 'Siti')` and `Ali, Siti` mean the same list.
fn in_values(raw: &str) -> Vec<String> {
    raw.trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split(',')
        .map(|value| value.trim().trim_matches('\'').trim_matches('"').to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

fn like_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

/// One WHERE clause for the grid, or an empty string when no filter is usable.
pub fn where_clause(dialect: &str, filters: &[Value]) -> Result<String, ApiError> {
    let dialect = dialect.to_ascii_lowercase();
    let mut clauses: Vec<String> = Vec::new();
    for item in filters.iter().take(8) {
        let Some(object) = item.as_object() else { continue };
        if object.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let raw = object.get("raw").and_then(Value::as_str).unwrap_or("").trim();
        let mode = object.get("mode").and_then(Value::as_str).unwrap_or("");
        let column = object.get("column").and_then(Value::as_str).unwrap_or("").trim();
        if mode == "raw" || (!raw.is_empty() && column.is_empty()) {
            let fragment = raw.trim_end_matches(';').trim();
            if fragment.is_empty() {
                continue;
            }
            if fragment.contains(';') || fragment.contains('\0') {
                return Err(bad_request("a raw filter must be one SQL expression"));
            }
            clauses.push(format!("({fragment})"));
            continue;
        }
        if column.is_empty() {
            continue;
        }
        let mut op = object.get("op").and_then(Value::as_str).unwrap_or("eq").trim().to_ascii_lowercase();
        let mut insensitive = object.get("insensitive").and_then(Value::as_bool).unwrap_or(true);
        if let Some(base) = op.strip_suffix("_cs") {
            op = base.to_string();
            insensitive = false;
        }
        let target = quote(&dialect, column);
        let value = text(object.get("value"));
        if op != "isnull" && op != "notnull" && value.is_empty() {
            continue;
        }
        match op.as_str() {
            "isnull" => clauses.push(format!("{target} IS NULL")),
            "notnull" => clauses.push(format!("{target} IS NOT NULL")),
            "contains" | "startswith" | "endswith" => {
                let escaped = like_escape(&value);
                let pattern = match op.as_str() {
                    "contains" => format!("%{escaped}%"),
                    "startswith" => format!("{escaped}%"),
                    _ => format!("%{escaped}"),
                };
                clauses.push(text_match(&dialect, &target, &op, &value, &pattern, insensitive)?);
            }
            "in" | "notin" => {
                let values = in_values(&value);
                if values.is_empty() {
                    continue;
                }
                let list = values
                    .iter()
                    .map(|value| literal(&dialect, value))
                    .collect::<Vec<_>>()
                    .join(", ");
                let operator = if op == "in" { "IN" } else { "NOT IN" };
                clauses.push(format!("{target} {operator} ({list})"));
            }
            "eq" | "neq" | "gt" | "lt" | "gte" | "lte" => {
                let compare = match op.as_str() {
                    "neq" => "<>",
                    "gt" => ">",
                    "lt" => "<",
                    "gte" => ">=",
                    "lte" => "<=",
                    _ => "=",
                };
                clauses.push(format!("{target} {compare} {}", literal(&dialect, &value)));
            }
            _ => clauses.push(format!("{target} = {}", literal(&dialect, &value))),
        }
    }
    Ok(clauses.join(" AND "))
}

fn text_match(
    dialect: &str,
    target: &str,
    op: &str,
    value: &str,
    pattern: &str,
    insensitive: bool,
) -> Result<String, ApiError> {
    let lit = literal(dialect, value);
    let pat = literal(dialect, pattern);
    match dialect {
        "postgres" | "postgresql" | "duckdb" => {
            let operator = if insensitive { "ILIKE" } else { "LIKE" };
            Ok(format!("CAST({target} AS TEXT) {operator} {pat}"))
        }
        "sqlite" => {
            let cast = format!("CAST({target} AS TEXT)");
            let left = if insensitive { format!("lower({cast})") } else { cast };
            let right = if insensitive {
                format!("lower({lit})")
            } else {
                lit
            };
            match op {
                "contains" => Ok(format!("instr({left}, {right}) > 0")),
                "startswith" => Ok(format!(
                    "{} = {right}",
                    if insensitive {
                        format!("lower(substr({left}, 1, length({right})))")
                    } else {
                        format!("substr({left}, 1, length({right}))")
                    }
                )),
                _ => Ok(format!(
                    "{} = {right}",
                    if insensitive {
                        format!("lower(substr({left}, -length({right})))")
                    } else {
                        format!("substr({left}, -length({right}))")
                    }
                )),
            }
        }
        "mssql" | "sqlserver" => {
            let collate = if insensitive {
                " COLLATE Latin1_General_100_CI_AS"
            } else {
                " COLLATE Latin1_General_100_CS_AS"
            };
            Ok(format!("CAST({target} AS nvarchar(max)){collate} LIKE {pat}"))
        }
        "mysql" | "mariadb" => {
            if insensitive {
                Ok(format!(
                    "LOWER(CAST({target} AS CHAR)) LIKE LOWER({pat})"
                ))
            } else {
                Ok(format!("CAST({target} AS CHAR) LIKE BINARY {pat}"))
            }
        }
        "clickhouse" => match op {
            "contains" => {
                let function = if insensitive {
                    "positionCaseInsensitiveUTF8"
                } else {
                    "positionCaseSensitiveUTF8"
                };
                Ok(format!("{function}(toString({target}), {lit}) > 0"))
            }
            "startswith" => {
                if insensitive {
                    Ok(format!(
                        "positionCaseInsensitiveUTF8(toString({target}), {lit}) = 1"
                    ))
                } else {
                    Ok(format!("startsWith(toString({target}), {lit})"))
                }
            }
            _ => Ok(format!("endsWith(toString({target}), {lit})")),
        },
        other => Err(bad_request(format!(
            "filters are not implemented for the '{other}' dialect"
        ))),
    }
}

/// A MongoDB filter document for the grid's filters. Raw rows are the JSON a Mongo user expects; column rows
/// become the matching `$` operators. Empty filters mean "everything".
pub fn mongo_filter(filters: &[Value]) -> Result<String, ApiError> {
    let mut parts: Vec<Value> = Vec::new();
    for item in filters.iter().take(8) {
        let Some(object) = item.as_object() else { continue };
        if object.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let raw = object.get("raw").and_then(Value::as_str).unwrap_or("").trim();
        let mode = object.get("mode").and_then(Value::as_str).unwrap_or("");
        let column = object.get("column").and_then(Value::as_str).unwrap_or("").trim();
        if mode == "raw" || (!raw.is_empty() && column.is_empty()) {
            if raw.is_empty() {
                continue;
            }
            let parsed: Value = serde_json::from_str(raw)
                .map_err(|_| bad_request("a MongoDB filter must be a JSON object"))?;
            if !parsed.is_object() {
                return Err(bad_request("a MongoDB filter must be a JSON object"));
            }
            parts.push(parsed);
            continue;
        }
        if column.is_empty() {
            continue;
        }
        let mut op = object.get("op").and_then(Value::as_str).unwrap_or("eq").to_ascii_lowercase();
        let mut insensitive = object.get("insensitive").and_then(Value::as_bool).unwrap_or(true);
        if let Some(base) = op.strip_suffix("_cs") {
            op = base.to_string();
            insensitive = false;
        }
        let value = object.get("value").cloned().unwrap_or(Value::Null);
        let condition = match op.as_str() {
            "isnull" | "notnull" => {
                let condition = json!({ "$eq": Value::Null });
                if op == "notnull" { json!({ "$ne": Value::Null }) } else { condition }
            }
            "contains" | "startswith" | "endswith" => {
                let text = value.as_str().unwrap_or("").to_string();
                let escaped = text.replace('\\', "\\\\").replace('.', "\\.").replace('*', "\\*");
                let pattern = match op.as_str() {
                    "contains" => escaped,
                    "startswith" => format!("^{escaped}"),
                    _ => format!("{escaped}$"),
                };
                let mut regex = json!({ "$regex": pattern });
                if insensitive {
                    regex["$options"] = json!("i");
                }
                regex
            }
            "in" | "notin" => {
                let values: Vec<Value> = in_values(value.as_str().unwrap_or(""))
                    .into_iter()
                    .map(|item| serde_json::from_str(&item).unwrap_or(Value::String(item)))
                    .collect();
                if values.is_empty() {
                    continue;
                }
                if op == "in" { json!({ "$in": values }) } else { json!({ "$nin": values }) }
            }
            "eq" | "neq" | "gt" | "lt" | "gte" | "lte" => {
                let operator = match op.as_str() {
                    "eq" => None,
                    "neq" => Some("$ne"),
                    "gt" => Some("$gt"),
                    "lt" => Some("$lt"),
                    "gte" => Some("$gte"),
                    "lte" => Some("$lte"),
                    _ => None,
                };
                match operator {
                    Some(operator) => json!({ operator: value }),
                    None => value,
                }
            }
            _ => value,
        };
        parts.push(json!({ column: condition }));
    }
    if parts.is_empty() {
        return Ok(String::new());
    }
    let document = if parts.len() == 1 { parts.remove(0) } else { json!({ "$and": parts }) };
    Ok(document.to_string())
}

/// The Redis key pattern for the grid. Redis has no columns to compare; a raw row is a pattern (`user:*`), and
/// a column row uses its value as one.
pub fn redis_pattern(filters: &[Value]) -> String {
    for item in filters.iter().take(8) {
        let Some(object) = item.as_object() else { continue };
        if object.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let raw = object.get("raw").and_then(Value::as_str).unwrap_or("").trim();
        if !raw.is_empty() {
            return raw.to_string();
        }
        let value = text(object.get("value"));
        if !value.is_empty() {
            return match object.get("op").and_then(Value::as_str).unwrap_or("eq") {
                "contains" => format!("*{value}*"),
                "startswith" => format!("{value}*"),
                "endswith" => format!("*{value}"),
                _ => value,
            };
        }
    }
    "*".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_varchar_contains_is_case_insensitive_by_default() {
        let filters = vec![json!({
            "mode": "column", "column": "name", "op": "contains", "value": "ali", "insensitive": true
        })];
        assert_eq!(
            where_clause("postgres", &filters).unwrap(),
            "CAST(\"name\" AS TEXT) ILIKE '%ali%'"
        );
    }

    #[test]
    fn mysql_gets_its_own_quoting_and_case_rule() {
        let filters = vec![json!({
            "mode": "column", "column": "name", "op": "contains", "value": "ali"
        })];
        assert_eq!(
            where_clause("mysql", &filters).unwrap(),
            "LOWER(CAST(`name` AS CHAR)) LIKE LOWER('%ali%')"
        );
    }

    #[test]
    fn raw_filters_are_one_expression() {
        let filters = vec![json!({ "mode": "raw", "raw": "post_author = 1" })];
        assert_eq!(where_clause("postgres", &filters).unwrap(), "(post_author = 1)");
        let bad = vec![json!({ "mode": "raw", "raw": "1=1; drop table x" })];
        assert!(where_clause("postgres", &bad).is_err());
    }

    #[test]
    fn mongo_and_redis_get_their_own_filter_shapes() {
        let filters = vec![json!({
            "mode": "column", "column": "name", "op": "contains", "value": "ali"
        })];
        let mongo = mongo_filter(&filters).unwrap();
        assert!(mongo.contains("\"$regex\":\"ali\""), "{mongo}");
        assert!(mongo.contains("\"$options\":\"i\""), "{mongo}");
        assert_eq!(redis_pattern(&filters), "*ali*");
        let raw = vec![json!({ "mode": "raw", "raw": "{\"age\":{\"$gt\":18}}" })];
        assert_eq!(mongo_filter(&raw).unwrap(), "{\"age\":{\"$gt\":18}}");
        assert_eq!(redis_pattern(&raw), "{\"age\":{\"$gt\":18}}");
    }

    #[test]
    fn an_in_list_is_quoted_per_value() {
        let filters = vec![json!({
            "mode": "column", "column": "name", "op": "in", "value": "Ali, 'Siti'"
        })];
        assert_eq!(
            where_clause("postgres", &filters).unwrap(),
            "\"name\" IN ('Ali', 'Siti')"
        );
        let mongo = mongo_filter(&filters).unwrap();
        assert!(mongo.contains("\"$in\""), "{mongo}");
        assert!(mongo.contains("\"Ali\""), "{mongo}");
    }

    #[test]
    fn a_value_cannot_close_its_quote() {
        let filters = vec![json!({
            "mode": "column", "column": "name", "op": "eq", "value": "a' OR 1=1 --"
        })];
        assert_eq!(
            where_clause("postgres", &filters).unwrap(),
            "\"name\" = 'a'' OR 1=1 --'"
        );
    }
}
