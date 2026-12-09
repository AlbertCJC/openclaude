//! P3b integration: a local fixture plugin merged through `plugin_layers` —
//! skills, commands, agents, hooks and a fake MCP stdio server (`oc-fake-mcp`)
//! — plus the #70 write-classification end to end (a trusted server's
//! `readOnlyHint` runs, an untrusted one asks) and the enabled-gate.
//!
//! One sequential test: the MCP client cache is process-global (like the
//! module-level `Map` in lib/mcp.ts), and `get_mcp` closes every server that
//! is missing from its argument.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

use oc_core::agent::{self, ApprovalCb, PrepareOpts};
use oc_core::config::{Config, Effort, Mode};
use oc_core::mcp::McpState;
use oc_core::policy::Decision;
use oc_core::provider::{ChatClient, ToolCall};
use serde_json::{json, Value};
use tempfile::TempDir;

const FAKE: &str = env!("CARGO_BIN_EXE_oc-fake-mcp");

fn put(file: &Path, text: &str) {
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    std::fs::write(file, text).expect("write");
}

/// The fixture plugin: skills, commands, agents, hooks and two MCP servers —
/// one untrusted, one trusted (so the #70 gate has both sides).
fn fixture_plugin(dir: &Path, log_un: &Path, log_tr: &Path) {
    put(
        &dir.join(".claude-plugin").join("plugin.json"),
        r#"{"name":"fx","version":"1.0.0","agents":"./agents"}"#,
    );
    put(
        &dir.join("skills").join("hello").join("SKILL.md"),
        "---\ndescription: hi\n---\nhello",
    );
    put(
        &dir.join("commands").join("git").join("cmd.md"),
        "---\ndescription: a command\n---\nrun $ARGUMENTS",
    );
    put(
        &dir.join("agents").join("helper.md"),
        "---\nname: helper\ndescription: helps\ntools: Read, Grep\nmodel: sonnet\n---\nYou are the helper.",
    );
    put(
        &dir.join("hooks").join("hooks.json"),
        r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"never"}]}]}}"#,
    );
    put(
        &dir.join(".mcp.json"),
        &json!({
            "mcpServers": {
                "srv": { "command": FAKE, "args": ["--log", log_un] },
                "trusted": { "command": FAKE, "args": ["--log", log_tr], "trusted": true }
            }
        })
        .to_string(),
    );
}

// ---- minimal SSE model mock (test_support is crate-private) ---------------

