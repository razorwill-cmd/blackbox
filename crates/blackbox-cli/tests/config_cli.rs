//! `.blackbox/config.toml` as `blackbox start` and `blackbox config` see it.
use std::{fs, path::Path, process::Stdio, time::Duration};

use tempfile::tempdir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::Command,
    time::timeout,
};

fn write_config(root: &Path, text: &str) {
    fs::create_dir_all(root.join(".blackbox")).unwrap();
    fs::write(root.join(".blackbox/config.toml"), text).unwrap();
}

fn blackbox(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_blackbox"));
    command.current_dir(root).kill_on_drop(true);
    command
}

async fn get(port: u16, path: &str, token: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn config_command_prints_the_merged_settings() {
    let project = tempdir().unwrap();
    let root = project.path();
    let defaults = blackbox(root).arg("config").output().await.unwrap();
    assert!(defaults.status.success());
    let text = String::from_utf8(defaults.stdout).unwrap();
    assert!(text.contains("port = 8787"), "{text}");
    assert!(text.contains("redact = true"), "{text}");
    assert!(
        text.contains("anthropic = \"https://api.anthropic.com\""),
        "{text}"
    );

    write_config(
        root,
        "redact = false\n[upstreams]\nllama = \"http://127.0.0.1:9\"\n",
    );
    let custom = blackbox(root).arg("config").output().await.unwrap();
    let text = String::from_utf8(custom.stdout).unwrap();
    assert!(text.contains("redact = false"), "{text}");
    assert!(text.contains("llama = \"http://127.0.0.1:9\""), "{text}");
}

#[tokio::test]
async fn start_refuses_an_invalid_config_before_listening() {
    let project = tempdir().unwrap();
    let root = project.path();
    write_config(root, "port = 8787\nmemroy_budget_mib = 256\n");
    let output = timeout(
        Duration::from_secs(20),
        blackbox(root).arg("start").output(),
    )
    .await
    .expect("start should fail fast")
    .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("config.toml"), "{error}");
    assert!(error.contains("memroy_budget_mib"), "{error}");
    // Nothing was recorded: start stopped before opening the history.
    assert!(!root.join(".blackbox/history.sqlite3").exists());
}

#[tokio::test]
async fn start_uses_the_config_file_and_flags_override_it() {
    let project = tempdir().unwrap();
    let root = project.path();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    write_config(root, &format!("port = {port}\nmemory_budget_mib = 256\n"));
    let mut child = blackbox(root)
        .args(["start", "--memory-budget", "384"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let link = timeout(Duration::from_secs(20), lines.next_line())
        .await
        .expect("start printed no dashboard link")
        .unwrap()
        .unwrap();
    // The port came from the file.
    assert!(
        link.starts_with(&format!("Dashboard: http://127.0.0.1:{port}/auth?token=")),
        "{link}"
    );
    let token = link.rsplit('=').next().unwrap();
    let response = get(port, "/api/recorder", token).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    // The flag beat the file's 256 MiB.
    assert!(
        response.contains(&format!("\"budget_bytes\":{}", 384u64 << 20)),
        "{response}"
    );
    child.kill().await.unwrap();
}
