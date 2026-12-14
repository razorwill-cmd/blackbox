use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
    time::Duration,
};

use blackbox_core::EventKind;
use serde_json::json;

struct Server(std::process::Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn call_hook(project: &std::path::Path, event: &str) -> std::process::Output {
    let mut process = Command::new(env!("CARGO_BIN_EXE_blackbox"))
        .arg("antigravity-hook")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = json!({
        "hookEventName": event, "conversationId": "conv-123", "cwd": project,
        "workspacePaths": [project], "modelName": "gemini-test",
        "lastUserInput": "private-prompt-example", "toolCall": {
            "name": "edit_file", "args": {"Content": "private-tool-example"}
        }
    });
    write!(process.stdin.take().unwrap(), "{input}").unwrap();
    process.wait_with_output().unwrap()
}

#[tokio::test]
async fn hooks_follow_live_project_without_recording_private_payloads() {
    let project = tempfile::tempdir().unwrap();
    fs::create_dir(project.path().join(".blackbox")).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let server = Command::new(env!("CARGO_BIN_EXE_blackbox"))
        .args(["start", "--project"])
        .arg(project.path())
        .arg("--port")
        .arg(port.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut server = Server(server);
    for _ in 0..100 {
        if project.path().join(".blackbox/dashboard-port").exists()
            && std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    for (event, response) in [
        ("SessionStart", "{}"),
        ("PostToolUse", "{}"),
        ("Stop", "{\"decision\":\"stop\"}"),
    ] {
        let output = call_hook(project.path(), event);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), response);
    }
    let store = blackbox_store::Store::open_existing(project.path())
        .await
        .unwrap();
    let sessions = store.sessions().await.unwrap();
    let agent = sessions
        .iter()
        .filter(|s| s.name == "Run · Antigravity · conv-123")
        .collect::<Vec<_>>();
    assert_eq!(agent.len(), 1);
    let events = store.events(agent[0].id).await.unwrap();
    assert_eq!(events.len(), 3);
    assert!(
        matches!(&events[1].kind, EventKind::Activity { app, event, model: Some(model), tool: Some(tool) }
        if app == "Antigravity" && event == "PostToolUse" && model == "gemini-test" && tool == "edit_file")
    );
    let encoded = serde_json::to_string(&events).unwrap();
    assert!(
        !encoded.contains("private-prompt-example") && !encoded.contains("private-tool-example")
    );
    let mut large = Command::new(env!("CARGO_BIN_EXE_blackbox"))
        .arg("antigravity-hook")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let large_input =
        json!({"hookEventName":"PostToolUse", "toolCall":{"args":{"Content":"x".repeat(200_000)}}});
    write!(large.stdin.take().unwrap(), "{large_input}").unwrap();
    let large_output = large.wait_with_output().unwrap();
    assert!(large_output.status.success());
    assert_eq!(String::from_utf8_lossy(&large_output.stdout).trim(), "{}");
    assert_eq!(store.events(agent[0].id).await.unwrap().len(), 3);
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    assert!(call_hook(project.path(), "PostInvocation").status.success());
    assert_eq!(store.events(agent[0].id).await.unwrap().len(), 3);
}
