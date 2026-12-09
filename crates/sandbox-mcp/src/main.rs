//! `cortexenv-mcp`: MCP stdio server for CortexEnv.
//!
//! Reads newline-delimited JSON-RPC 2.0 requests on stdin and writes one
//! JSON-RPC response per line on stdout. Diagnostics go to stderr only —
//! stdout must carry nothing but protocol messages.
//!
//! Configuration (environment):
//! - `CORTEXENV_BASE_URL` — API base URL (default `http://127.0.0.1:8080`)
//! - `CORTEXENV_API_KEY` — API-key credential (preferred when set)
//! - `CORTEXENV_JWT` — JWT credential (used when no API key is set)
//!
//! Authentication, roles, quotas, and tenant isolation are enforced by
//! the API server; this process never executes code directly.

use sandbox_mcp::{ApiClient, McpServer};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("cortexenv-mcp 0.1.0 — MCP stdio server for CortexEnv");
        println!();
        println!("Usage: cortexenv-mcp");
        println!();
        println!("Reads JSON-RPC 2.0 (newline-delimited) on stdin, writes");
        println!("responses on stdout. Configure with environment:");
        println!("  CORTEXENV_BASE_URL  API base URL (default http://127.0.0.1:8080)");
        println!("  CORTEXENV_API_KEY   API-key credential");
        println!("  CORTEXENV_JWT       JWT credential");
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("cortexenv-mcp 0.1.0");
        return;
    }

    let client = ApiClient::from_env();
    let server = McpServer::new(client);
    eprintln!("cortexenv-mcp: listening on stdio");
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = server.handle_line(&line).await {
            if stdout.write_all(reply.as_bytes()).await.is_err() {
                break;
            }
            if stdout.write_all(b"\n").await.is_err() {
                break;
            }
            if stdout.flush().await.is_err() {
                break;
            }
        }
    }
}
