//! Creating, changing, testing and deleting a connection.
//!
//! The rules here are the ones the UI depends on:
//!
//! - a **partial save** updates only what it carries. Flipping `readonly` from a script must not rename the
//!   connection or clear its password;
//! - a **kind that needs an account** is not a kind at all: it is refused at the door;
//! - a **file engine** has no host and no port, a **server engine** has both, and the defaults come from the
//!   engine rather than from the form;
//! - a password arrives in the clear, leaves the process sealed, and an empty one means "keep the old one".

use serde_json::{Map, Value, json};

use crate::engine;
use crate::store::{Connection, Store};
use crate::{ApiError, bad_request};

/// Kinds that are a file on this machine.
pub const FILE_KINDS: [&str; 2] = ["sqlite", "duckdb"];

/// Kinds that are a URL, not a socket.
pub const URL_KINDS: [&str; 3] = ["mcp", "http", "libsql"];

/// The user each engine is usually reached as, when the form left it blank.
/// A number from a form, which is not the same thing as a number from JSON.
///
/// An `<input type="number">` is a string in the browser until something converts it, so the draft arrives as
/// `"5435"`. `Value::as_i64` returns None for that and every one of these fields silently kept its old value —
/// changing the port and pressing Save looked like the port refusing to change.
fn as_number(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => {
            let trimmed = text.trim();
            trimmed.parse::<i64>().ok().or_else(|| trimmed.parse::<f64>().ok().map(|float| float as i64))
        }
        _ => None,
    }
}

pub fn default_user(kind: &str) -> &'static str {
    match kind {
        "postgres" => "postgres",
        "redshift" => "awsuser",
        "cockroachdb" => "root",
        "greenplum" => "gpadmin",
        "mysql" => "root",
        "singlestore" => "root",
        "clickhouse" => "default",
        "elasticsearch" => "elastic",
        "influxdb3" => "token",
        "libsql" => "token",
        "oracle" => "system",
        "vertica" => "dbadmin",
        "cassandra" => "cassandra",
        "mcp" => "mcp",
        "http" => "http",
        "sqlite" => "sqlite",
        "duckdb" => "duckdb",
        _ => "",
    }
}

/// The port each engine listens on, when the form left it blank.
pub fn default_port(kind: &str) -> i64 {
    match kind {
        "postgres" | "greenplum" => 5432,
        "redshift" => 5439,
        "cockroachdb" => 26257,
        "mysql" | "singlestore" => 3306,
        "mssql" => 1433,
        "clickhouse" => 8123,
        "mongodb" => 27017,
        "redis" => 6379,
        "elasticsearch" => 9200,
        "influxdb3" => 8181,
        "oracle" => 1521,
        "vertica" => 5433,
        "cassandra" => 9042,
        _ => 0,
    }
}

fn pick(body: &Map<String, Value>, existing: Option<&Connection>, key: &str) -> String {
    if let Some(value) = body.get(key) {
        if let Some(text) = value.as_str() {
            if !text.is_empty() {
                return text.to_string();
            }
        } else if !value.is_null() {
            return value.to_string();
        }
    }
    match existing {
        Some(connection) => field(connection, key),
        None => String::new(),
    }
}

fn field(connection: &Connection, key: &str) -> String {
    match key {
        "name" => connection.name.clone(),
        "kind" => connection.kind.clone(),
        "host" => connection.host.clone(),
        "dbname" => connection.dbname.clone(),
        "user" => connection.user.clone(),
        "group" => connection.group.clone(),
        "database" => connection.database.clone(),
        "sslmode" => connection.sslmode.clone(),
        "mcp_url" => connection.mcp_url.clone(),
        "mcp_tool" => connection.mcp_tool.clone(),
        "mcp_sql_arg" => connection.mcp_sql_arg.clone(),
        "mcp_extra_args" => connection.mcp_extra_args.clone(),
        "mcp_dialect" => connection.mcp_dialect.clone(),
        "http_url" => connection.http_url.clone(),
        "http_dialect" => connection.http_dialect.clone(),
        "ssh_host" => connection.ssh_host.clone(),
        "ssh_user" => connection.ssh_user.clone(),
        "tunnel_command" => connection.tunnel_command.clone(),
        "tunnel_env" => connection.tunnel_env.clone(),
        "ch_path" => connection.ch_path.clone(),
        "encryption" => connection.encryption.clone(),
        "ssh_key" => connection.ssh_key.clone(),
        "mcp_server" => connection.mcp_server.clone(),
        "http_method" => connection.http_method.clone(),
        "http_sql_field" => connection.http_sql_field.clone(),
        "http_body_mode" => connection.http_body_mode.clone(),
        "http_headers" => connection.http_headers.clone(),
        "flavor" => connection.flavor.clone(),
        "decrypt_columns" => connection.decrypt_columns.clone(),
        "decrypt_algo" => connection.decrypt_algo.clone(),
        "display_tz" => connection.display_tz.clone(),
        "storage_tz" => connection.storage_tz.clone(),
        "auth_source" => connection.auth_source.clone(),
        _ => String::new(),
    }
}

