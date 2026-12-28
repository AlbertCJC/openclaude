//! Settings form rules — pure, head-tested (no egui, no engine): the TS
//! `ConfigPatch` validation, `PROTECTED` classification for the native
//! confirm, `mask()` display, the confirm diff, and the small per-field
//! checks the forms run before anything is written to `config.json`.

use oc_core::config::{self, Config, Effort, Mode, Provider, SearchProvider};
use oc_core::jail;
use oc_core::mcp::McpServer;
use serde_json::{Map, Value};

/// Fields that let the agent run commands or send keys elsewhere: only the
/// native confirm may change them (keep in sync with lib/config.ts).
pub const PROTECTED: [&str; 7] = [
    "hooks",
    "allowBash",
    "denyRules",
    "askRules",
    "trustedWorkspaces",
    "mcpServers",
    "custom",
];

fn bad(key: &str, msg: &str) -> String {
    format!("Invalid config: {key}: {msg}")
}

/// A model's window and which setting it comes from.
pub fn window_source(c: &Config, model: &str, reported: Option<u64>) -> (u64, &'static str) {
    let own = c.context_windows.as_ref().and_then(|m| m.get(model));
    let source = if own.is_some() {
        "override"
    } else if c.context_window.is_some() {
        "global default"
    } else if reported.is_some() {
        "reported by provider"
    } else {
        "built-in default"
    };
    (config::window_for(c, model, reported), source)
}

// ------------------------------------------------------------------ mask

/// TS `mask`: first 4 + last 4 chars for anything long enough, dots
/// otherwise. The whole secret is never shown.
pub fn mask(k: &str) -> String {
    let chars: Vec<char> = k.chars().collect();
    if chars.len() > 8 {
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}\u{2026}{tail}")
    } else {
        "\u{2022}\u{2022}\u{2022}\u{2022}".to_string()
    }
}

// ------------------------------------------------------------------ pairs

/// One MCP environment variable or header. The value is the stored one, drawn
/// as dots unless `show`.
#[derive(Clone, Default)]
pub struct Pair {
    pub name: String,
    pub value: String,
    pub show: bool,
}

pub fn pairs(m: Option<&Map<String, Value>>) -> Vec<Pair> {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let rows = m.into_iter().flatten().map(|(k, v)| Pair {
        name: k.clone(),
        value: text(v),
        show: false,
    });
    rows.collect()
}

/// Back to the object the config stores. Rows left empty are dropped.
pub fn pairs_object(rows: &[Pair], what: &str) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for p in rows {
        let name = p.name.trim();
        if name.is_empty() {
            if p.value.is_empty() {
                continue;
            }
            return Err(format!("{what}: a value has no name."));
        }
        if out.insert(name.into(), p.value.clone().into()).is_some() {
            return Err(format!("{what}: {name} is listed twice."));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ diff

/// An MCP server with its variables and headers masked, for display. Compare
/// first: two secrets can look the same masked.
fn masked(v: &Value) -> Value {
    let mut v = v.clone();
    for key in ["env", "headers"] {
        let Some(pairs) = v.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        for secret in pairs.values_mut() {
            *secret = mask(secret.as_str().unwrap_or_default()).into();
        }
    }
    v
}

/// Only the entries that differ, so a long harmless value can't push the
/// real change out of view (port of the retired Tauri shell's `diff_lines`).
pub fn diff_lines(a: &Value, b: &Value) -> Vec<String> {
    let j = |x: &Value| x.to_string();
    if a.is_array() || b.is_array() {
        let (e, a2, b2) = (vec![], a.as_array(), b.as_array());
        let av: Vec<String> = a2.unwrap_or(&e).iter().map(j).collect();
        let bv: Vec<String> = b2.unwrap_or(&e).iter().map(j).collect();
        return bv
            .iter()
            .filter(|x| !av.contains(x))
            .map(|x| format!("+ {x}"))
            .chain(
                av.iter()
                    .filter(|x| !bv.contains(x))
                    .map(|x| format!("- {x}")),
            )
            .collect();
    }
    let (e, n) = (serde_json::Map::new(), Value::Null);
    let (am, bm) = (a.as_object().unwrap_or(&e), b.as_object().unwrap_or(&e));
    bm.iter()
        .filter(|(k, v)| j(am.get(*k).unwrap_or(&n)) != j(v))
        .map(|(k, v)| format!("+ {k}: {}", j(&masked(v))))
        .chain(
            am.keys()
                .filter(|k| !bm.contains_key(*k))
                .map(|k| format!("- {k}")),
        )
        .collect()
}

// ------------------------------------------------------------- patch

fn as_string(key: &str, v: &Value) -> Result<String, String> {
    v.as_str()
        .map(str::to_string)
        .ok_or_else(|| bad(key, "must be a string"))
}

fn as_bool(key: &str, v: &Value) -> Result<bool, String> {
    v.as_bool().ok_or_else(|| bad(key, "must be a boolean"))
}

fn as_string_list(key: &str, v: &Value) -> Result<Vec<String>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| bad(key, "must be an array of strings"))?;
    arr.iter()
        .map(|x| {
            x.as_str()
                .map(str::to_string)
                .ok_or_else(|| bad(key, "must be an array of strings"))
        })
        .collect()
}

