//! The two engines that are not tables: MongoDB documents and Redis keys.
//!
//! Neither has SQL, and pretending otherwise is how a database browser ends up lying. So:
//!
//! - a **MongoDB** "table" is a collection, a "row" is a document, and a "query" is the JSON command
//!   (`{"collection": "users", "find": {"age": {"$gt": 18}}, "limit": 50}`) that the server already speaks;
//! - a **Redis** "table" is a keyspace, a "row" is a key with its type, TTL and size, and a "query" is a
//!   command (`GET user:1`), refused when the connection is read-only and the verb is not a read.

use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::{ColumnOut, Page, TableOut};
use crate::{ApiError, bad_request};

fn internal(what: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError(axum::http::StatusCode::BAD_GATEWAY, format!("{what}: {error}"))
}

// --------------------------------------------------------------------------- MongoDB

pub mod mongo {
    use super::*;
    use mongodb::bson::{Bson, Document, doc};

    /// The URI for a stored connection, including SRV, authSource and the TLS mode.
    pub fn uri_for(connection: &crate::store::Connection) -> String {
        let host = connection.host.trim();
        if host.starts_with("mongodb://") || host.starts_with("mongodb+srv://") {
            return uri(host, connection.port, &connection.user, connection.password.as_deref().unwrap_or(""), &connection.dbname);
        }
        let srv = connection.mongo_srv;
        let prefix = if srv { "mongodb+srv" } else { "mongodb" };
        let credentials = if connection.user.is_empty() {
            String::new()
        } else {
            format!("{}:{}@", encode(&connection.user), encode(connection.password.as_deref().unwrap_or("")))
        };
        let mut params: Vec<String> = Vec::new();
        if !connection.user.is_empty() {
            params.push(format!(
                "authSource={}",
                encode(if connection.auth_source.is_empty() { "admin" } else { &connection.auth_source })
            ));
        }
        match connection.sslmode.to_ascii_lowercase().as_str() {
            "require" | "verify-ca" | "verify-full" => {
                params.push("tls=true".to_string());
                if connection.sslmode.eq_ignore_ascii_case("verify-ca") {
                    params.push("tlsAllowInvalidHostnames=true".to_string());
                } else if connection.sslmode.eq_ignore_ascii_case("verify-full") {
                    params.push("tlsAllowInvalidCertificates=false".to_string());
                }
            }
            "allow" | "disable" => params.push("tls=false".to_string()),
            _ => {}
        }
        let address = if srv {
            host.replace("mongodb+srv://", "").replace("mongodb://", "").trim_end_matches('/').to_string()
        } else {
            format!(
                "{}:{}",
                host.replace("mongodb://", "").trim_end_matches('/'),
                if connection.port == 0 { 27017 } else { connection.port }
            )
        };
        let suffix = if params.is_empty() { String::new() } else { format!("?{}", params.join("&")) };
        format!("{prefix}://{credentials}{address}/{suffix}")
    }

    pub(super) fn uri(host: &str, port: i64, user: &str, password: &str, database: &str) -> String {
        if host.starts_with("mongodb://") || host.starts_with("mongodb+srv://") {
            return host.to_string();
        }
        if user.is_empty() {
            return format!("mongodb://{host}:{port}/");
        }
        // the credentials go into the URI, which the driver redacts in its own errors
        let encoded_user = encode(user);
        let encoded_password = if password.is_empty() { String::new() } else { format!(":{}", encode(password)) };
        format!("mongodb://{encoded_user}{encoded_password}@{host}:{port}/{database}")
    }

    fn encode(text: &str) -> String {
        text.chars()
            .map(|c| match c {
                'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => c.to_string(),
                other => other.to_string().as_bytes().iter().map(|b| format!("%{b:02X}")).collect(),
            })
            .collect()
    }

    async fn client(
        host: &str,
        port: i64,
        user: &str,
        password: &str,
        database: &str,
        timeout: u64,
    ) -> Result<mongodb::Client, ApiError> {
        let mut options = mongodb::options::ClientOptions::parse(uri(host, port, user, password, database))
            .await
            .map_err(|error| internal("MongoDB", error))?;
        options.app_name = Some("DB Desk".to_string());
        options.server_selection_timeout = Some(std::time::Duration::from_secs(timeout.min(30)));
        options.connect_timeout = Some(std::time::Duration::from_secs(timeout.min(30)));
        mongodb::Client::with_options(options).map_err(|error| internal("MongoDB", error))
    }

