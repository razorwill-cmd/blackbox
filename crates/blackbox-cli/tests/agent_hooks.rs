use blackbox_core::EventKind;
use serde_json::json;
use std::{
    io::Write,
    process::{Command, Stdio},
    time::Duration,
};

struct Server(std::process::Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn send(project: &std::path::Path, agent: &str, event: &str, suppress: bool) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_blackbox"));
    command
        .args(["agent-hook", agent])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if suppress {
        command.env("BLACKBOX_RUN_RECORDING", "1");
    } else {
        command.env_remove("BLACKBOX_RUN_RECORDING");
    }
    let mut child = command.spawn().unwrap();
    let payload = json!({"session_id":"shared-123", "cwd":project, "hook_event_name":event,
        "model":"test-model", "tool_name":"edit_file", "prompt":"private-prompt", "tool_input":{"content":"x".repeat(200_000)}});
    write!(child.stdin.take().unwrap(), "{payload}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "{}");
}

#[tokio::test]
async fn native_hooks_create_separate_live_sessions_without_storing_prompt_or_tool_arguments() {
    let project = tempfile::tempdir().unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    let child = Command::new(env!("CARGO_BIN_EXE_blackbox"))
        .args(["start", "--port", &port.to_string(), "--project"])
        .arg(project.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _server = Server(child);
    for _ in 0..100 {
        if project.path().join(".blackbox/dashboard-port").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    for (agent, event) in [
        ("codex", "UserPromptSubmit"),
        ("claude", "PostToolUse"),
        ("gemini", "AfterTool"),
    ] {
        send(project.path(), agent, event, false);
        send(project.path(), agent, event, true);
    }
    let store = blackbox_store::Store::open_existing(project.path())
        .await
        .unwrap();
    let sessions = store.sessions().await.unwrap();
    for (name, event) in [
        ("Codex", "UserPromptSubmit"),
        ("Claude Code", "PostToolUse"),
        ("Gemini CLI", "AfterTool"),
    ] {
        let label = format!("Run · {name} · shared-123");
        let session = sessions.iter().find(|s| s.name == label).unwrap();
        let events = store.events(session.id).await.unwrap();
        assert_eq!(events.len(), 1);
        assert!(
            matches!(&events[0].kind, EventKind::Activity{app, event: kind, tool: Some(tool), ..} if app == name && kind == event && tool == "edit_file")
        );
        let saved = serde_json::to_string(&events).unwrap();
        assert!(!saved.contains("private-prompt") && !saved.contains(&"x".repeat(100)));
    }
}
