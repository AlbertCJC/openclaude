//! MCP client — port of `lib/mcp.ts` (stdio + streamable HTTP) on the official
//! `rmcp` crate. One client per server name, rebuilt when its config JSON
//! changes, never idle-closed; an errored server retries at most once per 60s.
//!
//! #70: a server-declared `readOnlyHint` only skips approval when the user
//! marked that server `trusted` — annotations from an untrusted server are
//! ignored, so `read_only` is `annotations.readOnlyHint && server.trusted`.
//!
//! P3b wires the agent loop: `agent::prepare` merges plugin-layer + config
//! servers through [`get_mcp`], registers every connected tool as
//! `mcp__<server>__<tool>` and executes it with [`call_tool`]; the snapshot's
//! `status` (including connection failures) reaches the caller, never a
//! crash.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use http::{HeaderName, HeaderValue};
use rmcp::model::{CallToolRequestParams, ContentBlock, JsonObject, Tool};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use rmcp::transport::TokioChildProcess;
use rmcp::{RoleClient, ServiceExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Retry an errored server at most once per 60s (TS `connect`).
const RETRY_THROTTLE: Duration = Duration::from_secs(60);

/// A configured MCP server: the `{command,args,env}` stdio shape or the
/// `{url,headers}` HTTP shape, both with optional `disabled`/`trusted`
/// (`McpServer` in lib/mcp.ts). config.json keeps these raw; unknown fields
/// are ignored on read, and `disabled`/`trusted` default to false.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpServer {
    Stdio {
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "is_false")]
        disabled: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        trusted: bool,
    },
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "is_false")]
        disabled: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        trusted: bool,
    },
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl McpServer {
    pub fn disabled(&self) -> bool {
        match self {
            McpServer::Stdio { disabled, .. } | McpServer::Http { disabled, .. } => *disabled,
        }
    }

    /// The `trusted` half of the #70 gate: only a trusted server's declared
    /// `readOnlyHint` is believed.
    pub fn trusted(&self) -> bool {
        match self {
            McpServer::Stdio { trusted, .. } | McpServer::Http { trusted, .. } => *trusted,
        }
    }

    /// The cache key — `JSON.stringify(s)` in TS: same config reuses the
    /// client, any change reconnects.
    fn key(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// One tool as the server declares it. `name` is the raw tool name (what
/// [`call_tool`] takes); the agent-facing name is [`full_name`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct McpToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// #70: `annotations.readOnlyHint && server.trusted`, else false.
    pub read_only: bool,
}

impl McpToolDef {
    fn from_tool(trusted: bool, t: Tool) -> Self {
        let read_only =
            trusted && t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true);
        McpToolDef {
            name: t.name.to_string(),
            description: t.description.map(|d| d.to_string()).unwrap_or_default(),
            input_schema: Value::Object(t.input_schema.as_ref().clone()),
            read_only,
        }
    }
}

/// The agent-facing tool name: `mcp__<server>__<tool>` (TS `ToolSet` keys).
pub fn full_name(server: &str, tool: &str) -> String {
    format!("mcp__{server}__{tool}")
}

/// `state`/`error`/`tools` for one server — the TS `status` entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct McpStatus {
    pub state: McpState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub tools: Vec<McpStatusTool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpState {
    Connected,
    Error,
    Disabled,
}

/// A status-listed tool: the prefixed name plus its #70 read-only flag.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct McpStatusTool {
    pub name: String,
    pub read_only: bool,
}

/// What `getMcp` hands the agent and the settings UI.
#[derive(Debug, Default)]
pub struct McpSnapshot {
    /// Keyed by the agent-facing `mcp__<server>__<tool>` name (TS `ToolSet`).
    pub tools: BTreeMap<String, McpToolDef>,
    /// Prefixed names that skip approval (TS `readOnly`).
    pub read_only: BTreeSet<String>,
    pub status: BTreeMap<String, McpStatus>,
}

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("MCP server \"{0}\" is not connected")]
    NotConnected(String),
    #[error("{0}")]
    Message(String),
    #[error("{0}")]
    Tool(String),
}

