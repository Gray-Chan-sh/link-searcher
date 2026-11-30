//! Real-process MCP stdio smoke test.
//!
//! Spawns the actual sidecar binary, speaks newline-delimited JSON-RPC over
//! stdin/stdout, and asserts:
//! - every stdout line is JSON-RPC (logs must go to stderr);
//! - initialize / tools/list work;
//! - a tool call against a closed port returns a readable tool-level error;
//! - an unknown tool is a protocol-level error.
//!
//! No HTTP server is needed: the API call is expected to fail (connection
//! refused) and that failure is exactly what we assert on.
//!
//! Debug-only: the `--dev-insecure-tls` flag does not exist in release builds.
#![cfg(debug_assertions)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde_json::{Value, json};

fn spawn_sidecar() -> (Child, Receiver<String>) {
    let exe = env!("CARGO_BIN_EXE_link-searcher-mcp");
    let mut child = Command::new(exe)
        .args([
            "--base-url",
            "https://127.0.0.1:1",
            "--dev-insecure-tls",
        ])
        .env("LS_MCP_API_TOKEN", "test-token")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sidecar");

    // Drain stderr so the child never blocks on a full pipe.
    let stderr = child.stderr.take().expect("stderr");
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("[sidecar stderr] {line}");
        }
    });

    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    (child, rx)
}

fn send(child: &mut Child, value: &Value) {
    let stdin = child.stdin.as_mut().expect("stdin");
    writeln!(stdin, "{value}").expect("write request");
    stdin.flush().expect("flush request");
}

fn read_json(rx: &Receiver<String>, timeout: Duration) -> Value {
    let line = rx
        .recv_timeout(timeout)
        .unwrap_or_else(|_| panic!("timed out waiting for a JSON-RPC response"));
    assert!(
        line.trim_start().starts_with('{'),
        "stdout must contain only JSON-RPC, got: {line}"
    );
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON-RPC line: {e}\n{line}"))
}

#[test]
fn stdio_is_pure_json_rpc_and_tools_are_routed() {
    let (mut child, rx) = spawn_sidecar();
    let timeout = Duration::from_secs(15);

    send(
        &mut child,
        &json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "e2e", "version": "0.1.0" }
            }
        }),
    );
    let init = read_json(&rx, timeout);
    assert_eq!(init["result"]["serverInfo"]["name"], "link-searcher");
    assert!(init["result"]["capabilities"]["tools"].is_object());

    send(
        &mut child,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}),
    );

    send(
        &mut child,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
    );
    let list = read_json(&rx, timeout);
    let tools = list["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    assert_eq!(tools.len(), 6, "expected six read-only tools: {tools:?}");

    // Closed port: the tool call must come back as a readable tool error, not
    // as a protocol crash or a non-JSON stdout line.
    send(
        &mut child,
        &json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "search_documents",
                "arguments": { "query": "测试", "limit": 1 }
            }
        }),
    );
    let call = read_json(&rx, timeout);
    assert_eq!(call["result"]["isError"], true);
    let text = call["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        text.contains("未连接"),
        "expected a connection-refused hint, got: {text}"
    );

    // Unknown tool: protocol-level JSON-RPC error.
    send(
        &mut child,
        &json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "does_not_exist", "arguments": {} }
        }),
    );
    let unknown = read_json(&rx, timeout);
    assert!(
        unknown.get("error").is_some(),
        "unknown tool must be a protocol error: {unknown}"
    );

    let _ = child.kill();
    let _ = child.wait();
}