/// `contextWindow` / `contextWindows` values: integers, at least 1000.
fn as_tokens(key: &str, v: &Value) -> Result<u64, String> {
    let n = v
        .as_u64()
        .ok_or_else(|| bad(key, "must be an integer of at least 1000 tokens"))?;
    if n < 1000 {
        return Err(bad(key, "must be an integer of at least 1000 tokens"));
    }
    Ok(n)
}

fn as_mode(key: &str, v: &Value) -> Result<Mode, String> {
    match v.as_str() {
        Some("ask") => Ok(Mode::Ask),
        Some("auto") => Ok(Mode::Auto),
        Some("plan") => Ok(Mode::Plan),
        Some("bypass") => Ok(Mode::Bypass),
        _ => Err(bad(key, "must be one of ask, auto, plan, bypass")),
    }
}

fn as_effort(key: &str, v: &Value) -> Result<Effort, String> {
    match v.as_str() {
        Some("low") => Ok(Effort::Low),
        Some("medium") => Ok(Effort::Medium),
        Some("high") => Ok(Effort::High),
        Some("xhigh") => Ok(Effort::Xhigh),
        Some("max") => Ok(Effort::Max),
        _ => Err(bad(key, "must be one of low, medium, high, xhigh, max")),
    }
}

fn as_search(key: &str, v: &Value) -> Result<SearchProvider, String> {
    match v.as_str() {
        Some("auto") => Ok(SearchProvider::Auto),
        Some("brave") => Ok(SearchProvider::Brave),
        Some("tavily") => Ok(SearchProvider::Tavily),
        Some("duckduckgo") => Ok(SearchProvider::Duckduckgo),
        _ => Err(bad(key, "must be one of auto, brave, tavily, duckduckgo")),
    }
}

/// `ProviderSchema` in lib/config.ts: id regex, http(s) base URL, the rest
/// plain strings.
fn as_providers(key: &str, v: &Value) -> Result<Vec<Provider>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| bad(key, "must be an array of providers"))?;
    arr.iter()
        .enumerate()
        .map(|(i, p)| {
            let o = p
                .as_object()
                .ok_or_else(|| bad(key, "every entry must be a provider object"))?;
            let at = |f: &str| format!("{key}[{i}].{f}");
            let id = o
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| bad(&at("id"), "must be a string"))?;
            if !id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(bad(&at("id"), "must match ^[a-z0-9_]+$"));
            }
            let base_url = o
                .get("baseURL")
                .and_then(Value::as_str)
                .ok_or_else(|| bad(&at("baseURL"), "must be a string"))?;
            if !is_http(base_url) {
                return Err(bad(&at("baseURL"), "must start with http:// or https://"));
            }
            let text = |f: &str| -> Result<String, String> {
                o.get(f)
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| bad(&at(f), "must be a string"))
            };
            let keys_url = match o.get("keysUrl") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_str()
                        .ok_or_else(|| bad(&at("keysUrl"), "must be a string"))?
                        .to_string(),
                ),
            };
            let local = match o.get("local") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_bool()
                        .ok_or_else(|| bad(&at("local"), "must be a boolean"))?,
                ),
            };
            Ok(Provider {
                id: id.to_string(),
                name: text("name")?,
                base_url: base_url.to_string(),
                key_name: text("keyName")?,
                keys_url,
                example: text("example")?,
                local,
            })
        })
        .collect()
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// `McpSchema`: the stdio `{command,args,env}` shape or the http
/// `{url,headers}` shape, with `disabled`/`trusted`.
fn as_mcp_servers(key: &str, v: &Value) -> Result<Map<String, Value>, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| bad(key, "must be an object of servers"))?;
    for (name, s) in obj {
        let parsed: McpServer = serde_json::from_value(s.clone()).map_err(|_| {
            bad(
                key,
                &format!("\"{name}\" must be {{command,args,env}} or {{url,headers}}"),
            )
        })?;
        match parsed {
            McpServer::Stdio { command, .. } if command.is_empty() => {
                return Err(bad(key, &format!("\"{name}\" needs a non-empty command")));
            }
            McpServer::Http { url, .. } if !is_http(&url) => {
                return Err(bad(key, &format!("\"{name}\" URL must be http(s)")));
            }
            _ => {}
        }
    }
    Ok(obj.clone())
}

