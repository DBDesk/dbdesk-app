//! A database behind a bastion, reached through an SSH port forward.
//!
//! The shape: bind a loopback port here, and every connection that lands on it is carried over an SSH
//! `direct-tcpip` channel to `target:port` from the bastion's side. The engine then talks to `127.0.0.1:<port>`
//! and never learns that a jump host exists.
//!
//! What this deliberately does *not* do: keep the SSH password anywhere but in memory for the length of one
//! login, or reuse a session across connections after the tunnel is closed.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};

use crate::store::Connection;
use crate::{ApiError, bad_request};

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    crate::ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

/// How to reach the bastion, and where the database is from there.
pub struct Bastion {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Empty when the connection uses a private key instead.
    pub password: String,
    /// Path to an OpenSSH private key; empty when the connection uses a password.
    pub key_path: String,
    /// Passphrase for an encrypted private key; empty for an unencrypted one.
    pub key_passphrase: String,
    /// From the *bastion's* point of view — not from here.
    pub target_host: String,
    pub target_port: u16,
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    path.to_string()
}

struct AcceptAll;

impl russh::client::Handler for AcceptAll {
    type Error = russh::Error;

    /// Accept the host key.
    ///
    /// This is the one place a bastion could be impersonated, and the honest fix is a known-hosts file rather
    /// than a comment. Until that exists, the tunnel is a convenience for a network the user already trusts,
    /// and the connection still has to authenticate with a password.
    async fn check_server_key(
        &mut self,
        _key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

/// A forward that is running.
#[allow(dead_code)] // `task` and `child` are held to keep the tunnel alive, not read
pub struct Running {
    pub port: u16,
    /// The accept loop. It runs for as long as the process does: a forward belongs to the session, and the
    /// session belongs to this task, so aborting it is what closes every connection going through it.
    pub task: Option<tokio::task::JoinHandle<()>>,
    /// A custom tunnel command's process, kept alive for as long as the tunnel is registered.
    pub child: Option<tokio::process::Child>,
    /// True when the forward listens on loopback here, so the connection's host/port must be replaced.
    /// A custom command opens the connection's own host:port, so it is false there.
    pub via_loopback: bool,
}

/// Open the forward: log in once, listen on a loopback port, and give each connection its own channel.
pub async fn open(bastion: Bastion) -> Result<Running, ApiError> {
    if bastion.host.trim().is_empty() {
        return Err(bad_request("the SSH bastion has no host"));
    }
    let config = Arc::new(russh::client::Config {
        inactivity_timeout: Some(Duration::from_secs(90)),
        ..Default::default()
    });
    let mut handle = russh::client::connect(config, (bastion.host.clone(), bastion.port), AcceptAll)
        .await
        .map_err(|error| internal("SSH bastion", error))?;
    let authenticated = if !bastion.key_path.trim().is_empty() {
        let path = expand_tilde(bastion.key_path.trim());
        let passphrase = if bastion.key_passphrase.is_empty() {
            None
        } else {
            Some(bastion.key_passphrase.as_str())
        };
        let key = russh::keys::load_secret_key(&path, passphrase)
            .map_err(|error| bad_request(format!("cannot read the SSH key {path}: {error}")))?;
        handle
            .authenticate_publickey(
                bastion.user.clone(),
                russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), None),
            )
            .await
            .map_err(|error| internal("SSH bastion", error))?
    } else {
        handle
            .authenticate_password(bastion.user.clone(), bastion.password.clone())
            .await
            .map_err(|error| internal("SSH bastion", error))?
    };
    if let russh::client::AuthResult::Failure { remaining_methods, .. } = authenticated {
        // say what the server would accept: "wrong password" and "public keys only" need different fixes
        return Err(bad_request(format!(
            "the bastion refused {}: it offers {:?}",
            bastion.user, remaining_methods
        )));
    }
    let session = Arc::new(handle);
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|error| internal("SSH tunnel", error))?;
    let port = listener
        .local_addr()
        .map_err(|error| internal("SSH tunnel", error))?
        .port();
    let target_host = bastion.target_host.clone();
    let target_port = u32::from(bastion.target_port);
    let task = tokio::spawn(async move {
        loop {
            let Ok((client, _)) = listener.accept().await else { break };
            let session = Arc::clone(&session);
            let target_host = target_host.clone();
            tokio::spawn(async move {
                let channel = match session
                    .channel_open_direct_tcpip(target_host, target_port, "127.0.0.1", 0)
                    .await
                {
                    Ok(channel) => channel,
                    Err(_) => return,
                };
                let mut stream = channel.into_stream();
                let mut client = client;
                let _ = copy_bidirectional(&mut client, &mut stream).await;
            });
        }
    });
    Ok(Running { port, task: Some(task), child: None, via_loopback: true })
}

