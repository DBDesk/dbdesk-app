//! The connection store and its vault, byte-compatible with the Python sidecar.
//!
//! Two things must match exactly or the two backends cannot take turns: the JSON in
//! `$DBDESK_HOME/data/connections.json`, and the sealed secrets in it — AES-256-GCM, key in
//! `data/vault.key`, `dbdesk` as associated data, `v1:` plus base64url(nonce ‖ ciphertext+tag).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use serde::Deserialize;
use serde_json::{Map, Value};

fn default_true() -> bool {
    true
}
fn default_post() -> String {
    "POST".into()
}
fn default_sql() -> String {
    "sql".into()
}
fn default_json() -> String {
    "json".into()
}
fn default_30() -> i64 {
    30
}
fn default_auto() -> String {
    "auto".into()
}
fn default_utc() -> String {
    "UTC".into()
}
fn default_admin() -> String {
    "admin".into()
}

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
            ch_path: "/".into(),
            ch_headers_enc: String::new(),
            ch_headers: None,
            ch_header_names: Vec::new(),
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
            ssh_key_passphrase_enc: String::new(),
            ssh_key_passphrase: None,
            encryption: String::new(),
            ai_schema: true,
            ai_query: true,
            ssh_key: String::new(),
            mcp_server: String::new(),
            http_method: "POST".into(),
            http_sql_field: "sql".into(),
            http_body_mode: "json".into(),
            http_headers: String::new(),
            http_timeout: 30,
            flavor: String::new(),
            decrypt_columns: String::new(),
            decrypt_key_enc: String::new(),
            decrypt_key: None,
            decrypt_algo: "auto".into(),
            display_tz: String::new(),
            storage_tz: "UTC".into(),
            db_labels: BTreeMap::new(),
            mongo_srv: false,
            auth_source: "admin".into(),
            redis_db: 0,
            tunnel_command: String::new(),
            tunnel_env: String::new(),
            tunnel_timeout: 25,
            token: None,
            extra: Map::new(),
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
    pub encryption: String,
    #[serde(default = "default_true")]
    pub ai_schema: bool,
    #[serde(default = "default_true")]
    pub ai_query: bool,
    #[serde(default)]
    pub ssh_key: String,
    #[serde(default)]
    pub mcp_server: String,
    #[serde(default = "default_post")]
    pub http_method: String,
    #[serde(default = "default_sql")]
    pub http_sql_field: String,
    #[serde(default = "default_json")]
    pub http_body_mode: String,
    #[serde(default)]
    pub http_headers: String,
    #[serde(default = "default_30")]
    pub http_timeout: i64,
    #[serde(default)]
    pub flavor: String,
    #[serde(default)]
    pub decrypt_columns: String,
    #[serde(default)]
    pub decrypt_key_enc: String,
    #[serde(default, skip_serializing)]
    pub decrypt_key: Option<String>,
    #[serde(default = "default_auto")]
    pub decrypt_algo: String,
    #[serde(default)]
    pub display_tz: String,
    #[serde(default = "default_utc")]
    pub storage_tz: String,
    #[serde(default)]
    pub db_labels: BTreeMap<String, String>,
    #[serde(default)]
    pub mongo_srv: bool,
    #[serde(default = "default_admin")]
    pub auth_source: String,
    #[serde(default)]
    pub redis_db: i64,
    /// The path of the ClickHouse HTTP endpoint; "/" unless it is mounted on a subpath.
    #[serde(default)]
    pub ch_path: String,
    /// Custom ClickHouse headers (Cloudflare Access, ...), sealed like a password.
    #[serde(default)]
    pub ch_headers_enc: String,
    #[serde(default, skip_serializing)]
    pub ch_headers: Option<String>,
    /// Names only, so the window can say *which* headers are saved without ever returning their values.
    #[serde(default)]
    pub ch_header_names: Vec<String>,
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
    #[serde(default)]
    pub ssh_key_passphrase_enc: String,
    #[serde(default, skip_serializing)]
    pub ssh_key_passphrase: Option<String>,
    /// A command that opens `host:port` (SSM port forwarding, cloudflared, a bastion script, ...).
    #[serde(default)]
    pub tunnel_command: String,
    /// KEY=VALUE per line, merged into the tunnel command's environment.
    #[serde(default)]
    pub tunnel_env: String,
    /// How long to wait for a custom tunnel to start listening, in seconds.
    #[serde(default)]
    pub tunnel_timeout: i64,
    /// Not stored: filled in by `Store::connection` so engines never see a sealed secret.
    #[serde(skip)]
    pub token: Option<String>,
    /// Fields another backend (or a newer DB Desk) wrote are carried through a save instead of being dropped.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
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

    /// The stored connection, with its password unsealed when the store holds one.
    pub fn connection(&self, id: &str) -> Result<Connection, String> {
        let mut connection = self
            .rows()
            .iter()
            .find(|connection| connection.id == id)
            .cloned()
            .ok_or_else(|| format!("no connection with id {id}"))?;
        // A sealed value that cannot be opened is treated as absent, exactly like the Python build's decrypt:
        // a fresh install with a restored connections file but no matching vault.key should open the app and
        // ask for the password again, not fail every request with a vault error.
        if connection.password.is_none() && !connection.password_enc.is_empty() {
            connection.password = self.decrypt(&connection.password_enc).ok().filter(|value| !value.is_empty());
        }
        if connection.ssh_password.is_none() && !connection.ssh_password_enc.is_empty() {
            connection.ssh_password = self.decrypt(&connection.ssh_password_enc).ok().filter(|value| !value.is_empty());
        }
        if connection.ssh_key_passphrase.is_none() && !connection.ssh_key_passphrase_enc.is_empty() {
            connection.ssh_key_passphrase =
                self.decrypt(&connection.ssh_key_passphrase_enc).ok().filter(|value| !value.is_empty());
        }
        if connection.ch_headers.is_none() && !connection.ch_headers_enc.is_empty() {
            connection.ch_headers = self.decrypt(&connection.ch_headers_enc).ok().filter(|value| !value.is_empty());
        }
        if connection.decrypt_key.is_none() && !connection.decrypt_key_enc.is_empty() {
            connection.decrypt_key = self.decrypt(&connection.decrypt_key_enc).ok().filter(|value| !value.is_empty());
        }
        connection.token = self.token(&connection)?;
        // An MCP connection keeps its OAuth token in the token store (`mcp_tokens.json`), which is what
        // /api/mcp/authorize writes — not in the connection record. Reading only the record is why an *authorized*
        // server used to be queried with no bearer token at all and answered `{"error":"unauthorized"}` as if
        // nobody had ever authorized it. Resolving it here fixes every caller at once: tree, columns, rows, run,
        // and the AI agent all receive a connection that already carries its token.
        if connection.token.is_none() && connection.kind == "mcp" {
            connection.token = self.oauth_token(&connection.mcp_url);
        }
        Ok(connection)
    }

    /// A still-valid OAuth access token for an MCP server, unsealed from the token store.
    ///
    /// Expired tokens are deliberately *not* refreshed here: refreshing needs the network, and this runs while a
    /// connection is being read. `/api/mcp/inspect` and `/api/mcp/authorize` refresh through
    /// [`crate::mcp::access_token`], which is async; a stale token surfaces as a clear "press Authorize" error
    /// rather than a silent empty one.
    pub fn oauth_token(&self, url: &str) -> Option<String> {
        if url.trim().is_empty() {
            return None;
        }
        let path = self.data_dir().join("mcp_tokens.json");
        let text = std::fs::read_to_string(path).ok()?;
        let file: serde_json::Value = serde_json::from_str(&text).ok()?;
        let entry = file.get("servers")?.get(url)?.as_object()?;
        let sealed = entry.get("access_enc").and_then(serde_json::Value::as_str)?;
        if sealed.is_empty() {
            return None;
        }
        let expires_at = entry.get("expires_at").and_then(serde_json::Value::as_i64).unwrap_or(0);
        if expires_at > 0 && expires_at <= crate::approvals::epoch() as i64 + 60 {
            return None;
        }
        self.decrypt(sealed).ok().filter(|token| !token.is_empty())
    }

    /// A gateway token, unsealed when the store holds one.
    pub fn token(&self, connection: &Connection) -> Result<Option<String>, String> {
        // `http_headers_enc` is a header block, not a bearer token; HTTP gateways authenticate through their
        // headers. Only an MCP connection has an OAuth bearer token in this field.
        let sealed = &connection.mcp_token_enc;
        if sealed.is_empty() {
            return Ok(None);
        }
        let Ok(plain) = self.decrypt(sealed) else { return Ok(None) };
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
                if let Some(passphrase) = connection.ssh_key_passphrase.take() {
                    connection.ssh_key_passphrase_enc = if passphrase.is_empty() {
                        String::new()
                    } else {
                        self.seal(&passphrase).unwrap_or_default()
                    };
                }
                if let Some(headers) = connection.ch_headers.take() {
                    connection.ch_header_names = header_names(&headers);
                    connection.ch_headers_enc = if headers.trim().is_empty() {
                        String::new()
                    } else {
                        self.seal(&headers).unwrap_or_default()
                    };
                }
                if let Some(key) = connection.decrypt_key.take() {
                    connection.decrypt_key_enc = if key.trim().is_empty() {
                        String::new()
                    } else {
                        self.seal(&key).unwrap_or_default()
                    };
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
        let dir = self.data_dir();
        let path = dir.join("vault.key");
        match std::fs::read(&path) {
            Ok(bytes) => return checked_key(&path, bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
        // First use on a fresh install: the Python build created the key here, the Rust port did not, so an
        // encrypted token or password turned into "vault.key: No such file or directory". Create it atomically;
        // `create_new` makes two concurrent first uses agree on the one key that won.
        std::fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|error| format!("vault: {error}"))?;
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                use std::io::Write;
                file.write_all(&key).map_err(|error| format!("{}: {error}", path.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                }
                Ok(key.to_vec())
            }
            // someone else won the race between the read and the create: use their key
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
                checked_key(&path, bytes)
            }
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }
}

