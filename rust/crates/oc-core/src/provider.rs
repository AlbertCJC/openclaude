//! OpenAI-compatible chat client — the streaming half of `streamText`
//! (lib/agent.ts) plus `keyFallbackFetch` and the route's AUTH_HINT errors.
//!
//! - POST `{baseURL}/chat/completions` with `stream: true`, SSE parse
//!   (`data:` lines, `[DONE]`, tool_call deltas accumulated by index, `usage`).
//! - Multi-key fallback: try keys in order, rotate on 401/402/403/429 (the
//!   `keyFallbackFetch` set), then surface the last response's error.
//! - `reasoning_effort` only when effort != medium (max sends xhigh — the
//!   ponytail comment in prepareAgent: OpenAI-compatible APIs top out there).
//! - Local providers (ollama/lmstudio) never send an Authorization header.

use crate::config::Effort;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// A parsed tool call: id, function name and the accumulated argument string.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// Unique id for providers that omit tool-call ids (or reuse one across steps).
pub(crate) fn fresh_call_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("call_auto_{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// One chat message in OpenAI wire shape.
#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    User {
        content: String,
    },
    Assistant {
        content: Option<String>,
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

impl Serialize for Msg {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let v = match self {
            Msg::User { content } => json!({ "role": "user", "content": content }),
            Msg::Assistant {
                content,
                tool_calls,
            } => {
                let calls: Vec<Value> = tool_calls
                    .iter()
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "type": "function",
                            "function": { "name": t.name, "arguments": t.arguments }
                        })
                    })
                    .collect();
                json!({
                    "role": "assistant",
                    "content": content.clone().map_or(Value::Null, Value::String),
                    "tool_calls": calls
                })
            }
            Msg::Tool {
                tool_call_id,
                content,
            } => json!({ "role": "tool", "tool_call_id": tool_call_id, "content": content }),
        };
        v.serialize(s)
    }
}

/// A tool offered to the model (the `tools` array entry). `Cow` because MCP
/// tools (P3b) carry runtime names/descriptions, the built-ins static ones.
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: Cow<'static, str>,
    pub description: Cow<'static, str>,
    pub parameters: Value,
}

impl Serialize for ToolDef {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters
            }
        })
        .serialize(s)
    }
}

/// Provider token usage from the stream's `usage` chunk.
#[derive(Debug, Clone, Default, serde::Deserialize, PartialEq)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

/// One model response: final text, tool calls (by index order) and usage.
#[derive(Debug, Clone, Default)]
pub struct Completion {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<Usage>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("{0}")]
    Message(String),
}

// AUTH_HINT from app/api/chat/route.ts (errText): the codes the user can fix
// in Settings → Providers get a human hint instead of the provider's raw body.
const AUTH_HINT: [&str; 3] = [
    "API key rejected (401). Check the key for this model's provider in Settings \u{2192} Providers.",
    "Provider says payment is required (402). Check your credits for this provider.",
    "Access denied (403). This key may not have access to the selected model.",
];

/// `reasoning_effort` for the body: medium = provider default (omit; some
/// providers reject it on non-reasoning models), max tops out at xhigh.
fn reasoning_effort(effort: Effort) -> Option<&'static str> {
    match effort {
        Effort::Medium => None,
        Effort::Max => Some("xhigh"),
        Effort::Low => Some("low"),
        Effort::High => Some("high"),
        Effort::Xhigh => Some("xhigh"),
    }
}

/// `Clone` so a turn can hand its client to the `task` subagent loop (the
/// subagent reuses the main turn's model, like lib/agent.ts).
#[derive(Clone)]
pub struct ChatClient {
    http: reqwest::Client,
    base_url: String,
    keys: Vec<String>,
    local: bool,
    pub model: String,
}

impl ChatClient {
    /// `keys` in provider order (key 1 first); `local` = no Authorization ever.
    pub fn new(
        base_url: impl Into<String>,
        keys: Vec<String>,
        local: bool,
        model: impl Into<String>,
    ) -> Self {
        ChatClient {
            http: reqwest::Client::new(),
            base_url: base_url.into(),
            keys,
            local,
            model: model.into(),
        }
    }

