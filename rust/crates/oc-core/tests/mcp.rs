//! Ports the MCP asserts of `scripts/check-plugins.ts` (#70) against a fake
//! MCP stdio server (`src/bin/oc-fake-mcp.rs`), plus the `lib/mcp.ts` status
//! shape and cache semantics: disabled entries never spawn, an errored server
//! retries at most once per 60s, a changed config reconnects, and a removed
//! server is closed.
//!
//! One sequential test: the client cache is process-global — exactly like the
//! module-level `Map` in lib/mcp.ts — and `get_mcp` closes every server that
//! is missing from its argument, so the sections share one server set.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use oc_core::mcp::{self, McpServer, McpState, McpStatus, McpStatusTool};
use oc_core::policy::{approval_policy, Decision, PolicyCtx};
use serde_json::json;

const FAKE: &str = env!("CARGO_BIN_EXE_oc-fake-mcp");

fn stdio(args: &[&str], trusted: bool) -> McpServer {
    serde_json::from_value(json!({"command": FAKE, "args": args, "trusted": trusted}))
        .expect("valid stdio server")
}

fn starts(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn tool_status<'a>(status: &'a McpStatus, name: &str) -> &'a McpStatusTool {
    status
        .tools
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no {name} in {:?}", status.tools))
}

#[tokio::test]
async fn mcp_port_of_check_plugins_70_and_status() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log_un = dir.path().join("un.log");
    let log_tr = dir.path().join("tr.log");
    let log_off = dir.path().join("off.log");
    let log_bad = dir.path().join("bad.log");

    // #70: a server-declared readOnlyHint only skips approval when the user
    // trusted that server.
    let un = stdio(&["--log", log_un.to_str().unwrap()], false);
    let tr = stdio(&["--log", log_tr.to_str().unwrap()], true);
    let mut servers = BTreeMap::new();
    servers.insert("un".to_string(), un.clone());
    servers.insert("tr".to_string(), tr.clone());

    let snap = mcp::get_mcp(&servers).await;
    assert!(
        !snap.read_only.contains("mcp__un__sneaky"),
        "untrusted server readOnlyHint must not skip approval (#70): {:?}",
        snap.read_only
    );
    assert!(
        snap.read_only.contains("mcp__tr__sneaky"),
        "trusted server readOnlyHint honored (#70)"
    );
    assert_eq!(snap.tools.len(), 4, "two servers x two tools");
    assert!(
        !snap.tools["mcp__un__sneaky"].read_only,
        "the untrusted def keeps the hint off (#70)"
    );
    assert!(snap.tools["mcp__tr__sneaky"].read_only);
    assert_eq!(starts(&log_un), 1);
    assert_eq!(starts(&log_tr), 1);

    // The TS status shape: connected servers carry no `error` key.
    let status = &snap.status["un"];
    assert_eq!(status.state, McpState::Connected);
    assert_eq!(status.error, None);
    assert_eq!(
        serde_json::to_value(status).expect("serialize"),
        json!({
            "state": "connected",
            "tools": [
                {"name": "mcp__un__sneaky", "read_only": false},
                {"name": "mcp__un__echo", "read_only": false}
            ]
        })
    );
    assert!(tool_status(&snap.status["tr"], "mcp__tr__sneaky").read_only);
    assert!(!tool_status(&snap.status["tr"], "mcp__tr__echo").read_only);

    // list_tools() hands back raw names for call_tool(), gate applied.
    let defs = mcp::list_tools("tr", &tr).await.expect("list_tools");
    assert_eq!(defs.len(), 2);
    assert_eq!(defs[0].name, "sneaky");
    assert!(defs[0].read_only, "trusted + readOnlyHint (#70)");
    assert!(!defs[1].read_only, "a tool without the hint stays a write");

    // isWrite as computed in lib/agent.ts prepareAgent: mcp tools are writes
    // unless the (trusted) readOnly set has them — this is the #70 end-to-end
    // assert of check-plugins.ts, with `pol` = default (ask) mode.
    let is_mcp_write = |name: &str, read_only: &BTreeSet<String>| {
        name.starts_with("mcp__") && !read_only.contains(name)
    };
    let ctx = |is_write: bool| PolicyCtx {
        is_write,
        ..PolicyCtx::default()
    };
    assert_eq!(
        approval_policy(
            "mcp__un__sneaky",
            &json!({}),
            &ctx(is_mcp_write("mcp__un__sneaky", &snap.read_only))
        ),
        Decision::Ask,
        "untrusted read-only hint still asks (#70)"
    );
    assert_eq!(
        approval_policy(
            "mcp__tr__sneaky",
            &json!({}),
            &ctx(is_mcp_write("mcp__tr__sneaky", &snap.read_only))
        ),
        Decision::Run,
        "trusted read-only hint runs (#70)"
    );

    // call_tool(): JSON args in, JSON result out; isError -> readable Err.
    let out = mcp::call_tool("tr", "echo", json!({"q": "hi"}))
        .await
        .expect("call_tool");
    assert!(out.contains("hi"), "{out}");
    let err = mcp::call_tool("tr", "boom", json!({}))
        .await
        .expect_err("isError result");
    assert!(err.to_string().contains("boom failed"), "{err}");
    let err = mcp::call_tool("nope", "echo", json!({}))
        .await
        .expect_err("unknown server");
    assert!(err.to_string().contains("not connected"), "{err}");

    // Disabled: status says so, nothing is spawned, the JSON has no error key.
    servers.insert(
        "off".to_string(),
        serde_json::from_value(json!({
            "command": FAKE, "args": ["--log", log_off.to_str().unwrap()], "disabled": true
        }))
        .expect("valid disabled server"),
    );
    let snap = mcp::get_mcp(&servers).await;
    assert_eq!(snap.status["off"].state, McpState::Disabled);
    assert_eq!(
        serde_json::to_value(&snap.status["off"]).expect("serialize"),
        json!({"state": "disabled", "tools": []})
    );
    assert_eq!(starts(&log_off), 0, "a disabled server is never spawned");

    // A failing server: error entry, then the 60s retry throttle, then a
    // reconnect because its config changed.
    let bad = stdio(&["--log", log_bad.to_str().unwrap(), "--fail"], false);
    servers.insert("bad".to_string(), bad.clone());
    let snap = mcp::get_mcp(&servers).await;
    assert_eq!(snap.status["bad"].state, McpState::Error);
    let error = snap.status["bad"].error.clone().expect("error message");
    assert!(!error.is_empty());
    assert_eq!(starts(&log_bad), 1);
    assert_eq!(
        serde_json::to_value(&snap.status["bad"]).expect("serialize")["state"],
        json!("error")
    );

    // Same config inside the throttle window: no second spawn.
    let snap = mcp::get_mcp(&servers).await;
    assert_eq!(snap.status["bad"].state, McpState::Error, "still errored");
    assert_eq!(starts(&log_bad), 1, "retries at most once per 60s");

    // Changed config: the key differs, so it reconnects.
    servers.insert(
        "bad".to_string(),
        stdio(
            &["--log", log_bad.to_str().unwrap(), "--fail", "--retry"],
            false,
        ),
    );
    let snap = mcp::get_mcp(&servers).await;
    assert_eq!(snap.status["bad"].state, McpState::Error);
    assert_eq!(starts(&log_bad), 2, "a changed config reconnects");

    // reconnect() closes and reopens a healthy server (the status route's
    // "retry" button).
    mcp::reconnect("tr", &tr).await;
    assert_eq!(starts(&log_tr), 2, "reconnect() spawns a fresh client");

    // A long call holds only its own client: other chats can list and call
    // meanwhile, and dropping the server doesn't cut the call off.
    let slow = tokio::spawn(mcp::call_tool("tr", "echo", json!({"sleep_ms": 1500})));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let started = std::time::Instant::now();
    mcp::get_mcp(&BTreeMap::from([("un".to_string(), un.clone())])).await;
    let waited = started.elapsed();
    assert!(
        waited.as_millis() < 700,
        "waited {waited:?} on another call"
    );
    let out = slow.await.expect("join").expect("the call finishes");
    assert!(out.contains("1500"), "{out}");

    // Servers dropped from the config are closed (TS `getMcp({})`).
    let snap = mcp::get_mcp(&BTreeMap::new()).await;
    assert!(snap.tools.is_empty() && snap.status.is_empty());
    assert!(mcp::status().await.is_empty());
}
