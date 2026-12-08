//! Test-only helpers: the env lock that serializes tests mutating
//! `OPENCLAUDE_DATA`, and a hand-rolled mock OpenAI-compatible SSE server on a
//! raw `TcpListener` — the Rust counterpart of check-context/check-chat's
//! local `http.createServer` (kept dependency-free: tokio's runtime is not
//! needed to answer one scripted request at a time).

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Serializes tests that mutate process-global state (OPENCLAUDE_DATA) so the
/// ported config/jail scripts never race each other.
pub(crate) fn env_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// True when `node` is on PATH — the ported hook assertions run their
/// commands through it (the TS scripts did the same).
pub(crate) fn have_node() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        std::process::Command::new("node")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

/// One request the mock received (body parsed by the test as needed).
pub struct Record {
    pub body: String,
    pub auth: Option<String>,
}

/// status, content-type, body
type Responder = Arc<dyn Fn(&Record) -> (u16, String, String) + Send + Sync>;

pub struct MockServer {
    /// `{base}/chat/completions` is what ChatClient posts to.
    pub base_url: String,
    pub requests: Arc<Mutex<Vec<Record>>>,
}

/// Serve scripted responses on 127.0.0.1 until the process exits (tests never
/// bother shutting it down; each connection is answered and closed).
pub fn spawn_mock(responder: Responder) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let port = listener.local_addr().expect("local addr").port();
    let requests: Arc<Mutex<Vec<Record>>> = Arc::new(Mutex::new(Vec::new()));
    let requests2 = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let Ok((body, auth)) = read_request(&mut stream) else {
                continue;
            };
            let record = Record { body, auth };
            let (status, content_type, response_body) = responder(&record);
            requests2.lock().unwrap().push(record);
            let head = format!(
                "HTTP/1.1 {status} Mock\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response_body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(response_body.as_bytes());
            let _ = stream.shutdown(Shutdown::Write);
        }
    });
    MockServer {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        requests,
    }
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<(String, Option<String>)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_length = headers
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body =
        String::from_utf8_lossy(&buf[header_end..(header_end + content_length).min(buf.len())])
            .into_owned();
    let auth = headers.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("authorization")
            .then(|| v.trim().to_string())
    });
    Ok((body, auth))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The `sse()` helper from check-context/check-chat: chunks wrapped in the
/// standard chat.completion.chunk envelope, then `[DONE]`.
pub fn sse(chunks: &[serde_json::Value]) -> String {
    let mut out = String::new();
    for c in chunks {
        let mut obj = serde_json::json!({
            "id": "1", "object": "chat.completion.chunk", "created": 0, "model": "x"
        });
        if let (Some(target), Some(src)) = (obj.as_object_mut(), c.as_object()) {
            for (k, v) in src {
                target.insert(k.clone(), v.clone());
            }
        }
        out.push_str(&format!("data: {obj}\n\n"));
    }
    out.push_str("data: [DONE]\n\n");
    out
}

/// A text-only turn (content delta, then finish_reason stop).
pub fn text_turn(text: &str) -> String {
    sse(&[
        serde_json::json!({"choices":[{"index":0,"delta":{"role":"assistant","content":text},"finish_reason":null}]}),
        serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
    ])
}

/// A tool-call turn: (id, name, input) tuples in one assistant message.
pub fn tool_turn(calls: &[(&str, &str, serde_json::Value)]) -> String {
    let tool_calls: Vec<serde_json::Value> = calls
        .iter()
        .enumerate()
        .map(|(i, (id, name, input))| {
            serde_json::json!({
                "index": i,
                "id": id,
                "type": "function",
                "function": {
                    "name": name,
                    "arguments": serde_json::to_string(input).expect("json")
                }
            })
        })
        .collect();
    sse(&[
        serde_json::json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":tool_calls},"finish_reason":null}]}),
        serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
    ])
}
