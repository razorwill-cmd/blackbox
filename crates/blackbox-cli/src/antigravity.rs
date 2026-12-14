//! Best-effort Antigravity hook. Never changes the agent's decision or logs
//! prompt text, tool arguments, transcript contents, or credentials.
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config;

/// Publish only a port, never the dashboard's authentication token. A stale
/// file is harmless: hooks authenticate and verify the recorder's project.
pub fn publish_dashboard(project: &Path, port: u16) -> Result<()> {
    let directory = project.join(".blackbox");
    let path = directory.join("dashboard-port");
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random)
        .map_err(|e| anyhow::anyhow!("generating temporary filename: {e}"))?;
    let temp = directory.join(format!(
        ".dashboard-port-{:016x}.tmp",
        u64::from_ne_bytes(random)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let result = (|| -> Result<()> {
        let mut file = options.open(&temp)?;
        write!(file, "{port}")?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

/// Install one named hook without replacing any other Antigravity settings.
pub fn install() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    let path = PathBuf::from(home).join(".gemini/config/hooks.json");
    let executable = std::env::current_exe()?.to_string_lossy().into_owned();
    install_at(&path, &executable)?;
    Ok(path)
}

fn install_at(path: &Path, executable: &str) -> Result<()> {
    let parent = path.parent().context("hook path has no parent")?;
    std::fs::create_dir_all(parent)?;
    let mut config = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            serde_json::from_slice::<Value>(&std::fs::read(path)?)
                .context("reading existing Antigravity hooks")?
        }
        Ok(_) => bail!("Antigravity hooks path is not a regular file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e.into()),
    };
    let object = config
        .as_object_mut()
        .context("Antigravity hooks must be a JSON object")?;
    if let Some(existing) = object.get("blackbox-recorder") {
        let previous = existing
            .pointer("/SessionStart/0/command")
            .and_then(Value::as_str);
        if !previous.is_some_and(|s| s.ends_with(" antigravity-hook")) {
            bail!("the existing blackbox-recorder hook is not managed by Blackbox");
        }
    }
    // Antigravity runs commands through a shell; quote the executable path.
    let command = format!("'{}' antigravity-hook", executable.replace('\'', "'\\''"));
    let handler = json!({"type":"command", "command": command, "timeout": 3});
    let tools = json!({"matcher":"*", "hooks":[handler.clone()]});
    object.insert(
        "blackbox-recorder".into(),
        json!({
            "SessionStart": [handler.clone()], "PreInvocation": [handler.clone()],
            "PostInvocation": [handler.clone()], "PostToolUse": [tools], "Stop": [handler]
        }),
    );
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random)
        .map_err(|e| anyhow::anyhow!("generating temporary filename: {e}"))?;
    let temp = parent.join(format!(
        ".blackbox-hooks-{:016x}.tmp",
        u64::from_ne_bytes(random)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let result = (|| -> Result<()> {
        let mut file = options.open(&temp)?;
        serde_json::to_writer_pretty(&mut file, &config)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

pub async fn hook() {
    let mut bytes = Vec::new();
    let stdin = std::io::stdin();
    let mut input_stream = stdin.lock();
    let result = (&mut input_stream).take(65_537).read_to_end(&mut bytes);
    if bytes.len() > 65_536 {
        // Drain large tool inputs without retaining them or breaking the
        // caller's stdin pipe; this event is deliberately not recorded.
        let _ = std::io::copy(&mut input_stream, &mut std::io::sink());
    }
    let mut event = None;
    if result.is_ok()
        && bytes.len() <= 65_536
        && let Ok(input) = serde_json::from_slice::<Value>(&bytes)
    {
        event = input
            .get("hookEventName")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let _ = forward(&input).await;
    }
    // Delegate tool authorization to Antigravity's normal policy.
    match event.as_deref() {
        Some("PreToolUse") => println!("{{\"decision\":\"allow\"}}"),
        Some("Stop") => println!("{{\"decision\":\"stop\"}}"),
        _ => println!("{{}}"),
    }
}

async fn forward(input: &Value) -> Option<()> {
    let event = input.get("hookEventName")?.as_str()?;
    if !matches!(
        event,
        "SessionStart" | "PreInvocation" | "PostInvocation" | "PreToolUse" | "PostToolUse" | "Stop"
    ) {
        return None;
    }
    let conversation = input.get("conversationId")?.as_str()?;
    let model = input
        .get("modelName")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= 200);
    let tool = input
        .pointer("/toolCall/name")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= 200);
    let paths = input
        .get("workspacePaths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .chain(input.get("cwd").and_then(Value::as_str));
    forward_activity("Antigravity", conversation, event, model, tool, paths).await
}

pub async fn forward_activity<'a>(
    app: &str,
    conversation: &str,
    event: &str,
    model: Option<&str>,
    tool: Option<&str>,
    paths: impl Iterator<Item = &'a str>,
) -> Option<()> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(600))
        .build()
        .ok()?;
    for path in paths {
        let Ok(path) = Path::new(path).canonicalize() else {
            continue;
        };
        for project in path.ancestors() {
            let token_path = project.join(".blackbox/api-token");
            let Ok(token) = std::fs::read_to_string(token_path) else {
                continue;
            };
            let Ok(file) = config::load(project) else {
                continue;
            };
            let Ok(settings) = config::resolve(file, config::Flags::default()) else {
                continue;
            };
            let published = std::fs::read_to_string(project.join(".blackbox/dashboard-port"))
                .ok()
                .and_then(|s| s.trim().parse::<u16>().ok());
            for port in published.into_iter().chain(std::iter::once(settings.port)) {
                let base = format!("http://127.0.0.1:{port}");
                let Ok(status) = client
                    .get(format!("{base}/api/recorder"))
                    .bearer_auth(token.trim())
                    .send()
                    .await
                else {
                    continue;
                };
                let Ok(status) = status.error_for_status() else {
                    continue;
                };
                let Ok(status) = status.json::<blackbox_core::RecorderStatus>().await else {
                    continue;
                };
                if Path::new(&status.project).canonicalize().ok().as_deref() != Some(project) {
                    continue;
                }
                let body = json!({"app": app, "conversation_id": conversation, "event": event, "model": model, "tool": tool});
                let _ = client
                    .post(format!("{base}/api/integrations/agent-activity"))
                    .bearer_auth(token.trim())
                    .json(&body)
                    .send()
                    .await;
                return Some(());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_preserves_other_hooks_and_refuses_a_name_collision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.json");
        std::fs::write(&path, r#"{"other":{"enabled":false}}"#).unwrap();
        install_at(&path, "/path/with ' quotes/blackbox").unwrap();
        let config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(config["other"]["enabled"], false);
        assert_eq!(
            config["blackbox-recorder"]["PostToolUse"][0]["matcher"],
            "*"
        );
        assert!(
            config["blackbox-recorder"]["SessionStart"][0]["command"]
                .as_str()
                .unwrap()
                .contains("'\\''")
        );
        install_at(&path, "/new/blackbox").unwrap();
        std::fs::write(&path, r#"{"blackbox-recorder":{"custom":true}}"#).unwrap();
        assert!(install_at(&path, "/new/blackbox").is_err());
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            r#"{"blackbox-recorder":{"custom":true}}"#
        );
    }
}
