//! The AI agent: a question, a plan, and the data to answer it — across several databases at once.
//!
//! The model never sees rows. It sees a catalog (which connections exist and what they are called), it may ask to
//! *describe* a table, it may propose read-only SQL for each source, and it gets one final chance to write a
//! `join_sql` that runs on **this machine** over the results. That is the whole design: the join happens locally,
//! so a question that spans two servers does not require either server to reach the other.
//!
//! Three rules are enforced here rather than asked for:
//!
//! - every proposed statement must read (`SELECT`/`WITH`), and a plan that does not is rejected with the reason
//!   so the model can correct itself;
//! - a plan over more than one database must include `join_sql` — otherwise there is nothing to join with;
//! - a source runs on a `readonly` copy of its connection, so even a bug in the check above cannot write.

use serde_json::{Value, json};

use crate::engine;
use crate::store::{Connection, Store};
use crate::{ApiError, TableOut, bad_request};

/// This module reports its own failures; the shared `internal` takes one argument.
fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

/// How many times the model may think before the loop gives up.
const STEPS: usize = 6;
/// Sources one plan may read.
const MAX_SOURCES: usize = 3;
/// Rows kept per source, and in the answer.
const SOURCE_ROWS: usize = 2000;
const ANSWER_ROWS: usize = 1000;

fn family_ok(connection: &Connection) -> bool {
    matches!(
        engine::family(&connection.kind),
        "postgres" | "mysql" | "clickhouse" | "sqlite" | "duckdb" | "mssql" | "oracle"
    )
}

fn sql_capable(connection: &Connection) -> bool {
    // an MCP or HTTP gateway with a SQL dialect counts: the capability is SQL, not the transport
    family_ok(connection) || matches!(connection.kind.as_str(), "mcp" | "http") && !connection.mcp_dialect.is_empty()
}

/// Connections the agent may use.
pub fn scope(store: &Store, ids: Option<&Value>) -> Vec<Connection> {
    let wanted: Option<Vec<String>> = ids.and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
            .collect()
    });
    store
        .all()
        .into_iter()
        .filter(|connection| sql_capable(connection))
        .filter(|connection| connection.ai_schema)
        .filter(|connection| wanted.as_ref().map(|list| list.contains(&connection.id)).unwrap_or(true))
        .collect()
}

pub fn catalog_entry(connection: &Connection) -> Value {
    json!({
        "id": connection.id,
        "name": connection.name,
        "group": connection.group,
        "kind": connection.kind,
        "dbname": connection.dbname,
        "query": true,
    })
}

fn system_prompt(focus: &str, catalog: &[Value]) -> String {
    let mut lines = Vec::new();
    for entry in catalog {
        let group = entry.get("group").and_then(Value::as_str).unwrap_or("");
        let group = if group.is_empty() { String::new() } else { format!(" group=\"{group}\"") };
        lines.push(format!(
            "- id={} name=\"{}\" kind={} db=\"{}\"{group} query={}",
            entry.get("id").and_then(Value::as_str).unwrap_or(""),
            entry.get("name").and_then(Value::as_str).unwrap_or(""),
            entry.get("kind").and_then(Value::as_str).unwrap_or(""),
            entry.get("dbname").and_then(Value::as_str).unwrap_or(""),
            if entry.get("query").and_then(Value::as_bool).unwrap_or(true) { "yes" } else { "no" },
        ));
    }
    format!(
        "You are DB Desk's database agent. You can inspect and query several databases, then join their results \
locally. Never ask for, output or infer credentials. Reply with exactly one JSON object and no prose.\n\n\
CURRENT DATABASE\n{}\n\nAI-ENABLED DATABASES\n{}\n\nActions:\n\
1. {{\"action\":\"describe\",\"requests\":[{{\"connection\":\"<id>\",\"tables\":[\"schema.table\"]}}]}} when you need \
tables or columns that are not described yet. Omit tables to list them; at most 3 requests.\n\
2. {{\"action\":\"run\",\"sources\":[{{\"connection\":\"<id>\",\"sql\":\"<statement>\"}}],\"join_sql\":\"<optional>\",\
\"explanation\":\"<one sentence>\"}} to answer with data. Each source SQL uses that database's own dialect and must be \
read-only. For 2-3 sources also return join_sql: a SQLite query (read-only) over the local temporary tables \
src_0, src_1, ... built from the returned columns. Rows are joined on this machine and are never sent to you.\n\
3. {{\"action\":\"answer\",\"answer\":\"<short reply>\"}} for greetings or non-data questions.\n\
Rules: no INSERT/UPDATE/DELETE/DDL, one statement per source, quote identifiers when needed, add LIMIT 500 to \
detail rows, use today's date {} for relative dates, and only use tables/columns you have seen. If the answer \
spans another listed database, include it in the same plan instead of asking the user to pick.",
        if focus.is_empty() { "(none)" } else { focus },
        if lines.is_empty() { "(none)".to_string() } else { lines.join("\n") },
        today()
    )
}