    pub async fn tree(
        host: &str,
        port: i64,
        user: &str,
        password: &str,
        database: &str,
        timeout: u64,
    ) -> Result<Vec<TableOut>, ApiError> {
        let client = client(host, port, user, password, database, timeout).await?;
        let db = if database.is_empty() { "test" } else { database };
        let names = client
            .database(db)
            .list_collection_names()
            .await
            .map_err(|error| internal("MongoDB", error))?;
        let mut tables = Vec::new();
        for name in names {
            if name.starts_with("system.") {
                continue;
            }
            let collection = client.database(db).collection::<Document>(&name);
            let est_rows = collection
                .estimated_document_count()
                .await
                .unwrap_or(0) as i64;
            tables.push(TableOut {
                schema: db.to_string(),
                name,
                kind: "collection".to_string(),
                est_rows,
            });
        }
        tables.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(tables)
    }

    /// A document has no schema; the fields of a sample of documents are the closest honest answer.
    pub async fn columns(
        host: &str,
        port: i64,
        user: &str,
        password: &str,
        database: &str,
        collection: &str,
        timeout: u64,
    ) -> Result<Vec<ColumnOut>, ApiError> {
        let client = client(host, port, user, password, database, timeout).await?;
        let db = if database.is_empty() { "test" } else { database };
        let mut cursor = client
            .database(db)
            .collection::<Document>(collection)
            .find(doc! {})
            .limit(20)
            .await
            .map_err(|error| internal("MongoDB", error))?;
        let mut columns: Vec<ColumnOut> = Vec::new();
        while let Some(document) = cursor.next().await {
            let document = document.map_err(|error| internal("MongoDB", error))?;
            for (name, value) in document.iter() {
                if columns.iter().any(|column| &column.name == name) {
                    continue;
                }
                columns.push(ColumnOut { name: name.clone(), kind: bson_kind(value).to_string() });
            }
        }
        Ok(columns)
    }

