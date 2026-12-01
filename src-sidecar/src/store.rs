//! The connection store and its vault, byte-compatible with the Python sidecar.
//!
//! Two things must match exactly or the two backends cannot take turns: the JSON in
//! `$DBDESK_HOME/data/connections.json`, and the sealed secrets in it — AES-256-GCM, key in
//! `data/vault.key`, `dbdesk` as associated data, `v1:` plus base64url(nonce ‖ ciphertext+tag).

use std::path::PathBuf;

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
    /// Does this connection expect TLS? `require` and the verify-* modes mean yes; `prefer` means try.
    pub fn ssl(&self) -> bool {
        matches!(
            self.sslmode.trim().to_ascii_lowercase().as_str(),
            "require" | "verify-ca" | "verify-full"
        )
    }
}

#[derive(Clone, Debug, Deserialize)]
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
    #[serde(default)]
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
    #[serde(default)]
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
    connections: Vec<Connection>,
}

#[derive(Deserialize)]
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
        Ok(Store { home, connections })
    }

    pub fn public_connections(&self) -> Result<Vec<PublicConnection>, String> {
        self.connections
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
            .connections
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