fn flag(body: &Map<String, Value>, existing: Option<&Connection>, key: &str) -> bool {
    if let Some(value) = body.get(key).and_then(Value::as_bool) {
        return value;
    }
    match (existing, key) {
        (Some(connection), "readonly") => connection.readonly,
        (Some(connection), "production") => connection.production,
        (Some(connection), "mongo_srv") => connection.mongo_srv,
        _ => false,
    }
}

/// The connection a save or a test would use: the saved one (when there is one) with the draft's fields laid
/// over it. Keeping this separate is what makes **Test** test the form as it is on screen, not the version
/// that was last saved.
pub fn prepare(existing: Option<&Connection>, body: &Map<String, Value>) -> Result<Connection, ApiError> {
    let id = body.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let id = if id.is_empty() { crate::state::fresh_id("c") } else { id };

    let kind = {
        let wanted = pick(body, existing, "kind");
        if wanted.is_empty() { "postgres".to_string() } else { wanted }
    };
    if !engine::supported().contains(&kind.as_str()) {
        return Err(bad_request(format!("unknown database type '{kind}'")));
    }

    let name = {
        let given = body.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if !given.is_empty() {
            given
        } else if let Some(connection) = existing.filter(|c| !c.name.is_empty()) {
            connection.name.clone()
        } else {
            let dbname = pick(body, existing, "dbname");
            if dbname.is_empty() { "Database".to_string() } else { dbname }
        }
    };

    let is_file = FILE_KINDS.contains(&kind.as_str());
    let is_url = URL_KINDS.contains(&kind.as_str());
    let host = if is_file || is_url { String::new() } else { pick(body, existing, "host") };
    let host = if host.is_empty() && !is_file && !is_url { "127.0.0.1".to_string() } else { host };
    let port = if is_file || is_url {
        0
    } else {
        body.get("port")
            .and_then(as_number)
            .or_else(|| existing.map(|connection| connection.port).filter(|port| *port > 0))
            .unwrap_or_else(|| default_port(&kind))
    };

    let dbname = pick(body, existing, "dbname");
    let dbname = if is_file { expand_home(&dbname) } else { dbname };
    if dbname.is_empty() && !is_url && kind != "mcp" {
        return Err(bad_request("database name is required"));
    }
    let mut user = pick(body, existing, "user");
    if user.is_empty() {
        user = default_user(&kind).to_string();
    }

    // the password is only ever carried in the clear; the store seals it on the way out
    let password = match body.get("password") {
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        _ => existing.and_then(|connection| connection.password.clone()),
    };
    let ssh_password = match body.get("ssh_password") {
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        _ => existing.and_then(|connection| connection.ssh_password.clone()),
    };

    let mut connection = existing.cloned().unwrap_or_else(Connection::blank);
    connection.id = id.clone();
    connection.name = name;
    connection.kind = kind.clone();
    connection.host = host;
    connection.port = port;
    connection.dbname = dbname;
    connection.user = user;
    connection.password = password;
    connection.password_enc = existing.map(|c| c.password_enc.clone()).unwrap_or_default();
    connection.ssh_password = ssh_password;
    connection.ssh_password_enc = existing.map(|c| c.ssh_password_enc.clone()).unwrap_or_default();
    connection.ssh_key_passphrase = match body.get("ssh_key_passphrase") {
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        _ => existing.and_then(|connection| connection.ssh_key_passphrase.clone()),
    };
    connection.ssh_key_passphrase_enc = existing
        .map(|c| c.ssh_key_passphrase_enc.clone())
        .unwrap_or_default();
    connection.readonly = flag(body, existing, "readonly");
    connection.production = flag(body, existing, "production");
    connection.group = pick(body, existing, "group");
    connection.sslmode = {
        let mode = pick(body, existing, "sslmode");
        if mode.is_empty() { "prefer".to_string() } else { mode }
    };
    connection.mcp_url = pick(body, existing, "mcp_url");
    connection.mcp_tool = {
        let tool = pick(body, existing, "mcp_tool");
        if tool.is_empty() { "query".to_string() } else { tool }
    };
    connection.mcp_sql_arg = {
        let arg = pick(body, existing, "mcp_sql_arg");
        if arg.is_empty() { "sql".to_string() } else { arg }
    };
    connection.mcp_extra_args = pick(body, existing, "mcp_extra_args");
    connection.mcp_dialect = {
        let dialect = pick(body, existing, "mcp_dialect");
        if dialect.is_empty() { "postgres".to_string() } else { dialect.to_ascii_lowercase() }
    };
    connection.http_url = pick(body, existing, "http_url");
    connection.http_dialect = pick(body, existing, "http_dialect");
    connection.ch_path = {
        let path = pick(body, existing, "ch_path");
        if path.is_empty() {
            "/".to_string()
        } else if path.starts_with('/') {
            path
        } else {
            format!("/{path}")
        }
    };
    // A blank box means "keep the saved set"; typing replaces it; the clear checkbox removes it.
    let headers = match body.get("ch_headers") {
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        _ => existing.and_then(|connection| connection.ch_headers.clone()),
    };
    connection.ch_headers = if flag(body, existing, "ch_headers_clear") {
        Some(String::new())
    } else {
        headers
    };
    if let Some(headers) = connection.ch_headers.as_deref() {
        connection.ch_header_names = crate::store::header_names(headers);
    }
    connection.encryption = pick(body, existing, "encryption");
    connection.ai_schema = body
        .get("ai_schema")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| existing.map(|connection| connection.ai_schema).unwrap_or(true));
    connection.ai_query = body
        .get("ai_query")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| existing.map(|connection| connection.ai_query).unwrap_or(true));
    connection.mcp_server = pick(body, existing, "mcp_server");
    connection.http_method = {
        let method = pick(body, existing, "http_method").to_ascii_uppercase();
        if method == "GET" { "GET".to_string() } else { "POST".to_string() }
    };
    connection.http_sql_field = {
        let field = pick(body, existing, "http_sql_field");
        if field.is_empty() { "sql".to_string() } else { field }
    };
    connection.http_body_mode = {
        let mode = pick(body, existing, "http_body_mode").to_ascii_lowercase();
        if mode == "raw" { "raw".to_string() } else { "json".to_string() }
    };
    connection.http_headers = pick(body, existing, "http_headers");
    connection.http_timeout = body
        .get("http_timeout")
        .and_then(as_number)
        .or_else(|| existing.map(|connection| connection.http_timeout).filter(|timeout| *timeout > 0))
        .unwrap_or(30)
        .clamp(5, 120);
    connection.flavor = pick(body, existing, "flavor");
    connection.decrypt_columns = pick(body, existing, "decrypt_columns").chars().take(1000).collect();
    connection.decrypt_algo = {
        let algo = pick(body, existing, "decrypt_algo").to_ascii_lowercase();
        if matches!(algo.as_str(), "aes-256-gcm" | "aes-256-cbc") { algo } else { "auto".to_string() }
    };
    let decrypt_key = match body.get("decrypt_key") {
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        _ => existing.and_then(|connection| connection.decrypt_key.clone()),
    };
    connection.decrypt_key = if flag(body, existing, "decrypt_key_clear") {
        Some(String::new())
    } else {
        decrypt_key
    };
    connection.display_tz = pick(body, existing, "display_tz").chars().take(64).collect();
    connection.storage_tz = {
        let zone = pick(body, existing, "storage_tz").chars().take(64).collect::<String>();
        if zone.is_empty() { "UTC".to_string() } else { zone }
    };
    if !connection.display_tz.is_empty() && connection.display_tz.parse::<chrono_tz::Tz>().is_err() {
        return Err(bad_request(format!(
            "unknown timezone '{}'; use an IANA name like Asia/Kuala_Lumpur",
            connection.display_tz
        )));
    }
    if connection.storage_tz.parse::<chrono_tz::Tz>().is_err() {
        return Err(bad_request(format!(
            "unknown storage timezone '{}'; use an IANA name like UTC",
            connection.storage_tz
        )));
    }
    connection.db_labels = match body.get("db_labels").and_then(Value::as_object) {
        Some(labels) => labels
            .iter()
            .filter_map(|(name, value)| {
                let value = value.as_str()?.trim();
                (!value.is_empty()).then(|| (name.chars().take(128).collect(), value.chars().take(80).collect()))
            })
            .collect(),
        None => existing.map(|connection| connection.db_labels.clone()).unwrap_or_default(),
    };
    connection.mongo_srv = flag(body, existing, "mongo_srv");
    connection.auth_source = {
        let source = pick(body, existing, "auth_source");
        if source.is_empty() { "admin".to_string() } else { source }
    };
    connection.redis_db = body
        .get("redis_db")
        .and_then(as_number)
        .or_else(|| existing.map(|connection| connection.redis_db))
        .unwrap_or(0);
    connection.ssh_key = if is_file || is_url { String::new() } else { pick(body, existing, "ssh_key") };
    connection.ssh_host = pick(body, existing, "ssh_host");
    connection.ssh_user = pick(body, existing, "ssh_user");
    connection.ssh_port = body
        .get("ssh_port")
        .and_then(as_number)
        .filter(|port| *port > 0)
        .map(|port| port.min(u16::MAX as i64) as u16)
        .or_else(|| existing.map(|c| c.ssh_port))
        .unwrap_or(0);
    if is_file || is_url {
        connection.tunnel_command.clear();
        connection.tunnel_env.clear();
        connection.tunnel_timeout = 25;
    } else {
        connection.tunnel_command = pick(body, existing, "tunnel_command");
        connection.tunnel_env = pick(body, existing, "tunnel_env");
        connection.tunnel_timeout = body
            .get("tunnel_timeout")
            .and_then(as_number)
            .or_else(|| existing.map(|c| c.tunnel_timeout).filter(|timeout| *timeout > 0))
            .unwrap_or(25)
            .clamp(5, 120);
    }

    // These fields become argv for ssh/psql/mysql. A value that starts with '-' would be read as a flag, and a
    // restored bundle is exactly how such a value arrives.
    for (value, label) in [
        (&connection.host, "Host"),
        (&connection.user, "User"),
        (&connection.ssh_host, "SSH host"),
        (&connection.ssh_user, "SSH user"),
        (&connection.ssh_key, "SSH key path"),
    ] {
        if value.starts_with('-') {
            return Err(bad_request(format!("{label} cannot start with '-'")));
        }
    }

    if kind == "mcp" && connection.mcp_url.is_empty() {
        return Err(bad_request("MCP needs the server URL"));
    }
    if kind == "http" && connection.http_url.is_empty() {
        return Err(bad_request("an HTTP gateway needs its URL"));
    }
    Ok(connection)
}