    /// One streaming model call. `on_text` receives content deltas as they
    /// arrive (the CLI prints them); returns the accumulated completion.
    pub async fn chat(
        &self,
        system: &str,
        messages: &[Msg],
        tools: &[ToolDef],
        effort: Effort,
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Completion, ProviderError> {
        let mut wire: Vec<Value> = vec![json!({ "role": "system", "content": system })];
        wire.extend(
            messages
                .iter()
                .map(|m| serde_json::to_value(m).expect("msg serializes")),
        );
        let mut body = json!({ "model": self.model, "messages": wire, "stream": true });
        if !tools.is_empty() {
            body["tools"] = serde_json::to_value(tools).expect("tools serialize");
        }
        if let Some(e) = reasoning_effort(effort) {
            body["reasoning_effort"] = json!(e);
        }

        // keyFallbackFetch: rotate only on auth/rate-limit statuses; any other
        // response (success or a real error) is the answer.
        let attempts: Vec<Option<&str>> = if self.keys.is_empty() {
            vec![None]
        } else {
            self.keys.iter().map(|k| Some(k.as_str())).collect()
        };
        let mut last: Option<reqwest::Response> = None;
        for key in attempts {
            let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
            let mut req = self.http.post(url).json(&body);
            if !self.local {
                if let Some(k) = key {
                    req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {k}"));
                }
            }
            let res = req
                .send()
                .await
                .map_err(|e| ProviderError::Message(e.to_string()))?;
            let status = res.status().as_u16();
            if matches!(status, 401 | 402 | 403 | 429) {
                last = Some(res);
                continue;
            }
            if status >= 400 {
                return Err(error_for_status(status, res).await);
            }
            return parse_stream(res, on_text).await;
        }
        let res = last.expect("the key loop always sets last when it falls through");
        let status = res.status().as_u16();
        Err(error_for_status(status, res).await)
    }
}

/// The route's `errText`: AUTH_HINT wins, else the provider's `error.message`,
/// else a bare status.
async fn error_for_status(status: u16, res: reqwest::Response) -> ProviderError {
    if (401..=403).contains(&status) {
        return ProviderError::Message(AUTH_HINT[(status - 401) as usize].to_string());
    }
    let body = res.text().await.unwrap_or_default();
    let msg = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| format!("HTTP {status}"));
    ProviderError::Message(msg)
}

