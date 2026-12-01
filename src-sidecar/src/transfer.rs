//! Taking rows out of DB Desk, and putting rows in.
//!
//! Export writes what the grid shows: CSV (RFC 4180 quoting), JSON, or SQL `INSERT` statements that can be
//! replayed against another database of the same shape. Import reads CSV and builds the same statements in
//! batches, so a 200k-row file does not become 200k round trips.
//!
//! Nothing here talks to a database; both directions are pure functions over text, so they are tested as text.

use serde_json::Value;

/// Which way out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Json,
    Sql,
}

impl Format {
    pub fn parse(name: &str) -> Option<Format> {
        match name.trim().to_ascii_lowercase().as_str() {
            "csv" | "text/csv" => Some(Format::Csv),
            "json" | "application/json" => Some(Format::Json),
            "sql" | "insert" | "text/plain" => Some(Format::Sql),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Json => "json",
            Format::Sql => "sql",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Format::Csv => "text/csv; charset=utf-8",
            Format::Json => "application/json; charset=utf-8",
            Format::Sql => "application/sql; charset=utf-8",
        }
    }
}

// --------------------------------------------------------------------------- writing rows

/// One value as the text a spreadsheet or another database should receive.
///
/// `null` is not the string "null": CSV writes nothing, JSON writes `null`, SQL writes `NULL`. That difference
/// is the whole reason this is a function and not a `format!`.
fn cell(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => Some(number.to_string()),
        // a nested value would otherwise be written as `[object]`-style noise; keep the JSON itself
        other => Some(other.to_string()),
    }
}

/// CSV per RFC 4180: quote when the value holds a comma, a quote, or a newline, and double the quotes.
pub fn to_csv(columns: &[String], rows: &[Vec<Value>]) -> String {
    let mut out = String::with_capacity(rows.len() * columns.len() * 8 + 64);
    out.push_str(&columns.iter().map(|name| quote_csv(name)).collect::<Vec<_>>().join(","));
    out.push_str("\r\n");
    for row in rows {
        let line = row
            .iter()
            .map(|value| match cell(value) {
                None => String::new(),
                Some(text) => quote_csv(&text),
            })
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&line);
        out.push_str("\r\n");
    }
    out
}

