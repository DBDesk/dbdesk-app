//! `~/.ssh/config`, read rather than retyped.
//!
//! The tunnel talks SSH through `russh`, which knows nothing about OpenSSH's config file — so an alias like
//! `bastion-prod` would fail where `ssh bastion-prod` works. This module reads the file and resolves the alias to
//! what the tunnel actually needs: hostname, port, user, and the identity file if the host names one.
//!
//! Deliberately not a full implementation. `Host` patterns with `*` or `?` are skipped (they are rules, not
//! destinations), `Match` blocks are skipped, and `Include` is not followed — a file that needs those is a file
//! whose hosts are better typed than guessed.

use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SshHost {
    pub alias: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub identity_file: String,
}

/// Parse the text of an OpenSSH config into the hosts a person could pick.
pub fn parse(text: &str) -> Vec<SshHost> {
    let mut out: Vec<SshHost> = Vec::new();
    let mut current: Vec<SshHost> = Vec::new();
    let mut in_match = false;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once(|c: char| c == '=' || c.is_whitespace()) {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().trim_start_matches('=').trim().to_string()),
            None => continue,
        };
        // `Host a b c` opens one destination per name; every following field applies to all of them.
        match key.as_str() {
            "host" => {
                in_match = false;
                current = value
                    .split_whitespace()
                    .filter(|pattern| !pattern.contains('*') && !pattern.contains('?') && !pattern.starts_with('!'))
                    .map(|alias| SshHost {
                        alias: alias.to_string(),
                        host: String::new(),
                        port: 0,
                        user: String::new(),
                        identity_file: String::new(),
                    })
                    .collect();
                out.extend(current.iter().cloned());
            }
            "match" => {
                // a Match block applies conditionally; we cannot honour the condition, so ignore its fields
                in_match = true;
                current.clear();
            }
            _ if in_match || current.is_empty() => {}
            "hostname" => current.iter_mut().for_each(|h| h.host = value.clone()),
            "user" => current.iter_mut().for_each(|h| h.user = value.clone()),
            "port" => {
                if let Ok(port) = value.parse::<u16>() {
                    current.iter_mut().for_each(|h| h.port = port);
                }
            }
            "identityfile" => current
                .iter_mut()
                .for_each(|h| h.identity_file = value.replace("%d", "~")),
            _ => {}
        }
        // fields are applied to the copies already pushed, so keep the working set in step with them
        let tail = out.len().saturating_sub(current.len());
        for (index, host) in current.iter().enumerate() {
            out[tail + index] = host.clone();
        }
    }

    // an alias with no HostName is its own hostname, exactly as OpenSSH treats it
    for host in out.iter_mut() {
        if host.host.is_empty() {
            host.host = host.alias.clone();
        }
        if host.port == 0 {
            host.port = 22;
        }
        if host.user.is_empty() {
            host.user = "root".to_string();
        }
    }
    out.retain(|host| !host.alias.is_empty());
    out
}

/// The hosts in this machine's config, or an empty list when there is no file to read.
pub fn read_config() -> Vec<SshHost> {
    let home = std::env::var("HOME").unwrap_or_default();
    if home.is_empty() {
        return Vec::new();
    }
    let path = std::path::Path::new(&home).join(".ssh").join("config");
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_simple_host_resolves_to_what_the_tunnel_needs() {
        let hosts = parse("Host bastion-prod\n  HostName bastion.chip-in.asia\n  User deploy\n  Port 2222\n");
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].alias, "bastion-prod");
        assert_eq!(hosts[0].host, "bastion.chip-in.asia");
        assert_eq!(hosts[0].port, 2222);
        assert_eq!(hosts[0].user, "deploy");
    }

    #[test]
    fn an_alias_without_a_hostname_is_its_own_host() {
        let hosts = parse("Host example.com\n  User wan\n");
        assert_eq!(hosts[0].host, "example.com");
        assert_eq!(hosts[0].port, 22);
    }

    #[test]
    fn wildcards_and_match_blocks_are_skipped() {
        let hosts = parse(
            "Host *\n  User nobody\n\nMatch host bastion\n  User ignored\n\nHost real\n  HostName 10.0.0.4\n",
        );
        assert_eq!(hosts.len(), 1, "only the concrete host survives: {hosts:?}");
        assert_eq!(hosts[0].alias, "real");
        assert_eq!(hosts[0].host, "10.0.0.4");
        assert_eq!(hosts[0].user, "root", "the wildcard's User must not leak");
    }

    #[test]
    fn one_block_can_name_several_destinations() {
        let hosts = parse("Host a b\n  HostName shared.example.com\n");
        assert_eq!(hosts.len(), 2);
        assert!(hosts.iter().all(|h| h.host == "shared.example.com"));
    }

    #[test]
    fn an_identity_file_is_carried_over() {
        let hosts = parse("Host vps\n  HostName vps.example.com\n  IdentityFile ~/.ssh/id_ed25519\n");
        assert_eq!(hosts[0].identity_file, "~/.ssh/id_ed25519");
    }
}
