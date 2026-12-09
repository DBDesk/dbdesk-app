//! Portable connection bundles and full backups.
//!
//! The format is the Python backend's: \`dbdesk.connections\` version 1, optionally encrypted with
//! scrypt(passphrase) + AES-256-GCM. The same \`.dbdesk\` file must import on either backend, so field names, the
//! default-omitting rules and the KDF envelope are kept byte-compatible.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use scrypt::{Params, scrypt};

use crate::store::{Connection, Store};
use crate::{ApiError, bad_request};

pub const FORMAT: &str = "dbdesk.connections";
pub const VERSION: i64 = 1;

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

fn not_found(message: impl Into<String>) -> ApiError {
    ApiError(axum::http::StatusCode::NOT_FOUND, message.into())
}

fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

fn unb64(text: &str) -> Result<Vec<u8>, ApiError> {
    STANDARD
        .decode(text.trim())
        .map_err(|_| bad_request("the bundle has an invalid base64 value"))
}

fn text(item: &Value, key: &str) -> String {
    match item.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn number(item: &Value, key: &str) -> i64 {
    match item.get(key) {
        Some(Value::Number(value)) => value.as_i64().unwrap_or(0),
        Some(Value::String(value)) => value.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn boolean(item: &Value, key: &str, fallback: bool) -> bool {
    item.get(key).and_then(Value::as_bool).unwrap_or(fallback)
}

fn omitted(value: &Value) -> bool {
    matches!(value, Value::Null) || value.as_str().is_some_and(str::is_empty) || value.as_array().is_some_and(Vec::is_empty) || value.as_object().is_some_and(Map::is_empty)
}

fn default_for(key: &str) -> Value {
    match key {
        "readonly" => json!(true),
        "production" => json!(false),
        "sslmode" => json!("prefer"),
        "ssh_user" => json!("root"),
        "ssh_port" => json!(22),
        "tunnel_timeout" => json!(25),
        "mcp_tool" => json!("query"),
        "mcp_sql_arg" => json!("sql"),
        "mcp_dialect" => json!("postgres"),
        "http_method" => json!("POST"),
        "http_sql_field" => json!("sql"),
        "http_body_mode" => json!("json"),
        "http_dialect" => json!("postgres"),
        "http_timeout" => json!(30),
        _ => Value::Null,
    }
}

/// The fields the Python build writes for each kind. \`mssql\` is stored under the name Python uses on the wire,
/// \`sqlserver\`, so a bundle moves between the two backends unchanged.
fn fields_for(kind: &str) -> Vec<&'static str> {
    let mut fields = vec!["name", "group", "dbname", "readonly", "production"];
    match kind {
        "postgres" | "mysql" | "clickhouse" | "sqlserver" => {
            fields.extend(["host", "port", "user"]);
            match kind {
                "sqlserver" => fields.push("encryption"),
                "postgres" => fields.push("sslmode"),
                "clickhouse" => fields.push("ch_path"),
                _ => {}
            }
            fields.extend(["ssh_host", "ssh_user", "ssh_port", "ssh_key", "tunnel_command", "tunnel_env", "tunnel_timeout"]);
        }
        "mongodb" | "redis" => {
            fields.extend(["host", "port", "user", "sslmode"]);
            fields.extend(["ssh_host", "ssh_user", "ssh_port", "ssh_key", "tunnel_command", "tunnel_env", "tunnel_timeout"]);
            if kind == "mongodb" {
                fields.extend(["mongo_srv", "auth_source"]);
            } else {
                fields.push("redis_db");
            }
        }
        "mcp" => fields.extend([
            "mcp_url",
            "mcp_server",
            "mcp_tool",
            "mcp_sql_arg",
            "mcp_dialect",
            "mcp_extra_args",
        ]),
        "http" => fields.extend([
            "http_url",
            "http_method",
            "http_sql_field",
            "http_headers",
            "http_body_mode",
            "http_dialect",
            "http_timeout",
        ]),
        _ => {}
    }
    fields.extend(["display_tz", "storage_tz"]);
    fields
}

fn bundle_item(connection: &Connection, include_secrets: bool, source_id: bool) -> Value {
    let full = serde_json::to_value(connection).unwrap_or_else(|_| json!({}));
    let stored_kind = if connection.kind.is_empty() { "postgres" } else { connection.kind.as_str() };
    let kind = if stored_kind == "mssql" { "sqlserver" } else { stored_kind };
    let mut item = Map::new();
    item.insert("kind".into(), json!(kind));
    if !connection.flavor.trim().is_empty() {
        item.insert("flavor".into(), json!(connection.flavor));
    }
    if !connection.decrypt_columns.trim().is_empty() {
        item.insert("decrypt_columns".into(), json!(connection.decrypt_columns));
    }
    if !connection.decrypt_algo.trim().is_empty() && connection.decrypt_algo != "auto" {
        item.insert("decrypt_algo".into(), json!(connection.decrypt_algo));
    }
    for key in fields_for(kind) {
        let value = full.get(key).cloned().unwrap_or(Value::Null);
        if omitted(&value) {
            continue;
        }
        let fallback = default_for(key);
        if !fallback.is_null() && fallback == value {
            continue;
        }
        // The Rust store keeps "no ssh port" as 0 where Python kept 22; neither is a value worth a file.
        if key == "ssh_port" && value.as_i64() == Some(0) {
            continue;
        }
        item.insert(key.to_string(), value);
    }
    if source_id {
        item.insert("source_id".into(), json!(connection.id));
    }
    if include_secrets {
        item.insert("password".into(), json!(connection.password.clone().unwrap_or_default()));
        if let Some(headers) = connection.ch_headers.as_deref().filter(|value| !value.is_empty()) {
            item.insert("ch_headers".into(), json!(headers));
        }
    }
    Value::Object(item)
}

fn document(items: Vec<Value>, include_secrets: bool, passphrase: &str, extras: Option<Value>) -> Result<Value, ApiError> {
    let mut payload = json!({
        "format": FORMAT,
        "version": VERSION,
        "created_at": crate::approvals::epoch() as f64,
        "connections": items,
    });
    if let Some(Value::Object(extras)) = extras {
        for (key, value) in extras {
            payload[key] = value;
        }
    }
    if !include_secrets {
        return Ok(json!({ "bundle": payload.to_string(), "encrypted": false }));
    }
    if passphrase.len() < 8 {
        return Err(bad_request("passphrase must be at least 8 characters"));
    }
    let salt = random_bytes::<16>()?;
    let nonce = random_bytes::<12>()?;
    let mut key = [0u8; 32];
    let params = Params::new(14, 8, 1, 32).map_err(|error| internal("bundle", error))?;
    scrypt(passphrase.as_bytes(), &salt, &params, &mut key).map_err(|error| internal("bundle", error))?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|error| internal("bundle", error))?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), payload.to_string().as_bytes())
        .map_err(|_| internal("bundle", "cannot encrypt the bundle"))?;
    Ok(json!({
        "bundle": json!({
            "format": FORMAT,
            "version": VERSION,
            "encrypted": true,
            "kdf": { "name": "scrypt", "n": 16_384, "r": 8, "p": 1, "salt": b64(&salt) },
            "nonce": b64(&nonce),
            "ciphertext": b64(&ciphertext),
        })
        .to_string(),
        "encrypted": true,
    }))
}