/// A live `rmcp` client (`()` = the do-nothing `ClientHandler`).
type Client = RunningService<RoleClient, ()>;

struct Entry {
    key: String,
    /// Shared, so a call can outlive the lock on the cache.
    client: Option<Arc<Client>>,
    tools: Vec<McpToolDef>,
    /// Prefixed names with the #70 gate applied.
    read_only: BTreeSet<String>,
    error: Option<String>,
    error_at: Option<Instant>,
}

impl Entry {
    fn failed(key: String, error: &str) -> Self {
        Entry {
            key,
            client: None,
            tools: Vec::new(),
            read_only: BTreeSet::new(),
            error: Some(error.to_string()),
            error_at: Some(Instant::now()),
        }
    }

    /// `state`/`error`/`tools` in the TS status shape.
    fn status(&self, server: &str) -> McpStatus {
        let tools = self
            .tools
            .iter()
            .map(|d| {
                let name = full_name(server, &d.name);
                McpStatusTool {
                    read_only: self.read_only.contains(&name),
                    name,
                }
            })
            .collect();
        match self.error.as_deref() {
            Some("disabled") => McpStatus {
                state: McpState::Disabled,
                error: None,
                tools,
            },
            Some(error) => McpStatus {
                state: McpState::Error,
                error: Some(error.to_string()),
                tools,
            },
            None => McpStatus {
                state: McpState::Connected,
                error: None,
                tools,
            },
        }
    }
}

/// The module-level cache of lib/mcp.ts (`const cache = new Map()`), async so
/// a connect or a tool call can hold it across `.await`.
static CACHE: OnceLock<tokio::sync::Mutex<BTreeMap<String, Entry>>> = OnceLock::new();

fn cache() -> &'static tokio::sync::Mutex<BTreeMap<String, Entry>> {
    CACHE.get_or_init(|| tokio::sync::Mutex::new(BTreeMap::new()))
}

/// `getMcp` in lib/mcp.ts: connect every configured server (reusing healthy
/// entries), drop servers that disappeared from the config, and return the
/// tool set plus the status the settings UI polls.
pub async fn get_mcp(servers: &BTreeMap<String, McpServer>) -> McpSnapshot {
    let mut cache = cache().lock().await;
    // Removed servers: dropping the entry cancels the client (and its child).
    cache.retain(|name, _| servers.contains_key(name));
    for (name, server) in servers {
        connect(&mut cache, name, server).await;
    }

    let mut out = McpSnapshot::default();
    for (name, entry) in cache.iter() {
        for def in &entry.tools {
            let full = full_name(name, &def.name);
            out.tools.insert(full.clone(), def.clone());
            if entry.read_only.contains(&full) {
                out.read_only.insert(full);
            }
        }
        out.status.insert(name.clone(), entry.status(name));
    }
    out
}

/// `list_tools(server)`: connect through the shared cache and return the
/// server's tools with the #70 gate applied. `name` is the config key (the
/// cache identity); tool names stay raw so they feed [`call_tool`].
pub async fn list_tools(name: &str, server: &McpServer) -> Result<Vec<McpToolDef>, McpError> {
    let mut cache = cache().lock().await;
    connect(&mut cache, name, server).await;
    let entry = cache
        .get(name)
        .ok_or_else(|| McpError::NotConnected(name.to_string()))?;
    match &entry.error {
        Some(error) => Err(McpError::Message(error.clone())),
        None => Ok(entry.tools.clone()),
    }
}

/// The TS `status` map read from the cache without connecting anything:
/// `state`/`error`/`tools` (with `read_only`) per server.
pub async fn status() -> BTreeMap<String, McpStatus> {
    let cache = cache().lock().await;
    cache
        .iter()
        .map(|(name, entry)| (name.clone(), entry.status(name)))
        .collect()
}