/// SSE decode: content deltas stream through `on_text`, tool_call deltas
/// accumulate by index (id/name first-wins, arguments append), `usage` captured
/// wherever it appears.
async fn parse_stream(
    res: reqwest::Response,
    on_text: &mut (dyn FnMut(&str) + Send),
) -> Result<Completion, ProviderError> {
    let mut stream = res.bytes_stream();
    // Bytes, not text: a character may be split across two chunks.
    let mut buf: Vec<u8> = Vec::new();
    let mut finished = false;
    let mut content = String::new();
    let mut calls: BTreeMap<u64, ToolCall> = BTreeMap::new();
    let mut usage: Option<Usage> = None;

    'outer: while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| ProviderError::Message(e.to_string()))?;
        buf.extend_from_slice(&bytes);
        while let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            let Some(payload) = line.strip_prefix("data:") else {
                continue; // headers/keep-alive comments are not data lines
            };
            let payload = payload.trim_start();
            if payload.is_empty() {
                continue;
            }
            if payload == "[DONE]" {
                finished = true;
                break 'outer;
            }
            let v: Value = serde_json::from_str(payload)
                .map_err(|e| ProviderError::Message(format!("bad SSE data: {e}")))?;
            // A failure after the 200 went out arrives as an event.
            if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
                let msg = e.get("message").and_then(Value::as_str);
                return Err(ProviderError::Message(
                    msg.map_or_else(|| e.to_string(), String::from),
                ));
            }
            if let Some(choice) = v
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|c| c.first())
            {
                finished |= choice.get("finish_reason").is_some_and(|f| !f.is_null());
                if let Some(delta) = choice.get("delta") {
                    if let Some(t) = delta.get("content").and_then(Value::as_str) {
                        if !t.is_empty() {
                            content.push_str(t);
                            on_text(t);
                        }
                    }
                    if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                        for (pos, tc) in tcs.iter().enumerate() {
                            let idx = tc
                                .get("index")
                                .and_then(Value::as_u64)
                                .unwrap_or(pos as u64);
                            let entry = calls.entry(idx).or_insert_with(|| ToolCall {
                                id: String::new(),
                                name: String::new(),
                                arguments: String::new(),
                            });
                            if let Some(id) = tc.get("id").and_then(Value::as_str) {
                                if entry.id.is_empty() {
                                    entry.id = id.to_string();
                                }
                            }
                            if let Some(f) = tc.get("function") {
                                if let Some(n) = f.get("name").and_then(Value::as_str) {
                                    entry.name.push_str(n);
                                }
                                if let Some(a) = f.get("arguments").and_then(Value::as_str) {
                                    entry.arguments.push_str(a);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(u) = v.get("usage") {
                if !u.is_null() {
                    if let Ok(parsed) = serde_json::from_value::<Usage>(u.clone()) {
                        usage = Some(parsed);
                    }
                }
            }
        }
    }

    if !finished {
        return Err(ProviderError::Message(
            "The connection closed before the reply finished, so it was cut off.".into(),
        ));
    }

    let mut calls: Vec<ToolCall> = calls.into_values().collect();
    for call in &mut calls {
        if call.id.trim().is_empty() {
            call.id = fresh_call_id();
        }
    }
    Ok(Completion {
        content,
        tool_calls: calls,
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{spawn_mock, sse, text_turn};
    use serde_json::json;
    use std::sync::Arc;

    fn client(base: &str, keys: &[&str], local: bool) -> ChatClient {
        ChatClient::new(
            base.to_string(),
            keys.iter().map(|k| k.to_string()).collect(),
            local,
            "test-model",
        )
    }

    async fn run(
        c: &ChatClient,
        effort: Effort,
    ) -> (Result<Completion, ProviderError>, Vec<String>) {
        let mut text = Vec::new();
        let out = c
            .chat(
                "sys",
                &[Msg::User {
                    content: "hi".into(),
                }],
                &[],
                effort,
                &mut |t: &str| text.push(t.to_string()),
            )
            .await;
        (out, text)
    }

    /// Content deltas, tool_call deltas split across chunks (accumulated by
    /// index) and usage all arrive in one parse.
    #[tokio::test]
    async fn sse_parses_content_tool_calls_and_usage() {
        let script = sse(&[
            json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"Hel"},"finish_reason":null}]}),
            // second chunk splits the arguments and adds a second call by index
            json!({"choices":[{"index":0,"delta":{"content":"lo!"},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"write_file","arguments":"{\"path\":"}}]},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],
                   "usage":{"prompt_tokens":9000,"completion_tokens":5,"total_tokens":9005}}),
        ]);
        let mock = spawn_mock(Arc::new(move |_: &crate::test_support::Record| {
            (200, "text/event-stream".into(), script.clone())
        }));
        let (out, text) = run(&client(&mock.base_url, &["k"], false), Effort::Medium).await;
        let out = out.expect("stream parses");
        assert_eq!(out.content, "Hello!");
        assert_eq!(text, vec!["Hel", "lo!"]);
        assert_eq!(
            out.tool_calls,
            vec![ToolCall {
                id: "call_1".into(),
                name: "write_file".into(),
                arguments: "{\"path\":\"a.txt\"}".into(),
            }]
        );
        assert_eq!(
            out.usage.map(|u| u.total_tokens),
            Some(9005),
            "usage chunk captured"
        );
    }

    /// Provider omits tool-call ids: the parser synthesizes distinct non-empty ids.
    #[tokio::test]
    async fn sse_synthesizes_missing_tool_call_ids() {
        let script = sse(&[
            json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[
                {"index":0,"type":"function","function":{"name":"write_file","arguments":"{\"path\":\"a\"}"}},
                {"index":1,"id":"","type":"function","function":{"name":"write_file","arguments":"{\"path\":\"b\"}"}}
            ]},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
        ]);
        let mock = spawn_mock(Arc::new(move |_: &crate::test_support::Record| {
            (200, "text/event-stream".into(), script.clone())
        }));
        let (out, _) = run(&client(&mock.base_url, &["k"], false), Effort::Medium).await;
        let calls = out.expect("stream parses").tool_calls;
        assert_eq!(calls.len(), 2);
        assert!(!calls[0].id.is_empty(), "missing id synthesized");
        assert!(!calls[1].id.is_empty(), "blank id synthesized");
        assert_ne!(calls[0].id, calls[1].id, "ids must be distinct");
    }

    /// keyFallbackFetch: 401 rotates to the next key (second key succeeds);
    /// a non-auth error stops rotation immediately.
    #[tokio::test]
    async fn rotates_keys_on_401_only() {
        let sse_ok = text_turn("done");
        let mock = spawn_mock(Arc::new(move |r: &crate::test_support::Record| {
            if r.auth.as_deref() == Some("Bearer k1") {
                (
                    401,
                    "application/json".into(),
                    r#"{"error":{"message":"bad key"}}"#.into(),
                )
            } else {
                (200, "text/event-stream".into(), sse_ok.clone())
            }
        }));
        let (out, _) = run(
            &client(&mock.base_url, &["k1", "k2"], false),
            Effort::Medium,
        )
        .await;
        assert_eq!(out.expect("second key works").content, "done");
        {
            let reqs = mock.requests.lock().unwrap();
            assert_eq!(reqs.len(), 2, "rotated exactly once");
            assert_eq!(reqs[0].auth.as_deref(), Some("Bearer k1"));
            assert_eq!(reqs[1].auth.as_deref(), Some("Bearer k2"));
        }

        // 400 is not an auth status: no rotation, one request, the body message.
        let mock2 = spawn_mock(Arc::new(|_: &crate::test_support::Record| {
            (
                400,
                "application/json".into(),
                r#"{"error":{"message":"bad request"}}"#.into(),
            )
        }));
        let (out, _) = run(
            &client(&mock2.base_url, &["k1", "k2"], false),
            Effort::Medium,
        )
        .await;
        assert_eq!(
            out.expect_err("400 fails").to_string(),
            "bad request",
            "provider error.message surfaces"
        );
        assert_eq!(
            mock2.requests.lock().unwrap().len(),
            1,
            "no rotation on 400"
        );
    }

    /// All keys rejected: the AUTH_HINT for the status, not the raw body.
    #[tokio::test]
    async fn exhausted_auth_keys_yield_auth_hint() {
        let mock = spawn_mock(Arc::new(|_: &crate::test_support::Record| {
            (
                401,
                "application/json".into(),
                r#"{"error":{"message":"raw provider text"}}"#.into(),
            )
        }));
        let (out, _) = run(
            &client(&mock.base_url, &["k1", "k2"], false),
            Effort::Medium,
        )
        .await;
        let err = out.expect_err("always 401").to_string();
        assert!(err.contains("API key rejected (401)"), "{err}");
        assert!(!err.contains("raw provider text"), "{err}");
        assert_eq!(
            mock.requests.lock().unwrap().len(),
            2,
            "every key was tried"
        );
    }

    /// effort -> reasoning_effort body field: medium omits it, max sends xhigh.
    #[tokio::test]
    async fn effort_maps_to_reasoning_effort() {
        let sse_ok = text_turn("x");
        let mock = spawn_mock(Arc::new(move |_: &crate::test_support::Record| {
            (200, "text/event-stream".into(), sse_ok.clone())
        }));
        let c = client(&mock.base_url, &["k"], false);
        for (effort, want) in [
            (Effort::Medium, None),
            (Effort::Max, Some("xhigh")),
            (Effort::High, Some("high")),
            (Effort::Xhigh, Some("xhigh")),
            (Effort::Low, Some("low")),
        ] {
            run(&c, effort).await.0.expect("200");
            let body: Value =
                serde_json::from_str(&mock.requests.lock().unwrap().last().unwrap().body).unwrap();
            let got = body
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .map(String::from);
            assert_eq!(got.as_deref(), want, "{effort:?}");
        }
        assert!(mock.requests.lock().unwrap().iter().all(|r| {
            let b: Value = serde_json::from_str(&r.body).unwrap();
            b["stream"] == json!(true)
        }));
    }

    /// Local providers never send Authorization; remote providers send key 1.
    #[tokio::test]
    async fn local_provider_sends_no_authorization() {
        let sse_ok = text_turn("x");
        let mock = spawn_mock(Arc::new(move |_: &crate::test_support::Record| {
            (200, "text/event-stream".into(), sse_ok.clone())
        }));
        run(&client(&mock.base_url, &["secret"], true), Effort::Medium)
            .await
            .0
            .expect("200");
        assert_eq!(
            mock.requests.lock().unwrap()[0].auth,
            None,
            "local provider must not authenticate"
        );
        run(&client(&mock.base_url, &["secret"], false), Effort::Medium)
            .await
            .0
            .expect("200");
        assert_eq!(
            mock.requests.lock().unwrap()[1].auth.as_deref(),
            Some("Bearer secret")
        );
    }

    /// Some providers report a failure inside a 200 stream, and connections
    /// drop: neither is a finished reply.
    #[tokio::test]
    async fn broken_streams_are_errors() {
        let part =
            r#"data: {"choices":[{"index":0,"delta":{"content":"half"},"finish_reason":null}]}"#;
        for (tail, want) in [
            (
                r#"data: {"error":{"message":"Provider overloaded","code":502}}"#,
                "Provider overloaded",
            ),
            ("", "cut off"),
        ] {
            let body = format!("{part}\n\n{tail}\n\n");
            let mock = spawn_mock(Arc::new(move |_: &crate::test_support::Record| {
                (200, "text/event-stream".into(), body.clone())
            }));
            let (out, text) = run(&client(&mock.base_url, &["k"], false), Effort::Medium).await;
            let err = out.expect_err(want).to_string();
            assert!(err.contains(want), "{err}");
            assert_eq!(text.concat(), "half");
        }
    }

    /// A character split across two network packets arrives whole.
    #[tokio::test]
    async fn split_characters_survive() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.read(&mut [0u8; 65536]);
            let body = text_turn("mañana 中文");
            let cut = body.find('ñ').unwrap() + 1; // inside the character
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            s.write_all(head.as_bytes()).unwrap();
            s.write_all(&body.as_bytes()[..cut]).unwrap();
            s.flush().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(150));
            s.write_all(&body.as_bytes()[cut..]).unwrap();
        });
        let (out, _) = run(&client(&url, &["k"], false), Effort::Medium).await;
        assert_eq!(out.unwrap().content, "mañana 中文");
    }
}