fn sse(chunks: &[Value]) -> String {
    let mut out = String::new();
    for c in chunks {
        let mut obj =
            json!({ "id": "1", "object": "chat.completion.chunk", "created": 0, "model": "x" });
        if let (Some(dst), Some(src)) = (obj.as_object_mut(), c.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        out.push_str(&format!("data: {obj}\n\n"));
    }
    out.push_str("data: [DONE]\n\n");
    out
}

fn text_turn(text: &str) -> String {
    sse(&[
        json!({"choices":[{"index":0,"delta":{"role":"assistant","content":text},"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
    ])
}

fn tool_turn(calls: &[(&str, &str, Value)]) -> String {
    let tool_calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(i, (id, name, input))| {
            json!({
                "index": i,
                "id": id,
                "type": "function",
                "function": { "name": name, "arguments": serde_json::to_string(input).expect("json") }
            })
        })
        .collect();
    sse(&[
        json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":tool_calls},"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
    ])
}

fn read_body(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    while buf.len() < head_end + len {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Ok(String::from_utf8_lossy(&buf[head_end..(head_end + len).min(buf.len())]).into_owned())
}

/// Serve one scripted SSE turn per request until the test ends; returns the
/// base URL for `ChatClient`.
fn spawn_model(responder: impl Fn(&Value) -> String + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind model mock");
    let port = listener.local_addr().expect("local addr").port();
    let responder = Arc::new(responder);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let Ok(body) = read_body(&mut stream) else {
                continue;
            };
            let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let out = responder(&value);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                out.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.shutdown(Shutdown::Write);
        }
    });
    format!("http://127.0.0.1:{port}/v1")
}

fn tool_names(prepared: &agent::Prepared) -> Vec<String> {
    prepared
        .dynamic
        .iter()
        .map(|(d, _)| d.name.to_string())
        .collect()
}

#[tokio::test]
async fn plugin_layers_merge_mcp_skills_agents_and_gates() {
    let fx = TempDir::new().expect("fx");
    let ws = TempDir::new().expect("ws");
    let log_un = fx.path().join("un.log");
    let log_tr = fx.path().join("tr.log");
    fixture_plugin(fx.path(), &log_un, &log_tr);

    let mut cfg = Config {
        workspace: ws.path().to_string_lossy().into_owned(),
        mode: Mode::Ask,
        ..Config::default()
    };
    cfg.plugins.insert(
        "fx@local".into(),
        json!({
            "enabled": true,
            "path": fx.path().to_string_lossy(),
            "marketplace": "local"
        }),
    );

    let prepared = agent::prepare(&cfg, "do it", PrepareOpts::default())
        .await
        .expect("prepare");
    let names = tool_names(&prepared);

    // Skills, commands and agents through the layers, `<plugin>`-prefixed.
    let skills = oc_core::skills::list_skills(&cfg);
    assert!(
        skills.iter().any(|s| s.name == "fx:hello"),
        "plugin skill loaded: {:?}",
        skills.iter().map(|s| &s.name).collect::<Vec<_>>()
    );
    assert!(
        oc_core::commands::slash_commands(&cfg)
            .iter()
            .any(|c| c.name == "fx:git:cmd"),
        "plugin command listed"
    );
    let (task_def, _) = prepared
        .dynamic
        .iter()
        .find(|(d, _)| d.name == "task")
        .expect("task tool");
    assert!(
        task_def
            .description
            .to_string()
            .contains("- fx:helper: helps"),
        "task lists the plugin's agents (#78): {}",
        task_def.description
    );
    assert_eq!(prepared.hooks.get(oc_core::hooks::HookEvent::Stop).len(), 1);

    // MCP merged through the layers: both servers connected, the #70 gate
    // applied per server trust.
    assert_eq!(
        prepared.mcp_status["fx__srv"].state,
        McpState::Connected,
        "plugin server connected: {:?}",
        prepared.mcp_status
    );
    assert_eq!(
        prepared.mcp_status["fx__trusted"].state,
        McpState::Connected
    );
    assert!(
        !prepared.mcp_read_only.contains("mcp__fx__srv__sneaky"),
        "an untrusted server's readOnlyHint never skips approval (#70): {:?}",
        prepared.mcp_read_only
    );
    assert!(
        prepared.mcp_read_only.contains("mcp__fx__trusted__sneaky"),
        "a trusted server's readOnlyHint is honored (#70): {:?}",
        prepared.mcp_read_only
    );
    assert!(
        !prepared.mcp_read_only.contains("mcp__fx__trusted__echo"),
        "a tool without the hint stays a write"
    );
    for want in ["mcp__fx__srv__echo", "mcp__fx__trusted__sneaky"] {
        assert!(names.iter().any(|n| n == want), "{want} merged: {names:?}");
    }

    // Executing one goes through the shared cache into the fake server.
    let echo = prepared
        .dynamic
        .iter()
        .find(|(d, _)| d.name == "mcp__fx__srv__echo")
        .expect("echo tool")
        .1
        .clone();
    let out = echo(json!({ "q": "hi" })).await.expect("call_tool");
    assert!(out.contains("hi"), "{out}");

    // End-to-end classification in the loop: the untrusted tool asks (deny),
    // the trusted read-only one runs without asking.
    let model = spawn_model(|body: &Value| {
        let msgs = body["messages"].as_array().cloned().unwrap_or_default();
        let answered = msgs.iter().any(|m| m["role"] == "tool");
        if answered {
            text_turn("done")
        } else {
            tool_turn(&[
                ("call_un", "mcp__fx__srv__echo", json!({ "q": "hi" })),
                ("call_tr", "mcp__fx__trusted__sneaky", json!({})),
            ])
        }
    });
    let client = ChatClient::new(model, vec![], true, "x");
    let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let asked2 = Arc::clone(&asked);
    let approval: ApprovalCb = Arc::new(move |call: ToolCall| {
        let asked = Arc::clone(&asked2);
        Box::pin(async move {
            asked.lock().unwrap().push(call.id.clone());
            Decision::Denied("nope, denied".to_string())
        })
    });
    let result = agent::run_turn(
        &client,
        &prepared,
        "do it",
        Effort::Medium,
        &approval,
        &mut |_| {},
    )
    .await
    .expect("turn");
    assert_eq!(result.text, "done");
    assert_eq!(
        *asked.lock().unwrap(),
        vec!["call_un".to_string()],
        "only the untrusted (write-classified) tool asks (#70)"
    );

    // Disabled gate: a disabled plugin contributes nothing at all.
    let mut off = cfg.clone();
    off.plugins.insert(
        "fx@local".into(),
        json!({
            "enabled": false,
            "path": fx.path().to_string_lossy(),
            "marketplace": "local"
        }),
    );
    let prepared_off = agent::prepare(&off, "do it", PrepareOpts::default())
        .await
        .expect("prepare");
    let off_names = tool_names(&prepared_off);
    assert!(
        !off_names.iter().any(|n| n.starts_with("mcp__fx__")),
        "disabled plugin contributes no MCP tools: {off_names:?}"
    );
    assert!(
        !prepared_off
            .mcp_read_only
            .contains("mcp__fx__trusted__sneaky"),
        "disabled plugin contributes no read-only grants"
    );
    assert!(
        !oc_core::skills::list_skills(&off)
            .iter()
            .any(|s| s.name.starts_with("fx:")),
        "disabled plugin contributes no skills"
    );
    let (task_off, _) = prepared_off
        .dynamic
        .iter()
        .find(|(d, _)| d.name == "task")
        .expect("task tool always exists");
    assert!(
        !task_off.description.to_string().contains("- fx:helper:"),
        "disabled plugin contributes no agents (#78)"
    );
    assert!(
        !prepared_off.mcp_status.contains_key("fx__srv"),
        "disabled servers are never connected: {:?}",
        prepared_off.mcp_status
    );

    // Closing every server (TS `getMcp({})`).
    let closed = oc_core::mcp::get_mcp(&Default::default()).await;
    assert!(closed.tools.is_empty() && closed.status.is_empty());
}
