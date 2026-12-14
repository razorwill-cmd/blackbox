//! Agent lifecycle hooks. The hook forwards metadata, never prompts or tool arguments.
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Agent {
    Codex,
    Claude,
    Gemini,
}

impl Agent {
    fn name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Gemini => "Gemini CLI",
        }
    }
    fn argument(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
        }
    }
    fn events(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &[
                "SessionStart",
                "UserPromptSubmit",
                "PostToolUse",
                "PostModelRequest",
                "Stop",
                "SessionEnd",
            ],
            Self::Claude => &[
                "SessionStart",
                "UserPromptSubmit",
                "PostToolUse",
                "PostToolUseFailure",
                "Stop",
                "SessionEnd",
            ],
            Self::Gemini => &[
                "SessionStart",
                "BeforeAgent",
                "AfterAgent",
                "AfterTool",
                "SessionEnd",
            ],
        }
    }
}

#[derive(Deserialize)]
struct HookInput {
    session_id: String,
    cwd: String,
    hook_event_name: String,
    model: Option<String>,
    tool_name: Option<String>,
}

pub async fn hook(agent: Agent) {
    // Streaming deserialization ignores large prompts and tool arguments without
    // retaining them. Cap hostile inputs, then drain the caller's pipe.
    let stdin = std::io::stdin();
    let mut stream = stdin.lock();
    let input = serde_json::from_reader::<_, HookInput>((&mut stream).take(8 * 1024 * 1024));
    let _ = std::io::copy(&mut stream, &mut std::io::sink());
    if std::env::var_os("BLACKBOX_RUN_RECORDING").is_none()
        && let Ok(input) = input
        && agent.events().contains(&input.hook_event_name.as_str())
    {
        let model = input.model.as_deref().filter(|s| s.len() <= 200);
        let tool = input.tool_name.as_deref().filter(|s| s.len() <= 200);
        let _ = crate::antigravity::forward_activity(
            agent.name(),
            &input.session_id,
            &input.hook_event_name,
            model,
            tool,
            std::iter::once(input.cwd.as_str()),
        )
        .await;
    }
    // Empty JSON has no permission or context side effects.
    println!("{{}}");
}

pub fn install_all() -> Vec<(&'static str, Result<PathBuf>)> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return vec![("Agents", Err(anyhow::anyhow!("HOME is not set")))];
    };
    let executable = match std::env::current_exe() {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(error) => return vec![("Agents", Err(error.into()))],
    };
    let codex = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"))
        .join("hooks.json");
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"))
        .join("settings.json");
    let gemini = home.join(".gemini/settings.json");
    vec![
        (
            "Codex",
            install_at(&codex, &executable, Agent::Codex).map(|()| codex),
        ),
        (
            "Claude Code",
            install_at(&claude, &executable, Agent::Claude).map(|()| claude),
        ),
        (
            "Gemini CLI",
            install_at(&gemini, &executable, Agent::Gemini).map(|()| gemini),
        ),
        ("Antigravity", crate::antigravity::install()),
    ]
}

fn has_blackbox_hook(path: &Path, marker: &str) -> bool {
    std::fs::read_to_string(path)
        .map(|text| text.contains(marker))
        .unwrap_or(false)
}

pub fn integration_statuses() -> Vec<blackbox_core::AgentIntegrationStatus> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let codex = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"))
        .join("hooks.json");
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"))
        .join("settings.json");
    let gemini = home.join(".gemini/settings.json");
    let antigravity = home.join(".gemini/config/hooks.json");

    vec![
        blackbox_core::AgentIntegrationStatus {
            id: "claude".into(),
            name: "Claude Code".into(),
            connected: has_blackbox_hook(&claude, "agent-hook claude"),
            description: "Automatically records Claude Code sessions, prompts, and tool actions."
                .into(),
            config_path: Some(claude.display().to_string()),
            note: None,
        },
        blackbox_core::AgentIntegrationStatus {
            id: "gemini".into(),
            name: "Gemini CLI".into(),
            connected: has_blackbox_hook(&gemini, "agent-hook gemini"),
            description: "Automatically records Gemini CLI sessions, turns, and tool calls.".into(),
            config_path: Some(gemini.display().to_string()),
            note: None,
        },
        blackbox_core::AgentIntegrationStatus {
            id: "codex".into(),
            name: "Codex".into(),
            connected: has_blackbox_hook(&codex, "agent-hook codex"),
            description: "Automatically records Codex sessions and tool usage.".into(),
            config_path: Some(codex.display().to_string()),
            note: Some("In Codex, run /hooks once to trust the Blackbox hook.".into()),
        },
        blackbox_core::AgentIntegrationStatus {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            connected: has_blackbox_hook(&antigravity, "antigravity-hook"),
            description: "Automatically records Antigravity desktop agent activity.".into(),
            config_path: Some(antigravity.display().to_string()),
            note: None,
        },
    ]
}

fn install_at(path: &Path, executable: &str, agent: Agent) -> Result<()> {
    let parent = path.parent().context("settings path has no parent")?;
    std::fs::create_dir_all(parent)?;
    let mut settings: Value = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            serde_json::from_slice(&std::fs::read(path)?).context("invalid settings JSON")?
        }
        Ok(_) => bail!("settings path is not a regular file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e.into()),
    };
    let root = settings
        .as_object_mut()
        .context("settings must be a JSON object")?;
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("hooks must be an object")?;
    let suffix = format!(" agent-hook {}", agent.argument());
    let command = format!("'{}'{suffix}", executable.replace('\'', "'\\''"));
    for event in agent.events() {
        let groups = hooks
            .entry(*event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .context("hook event must be an array")?;
        // Remove only our own old handler, preserving other handlers and matchers.
        groups.retain_mut(|group| {
            if let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                let before = handlers.len();
                handlers.retain(|h| {
                    !h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|c| c.ends_with(&suffix))
                });
                return before == handlers.len() || !handlers.is_empty();
            }
            true
        });
        let mut handler = json!({"type":"command", "command": command});
        if matches!(agent, Agent::Gemini) {
            handler["name"] = json!("blackbox-recorder");
            handler["timeout"] = json!(3000);
        } else {
            handler["timeout"] = json!(3);
            if matches!(
                *event,
                "PostToolUse" | "PostToolUseFailure" | "PostModelRequest"
            ) {
                handler["async"] = json!(true);
            }
        }
        groups.push(json!({"hooks":[handler]}));
    }
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random)
        .map_err(|e| anyhow::anyhow!("generating temporary filename: {e}"))?;
    let temp = parent.join(format!(
        ".blackbox-agent-hooks-{:016x}.tmp",
        u64::from_ne_bytes(random)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let result = (|| -> Result<()> {
        let mut file = options.open(&temp)?;
        serde_json::to_writer_pretty(&mut file, &settings)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_preserves_other_handlers_and_is_idempotent() {
        for agent in [Agent::Codex, Agent::Claude, Agent::Gemini] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("settings.json");
            std::fs::write(&path, r#"{"theme":"dark","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"other-hook"}]}]}}"#).unwrap();
            install_at(&path, "/tmp/blackbox", agent).unwrap();
            install_at(&path, "/tmp/blackbox", agent).unwrap();
            let data: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(data["theme"], "dark");
            let groups = data["hooks"]["SessionStart"].as_array().unwrap();
            assert_eq!(groups.len(), 2);
            assert_eq!(groups[0]["hooks"][0]["command"], "other-hook");
        }
    }
}