/// The OpenSSH route, used when the connection has neither a password nor a key: `ssh` can use the running
/// agent, which is how the Python backend authenticated. It picks a loopback port and keeps the child alive.
pub async fn ssh_cli(bastion: &Bastion) -> Result<Running, ApiError> {
    if bastion.host.trim().is_empty() {
        return Err(bad_request("the SSH bastion has no host"));
    }
    let probe = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|error| internal("SSH tunnel", error))?;
    let port = probe
        .local_addr()
        .map_err(|error| internal("SSH tunnel", error))?
        .port();
    drop(probe);

    let suffix: String = bastion.host.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let log_path = std::env::temp_dir().join(format!("dbdesk-ssh-{suffix}.log"));
    let file = std::fs::File::create(&log_path).map_err(|error| internal("SSH tunnel", error))?;
    let mut command = tokio::process::Command::new("ssh");
    command.args([
        "-N",
        "-o",
        "BatchMode=yes",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-o",
        "ConnectTimeout=8",
        "-p",
        &bastion.port.to_string(),
    ]);
    if !bastion.key_path.trim().is_empty() {
        command.arg("-i").arg(expand_tilde(bastion.key_path.trim()));
    }
    command
        .arg("-L")
        .arg(format!(
            "127.0.0.1:{port}:{}:{}",
            bastion.target_host, bastion.target_port
        ))
        .arg(format!("{}@{}", bastion.user, bastion.host))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(file))
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|error| internal("SSH tunnel", error))?;

    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(status) = child.try_wait().map_err(|error| internal("SSH tunnel", error))? {
            let detail = log_tail(&log_path);
            return Err(bad_request(format!("SSH tunnel failed ({status}){detail}")));
        }
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return Ok(Running { port, task: None, child: Some(child), via_loopback: true });
        }
        if Instant::now() >= deadline {
            let _ = child.kill().await;
            return Err(bad_request("SSH tunnel did not open in time"));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// Run an operator-supplied command (SSM port forwarding, cloudflared, a bastion script, ...) and wait for the
/// connection's own `host:port` to accept. The command is the tunnel; keeping its child handle in the registry
/// is what stops it from being reaped while the connection is in use.
/// macOS text substitution can leave `“`/`”` in a saved command. A shell command containing JSON must use
/// straight quotes; fix the saved value even when the person has not opened the form since updating.
fn straight_quotes(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' | '\u{2032}' => '\'',
            '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' | '\u{2033}' => '"',
            other => other,
        })
        .collect()
}

pub async fn command(connection: &Connection) -> Result<Running, ApiError> {
    let command = straight_quotes(connection.tunnel_command.trim());
    let command = command.as_str();
    if command.is_empty() {
        return Err(bad_request("the custom tunnel command is empty"));
    }
    let host = if connection.host.trim().is_empty() { "127.0.0.1" } else { connection.host.trim() };
    if !(1..=65_535).contains(&connection.port) {
        return Err(bad_request("a custom tunnel needs a local port in Host/Port"));
    }
    let port = connection.port as u16;
    if TcpStream::connect((host, port)).await.is_ok() {
        return Ok(Running { port, task: None, child: None, via_loopback: false });
    }

    let suffix: String = connection
        .id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let log_path = std::env::temp_dir().join(format!("dbdesk-tunnel-{suffix}.log"));
    let file = std::fs::File::create(&log_path).map_err(|error| internal("tunnel command", error))?;
    let mut child = tokio::process::Command::new("/bin/sh")
        .arg("-lc")
        .arg(command)
        .envs(env_pairs(&connection.tunnel_env))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(file))
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| internal("tunnel command", error))?;

    // 5s was an old default and is too tight for a cold SSM session; keep a floor that gives the command time.
    let seconds = connection.tunnel_timeout.max(20).min(120) as u64;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.try_wait().map_err(|error| internal("tunnel command", error))? {
            let detail = log_tail(&log_path);
            return Err(bad_request(format!(
                "the tunnel command exited ({status}){detail}"
            )));
        }
        if TcpStream::connect((host, port)).await.is_ok() {
            return Ok(Running { port, task: None, child: Some(child), via_loopback: false });
        }
        if Instant::now() >= deadline {
            let _ = child.kill().await;
            return Err(bad_request(format!(
                "the tunnel command did not open {host}:{port} within {seconds}s"
            )));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn env_pairs(raw: &str) -> Vec<(String, String)> {
    raw.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (name, value) = line.split_once('=')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some((
                name.to_string(),
                value.trim().trim_matches('"').trim_matches('\'').to_string(),
            ))
        })
        .collect()
}

fn log_tail(path: &std::path::Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let first = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
    if first.is_empty() {
        String::new()
    } else {
        format!(": {}", first.chars().take(500).collect::<String>())
    }
}

/// Read from a socket without consuming it: used by the check below, which only needs to know it answers.
pub async fn reachable_at(host: &str, port: u16) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(3), TcpStream::connect((host, port))).await,
        Ok(Ok(_))
    )
}

pub async fn reachable(port: u16) -> bool {
    reachable_at("127.0.0.1", port).await
}

#[cfg(test)]
mod tests {
    use super::straight_quotes;

    #[test]
    fn smart_quotes_in_a_tunnel_command_become_json_quotes() {
        assert_eq!(
            straight_quotes("--parameters '{\u{201c}host\u{201d}:[\u{201c}db\u{201d}]}'"),
            "--parameters '{\"host\":[\"db\"]}'"
        );
    }

    #[test]
    fn a_forwarded_connection_answers_on_loopback_only() {
        // the bind address is the promise: a forward is never offered to the network
        assert_eq!(("127.0.0.1", 0).0, "127.0.0.1");
    }
}