    pub async fn rows(
        host: &str,
        port: i64,
        user: &str,
        password: &str,
        database: &str,
        collection: &str,
        filter: &str,
        limit: i64,
        offset: i64,
        timeout: u64,
    ) -> Result<Page, ApiError> {
        let client = client(host, port, user, password, database, timeout).await?;
        let db = if database.is_empty() { "test" } else { database };
        let filter_doc: Document = if filter.trim().is_empty() {
            doc! {}
        } else {
            let value: Value = serde_json::from_str(filter)
                .map_err(|_| bad_request("a MongoDB filter must be a JSON object"))?;
            mongodb::bson::to_document(&value)
                .map_err(|error| internal("MongoDB filter", error))?
        };
        let mut cursor = client
            .database(db)
            .collection::<Document>(collection)
            .find(filter_doc)
            .skip(offset.max(0) as u64)
            .limit(limit + 1)
            .await
            .map_err(|error| internal("MongoDB", error))?;
        let mut documents = Vec::new();
        while let Some(document) = cursor.next().await {
            documents.push(document.map_err(|error| internal("MongoDB", error))?);
            if documents.len() as i64 > limit {
                break;
            }
        }
        let mut names: Vec<String> = Vec::new();
        for document in &documents {
            for (name, _) in document.iter() {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
        let columns: Vec<ColumnOut> = names
            .iter()
            .map(|name| ColumnOut {
                name: name.clone(),
                kind: documents
                    .first()
                    .and_then(|document| document.get(name))
                    .map(bson_kind)
                    .unwrap_or("")
                    .to_string(),
            })
            .collect();
        let mut rows: Vec<Vec<Value>> = documents
            .iter()
            .take(limit as usize)
            .map(|document| names.iter().map(|name| bson_value(document.get(name))).collect())
            .collect();
        let truncated = documents.len() as i64 > limit;
        rows.truncate(limit as usize);
        Ok(Page { columns, rows, truncated })
    }

    /// The command the server already speaks: `{"collection": "...", "find": {...}}` or `aggregate`.
    pub async fn query(
        host: &str,
        port: i64,
        user: &str,
        password: &str,
        database: &str,
        command: &str,
        limit: i64,
        timeout: u64,
    ) -> Result<Page, ApiError> {
        let payload: Value = serde_json::from_str(command).map_err(|_| {
            bad_request("MongoDB commands are JSON, e.g. {\"collection\": \"users\", \"find\": {}, \"limit\": 50}")
        })?;
        let name = payload
            .get("collection")
            .or_else(|| payload.get("name"))
            .and_then(Value::as_str)
            .ok_or_else(|| bad_request("add a \"collection\" key, e.g. {\"collection\": \"users\", \"find\": {}}"))?;
        let client = client(host, port, user, password, database, timeout).await?;
        let db = if database.is_empty() { "test" } else { database };
        let collection = client.database(db).collection::<Document>(name);
        let cap = limit.clamp(1, 2000);
        let mut documents: Vec<Document> = Vec::new();
        if let Some(aggregate) = payload.get("aggregate") {
            let pipeline: Vec<Document> = serde_json::from_value(aggregate.clone())
                .map_err(|_| bad_request("aggregate must be a JSON array of stages"))?;
            let mut cursor = collection
                .aggregate(pipeline)
                .await
                .map_err(|error| internal("MongoDB", error))?;
            while let Some(document) = cursor.next().await {
                documents.push(document.map_err(|error| internal("MongoDB", error))?);
                if documents.len() as i64 > cap {
                    break;
                }
            }
        } else {
            let filter: Document = match payload.get("find") {
                Some(value) => serde_json::from_value(value.clone())
                    .map_err(|_| bad_request("\"find\" must be a JSON object"))?,
                None => Document::new(),
            };
            let mut find = collection.find(filter).limit(cap + 1);
            if let Some(skip) = payload.get("skip").and_then(Value::as_i64) {
                find = find.skip(skip.max(0) as u64);
            }
            let mut cursor = find.await.map_err(|error| internal("MongoDB", error))?;
            while let Some(document) = cursor.next().await {
                documents.push(document.map_err(|error| internal("MongoDB", error))?);
            }
        }
        let mut names: Vec<String> = Vec::new();
        for document in &documents {
            for (key, _) in document.iter() {
                if !names.contains(key) {
                    names.push(key.clone());
                }
            }
        }
        let columns: Vec<ColumnOut> = names
            .iter()
            .map(|name| ColumnOut {
                name: name.clone(),
                kind: documents.first().and_then(|d| d.get(name)).map(bson_kind).unwrap_or("").to_string(),
            })
            .collect();
        let truncated = documents.len() as i64 > cap;
        let rows: Vec<Vec<Value>> = documents
            .iter()
            .take(cap as usize)
            .map(|document| names.iter().map(|name| bson_value(document.get(name))).collect())
            .collect();
        Ok(Page { columns, rows, truncated })
    }


    /// Apply a document change. Mongo has no SQL, so "one statement" here is one operation on one collection.
    #[allow(clippy::too_many_arguments)]
    pub async fn change(
        host: &str,
        port: i64,
        user: &str,
        password: &str,
        database: &str,
        collection: &str,
        action: &str,
        filter: &serde_json::Map<String, Value>,
        changes: &serde_json::Map<String, Value>,
        document: &Value,
        documents: &[Value],
        timeout: u64,
    ) -> Result<i64, ApiError> {
        let client = client(host, port, user, password, database, timeout).await?;
        let db = if database.is_empty() { "test" } else { database };
        let handle = client.database(db).collection::<Document>(collection);
        let filter_doc: Document = serde_json::from_value(Value::Object(filter.clone()))
            .map_err(|_| bad_request("the filter must be a JSON object"))?;
        match action {
            "insert" => {
                let mut docs: Vec<Document> = Vec::new();
                if documents.is_empty() {
                    docs.push(
                        serde_json::from_value(document.clone())
                            .map_err(|_| bad_request("the document must be a JSON object"))?,
                    );
                } else {
                    for item in documents {
                        docs.push(
                            serde_json::from_value(item.clone())
                                .map_err(|_| bad_request("every document must be a JSON object"))?,
                        );
                    }
                }
                let result = handle
                    .insert_many(docs)
                    .await
                    .map_err(|error| internal("MongoDB", error))?;
                Ok(result.inserted_ids.len() as i64)
            }
            "update" => {
                if changes.is_empty() {
                    return Err(bad_request("no changes to write"));
                }
                let update: Document = serde_json::from_value(Value::Object(changes.clone()))
                    .map_err(|_| bad_request("changes must be a JSON object"))?;
                let result = handle
                    .update_one(filter_doc, doc! { "$set": update })
                    .await
                    .map_err(|error| internal("MongoDB", error))?;
                Ok(result.modified_count as i64)
            }
            "delete" => {
                let result = handle
                    .delete_one(filter_doc)
                    .await
                    .map_err(|error| internal("MongoDB", error))?;
                Ok(result.deleted_count as i64)
            }
            other => Err(bad_request(format!("unknown document action '{other}'"))),
        }
    }

    fn bson_kind(value: &Bson) -> &'static str {
        match value {
            Bson::String(_) => "string",
            Bson::Int32(_) => "int",
            Bson::Int64(_) => "long",
            Bson::Double(_) => "double",
            Bson::Boolean(_) => "bool",
            Bson::DateTime(_) => "date",
            Bson::ObjectId(_) => "objectId",
            Bson::Array(_) => "array",
            Bson::Document(_) => "object",
            Bson::Decimal128(_) => "decimal",
            Bson::Null => "null",
            _ => "bson",
        }
    }

    /// BSON to JSON, without losing what JSON cannot hold: an ObjectId becomes its hex, a date its ISO text.
    fn bson_value(value: Option<&Bson>) -> Value {
        match value {
            None | Some(Bson::Null) => Value::Null,
            Some(Bson::String(text)) => json!(text),
            Some(Bson::Int32(number)) => json!(number),
            Some(Bson::Int64(number)) => json!(number),
            Some(Bson::Double(number)) => json!(number),
            Some(Bson::Boolean(flag)) => json!(flag),
            Some(Bson::DateTime(moment)) => json!(moment.try_to_rfc3339_string().unwrap_or_default()),
            Some(Bson::ObjectId(id)) => json!(id.to_hex()),
            Some(Bson::Decimal128(decimal)) => json!(decimal.to_string()),
            Some(other) => {
                // an embedded document or array keeps its shape as JSON
                match mongodb::bson::to_bson(other) {
                    Ok(value) => match mongodb::bson::from_bson::<Value>(value) {
                        Ok(json) => json,
                        Err(_) => json!(format!("{other:?}")),
                    },
                    Err(_) => json!(format!("{other:?}")),
                }
            }
        }
    }
}

// --------------------------------------------------------------------------- Redis

pub mod redis_kind {
    use super::*;

