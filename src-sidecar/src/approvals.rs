//! Writes, and the approval that has to exist first.
//!
//! A read is a read: it costs nothing and changes nothing. A write is not, so the sidecar will not run one on
//! the strength of a request alone — the statement has to be approved, the approval has to name exactly the
//! statement being run (a hash of the connection and the text), and it has to be still valid. Every attempt,
//! approved or refused, is written to an audit log with a timestamp, so the question "what changed, and who
//! said yes" has an answer later.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Approval {
    pub token: String,
    pub connection_id: String,
    pub statement: String,
    pub digest: String,
    pub expires_at: u64,
}

#[derive(Default)]
pub struct Approvals {
    issued: Mutex<HashMap<String, Approval>>,
}

impl Approvals {
    /// Approve one statement, once, for a short while.
    pub fn issue(&self, connection_id: &str, statement: &str, ttl: Duration) -> Approval {
        let digest = digest(connection_id, statement);
        let now = epoch();
        let approval = Approval {
            token: fresh_token(&digest, now),
            connection_id: connection_id.to_string(),
            statement: statement.to_string(),
            digest,
            expires_at: now + ttl.as_secs(),
        };
        if let Ok(mut issued) = self.issued.lock() {
            issued.insert(approval.token.clone(), approval.clone());
        }
        approval
    }

    /// Take the approval, if this exact statement was approved and the approval has not run out.
    ///
    /// A *successful* claim spends it, so an approval is one write and not a key that keeps working. A refused
    /// claim leaves it alone: a mistyped statement must not burn the approval the user just gave.
    pub fn claim(&self, token: &str, connection_id: &str, statement: &str) -> Result<Approval, String> {
        let mut issued = self.issued.lock().map_err(|_| "approvals: lock poisoned")?;
        let approval = issued
            .get(token)
            .ok_or("this statement has no approval, or the approval was already used")?
            .clone();
        if approval.expires_at < epoch() {
            issued.remove(token);
            return Err("the approval has run out; approve the statement again".into());
        }
        if approval.connection_id != connection_id {
            return Err("the approval was given for a different connection".into());
        }
        if approval.digest != digest(connection_id, statement) {
            return Err("the approval was given for a different statement".into());
        }
        issued.remove(token);
        Ok(approval)
    }
}

/// A fingerprint of *this* statement on *this* connection: change either and the approval no longer fits.
pub fn digest(connection_id: &str, statement: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(connection_id.as_bytes());
    hasher.update([0u8]);
    // whitespace between tokens is not a change of meaning, so it is not a different fingerprint: a newline,
    // a tab and eight spaces are the same statement
    hasher.update(
        statement
            .trim()
            .trim_end_matches(';')
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .as_bytes(),
    );
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn fresh_token(seed: &str, now: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    hasher.update(now.to_be_bytes());
    hasher.update(std::process::id().to_be_bytes());
    let bytes = hasher.finalize();
    bytes[..16].iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// One line per attempt. JSONL, because a log is read by a program as often as by a person.
pub fn audit(path: &Path, entry: serde_json::Value) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{entry}")
}

pub fn audit_entry(
    connection_id: &str,
    statement: &str,
    outcome: &str,
    rows: Option<usize>,
    detail: &str,
) -> serde_json::Value {
    json!({
        "at": epoch(),
        "connection": connection_id,
        "digest": digest(connection_id, statement),
        "outcome": outcome,
        "rows": rows,
        "detail": detail,
        "statement": statement.chars().take(2000).collect::<String>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_fits_the_statement_it_named_and_no_other() {
        let approvals = Approvals::default();
        let approval = approvals.issue("w", "insert into people values (1, 'Ali')", Duration::from_secs(60));
        assert!(approvals
            .claim(&approval.token, "w", "insert into people values (1, 'Ali')")
            .is_ok());
    }

    #[test]
    fn a_refused_claim_does_not_burn_the_approval() {
        let approvals = Approvals::default();
        let approval = approvals.issue("w", "insert into t values (1)", Duration::from_secs(60));
        assert!(approvals.claim(&approval.token, "w", "insert into t values (9)").is_err());
        assert!(
            approvals.claim(&approval.token, "w", "insert into t values (1)").is_ok(),
            "a typo must not spend the approval the user just gave"
        );
    }

    #[test]
    fn a_changed_statement_is_a_different_fingerprint() {
        let approvals = Approvals::default();
        let approval = approvals.issue("w", "delete from people where id = 1", Duration::from_secs(60));
        let error = approvals
            .claim(&approval.token, "w", "delete from people where id = 2")
            .expect_err("refused");
        assert!(error.contains("different statement"), "{error}");
    }

    #[test]
    fn whitespace_is_not_a_change_of_meaning() {
        let approvals = Approvals::default();
        let approval = approvals.issue("w", "insert   into people\n  values (1,'Ali')", Duration::from_secs(60));
        assert!(approvals.claim(&approval.token, "w", "insert into people values (1,'Ali')").is_ok());
    }

    #[test]
    fn an_approval_is_spent_once() {
        let approvals = Approvals::default();
        let approval = approvals.issue("w", "insert into t values (1)", Duration::from_secs(60));
        assert!(approvals.claim(&approval.token, "w", "insert into t values (1)").is_ok());
        let error = approvals
            .claim(&approval.token, "w", "insert into t values (1)")
            .expect_err("cannot be used twice");
        assert!(error.contains("already used"), "{error}");
    }

    #[test]
    fn an_expired_approval_does_not_run() {
        let approvals = Approvals::default();
        let mut approval = approvals.issue("w", "insert into t values (1)", Duration::from_secs(0));
        approval.expires_at = epoch().saturating_sub(1);
        if let Ok(mut issued) = approvals.issued.lock() {
            issued.insert(approval.token.clone(), approval.clone());
        }
        let error = approvals
            .claim(&approval.token, "w", "insert into t values (1)")
            .expect_err("expired");
        assert!(error.contains("run out"), "{error}");
    }

    #[test]
    fn an_approval_for_one_connection_does_not_work_on_another() {
        let approvals = Approvals::default();
        let approval = approvals.issue("w", "insert into t values (1)", Duration::from_secs(60));
        let error = approvals
            .claim(&approval.token, "other", "insert into t values (1)")
            .expect_err("wrong connection");
        assert!(error.contains("different connection"), "{error}");
    }
}
