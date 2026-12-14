use std::{collections::BTreeSet, fs, path::Path, process::Stdio, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

struct Client {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    id: u64,
}

impl Client {
    async fn connect(project: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_blackbox"))
            .args(["mcp", "--project", "."])
            .current_dir(project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut client = Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
            id: 0,
        };
        let init = client
            .request(
                "initialize",
                json!({
                    "protocolVersion":"2025-11-25", "capabilities":{},
                    "clientInfo":{"name":"blackbox-pipe-test","version":"1"}
                }),
            )
            .await;
        assert_eq!(init["protocolVersion"], "2025-11-25");
        assert_eq!(init["serverInfo"]["name"], "blackbox");
        assert!(init["capabilities"]["tools"].is_object());
        client
            .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await;
        client
    }

    async fn send(&mut self, message: Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.input.write_all(line.as_bytes()).await.unwrap();
        self.input.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))
            .await;
        let line = self
            .output
            .next_line()
            .await
            .unwrap()
            .expect("server reply");
        let msg: Value = serde_json::from_str(&line).expect("stdout must contain only JSON-RPC");
        assert_eq!(msg["jsonrpc"], "2.0");
        assert_eq!(msg["id"], self.id);
        assert!(msg.get("error").is_none(), "{msg}");
        msg["result"].clone()
    }

    async fn call(&mut self, name: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name":name,"arguments":args}))
            .await
    }

    async fn ok(&mut self, name: &str, args: Value) -> Value {
        let result = self.call(name, args).await;
        assert_eq!(result["isError"], false, "{result}");
        let text: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text, result["structuredContent"]);
        text
    }

    async fn close(mut self) {
        drop(self.input);
        assert!(
            self.output.next_line().await.unwrap().is_none(),
            "unexpected stdout at shutdown"
        );
        let output = self.child.wait_with_output().await.unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("starting Blackbox MCP server"));
    }
}

#[tokio::test]
async fn checkpoint_branch_diff_and_recover_over_stdio() {
    timeout(Duration::from_secs(45), exercise_server())
        .await
        .expect("MCP server timed out");
}

async fn exercise_server() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let text = root.join("message");
    let binary = root.join("image.bin");
    fs::write(&text, "before\n").unwrap();
    fs::write(&binary, [0xff, 0, 4]).unwrap();

    let mut client = Client::connect(root).await;
    let list = client.request("tools/list", json!({})).await;
    let names: BTreeSet<_> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            assert_eq!(tool["inputSchema"]["type"], "object");
            tool["name"].as_str().unwrap()
        })
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "blackbox_checkpoint",
            "blackbox_status",
            "blackbox_branch",
            "blackbox_diff",
            "blackbox_rewind",
            "blackbox_search"
        ])
    );
    let first = client
        .ok("blackbox_checkpoint", json!({"label":"baseline"}))
        .await;
    let branch = client
        .ok("blackbox_branch", json!({"name":"experiment"}))
        .await;
    assert_eq!(branch["branch"]["fork_event_id"], first["event_id"]);
    fs::write(&text, "after\n").unwrap();
    fs::remove_file(&binary).unwrap();
    let second = client.ok("blackbox_checkpoint", json!({})).await;
    assert_eq!(second["branch_id"], branch["branch"]["id"]);
    assert_ne!(second["branch_id"], first["branch_id"]);
    assert_eq!(second["session_id"], first["session_id"]);

    let diff = client
        .ok(
            "blackbox_diff",
            json!({
                "from_snapshot_id":first["snapshot_id"], "to_snapshot_id":second["snapshot_id"]
            }),
        )
        .await;
    let changes = diff["changes"].as_array().unwrap();
    assert!(changes.iter().any(
        |c| c["path"] == "message" && c["patch"].as_str().unwrap().contains("-before\n+after")
    ));
    assert!(
        changes
            .iter()
            .any(|c| c["path"] == "image.bin" && c["change"] == "deleted")
    );

    fs::write(root.join("unrecorded"), [0x80, 0, 255]).unwrap();
    let failure = client
        .call("blackbox_rewind", json!({"snapshot_id":"unknown"}))
        .await;
    assert_eq!(failure["isError"], true);
    assert!(
        failure["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unknown snapshot")
    );
    let partial = client
        .ok(
            "blackbox_rewind",
            json!({"snapshot_id":first["snapshot_id"],"only_files":["message"]}),
        )
        .await;
    assert_eq!(fs::read(&text).unwrap(), b"before\n");
    assert!(!binary.exists());
    let full = client
        .ok(
            "blackbox_rewind",
            json!({"snapshot_id":first["snapshot_id"]}),
        )
        .await;
    assert_eq!(fs::read(&binary).unwrap(), [0xff, 0, 4]);
    assert!(!root.join("unrecorded").exists());
    let status = client.ok("blackbox_status", json!({})).await;
    assert_eq!(status["active"]["tip_event_id"], second["event_id"]);
    assert_eq!(status["recent_captures"][0]["label"], "pre_rewind_safety");
    assert_eq!(
        status["recent_captures"][0]["snapshot_id"],
        full["safety_snapshot_id"]
    );
    assert_eq!(status["recent_captures"][3]["label"], "baseline");
    client.close().await;

    let mut client = Client::connect(root).await;
    let status = client.ok("blackbox_status", json!({})).await;
    assert_eq!(status["active"], Value::Null);
    assert_eq!(
        status["recent_captures"][1]["snapshot_id"],
        partial["safety_snapshot_id"]
    );
    client
        .ok(
            "blackbox_rewind",
            json!({"snapshot_id":partial["safety_snapshot_id"]}),
        )
        .await;
    assert_eq!(fs::read(&text).unwrap(), b"after\n");
    assert_eq!(fs::read(root.join("unrecorded")).unwrap(), [0x80, 0, 255]);
    assert!(!binary.exists());
    client.close().await;
}