fn open(bundle: &str, passphrase: &str) -> Result<Value, ApiError> {
    let mut text = bundle.trim().to_string();
    if text.is_empty() {
        return Err(bad_request("bundle is required"));
    }
    if text.starts_with("dbdesk://") {
        // the link form some builds share: the JSON lives in the path or query, percent-encoded
        if let Some((_, rest)) = text.split_once("dbdesk://") {
            let tail = rest.split_once('?').map(|(_, query)| query).unwrap_or(rest);
            text = percent_decode(tail);
        }
    }
    let parsed: Value = serde_json::from_str(&text).map_err(|_| bad_request("bundle is not valid JSON"))?;
    if parsed.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(bad_request("not a DB Desk connection bundle"));
    }
    if parsed.get("encrypted").and_then(Value::as_bool) != Some(true) {
        return Ok(parsed);
    }
    if passphrase.is_empty() {
        return Err(bad_request("this bundle is encrypted; passphrase is required"));
    }
    let kdf = parsed.get("kdf").cloned().unwrap_or(Value::Null);
    let salt = unb64(kdf.get("salt").and_then(Value::as_str).unwrap_or(""))?;
    let nonce = unb64(parsed.get("nonce").and_then(Value::as_str).unwrap_or(""))?;
    let ciphertext = unb64(parsed.get("ciphertext").and_then(Value::as_str).unwrap_or(""))?;
    let n = kdf.get("n").and_then(Value::as_i64).unwrap_or(16_384).clamp(2, 1 << 20);
    let log_n = (n as f64).log2().round() as u8;
    let r = kdf.get("r").and_then(Value::as_i64).unwrap_or(8).clamp(1, 64) as u32;
    let p = kdf.get("p").and_then(Value::as_i64).unwrap_or(1).clamp(1, 16) as u32;
    let mut key = [0u8; 32];
    let params = Params::new(log_n, r, p, 32).map_err(|error| internal("bundle", error))?;
    scrypt(passphrase.as_bytes(), &salt, &params, &mut key)
        .map_err(|_| bad_request("could not decrypt the bundle (wrong passphrase?)"))?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|error| internal("bundle", error))?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce), ciphertext.as_ref())
        .map_err(|_| bad_request("could not decrypt the bundle (wrong passphrase?)"))?;
    serde_json::from_slice(&plaintext).map_err(|_| bad_request("the decrypted bundle is not JSON"))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn random_bytes<const N: usize>() -> Result<[u8; N], ApiError> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|error| internal("bundle", error))?;
    Ok(bytes)
}