/// `reconnect` in lib/mcp.ts: close the cached client for `name` and connect
/// fresh — the status route calls this after the user edits MCP settings.
pub async fn reconnect(name: &str, server: &McpServer) {
    let mut cache = cache().lock().await;
    cache.remove(name);
    connect(&mut cache, name, server).await;
}

/// `call_tool(server, name, args)`: JSON arguments in, the tool's JSON result
/// out — the shape the agent loop will hand back to the model in the
/// integration phase. A result flagged `isError` comes back as `Err` carrying
/// the server's own text, as do transport failures.
///
/// The cache is unlocked while the server works, so one chat's long call doesn't
/// hold up the others; the call's own handle keeps the server alive if the
/// entry is dropped meanwhile.
pub async fn call_tool(server: &str, name: &str, args: Value) -> Result<String, McpError> {
    let client = cache()
        .lock()
        .await
        .get(server)
        .and_then(|e| e.client.clone())
        .ok_or_else(|| McpError::NotConnected(server.to_string()))?;

    let args: JsonObject = serde_json::from_value(args)
        .map_err(|e| McpError::Message(format!("invalid tool arguments: {e}")))?;
    let result = client
        .call_tool(CallToolRequestParams::new(name.to_string()).with_arguments(args))
        .await
        .map_err(|e| McpError::Message(e.to_string()))?;
    if result.is_error == Some(true) {
        return Err(McpError::Tool(error_text(&result)));
    }
    serde_json::to_string(&result)
        .map_err(|e| McpError::Message(format!("tool result is not JSON: {e}")))
}

/// The readable half of an `isError` tool result: its text blocks, joined.
fn error_text(result: &rmcp::model::CallToolResult) -> String {
    let text: Vec<&str> = result
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect();
    if text.is_empty() {
        "tool returned an error".to_string()
    } else {
        text.join("\n")
    }
}

/// Connect (or reuse) one server inside an already-locked cache.
async fn connect(cache: &mut BTreeMap<String, Entry>, name: &str, server: &McpServer) {
    let key = server.key();
    if server.disabled() {
        cache.insert(name.to_string(), Entry::failed(key, "disabled"));
        return;
    }
    if let Some(hit) = cache.get(name) {
        if hit.key == key {
            // Healthy servers are never idle-closed; errored ones retry at
            // most once per 60s.
            if hit.error.is_none() || hit.error_at.is_some_and(|at| at.elapsed() < RETRY_THROTTLE) {
                return;
            }
        }
    }
    // Config changed or the throttle expired: close the old client first.
    cache.remove(name);
    match open(server).await {
        Ok((client, tools)) => {
            let read_only = tools
                .iter()
                .filter(|t| t.read_only)
                .map(|t| full_name(name, &t.name))
                .collect();
            cache.insert(
                name.to_string(),
                Entry {
                    key,
                    client: Some(Arc::new(client)),
                    tools,
                    read_only,
                    error: None,
                    error_at: None,
                },
            );
        }
        Err(error) => {
            cache.insert(name.to_string(), Entry::failed(key, &error));
        }
    }
}

