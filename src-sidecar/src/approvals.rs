//! Writes, and the approval that has to exist first.
//!
//! A read is a read: it costs nothing and changes nothing. A write is not, so the sidecar will not run one on
//! the strength of a request alone — the statement has to be approved, the approval has to name exactly the
//! statement being run (a hash of the connection and the text), and it has to be still valid. Every attempt,
//! approved or refused, is written to an audit log with a timestamp, so the question "what changed, and who
//! said yes" has an answer later.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use sha2::{Digest, Sha256};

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

// --------------------------------------------------------------------------- the queue the UI drives
//
// A production write is not just "has an approval token": the UI shows a queue, a human clicks approve or deny,
// and only then does the statement run. The four functions below are that queue, on disk, so the decision
// survives a restart of the sidecar.

/// Queue a statement for a human to decide on. Only a production connection needs one.
pub fn queue_request(
    data_dir: &Path,
    connection: &crate::store::Connection,
    body: &serde_json::Value,
    sql: &str,
    action: &str,
) -> Result<serde_json::Value, String> {
    if !connection.production {
        return Err("approvals are only needed for production connections".into());
    }
    let mut entries = queue(data_dir);
    let entry = serde_json::json!({
        "id": crate::state::fresh_id("a"),
        "ts": epoch(),
        "connection_id": connection.id,
        "connection_name": connection.name,
        "database": connection.dbname,
        "schema": body.get("schema").and_then(serde_json::Value::as_str).unwrap_or(""),
        "table": body.get("table").and_then(serde_json::Value::as_str).unwrap_or(""),
        "action": action,
        "sql": sql.chars().take(4000).collect::<String>(),
        "hash": digest(&connection.id, sql),
        "status": "pending",
        "decided_at": serde_json::Value::Null,
        "used_at": serde_json::Value::Null,
    });
    entries.push(entry.clone());
    // a queue nobody prunes is a log: keep the last 300 decisions, drop the oldest
    if entries.len() > 300 {
        let cut = entries.len() - 300;
        entries.drain(0..cut);
    }
    save_queue(data_dir, &entries)?;
    Ok(entry)
}

/// The queue, newest first.
pub fn queue_list(data_dir: &Path, limit: usize) -> Vec<serde_json::Value> {
    let mut entries = queue(data_dir);
    entries.reverse();
    entries.truncate(limit.clamp(1, 200));
    entries
}

/// Approve or deny one entry. A decision is final: it cannot be flipped afterwards.
pub fn queue_decide(data_dir: &Path, id: &str, decision: &str) -> Result<serde_json::Value, String> {
    if decision != "approve" && decision != "deny" {
        return Err("decision must be approve or deny".into());
    }
    let mut entries = queue(data_dir);
    let entry = entries
        .iter_mut()
        .find(|entry| entry.get("id").and_then(serde_json::Value::as_str) == Some(id))
        .ok_or("approval not found")?;
    match entry.get("status").and_then(serde_json::Value::as_str) {
        Some("pending") => {}
        Some(other) => return Err(format!("approval already {other}")),
        None => return Err("approval has no status".into()),
    }
    let object = entry.as_object_mut().ok_or("approval is not an object")?;
    object.insert(
        "status".into(),
        serde_json::json!(if decision == "approve" { "approved" } else { "denied" }),
    );
    object.insert("decided_at".into(), serde_json::json!(epoch()));
    let decided = entry.clone();
    save_queue(data_dir, &entries)?;
    Ok(decided)
}

/// Spend an approval: it must be approved, unused, for this connection, and for exactly this statement.
pub fn queue_consume(data_dir: &Path, id: &str, connection_id: &str, statement_digest: &str) -> Result<(), String> {
    let mut entries = queue(data_dir);
    let entry = entries
        .iter_mut()
        .find(|entry| entry.get("id").and_then(serde_json::Value::as_str) == Some(id))
        .ok_or("no such approval")?;
    if entry.get("status").and_then(serde_json::Value::as_str) != Some("approved") {
        return Err("approve this exact statement first".into());
    }
    if entry.get("used_at").map(|value| !value.is_null()).unwrap_or(false) {
        return Err("this approval was already used".into());
    }
    if entry.get("connection_id").and_then(serde_json::Value::as_str) != Some(connection_id) {
        return Err("the approval was given for a different connection".into());
    }
    if entry.get("hash").and_then(serde_json::Value::as_str) != Some(statement_digest) {
        return Err("approve this exact statement first".into());
    }
    if let Some(object) = entry.as_object_mut() {
        object.insert("used_at".into(), serde_json::json!(epoch()));
    }
    save_queue(data_dir, &entries)
}