/// Save (create or update). Returns the stored connection, sealed, as the UI should see it.
pub fn save(store: &mut Store, body: &Map<String, Value>) -> Result<Value, ApiError> {
    let existing_list = store.all();
    let requested_id = body.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let existing = if requested_id.is_empty() {
        None
    } else {
        existing_list.iter().find(|connection| connection.id == requested_id).cloned()
    };
    if !requested_id.is_empty() && existing.is_none() {
        return Err(bad_request(format!("no connection with id {requested_id}")));
    }
    let connection = prepare(existing.as_ref(), body)?;
    if let Some((status, detail)) = crate::server_mode::stored_connection_violation(&connection) {
        return Err(crate::ApiError(status, detail));
    }
    let mut list = existing_list
        .into_iter()
        .filter(|entry| entry.id != connection.id)
        .collect::<Vec<_>>();
    list.push(connection.clone());
    store.save(list).map_err(bad_request)?;
    Ok(public(&connection))
}

/// What the window is shown: everything except the secrets.
pub fn public(connection: &Connection) -> Value {
    json!({
        "id": connection.id,
        "name": connection.name,
        "kind": connection.kind,
        "host": connection.host,
        "port": connection.port,
        "dbname": connection.dbname,
        "user": connection.user,
        "database": connection.database,
        "group": connection.group,
        "readonly": connection.readonly,
        "production": connection.production,
        "sslmode": connection.sslmode,
        "encryption": connection.encryption,
        "ai_schema": connection.ai_schema,
        "ai_query": connection.ai_query,
        "ssh_key": connection.ssh_key,
        "mcp_server": connection.mcp_server,
        "http_method": connection.http_method,
        "http_sql_field": connection.http_sql_field,
        "http_body_mode": connection.http_body_mode,
        "http_headers": connection.http_headers,
        "http_timeout": connection.http_timeout,
        "flavor": connection.flavor,
        "decrypt_columns": connection.decrypt_columns,
        "decrypt_algo": connection.decrypt_algo,
        "decrypt_key_set": !connection.decrypt_key_enc.is_empty() || connection.decrypt_key.is_some(),
        "display_tz": connection.display_tz,
        "storage_tz": connection.storage_tz,
        "db_labels": connection.db_labels,
        "mongo_srv": connection.mongo_srv,
        "auth_source": connection.auth_source,
        "redis_db": connection.redis_db,
        "ch_path": connection.ch_path,
        "ch_headers_set": !connection.ch_headers_enc.is_empty(),
        "ch_header_names": connection.ch_header_names,
        "mcp_url": connection.mcp_url,
        "mcp_tool": connection.mcp_tool,
        "mcp_sql_arg": connection.mcp_sql_arg,
        "mcp_extra_args": connection.mcp_extra_args,
        "mcp_dialect": connection.mcp_dialect,
        "http_url": connection.http_url,
        "http_dialect": connection.http_dialect,
        "ssh_host": connection.ssh_host,
        "ssh_port": connection.ssh_port,
        "ssh_user": connection.ssh_user,
        "tunnel_command": connection.tunnel_command,
        "tunnel_env": connection.tunnel_env,
        "tunnel_timeout": connection.tunnel_timeout,
        "has_password": !connection.password_enc.is_empty() || connection.password.is_some(),
        "ssh_password_set": !connection.ssh_password_enc.is_empty() || connection.ssh_password.is_some(),
        "ssh_key_passphrase_set": !connection.ssh_key_passphrase_enc.is_empty()
            || connection.ssh_key_passphrase.is_some(),
    })
}

