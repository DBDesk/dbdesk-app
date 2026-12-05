//! Bringing TablePlus connections across.
//!
//! TablePlus keeps the connection list in a property list beside its own app data, and the passwords in the
//! macOS keychain under the label `TablePlus` and an account named `<connection-id>_database`. This module
//! reads the list, maps a driver to a DB Desk kind, and copies the ones a person picks.
//!
//! Two rules shape it:
//!
//! - **Nothing is guessed.** A driver DB Desk does not speak, or a ClickHouse connection on its native port
//!   (DB Desk talks to ClickHouse over HTTP), is listed with the reason and cannot be imported.
//! - **Passwords are opt-in.** Existence is cheap, but reading a secret makes macOS ask for permission once
//!   per item, so the secret is only touched when the person ticks the box and presses Import.
//!
//! macOS only. On another platform the route answers `available: false` and the window shows why.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::store::{Connection, Store};
use crate::{ApiError, bad_request};

/// One TablePlus connection, already translated to DB Desk's vocabulary.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub kind: String,
    pub host: String,
    pub port: i64,
    pub dbname: String,
    pub user: String,
    pub group: String,
    pub ssh_host: String,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub over_ssh: bool,
    pub private_key: bool,
    pub production: bool,
    pub importable: bool,
    pub note: String,
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn number(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0) != 0,
        Some(Value::String(text)) => text == "1" || text.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Where TablePlus keeps its data on this Mac.
pub fn data_dir() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let home = std::env::var("HOME").ok().filter(|home| !home.is_empty())?;
    let dir = PathBuf::from(home)
        .join("Library/Application Support/com.tinyapp.TablePlus/Data");
    dir.join("Connections.plist").is_file().then_some(dir)
}

/// `plutil` turns a binary or XML plist into JSON without a dependency, and it is present on every Mac.
fn plist_json(path: &Path) -> Result<Value, String> {
    let output = std::process::Command::new("plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(path)
        .output()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{}: {}", path.display(), detail.trim()));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| format!("{}: {error}", path.display()))
}

/// Map a TablePlus driver name to the kind DB Desk stores.
fn kind_for(driver: &str) -> Option<&'static str> {
    match driver.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => Some("postgres"),
        "mysql" | "mariadb" => Some("mysql"),
        "mongo" | "mongodb" => Some("mongodb"),
        "redis" => Some("redis"),
        "sqlite" => Some("sqlite"),
        "clickhouse" => Some("clickhouse"),
        "sqlserver" | "mssql" => Some("mssql"),
        "oracle" => Some("oracle"),
        "cassandra" => Some("cassandra"),
        _ => None,
    }
}