/// The last `limit` audit lines, oldest first, so the window scrolls like a log instead of a reversed feed.
pub fn audit_tail(path: &Path, limit: usize) -> Vec<serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries: Vec<serde_json::Value> = text
        .lines()
        .rev()
        .take(limit)
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect();
    entries.reverse();
    entries
}

fn queue(data_dir: &Path) -> Vec<serde_json::Value> {
    match crate::state::read("approvals.json", data_dir) {
        serde_json::Value::Object(map) => map
            .get("approvals")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default(),
        serde_json::Value::Array(items) => items,
        _ => Vec::new(),
    }
}

fn save_queue(data_dir: &Path, entries: &[serde_json::Value]) -> Result<(), String> {
    crate::state::write("approvals.json", data_dir, &serde_json::json!({ "approvals": entries }))
        .map_err(|error| error.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection(production: bool) -> crate::store::Connection {
        let mut connection = crate::store::Connection::blank();
        connection.production = production;
        connection
    }

    #[test]
    fn a_fingerprint_fits_the_statement_it_named_and_no_other() {
        assert_eq!(digest("w", "delete from t where id = 1"), digest("w", "delete from t where id = 1"));
        assert_ne!(digest("w", "delete from t where id = 1"), digest("w", "delete from t where id = 2"));
        assert_ne!(digest("w", "select 1"), digest("other", "select 1"), "the connection is part of it");
    }

    #[test]
    fn whitespace_is_not_a_change_of_meaning() {
        assert_eq!(digest("w", "insert   into t\n  values (1,'a')"), digest("w", "insert into t values (1,'a')"));
    }

    #[test]
    fn a_production_connection_can_queue_a_statement_for_a_human() {
        let dir = tempfile::tempdir().expect("temp");
        let entry = queue_request(dir.path(), &connection(true), &serde_json::json!({}), "delete from t", "delete").expect("queued");
        assert_eq!(entry["status"], serde_json::json!("pending"));
        assert_eq!(queue_list(dir.path(), 10).len(), 1);
    }

    #[test]
    fn a_non_production_connection_has_nothing_to_approve() {
        let dir = tempfile::tempdir().expect("temp");
        assert!(queue_request(dir.path(), &connection(false), &serde_json::json!({}), "delete from t", "delete").is_err());
    }

    #[test]
    fn a_decision_is_final() {
        let dir = tempfile::tempdir().expect("temp");
        let entry = queue_request(dir.path(), &connection(true), &serde_json::json!({}), "delete from t", "delete").expect("queued");
        let id = entry["id"].as_str().unwrap_or_default().to_string();
        queue_decide(dir.path(), &id, "approve").expect("approved");
        assert!(queue_decide(dir.path(), &id, "deny").is_err(), "a decision cannot be flipped");
    }

    #[test]
    fn an_approved_statement_can_be_spent_once() {
        let dir = tempfile::tempdir().expect("temp");
        let sql = "delete from t where id = 1";
        let connection = connection(true);
        let entry = queue_request(dir.path(), &connection, &serde_json::json!({}), sql, "delete").expect("queued");
        let id = entry["id"].as_str().unwrap_or_default().to_string();
        queue_decide(dir.path(), &id, "approve").expect("approved");
        queue_consume(dir.path(), &id, &connection.id, &digest(&connection.id, sql)).expect("spent");
        let second = queue_consume(dir.path(), &id, &connection.id, &digest(&connection.id, sql)).expect_err("refused");
        assert!(second.contains("already used"), "{second}");
    }

    #[test]
    fn an_approval_does_not_cover_a_different_statement() {
        let dir = tempfile::tempdir().expect("temp");
        let connection = connection(true);
        let entry = queue_request(dir.path(), &connection, &serde_json::json!({}), "delete from t where id = 1", "delete").expect("queued");
        let id = entry["id"].as_str().unwrap_or_default().to_string();
        queue_decide(dir.path(), &id, "approve").expect("approved");
        let refused = queue_consume(dir.path(), &id, &connection.id, &digest(&connection.id, "delete from t where id = 2"))
            .expect_err("refused");
        assert!(refused.contains("exact statement"), "{refused}");
    }

    #[test]
    fn a_denied_statement_cannot_run() {
        let dir = tempfile::tempdir().expect("temp");
        let connection = connection(true);
        let entry = queue_request(dir.path(), &connection, &serde_json::json!({}), "delete from t", "delete").expect("queued");
        let id = entry["id"].as_str().unwrap_or_default().to_string();
        queue_decide(dir.path(), &id, "deny").expect("denied");
        assert!(queue_consume(dir.path(), &id, &connection.id, &digest(&connection.id, "delete from t")).is_err());
    }
}
