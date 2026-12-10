//! Resource JSON with line comments, deterministic traversal and explicit errors.
use crate::{Error, Result};
use serde_json::Value;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) const MAX_JSON_BYTES: usize = 16 << 20;

pub(crate) fn read_capped(path: impl AsRef<Path>, limit: usize) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(Error::Invalid("resource file"));
    }
    if metadata.len() > limit as u64 {
        return Err(Error::LengthOverflow);
    }
    read_capped_from(file, limit)
}

pub(crate) fn read_capped_from(reader: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(Error::LengthOverflow);
    }
    Ok(bytes)
}

pub(crate) fn utf8(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| Error::Invalid("resource UTF-8"))
}

pub fn parse(text: &str) -> Result<Value> {
    if text.len() > MAX_JSON_BYTES {
        return Err(Error::LengthOverflow);
    }
    let mut clean = String::new();
    let (mut quoted, mut escaped, mut comment) = (false, false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if comment {
            if c == '\n' {
                comment = false;
                clean.push(c);
            }
            continue;
        }
        if !quoted && c == '/' && chars.peek() == Some(&'/') {
            chars.next();
            comment = true;
            continue;
        }
        clean.push(c);
        if escaped {
            escaped = false;
        } else if quoted && c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        }
    }
    Ok(serde_json::from_str(&clean)?)
}
pub fn load(path: impl AsRef<Path>) -> Result<Value> {
    parse(utf8(&read_capped(path, MAX_JSON_BYTES)?)?)
}
pub fn files(root: impl AsRef<Path>, extension: &str) -> Result<Vec<PathBuf>> {
    let mut pending = vec![root.as_ref().to_path_buf()];
    let mut remaining = 100_000usize;
    let mut out = Vec::new();
    while let Some(path) = pending.pop() {
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                remaining = remaining.checked_sub(1).ok_or(Error::LengthOverflow)?;
                pending.push(entry?.path());
            }
        } else if path.extension().is_some_and(|e| e == extension) {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}
pub fn find(root: impl AsRef<Path>, name: &str) -> Result<Option<PathBuf>> {
    let extension = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    Ok(files(root, extension)?
        .into_iter()
        .find(|p| p.file_name().is_some_and(|n| n == name)))
}
pub fn number(v: &Value, key: &str) -> Result<f64> {
    finite_number(&v[key]).ok_or_else(|| Error::Detail(format!("invalid number {key}")))
}
pub(crate) fn number_or(v: &Value, key: &str, default: f64) -> Result<f64> {
    match v.get(key) {
        None => Ok(default),
        Some(value) => finite_number(value)
            .ok_or_else(|| Error::Detail(format!("invalid number {key}"))),
    }
}
pub(crate) fn finite_number(v: &Value) -> Option<f64> {
    v
        .as_f64()
        .filter(|value| value.is_finite())
}
pub fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .ok_or_else(|| Error::Detail(format!("missing string {key}")))
}
pub fn array<'a>(v: &'a Value, key: &str) -> Result<&'a Vec<Value>> {
    v[key]
        .as_array()
        .ok_or_else(|| Error::Detail(format!("missing array {key}")))
}