fn quote_csv(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// JSON: an array of objects, which is what every other tool expects to read back.
pub fn to_json(columns: &[String], rows: &[Vec<Value>]) -> String {
    let objects: Vec<Value> = rows
        .iter()
        .map(|row| {
            let mut map = serde_json::Map::new();
            for (index, name) in columns.iter().enumerate() {
                map.insert(name.clone(), row.get(index).cloned().unwrap_or(Value::Null));
            }
            Value::Object(map)
        })
        .collect();
    serde_json::to_string_pretty(&Value::Array(objects)).unwrap_or_else(|_| "[]".into())
}

/// SQL: `INSERT` batches, because one statement per row is how a 200k-row export becomes unreadable.
pub fn to_sql(table: &str, columns: &[String], rows: &[Vec<Value>], batch: usize) -> String {
    let batch = batch.max(1);
    let mut out = String::new();
    let names = columns
        .iter()
        .map(|name| quote_ident(name))
        .collect::<Vec<_>>()
        .join(", ");
    for chunk in rows.chunks(batch) {
        let tuples = chunk
            .iter()
            .map(|row| {
                let values = (0..columns.len())
                    .map(|index| sql_value(row.get(index)))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("({values})")
            })
            .collect::<Vec<_>>()
            .join(",\n  ");
        out.push_str(&format!("INSERT INTO {table} ({names}) VALUES\n  {tuples};\n"));
    }
    out
}

/// A literal as the target database would write it: numbers and booleans bare, strings quoted.
fn sql_value(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "NULL".to_string(),
        Some(Value::Bool(flag)) => if *flag { "TRUE" } else { "FALSE" }.to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => format!("'{}'", text.replace('\'', "''")),
        Some(other) => format!("'{}'", other.to_string().replace('\'', "''")),
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// --------------------------------------------------------------------------- reading rows

/// A CSV file, as columns and rows, with the quoting rules a spreadsheet actually writes.
#[derive(Debug)]
pub struct Csv {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
}

pub fn parse_csv(text: &str) -> Result<Csv, String> {
    let mut records: Vec<Vec<Option<String>>> = Vec::new();
    let mut record: Vec<Option<String>> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut field_was_quoted = false;
    let mut chars = text.chars().peekable();
    let mut seen_any = false;

    while let Some(character) = chars.next() {
        seen_any = true;
        match character {
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            }
            '"' if field.is_empty() => {
                quoted = true;
                field_was_quoted = true;
            }
            ',' if !quoted => {
                record.push(take_field(&mut field, &mut field_was_quoted, false));
            }
            '\r' if !quoted => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                record.push(take_field(&mut field, &mut field_was_quoted, false));
                records.push(std::mem::take(&mut record));
            }
            '\n' if !quoted => {
                record.push(take_field(&mut field, &mut field_was_quoted, false));
                records.push(std::mem::take(&mut record));
            }
            other => field.push(other),
        }
    }
    if !field.is_empty() || field_was_quoted || !record.is_empty() {
        record.push(take_field(&mut field, &mut field_was_quoted, false));
        records.push(record);
    }
    let _ = seen_any;

    if records.is_empty() {
        return Err("the file is empty".into());
    }
    let header = records.remove(0);
    let columns = header
        .into_iter()
        .map(|name| name.unwrap_or_default().trim().trim_matches('\u{feff}').to_string())
        .collect::<Vec<_>>();
    if columns.iter().all(|name| name.is_empty()) {
        return Err("the first row has no column names".into());
    }
    // a trailing blank line is not a row
    records.retain(|row| !(row.len() == 1 && row[0].as_deref().map(str::trim).unwrap_or("") .is_empty()));
    for (index, row) in records.iter_mut().enumerate() {
        if row.len() > columns.len() {
            return Err(format!(
                "row {} has {} fields but the header names {}",
                index + 2,
                row.len(),
                columns.len()
            ));
        }
        row.resize(columns.len(), None);
    }
    Ok(Csv { columns, rows: records })
}

fn take_field(field: &mut String, was_quoted: &mut bool, is_null: bool) -> Option<String> {
    let text = std::mem::take(field);
    let quoted = std::mem::replace(was_quoted, false);
    let _ = is_null;
    if text.is_empty() && !quoted {
        None
    } else {
        Some(text)
    }
}

/// CSV in, `INSERT` statements out — batched, because a row per statement is how an import takes an hour.
pub fn csv_to_sql(table: &str, csv: &Csv, batch: usize) -> String {
    to_sql(table, &csv.columns, &csv_rows(csv), batch)
}

/// CSV fields as values: a number that survives a round trip is a number, everything else stays text.
///
/// `"007"` and `"+60123456789"` must not become `7` and `60123456789` — a CSV written by a spreadsheet is full
/// of identifiers that look numeric, so the test is that re-printing the parsed value gives the same digits.
fn csv_rows(csv: &Csv) -> Vec<Vec<Value>> {
    csv.rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|field| match field {
                    None => Value::Null,
                    Some(text) => numeric(text).unwrap_or_else(|| Value::String(text.clone())),
                })
                .collect()
        })
        .collect()
}