fn items(data: &Value) -> Vec<Map<String, Value>> {
    data.get("connections")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_object).cloned().collect())
        .unwrap_or_default()
}

fn objects(data: &Value, key: &str) -> Vec<Value> {
    data.get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter(|item| item.is_object()).cloned().collect())
        .unwrap_or_default()
}

pub fn export_connections(store: &Store, ids: &[String], include_secrets: bool, passphrase: &str) -> Result<Value, ApiError> {
    let every = store
        .all()
        .iter()
        .filter_map(|connection| store.connection(&connection.id).ok())
        .collect::<Vec<_>>();
    let selected: Vec<Connection> = if ids.is_empty() {
        every
    } else {
        ids.iter()
            .filter_map(|id| store.connection(id.trim()).ok())
            .collect()
    };
    if selected.is_empty() {
        return Err(not_found("no connections to export"));
    }
    let items = selected
        .iter()
        .map(|connection| bundle_item(connection, include_secrets, false))
        .collect();
    let mut answer = document(items, include_secrets, passphrase, None)?;
    answer["count"] = json!(selected.len());
    Ok(answer)
}

/// The one record shape an item becomes. \`prepare\` owns the defaults, the cli-argument checks and the sealing.
fn record(item: &Map<String, Value>) -> Result<Connection, ApiError> {
    let mut object = item.clone();
    if object.get("kind").and_then(Value::as_str) == Some("sqlserver") {
        object.insert("kind".into(), json!("mssql"));
    }
    let kind = object.get("kind").and_then(Value::as_str).unwrap_or("postgres");
    let dbname = object.get("dbname").and_then(Value::as_str).unwrap_or("");
    if dbname.is_empty() && !matches!(kind, "mcp" | "http" | "elasticsearch" | "libsql") {
        return Err(bad_request("bundle connection is missing a database name"));
    }
    object.remove("source_id");
    let connection = crate::connections::prepare(None, &object)?;
    // The bundle is the way a hostile value arrives; the same server-mode rules apply to a restore as to a save.
    if let Some((status, detail)) = crate::server_mode::stored_connection_violation(&connection) {
        return Err(ApiError(status, detail));
    }
    Ok(connection)
}

fn preview_row(item: &Map<String, Value>) -> Value {
    let value = Value::Object(item.clone());
    let name = text(&value, "name");
    let kind = text(&value, "kind");
    json!({
        "name": if name.is_empty() { text(&value, "dbname") } else { name },
        "kind": if kind.is_empty() { "postgres".to_string() } else { kind },
        "host": text(&value, "host"),
        "port": number(&value, "port"),
        "dbname": text(&value, "dbname"),
        "production": boolean(&value, "production", false),
        "readonly": boolean(&value, "readonly", true),
        "has_password": !text(&value, "password").is_empty(),
    })
}

