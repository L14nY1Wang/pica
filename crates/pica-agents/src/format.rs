use std::fs;
use std::path::Path;

use pica_types::write_atomic_secure;
use serde_json::{Map as JsonMap, Value as JsonValue};
use serde_yaml::{Mapping as YamlMapping, Value as YamlValue};
use toml_edit::{DocumentMut, Item as TomlItem, Table as TomlTable};

use crate::backup::StashedField;
use crate::error::{AgentError, Result};

/// Removes a file if it exists; ignores `NotFound`.
pub fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AgentError::Io(e)),
    }
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

pub fn read_json_object(path: &Path) -> Result<JsonMap<String, JsonValue>> {
    if !path.exists() {
        return Ok(JsonMap::new());
    }
    let raw = fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(JsonMap::new());
    }
    let val: JsonValue = serde_json::from_str(&raw).map_err(|e| AgentError::ParseError {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    match val {
        JsonValue::Object(map) => Ok(map),
        _ => Err(AgentError::ParseError {
            path: path.display().to_string(),
            message: "expected top-level JSON object".to_string(),
        }),
    }
}

pub fn write_json_object(path: &Path, map: &JsonMap<String, JsonValue>) -> Result<()> {
    let mut rendered = serde_json::to_string_pretty(&JsonValue::Object(map.clone()))?;
    rendered.push('\n');
    write_atomic_secure(path, rendered.as_bytes())?;
    Ok(())
}

pub fn json_get_path<'a>(map: &'a JsonMap<String, JsonValue>, dot_path: &str) -> Option<&'a JsonValue> {
    let parts: Vec<&str> = dot_path.split('.').collect();
    if parts.is_empty() {
        return None;
    }
    let mut current = map.get(parts[0])?;
    for part in &parts[1..] {
        current = current.as_object()?.get(*part)?;
    }
    Some(current)
}

pub fn json_set_path(
    map: &mut JsonMap<String, JsonValue>,
    dot_path: &str,
    value: JsonValue,
) -> Result<()> {
    let parts: Vec<&str> = dot_path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err(AgentError::InvalidValue("empty JSON key path".to_string()));
    }
    let mut current = map;
    for segment in &parts[..parts.len() - 1] {
        let entry = current
            .entry((*segment).to_string())
            .or_insert_with(|| JsonValue::Object(JsonMap::new()));
        if !entry.is_object() {
            *entry = JsonValue::Object(JsonMap::new());
        }
        current = entry
            .as_object_mut()
            .ok_or_else(|| AgentError::InvalidValue("expected JSON object".to_string()))?;
    }
    current.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

pub fn json_remove_path(map: &mut JsonMap<String, JsonValue>, dot_path: &str, prune_empty: bool) {
    let parts: Vec<&str> = dot_path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return;
    }
    json_remove_recursive(map, &parts, prune_empty);
}

fn json_remove_recursive(
    map: &mut JsonMap<String, JsonValue>,
    parts: &[&str],
    prune_empty: bool,
) -> bool {
    if parts.len() == 1 {
        map.remove(parts[0]);
        return map.is_empty();
    }
    if let Some(JsonValue::Object(child)) = map.get_mut(parts[0]) {
        let child_empty = json_remove_recursive(child, &parts[1..], prune_empty);
        if prune_empty && child_empty {
            map.remove(parts[0]);
        }
    }
    map.is_empty()
}

