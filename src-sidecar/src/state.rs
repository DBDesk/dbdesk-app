//! The app's own memory: preferences, window state, drafts, views, saved queries, history.
//!
//! None of this is a database. It is what the window remembers between launches, and it has to live on disk
//! beside `connections.json` because the app is served from a sidecar on a free port: every launch is a new
//! origin, so the webview's localStorage starts empty every time.
//!
//! Two rules hold everywhere in here:
//!
//! - a file is written by replacing it (write a temporary, then rename), so a crash mid-write cannot leave a
//!   half-JSON file that refuses to load;
//! - a corrupt or missing file is an empty answer, never an error. Losing a saved query is annoying; refusing
//!   to start is worse.

use std::path::Path;
use std::sync::Mutex;

use serde_json::{Map, Value, json};

use crate::{ApiError, bad_request};

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

/// A JSON document on disk, written whole and replaced atomically.
pub fn read(name: &str, data_dir: &Path) -> Value {
    let path = data_dir.join(name);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null)
}

pub fn write(name: &str, data_dir: &Path, value: &Value) -> Result<(), ApiError> {
    let path = data_dir.join(name);
    let temporary = path.with_extension("tmp");
    std::fs::create_dir_all(data_dir).map_err(|error| internal("data folder", error))?;
    std::fs::write(&temporary, serde_json::to_string_pretty(value).unwrap_or_default())
        .map_err(|error| internal("data folder", error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, &path).map_err(|error| internal("data folder", error))
}

/// Read-or-default, as an object.
pub fn object(name: &str, data_dir: &Path) -> Map<String, Value> {
    match read(name, data_dir) {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

pub fn array(name: &str, data_dir: &Path, key: &str) -> Vec<Value> {
    match read(name, data_dir) {
        Value::Object(map) => map.get(key).and_then(Value::as_array).cloned().unwrap_or_default(),
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

// --------------------------------------------------------------------------- preferences

pub const DEFAULT_TIMEOUT: i64 = 30;
pub const APPEARANCES: [&str; 3] = ["system", "light", "dark"];

#[derive(Clone, Debug)]
pub struct Prefs {
    pub notifications: bool,
    pub appearance: String,
    pub query_timeout: i64,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { notifications: true, appearance: "system".to_string(), query_timeout: DEFAULT_TIMEOUT }
    }
}

pub fn prefs(data_dir: &Path) -> Prefs {
    let map = object("prefs.json", data_dir);
    let mut prefs = Prefs::default();
    if let Some(flag) = map.get("notifications").and_then(Value::as_bool) {
        prefs.notifications = flag;
    }
    if let Some(appearance) = map.get("appearance").and_then(Value::as_str) {
        if APPEARANCES.contains(&appearance) {
            prefs.appearance = appearance.to_string();
        }
    }
    if let Some(seconds) = map.get("query_timeout").and_then(Value::as_i64) {
        // 0 means "no timeout"; anything else is clamped to something a person would actually set
        prefs.query_timeout = if seconds <= 0 { 0 } else { seconds.clamp(5, 3600) };
    }
    prefs
}

pub fn save_prefs(data_dir: &Path, body: &Map<String, Value>) -> Result<Prefs, ApiError> {
    let mut current = prefs(data_dir);
    if let Some(flag) = body.get("notifications").and_then(Value::as_bool) {
        current.notifications = flag;
    }
    if let Some(appearance) = body.get("appearance").and_then(Value::as_str) {
        let appearance = appearance.to_ascii_lowercase();
        if !APPEARANCES.contains(&appearance.as_str()) {
            return Err(bad_request(format!("appearance must be one of {}", APPEARANCES.join(", "))));
        }
        current.appearance = appearance;
    }
    if let Some(seconds) = body.get("query_timeout").and_then(Value::as_i64) {
        current.query_timeout = if seconds <= 0 { 0 } else { seconds.clamp(5, 3600) };
    }
    let value = json!({
        "notifications": current.notifications,
        "appearance": current.appearance,
        "query_timeout": current.query_timeout,
    });
    write("prefs.json", data_dir, &value)?;
    Ok(current)
}

// --------------------------------------------------------------------------- window state

pub const UI_STATE_LIMIT: usize = 512 * 1024;
const UI_STATE_KEYS: usize = 40;

/// Merge string keys into the window's memory. It is a key/value store, not a document store: anything that is
/// not a short string is ignored rather than serialised into a file that grows without bound.
pub fn merge_ui_state(data_dir: &Path, body: &Map<String, Value>) -> Result<Value, ApiError> {
    let mut state = object("ui-state.json", data_dir);
    for (key, value) in body {
        if key.len() < 120 {
            if let Some(text) = value.as_str() {
                state.insert(key.clone(), json!(text));
            }
        }
    }
    let mut encoded = Value::Object(state.clone());
    if serde_json::to_string(&encoded).map(|text| text.len()).unwrap_or(0) > UI_STATE_LIMIT {
        // the oversized thing is always a stale tab list: keep the newest keys instead of refusing the write
        let tail: Map<String, Value> = state.iter().rev().take(UI_STATE_KEYS).map(|(k, v)| (k.clone(), v.clone())).collect();
        encoded = Value::Object(tail);
    }
    write("ui-state.json", data_dir, &encoded)?;
    Ok(encoded)
}

// --------------------------------------------------------------------------- saved queries and history

pub fn history(data_dir: &Path, limit: usize) -> Vec<Value> {
    let mut items = array("queries.json", data_dir, "history");
    items.reverse(); // newest first, which is how the panel lists them
    items.truncate(limit);
    items
}

pub fn push_history(data_dir: &Path, entry: Value, keep: usize) -> Result<(), ApiError> {
    let mut items = array("queries.json", data_dir, "history");
    items.push(entry);
    if items.len() > keep {
        let cut = items.len() - keep;
        items.drain(0..cut);
    }
    let saved = array("queries.json", data_dir, "saved");
    write("queries.json", data_dir, &json!({ "history": items, "saved": saved }))
}

pub fn clear_history(data_dir: &Path) -> Result<(), ApiError> {
    let saved = array("queries.json", data_dir, "saved");
    write("queries.json", data_dir, &json!({ "history": [], "saved": saved }))
}

pub fn saved(data_dir: &Path) -> Vec<Value> {
    array("queries.json", data_dir, "saved")
}

pub fn save_query(data_dir: &Path, body: &Map<String, Value>) -> Result<Value, ApiError> {
    let sql = body.get("sql").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if sql.is_empty() {
        return Err(bad_request("sql is required"));
    }
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("Untitled query")
        .to_string();
    let entry = json!({
        "id": fresh_id("q"),
        "name": name,
        "sql": sql,
        "connection_id": body.get("connection_id").and_then(Value::as_str).unwrap_or(""),
        "database": body.get("database").and_then(Value::as_str).unwrap_or(""),
        "created_at": crate::approvals::epoch(),
    });
    let mut items = saved(data_dir);
    items.push(entry.clone());
    let history = array("queries.json", data_dir, "history");
    write("queries.json", data_dir, &json!({ "history": history, "saved": items }))?;
    Ok(entry)
}

pub fn delete_saved(data_dir: &Path, id: &str) -> Result<(), ApiError> {
    let mut items = saved(data_dir);
    let before = items.len();
    items.retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
    if items.len() == before {
        return Err(bad_request("no saved query with that id"));
    }
    let history = array("queries.json", data_dir, "history");
    write("queries.json", data_dir, &json!({ "history": history, "saved": items }))
}

// --------------------------------------------------------------------------- views

pub fn views(data_dir: &Path) -> Vec<Value> {
    array("views.json", data_dir, "views")
}

/// A view is a saved filter + sort + column order for one table: the grid's settings, by name.
pub fn save_view(data_dir: &Path, body: &Map<String, Value>) -> Result<Value, ApiError> {
    let mut items = views(data_dir);
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| fresh_id("v"));
    let mut entry = Value::Object(body.clone());
    if let Some(object) = entry.as_object_mut() {
        object.insert("id".into(), json!(id));
        object.insert("updated_at".into(), json!(crate::approvals::epoch()));
    }
    let known = items.iter().position(|item| item.get("id").and_then(Value::as_str) == Some(id.as_str()));
    match known {
        Some(index) => items[index] = entry.clone(),
        None => items.push(entry.clone()),
    }
    write("views.json", data_dir, &json!({ "views": items }))?;
    Ok(entry)
}

pub fn delete_view(data_dir: &Path, id: &str) -> Result<(), ApiError> {
    let mut items = views(data_dir);
    let before = items.len();
    items.retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
    if items.len() == before {
        return Err(bad_request("no view with that id"));
    }
    write("views.json", data_dir, &json!({ "views": items }))
}

// --------------------------------------------------------------------------- connection drafts

/// A draft is a connection someone asked the agent to add but nobody has saved: it is reviewed, then applied
/// or dismissed. Kept apart from `connections.json` on purpose — an unreviewed draft is not a connection.
pub fn drafts(data_dir: &Path) -> Vec<Value> {
    array("drafts.json", data_dir, "drafts")
        .into_iter()
        .filter(|item| item.get("status").and_then(Value::as_str) == Some("pending"))
        .collect()
}

pub fn decide_draft(data_dir: &Path, id: &str, action: &str) -> Result<Value, ApiError> {
    if action != "applied" && action != "dismissed" {
        return Err(bad_request("unknown draft action"));
    }
    let mut items = array("drafts.json", data_dir, "drafts");
    let entry = items
        .iter_mut()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
        .ok_or_else(|| bad_request("draft not found"))?;
    if let Some(object) = entry.as_object_mut() {
        object.insert("status".into(), json!(action));
        object.insert("updated_at".into(), json!(crate::approvals::epoch()));
    }
    let decided = entry.clone();
    write("drafts.json", data_dir, &json!({ "drafts": items }))?;
    Ok(decided)
}

// --------------------------------------------------------------------------- ids

static COUNTER: Mutex<u64> = Mutex::new(0);

/// A short id, stable enough for a file that lives on one machine: time, counter and process.
pub fn fresh_id(prefix: &str) -> String {
    let mut counter = COUNTER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *counter += 1;
    format!(
        "{prefix}{}{:02x}",
        crate::approvals::epoch(),
        (*counter as u64) & 0xff
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    #[test]
    fn prefs_default_to_notifications_on_and_the_system_theme() {
        let dir = home();
        let prefs = prefs(&dir.path().join("data"));
        assert!(prefs.notifications);
        assert_eq!(prefs.appearance, "system");
        assert_eq!(prefs.query_timeout, DEFAULT_TIMEOUT);
    }

    #[test]
    fn a_pref_is_written_and_read_back() {
        let dir = home();
        let data = dir.path().join("data");
        let mut body = Map::new();
        body.insert("appearance".into(), json!("dark"));
        body.insert("query_timeout".into(), json!(120));
        save_prefs(&data, &body).expect("saved");
        let prefs = prefs(&data);
        assert_eq!(prefs.appearance, "dark");
        assert_eq!(prefs.query_timeout, 120);
    }

    #[test]
    fn an_unknown_appearance_is_refused_rather_than_stored() {
        let dir = home();
        let mut body = Map::new();
        body.insert("appearance".into(), json!("neon"));
        assert!(save_prefs(&dir.path().join("data"), &body).is_err());
    }

    #[test]
    fn a_corrupt_file_reads_as_empty_instead_of_failing_to_start() {
        let dir = home();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).expect("dir");
        std::fs::write(data.join("views.json"), b"{ this is not json").expect("write");
        assert!(views(&data).is_empty());
        assert!(prefs(&data).notifications);
    }

    #[test]
    fn history_is_newest_first_and_bounded() {
        let dir = home();
        let data = dir.path().join("data");
        for index in 0..3 {
            push_history(&data, json!({ "sql": format!("select {index}") }), 10).expect("push");
        }
        let items = history(&data, 10);
        assert_eq!(items[0]["sql"], json!("select 2"), "newest first");
        assert_eq!(items.len(), 3);
        for index in 0..20 {
            push_history(&data, json!({ "sql": format!("q{index}") }), 10).expect("push");
        }
        assert_eq!(history(&data, 100).len(), 10, "the file does not grow forever");
    }

    #[test]
    fn a_saved_query_needs_sql_and_gets_an_id() {
        let dir = home();
        let data = dir.path().join("data");
        let mut empty = Map::new();
        assert!(save_query(&data, &empty).is_err());
        empty.insert("sql".into(), json!("select 1"));
        let entry = save_query(&data, &empty).expect("saved");
        assert!(entry["id"].as_str().unwrap_or_default().starts_with('q'));
        assert_eq!(saved(&data).len(), 1);
        let id = entry["id"].as_str().unwrap_or_default().to_string();
        delete_saved(&data, &id).expect("deleted");
        assert!(saved(&data).is_empty());
    }

    #[test]
    fn a_view_upserts_by_id_instead_of_piling_up_copies() {
        let dir = home();
        let data = dir.path().join("data");
        let mut first = Map::new();
        first.insert("id".into(), json!("v1"));
        first.insert("table".into(), json!("people"));
        save_view(&data, &first).expect("saved");
        let mut second = Map::new();
        second.insert("id".into(), json!("v1"));
        second.insert("table".into(), json!("people2"));
        save_view(&data, &second).expect("saved");
        let items = views(&data);
        assert_eq!(items.len(), 1, "one view, updated");
        assert_eq!(items[0]["table"], json!("people2"));
    }

    fn seed_draft(data: &Path, name: &str) -> String {
        let id = fresh_id("d");
        write(
            "drafts.json",
            data,
            &json!({ "drafts": [{ "id": id, "name": name, "status": "pending" }] }),
        )
        .expect("seeded");
        id
    }

    #[test]
    fn a_draft_is_pending_until_someone_decides() {
        let dir = home();
        let data = dir.path().join("data");
        let id = seed_draft(&data, "New");
        assert_eq!(drafts(&data).len(), 1);
        decide_draft(&data, &id, "applied").expect("decided");
        assert!(drafts(&data).is_empty(), "an applied draft is no longer pending");
    }

    #[test]
    fn an_unknown_draft_action_is_refused() {
        let dir = home();
        let data = dir.path().join("data");
        let id = seed_draft(&data, "New");
        assert!(decide_draft(&data, &id, "maybe").is_err());
    }
}