/// Turn the parsed `Connections.plist` and `ConnectionGroups.plist` into entries.
pub fn entries_from(connections: &[Value], groups: &[Value]) -> Vec<Entry> {
    let group_name = |id: &str| -> String {
        groups
            .iter()
            .find(|group| text(group.get("ID")) == id)
            .map(|group| text(group.get("Name")))
            .unwrap_or_default()
    };
    let mut out: Vec<Entry> = connections
        .iter()
        .filter_map(|connection| {
            let id = text(connection.get("ID"));
            if id.is_empty() {
                return None;
            }
            let driver = text(connection.get("Driver"));
            let host = text(connection.get("DatabaseHost"));
            let port = number(connection.get("DatabasePort"));
            let over_ssh = flag(connection.get("isOverSSH"));
            let private_key = flag(connection.get("isUsePrivateKey"));
            let kind = kind_for(&driver).unwrap_or("");
            let mut note = String::new();
            let mut importable = !kind.is_empty();
            if kind.is_empty() {
                note = if driver.is_empty() {
                    "TablePlus does not name a driver for this connection".to_string()
                } else {
                    format!("DB Desk does not speak {driver}")
                };
            } else if kind == "clickhouse" && matches!(port, 9000 | 9001) {
                importable = false;
                note = "DB Desk talks to ClickHouse over HTTP (8123), not the native port TablePlus is using"
                    .to_string();
            } else if !over_ssh && !host.is_empty() && host != "127.0.0.1" && host != "localhost" {
                note = "Direct connection".to_string();
            } else if !over_ssh && (host == "127.0.0.1" || host == "localhost") {
                let server = text(connection.get("ServerAddress"));
                if !server.is_empty() && server != "127.0.0.1" && server != "localhost" {
                    note = format!("Needs the local tunnel on port {port} to be running");
                }
            }
            if over_ssh && private_key {
                note = "Uses an SSH private key; DB Desk's tunnel asks for a password".to_string();
            }
            Some(Entry {
                id,
                name: text(connection.get("ConnectionName")),
                driver,
                kind: kind.to_string(),
                host,
                port,
                dbname: text(connection.get("DatabaseName")),
                user: text(connection.get("DatabaseUser")),
                group: group_name(&text(connection.get("GroupID"))),
                ssh_host: if over_ssh { text(connection.get("ServerAddress")) } else { String::new() },
                ssh_port: if over_ssh {
                    number(connection.get("ServerPort")).clamp(1, u16::MAX as i64) as u16
                } else {
                    0
                },
                ssh_user: if over_ssh { text(connection.get("ServerUser")) } else { String::new() },
                over_ssh,
                private_key,
                production: text(connection.get("Enviroment")).eq_ignore_ascii_case("production"),
                importable,
                note,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.group
            .to_ascii_lowercase()
            .cmp(&b.group.to_ascii_lowercase())
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    out
}

/// Read TablePlus's own list. `available: false` is a normal answer, not an error.
pub fn entries() -> Result<Vec<Entry>, ApiError> {
    let Some(dir) = data_dir() else {
        return Ok(Vec::new());
    };
    let connections = plist_json(&dir.join("Connections.plist")).map_err(internal)?;
    let groups_path = dir.join("ConnectionGroups.plist");
    let groups = if groups_path.is_file() {
        plist_json(&groups_path).unwrap_or(Value::Array(Vec::new()))
    } else {
        Value::Array(Vec::new())
    };
    let list = connections.as_array().cloned().unwrap_or_default();
    let groups = groups.as_array().cloned().unwrap_or_default();
    Ok(entries_from(&list, &groups))
}

fn internal(message: String) -> ApiError {
    ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("TablePlus: {message}"))
}

/// What the window is shown. No secrets, and no keychain calls: reading one would make macOS ask permission
/// before the person has even picked a connection.
pub fn public_entry(entry: &Entry) -> Value {
    json!({
        "id": entry.id,
        "name": entry.name,
        "driver": entry.driver,
        "kind": entry.kind,
        "host": entry.host,
        "port": entry.port,
        "dbname": entry.dbname,
        "user": entry.user,
        "group": entry.group,
        "ssh_host": entry.ssh_host,
        "ssh_port": entry.ssh_port,
        "ssh_user": entry.ssh_user,
        "over_ssh": entry.over_ssh,
        "private_key": entry.private_key,
        "production": entry.production,
        "importable": entry.importable,
        "note": entry.note,
    })
}

pub fn list() -> Result<Value, ApiError> {
    let available = data_dir().is_some();
    let entries = entries()?;
    Ok(json!({
        "available": available,
        "source": data_dir().map(|dir| dir.display().to_string()).unwrap_or_default(),
        "connections": entries.iter().map(public_entry).collect::<Vec<_>>(),
    }))
}

/// A password from TablePlus's keychain item, if the person allows it.
///
/// `security` shows the permission sheet; the timeout keeps a sheet nobody answers from holding the import
/// forever. A denied or missing item is not an error — the connection still comes across without a password.
async fn keychain(account: &str) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut command = tokio::process::Command::new("security");
    command
        .args(["find-generic-password", "-l", "TablePlus", "-a", account, "-w"])
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(25), command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let secret = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!secret.is_empty()).then_some(secret)
}

/// Copy the selected entries into the store.
///
/// Names already in DB Desk are skipped rather than duplicated: running the import twice must not double the
/// sidebar. Returns counts and the per-connection outcome so the window can say what happened.
pub async fn import(
    store: &mut Store,
    ids: &[String],
    with_passwords: bool,
) -> Result<Value, ApiError> {
    if ids.is_empty() {
        return Err(bad_request("choose at least one TablePlus connection"));
    }
    let all = entries()?;
    import_entries(store, &all, ids, with_passwords).await
}

/// The copying half, separated from reading TablePlus so the rules can be tested without a Mac's app data.
pub async fn import_entries(
    store: &mut Store,
    all: &[Entry],
    ids: &[String],
    with_passwords: bool,
) -> Result<Value, ApiError> {
    if ids.is_empty() {
        return Err(bad_request("choose at least one TablePlus connection"));
    }
    let existing = store.all();
    let taken: Vec<String> = existing
        .iter()
        .map(|connection| connection.name.trim().to_ascii_lowercase())
        .collect();
    let mut list = existing;
    let mut imported: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut passwords = 0usize;
    let mut ssh_passwords = 0usize;

    for id in ids {
        let Some(entry) = all.iter().find(|entry| &entry.id == id) else {
            skipped.push(json!({ "id": id, "name": "", "reason": "not in TablePlus any more" }));
            continue;
        };
        if !entry.importable {
            skipped.push(json!({ "id": id, "name": entry.name, "reason": entry.note }));
            continue;
        }
        let folded = entry.name.trim().to_ascii_lowercase();
        if taken.contains(&folded) {
            skipped.push(json!({ "id": id, "name": entry.name, "reason": "already in DB Desk" }));
            continue;
        }
        let mut connection = Connection::blank();
        connection.id = crate::state::fresh_id("c");
        connection.name = entry.name.clone();
        connection.kind = entry.kind.clone();
        connection.host = entry.host.clone();
        connection.port = entry.port;
        connection.dbname = entry.dbname.clone();
        connection.user = entry.user.clone();
        connection.group = entry.group.clone();
        connection.sslmode = "prefer".to_string();
        connection.production = entry.production;
        connection.ssh_host = entry.ssh_host.clone();
        connection.ssh_port = entry.ssh_port;
        connection.ssh_user = entry.ssh_user.clone();
        if with_passwords {
            if let Some(secret) = keychain(&format!("{}_database", entry.id)).await {
                connection.password = Some(secret);
                passwords += 1;
            }
            if entry.over_ssh {
                if let Some(secret) = keychain(&format!("{}_server", entry.id)).await {
                    connection.ssh_password = Some(secret);
                    ssh_passwords += 1;
                }
            }
        }
        imported.push(json!({
            "id": connection.id,
            "name": connection.name,
            "password": connection.password.is_some(),
            "ssh_password": connection.ssh_password.is_some(),
        }));
        list.push(connection);
    }

    if !imported.is_empty() {
        store.save(list).map_err(bad_request)?;
    }
    Ok(json!({
        "imported": imported,
        "skipped": skipped,
        "passwords": passwords,
        "ssh_passwords": ssh_passwords,
        "passwords_requested": with_passwords,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection(id: &str, name: &str, driver: &str, host: &str, port: i64) -> Value {
        json!({
            "ID": id,
            "ConnectionName": name,
            "Driver": driver,
            "DatabaseHost": host,
            "DatabasePort": port.to_string(),
            "DatabaseName": "db",
            "DatabaseUser": "user",
            "GroupID": "g1",
        })
    }

    #[test]
    fn drivers_become_the_kinds_dbdesk_knows() {
        assert_eq!(kind_for("PostgreSQL"), Some("postgres"));
        assert_eq!(kind_for("MariaDB"), Some("mysql"));
        assert_eq!(kind_for("Mongo"), Some("mongodb"));
        assert_eq!(kind_for("SomethingElse"), None);
    }

    #[test]
    fn a_group_id_becomes_its_name_and_a_native_clickhouse_port_is_refused() {
        let groups = vec![json!({ "ID": "g1", "Name": "CHIP RDS" })];
        let connections = vec![
            connection("1", "Settlement", "PostgreSQL", "127.0.0.1", 5433),
            connection("2", "CX", "ClickHouse", "127.0.0.1", 9001),
        ];
        let entries = entries_from(&connections, &groups);
        let settlement = entries.iter().find(|entry| entry.name == "Settlement").expect("settlement");
        assert_eq!(settlement.group, "CHIP RDS");
        assert!(settlement.importable);
        let clickhouse = entries.iter().find(|entry| entry.name == "CX").expect("cx");
        assert!(!clickhouse.importable, "native ClickHouse is not DB Desk's HTTP interface");
        assert!(clickhouse.note.contains("8123"));
    }

    #[test]
    fn ssh_is_copied_only_when_tableplus_says_it_uses_ssh() {
        let connections = vec![
            json!({
                "ID": "1", "ConnectionName": "Direct", "Driver": "PostgreSQL",
                "DatabaseHost": "db.example", "DatabasePort": "5432",
                "ServerAddress": "bastion.example", "ServerPort": "22", "ServerUser": "wan",
                "isOverSSH": 0
            }),
            json!({
                "ID": "2", "ConnectionName": "Over SSH", "Driver": "MySQL",
                "DatabaseHost": "127.0.0.1", "DatabasePort": "3306",
                "ServerAddress": "bastion.example", "ServerPort": "2222", "ServerUser": "wan",
                "isOverSSH": 1
            }),
        ];
        let entries = entries_from(&connections, &[]);
        assert!(entries[0].ssh_host.is_empty(), "a local tunnel is not an SSH target");
        assert_eq!(entries[1].ssh_host, "bastion.example");
        assert_eq!(entries[1].ssh_port, 2222);
    }

    fn entry(id: &str, name: &str) -> Entry {
        Entry {
            id: id.into(),
            name: name.into(),
            driver: "PostgreSQL".into(),
            kind: "postgres".into(),
            host: "db".into(),
            port: 5432,
            dbname: "db".into(),
            user: "user".into(),
            group: "CHIP".into(),
            ssh_host: String::new(),
            ssh_port: 0,
            ssh_user: String::new(),
            over_ssh: false,
            private_key: false,
            production: false,
            importable: true,
            note: String::new(),
        }
    }

    #[tokio::test]
    async fn importing_twice_does_not_duplicate_a_name() {
        let dir = tempfile::tempdir().expect("temp");
        let mut store = Store::open_at(dir.path().to_path_buf()).expect("store");
        std::fs::create_dir_all(store.data_dir()).expect("data");
        std::fs::write(store.data_dir().join("vault.key"), [7u8; 32]).expect("key");
        let mut existing = Connection::blank();
        existing.id = "old".into();
        existing.name = "Settlement".into();
        store.save(vec![existing]).expect("saves");

        let all = vec![entry("1", "Settlement"), entry("2", "New Database")];
        let first = import_entries(&mut store, &all, &["1".into(), "2".into()], false)
            .await
            .expect("imports");
        assert_eq!(first["imported"].as_array().map(Vec::len), Some(1));
        assert_eq!(first["skipped"].as_array().map(Vec::len), Some(1), "{first}");
        assert_eq!(store.all().len(), 2, "the duplicate was not pushed");

        let again = import_entries(&mut store, &all, &["2".into()], false).await.expect("second run");
        assert_eq!(again["imported"].as_array().map(Vec::len), Some(0));
        assert!(
            again["skipped"][0]["reason"].as_str().unwrap_or("").contains("already"),
            "{again}"
        );
    }
}