    async fn client(
        host: &str,
        port: i64,
        password: &str,
        index: i64,
        timeout: u64,
    ) -> Result<redis::aio::MultiplexedConnection, ApiError> {
        let url = if host.starts_with("redis://") || host.starts_with("rediss://") {
            host.to_string()
        } else if password.is_empty() {
            format!("redis://{host}:{port}/")
        } else {
            format!("redis://:{password}@{host}:{port}/")
        };
        let client = redis::Client::open(url).map_err(|error| internal("Redis", error))?;
        let mut connection = client
            .get_multiplexed_async_connection_with_config(&redis::AsyncConnectionConfig::new()
                // redis 1.x makes both timeouts Option<Duration>: None means the driver's own default, and we
                // always want ours, so every call says Some.
                .set_connection_timeout(Some(std::time::Duration::from_secs(timeout.clamp(1, 30))))
                .set_response_timeout(Some(std::time::Duration::from_secs(timeout.clamp(1, 30)))))
            .await
            .map_err(|error| internal("Redis", error))?;
        if index > 0 {
            let _: () = redis::cmd("SELECT")
                .arg(index)
                .query_async(&mut connection)
                .await
                .map_err(|error| internal("Redis", error))?;
        }
        Ok(connection)
    }

    /// A keyspace is the table; its key count is the row estimate.
    pub async fn tree(host: &str, port: i64, password: &str, timeout: u64) -> Result<Vec<TableOut>, ApiError> {
        let mut connection = client(host, port, password, 0, timeout).await?;
        let info: String = redis::cmd("INFO")
            .arg("keyspace")
            .query_async(&mut connection)
            .await
            .unwrap_or_default();
        let mut tables = Vec::new();
        for line in info.lines() {
            let Some(rest) = line.strip_prefix("db") else { continue };
            let Some((index, body)) = rest.split_once(':') else { continue };
            let count = body
                .split(',')
                .find_map(|part| part.strip_prefix("keys="))
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(0);
            tables.push(TableOut {
                schema: format!("db{index}"),
                name: "keys".to_string(),
                kind: "keyspace".to_string(),
                est_rows: count,
            });
        }
        if tables.is_empty() {
            let size: i64 = redis::cmd("DBSIZE").query_async(&mut connection).await.unwrap_or(0);
            tables.push(TableOut {
                schema: "db0".to_string(),
                name: "keys".to_string(),
                kind: "keyspace".to_string(),
                est_rows: size,
            });
        }
        tables.sort_by_key(|table| table.schema.trim_start_matches("db").parse::<i64>().unwrap_or(0));
        Ok(tables)
    }

