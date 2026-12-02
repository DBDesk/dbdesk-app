//! The connection store and its vault, byte-compatible with the Python sidecar.
//!
//! Two things must match exactly or the two backends cannot take turns: the JSON in
//! `$DBDESK_HOME/data/connections.json`, and the sealed secrets in it — AES-256-GCM, key in
//! `data/vault.key`, `dbdesk` as associated data, `v1:` plus base64url(nonce ‖ ciphertext+tag).

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const AAD: &[u8] = b"dbdesk";
const SECRET_FIELDS: [&str; 6] = [
    "password",
    "password_enc",
    "ch_headers",
    "ch_headers_enc",
    "decrypt_key",
    "decrypt_key_enc",
];

impl Connection {
    /// A connection with every field present; the save path starts from it when creating.
    pub fn blank() -> Connection {
        Connection {
            id: "test".into(),
            name: "test".into(),
            kind: "postgres".into(),
            host: "127.0.0.1".into(),
            port: 1,
            dbname: "db".into(),
            user: "u".into(),
            database: "db".into(),
            readonly: false,
            production: false,
            group: String::new(),
            password_enc: String::new(),
            password: None,
            sslmode: String::new(),
            mcp_dialect: String::new(),
            mcp_url: String::new(),
            mcp_tool: String::new(),
            mcp_sql_arg: String::new(),
            mcp_extra_args: String::new(),
            mcp_token_enc: String::new(),
            http_url: String::new(),
            http_dialect: String::new(),
            http_headers_enc: String::new(),
            http_sql_arg: String::new(),
            ssh_host: String::new(),
            ssh_port: 0,
            ssh_user: String::new(),
            ssh_password_enc: String::new(),
            ssh_password: None,
            token: None,
        }
    }