pub fn json_restore_path(
    map: &mut JsonMap<String, JsonValue>,
    dot_path: &str,
    stashed: &StashedField,
    prune_empty: bool,
) -> Result<()> {
    if stashed.existed {
        if let Some(val) = &stashed.value {
            json_set_path(map, dot_path, val.clone())?;
        }
    } else {
        json_remove_path(map, dot_path, prune_empty);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// YAML helpers
// ---------------------------------------------------------------------------

pub fn read_yaml_mapping(path: &Path) -> Result<YamlMapping> {
    if !path.exists() {
        return Ok(YamlMapping::new());
    }
    let raw = fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(YamlMapping::new());
    }
    let val: YamlValue = serde_yaml::from_str(&raw).map_err(|e| AgentError::ParseError {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    match val {
        YamlValue::Mapping(m) => Ok(m),
        YamlValue::Null => Ok(YamlMapping::new()),
        _ => Err(AgentError::ParseError {
            path: path.display().to_string(),
            message: "expected top-level YAML mapping".to_string(),
        }),
    }
}

pub fn write_yaml_mapping(path: &Path, map: &YamlMapping) -> Result<()> {
    let rendered = serde_yaml::to_string(&YamlValue::Mapping(map.clone()))?;
    write_atomic_secure(path, rendered.as_bytes())?;
    Ok(())
}

pub fn yaml_key(k: &str) -> YamlValue {
    YamlValue::String(k.to_string())
}

pub fn yaml_get_path<'a>(map: &'a YamlMapping, dot_path: &str) -> Option<&'a YamlValue> {
    let parts: Vec<&str> = dot_path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut current = map.get(yaml_key(parts[0]))?;
    for part in &parts[1..] {
        current = current.as_mapping()?.get(yaml_key(part))?;
    }
    Some(current)
}

pub fn yaml_set_path(map: &mut YamlMapping, dot_path: &str, value: YamlValue) -> Result<()> {
    let parts: Vec<&str> = dot_path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err(AgentError::InvalidValue("empty YAML key path".to_string()));
    }
    let mut current = map;
    for segment in &parts[..parts.len() - 1] {
        let key = yaml_key(segment);
        let needs_map = !current
            .get(&key)
            .is_some_and(YamlValue::is_mapping);
        if needs_map {
            current.insert(key.clone(), YamlValue::Mapping(YamlMapping::new()));
        }
        current = current
            .get_mut(&key)
            .and_then(YamlValue::as_mapping_mut)
            .ok_or_else(|| AgentError::InvalidValue("expected YAML mapping".to_string()))?;
    }
    current.insert(yaml_key(parts[parts.len() - 1]), value);
    Ok(())
}

pub fn yaml_remove_path(map: &mut YamlMapping, dot_path: &str, prune_empty: bool) {
    let parts: Vec<&str> = dot_path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return;
    }
    yaml_remove_recursive(map, &parts, prune_empty);
}

fn yaml_remove_recursive(map: &mut YamlMapping, parts: &[&str], prune_empty: bool) -> bool {
    let key = yaml_key(parts[0]);
    if parts.len() == 1 {
        map.remove(&key);
        return map.is_empty();
    }
    if let Some(YamlValue::Mapping(child)) = map.get_mut(&key) {
        let child_empty = yaml_remove_recursive(child, &parts[1..], prune_empty);
        if prune_empty && child_empty {
            map.remove(&key);
        }
    }
    map.is_empty()
}

pub fn yaml_to_json(val: &YamlValue) -> Result<JsonValue> {
    Ok(serde_json::to_value(val)?)
}

pub fn json_to_yaml(val: &JsonValue) -> Result<YamlValue> {
    Ok(serde_yaml::to_value(val)?)
}

pub fn yaml_restore_path(
    map: &mut YamlMapping,
    dot_path: &str,
    stashed: &StashedField,
    prune_empty: bool,
) -> Result<()> {
    if stashed.existed {
        if let Some(val) = &stashed.value {
            yaml_set_path(map, dot_path, json_to_yaml(val)?)?;
        }
    } else {
        yaml_remove_path(map, dot_path, prune_empty);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// TOML (toml_edit) helpers — preserves comments and formatting
// ---------------------------------------------------------------------------

pub fn read_toml_doc(path: &Path) -> Result<DocumentMut> {
    if !path.exists() {
        return Ok(DocumentMut::new());
    }
    let raw = fs::read_to_string(path)?;
    raw.parse::<DocumentMut>().map_err(|e| AgentError::ParseError {
        path: path.display().to_string(),
        message: e.to_string(),
    })
}

pub fn write_toml_doc(path: &Path, doc: &DocumentMut) -> Result<()> {
    let mut rendered = doc.to_string();
    if !rendered.is_empty() && !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    write_atomic_secure(path, rendered.as_bytes())?;
    Ok(())
}

pub fn toml_get_string(doc: &DocumentMut, dot_path: &str) -> Option<String> {
    let item = toml_get_item(doc, dot_path)?;
    item.as_value().and_then(|v| v.as_str()).map(ToString::to_string)
}

pub fn toml_get_item<'a>(doc: &'a DocumentMut, dot_path: &str) -> Option<&'a TomlItem> {
    let parts: Vec<&str> = dot_path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut item = doc.get(parts[0])?;
    for part in &parts[1..] {
        item = item.as_table_like()?.get(part)?;
    }
    Some(item)
}