    pub async fn columns() -> Vec<ColumnOut> {
        // every key is described the same way, so the shape is fixed rather than discovered
        ["key", "type", "ttl", "size"]
            .iter()
            .map(|name| ColumnOut {
                name: (*name).to_string(),
                kind: if *name == "key" || *name == "type" { "string" } else { "int" }.to_string(),
            })
            .collect()
    }

    pub async fn rows(
        host: &str,
        port: i64,
        password: &str,
        schema: &str,
        pattern: &str,
        limit: i64,
        offset: i64,
        timeout: u64,
    ) -> Result<Page, ApiError> {
        let index = schema.trim_start_matches("db").parse::<i64>().unwrap_or(0);
        let mut connection = client(host, port, password, index, timeout).await?;
        let wanted = limit.clamp(1, 2000) + 1;
        let skip = offset.max(0);
        let mut keys: Vec<String> = Vec::new();
        let mut cursor: u64 = 0;
        let mut seen: i64 = 0;
        loop {
            let (next, batch): (u64, Vec<String>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(if pattern.trim().is_empty() { "*" } else { pattern })
                .arg("COUNT")
                .arg(500u64)
                .query_async(&mut connection)
                .await
                .map_err(|error| internal("Redis", error))?;
            for key in batch {
                if seen >= skip {
                    keys.push(key);
                    if keys.len() as i64 >= wanted {
                        break;
                    }
                }
                seen += 1;
            }
            cursor = next;
            if cursor == 0 || keys.len() as i64 >= wanted {
                break;
            }
        }
        let mut rows = Vec::new();
        for key in keys.iter().take(wanted as usize - 1) {
            let kind: String = redis::cmd("TYPE")
                .arg(key)
                .query_async(&mut connection)
                .await
                .unwrap_or_default();
            let ttl: i64 = redis::cmd("TTL").arg(key).query_async(&mut connection).await.unwrap_or(-1);
            let size: i64 = match kind.as_str() {
                "string" => redis::cmd("STRLEN")
                    .arg(key)
                    .query_async(&mut connection)
                    .await
                    .unwrap_or(0),
                "list" => redis::cmd("LLEN").arg(key).query_async(&mut connection).await.unwrap_or(0),
                "set" => redis::cmd("SCARD").arg(key).query_async(&mut connection).await.unwrap_or(0),
                "zset" => redis::cmd("ZCARD").arg(key).query_async(&mut connection).await.unwrap_or(0),
                "hash" => redis::cmd("HLEN").arg(key).query_async(&mut connection).await.unwrap_or(0),
                "stream" => redis::cmd("XLEN").arg(key).query_async(&mut connection).await.unwrap_or(0),
                _ => 0,
            };
            rows.push(vec![json!(key), json!(kind), json!(ttl), json!(size)]);
        }
        let truncated = rows.len() as i64 > limit;
        rows.truncate(limit.max(1) as usize);
        Ok(Page { columns: columns().await, rows, truncated })
    }

    /// A command, run as the client typed it — and refused if it writes on a read-only connection.
    pub async fn query(
        host: &str,
        port: i64,
        password: &str,
        index: i64,
        command: &str,
        limit: i64,
        readonly: bool,
        timeout: u64,
    ) -> Result<Page, ApiError> {
        let parts = split_command(command)?;
        let Some(verb) = parts.first() else { return Err(bad_request("enter a Redis command, e.g. GET user:1")) };
        let name = verb.to_ascii_uppercase();
        if readonly && !READ_COMMANDS.contains(&name.as_str()) {
            return Err(bad_request(format!("read-only connection: {name} is not a read command")));
        }
        let mut connection = client(host, port, password, index, timeout).await?;
        let mut cmd = redis::cmd(&name);
        for argument in parts.iter().skip(1) {
            cmd.arg(argument);
        }
        let value: redis::Value = cmd.query_async(&mut connection).await.map_err(|error| internal("Redis", error))?;
        let (columns, rows) = shape(value);
        let cap = limit.clamp(1, 2000);
        let truncated = rows.len() as i64 > cap;
        Ok(Page { columns, rows: rows.into_iter().take(cap as usize).collect(), truncated })
    }

    /// The same list the Python build refused to exceed, so a read-only connection answers identically.
    pub const READ_COMMANDS: &[&str] = &[
        "PING", "ECHO", "INFO", "DBSIZE", "TYPE", "TTL", "PTTL", "EXISTS", "STRLEN", "GET", "MGET", "GETRANGE",
        "HGET", "HGETALL", "HKEYS", "HVALS", "HLEN", "HEXISTS", "LRANGE", "LLEN", "LINDEX", "SMEMBERS", "SCARD",
        "SISMEMBER", "ZRANGE", "ZRANGEBYSCORE", "ZCARD", "ZSCORE", "ZCOUNT", "SCAN", "HSCAN", "SSCAN", "ZSCAN",
        "KEYS", "RANDOMKEY", "OBJECT", "MEMORY", "XRANGE", "XLEN", "XINFO", "PFCOUNT", "BITCOUNT", "DUMP",
    ];

    /// `GET user:1` becomes `("GET", "GET user:1")`: the name for the answer and the exact preview an approval is
    /// bound to, both parsed once, the way the command will be run.
    pub fn preview(command: &str) -> Result<(String, String), ApiError> {
        let parts = split_command(command)?;
        let Some(name) = parts.first() else {
            return Err(bad_request("enter a Redis command, e.g. GET user:1"));
        };
        Ok((name.to_ascii_uppercase(), parts.join(" ")))
    }

    /// The db a console request names. `db3` and `3` both mean 3; anything else keeps the connection's index.
    pub fn db_index(configured: i64, database: &str) -> i64 {
        let trimmed = database.trim();
        let lowered = trimmed.to_ascii_lowercase();
        let digits = if lowered.starts_with("db") { &trimmed[2..] } else { trimmed };
        digits.parse::<i64>().unwrap_or(configured).clamp(0, 4095)
    }

    pub(super) fn split_command(command: &str) -> Result<Vec<String>, ApiError> {
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut quote: Option<char> = None;
        for character in command.trim().chars() {
            match character {
                '"' | '\'' if quote.is_none() => quote = Some(character),
                c if Some(c) == quote => quote = None,
                ' ' | '\t' if quote.is_none() => {
                    if !current.is_empty() {
                        parts.push(std::mem::take(&mut current));
                    }
                }
                other => current.push(other),
            }
        }
        if quote.is_some() {
            return Err(bad_request("invalid command: a quote is not closed"));
        }
        if !current.is_empty() {
            parts.push(current);
        }
        Ok(parts)
    }

    /// Redis answers in several shapes; the grid gets one: columns and rows of JSON.
    fn shape(value: redis::Value) -> (Vec<ColumnOut>, Vec<Vec<Value>>) {
        use redis::Value as V;
        let int_column = || ColumnOut { name: "value".to_string(), kind: "int".to_string() };
        let text_column = || ColumnOut { name: "value".to_string(), kind: "string".to_string() };
        match value {
            V::Nil => (vec![text_column()], Vec::new()),
            V::Int(number) => (vec![int_column()], vec![vec![json!(number)]]),
            V::Double(number) => (
                vec![ColumnOut { name: "value".to_string(), kind: "double".to_string() }],
                vec![vec![json!(number)]],
            ),
            V::BulkString(bytes) => (vec![text_column()], vec![vec![json!(String::from_utf8_lossy(&bytes))]]),
            V::SimpleString(text) => (vec![text_column()], vec![vec![json!(text)]]),
            V::Okay => (vec![text_column()], vec![vec![json!("OK")]]),
            V::Boolean(flag) => (
                vec![ColumnOut { name: "value".to_string(), kind: "bool".to_string() }],
                vec![vec![json!(flag)]],
            ),
            V::Array(items) | V::Set(items) => {
                let rows: Vec<Vec<Value>> = items.into_iter().map(|item| vec![plain(item)]).collect();
                (vec![text_column()], rows)
            }
            V::Map(pairs) => {
                let rows = pairs
                    .into_iter()
                    .map(|(key, value)| vec![plain(key), plain(value)])
                    .collect();
                (
                    vec![
                        ColumnOut { name: "key".to_string(), kind: "string".to_string() },
                        ColumnOut { name: "value".to_string(), kind: "string".to_string() },
                    ],
                    rows,
                )
            }
            other => (vec![text_column()], vec![vec![json!(format!("{other:?}"))]]),
        }
    }

    fn plain(value: redis::Value) -> Value {
        use redis::Value as V;
        match value {
            V::Nil => Value::Null,
            V::Int(number) => json!(number),
            V::Double(number) => json!(number),
            V::BulkString(bytes) => json!(String::from_utf8_lossy(&bytes)),
            V::SimpleString(text) => json!(text),
            V::Okay => json!("OK"),
            V::Boolean(flag) => json!(flag),
            V::Array(items) | V::Set(items) => Value::Array(items.into_iter().map(plain).collect()),
            V::Map(pairs) => Value::Object(pairs.into_iter().map(|(k, v)| (plain(k).to_string(), plain(v))).collect()),
            other => json!(format!("{other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_split_the_way_a_shell_would() {
        let parts = redis_kind::split_command(r#"SET user:1 "Ali Hassan""#).expect("splits");
        assert_eq!(parts, vec!["SET", "user:1", "Ali Hassan"]);
    }

    #[test]
    fn an_unclosed_quote_is_refused_rather_than_guessed() {
        assert!(redis_kind::split_command(r#"SET k "unclosed"#).is_err());
    }

    #[test]
    fn a_console_database_names_an_index_and_falls_back_otherwise() {
        assert_eq!(redis_kind::db_index(2, "db7"), 7);
        assert_eq!(redis_kind::db_index(2, "DB7"), 7);
        assert_eq!(redis_kind::db_index(2, "7"), 7);
        assert_eq!(redis_kind::db_index(2, ""), 2);
        assert_eq!(redis_kind::db_index(2, "app"), 2);
        assert_eq!(redis_kind::db_index(2, "-4"), 0);
        assert_eq!(redis_kind::db_index(2, "9999"), 4095);
    }

    #[test]
    fn a_preview_uppercases_the_verb_and_keeps_the_arguments() {
        let (name, preview) = redis_kind::preview("  set user:1 \"Ali Hassan\"  ").expect("parses");
        assert_eq!(name, "SET");
        assert_eq!(preview, "set user:1 Ali Hassan");
    }

    #[test]
    fn the_read_command_list_has_no_writes_in_it() {
        for write in ["SET", "DEL", "FLUSHALL", "LPUSH", "HSET", "EXPIRE", "RENAME"] {
            assert!(!redis_kind::READ_COMMANDS.contains(&write), "{write} must not be a read command");
        }
        assert!(redis_kind::READ_COMMANDS.contains(&"SCAN"));
    }

    #[test]
    fn a_mongo_uri_carries_credentials_without_breaking_on_special_characters() {
        let mut srv = crate::store::Connection::blank();
        srv.host = "cluster.example".into();
        srv.user = "u".into();
        srv.password = Some("p".into());
        srv.auth_source = "admin".into();
        srv.mongo_srv = true;
        srv.sslmode = "require".into();
        assert_eq!(
            mongo::uri_for(&srv),
            "mongodb+srv://u:p@cluster.example/?authSource=admin&tls=true"
        );

        let uri = mongo::uri("localhost", 27017, "wu@n", "p@ss:word", "demo");
        assert!(uri.starts_with("mongodb://wu%40n:p%40ss%3Aword@localhost:27017/demo"), "{uri}");
        assert_eq!(mongo::uri("mongodb://x:1/", 1, "u", "p", "d"), "mongodb://x:1/");
    }
}
