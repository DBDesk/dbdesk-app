//! The display timezone from the connection form.
//!
//! A `timestamptz` arrives as an instant; a naive `timestamp` arrives as wall-clock time in the database's
//! storage zone (UTC by default). The window asks for a display zone so a person in Kuala Lumpur reads their
//! own time. This mirrors the Python backend's `_apply_timezone`, after the page has been read and decrypted.

use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone};
use chrono_tz::Tz;
use serde_json::Value;

use crate::store::Connection;
use crate::Page;

pub fn apply(connection: &Connection, page: &mut Page) {
    let display = connection.display_tz.trim();
    if display.is_empty() {
        return;
    }
    let Ok(display) = display.parse::<Tz>() else {
        return;
    };
    let storage = if connection.storage_tz.trim().is_empty() {
        chrono_tz::UTC
    } else {
        connection.storage_tz.trim().parse::<Tz>().unwrap_or(chrono_tz::UTC)
    };
    let indexes: Vec<usize> = page
        .columns
        .iter()
        .enumerate()
        .filter(|(_, column)| {
            let kind = column.kind.to_ascii_lowercase();
            kind.contains("timestamp") || kind.contains("datetime")
        })
        .map(|(index, _)| index)
        .collect();
    if indexes.is_empty() {
        return;
    }
    for row in &mut page.rows {
        for index in &indexes {
            let Some(Value::String(text)) = row.get(*index).cloned() else { continue };
            if let Some(displayed) = convert(&text, storage, display) {
                row[*index] = Value::String(displayed);
            }
        }
    }
}

fn convert(text: &str, storage: Tz, display: Tz) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(aware) = DateTime::parse_from_rfc3339(text) {
        return Some(format_aware(aware, display));
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%z",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%z",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(aware) = DateTime::parse_from_str(text, fmt) {
            return Some(format_aware(aware, display));
        }
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, fmt) {
            let aware = storage.from_local_datetime(&naive).single()?;
            return Some(format_aware(aware.fixed_offset(), display));
        }
    }
    None
}

fn format_aware(aware: DateTime<FixedOffset>, display: Tz) -> String {
    aware
        .with_timezone(&display)
        .format("%Y-%m-%d %H:%M:%S%.f%:z")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColumnOut, Page};
    use serde_json::json;

    #[test]
    fn a_naive_timestamp_is_read_in_storage_and_shown_in_display() {
        let mut connection = Connection::blank();
        connection.display_tz = "Asia/Kuala_Lumpur".into();
        connection.storage_tz = "UTC".into();
        let mut page = Page {
            columns: vec![ColumnOut { name: "created_on".into(), kind: "timestamp".into() }],
            rows: vec![vec![json!("2026-09-17 02:53:13")]],
            truncated: false,
        };
        apply(&connection, &mut page);
        assert_eq!(page.rows[0][0], json!("2026-09-17 10:53:13+08:00"));
    }

    #[test]
    fn an_aware_timestamp_keeps_its_instant() {
        let mut connection = Connection::blank();
        connection.display_tz = "Asia/Kuala_Lumpur".into();
        let mut page = Page {
            columns: vec![ColumnOut { name: "created_on".into(), kind: "timestamptz".into() }],
            rows: vec![vec![json!("2026-09-17T02:53:13+00:00")]],
            truncated: false,
        };
        apply(&connection, &mut page);
        assert_eq!(page.rows[0][0], json!("2026-09-17 10:53:13+08:00"));
    }
}