pub fn toml_get_json_value(doc: &DocumentMut, dot_path: &str) -> Option<JsonValue> {
    let item = toml_get_item(doc, dot_path)?;
    toml_item_to_json(item)
}

fn toml_item_to_json(item: &TomlItem) -> Option<JsonValue> {
    if let Some(val) = item.as_value() {
        if let Some(s) = val.as_str() {
            return Some(JsonValue::String(s.to_string()));
        }
        if let Some(i) = val.as_integer() {
            return Some(JsonValue::Number(i.into()));
        }
        if let Some(b) = val.as_bool() {
            return Some(JsonValue::Bool(b));
        }
        if let Some(f) = val.as_float() {
            return serde_json::Number::from_f64(f).map(JsonValue::Number);
        }
    }
    if let Some(tbl) = item.as_table_like() {
        let mut map = JsonMap::new();
        for (k, v) in tbl.iter() {
            map.insert(k.to_string(), toml_item_to_json(v)?);
        }
        return Some(JsonValue::Object(map));
    }
    // Fallback via standard toml parsing of the item's rendered representation.
    let snippet = format!("__v = {}", item.to_string().trim());
    if let Ok(parsed) = snippet.parse::<toml::Table>() {
        if let Some(v) = parsed.get("__v") {
            return serde_json::to_value(v).ok();
        }
    }
    None
}

/// Ensures `parent[segment]` is a standard mutable TOML table, promoting an existing
/// inline table in place so sibling keys are preserved instead of overwritten.
pub(crate) fn toml_ensure_table<'a>(
    parent: &'a mut TomlTable,
    segment: &str,
) -> Result<&'a mut TomlTable> {
    if let Some(item) = parent.get_mut(segment) {
        if let TomlItem::Value(toml_edit::Value::InlineTable(inline)) = item {
            *item = TomlItem::Table(inline.clone().into_table());
        }
    }
    let needs_table = !parent.get(segment).is_some_and(TomlItem::is_table);
    if needs_table {
        let mut new_tbl = TomlTable::new();
        new_tbl.set_implicit(true);
        parent.insert(segment, TomlItem::Table(new_tbl));
    }
    parent
        .get_mut(segment)
        .and_then(TomlItem::as_table_mut)
        .ok_or_else(|| AgentError::InvalidValue("expected TOML table".to_string()))
}

pub fn toml_set_value(doc: &mut DocumentMut, dot_path: &str, value: &JsonValue) -> Result<()> {
    let parts: Vec<&str> = dot_path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err(AgentError::InvalidValue("empty TOML key path".to_string()));
    }
    let mut table: &mut TomlTable = doc.as_table_mut();
    for segment in &parts[..parts.len() - 1] {
        table = toml_ensure_table(table, segment)?;
    }
    let leaf = parts[parts.len() - 1];
    let mut toml_item = json_to_toml_item(value)?;
    if let Some(existing) = table.get_mut(leaf) {
        // Update in-place so the key's leading comments (key decor) AND any inline
        // trailing comment on the value (value decor) are preserved verbatim.
        if let (Some(old_val), Some(new_val)) = (existing.as_value(), toml_item.as_value_mut()) {
            *new_val.decor_mut() = old_val.decor().clone();
        }
        *existing = toml_item;
    } else {
        table.insert(leaf, toml_item);
    }
    Ok(())
}