    /// Does this connection expect TLS? `require` and the verify-* modes mean yes; `prefer` means try.
    pub fn ssl(&self) -> bool {
        matches!(
            self.sslmode.trim().to_ascii_lowercase().as_str(),
            "require" | "verify-ca" | "verify-full"
        )
    }
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub struct Connection {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: i64,
    #[serde(default)]
    pub dbname: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub production: bool,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub password_enc: String,
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
    #[serde(default)]
    pub sslmode: String,
    #[serde(default)]
    pub mcp_dialect: String,
    #[serde(default)]
    pub mcp_url: String,
    #[serde(default)]
    pub mcp_tool: String,
    #[serde(default)]
    pub mcp_sql_arg: String,
    #[serde(default)]
    pub mcp_extra_args: String,
    #[serde(default)]
    pub mcp_token_enc: String,
    #[serde(default)]
    pub http_url: String,
    #[serde(default)]
    pub http_dialect: String,
    #[serde(default)]
    pub http_headers_enc: String,
    #[serde(default)]
    pub http_sql_arg: String,
    /// The bastion in front of the database, when there is one. Empty means "connect directly".
    #[serde(default)]
    pub ssh_host: String,
    #[serde(default)]
    pub ssh_port: u16,
    #[serde(default)]
    pub ssh_user: String,
    #[serde(default)]
    pub ssh_password_enc: String,
    /// Same contract as `password`: plain only when the file holds it unsealed, `_enc` otherwise.
    #[serde(default, skip_serializing)]
    pub ssh_password: Option<String>,
    /// Not stored: filled in by `Store::connection` so engines never see a sealed secret.
    #[serde(skip)]
    pub token: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PublicConnection {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub host: String,
    pub port: i64,
    pub dbname: String,
    pub user: String,
    pub database: String,
    pub readonly: bool,
    pub production: bool,
    pub group: String,
}

#[derive(Clone)]
pub struct Store {
    home: PathBuf,
    /// Shared, because axum hands the same store to every request and a save must be visible to the next one.
    connections: Arc<RwLock<Vec<Connection>>>,
}

#[derive(Deserialize, serde::Serialize)]
struct File {
    #[serde(default)]
    connections: Vec<Connection>,
}

impl Store {
    pub fn open() -> Result<Store, String> {
        Store::open_at(home_dir()?)
    }

    /// Same store, at a home the caller names — tests do not get to rewrite the process environment.
    pub fn open_at(home: PathBuf) -> Result<Store, String> {
        let path = home.join("data").join("connections.json");
        let connections = if path.exists() {
            let text = std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            let parsed: File = serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
            parsed.connections
        } else {
            Vec::new()
        };
        Ok(Store { home, connections: Arc::new(RwLock::new(connections)) })
    }

    pub fn public_connections(&self) -> Result<Vec<PublicConnection>, String> {
        self.rows()
            .iter()
            .map(|connection| {
                Ok(PublicConnection {
                    id: connection.id.clone(),
                    name: connection.name.clone(),
                    kind: connection.kind.clone(),
                    host: connection.host.clone(),
                    port: connection.port,
                    dbname: connection.dbname.clone(),
                    user: connection.user.clone(),
                    database: connection.database.clone(),
                    readonly: connection.readonly,
                    production: connection.production,
                    group: connection.group.clone(),
                })
            })
            .collect()
    }

    /// The stored connection, with its password unsealed when the store holds one.
    pub fn connection(&self, id: &str) -> Result<Connection, String> {
        let mut connection = self
            .rows()
            .iter()
            .find(|connection| connection.id == id)
            .cloned()
            .ok_or_else(|| format!("no connection with id {id}"))?;
        if connection.password.is_none() && !connection.password_enc.is_empty() {
            connection.password = Some(self.decrypt(&connection.password_enc)?);
        }
        if connection.ssh_password.is_none() && !connection.ssh_password_enc.is_empty() {
            connection.ssh_password = Some(self.decrypt(&connection.ssh_password_enc)?);
        }
        connection.token = self.token(&connection)?;
        Ok(connection)
    }

    /// A gateway token, unsealed when the store holds one.
    pub fn token(&self, connection: &Connection) -> Result<Option<String>, String> {
        let sealed = if !connection.mcp_token_enc.is_empty() {
            &connection.mcp_token_enc
        } else {
            &connection.http_headers_enc
        };
        if sealed.is_empty() {
            return Ok(None);
        }
        let plain = self.decrypt(sealed)?;
        Ok(if plain.is_empty() { None } else { Some(plain) })
    }

    /// Write the list back. Replacing the file is what makes a save atomic: a crash mid-write cannot leave a
    /// half-written connections file behind.
    pub fn save(&mut self, connections: Vec<Connection>) -> Result<(), String> {
        let path = self.home.join("data").join("connections.json");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        let temporary = path.with_extension("tmp");
        // secrets are written sealed: the plain password never reaches the file
        let sealed: Vec<Connection> = connections
            .into_iter()
            .map(|mut connection| {
                if let Some(password) = connection.password.take() {
                    connection.password_enc = self.seal(&password).unwrap_or_default();
                }
                if let Some(ssh) = connection.ssh_password.take() {
                    connection.ssh_password_enc = self.seal(&ssh).unwrap_or_default();
                }
                connection.token = None;
                connection
            })
            .collect();
        let payload = serde_json::to_string_pretty(&File { connections: sealed.clone() })
            .map_err(|error| format!("connections: {error}"))?;
        std::fs::write(&temporary, payload).map_err(|error| format!("{}: {error}", temporary.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&temporary, &path).map_err(|error| format!("{}: {error}", path.display()))?;
        if let Ok(mut guard) = self.connections.write() {
            *guard = sealed;
        }
        Ok(())
    }

    /// Every stored connection, secrets sealed.
    pub fn all(&self) -> Vec<Connection> {
        self.rows()
    }

    fn rows(&self) -> Vec<Connection> {
        self.connections.read().map(|guard| guard.clone()).unwrap_or_default()
    }

    /// A copy that can be handed to `save`, which needs `&mut` for the vault key.
    pub fn snapshot(&self) -> Store {
        Store { home: self.home.clone(), connections: Arc::new(RwLock::new(self.rows())) }
    }

    /// Re-read the file after a save, so every handler sees the connections that are now on disk.
    pub fn reload(&self) {
        let path = self.home.join("data").join("connections.json");
        let fresh = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<File>(&text).map(|file| file.connections).unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        if let Ok(mut guard) = self.connections.write() {
            *guard = fresh;
        }
    }

    /// The folder the sidecar keeps `connections.json`, `vault.key` and `ai.json` in.
    pub fn data_dir(&self) -> std::path::PathBuf {
        self.home.join("data")
    }

    /// Seal a value the way connections are sealed, so a key on disk is never a key in the clear.
    pub fn seal(&self, plain: &str) -> Result<String, String> {
        use aes_gcm::aead::Aead;
        use aes_gcm::KeyInit;
        let key = self.key()?;
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|error| format!("vault: {error}"))?;
        let mut nonce = [0u8; 12];
        {
            use aes_gcm::aead::rand_core::RngCore;
            let mut rng = aes_gcm::aead::OsRng;
            rng.fill_bytes(&mut nonce);
        }
        let sealed = cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: plain.as_bytes(), aad: AAD })
            .map_err(|_| "vault: cannot seal this value".to_string())?;
        let mut body = nonce.to_vec();
        body.extend_from_slice(&sealed);
        Ok(format!("v1:{}", URL_SAFE.encode(body)))
    }