fn today() -> String {
    // seconds since the epoch is what the rest of the app keeps; the date is all the model needs
    let seconds = crate::approvals::epoch() as i64;
    let days = seconds.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm, the same one the date engine uses).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The schema the model is given for the current connection: the table in view, plus any table the question names.
pub async fn focus(connection: &Connection, schema: &str, table: &str, question: &str) -> String {
    let Ok(tree) = engine::tree(connection, &connection.dbname).await else {
        return format!("Database: {}\nSchema unavailable.", connection.dbname);
    };
    let mut lines = vec![format!("Database: {}", connection.dbname)];
    let names = tree
        .iter()
        .map(|node| format!("{}.{}", node.schema, node.name))
        .take(120)
        .collect::<Vec<_>>();
    if !names.is_empty() {
        lines.push(format!("Tables: {}", names.join(", ")));
    }
    let lowered = question.to_lowercase();
    let mut chosen: Vec<&TableOut> = tree
        .iter()
        .filter(|node| node.schema == schema && node.name == table)
        .take(1)
        .collect();
    for node in &tree {
        if chosen.len() >= 4 {
            break;
        }
        let name = node.name.to_lowercase();
        if name.is_empty() || chosen.iter().any(|picked| picked.name == node.name && picked.schema == node.schema) {
            continue;
        }
        let stem = name.strip_suffix('s').unwrap_or(&name);
        if lowered.contains(&name) || lowered.contains(stem) {
            chosen.push(node);
        }
    }
    for node in chosen.iter().take(3) {
        let Ok(columns) = engine::columns(connection, &connection.dbname, &node.schema, &node.name).await else {
            continue;
        };
        let body = columns
            .iter()
            .map(|column| format!("{} {}", column.name, column.kind).trim().to_string())
            .take(80)
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("COLUMNS {}.{}: {body}", node.schema, node.name));
    }
    lines.join("\n").chars().take(16_000).collect()
}

/// Tables and columns for one describe request.
pub async fn describe(connection: &Connection, tables: &[String]) -> String {
    let head = format!("DATABASE {} (kind={}, db={})", connection.name, connection.kind, connection.dbname);
    let Ok(tree) = engine::tree(connection, &connection.dbname).await else {
        return format!("{head}\nCould not read schema.");
    };
    if tables.is_empty() {
        let names = tree
            .iter()
            .map(|node| format!("{}.{}", node.schema, node.name))
            .take(80)
            .collect::<Vec<_>>();
        return format!("{head}\nTables: {}", if names.is_empty() { "(none)".to_string() } else { names.join(", ") });
    }
    let mut lines = vec![head];
    for wanted in tables.iter().take(6) {
        let (schema, table) = match wanted.rsplit_once('.') {
            Some((schema, table)) => (schema.to_string(), table.to_string()),
            None => (String::new(), wanted.clone()),
        };
        let found = tree
            .iter()
            .find(|node| node.name == table && (schema.is_empty() || node.schema == schema));
        let Some(node) = found else {
            lines.push(format!("{wanted}: not found"));
            continue;
        };
        let Ok(columns) = engine::columns(connection, &connection.dbname, &node.schema, &node.name).await else {
            lines.push(format!("{wanted}: columns unavailable"));
            continue;
        };
        let body = columns
            .iter()
            .map(|column| format!("{} {}", column.name, column.kind).trim().to_string())
            .take(80)
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("COLUMNS {}.{}: {body}", node.schema, node.name));
    }
    lines.join("\n").chars().take(16_000).collect()
}

