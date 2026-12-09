//! End-to-end stdio test: spawn the real `cortexenv-mcp` binary against
//! a stub HTTP API and drive it with JSON-RPC over stdin/stdout.

use axum::{
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn stub_server() -> String {
    async fn execute() -> Json<Value> {
        Json(json!({
            "id": "11111111-1111-4111-8111-111111111111",
            "exit_code": 0,
            "stdout": "hello\n",
            "stderr": "",
            "timed_out": false,
            "duration_ms": 12,
            "completed_at": "2026-12-09T00:00:00Z",
            "artifacts": []
        }))
    }
    async fn execute_async() -> (axum::http::StatusCode, Json<Value>) {
        (
            axum::http::StatusCode::ACCEPTED,
            Json(json!("22222222-2222-4222-8222-222222222222")),
        )
    }
    async fn health() -> &'static str {
        "ok"
    }
    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/execute", post(execute))
        .route("/v1/execute/async", post(execute_async));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn stdio_initialize_list_and_call_execute() {
    let base_url = stub_server().await;
    // `CARGO_BIN_EXE_*` is not reliably set for this package's test
    // target, so resolve the binary explicitly: prefer the env var when
    // cargo provides it, else the workspace target dir (the binary is
    // built by `cargo test -p sandbox-mcp`).
    let exe = std::env::var("CARGO_BIN_EXE_cortexenv_mcp").unwrap_or_else(|_| {
        format!(
            "{}/../../target/debug/cortexenv-mcp",
            env!("CARGO_MANIFEST_DIR")
        )
    });
    let mut child = tokio::process::Command::new(exe)
        .env("CORTEXENV_BASE_URL", &base_url)
        .env_remove("CORTEXENV_API_KEY")
        .env_remove("CORTEXENV_JWT")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("cortexenv-mcp binary must spawn");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut lines = BufReader::new(stdout).lines();

    async fn send(
        stdin: &mut tokio::process::ChildStdin,
        lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        payload: &str,
    ) -> Value {
        stdin.write_all(payload.as_bytes()).await.unwrap();
        stdin.write_all(b"\n").await.unwrap();
        stdin.flush().await.unwrap();
        let line = tokio::time::timeout(std::time::Duration::from_secs(15), lines.next_line())
            .await
            .expect("reply within 15s")
            .expect("stdout open")
            .expect("a reply line");
        serde_json::from_str(&line).expect("reply must be valid JSON")
    }

    // initialize
    let reply = send(
        &mut stdin,
        &mut lines,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#,
    )
    .await;
    assert_eq!(reply["result"]["serverInfo"]["name"], "cortexenv-mcp");
    assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");

    // notification: no reply must arrive (send ping right after and
    // check the next line is the ping reply, not a notification reply).
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    let reply = send(
        &mut stdin,
        &mut lines,
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
    )
    .await;
    assert_eq!(reply["id"], 2);
    assert_eq!(reply["result"], json!({}));

    // tools/list
    let reply = send(
        &mut stdin,
        &mut lines,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
    )
    .await;
    let tools = reply["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 13);

    // tools/call execute against the stub API
    let reply = send(
        &mut stdin,
        &mut lines,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"cortexenv_execute","arguments":{"code":"print('hello')"}}}"#,
    )
    .await;
    assert_eq!(reply["result"]["isError"], false);
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(parsed["stdout"], "hello\n");

    // tools/call execute_async returns the bare UUID
    let reply = send(
        &mut stdin,
        &mut lines,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"cortexenv_execute_async","arguments":{"code":"print(1)"}}}"#,
    )
    .await;
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(parsed["job_id"], "22222222-2222-4222-8222-222222222222");

    // EOF on stdin ends the server.
    drop(stdin);
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
        .await
        .expect("server exits on stdin EOF")
        .expect("wait succeeds");
    assert!(status.success(), "exit status: {status}");
}
