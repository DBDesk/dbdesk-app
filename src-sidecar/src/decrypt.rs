//! Decrypting the columns a connection marks as encrypted.
//!
//! The Python backend built this for Laravel-style payloads and for the encrypted-column setting in the form:
//! a base64/hex envelope (sometimes a JSON object with `p`/`iv`/`tag`), AES-256-GCM or AES-256-CBC, and a key
//! that may be raw, base64, hex or a passphrase hashed with SHA-256. This is the same rule, applied after the
//! page is read so it works for every SQL engine and both gateway transports.

use aes::{Aes128, Aes192, Aes256};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::store::Connection;
use crate::Page;

pub fn apply(connection: &Connection, page: &mut Page) {
    let targets: Vec<String> = connection
        .decrypt_columns
        .split([',', '\n'])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    let raw_key = connection.decrypt_key.as_deref().unwrap_or("").trim();
    if targets.is_empty() || raw_key.is_empty() {
        return;
    }
    let keys = key_candidates(raw_key);
    if keys.is_empty() {
        return;
    }
    let algo = connection.decrypt_algo.to_ascii_lowercase();
    for (index, column) in page.columns.iter().enumerate() {
        if !targets
            .iter()
            .any(|name| name == "*" || name.eq_ignore_ascii_case(&column.name))
        {
            continue;
        }
        for row in &mut page.rows {
            if let Some(Value::String(text)) = row.get(index).cloned() {
                if let Some(plain) = decrypt_payload(&text, &keys, &algo) {
                    row[index] = Value::String(plain);
                }
            }
        }
    }
}

fn key_candidates(raw: &str) -> Vec<Vec<u8>> {
    let text = raw.trim();
    let mut out: Vec<Vec<u8>> = Vec::new();
    if let Some(rest) = text.strip_prefix("base64:") {
        if let Some(bytes) = b64(rest) {
            out.push(bytes);
        }
    }
    if let Some(rest) = text.strip_prefix("hex:") {
        if let Some(bytes) = hex(rest) {
            out.push(bytes);
        }
    }
    out.push(raw.as_bytes().to_vec());
    if let Some(bytes) = b64(text) {
        out.push(bytes);
    }
    if let Some(bytes) = hex(text) {
        out.push(bytes);
    }
    out.push(Sha256::digest(raw.as_bytes()).to_vec());
    let mut keys: Vec<Vec<u8>> = Vec::new();
    for candidate in out {
        if matches!(candidate.len(), 16 | 24 | 32) && !keys.contains(&candidate) {
            keys.push(candidate);
        }
    }
    keys
}

fn decrypt_payload(raw: &str, keys: &[Vec<u8>], algo: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with('{') {
        if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(text) {
            if let Some(plain) = from_object(&object, keys, algo) {
                return Some(plain);
            }
        }
    }
    let ciphertext = b64(text).or_else(|| hex(text))?;
    for iv_len in [12usize, 16] {
        if ciphertext.len() > iv_len {
            let iv = &ciphertext[..iv_len];
            let data = &ciphertext[iv_len..];
            if let Some(plain) = open(algo, keys, iv, data, None) {
                return Some(plain);
            }
        }
    }
    None
}

fn from_object(object: &Map<String, Value>, keys: &[Vec<u8>], algo: &str) -> Option<String> {
    let header = object.get("h").and_then(Value::as_object);
    let cipher_fields = ["p", "value", "ciphertext", "ct", "c", "data", "payload"];
    let iv_fields = ["iv", "nonce", "n"];
    let tag_fields = ["tag", "authTag", "mac"];
    let ciphers = cipher_fields
        .iter()
        .filter_map(|name| object.get(*name).and_then(as_bytes))
        .collect::<Vec<_>>();
    let mut ivs = iv_fields
        .iter()
        .filter_map(|name| object.get(*name).and_then(as_bytes))
        .collect::<Vec<_>>();
    let mut tags = vec![None];
    for name in tag_fields {
        if let Some(tag) = object.get(name).and_then(as_bytes) {
            tags.push(Some(tag));
        }
    }
    if let Some(header) = header {
        for name in iv_fields {
            if let Some(iv) = header.get(name).and_then(as_bytes) {
                ivs.push(iv);
            }
        }
        for name in tag_fields {
            if let Some(tag) = header.get(name).and_then(as_bytes) {
                tags.push(Some(tag));
            }
        }
    }
    for ciphertext in &ciphers {
        for iv in &ivs {
            for tag in &tags {
                if let Some(plain) = open(algo, keys, iv, ciphertext, tag.clone()) {
                    return Some(plain);
                }
                // some envelopes put the payload in h.iv and the nonce in p; the swap is cheap
                if let Some(plain) = open(algo, keys, ciphertext, iv, tag.clone()) {
                    return Some(plain);
                }
            }
        }
    }
    None
}

fn as_bytes(value: &Value) -> Option<Vec<u8>> {
    let text = value.as_str()?.trim();
    b64(text).or_else(|| hex(text))
}