/// A statement the agent may run: one statement, and it reads.
pub fn check_read(sql: &str) -> Result<String, String> {
    let trimmed = sql.trim().trim_end_matches(';').trim().to_string();
    if trimmed.is_empty() {
        return Err("the statement was empty".into());
    }
    if trimmed.contains(';') {
        return Err("one statement per source: a semicolon in the middle is a second statement".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    if !matches!(first, "select" | "with") {
        return Err(format!("the AI produced a non-read statement ('{first}'); refused"));
    }
    for forbidden in [
        "insert ", "update ", "delete ", "drop ", "alter ", "create ", "truncate ", "grant ", "attach ",
        "pragma ",
    ] {
        if lower.contains(forbidden) {
            return Err(format!("the AI produced a non-read statement ({forbidden}); refused"));
        }
    }
    Ok(trimmed)
}

struct Source {
    connection_id: String,
    name: String,
    kind: String,
    sql: String,
    columns: Vec<crate::ColumnOut>,
    rows: Vec<Value>,
    duration_ms: u64,
    truncated: bool,
}

/// Run one source, wrapped so its own LIMIT cannot hide a truncation.
async fn run_source(connection: &Connection, sql: &str) -> Result<Source, ApiError> {
    if !connection.ai_query {
        return Err(crate::bad_request(format!(
            "{} is inspect-only: AI queries are turned off in its connection settings",
            connection.name
        )));
    }
    let wrapped = format!("SELECT * FROM (\n{sql}\n) AS dbdesk_ai LIMIT {}", SOURCE_ROWS + 1);
    let mut readonly = connection.clone();
    readonly.readonly = true;
    let started = std::time::Instant::now();
    let page = engine::run(&readonly, &connection.dbname, &wrapped, (SOURCE_ROWS + 1) as i64).await?;
    let truncated = page.rows.len() > SOURCE_ROWS;
    Ok(Source {
        connection_id: connection.id.clone(),
        name: connection.name.clone(),
        kind: connection.kind.clone(),
        sql: sql.to_string(),
        columns: page.columns,
        rows: page.rows.into_iter().take(SOURCE_ROWS).map(Value::Array).collect(),
        duration_ms: started.elapsed().as_millis() as u64,
        truncated,
    })
}

/// The local join: build one SQLite table per source, then run the model's join over them.
fn local_join(sources: &[Source], join_sql: &str) -> Result<Value, ApiError> {
    let checked = check_read(join_sql).map_err(bad_request)?;
    let db = rusqlite::Connection::open_in_memory().map_err(|error| internal("local join", error))?;
    for (index, source) in sources.iter().enumerate() {
        let table = format!("src_{index}");
        let names = unique_names(&source.columns);
        // the type matters: a join over TEXT sorts "3.00" above "10.50", which is not what anyone means
        let types = source.columns.iter().map(|column| sqlite_type(&column.kind)).collect::<Vec<_>>();
        let definition = names
            .iter()
            .zip(types.iter())
            .map(|(name, kind)| format!("{} {kind}", crate::engine::quote_double(name)))
            .collect::<Vec<_>>()
            .join(", ");
        db.execute_batch(&format!("CREATE TABLE {table} ({definition})"))
            .map_err(|error| internal("local join", error))?;
        let placeholders = (1..=names.len()).map(|position| format!("?{position}")).collect::<Vec<_>>().join(", ");
        let statement = format!("INSERT INTO {table} VALUES ({placeholders})");
        let mut prepared = db.prepare(&statement).map_err(|error| internal("local join", error))?;
        for row in &source.rows {
            let values = (0..names.len())
                .map(|position| {
                    let value = row.get(position).cloned().unwrap_or(Value::Null);
                    match types.get(position).map(String::as_str) {
                        Some("NUMERIC") => {
                            let number = match &value {
                                Value::Number(number) => number.as_f64().unwrap_or(0.0),
                                Value::String(text) => text.parse::<f64>().unwrap_or(0.0),
                                Value::Bool(flag) => {
                                    if *flag {
                                        1.0
                                    } else {
                                        0.0
                                    }
                                }
                                _ => 0.0,
                            };
                            rusqlite::types::Value::Real(number)
                        }
                        _ => {
                            if value.is_null() {
                                rusqlite::types::Value::Null
                            } else {
                                rusqlite::types::Value::Text(cell(value))
                            }
                        }
                    }
                })
                .collect::<Vec<_>>();
            prepared
                .execute(rusqlite::params_from_iter(values.iter()))
                .map_err(|error| internal("local join", error))?;
        }
    }
    let started = std::time::Instant::now();
    let mut statement = db.prepare(&checked).map_err(|error| bad_request(format!("local join: {error}")))?;
    // rusqlite 0.43 hands the names back as an iterator, not a slice
    let column_names: Vec<String> = statement.column_names().into_iter().map(|name| name.to_string()).collect();
    let mut rows = statement
        .query([])
        .map_err(|error| bad_request(format!("local join: {error}")))?;
    let mut out = Vec::new();
    loop {
        let more = rows.next().map_err(|error| bad_request(format!("local join: {error}")))?;
        let Some(row) = more else { break };
        let mut values = Vec::new();
        for index in 0..column_names.len() {
            values.push(match row.get::<usize, rusqlite::types::Value>(index) {
                Ok(rusqlite::types::Value::Text(text)) => Value::String(text),
                Ok(rusqlite::types::Value::Integer(number)) => json!(number),
                Ok(rusqlite::types::Value::Real(number)) => json!(number),
                _ => Value::Null,
            });
        }
        out.push(Value::Array(values));
        if out.len() >= ANSWER_ROWS {
            break;
        }
    }
    // the type is read off the values: a join that returns numbers should not call them text
    let types = (0..column_names.len())
        .map(|index| {
            let inferred = out
                .iter()
                .filter_map(|row| row.get(index))
                .find(|value| !value.is_null());
            match inferred {
                Some(Value::Number(number)) => {
                    if number.is_i64() || number.is_u64() {
                        "INTEGER"
                    } else {
                        "REAL"
                    }
                }
                Some(_) => "TEXT",
                None => "",
            }
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "columns": column_names
            .iter()
            .zip(types.iter())
            .map(|(name, kind)| json!({ "name": name, "type": kind }))
            .collect::<Vec<_>>(),
        "rows": out,
        "join_ms": started.elapsed().as_millis() as u64,
        "truncated": false,
    }))
}

/// A source column's SQLite type: numbers stay numbers so a join compares them as numbers.
fn sqlite_type(kind: &str) -> String {
    let lowered = kind.to_lowercase();
    let numeric = [
        "int", "serial", "decimal", "numeric", "number", "real", "float", "double", "money", "smallint",
        "bigint", "tinyint", "mediumint", "decimal128",
    ];
    if numeric.iter().any(|hint| lowered.contains(hint)) {
        "NUMERIC".to_string()
    } else {
        "TEXT".to_string()
    }
}

fn unique_names(columns: &[crate::ColumnOut]) -> Vec<String> {
    let mut seen = std::collections::HashMap::new();
    let mut names = Vec::new();
    for (index, column) in columns.iter().enumerate() {
        let base = if column.name.is_empty() { format!("col_{}", index + 1) } else { column.name.clone() };
        let count = seen.entry(base.clone()).or_insert(0);
        *count += 1;
        names.push(if *count == 1 { base } else { format!("{base}_{count}") });
    }
    names
}

fn cell(value: Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text,
        other => other.to_string(),
    }
}