pub fn delete(store: &mut Store, id: &str) -> Result<(), ApiError> {
    let before = store.all();
    let list = before.iter().filter(|connection| connection.id != id).cloned().collect::<Vec<_>>();
    if list.len() == before.len() {
        return Err(bad_request("no connection with that id"));
    }
    store.save(list).map_err(bad_request)
}

/// Reach the engine once and say what came back. The message is the engine's own, not a rewritten one.
pub async fn test(connection: &Connection) -> Result<Value, ApiError> {
    let started = std::time::Instant::now();
    let probe = if connection.kind == "mcp" { "SELECT 1 AS ok" } else { probe_sql(&connection.kind) };
    let page = engine::run(connection, &connection.dbname, probe, 1).await.map_err(|error| {
        let target = match connection.kind.as_str() {
            "mcp" => connection.mcp_url.clone(),
            "http" => connection.http_url.clone(),
            "sqlite" | "duckdb" => connection.dbname.clone(),
            _ if connection.host.is_empty() => connection.dbname.clone(),
            _ => format!("{}:{}", connection.host, connection.port),
        };
        if target.is_empty() {
            error
        } else {
            crate::ApiError(error.0, format!("{} ({target})", error.1))
        }
    })?;
    let detail = page.rows.first().and_then(|row| row.first()).cloned().unwrap_or(Value::Null);
    let server = if connection.kind == "mcp" {
        json!({
            "version": format!("MCP · {} · {}", connection.mcp_url, connection.mcp_tool),
            "database": connection.dbname,
            "user": if connection.user.is_empty() { "mcp" } else { &connection.user },
            "probe": json!(page.rows.first().cloned().unwrap_or_default()),
        })
    } else {
        json!({
            "version": detail,
            "database": connection.dbname,
            "user": connection.user,
        })
    };
    Ok(json!({
        "ok": true,
        "server": server,
        "duration_ms": started.elapsed().as_millis() as u64,
    }))
}