fn numeric(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(number) = trimmed.parse::<i64>() {
        // leading zeros, a leading +, or a value too long to be an integer all mean "this is a code"
        if number.to_string() == trimmed {
            return Some(Value::Number(number.into()));
        }
        return None;
    }
    // A decimal stays quoted: `'12.50'` is cast into a numeric column by every engine that has one, and it
    // cannot silently lose a trailing zero on the way in. Only a plain integer is unambiguous enough to bare.
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn columns() -> Vec<String> {
        vec!["id".into(), "name".into(), "note".into()]
    }

    #[test]
    fn csv_quotes_only_what_has_to_be_quoted() {
        let rows = vec![
            vec![json!(1), json!("Ali"), Value::Null],
            vec![json!(2), json!("Siti, \"the\" boss"), json!("line\nbreak")],
        ];
        let csv = to_csv(&columns(), &rows);
        assert_eq!(
            csv,
            "id,name,note\r\n1,Ali,\r\n2,\"Siti, \"\"the\"\" boss\",\"line\nbreak\"\r\n"
        );
    }

    #[test]
    fn json_keeps_a_null_a_null_and_the_types_they_were() {
        let rows = vec![vec![json!(1), json!("Ali"), Value::Null]];
        let text = to_json(&columns(), &rows);
        let parsed: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(parsed[0]["id"], json!(1));
        assert!(parsed[0]["note"].is_null());
    }

    #[test]
    fn sql_says_null_and_escapes_apostrophes() {
        let rows = vec![vec![json!(1), json!("Siti's"), Value::Null]];
        let sql = to_sql("people", &columns(), &rows, 100);
        assert!(sql.contains("INSERT INTO people (\"id\", \"name\", \"note\") VALUES"));
        assert!(sql.contains("(1, 'Siti''s', NULL)"), "{sql}");
    }

    #[test]
    fn sql_batches_rows_instead_of_one_statement_each() {
        let rows: Vec<Vec<Value>> = (1..=5).map(|i| vec![json!(i), json!("n"), Value::Null]).collect();
        let sql = to_sql("people", &columns(), &rows, 2);
        assert_eq!(sql.matches("INSERT INTO").count(), 3, "5 rows in batches of 2");
    }

    #[test]
    fn csv_reads_back_what_it_wrote() {
        let rows = vec![
            vec![json!(1), json!("Ali"), json!("plain")],
            vec![json!(2), json!("Siti, \"the\" boss"), json!("line\nbreak")],
            vec![json!(3), Value::Null, json!("")],
        ];
        let csv = to_csv(&columns(), &rows);
        let parsed = parse_csv(&csv).expect("parses");
        assert_eq!(parsed.columns, columns());
        assert_eq!(parsed.rows.len(), 3);
        assert_eq!(parsed.rows[1][1].as_deref(), Some("Siti, \"the\" boss"));
        assert_eq!(parsed.rows[1][2].as_deref(), Some("line\nbreak"));
        assert_eq!(parsed.rows[2][1], None, "an empty field is null, not the string 'null'");
    }

    #[test]
    fn a_quoted_empty_string_is_not_a_null() {
        let parsed = parse_csv("a,b\n\"\",\n").expect("parses");
        assert_eq!(parsed.rows[0][0].as_deref(), Some(""));
        assert_eq!(parsed.rows[0][1], None);
    }

    #[test]
    fn a_row_wider_than_the_header_is_refused_with_its_number() {
        let error = parse_csv("a,b\n1,2,3\n").expect_err("refused");
        assert!(error.contains("row 2"), "{error}");
    }

    #[test]
    fn an_empty_file_is_refused() {
        assert!(parse_csv("").is_err());
        assert!(parse_csv("\n\n").is_err());
    }

    #[test]
    fn a_byte_order_mark_does_not_become_part_of_the_first_column_name() {
        let parsed = parse_csv("\u{feff}id,name\n1,Ali\n").expect("parses");
        assert_eq!(parsed.columns[0], "id");
    }

    #[test]
    fn csv_import_builds_inserts_batched() {
        let parsed = parse_csv("id,name\n1,Ali\n2,Siti\n").expect("parses");
        let sql = csv_to_sql("people", &parsed, 1);
        assert_eq!(sql.matches("INSERT INTO").count(), 2);
        assert!(sql.contains("(1, 'Ali')"), "a plain integer goes in unquoted: {sql}");
    }

    #[test]
    fn identifiers_that_look_numeric_are_left_as_text() {
        let parsed = parse_csv("code,phone,amount,negative\n007,+60123456789,12.50,-3\n").expect("parses");
        let sql = csv_to_sql("t", &parsed, 100);
        assert!(
            sql.contains("('007', '+60123456789', '12.50', -3)"),
            "codes stay text, only a plain integer is bare: {sql}"
        );
    }
}
