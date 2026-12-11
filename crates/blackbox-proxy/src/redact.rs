//! Mask credentials in recorded bodies and URLs before they are stored.
//!
//! This recognizes known formats (provider key prefixes, JWTs, PEM private
//! keys, Bearer tokens, Blackbox's own sign-in link) and the values of fields
//! and query parameters with credential names. It is a safety net, not a
//! secret detector: an unrecognized format, or a secret a model streams in
//! pieces across several server-sent events, is recorded as is.
use std::{borrow::Cow, sync::LazyLock};

use regex::{Captures, Regex};
use serde_json::{Map, Value};

pub(crate) const MASK: &str = "[REDACTED]";

/// Whole-match patterns: every match is replaced.
static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        // PEM private keys, including the armor lines.
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        // Anthropic, OpenAI and other `sk-` keys.
        r"|\bsk-[A-Za-z0-9][A-Za-z0-9_\-]{19,}",
        // Stripe secret and restricted keys.
        r"|\b[sr]k_(?:live|test)_[A-Za-z0-9]{16,}",
        // GitHub tokens.
        r"|\bgh[pousr]_[A-Za-z0-9]{36,}|\bgithub_pat_[A-Za-z0-9_]{22,}",
        // GitLab personal access tokens.
        r"|\bglpat-[A-Za-z0-9_\-]{20,}",
        // AWS access key IDs.
        r"|\b(?:AKIA|ASIA)[A-Z0-9]{16}\b",
        // Google API keys.
        r"|\bAIza[0-9A-Za-z_\-]{35}",
        // Slack tokens.
        r"|\bxox[abprs]-[A-Za-z0-9\-]{10,}",
        // Hugging Face tokens.
        r"|\bhf_[A-Za-z0-9]{30,}",
        // JSON Web Tokens.
        r"|\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
    ))
    .expect("valid pattern")
});

/// Patterns whose `secret` group is replaced, keeping the label for context.
static LABELED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        // Authorization headers and Bearer tokens in text.
        r"(?i)\b(?:bearer|basic|token)\s+(?P<secret>[A-Za-z0-9._~+/\-]{16,}=*)",
        // Blackbox's sign-in link and cookie.
        r"|[?&]token=(?P<link>[0-9a-f]{64})\b",
        r"|blackbox_token_[0-9]+=(?P<cookie>[0-9a-f]{64})\b",
        // `password = "..."`, `API_KEY: ...` and similar assignments.
        r#"|(?i)\b[A-Za-z0-9_\-]*(?:api[_\-]?key|secret|passw(?:or)?d|access[_\-]?token|auth[_\-]?token|private[_\-]?key)["']?\s*[:=]\s*["']?(?P<value>[A-Za-z0-9_\-+/=~!@#$%^&*]{8,})"#,
    ))
    .expect("valid pattern")
});

/// Mask known credential formats in free text.
pub(crate) fn text(input: &str) -> Cow<'_, str> {
    let first = TOKENS.replace_all(input, MASK);
    let labeled = LABELED.replace_all(&first, |caps: &Captures| {
        let whole = caps.get(0).expect("match");
        let secret = ["secret", "link", "cookie", "value"]
            .into_iter()
            .find_map(|name| caps.name(name))
            .expect("one group matches");
        let start = secret.start() - whole.start();
        let end = secret.end() - whole.start();
        let whole = whole.as_str();
        format!("{}{MASK}{}", &whole[..start], &whole[end..])
    });
    match labeled {
        Cow::Owned(changed) => Cow::Owned(changed),
        Cow::Borrowed(_) => first,
    }
}

/// Query parameters whose values are always credentials. `key` is included
/// here (Google-style API keys) but not for JSON fields, where it is common.
fn sensitive_param(name: &str) -> bool {
    name.eq_ignore_ascii_case("key") || sensitive_name(name)
}

/// Field names whose string values are always credentials.
fn sensitive_name(name: &str) -> bool {
    let normal: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(
        normal.as_str(),
        "apikey"
            | "xapikey"
            | "authorization"
            | "proxyauthorization"
            | "password"
            | "passwd"
            | "secret"
            | "clientsecret"
            | "token"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "sessiontoken"
            | "authtoken"
            | "privatekey"
            | "secretaccesskey"
            | "awssecretaccesskey"
            | "cookie"
            | "setcookie"
    )
}

/// Mask credentials throughout a recorded JSON value. A base64 body (binary
/// content) is left alone; a placeholder has nothing to mask.
pub(crate) fn value(value: &mut Value) {
    if value.get("encoding").and_then(Value::as_str) == Some("base64") {
        return;
    }
    walk(value);
}