fn probe_sql(kind: &str) -> &'static str {
    match engine::family(kind) {
        "sqlite" | "duckdb" => "SELECT sqlite_version()",
        "mysql" => "SELECT VERSION()",
        "mssql" => "SELECT @@VERSION",
        "clickhouse" => "SELECT version()",
        "mongodb" => "{\"collection\": \"system.indexes\", \"find\": {}, \"limit\": 1}",
        "redis" => "PING",
        _ => "SELECT version()",
    }
}

/// The databases a server holds, for the picker above the tree.
pub async fn databases(connection: &Connection) -> Result<Vec<String>, ApiError> {
    let sql = match engine::family(&connection.kind) {
        "mysql" => "SHOW DATABASES",
        "mssql" => "SELECT name FROM sys.databases ORDER BY name",
        "clickhouse" => "SELECT name FROM system.databases ORDER BY name",
        "postgres" => "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY datname",
        _ => return Ok(Vec::new()),
    };
    let page = engine::run(connection, &connection.dbname, sql, 200).await?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| row.first().and_then(Value::as_str).map(str::to_string))
        .collect())
}

fn expand_home(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().expect("temp");
        let path = dir.path().to_path_buf();
        std::fs::create_dir_all(path.join("data")).expect("data dir");
        // the vault key is what sealing needs
        std::fs::write(path.join("data").join("vault.key"), [7u8; 32]).expect("key");
        let store = Store::open_at(path).expect("store");
        (dir, store)
    }

    fn body(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn a_new_connection_gets_an_id_and_engine_defaults() {
        let (_dir, mut store) = store();
        let saved = save(&mut store, &body(json!({"name": "Local", "kind": "postgres", "dbname": "demo"}))).expect("saved");
        assert!(saved["id"].as_str().unwrap_or_default().starts_with('c'));
        assert_eq!(saved["user"], json!("postgres"));
        assert_eq!(saved["port"], json!(5432));
        assert_eq!(saved["host"], json!("127.0.0.1"));
    }

    #[test]
    fn a_port_typed_in_the_form_saves_even_though_it_arrives_as_a_string() {
        // an <input type="number"> sends "5435", not 5435
        let (_dir, mut store) = store();
        let saved = save(&mut store, &body(json!({"name": "Local", "kind": "postgres", "dbname": "demo"}))).expect("saved");
        let id = saved["id"].as_str().unwrap_or_default().to_string();
        let saved = save(&mut store, &body(json!({"id": id, "kind": "postgres", "dbname": "demo", "port": "5435"}))).expect("saved");
        assert_eq!(saved["port"], json!(5435));
        let saved = save(&mut store, &body(json!({"id": id, "kind": "postgres", "dbname": "demo", "ssh_port": "2222"}))).expect("saved");
        assert_eq!(saved["ssh_port"], json!(2222));
    }

    #[test]
    fn a_kind_that_needs_an_account_is_refused_at_the_door() {
        let (_dir, mut store) = store();
        for kind in ["bigquery", "snowflake", "athena", "dynamodb", "d1"] {
            let error = save(&mut store, &body(json!({"kind": kind, "dbname": "x"}))).expect_err("refused");
            assert!(error.1.contains("unknown database type"), "{kind}: {}", error.1);
        }
    }

    #[test]
    fn a_partial_save_keeps_the_name_the_path_and_the_password() {
        let (_dir, mut store) = store();
        let created = save(&mut store, &body(json!({"name": "Demo", "kind": "sqlite", "dbname": "/tmp/a.db", "password": "secret"}))).expect("created");
        let id = created["id"].as_str().unwrap_or_default().to_string();
        let updated = save(&mut store, &body(json!({"id": id, "readonly": true}))).expect("updated");
        assert_eq!(updated["name"], json!("Demo"), "a partial save must not rename");
        assert_eq!(updated["dbname"], json!("/tmp/a.db"));
        assert_eq!(updated["readonly"], json!(true));
        let stored = store.connection(&id).expect("stored");
        assert_eq!(stored.password.as_deref(), Some("secret"), "the password survives a save that did not carry one");
    }

    #[test]
    fn a_file_engine_has_no_host_and_no_port() {
        let (_dir, mut store) = store();
        let saved = save(&mut store, &body(json!({"kind": "duckdb", "dbname": "~/analytics.duckdb"}))).expect("saved");
        assert_eq!(saved["host"], json!(""));
        assert_eq!(saved["port"], json!(0));
        assert!(
            saved["dbname"].as_str().unwrap_or_default().ends_with("/analytics.duckdb"),
            "a leading ~ is expanded: {}",
            saved["dbname"]
        );
    }

    #[test]
    fn a_password_is_never_written_in_the_clear() {
        let (dir, mut store) = store();
        save(&mut store, &body(json!({"name": "P", "kind": "postgres", "dbname": "d", "password": "hunter2"}))).expect("saved");
        let text = std::fs::read_to_string(dir.path().join("data").join("connections.json")).expect("read");
        assert!(!text.contains("hunter2"), "the file must hold the sealed value: {text}");
    }

    #[test]
    fn deleting_a_connection_that_is_not_there_says_so() {
        let (_dir, mut store) = store();
        assert!(delete(&mut store, "nope").is_err());
    }

    #[test]
    fn test_sees_the_draft_and_keep_blank_clickhouse_headers() {
        let mut saved = Connection::blank();
        saved.id = "c1".into();
        saved.kind = "mcp".into();
        saved.mcp_url = "https://mcp.example/mcp".into();
        saved.mcp_tool = "portal_query".into();
        saved.ch_headers = Some("CF-Access-Client-Id: old".into());
        saved.ch_headers_enc = "sealed".into();

        let draft = json!({
            "id": "c1",
            "mcp_tool": "blogdb_query",
            "mcp_extra_args": "{\"database\":\"blogdb\"}"
        });
        let prepared = prepare(Some(&saved), draft.as_object().expect("object")).expect("prepared");
        assert_eq!(prepared.mcp_tool, "blogdb_query", "Test must use the tool on screen");
        assert_eq!(prepared.mcp_extra_args, "{\"database\":\"blogdb\"}");
        assert_eq!(
            prepared.ch_headers.as_deref(),
            Some("CF-Access-Client-Id: old"),
            "a blank header box keeps the saved set"
        );

        let cleared = json!({"id": "c1", "ch_headers_clear": true});
        let prepared = prepare(Some(&saved), cleared.as_object().expect("object")).expect("prepared");
        assert_eq!(prepared.ch_headers.as_deref(), Some(""), "the clear checkbox removes the set");
    }

    #[test]
    fn every_connection_setting_survives_a_save_and_a_partial_edit() {
        let (_dir, mut store) = store();
        let created = save(
            &mut store,
            &body(json!({
                "name": "Settings", "kind": "postgres", "dbname": "app",
                "encryption": "require", "ai_schema": false, "ai_query": false,
                "ssh_key": "~/.ssh/id_ed25519", "mcp_server": "portal",
                "http_method": "GET", "http_sql_field": "q", "http_body_mode": "raw",
                "http_headers": "CF-Access-Client-Id: id", "http_timeout": 45,
                "flavor": "mariadb", "decrypt_columns": "card_no", "decrypt_key": "k3y",
                "decrypt_algo": "aes-256-gcm", "display_tz": "Asia/Kuala_Lumpur",
                "storage_tz": "UTC", "db_labels": {"app": "Production"},
                "mongo_srv": true, "auth_source": "admin", "redis_db": 3
            })),
        )
        .expect("saved");
        let id = created["id"].as_str().unwrap_or_default().to_string();
        let stored = store.connection(&id).expect("stored");
        assert_eq!(stored.encryption, "require");
        assert!(!stored.ai_schema);
        assert!(!stored.ai_query);
        assert_eq!(stored.ssh_key, "~/.ssh/id_ed25519");
        assert_eq!(stored.mcp_server, "portal");
        assert_eq!(stored.http_method, "GET");
        assert_eq!(stored.http_sql_field, "q");
        assert_eq!(stored.http_body_mode, "raw");
        assert_eq!(stored.http_headers, "CF-Access-Client-Id: id");
        assert_eq!(stored.http_timeout, 45);
        assert_eq!(stored.flavor, "mariadb");
        assert_eq!(stored.decrypt_columns, "card_no");
        assert_eq!(stored.decrypt_key.as_deref(), Some("k3y"));
        assert_eq!(stored.decrypt_algo, "aes-256-gcm");
        assert_eq!(stored.display_tz, "Asia/Kuala_Lumpur");
        assert_eq!(stored.db_labels.get("app").map(String::as_str), Some("Production"));
        assert!(stored.mongo_srv);
        assert_eq!(stored.redis_db, 3);
        let edit = public(&stored);
        assert_eq!(edit["ai_schema"], json!(false));
        assert_eq!(edit["decrypt_key_set"], json!(true));
        assert!(edit.get("decrypt_key").is_none(), "the key itself is not sent to the window");

        // a partial save must keep the settings the form did not carry
        save(&mut store, &body(json!({"id": id, "readonly": true}))).expect("partial");
        let stored = store.connection(&id).expect("still stored");
        assert!(!stored.ai_schema);
        assert_eq!(stored.http_method, "GET");
        assert_eq!(stored.decrypt_key.as_deref(), Some("k3y"));
        assert_eq!(stored.db_labels.get("app").map(String::as_str), Some("Production"));
    }

    #[test]
    fn a_custom_tunnel_survives_a_save_and_a_partial_edit() {
        let (_dir, mut store) = store();
        let created = save(
            &mut store,
            &body(json!({
                "name": "SSM", "kind": "postgres", "dbname": "app",
                "host": "127.0.0.1", "port": 15432,
                "tunnel_command": "aws ssm start-session --target i-123 --document-name AWS-StartPortForwardingSessionToRemoteHost",
                "tunnel_env": "AWS_PROFILE=default\\nAWS_REGION=ap-southeast-1",
                "tunnel_timeout": 40
            })),
        )
        .expect("saved");
        let id = created["id"].as_str().unwrap_or_default().to_string();
        let stored = store.connection(&id).expect("stored");
        assert!(stored.tunnel_command.contains("aws ssm start-session"));
        assert_eq!(stored.tunnel_env, "AWS_PROFILE=default\\nAWS_REGION=ap-southeast-1");
        assert_eq!(stored.tunnel_timeout, 40);
        assert_eq!(public(&stored)["tunnel_command"], stored.tunnel_command);

        // the edit form sends only the fields that changed; the tunnel must not vanish with them
        save(&mut store, &body(json!({"id": id, "readonly": true}))).expect("partial save");
        let stored = store.connection(&id).expect("still stored");
        assert!(stored.tunnel_command.contains("aws ssm start-session"));
        assert_eq!(stored.tunnel_env, "AWS_PROFILE=default\\nAWS_REGION=ap-southeast-1");
        assert_eq!(stored.tunnel_timeout, 40);
    }

    #[test]
    fn a_new_clickhouse_path_defaults_to_the_root() {
        let prepared = prepare(None, json!({"kind": "clickhouse", "dbname": "chip"}).as_object().expect("object"))
            .expect("prepared");
        assert_eq!(prepared.ch_path, "/");
        let prepared = prepare(None, json!({"kind": "clickhouse", "dbname": "chip", "ch_path": "clickhouse"}).as_object().expect("object"))
            .expect("prepared");
        assert_eq!(prepared.ch_path, "/clickhouse");
    }

    #[test]
    fn a_field_that_would_be_read_as_a_flag_is_refused() {
        // A restored bundle is how a hostile value arrives, and these fields end up as argv for ssh/psql/mysql.
        for (key, value) in [
            ("host", "-oProxyCommand=touch /tmp/pwned"),
            ("user", "-Uroot"),
            ("ssh_host", "-oProxyCommand=id"),
            ("ssh_user", "-lroot"),
            ("ssh_key", "-ikey"),
        ] {
            let mut draft = json!({"kind": "postgres", "dbname": "demo"});
            draft[key] = json!(value);
            let error = prepare(None, draft.as_object().expect("object")).expect_err("refused");
            assert!(error.1.contains("cannot start with '-'"), "{key}: {}", error.1);
        }
    }
}