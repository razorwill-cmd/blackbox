//! Helpers for showing recorded JSON. Recorded bodies are untrusted: they are
//! only ever shown as text, never parsed as markup. Pure, tested natively.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use serde_json::Value;

/// The marker the proxy writes in place of a masked secret.
pub const MASK: &str = "[REDACTED]";

/// Why a body was not stored, and how large it was, when the proxy kept only
/// a size placeholder.
pub fn omitted(body: &Value) -> Option<(&str, Option<u64>)> {
    let object = body.as_object()?;
    let reason = object.get("omitted")?.as_str()?;
    Some((reason, object.get("bytes").and_then(Value::as_u64)))
}

/// A binary body stored as base64.
pub fn binary(body: &Value) -> Option<usize> {
    let object = body.as_object()?;
    (object.get("encoding")?.as_str()? == "base64").then(|| {
        object
            .get("data")
            .and_then(Value::as_str)
            .map_or(0, |d| d.len() / 4 * 3)
    })
}

/// How many masked secrets the value holds.
pub fn redactions(value: &Value) -> usize {
    match value {
        Value::String(s) => s.matches(MASK).count(),
        Value::Array(items) => items.iter().map(redactions).sum(),
        Value::Object(map) => map.values().map(redactions).sum(),
        _ => 0,
    }
}

/// Whether a key or scalar anywhere in the value contains `needle`, which
/// must already be lowercase.
pub fn contains(value: &Value, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    match value {
        Value::Array(items) => items.iter().any(|v| contains(v, needle)),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| k.to_lowercase().contains(needle) || contains(v, needle)),
        other => scalar(other).to_lowercase().contains(needle),
    }
}

/// A scalar as JSON text: strings quoted and escaped.
pub fn scalar(value: &Value) -> String {
    match value {
        Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        Value::Array(a) => format!(
            "[{} {}]",
            a.len(),
            if a.len() == 1 { "item" } else { "items" }
        ),
        Value::Object(o) => format!(
            "{{{} {}}}",
            o.len(),
            if o.len() == 1 { "key" } else { "keys" }
        ),
        other => other.to_string(),
    }
}

/// Split `text` into runs, marking the ones that match `needle` (lowercase)
/// without regard to case.
pub fn segments(text: &str, needle: &str) -> Vec<(String, bool)> {
    if needle.is_empty() {
        return vec![(text.to_owned(), false)];
    }
    let lower = text.to_lowercase();
    // Lowercasing can change byte lengths; fall back to no highlight then.
    if lower.len() != text.len() {
        return vec![(text.to_owned(), false)];
    }
    let mut out = Vec::new();
    let mut at = 0;
    for (start, _) in lower.match_indices(needle) {
        if start < at
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(start + needle.len())
        {
            continue;
        }
        if start > at {
            out.push((text[at..start].to_owned(), false));
        }
        out.push((text[start..start + needle.len()].to_owned(), true));
        at = start + needle.len();
    }
    if at < text.len() {
        out.push((text[at..].to_owned(), false));
    }
    out
}

/// Escape one JSON Pointer reference token (RFC 6901).
pub fn pointer_token(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn placeholders_and_binary_bodies_are_recognized() {
        let body = json!({"omitted": "body exceeds the 32 MiB recording limit", "bytes": 40});
        assert_eq!(
            omitted(&body),
            Some(("body exceeds the 32 MiB recording limit", Some(40)))
        );
        assert_eq!(omitted(&json!({"omitted": true})), None);
        assert_eq!(omitted(&json!("text")), None);
        assert_eq!(
            binary(&json!({"encoding": "base64", "data": "AAAA"})),
            Some(3)
        );
        assert_eq!(binary(&json!({"encoding": "gzip"})), None);
    }

    #[test]
    fn counts_masked_secrets_everywhere() {
        let body = json!({"key": MASK, "nested": [format!("Bearer {MASK} and {MASK}"), 3]});
        assert_eq!(redactions(&body), 3);
        assert_eq!(redactions(&json!({"fine": "value"})), 0);
    }

    #[test]
    fn search_finds_keys_and_values_case_insensitively() {
        let body = json!({"Model": "claude-opus-5-5", "messages": [{"content": "Hello"}], "n": 42});
        assert!(contains(&body, "model"));
        assert!(contains(&body, "hello"));
        assert!(contains(&body, "42"));
        assert!(!contains(&body, "absent"));
        assert!(!contains(&body, ""));
    }

    #[test]
    fn highlights_split_on_matches() {
        assert_eq!(
            segments("Hello hello", "hello"),
            [
                ("Hello".into(), true),
                (" ".into(), false),
                ("hello".into(), true)
            ]
        );
        assert_eq!(segments("abc", ""), [("abc".into(), false)]);
        assert_eq!(segments("abc", "x"), [("abc".into(), false)]);
        // Text whose lowercase form changes length is left whole.
        assert_eq!(segments("İx", "x"), [("İx".into(), false)]);
    }

    #[test]
    fn scalars_and_pointers() {
        assert_eq!(scalar(&json!("a\"b")), r#""a\"b""#);
        assert_eq!(scalar(&json!(null)), "null");
        assert_eq!(scalar(&json!([1])), "[1 item]");
        assert_eq!(scalar(&json!({"a": 1, "b": 2})), "{2 keys}");
        assert_eq!(pointer_token("a/b~c"), "a~1b~0c");
    }
}