fn json_to_toml_item(value: &JsonValue) -> Result<TomlItem> {
    match value {
        JsonValue::String(s) => Ok(toml_edit::value(s.as_str())),
        JsonValue::Bool(b) => Ok(toml_edit::value(*b)),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(toml_edit::value(i))
            } else if let Some(f) = n.as_f64() {
                Ok(toml_edit::value(f))
            } else {
                Err(AgentError::InvalidValue(format!(
                    "unsupported TOML number: {n}"
                )))
            }
        }
        JsonValue::Array(arr) => {
            let mut toml_arr = toml_edit::Array::new();
            for item in arr {
                match item {
                    JsonValue::String(s) => toml_arr.push(s.as_str()),
                    JsonValue::Bool(b) => toml_arr.push(*b),
                    JsonValue::Number(n) => {
                        if let Some(i) = n.as_i64() {
                            toml_arr.push(i);
                        } else if let Some(f) = n.as_f64() {
                            toml_arr.push(f);
                        }
                    }
                    _ => {
                        return Err(AgentError::InvalidValue(
                            "nested non-scalar arrays are unsupported in TOML".to_string(),
                        ))
                    }
                }
            }
            Ok(toml_edit::value(toml_arr))
        }
        JsonValue::Object(map) => {
            let mut tbl = TomlTable::new();
            for (k, v) in map {
                tbl.insert(k, json_to_toml_item(v)?);
            }
            Ok(TomlItem::Table(tbl))
        }
        _ => Err(AgentError::InvalidValue(
            "expected scalar, array, or object TOML value".to_string(),
        )),
    }
}

pub fn toml_remove_path(doc: &mut DocumentMut, dot_path: &str, prune_empty: bool) {
    let parts: Vec<&str> = dot_path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return;
    }
    toml_remove_recursive(doc.as_table_mut(), &parts, prune_empty);
}

fn toml_remove_recursive(table: &mut TomlTable, parts: &[&str], prune_empty: bool) -> bool {
    if parts.len() == 1 {
        table.remove(parts[0]);
        return table.is_empty();
    }
    if let Some(child) = table.get_mut(parts[0]).and_then(TomlItem::as_table_mut) {
        let child_empty = toml_remove_recursive(child, &parts[1..], prune_empty);
        if prune_empty && child_empty {
            table.remove(parts[0]);
        }
    }
    table.is_empty()
}

pub fn toml_restore_path(
    doc: &mut DocumentMut,
    dot_path: &str,
    stashed: &StashedField,
    prune_empty: bool,
) -> Result<()> {
    if stashed.existed {
        if let Some(val) = &stashed.value {
            toml_set_value(doc, dot_path, val)?;
        }
    } else {
        toml_remove_path(doc, dot_path, prune_empty);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// .env helpers — preserves comments, blank lines, and unrelated entries
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum EnvLine {
    Raw(String),
    Entry {
        exported: bool,
        key: String,
        value: String,
        raw_line: Option<String>,
    },
}

/// Lossless `.env` editor that preserves comments, blank lines, and key ordering.
#[derive(Debug, Clone, Default)]
pub struct EnvFile {
    lines: Vec<EnvLine>,
}

impl EnvFile {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        Ok(Self::parse(&raw))
    }

    pub fn parse(raw: &str) -> Self {
        let mut lines = Vec::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                lines.push(EnvLine::Raw(line.to_string()));
                continue;
            }
            let (exported, rest) = if let Some(after) = trimmed.strip_prefix("export ") {
                (true, after.trim_start())
            } else {
                (false, trimmed)
            };
            if let Some((k, v)) = rest.split_once('=') {
                let key = k.trim();
                if !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    let unquoted = unquote_env_value(v.trim());
                    lines.push(EnvLine::Entry {
                        exported,
                        key: key.to_string(),
                        value: unquoted,
                        raw_line: Some(line.to_string()),
                    });
                    continue;
                }
            }
            lines.push(EnvLine::Raw(line.to_string()));
        }
        Self { lines }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines.iter().rev().find_map(|line| match line {
            EnvLine::Entry { key: k, value, .. } if k == key => Some(value.as_str()),
            _ => None,
        })
    }

    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(AgentError::InvalidValue(format!("invalid env key: {key}")));
        }
        if value.contains('\n') || value.contains('\r') || value.contains('\0') {
            return Err(AgentError::InvalidValue(format!(
                "env value for '{key}' cannot contain newline or NUL characters"
            )));
        }
        // Match `get()`: the LAST occurrence wins, so update the last matching entry in place
        // and drop any earlier duplicates to avoid stale shadow values.
        let last_idx = self.lines.iter().rposition(|line| {
            matches!(line, EnvLine::Entry { key: k, .. } if k == key)
        });
        if let Some(idx) = last_idx {
            if let EnvLine::Entry {
                value: existing,
                raw_line,
                ..
            } = &mut self.lines[idx]
            {
                *existing = value.to_string();
                *raw_line = None;
            }
            let mut current_idx = 0usize;
            self.lines.retain(|line| {
                let keep = match line {
                    EnvLine::Entry { key: k, .. } if k == key => current_idx == idx,
                    _ => true,
                };
                current_idx += 1;
                keep
            });
            return Ok(());
        }
        self.lines.push(EnvLine::Entry {
            exported: false,
            key: key.to_string(),
            value: value.to_string(),
            raw_line: None,
        });
        Ok(())
    }

    pub fn remove(&mut self, key: &str) {
        self.lines.retain(|line| match line {
            EnvLine::Entry { key: k, .. } => k != key,
            EnvLine::Raw(_) => true,
        });
    }

    pub fn restore(&mut self, key: &str, stashed: &StashedField) -> Result<()> {
        if stashed.existed {
            if let Some(val) = stashed.value.as_ref().and_then(JsonValue::as_str) {
                self.set(key, val)?;
            }
        } else {
            self.remove(key);
        }
        Ok(())
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            match line {
                EnvLine::Raw(raw) => {
                    out.push_str(raw);
                    out.push('\n');
                }
                EnvLine::Entry {
                    raw_line: Some(raw),
                    ..
                } => {
                    out.push_str(raw);
                    out.push('\n');
                }
                EnvLine::Entry {
                    exported,
                    key,
                    value,
                    raw_line: None,
                } => {
                    if *exported {
                        out.push_str("export ");
                    }
                    out.push_str(key);
                    out.push('=');
                    out.push_str(&format_env_value(value));
                    out.push('\n');
                }
            }
        }
        out
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic_secure(path, self.render().as_bytes())?;
        Ok(())
    }
}

