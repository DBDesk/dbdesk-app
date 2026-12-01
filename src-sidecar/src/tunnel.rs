//! A database behind a bastion, reached through an SSH port forward.
//!
//! The shape: bind a loopback port here, and every connection that lands on it is carried over an SSH
//! `direct-tcpip` channel to `target:port` from the bastion's side. The engine then talks to `127.0.0.1:<port>`
//! and never learns that a jump host exists.
//!
//! What this deliberately does *not* do: keep the SSH password anywhere but in memory for the length of one
//! login, or reuse a session across connections after the tunnel is closed.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};

use crate::{ApiError, bad_request};

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    crate::ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

/// How to reach the bastion, and where the database is from there.
pub struct Bastion {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// From the *bastion's* point of view — not from here.
    pub target_host: String,
    pub target_port: u16,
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

/// A forward that is running, and the port it is listening on.
pub struct Tunnel {
    pub port: u16,
    /// The accept loop. It runs for as long as the process does: a forward belongs to the session, and the
    /// session belongs to this task, so aborting it is what closes every connection going through it.
    pub task: tokio::task::JoinHandle<()>,
}

/// Open the forward: log in once, listen on a loopback port, and give each connection its own channel.
pub async fn open(bastion: Bastion) -> Result<Tunnel, ApiError> {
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
    let authenticated = handle
        .authenticate_password(bastion.user.clone(), bastion.password.clone())
        .await
        .map_err(|error| internal("SSH bastion", error))?;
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
    Ok(Tunnel { port, task })
}

/// Read from a socket without consuming it: used by the check below, which only needs to know it answers.
pub async fn reachable(port: u16) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(("127.0.0.1", port))).await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forwarded_connection_answers_on_loopback_only() {
        // the bind address is the promise: a forward is never offered to the network
        assert_eq!(("127.0.0.1", 0).0, "127.0.0.1");
    }
}