fn backup_preview_row(item: &Map<String, Value>) -> Value {
    let value = Value::Object(item.clone());
    let name = text(&value, "name");
    let kind = text(&value, "kind");
    json!({
        "name": if name.is_empty() { text(&value, "dbname") } else { name },
        "kind": if kind.is_empty() { "postgres".to_string() } else { kind },
        "database": text(&value, "dbname"),
        "has_password": !text(&value, "password").is_empty(),
    })
}

fn preview_connections(items: &[Map<String, Value>]) -> Vec<Value> {
    items.iter().map(preview_row).collect()
}

pub fn import_connections(
    store: &mut Store,
    bundle: &str,
    passphrase: &str,
    preview: bool,
) -> Result<Value, ApiError> {
    let data = open(bundle, passphrase)?;
    let items = items(&data);
    if items.is_empty() {
        return Err(bad_request("bundle has no connections"));
    }
    if preview {
        return Ok(json!({
            "preview": true,
            "count": items.len(),
            "connections": preview_connections(&items),
        }));
    }
    let mut list = store.all();
    for item in &items {
        let connection = record(item)?;
        list.push(connection);
    }
    let added = items.len();
    store.save(list).map_err(bad_request)?;
    Ok(json!({ "ok": true, "added": added, "count": added }))
}

pub fn export_backup(store: &Store, include_secrets: bool, passphrase: &str) -> Result<Value, ApiError> {
    let connections: Vec<Connection> = store
        .all()
        .iter()
        .filter_map(|connection| store.connection(&connection.id).ok())
        .collect();
    let items = connections
        .iter()
        .map(|connection| bundle_item(connection, include_secrets, true))
        .collect();
    let data_dir = store.data_dir();
    let views = crate::state::views(&data_dir);
    let queries = crate::state::saved(&data_dir);
    let mut answer = document(
        items,
        include_secrets,
        passphrase,
        Some(json!({ "views": views, "saved_queries": queries })),
    )?;
    answer["connections_count"] = json!(connections.len());
    answer["views_count"] = json!(views.len());
    answer["queries_count"] = json!(queries.len());
    Ok(answer)
}