fn as_key_rows(key: &str, v: &Value) -> Result<indexmap::IndexMap<String, Vec<String>>, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| bad(key, "must be an object of key lists"))?;
    let mut out = indexmap::IndexMap::new();
    for (p, ks) in obj {
        out.insert(p.clone(), as_string_list(key, ks)?);
    }
    Ok(out)
}

fn as_hook_sets(v: &Value) -> Result<indexmap::IndexMap<String, Vec<Value>>, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| bad("hooks", "must be an object of hook arrays"))?;
    let mut out = indexmap::IndexMap::new();
    for (ev, list) in obj {
        let arr = list
            .as_array()
            .ok_or_else(|| bad("hooks", &format!("\"{ev}\" must be an array")))?;
        out.insert(ev.clone(), arr.clone());
    }
    Ok(out)
}

/// TS `ConfigPatch`: every known field strictly typed, unknown fields
/// ignored (never stored), `config.json` written only when this returns Ok.
pub fn apply_patch(old: &Config, patch: &Map<String, Value>) -> Result<Config, String> {
    let mut c = old.clone();
    for (k, v) in patch {
        match k.as_str() {
            "keys" => c.keys = as_key_rows(k, v)?,
            "custom" => c.custom = as_providers(k, v)?,
            "model" => c.model = as_string(k, v)?,
            "workspace" => c.workspace = as_string(k, v)?,
            "mode" => c.mode = as_mode(k, v)?,
            "effort" => c.effort = as_effort(k, v)?,
            "mcpServers" => c.mcp_servers = as_mcp_servers(k, v)?,
            "hooks" => c.hooks = as_hook_sets(v)?,
            "trustedWorkspaces" => c.trusted_workspaces = as_string_list(k, v)?,
            "allowBash" => c.allow_bash = as_string_list(k, v)?,
            "denyRules" => c.deny_rules = Some(as_string_list(k, v)?),
            "askRules" => c.ask_rules = Some(as_string_list(k, v)?),
            "search" => c.search = as_search(k, v)?,
            // `null` clears an optional field (the panels' Clear buttons).
            "contextWindow" => {
                c.context_window = if v.is_null() {
                    None
                } else {
                    Some(as_tokens(k, v)?)
                }
            }
            "contextWindows" => {
                c.context_windows = if v.is_null() {
                    None
                } else {
                    let obj = v
                        .as_object()
                        .ok_or_else(|| bad(k, "must be an object of token counts"))?;
                    let mut map = indexmap::IndexMap::new();
                    for (m, n) in obj {
                        map.insert(m.clone(), as_tokens(k, n)?);
                    }
                    Some(map)
                };
            }
            "embeddingModel" => {
                c.embedding_model = if v.is_null() {
                    None
                } else {
                    Some(as_string(k, v)?)
                }
            }
            "memory" => c.memory = Some(as_bool(k, v)?),
            // Unknown fields are ignored, never stored (a stale Settings form
            // must not resurrect a field the engine dropped).
            _ => {}
        }
    }
    if c.workspace != old.workspace
        && (c.workspace.is_empty() || jail::unsafe_workspace(&c.workspace))
    {
        return Err("Pick a project folder, not your home folder or a drive root.".into());
    }
    Ok(c)
}

/// The PROTECTED subset of a patch that actually changes something
/// (TS `changed` in app/api/config/route.ts).
pub fn protected_changed(old: &Config, patch: &Map<String, Value>) -> Vec<&'static str> {
    let cur = serde_json::to_value(old).unwrap_or(Value::Null);
    PROTECTED
        .iter()
        .copied()
        .filter(|k| patch.get(*k).is_some_and(|v| Some(v) != cur.get(*k)))
        .collect()
}