    pub fn decrypt(&self, token: &str) -> Result<String, String> {
        if token.is_empty() {
            return Ok(String::new());
        }
        let Some(body) = token.strip_prefix("v1:") else {
            return Ok(token.to_string());
        };
        let raw = URL_SAFE
            .decode(body)
            .map_err(|error| format!("vault: {error}"))?;
        if raw.len() < 13 {
            return Err("vault: sealed value is too short".into());
        }
        let key = self.key()?;
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|error| format!("vault: {error}"))?;
        let nonce = Nonce::from_slice(&raw[..12]);
        let plain = cipher
            .decrypt(nonce, Payload { msg: &raw[12..], aad: AAD })
            .map_err(|_| "vault: cannot open the sealed value with this vault key".to_string())?;
        String::from_utf8(plain).map_err(|error| format!("vault: {error}"))
    }

    fn key(&self) -> Result<Vec<u8>, String> {
        let path = self.home.join("data").join("vault.key");
        let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        if bytes.len() != 32 {
            return Err(format!("{}: a vault key is 32 bytes, this is {}", path.display(), bytes.len()));
        }
        Ok(bytes)
    }
}

fn home_dir() -> Result<PathBuf, String> {
    if let Ok(home) = std::env::var("DBDESK_HOME") {
        if !home.is_empty() {
            return Ok(PathBuf::from(home));
        }
    }
    let base = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var("HOME").ok().map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| "no home directory".to_string())?;
    Ok(base.join("dbdesk"))
}

/// What the app may see of a stored connection: everything except the sealed secrets.
#[allow(dead_code)] // the typed public list is what the routes use; this is for ad-hoc redaction
pub fn strip_secrets(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| !SECRET_FIELDS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), strip_secrets(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_value_opens_with_the_key_that_sealed_it() {
        // sealed by the Python sidecar's own format: v1: + base64url(nonce ‖ ciphertext+tag)
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).expect("data dir");
        let key = [7u8; 32];
        std::fs::write(data.join("vault.key"), key).expect("key");

        let cipher = Aes256Gcm::new_from_slice(&key).expect("cipher");
        let nonce = [3u8; 12];
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload { msg: b"s3cret", aad: AAD },
            )
            .expect("seal");
        let mut blob = nonce.to_vec();
        blob.extend_from_slice(&sealed);
        let token = format!("v1:{}", URL_SAFE.encode(blob));

        std::fs::write(
            data.join("connections.json"),
            serde_json::json!({"connections": [
                {"id": "pg", "kind": "postgres", "host": "127.0.0.1", "port": 5432,
                 "dbname": "app", "user": "app", "password_enc": token, "readonly": true}
            ]})
            .to_string(),
        )
        .expect("store");

        let store = Store::open_at(dir.path().to_path_buf()).expect("store opens");
        let connection = store.connection("pg").expect("connection");
        assert_eq!(connection.password.as_deref(), Some("s3cret"));
        let public = store.public_connections().expect("public list");
        assert_eq!(public.len(), 1);
        assert_eq!(public[0].kind, "postgres");
    }

    #[test]
    fn an_unsealed_token_is_returned_as_it_is() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(dir.path().join("data")).expect("data dir");
        let store = Store::open_at(dir.path().to_path_buf()).expect("store opens");
        assert_eq!(store.decrypt("plain-text").expect("passes through"), "plain-text");
    }

    #[test]
    fn secrets_never_reach_the_window() {
        let value = serde_json::json!({
            "id": "x", "password_enc": "v1:aaa", "ch_headers_enc": "v1:bbb", "name": "X"
        });
        let public = strip_secrets(&value);
        assert!(public.get("password_enc").is_none());
        assert!(public.get("ch_headers_enc").is_none());
        assert_eq!(public.get("name").and_then(Value::as_str), Some("X"));
    }
}