fn walk(value: &mut Value) {
    match value {
        Value::String(s) => {
            if let Cow::Owned(masked) = text(s) {
                *s = masked;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(walk),
        Value::Object(map) => object(map),
        _ => {}
    }
}

fn object(map: &mut Map<String, Value>) {
    for (key, item) in map.iter_mut() {
        if sensitive_name(key) && item.is_string() {
            *item = Value::String(MASK.into());
        } else {
            walk(item);
        }
    }
}

/// Mask credential-named query parameters and known formats in a request path.
pub(crate) fn path_and_query(path: &str) -> String {
    let (base, query) = match path.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (path, None),
    };
    let mut out = text(base).into_owned();
    if let Some(query) = query {
        out.push('?');
        let pairs: Vec<String> = query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((name, _)) if sensitive_param(name) => format!("{name}={MASK}"),
                _ => text(pair).into_owned(),
            })
            .collect();
        out.push_str(&pairs.join("&"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn known_formats_are_masked_in_text() {
        let cases = [
            "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
            "sk-proj-AbCdEfGhIjKlMnOpQrStUv_wxyz0123",
            "ghp_0123456789abcdefghijABCDEFGHIJ012345",
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
            "AKIAIOSFODNN7EXAMPLE",
            "AIzaSyA-0123456789abcdefghijklmnopqrstu",
            "xoxb-1234567890-abcdefghij",
            "sk_live_0123456789abcdefABCD",
            "glpat-abcdefghij0123456789",
            "hf_abcdefghijklmnopqrstuvwxyz012345",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
        ];
        for secret in cases {
            let line = format!("here: {secret} done");
            assert_eq!(text(&line), format!("here: {MASK} done"), "{secret}");
        }
        let pem = "a\n-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----\nb";
        assert_eq!(text(pem), format!("a\n{MASK}\nb"));
    }

    #[test]
    fn labeled_secrets_keep_their_label() {
        assert_eq!(
            text("Authorization: Bearer abcdefghijklmnop0123456789"),
            format!("Authorization: Bearer {MASK}")
        );
        assert_eq!(
            text("export OPENAI_API_KEY=abc123def456ghi"),
            format!("export OPENAI_API_KEY={MASK}")
        );
        assert_eq!(
            text(r#"{"db_password": "hunter2hunter2"}"#),
            format!(r#"{{"db_password": "{MASK}"}}"#)
        );
        let hex = "0123456789abcdef".repeat(4);
        assert_eq!(
            text(&format!("http://127.0.0.1:8787/auth?token={hex}")),
            format!("http://127.0.0.1:8787/auth?token={MASK}")
        );
        assert_eq!(
            text(&format!("blackbox_token_8787={hex}")),
            format!("blackbox_token_8787={MASK}")
        );
    }

    #[test]
    fn ordinary_text_and_code_are_untouched() {
        for plain in [
            "The quick brown fox jumps over the lazy dog.",
            "let tokens = count_tokens(&input);",
            "max_tokens: 1024, input_tokens: 17",
            "fn api_key() -> String { env::var(\"KEY\").unwrap() }",
            "sk-short",
            "a1b2c3d4e5f6",
        ] {
            assert!(matches!(text(plain), Cow::Borrowed(_)), "{plain}");
        }
    }

    #[test]
    fn json_values_and_credential_fields_are_masked() {
        let mut body = json!({
            "model": "claude-opus-5-5",
            "max_tokens": 1024,
            "api_key": "anything-at-all",
            "headers": {"X-Api-Key": "short", "Authorization": "Basic Zm9vOmJhcg=="},
            "messages": [{"role": "user", "content": "use sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz please"}],
            "usage": {"input_tokens": 5, "token": 7},
            "input": {"key": "user-preferences"}
        });
        value(&mut body);
        assert_eq!(body["model"], "claude-opus-5-5");
        assert_eq!(body["max_tokens"], 1024);
        assert_eq!(body["api_key"], MASK);
        assert_eq!(body["headers"]["X-Api-Key"], MASK);
        assert_eq!(body["headers"]["Authorization"], MASK);
        assert_eq!(body["messages"][0]["content"], format!("use {MASK} please"));
        // Only string values of credential fields are masked.
        assert_eq!(body["usage"]["token"], 7);
        assert_eq!(body["input"]["key"], "user-preferences");
        let mut binary = json!({"encoding": "base64", "data": "c2stYW50LWFwaTAzLUFiQ2RFZg=="});
        let before = binary.clone();
        value(&mut binary);
        assert_eq!(binary, before);
    }

    #[test]
    fn query_parameters_are_masked_by_name() {
        assert_eq!(
            path_and_query("/v1/models?key=AIzaSecret&alt=json&api-key=x"),
            format!("/v1/models?key={MASK}&alt=json&api-key={MASK}")
        );
        assert_eq!(path_and_query("/v1/messages"), "/v1/messages");
    }
}