// ------------------------------------------------------------- form fields

/// TS `addCustom`: trim, lowercase, non `[a-z0-9_]` becomes `_`.
pub fn normalize_provider_id(raw: &str) -> String {
    raw.trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The custom-provider row's one error, or the provider to append.
pub fn custom_provider(
    id_raw: &str,
    base_url: &str,
    existing: &[Provider],
) -> Result<Provider, String> {
    let id = normalize_provider_id(id_raw);
    let url = base_url.trim();
    if id.is_empty() || !is_http(url) {
        return Err("Enter an ID and an http(s) base URL.".into());
    }
    if existing.iter().any(|p| p.id == id) {
        return Err("That ID is already used.".into());
    }
    Ok(Provider {
        id: id.clone(),
        name: id.clone(),
        base_url: url.trim_end_matches('/').to_string(),
        key_name: format!("{}_API_KEY", id.to_uppercase()),
        keys_url: None,
        example: format!("{id}/<model-id>"),
        local: None,
    })
}

/// `model` must be `<provider-id>/<model-id>` (TS `resolveModel` input).
pub fn valid_model(spec: &str) -> bool {
    match spec.split_once('/') {
        Some((p, m)) => !p.is_empty() && !m.is_empty(),
        None => false,
    }
}

/// The schedule form's cron check: same parser the scheduler fires on.
pub fn validate_cron(cron: &str) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    oc_core::schedule::cron_matches(cron, now).map(|_| ())
}

/// `SEARCH_PROVIDERS` in lib/config.ts: their key rows live in `Config.keys`
/// under the same ids, so the Providers tab lists them too.
pub fn search_provider_catalog() -> Vec<Provider> {
    [
        (
            "brave",
            "Brave Search (web_search)",
            "https://api.search.brave.com/res/v1",
            "BRAVE_API_KEY",
            "https://api-dashboard.search.brave.com/app/keys",
        ),
        (
            "tavily",
            "Tavily (web_search)",
            "https://api.tavily.com",
            "TAVILY_API_KEY",
            "https://app.tavily.com/home",
        ),
    ]
    .into_iter()
    .map(|(id, name, url, key_name, keys_url)| Provider {
        id: id.into(),
        name: name.into(),
        base_url: url.into(),
        key_name: key_name.into(),
        keys_url: Some(keys_url.into()),
        example: "web_search".into(),
        local: None,
    })
    .collect()
}

/// Merge an MCP import into the config's servers: new names only (TS
/// `GET /api/config?import=claude`).
pub fn merge_mcp_import(old: &Map<String, Value>, found: Map<String, Value>) -> Map<String, Value> {
    let mut out = old.clone();
    for (k, v) in found {
        if !out.contains_key(&k) {
            out.insert(k, v);
        }
    }
    out
}