fn checked_key(path: &std::path::Path, bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if bytes.len() != 32 {
        return Err(format!("{}: a vault key is 32 bytes, this is {}", path.display(), bytes.len()));
    }
    Ok(bytes)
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

/// The names in a `Name: value` header block, for the window's "Saved:" line. Values are never exposed here.
pub fn header_names(raw: &str) -> Vec<String> {
    let mut names: Vec<String> = raw
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (name, _) = line.split_once(':')?;
            let name = name.trim();
            (!name.is_empty()).then(|| name.to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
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
        let all = store.all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].kind, "postgres");
    }

    #[test]
    fn a_fresh_install_creates_the_vault_key_on_first_secret() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = Store::open_at(dir.path().to_path_buf()).expect("store opens");
        let sealed = store.seal("first").expect("seals with a new key");
        assert_eq!(store.decrypt(&sealed).expect("opens"), "first");
        let key = std::fs::read(store.data_dir().join("vault.key")).expect("key exists");
        assert_eq!(key.len(), 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.data_dir().join("vault.key")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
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

    #[test]
    fn header_names_are_names_only() {
        assert_eq!(
            header_names("# a comment\nCF-Access-Client-Id: id\nCF-Access-Client-Secret : s3cret\n:bad"),
            vec!["CF-Access-Client-Id".to_string(), "CF-Access-Client-Secret".to_string()]
        );
    }

    #[test]
    fn clickhouse_headers_are_sealed_named_and_never_returned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = Store::open_at(dir.path().to_path_buf()).expect("store");
        std::fs::create_dir_all(store.data_dir()).expect("data");
        std::fs::write(store.data_dir().join("vault.key"), [7u8; 32]).expect("key");
        let mut connection = Connection::blank();
        connection.id = "ch".into();
        connection.kind = "clickhouse".into();
        connection.ch_headers =
            Some("CF-Access-Client-Id: id\nCF-Access-Client-Secret: s3cret".to_string());
        store.save(vec![connection]).expect("saves");

        let text = std::fs::read_to_string(store.data_dir().join("connections.json")).expect("file");
        assert!(!text.contains("s3cret"), "header values must be sealed on disk: {text}");
        let loaded = store.connection("ch").expect("loads");
        assert_eq!(
            loaded.ch_headers.as_deref(),
            Some("CF-Access-Client-Id: id\nCF-Access-Client-Secret: s3cret")
        );
        let public = crate::connections::public(&loaded);
        assert_eq!(public["ch_headers_set"], serde_json::json!(true));
        assert!(public.get("ch_headers").is_none(), "the value is never sent to the window");
        assert!(public["ch_header_names"]
            .as_array()
            .expect("names")
            .iter()
            .any(|name| name == "CF-Access-Client-Secret"));
    }

    #[test]
    fn fields_from_another_backend_survive_a_save() {
        let dir = tempfile::tempdir().expect("tempdir");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).expect("data");
        std::fs::write(
            data.join("connections.json"),
            serde_json::json!({"connections": [{
                "id": "x", "kind": "postgres", "tunnel_command": "ssh -L 1:2:3 bastion"
            }]})
            .to_string(),
        )
        .expect("seed");
        let mut store = Store::open_at(dir.path().to_path_buf()).expect("store");
        let all = store.all();
        store.save(all).expect("saves");
        let text = std::fs::read_to_string(data.join("connections.json")).expect("file");
        assert!(text.contains("tunnel_command"), "an unknown field was dropped on save: {text}");
    }
}

    #[test]
    fn an_authorized_mcp_connection_carries_its_token() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = Store::open_at(dir.path().to_path_buf()).expect("store opens");
        let mut connection = Connection::blank();
        connection.id = "c1".into();
        connection.kind = "mcp".into();
        connection.mcp_url = "https://mcp.example/mcp".into();
        store.save(vec![connection]).expect("saves");
        // the vault key is what sealing needs; the app writes it at first launch
        std::fs::create_dir_all(store.data_dir()).expect("data dir");
        std::fs::write(store.data_dir().join("vault.key"), [7u8; 32]).expect("key");

        // the shape /api/mcp/authorize writes: tokens keyed by server URL, sealed with the same vault
        let sealed = store.seal("tok-123").expect("seals");
        let tokens = format!(
            "{{\"servers\":{{\"https://mcp.example/mcp\":{{\"access_enc\":{},\"expires_at\":{}}}}}}}",
            serde_json::to_string(&sealed).unwrap(),
            crate::approvals::epoch() as i64 + 3600
        );
        std::fs::create_dir_all(store.data_dir()).unwrap();
        std::fs::write(store.data_dir().join("mcp_tokens.json"), tokens).unwrap();

        let loaded = store.connection("c1").expect("loads");
        assert_eq!(loaded.token.as_deref(), Some("tok-123"), "an authorized server must be queried with its token");
    }

    #[test]
    fn an_expired_mcp_token_is_not_used() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = Store::open_at(dir.path().to_path_buf()).expect("store opens");
        let mut connection = Connection::blank();
        connection.id = "c2".into();
        connection.kind = "mcp".into();
        connection.mcp_url = "https://mcp.example/mcp".into();
        store.save(vec![connection]).expect("saves");
        std::fs::create_dir_all(store.data_dir()).expect("data dir");
        std::fs::write(store.data_dir().join("vault.key"), [7u8; 32]).expect("key");

        let sealed = store.seal("stale").expect("seals");
        let tokens = format!(
            "{{\"servers\":{{\"https://mcp.example/mcp\":{{\"access_enc\":{},\"expires_at\":{}}}}}}}",
            serde_json::to_string(&sealed).unwrap(),
            crate::approvals::epoch() as i64 - 3600
        );
        std::fs::create_dir_all(store.data_dir()).unwrap();
        std::fs::write(store.data_dir().join("mcp_tokens.json"), tokens).unwrap();

        let loaded = store.connection("c2").expect("loads");
        assert_eq!(loaded.token, None, "an expired token must not be sent; the caller refreshes or asks");
    }