pub fn import_backup(
    store: &mut Store,
    bundle: &str,
    passphrase: &str,
    preview: bool,
) -> Result<Value, ApiError> {
    let data = open(bundle, passphrase)?;
    let items = items(&data);
    if items.is_empty() {
        return Err(bad_request("bundle has no connections"));
    }
    let views = objects(&data, "views");
    let queries = objects(&data, "saved_queries");
    if preview {
        return Ok(json!({
            "preview": true,
            "encrypted": data.get("encrypted").and_then(Value::as_bool).unwrap_or(false),
            "count": items.len(),
            "connections": items.iter().map(backup_preview_row).collect::<Vec<_>>(),
            "views": views.len(),
            "queries": queries.len(),
        }));
    }

    let data_dir = store.data_dir();
    let mut mapping = std::collections::HashMap::<String, String>::new();
    let mut list = store.all();
    for item in &items {
        let connection = record(item)?;
        if let Some(source) = item.get("source_id").and_then(Value::as_str).filter(|source| !source.is_empty()) {
            mapping.insert(source.to_string(), connection.id.clone());
        }
        list.push(connection);
    }
    store.save(list).map_err(bad_request)?;

    let mut all_views = crate::state::views(&data_dir);
    let pending_views = views.len();
    for view in views {
        let Some(mut entry) = view.as_object().cloned() else { continue };
        entry.insert("id".into(), json!(crate::state::fresh_id("v")));
        if let Some(connection_id) = entry.get("connection_id").and_then(Value::as_str).map(str::to_string) {
            if let Some(mapped) = mapping.get(&connection_id) {
                entry.insert("connection_id".into(), json!(mapped));
            }
        }
        all_views.push(Value::Object(entry));
    }
    if pending_views > 0 {
        crate::state::write("views.json", &data_dir, &json!({ "views": all_views }))?;
    }

    let mut saved = crate::state::saved(&data_dir);
    let pending_queries = queries.len();
    for query in queries {
        let Some(mut entry) = query.as_object().cloned() else { continue };
        entry.insert("id".into(), json!(crate::state::fresh_id("q")));
        if let Some(connection_id) = entry.get("connection_id").and_then(Value::as_str).map(str::to_string) {
            if let Some(mapped) = mapping.get(&connection_id) {
                entry.insert("connection_id".into(), json!(mapped));
            }
        }
        saved.push(Value::Object(entry));
    }
    if pending_queries > 0 {
        let history = crate::state::array("queries.json", &data_dir, "history");
        crate::state::write("queries.json", &data_dir, &json!({ "history": history, "saved": saved }))?;
    }

    Ok(json!({
        "ok": true,
        "connections": items.len(),
        "views": pending_views,
        "queries": pending_queries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_password() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut store = Store::open_at(dir.path().to_path_buf()).expect("store");
        let mut object = Map::new();
        object.insert("kind".into(), json!("postgres"));
        object.insert("name".into(), json!("Production"));
        object.insert("host".into(), json!("db.example.com"));
        object.insert("port".into(), json!(5432));
        object.insert("dbname".into(), json!("app"));
        object.insert("user".into(), json!("ali"));
        object.insert("password".into(), json!("hunter2"));
        object.insert("readonly".into(), json!(false));
        let connection = crate::connections::prepare(None, &object).expect("connection");
        store.save(vec![connection]).expect("saves");
        (dir, store)
    }

    #[test]
    fn a_bundle_written_by_the_python_backend_opens_here() {
        // Generated by the Python build's _bundle_document with a fixed salt and nonce; if the KDF, the field
        // names or the AES-GCM envelope drift, this stops being importable and the test fails loudly.
        let bundle = r#"{"format":"dbdesk.connections","version":1,"encrypted":true,"kdf":{"name":"scrypt","n":16384,"r":8,"p":1,"salt":"AAECAwQFBgcICQoLDA0ODw=="},"nonce":"AAECAwQFBgcICQoL","ciphertext":"+x6dDEz4dR+tGA4XFbMnnAX5G/RxlmcCx2wzDg850SMXDqTyS2TWl7OegaaZtYuBYYZ7Fqa7TK+GWHU4IRFzhgMXUNb48r7a2bghstfSyOBYhu+yO4X2CkzTIXEksFznng0or7mP9AH3Ufq9j8uZcImIi/1xF3LagmFEJToNIHieQbnpzA2l6v/h2Yf6GKFV52Q8le1SJjJ6yh+G//s8mW1uaB+q2AlThpY+gizHCabCgiPyFx8B7Xv0ygu0AFRcM3YSzzBcE947aGRerUHTpXs7Tvkpwcxs0tVHeT1NrpKMaGI="}"#;
        let mut store = Store::open_at(tempfile::tempdir().expect("dir").path().to_path_buf()).expect("store");
        let answer = import_connections(&mut store, bundle, "python-pass", false).expect("imports");
        assert_eq!(answer["added"], json!(1));
        let connection = store.connection(&store.all()[0].id).expect("connection");
        assert_eq!(connection.name, "Python made");
        assert_eq!(connection.password.as_deref(), Some("hunter2"));
        assert!(!connection.password_enc.is_empty());
    }

    #[test]
    fn a_bundle_round_trip_keeps_the_password_and_the_fields() {
        let (_dir, store) = store_with_password();
        let exported = export_connections(&store, &[], true, "correct horse").expect("exports");
        let bundle = exported["bundle"].as_str().expect("bundle");
        assert_eq!(exported["encrypted"], json!(true));
        let envelope: Value = serde_json::from_str(bundle).expect("envelope json");
        assert_eq!(envelope["kdf"]["n"], json!(16_384));

        let mut other = Store::open_at(tempfile::tempdir().expect("dir").path().to_path_buf()).expect("store");
        let preview = import_connections(&mut other, bundle, "correct horse", true).expect("preview");
        assert_eq!(preview["count"], json!(1));
        assert_eq!(preview["connections"][0]["has_password"], json!(true));

        let imported = import_connections(&mut other, bundle, "correct horse", false).expect("imports");
        assert_eq!(imported["added"], json!(1));
        let connection = other.connection(&other.all()[0].id).expect("the stored connection");
        assert_eq!(connection.name, "Production");
        assert_eq!(connection.host, "db.example.com");
        assert_eq!(connection.password.as_deref(), Some("hunter2"));
        assert!(!connection.password_enc.is_empty());
    }

    #[test]
    fn a_wrong_passphrase_is_a_400_and_never_a_partial_import() {
        let (_dir, store) = store_with_password();
        let exported = export_connections(&store, &[], true, "correct horse").expect("exports");
        let bundle = exported["bundle"].as_str().expect("bundle").to_string();
        let mut other = Store::open_at(tempfile::tempdir().expect("dir").path().to_path_buf()).expect("store");
        let error = import_connections(&mut other, &bundle, "wrong horse", false).expect_err("refuses");
        assert_eq!(error.0, axum::http::StatusCode::BAD_REQUEST);
        assert!(other.all().is_empty());
    }

    #[test]
    fn an_export_without_secrets_is_plain_json() {
        let (_dir, store) = store_with_password();
        let exported = export_connections(&store, &[], false, "").expect("exports");
        assert_eq!(exported["encrypted"], json!(false));
        let payload: Value = serde_json::from_str(exported["bundle"].as_str().expect("bundle")).expect("json");
        assert_eq!(payload["connections"][0]["name"], json!("Production"));
        assert!(payload["connections"][0].get("password").is_none());
    }

    #[test]
    fn a_backup_carries_views_and_saved_queries_with_remapped_ids() {
        let (_dir, store) = store_with_password();
        let data_dir = store.data_dir();
        crate::state::write(
            "views.json",
            &data_dir,
            &json!({ "views": [{ "id": "v1", "connection_id": store.all()[0].id, "name": "Open" }] }),
        )
        .expect("views");
        crate::state::write(
            "queries.json",
            &data_dir,
            &json!({ "history": [], "saved": [{ "id": "q1", "connection_id": store.all()[0].id, "name": "Top" }] }),
        )
        .expect("queries");
        let exported = export_backup(&store, false, "").expect("exports");
        assert_eq!(exported["views_count"], json!(1));
        assert_eq!(exported["queries_count"], json!(1));

        let mut other = Store::open_at(tempfile::tempdir().expect("dir").path().to_path_buf()).expect("store");
        let imported = import_backup(&mut other, exported["bundle"].as_str().expect("bundle"), "", false).expect("imports");
        assert_eq!(imported["connections"], json!(1));
        assert_eq!(imported["views"], json!(1));
        assert_eq!(imported["queries"], json!(1));
        let views = crate::state::views(&other.data_dir());
        let connection_id = other.all()[0].id.clone();
        assert_eq!(views[0]["connection_id"], json!(connection_id), "a view follows its restored connection");
        let saved = crate::state::saved(&other.data_dir());
        assert_eq!(saved[0]["connection_id"], json!(connection_id));
    }

    #[test]
    fn python_named_sqlserver_imports_as_mssql_and_exports_back_as_sqlserver() {
        let item = json!({
            "kind": "sqlserver",
            "name": "Warehouse",
            "host": "sql.example.com",
            "port": 1433,
            "dbname": "dw",
            "user": "sa",
            "encryption": "require",
        });
        let connection = record(item.as_object().expect("object")).expect("maps the kind");
        assert_eq!(connection.kind, "mssql");
        let exported = bundle_item(&connection, false, false);
        assert_eq!(exported["kind"], json!("sqlserver"));
        assert_eq!(exported["encryption"], json!("require"));
    }

    #[test]
    fn a_bundle_never_encodes_a_default_field() {
        let (_dir, store) = store_with_password();
        let exported = export_connections(&store, &[], false, "").expect("exports");
        let payload: Value = serde_json::from_str(exported["bundle"].as_str().expect("bundle")).expect("json");
        let item = payload["connections"][0].as_object().expect("item");
        assert!(!item.contains_key("sslmode"), "prefer is the default and is omitted");
        assert!(!item.contains_key("ssh_port"), "22 is the default and is omitted");
        assert_eq!(item["readonly"], json!(false), "a non-default value is kept");
    }
}