/// `~/.claude.json` + `./.mcp.json` → `{name: server}` (the TS import
/// route). Missing or malformed files simply contribute nothing.
pub fn import_claude_mcp(workspace: &str) -> Map<String, Value> {
    let mut found = Map::new();
    let mut read = |path: std::path::PathBuf| {
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        if let Some(ms) = v.get("mcpServers").and_then(Value::as_object) {
            for (k, s) in ms {
                found.insert(k.clone(), s.clone());
            }
        }
    };
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    read(home.join(".claude.json"));
    if !workspace.is_empty() {
        read(std::path::Path::new(workspace).join(".mcp.json"));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_core::config::Config;
    use serde_json::json;

    fn patch(p: Value) -> Map<String, Value> {
        p.as_object().cloned().expect("object patch")
    }

    #[test]
    fn window_source_follows_the_sizing_order() {
        let mut c = Config::default();
        assert_eq!(window_source(&c, "p/x", None), (32_000, "built-in default"));
        assert_eq!(
            window_source(&c, "p/x", Some(64_000)),
            (64_000, "reported by provider")
        );
        c.context_window = Some(9_000);
        assert_eq!(
            window_source(&c, "p/x", Some(64_000)),
            (9_000, "global default")
        );
        c.context_windows = Some([("p/x".to_string(), 5_000)].into_iter().collect());
        assert_eq!(window_source(&c, "p/x", Some(64_000)), (5_000, "override"));
    }

    #[test]
    fn mask_never_shows_the_whole_key() {
        assert_eq!(mask("short"), "\u{2022}\u{2022}\u{2022}\u{2022}");
        let long = "sk-or-v1-abcdef123456";
        let shown = mask(long);
        assert_eq!(shown, "sk-o\u{2026}3456");
        assert!(!shown.contains(long), "the whole key must never render");
        assert!(!shown.contains("abcdef"), "{shown}");
        // 8 chars or fewer: dots only.
        assert_eq!(mask("12345678"), "\u{2022}\u{2022}\u{2022}\u{2022}");
        assert_eq!(mask("123456789"), "1234\u{2026}6789");
    }

    #[test]
    fn pairs_keep_the_saved_format() {
        let saved = json!({"TOKEN": "abcdefghijkl", "DEBUG": "1"});
        let mut rows = pairs(saved.as_object());
        assert!(rows.iter().all(|r| !r.show), "hidden until asked");
        assert_eq!(json!(pairs_object(&rows, "Env").unwrap()), saved);
        rows.push(Pair::default()); // an untouched new row
        assert_eq!(json!(pairs_object(&rows, "Env").unwrap()), saved);
        rows[2].value = "x".into();
        assert!(pairs_object(&rows, "Env").is_err(), "a value needs a name");
        rows[2].name = "DEBUG".into();
        assert!(pairs_object(&rows, "Env").is_err(), "names are unique");
        assert!(pairs(None).is_empty());
    }

    #[test]
    fn apply_patch_accepts_a_full_valid_patch() {
        let old = Config::default();
        let p = patch(json!({
            "model": "groq/llama-3.3-70b-versatile",
            "mode": "auto",
            "effort": "high",
            "search": "tavily",
            "allowBash": ["npm test"],
            "denyRules": ["Write(secrets/**)"],
            "askRules": ["Bash(git push *)"],
            "trustedWorkspaces": ["C:\\proj"],
            "contextWindow": 200_000,
            "contextWindows": {"groq/llama-3.3-70b-versatile": 65_536},
            "embeddingModel": "open_router/embed",
            "memory": false,
            "keys": {"groq": ["gsk_a", ""]},
            "custom": [{"id": "my_prov", "name": "my_prov", "baseURL": "https://api.x/v1",
                        "keyName": "MY_PROV_API_KEY", "example": "my_prov/m"}],
            "mcpServers": {"srv": {"command": "node", "args": ["x.js"]}},
            "hooks": {"PreToolUse": [{"command": "echo hi"}]}
        }));
        let c = apply_patch(&old, &p).expect("valid");
        assert_eq!(c.mode, Mode::Auto);
        assert_eq!(c.effort, Effort::High);
        assert_eq!(c.search, SearchProvider::Tavily);
        assert_eq!(c.allow_bash, vec!["npm test"]);
        assert_eq!(
            c.deny_rules.as_deref(),
            Some(&["Write(secrets/**)".to_string()][..])
        );
        assert_eq!(c.context_window, Some(200_000));
        assert_eq!(
            c.context_windows.as_ref().unwrap()["groq/llama-3.3-70b-versatile"],
            65_536
        );
        assert_eq!(c.embedding_model.as_deref(), Some("open_router/embed"));
        assert_eq!(c.memory, Some(false));
        assert_eq!(c.keys["groq"], vec!["gsk_a", ""]);
        assert_eq!(c.custom[0].id, "my_prov");
        assert!(c.mcp_servers.contains_key("srv"));
        assert_eq!(c.hooks["PreToolUse"].len(), 1);
        // The rest of the config survives untouched.
        assert_eq!(c.workspace, old.workspace);
    }

    #[test]
    fn apply_patch_rejects_bad_types_and_ranges() {
        let old = Config::default();
        let err = |p: Value| apply_patch(&old, &patch(p)).unwrap_err();
        assert!(err(json!({"mode": "yolo"})).contains("ask, auto, plan"));
        assert!(err(json!({"effort": "turbo"})).contains("low, medium"));
        assert!(err(json!({"search": "google"})).contains("duckduckgo"));
        assert!(err(json!({"contextWindow": 500})).contains("at least 1000"));
        assert!(err(json!({"contextWindow": "200000"})).contains("integer"));
        assert!(err(json!({"contextWindows": {"a/x": 500}})).contains("at least 1000"));
        assert!(err(json!({"allowBash": "npm"})).contains("array of strings"));
        assert!(err(json!({"allowBash": [1]})).contains("array of strings"));
        assert!(err(json!({"keys": {"groq": "nope"}})).contains("array of strings"));
        assert!(err(json!({"memory": "yes"})).contains("boolean"));
        assert!(err(json!({"model": 7})).contains("string"));
        assert!(err(json!({"hooks": {"PreToolUse": "x"}})).contains("must be an array"));
        assert!(err(json!({"hooks": []})).contains("hook arrays"));
        assert!(err(json!({"mcpServers": {"s": {"nope": 1}}})).contains("command,args,env"));
        assert!(err(json!({"mcpServers": {"s": {"command": ""}}})).contains("non-empty command"));
        assert!(
            err(json!({"mcpServers": {"s": {"url": "ftp://x"}}})).contains("http(s)"),
            "MCP URL must be http(s)"
        );
        assert!(
            err(
                json!({"custom": [{"id": "Bad ID", "name": "x", "baseURL": "https://a",
                                    "keyName": "K", "example": "e"}]})
            )
            .contains("[a-z0-9_]"),
            "provider id regex"
        );
        assert!(
            err(
                json!({"custom": [{"id": "ok", "name": "x", "baseURL": "ftp://a",
                                    "keyName": "K", "example": "e"}]})
            )
            .contains("http"),
            "provider baseURL"
        );
        // Nothing was written: the old config is still whole.
        assert_eq!(old, Config::default());
    }

    #[test]
    fn apply_patch_ignores_unknown_fields() {
        let old = Config::default();
        let c = apply_patch(
            &old,
            &patch(json!({"catalog": [1], "someFutureField": 1, "model": "groq/x"})),
        )
        .expect("valid");
        assert_eq!(c.model, "groq/x");
        assert!(!serde_json::to_value(&c)
            .unwrap()
            .get("someFutureField")
            .is_some());
    }

    #[test]
    fn apply_patch_refuses_an_unsafe_workspace() {
        let old = Config {
            workspace: "C:\\proj".into(),
            ..Config::default()
        };
        let e = apply_patch(&old, &patch(json!({"workspace": ""}))).unwrap_err();
        assert!(e.contains("project folder"), "{e}");
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        if !home.is_empty() {
            let e = apply_patch(&old, &patch(json!({"workspace": home}))).unwrap_err();
            assert!(e.contains("home folder"), "{e}");
        }
        // The same value again is not a change: no error, no write.
        let c = apply_patch(&old, &patch(json!({"workspace": "C:\\proj"}))).expect("same");
        assert_eq!(c.workspace, "C:\\proj");
    }

    #[test]
    fn apply_patch_clears_optional_fields() {
        let old = Config {
            context_window: Some(200_000),
            embedding_model: Some("a/b".into()),
            context_windows: Some(indexmap::IndexMap::from([("a/b".to_string(), 1000u64)])),
            ..Config::default()
        };
        let c = apply_patch(
            &old,
            &patch(json!({"contextWindow": null, "embeddingModel": null, "contextWindows": null})),
        )
        .expect("clear");
        assert!(c.context_window.is_none());
        assert!(c.embedding_model.is_none());
        assert!(c.context_windows.is_none());
    }

    /// PROTECTED = the 7 config fields a native confirm must gate (#24) —
    /// every field of the TS `PROTECTED` list, one assert each (check-config).
    #[test]
    fn protected_classification() {
        let old = Config::default();
        let changed = protected_changed(&old, &patch(json!({"model": "groq/x", "mode": "auto"})));
        assert!(changed.is_empty(), "{changed:?}");
        let changed = protected_changed(
            &old,
            &patch(json!({"allowBash": ["npm"], "model": "groq/x"})),
        );
        assert_eq!(changed, vec!["allowBash"]);
        // Each PROTECTED field alone is a change that must confirm.
        let cases: Vec<Value> = vec![
            json!({"hooks": {"PreToolUse": []}}),
            json!({"allowBash": ["npm"]}),
            json!({"denyRules": ["Bash(rm *)"]}),
            json!({"askRules": ["Read(secrets/**)"]}),
            json!({"trustedWorkspaces": ["C:/proj"]}),
            json!({"mcpServers": {"s": {"command": "node"}}}),
            json!({"custom": [{"id": "p", "name": "p", "baseURL": "https://x",
                               "keyName": "K", "example": "e"}]}),
        ];
        let names = [
            "hooks",
            "allowBash",
            "denyRules",
            "askRules",
            "trustedWorkspaces",
            "mcpServers",
            "custom",
        ];
        for (p, want) in cases.into_iter().zip(names) {
            let changed = protected_changed(&old, &patch(p.clone()));
            assert_eq!(changed, vec![want], "for {p}");
        }
        let changed = protected_changed(
            &old,
            &patch(json!({
                "mcpServers": {"s": {"command": "node"}},
                "custom": [{"id": "p", "name": "p", "baseURL": "https://x",
                            "keyName": "K", "example": "e"}]
            })),
        );
        assert_eq!(changed, vec!["mcpServers", "custom"]);
        // A patch that re-saves a PROTECTED field unchanged is not a change.
        let same = serde_json::to_value(&old).unwrap();
        let changed = protected_changed(&old, &patch(json!({"custom": same["custom"]})));
        assert!(changed.is_empty(), "{changed:?}");
        // denyRules absent (None) + a new value = a change.
        let changed = protected_changed(&old, &patch(json!({"denyRules": ["Bash"]})));
        assert_eq!(changed, vec!["denyRules"]);
    }

    #[test]
    fn diff_lines_shows_only_changed_entries() {
        assert_eq!(
            diff_lines(&json!(["git status"]), &json!(["git status", "ls"])),
            vec!["+ \"ls\""]
        );
        assert_eq!(
            diff_lines(&json!({"a": 1, "b": 2}), &json!({"a": 1, "c": 3})),
            vec!["+ c: 3", "- b"]
        );
        assert_eq!(
            diff_lines(&Value::Null, &json!({"x": true})),
            vec!["+ x: true"]
        );
    }

    #[test]
    fn custom_provider_form_rules() {
        let none: Vec<Provider> = Vec::new();
        let p = custom_provider("  My Prov ", "https://api.example.com/v1/", &none).expect("ok");
        assert_eq!(p.id, "my_prov");
        assert_eq!(p.base_url, "https://api.example.com/v1");
        assert_eq!(p.key_name, "MY_PROV_API_KEY");
        assert_eq!(p.example, "my_prov/<model-id>");
        assert!(custom_provider("", "https://x", &none).is_err());
        assert!(custom_provider("x", "example.com", &none).is_err());
        let e = custom_provider("my_prov", "https://x", std::slice::from_ref(&p)).unwrap_err();
        assert!(e.contains("already used"), "{e}");
    }

    #[test]
    fn model_and_cron_validation() {
        assert!(valid_model("groq/llama-3.3-70b-versatile"));
        assert!(valid_model("a/b"));
        assert!(!valid_model("groq/"));
        assert!(!valid_model("/x"));
        assert!(!valid_model("groq"));
        assert!(validate_cron("30 9 * * 1-5").is_ok());
        assert!(validate_cron("* * *").is_err());
        assert!(validate_cron("bad cron").is_err());
    }

    #[test]
    fn mcp_import_merges_new_names_only() {
        let old = patch(json!({"srv": {"command": "old"}}));
        let found = patch(json!({"srv": {"command": "new"}, "fresh": {"url": "https://x/mcp"}}));
        let out = merge_mcp_import(&old, found);
        assert_eq!(out["srv"]["command"], "old", "existing servers are kept");
        assert_eq!(out["fresh"]["url"], "https://x/mcp");
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn search_catalog_ids_match_the_config_keys() {
        let cat = search_provider_catalog();
        assert_eq!(cat.len(), oc_core::config::SEARCH_PROVIDERS.len());
        for (p, id) in cat.iter().zip(oc_core::config::SEARCH_PROVIDERS) {
            assert_eq!(p.id, id);
        }
    }

    /// The confirm names every variable and header, but not their secrets.
    #[test]
    fn confirm_masks_mcp_secrets() {
        let server = |token: &str| {
            serde_json::json!({ "git": { "command": "npx", "env": { "TOKEN": token },
                "headers": { "Authorization": "Bearer abcdefghijkl" } } })
        };
        let lines = diff_lines(&server("sk-old-secret-1111"), &server("sk-new-secret-2222"));
        assert_eq!(lines.len(), 1, "a changed secret still shows as a change");
        assert!(lines[0].contains("npx") && lines[0].contains("sk-n\u{2026}2222"));
        assert!(!lines[0].contains("new-secret") && !lines[0].contains("abcdefgh"));
    }
}