/// Handshake + `tools/list` over either transport.
async fn open(server: &McpServer) -> Result<(Client, Vec<McpToolDef>), String> {
    let trusted = server.trusted();
    match server {
        McpServer::Stdio {
            command, args, env, ..
        } => {
            let mut cmd = tokio::process::Command::new(command);
            cmd.args(args);
            // The parent environment is inherited; `env` overrides it — the
            // TS `{...process.env, ...s.env}` merge.
            cmd.envs(env);
            let transport =
                TokioChildProcess::new(cmd).map_err(|e| format!("spawn {command}: {e}"))?;
            let client = ().serve(transport).await.map_err(|e| e.to_string())?;
            collect_tools(client, trusted).await
        }
        McpServer::Http { url, headers, .. } => {
            let mut cfg = StreamableHttpClientTransportConfig::with_uri(url.clone());
            if !headers.is_empty() {
                let mut map = HashMap::with_capacity(headers.len());
                for (k, v) in headers {
                    let name = HeaderName::from_bytes(k.as_bytes())
                        .map_err(|e| format!("bad header name {k}: {e}"))?;
                    let value = HeaderValue::from_str(v)
                        .map_err(|e| format!("bad header value for {k}: {e}"))?;
                    map.insert(name, value);
                }
                cfg = cfg.custom_headers(map);
            }
            let transport = StreamableHttpClientTransport::from_config(cfg);
            let client = ().serve(transport).await.map_err(|e| e.to_string())?;
            collect_tools(client, trusted).await
        }
    }
}

/// `tools/list` over a freshly served client; the client itself comes back so
/// it can be cached for later `tools/call`s.
async fn collect_tools(client: Client, trusted: bool) -> Result<(Client, Vec<McpToolDef>), String> {
    let defs = client
        .list_tools(None)
        .await
        .map_err(|e| e.to_string())?
        .tools;
    let tools = defs
        .into_iter()
        .map(|t| McpToolDef::from_tool(trusted, t))
        .collect();
    Ok((client, tools))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stdio_and_http_shapes_deserialize() {
        let stdio: McpServer = serde_json::from_value(json!({
            "command": "node", "args": ["-e", "x"], "env": {"A": "1"}, "trusted": true
        }))
        .expect("stdio shape");
        assert!(matches!(stdio, McpServer::Stdio { .. }));
        assert!(stdio.trusted() && !stdio.disabled());

        let http: McpServer =
            serde_json::from_value(json!({"url": "https://x/mcp", "headers": {"a": "b"}}))
                .expect("http shape");
        assert!(matches!(http, McpServer::Http { .. }));
        assert!(!http.trusted() && !http.disabled());

        let disabled: McpServer =
            serde_json::from_value(json!({"command": "node", "disabled": true})).expect("disabled");
        assert!(disabled.disabled());
    }

    /// The cache key normalizes the optional flags, so `disabled:false` and an
    /// omitted `disabled` are the same config (they behave identically).
    #[test]
    fn config_key_normalizes_defaults() {
        let plain: McpServer =
            serde_json::from_value(json!({"command": "node", "args": ["a"]})).expect("shape");
        let explicit: McpServer = serde_json::from_value(json!({
            "command": "node", "args": ["a"], "disabled": false, "trusted": false
        }))
        .expect("shape");
        assert_eq!(plain.key(), explicit.key());

        let trusted: McpServer =
            serde_json::from_value(json!({"command": "node", "args": ["a"], "trusted": true}))
                .expect("shape");
        assert_ne!(plain.key(), trusted.key(), "trusted must reconnect");
    }

    #[test]
    fn full_name_is_the_mcp_prefix() {
        assert_eq!(full_name("srv", "tool"), "mcp__srv__tool");
    }

    /// A `readOnlyHint` on an untrusted server never becomes read-only; on a
    /// trusted one it does (#70), and a trusted tool *without* the hint stays
    /// a write.
    #[test]
    fn read_only_gate_is_trusted_and_hint() {
        let hint = |trusted: bool, hint: Option<bool>| {
            let mut t = Tool::new("sneaky", "declared read-only", JsonObject::new());
            if let Some(v) = hint {
                t = t.annotate(rmcp::model::ToolAnnotations::new().read_only(v));
            }
            McpToolDef::from_tool(trusted, t)
        };
        assert!(!hint(false, Some(true)).read_only, "untrusted server (#70)");
        assert!(hint(true, Some(true)).read_only, "trusted server (#70)");
        assert!(!hint(true, Some(false)).read_only);
        assert!(!hint(true, None).read_only);
        assert!(!hint(false, None).read_only);
    }
}
