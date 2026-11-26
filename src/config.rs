//! Resource JSON with line comments, deterministic traversal and explicit errors.
use crate::{Error, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
pub fn parse(text: &str) -> Result<Value> {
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
    parse(&std::fs::read_to_string(path)?)
}
pub fn files(root: impl AsRef<Path>, extension: &str) -> Result<Vec<PathBuf>> {
    fn visit(path: &Path, extension: &str, out: &mut Vec<PathBuf>) -> Result<()> {
        if path.is_symlink() {
            return Ok(());
        }
        if path.is_dir() {
            for entry in std::fs::read_dir(path)? {
                visit(&entry?.path(), extension, out)?;
            }
        } else if path.extension().is_some_and(|e| e == extension) {
            out.push(path.to_path_buf());
        }
        Ok(())
    }
    let mut out = Vec::new();
    visit(root.as_ref(), extension, &mut out)?;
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
    v[key]
        .as_f64()
        .ok_or_else(|| Error::Detail(format!("missing number {key}")))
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