fn open(algo: &str, keys: &[Vec<u8>], iv: &[u8], ciphertext: &[u8], tag: Option<Vec<u8>>) -> Option<String> {
    for key in keys {
        if algo != "aes-256-cbc" {
            let mut data = ciphertext.to_vec();
            if let Some(tag) = &tag {
                data.extend_from_slice(tag);
            }
            if let Some(plain) = gcm(key, iv, &data) {
                return Some(plain);
            }
        }
        if algo != "aes-256-gcm" {
            if let Some(plain) = cbc(key, iv, ciphertext) {
                return Some(plain);
            }
        }
    }
    None
}

fn gcm(key: &[u8], iv: &[u8], data: &[u8]) -> Option<String> {
    if !matches!(iv.len(), 12) {
        return None;
    }
    let nonce = Nonce::from_slice(iv);
    let plain = match key.len() {
        16 => Aes128Gcm::new_from_slice(key).ok()?.decrypt(nonce, data).ok()?,
        32 => Aes256Gcm::new_from_slice(key).ok()?.decrypt(nonce, data).ok()?,
        _ => return None,
    };
    clean(&plain)
}

fn cbc(key: &[u8], iv: &[u8], data: &[u8]) -> Option<String> {
    if iv.len() != 16 || data.is_empty() || !data.len().is_multiple_of(16) {
        return None;
    }
    let plain = match key.len() {
        16 => cbc::Decryptor::<Aes128>::new_from_slices(key, iv)
            .ok()?
            .decrypt_padded_vec_mut::<Pkcs7>(data)
            .ok()?,
        24 => cbc::Decryptor::<Aes192>::new_from_slices(key, iv)
            .ok()?
            .decrypt_padded_vec_mut::<Pkcs7>(data)
            .ok()?,
        32 => cbc::Decryptor::<Aes256>::new_from_slices(key, iv)
            .ok()?
            .decrypt_padded_vec_mut::<Pkcs7>(data)
            .ok()?,
        _ => return None,
    };
    clean(&plain)
}

fn clean(data: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?.to_string();
    if text.is_empty() {
        return None;
    }
    let control = text
        .chars()
        .filter(|c| (*c as u32) < 9 || (13..32).contains(&(*c as u32)))
        .count();
    if control > 1.max(text.len() / 20) {
        return None;
    }
    Some(text)
}

fn b64(text: &str) -> Option<Vec<u8>> {
    let mut normalized = text.trim().replace('-', "+").replace('_', "/");
    while !normalized.len().is_multiple_of(4) {
        normalized.push('=');
    }
    STANDARD.decode(normalized).ok()
}

fn hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if text.is_empty() || !text.len().is_multiple_of(2) || !text.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let value = std::str::from_utf8(pair).ok()?;
        out.push(u8::from_str_radix(value, 16).ok()?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_json_envelope_with_iv_and_tag_opens() {
        let key = [7u8; 32];
        let nonce = [3u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&key).expect("cipher");
        let sealed = cipher.encrypt(Nonce::from_slice(&nonce), b"hello".as_ref()).expect("seal");
        let (ciphertext, tag) = sealed.split_at(sealed.len() - 16);
        let payload = json!({
            "p": STANDARD.encode(ciphertext),
            "h": { "iv": STANDARD.encode(nonce), "tag": STANDARD.encode(tag) }
        })
        .to_string();
        assert_eq!(
            decrypt_payload(&payload, &[key.to_vec()], "auto"),
            Some("hello".to_string())
        );
    }

    #[test]
    fn apply_decrypts_only_the_marked_column() {
        let key = [5u8; 32];
        let nonce = [6u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&key).expect("cipher");
        let sealed = cipher.encrypt(Nonce::from_slice(&nonce), b"card".as_ref()).expect("seal");
        let (ciphertext, tag) = sealed.split_at(sealed.len() - 16);
        let payload = json!({
            "p": STANDARD.encode(ciphertext),
            "h": { "iv": STANDARD.encode(nonce), "tag": STANDARD.encode(tag) }
        })
        .to_string();
        let mut connection = Connection::blank();
        connection.decrypt_columns = "secret".into();
        connection.decrypt_key = Some(STANDARD.encode(key));
        connection.decrypt_algo = "auto".into();
        let mut page = Page {
            columns: vec![
                crate::ColumnOut { name: "id".into(), kind: "int".into() },
                crate::ColumnOut { name: "secret".into(), kind: "text".into() },
            ],
            rows: vec![vec![json!(1), json!(payload.clone())]],
            truncated: false,
        };
        apply(&connection, &mut page);
        assert_eq!(page.rows[0][0], json!(1), "an unmarked column is untouched");
        assert_eq!(page.rows[0][1], json!("card"));
    }

    #[test]
    fn a_base64_iv_prefix_opens() {
        let key = [9u8; 32];
        let nonce = [4u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&key).expect("cipher");
        let sealed = cipher.encrypt(Nonce::from_slice(&nonce), b"secret".as_ref()).expect("seal");
        let mut blob = nonce.to_vec();
        blob.extend_from_slice(&sealed);
        assert_eq!(
            decrypt_payload(&STANDARD.encode(blob), &[key.to_vec()], "aes-256-gcm"),
            Some("secret".to_string())
        );
    }
}
