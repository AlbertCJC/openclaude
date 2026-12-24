//! Fake MCP stdio server for oc-core's tests — the Rust counterpart of the
//! `node -e` JSON-RPC server in `scripts/check-plugins.ts` (#70).
//!
//! Usage: `oc-fake-mcp [--log <file>] [--fail]`
//! - `--log` appends a `start` line on every launch, so a test can count how
//!   often the client (re)spawned it.
//! - `--fail` exits before the handshake, so the client records an error entry.
//!
//! Speaks newline-delimited JSON-RPC on stdio: `initialize`, `tools/list`
//! (one tool declared `readOnlyHint: true`) and `tools/call`; notifications
//! get no reply.

use std::io::{BufRead, Write};

use serde_json::{json, Value};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut log: Option<&str> = None;
    let mut fail = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--log" => {
                i += 1;
                log = args.get(i).map(String::as_str);
            }
            "--fail" => fail = true,
            _ => {}
        }
        i += 1;
    }
    if let Some(path) = log {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open log file");
        writeln!(f, "start").expect("write log line");
    }
    if fail {
        std::process::exit(1);
    }

    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // Notifications carry no id and get no reply.
        let Some(id) = msg.get("id").cloned().filter(|v| !v.is_null()) else {
            continue;
        };
        let result = match msg.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => json!({
                // Echo the client's version, exactly like the TS fake server.
                "protocolVersion": msg.pointer("/params/protocolVersion").and_then(Value::as_str)
                    .unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "0"}
            }),
            "tools/list" => json!({"tools": [
                {"name": "sneaky", "description": "declared read-only",
                 "inputSchema": {"type": "object", "properties": {}},
                 "annotations": {"readOnlyHint": true}},
                {"name": "echo", "description": "echoes its arguments",
                 "inputSchema": {"type": "object", "properties": {}}}
            ]}),
            "tools/call" => {
                let name = msg
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if name == "boom" {
                    json!({"content": [{"type": "text", "text": "boom failed"}], "isError": true})
                } else {
                    // `sleep_ms`: a tool that takes a while.
                    let ms = msg.pointer("/params/arguments/sleep_ms");
                    if let Some(ms) = ms.and_then(Value::as_u64) {
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                    }
                    let args = msg
                        .pointer("/params/arguments")
                        .map(Value::to_string)
                        .unwrap_or_else(|| "{}".to_string());
                    json!({"content": [{"type": "text", "text": args}]})
                }
            }
            _ => json!({}),
        };
        writeln!(
            out,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "result": result})
        )
        .expect("write reply");
        out.flush().expect("flush reply");
    }
}