fn unquote_env_value(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return raw[1..raw.len() - 1].to_string();
    }
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    raw.to_string()
}

fn format_env_value(val: &str) -> String {
    let needs_quotes = val.is_empty()
        || val
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '#' | '"' | '\''));
    if needs_quotes {
        let escaped = val.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        val.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_file_set_updates_last_duplicate_and_deduplicates_cleanly() {
        let mut env = EnvFile::parse("# comment\nFOO=first\nBAR=keep\nFOO=second\n");
        env.set("FOO", "fresh").expect("set FOO");
        assert_eq!(env.get("FOO"), Some("fresh"));
        let rendered = env.render();
        assert_eq!(rendered.matches("FOO=").count(), 1);
        assert!(rendered.contains("FOO=fresh"));
        assert!(rendered.contains("BAR=keep"));
        assert!(rendered.contains("# comment"));

        env.remove("FOO");
        assert_eq!(env.get("FOO"), None);
        env.set("NEW_KEY", "value").expect("set new");
        assert_eq!(env.get("NEW_KEY"), Some("value"));
    }

    #[test]
    fn env_file_preserves_untouched_raw_lines_and_unescapes_double_quotes() {
        let original = concat!(
            "# Header comment\n",
            "SINGLE_SECRET='pa$$word $HOME # keep literal'\n",
            "ESCAPED=\"hello \\\"world\\\" \\\\ path\"\n",
            "INLINE_COMMENT=alpha # trailing comment\n",
            "TARGET_KEY=old\n",
        );
        let mut env = EnvFile::parse(original);
        assert_eq!(env.get("ESCAPED"), Some("hello \"world\" \\ path"));

        // Modifying only TARGET_KEY leaves all other lines byte-for-byte identical.
        env.set("TARGET_KEY", "new").expect("set TARGET_KEY");
        let rendered = env.render();
        assert!(rendered.contains("SINGLE_SECRET='pa$$word $HOME # keep literal'\n"));
        assert!(rendered.contains("ESCAPED=\"hello \\\"world\\\" \\\\ path\"\n"));
        assert!(rendered.contains("INLINE_COMMENT=alpha # trailing comment\n"));
        assert!(rendered.contains("TARGET_KEY=new\n"));

        // Re-setting ESCAPED to its parsed value must NOT double-escape quotes or backslashes.
        let parsed_escaped = env.get("ESCAPED").expect("ESCAPED").to_string();
        env.set("ESCAPED", &parsed_escaped).expect("set ESCAPED");
        let rendered2 = env.render();
        assert!(
            rendered2.contains("ESCAPED=\"hello \\\"world\\\" \\\\ path\"\n"),
            "expected no double-escaping in:\n{rendered2}"
        );
    }
}