/// One agent run.
pub async fn run(
    store: &Store,
    data_dir: &std::path::Path,
    body: &Value,
    history_limit: usize,
) -> Result<Value, ApiError> {
    let question = body
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(2000)
        .collect::<String>();
    if question.is_empty() {
        return Err(bad_request("question is required"));
    }
    let scope = scope(store, body.get("connection_ids"));
    if scope.is_empty() {
        return Err(bad_request("no AI-enabled database connections"));
    }
    let current_id = body.get("connection_id").and_then(Value::as_str).unwrap_or("");
    let current = scope.iter().find(|connection| connection.id == current_id).cloned();
    let schema = body.get("schema").and_then(Value::as_str).unwrap_or("");
    let table = body.get("table").and_then(Value::as_str).unwrap_or("");
    let focus_text = match &current {
        Some(connection) => focus(connection, schema, table, &question).await,
        None => String::new(),
    };
    let catalog: Vec<Value> = scope.iter().map(catalog_entry).collect();
    let settings = crate::ai::load(data_dir);
    let token = crate::ai::key(store, &settings)?;
    let mut messages = vec![json!({ "role": "system", "content": system_prompt(&focus_text, &catalog) })];
    if let Some(history) = body.get("history").and_then(Value::as_array) {
        for entry in history.iter().rev().take(history_limit.max(1)).rev() {
            let role = entry.get("role").and_then(Value::as_str).unwrap_or("");
            let content = entry.get("content").and_then(Value::as_str).unwrap_or("");
            if !content.is_empty() && (role == "user" || role == "assistant") {
                messages.push(json!({ "role": role, "content": content }));
            }
        }
    }
    messages.push(json!({ "role": "user", "content": question }));

    let started = std::time::Instant::now();
    let mut steps: Vec<String> = Vec::new();
    let mut last_error = String::new();
    let mut attempts = 0;
    loop {
        if attempts >= STEPS {
            break;
        }
        attempts += 1;
        let answer = crate::ai::chat(&settings, &token, &messages, std::time::Duration::from_secs(90)).await?;
        let parsed = extract_json(&answer);
        let action = parsed
            .get("action")
            .and_then(Value::as_str)
            .map(|text| text.trim().to_lowercase())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| {
                if parsed.get("sql").map(|value| !value.is_null()).unwrap_or(false) {
                    "run".to_string()
                } else {
                    "answer".to_string()
                }
            });

        if action == "answer" {
            let text = parsed
                .get("answer")
                .or_else(|| parsed.get("explanation"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() {
                return Err(ApiError(
                    axum::http::StatusCode::BAD_GATEWAY,
                    "the AI returned an empty answer".to_string(),
                ));
            }
            return Ok(json!({
                "sql": "", "explanation": text.chars().take(2000).collect::<String>(),
                "columns": [], "rows": [], "sources": [], "steps": steps,
                "elapsed_ms": started.elapsed().as_millis() as u64,
            }));
        }

        if action == "describe" {
            let requests = parsed.get("requests").and_then(Value::as_array).cloned().unwrap_or_default();
            if requests.is_empty() {
                return Err(ApiError(
                    axum::http::StatusCode::BAD_GATEWAY,
                    "the AI asked for schema without listing requests".to_string(),
                ));
            }
            let mut chunks = Vec::new();
            for request in requests.iter().take(3) {
                let id = request
                    .get("connection")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .unwrap_or(current_id);
                let Some(connection) = scope.iter().find(|connection| connection.id == id) else {
                    chunks.push(format!("connection {id}: not in the AI scope"));
                    continue;
                };
                let tables: Vec<String> = request
                    .get("tables")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                chunks.push(describe(connection, &tables).await);
                steps.push(format!("inspected {}", connection.name));
            }
            messages.push(json!({ "role": "assistant", "content": parsed.to_string() }));
            messages.push(json!({
                "role": "user",
                "content": format!("SCHEMA RESULTS\n\n{}\n\nReply with the next JSON action.", chunks.join("\n\n")),
            }));
            continue;
        }

        // anything else is a plan
        let mut sources_spec = parsed.get("sources").and_then(Value::as_array).cloned().unwrap_or_default();
        if sources_spec.is_empty() {
            if let Some(sql) = parsed.get("sql").and_then(Value::as_str) {
                sources_spec = vec![json!({ "connection": current_id, "sql": sql })];
            } else {
                return Err(ApiError(
                    axum::http::StatusCode::BAD_GATEWAY,
                    "the AI returned no SQL sources".to_string(),
                ));
            }
        }
        let mut plan: Vec<(Connection, String)> = Vec::new();
        let mut problem = String::new();
        for item in sources_spec.iter().take(MAX_SOURCES) {
            let id = item
                .get("connection")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .unwrap_or(current_id);
            let Some(connection) = scope.iter().find(|connection| connection.id == id) else {
                problem = format!("connection '{id}' is not in the AI scope");
                break;
            };
            match check_read(item.get("sql").and_then(Value::as_str).unwrap_or("")) {
                Ok(sql) => plan.push((connection.clone(), sql)),
                Err(reason) => {
                    problem = reason;
                    break;
                }
            }
        }
        if problem.is_empty() {
            let join_sql = parsed.get("join_sql").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if plan.len() > 1 && join_sql.is_empty() {
                problem = "join_sql is required when a plan uses more than one database".to_string();
            } else if !join_sql.is_empty() {
                if let Err(reason) = check_read(&join_sql) {
                    problem = format!("join_sql: {reason}");
                }
            }
        }
        if !problem.is_empty() {
            last_error = problem.clone();
            messages.push(json!({ "role": "assistant", "content": parsed.to_string() }));
            messages.push(json!({
                "role": "user",
                "content": format!("That plan was rejected: {problem}. Reply with a corrected JSON action."),
            }));
            continue;
        }

        let explanation = parsed
            .get("explanation")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(500)
            .collect::<String>();
        let join_sql = parsed.get("join_sql").and_then(Value::as_str).unwrap_or("").trim().to_string();

        if body.get("execute").and_then(Value::as_bool) == Some(false) {
            return Ok(json!({
                "sql": if plan.len() == 1 { plan[0].1.clone() } else { String::new() },
                "join_sql": if plan.len() > 1 { join_sql } else { String::new() },
                "explanation": explanation,
                "columns": [], "rows": [],
                "sources": plan.iter().map(|(connection, sql)| json!({
                    "connection": connection.id, "name": connection.name, "kind": connection.kind,
                    "sql": sql, "rows": 0, "duration_ms": 0,
                })).collect::<Vec<_>>(),
                "steps": steps, "planned": true,
                "elapsed_ms": started.elapsed().as_millis() as u64,
            }));
        }

        let mut results = Vec::new();
        let mut failure = None;
        for (connection, sql) in &plan {
            match run_source(connection, sql).await {
                Ok(source) => results.push(source),
                Err(error) => {
                    failure = Some(error.1);
                    break;
                }
            }
        }
        let Some(failed) = failure else {
            let merged = if results.len() > 1 {
                local_join(&results, &join_sql)?
            } else {
                let only = &results[0];
                json!({
                    "columns": only.columns,
                    "rows": only.rows.iter().take(ANSWER_ROWS).cloned().collect::<Vec<_>>(),
                    "truncated": only.truncated,
                    "join_ms": 0,
                })
            };
            for result in &results {
                steps.push(format!(
                    "ran {} ({} rows, {} ms)",
                    result.name,
                    result.rows.len(),
                    result.duration_ms
                ));
            }
            return Ok(json!({
                "sql": if plan.len() == 1 { plan[0].1.clone() } else { String::new() },
                "join_sql": if plan.len() > 1 { join_sql } else { String::new() },
                "explanation": explanation,
                "columns": merged.get("columns").cloned().unwrap_or(Value::Null),
                "rows": merged.get("rows").cloned().unwrap_or(Value::Null),
                "truncated": merged.get("truncated").cloned().unwrap_or(json!(false)),
                "join_ms": merged.get("join_ms").cloned().unwrap_or(json!(0)),
                "sources": results.iter().map(|result| json!({
                    "connection": result.connection_id, "name": result.name, "kind": result.kind,
                    "sql": result.sql, "rows": result.rows.len(), "duration_ms": result.duration_ms,
                })).collect::<Vec<_>>(),
                "steps": steps,
                "elapsed_ms": started.elapsed().as_millis() as u64,
            }));
        };
        last_error = failed.clone();
        messages.push(json!({ "role": "assistant", "content": parsed.to_string() }));
        messages.push(json!({
            "role": "user",
            "content": format!(
                "One source failed with:\n{}\nReply with a corrected JSON action using the listed columns.",
                failed.chars().take(1200).collect::<String>()
            ),
        }));
    }
    Err(bad_request(format!(
        "the agent did not settle on a plan after {STEPS} steps: {}",
        if last_error.is_empty() { "no reason given" } else { &last_error }
    )))
}

/// The model's JSON, even when it wrapped it in prose or a code fence.
pub fn extract_json(text: &str) -> Value {
    if let Ok(value) = serde_json::from_str::<Value>(text.trim()) {
        return value;
    }
    let without_fence = text
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    if let Ok(value) = serde_json::from_str::<Value>(without_fence) {
        return value;
    }
    if let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) {
        if start < end {
            if let Ok(value) = serde_json::from_str::<Value>(&text[start..=end]) {
                return value;
            }
        }
    }
    Value::Null
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_that_writes_is_refused_with_its_reason() {
        assert_eq!(check_read("select 1").expect("read"), "select 1");
        assert!(check_read("delete from t").is_err());
        assert!(check_read("with x as (select 1) select * from x").is_ok());
        let two = check_read("select 1; drop table t").expect_err("refused");
        assert!(two.contains("one statement"), "{two}");
    }

    #[test]
    fn a_json_answer_survives_a_code_fence_and_a_sentence_around_it() {
        assert_eq!(extract_json("{\"action\":\"answer\"}"), json!({"action": "answer"}));
        assert_eq!(extract_json("```json\n{\"action\":\"run\"}\n```"), json!({"action": "run"}));
        assert_eq!(
            extract_json("Here you go: {\"action\":\"describe\"} — that is all"),
            json!({"action": "describe"})
        );
        assert_eq!(extract_json("not json at all"), Value::Null);
    }

    #[test]
    fn the_local_join_reads_two_sources_and_joins_them() {
        let first = Source {
            connection_id: "a".into(),
            name: "A".into(),
            kind: "sqlite".into(),
            sql: "select id, name from people".into(),
            columns: vec![
                crate::ColumnOut { name: "id".into(), kind: "INTEGER".into() },
                crate::ColumnOut { name: "name".into(), kind: "TEXT".into() },
            ],
            rows: vec![json!([1, "Ali"]), json!([2, "Siti"])],
            duration_ms: 1,
            truncated: false,
        };
        let second = Source {
            connection_id: "b".into(),
            name: "B".into(),
            kind: "sqlite".into(),
            sql: "select person_id, total from orders".into(),
            columns: vec![
                crate::ColumnOut { name: "person_id".into(), kind: "INTEGER".into() },
                crate::ColumnOut { name: "total".into(), kind: "REAL".into() },
            ],
            rows: vec![json!([1, "10.50"]), json!([2, "3.00"])],
            duration_ms: 1,
            truncated: false,
        };
        let joined = local_join(
            &[first, second],
            "select p.name, o.total from src_0 p join src_1 o on p.id = o.person_id order by o.total desc",
        )
        .expect("joined");
        assert_eq!(joined["columns"][0]["name"], json!("name"));
        assert_eq!(joined["rows"][0], json!(["Ali", 10.5]), "10.50 sorts above 3.00 because the total is a number");
    }

    #[test]
    fn a_join_that_writes_is_refused_before_sqlite_sees_it() {
        let source = Source {
            connection_id: "a".into(),
            name: "A".into(),
            kind: "sqlite".into(),
            sql: "select 1".into(),
            columns: vec![crate::ColumnOut { name: "x".into(), kind: "INTEGER".into() }],
            rows: vec![json!([1])],
            duration_ms: 1,
            truncated: false,
        };
        let error = local_join(&[source], "drop table src_0").expect_err("refused");
        assert!(error.1.contains("non-read"), "{}", error.1);
    }

    #[test]
    fn two_columns_with_the_same_name_are_kept_apart() {
        let columns = vec![
            crate::ColumnOut { name: "id".into(), kind: "INTEGER".into() },
            crate::ColumnOut { name: "id".into(), kind: "INTEGER".into() },
        ];
        assert_eq!(unique_names(&columns), vec!["id".to_string(), "id_2".to_string()]);
    }

    #[test]
    fn today_is_a_date_the_model_can_use() {
        let date = today();
        assert_eq!(date.len(), 10, "{date}");
        assert!(date.starts_with("20"), "{date}");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }

    #[test]
    fn a_scope_only_includes_engines_that_speak_sql() {
        let mut postgres = Connection::blank();
        postgres.kind = "postgres".into();
        let mut redis = Connection::blank();
        redis.kind = "redis".into();
        assert!(sql_capable(&postgres));
        assert!(!sql_capable(&redis));
    }
}
