//! `config.json` parity with `lib/config.ts` — load/save, defaults, and the
//! `enc2:` (scrypt + AES-256-GCM) key format so keys written by the Node engine
//! decrypt here and vice versa (#72).
//!
//! Known gaps vs the TS side (see docs/rust-desktop-plan.md):
//! - `enc:` (OC_KEY/DPAPI) values are kept unchanged and unreadable — Rust has no
//!   OC_KEY in P0, same as TS running without crypto.
//! - TS reads `OPENCLAUDE_DATA` once at module load; we read it per call so tests
//!   can point at a temp dir. Same value in production.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

// IndexMap (not serde_json::Map) so `keys: Record<string, string[]>` keeps TS
// insertion order AND supports index/eq/debug like a normal map.
use indexmap::IndexMap;

const ENC: &str = "enc:";
const ENC2: &str = "enc2:";

/// A provider entry (`Config.custom`), mirroring `Provider` in lib/config.ts.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    pub id: String,
    pub name: String,
    /// The web version's name for it. `parse` accepts `baseUrl` too, which this
    /// app wrote up to 0.4.2.
    #[serde(rename = "baseURL")]
    pub base_url: String,
    pub key_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys_url: Option<String>,
    pub example: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<bool>,
}

/// `marketplaces` entry: `{ source: string }` plus any future fields preserved.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Marketplace {
    pub source: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Ask,
    Auto,
    Plan,
    Bypass,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    #[default]
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SearchProvider {
    #[default]
    Auto,
    Brave,
    Tavily,
    Duckduckgo,
}

impl SearchProvider {
    /// The config string form (`auto`, `brave`, `tavily`, `duckduckgo`).
    pub fn as_str(self) -> &'static str {
        match self {
            SearchProvider::Auto => "auto",
            SearchProvider::Brave => "brave",
            SearchProvider::Tavily => "tavily",
            SearchProvider::Duckduckgo => "duckduckgo",
        }
    }
}

/// `SEARCH_PROVIDERS` in lib/config.ts — only the ids matter on this side
/// (keys live in `Config.keys` under the same id; DuckDuckGo needs none).
pub const SEARCH_PROVIDERS: [&str; 2] = ["brave", "tavily"];

fn provider(
    id: &str,
    name: &str,
    base_url: &str,
    key_name: &str,
    keys_url: Option<&str>,
    example: &str,
    local: bool,
) -> Provider {
    Provider {
        id: id.into(),
        name: name.into(),
        base_url: base_url.into(),
        key_name: key_name.into(),
        keys_url: keys_url.map(Into::into),
        example: example.into(),
        local: if local { Some(true) } else { None },
    }
}

/// `PROVIDERS` in lib/config.ts — the built-in catalog, before `Config.custom`.
pub fn builtin_providers() -> Vec<Provider> {
    vec![
        provider(
            "open_router",
            "OpenRouter",
            "https://openrouter.ai/api/v1",
            "OPENROUTER_API_KEY",
            Some("https://openrouter.ai/keys"),
            "open_router/openrouter/free",
            false,
        ),
        provider(
            "groq",
            "Groq",
            "https://api.groq.com/openai/v1",
            "GROQ_API_KEY",
            Some("https://console.groq.com/keys"),
            "groq/llama-3.3-70b-versatile",
            false,
        ),
        provider(
            "gemini",
            "Google AI Studio (Gemini)",
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "GEMINI_API_KEY",
            Some("https://aistudio.google.com/apikey"),
            "gemini/gemini-2.5-flash",
            false,
        ),
        provider(
            "nvidia_nim",
            "NVIDIA NIM",
            "https://integrate.api.nvidia.com/v1",
            "NVIDIA_NIM_API_KEY",
            Some("https://build.nvidia.com/settings/api-keys"),
            "nvidia_nim/meta/llama-3.3-70b-instruct",
            false,
        ),
        provider(
            "cerebras",
            "Cerebras",
            "https://api.cerebras.ai/v1",
            "CEREBRAS_API_KEY",
            Some("https://cloud.cerebras.ai"),
            "cerebras/llama-3.3-70b",
            false,
        ),
        provider(
            "mistral",
            "Mistral",
            "https://api.mistral.ai/v1",
            "MISTRAL_API_KEY",
            Some("https://console.mistral.ai/api-keys"),
            "mistral/mistral-small-latest",
            false,
        ),
        provider(
            "deepseek",
            "DeepSeek",
            "https://api.deepseek.com/v1",
            "DEEPSEEK_API_KEY",
            Some("https://platform.deepseek.com/api_keys"),
            "deepseek/deepseek-chat",
            false,
        ),
        provider(
            "together",
            "Together AI",
            "https://api.together.xyz/v1",
            "TOGETHER_API_KEY",
            Some("https://api.together.ai/settings/api-keys"),
            "together/meta-llama/Llama-3.3-70B-Instruct-Turbo-Free",
            false,
        ),
        provider(
            "openai_api",
            "OpenAI API",
            "https://api.openai.com/v1",
            "OPENAI_API_KEY",
            Some("https://platform.openai.com/api-keys"),
            "openai_api/gpt-4o-mini",
            false,
        ),
        provider(
            "ollama",
            "Ollama (local)",
            "http://localhost:11434/v1",
            "OLLAMA_API_KEY",
            None,
            "ollama/qwen2.5",
            true,
        ),
        provider(
            "lmstudio",
            "LM Studio (local)",
            "http://localhost:1234/v1",
            "LMSTUDIO_API_KEY",
            None,
            "lmstudio/local-model",
            true,
        ),
    ]
}

/// `allProviders` in lib/config.ts: the catalog plus the user's custom providers.
pub fn all_providers(c: &Config) -> Vec<Provider> {
    let mut out = builtin_providers();
    out.extend(c.custom.iter().cloned());
    out
}

/// `resolveModel` in lib/config.ts: `"<provider-id>/<model-id>"` -> the provider,
/// the model id and that provider's non-empty keys (key 1 first).
pub fn resolve_model(c: &Config, spec: &str) -> Result<(Provider, String, Vec<String>), String> {
    let (pid, mid) = spec.split_once('/').ok_or_else(|| unknown_provider(spec))?;
    let p = all_providers(c)
        .into_iter()
        .find(|x| x.id == pid)
        .ok_or_else(|| unknown_provider(spec))?;
    let keys = c
        .keys
        .get(&p.id)
        .map(|ks| ks.iter().filter(|k| !k.is_empty()).cloned().collect())
        .unwrap_or_default();
    Ok((p, mid.to_string(), keys))
}

fn unknown_provider(spec: &str) -> String {
    format!("Unknown provider in model \"{spec}\". Use <provider-id>/<model-id>.")
}

/// #48: what a model accepts (max input tokens) — the provider's reported
/// `context_length`, then a table for models that don't report one, then a
/// conservative floor so unknown models compact early instead of overflowing.
pub const FALLBACK_WINDOW: u64 = 32000;

const KNOWN_WINDOWS: [(&str, u64); 11] = [
    ("gpt-4o", 128_000),
    ("gpt-4.1", 1_047_576),
    ("gpt-4-turbo", 128_000),
    ("gpt-5", 400_000),
    ("o3", 200_000),
    ("o4-mini", 200_000),
    ("claude", 200_000),
    ("gemini-2.5", 1_048_576),
    ("llama-3.3", 128_000),
    ("deepseek", 65_536),
    ("qwen2.5", 32_768),
];

/// Match on the last id segment so "open_router/meta/llama-3.3-70b" and dated
/// snapshots like "gpt-4o-2024-11-20" still hit the table; longest key wins.
fn known_window(model: &str) -> Option<u64> {
    let id = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    let mut best: Option<(&str, u64)> = None;
    for (k, v) in KNOWN_WINDOWS {
        let hit = id == k || id.starts_with(&format!("{k}-"));
        if hit && best.is_none_or(|(bk, _)| k.len() > bk.len()) {
            best = Some((k, v));
        }
    }
    best.map(|(_, v)| v)
}

pub fn resolve_window(reported: Option<u64>, model: &str) -> u64 {
    reported
        .or_else(|| known_window(model))
        .unwrap_or(FALLBACK_WINDOW)
}

/// Tokens a model accepts (#48): per-model override, then the global default,
/// then what the provider reported, then the built-in table, then 32k
/// (`windowFor` in lib/config.ts).
pub fn window_for(c: &Config, model: &str, reported: Option<u64>) -> u64 {
    c.context_windows
        .as_ref()
        .and_then(|m| m.get(model))
        .copied()
        .or(c.context_window)
        .unwrap_or_else(|| resolve_window(reported, model))
}

/// `window_for` with what the provider reported for this model when its list
/// was last fetched: what chats are sized by.
pub fn effective_window(c: &Config, model: &str) -> u64 {
    window_for(c, model, reported_window(model))
}

/// `model-windows.json`: `{"<provider>/<model>": tokens}`, shared with the
/// web version. Cached, because the window is shown on every frame.
type Reported = BTreeMap<String, u64>;
static REPORTED: Mutex<Option<(PathBuf, Reported)>> = Mutex::new(None);

fn with_reported<T>(f: impl FnOnce(&Path, &mut Reported) -> T) -> T {
    let file = data_dir().join("model-windows.json");
    let mut cache = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
    if cache.as_ref().is_none_or(|(p, _)| *p != file) {
        *cache = Some((file.clone(), read_reported(&file)));
    }
    let (_, map) = cache.as_mut().expect("filled above");
    f(&file, map)
}

fn read_reported(file: &Path) -> Reported {
    std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn reported_window(model: &str) -> Option<u64> {
    with_reported(|_, map| map.get(model).copied())
}

/// Remember the sizes a model list reported, next to those already known.
/// Implausibly small ones are placeholders, not sizes.
pub fn save_reported_windows(found: &Reported) -> std::io::Result<()> {
    with_reported(|file, map| {
        // The web version saves here too.
        let before = read_reported(file);
        *map = before.clone();
        map.extend(
            found
                .iter()
                .filter(|(_, n)| **n >= 1000)
                .map(|(k, n)| (k.clone(), *n)),
        );
        if *map == before {
            return Ok(());
        }
        std::fs::create_dir_all(data_dir())?;
        write_atomic(file, &serde_json::to_vec_pretty(map)?)
    })
}

/// Mirror of the TS `Config` type, field for field. Unknown top-level fields
/// (the TS code spreads raw JSON) survive a load/save round-trip via `extra`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(default)]
    pub keys: IndexMap<String, Vec<String>>,
    #[serde(default)]
    pub custom: Vec<Provider>,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub effort: Effort,
    /// Opaque on this side: the MCP server shapes live in lib/mcp.ts and are
    /// validated there. Kept as raw JSON so load can never reject a config the
    /// TS engine accepts.
    #[serde(default)]
    pub mcp_servers: Map<String, Value>,
    #[serde(default)]
    pub hooks: IndexMap<String, Vec<Value>>,
    #[serde(default)]
    pub trusted_workspaces: Vec<String>,
    #[serde(default)]
    pub allow_bash: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_rules: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_rules: Option<Vec<String>>,
    #[serde(default)]
    pub search: SearchProvider,
    /// `"name@marketplace" -> install dir` (Installed in lib/plugins.ts), opaque.
    #[serde(default)]
    pub plugins: Map<String, Value>,
    #[serde(default = "default_marketplaces")]
    pub marketplaces: IndexMap<String, Marketplace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_windows: Option<IndexMap<String, u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<bool>,
    /// Desktop only: look for a newer version once a day (on unless `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_updates: Option<bool>,
    /// Desktop only: every tool card open and in full (Ctrl+O).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_tool_details: Option<bool>,
    /// Desktop only: `light` or `dark`; otherwise the system's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Unknown fields from the TS side, preserved on save (the TS code spreads raw JSON).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_model() -> String {
    "open_router/openrouter/free".to_string()
}

fn default_marketplaces() -> IndexMap<String, Marketplace> {
    let mut m = IndexMap::new();
    m.insert(
        "anthropic-agent-skills".into(),
        Marketplace {
            source: "anthropics/skills".into(),
            extra: Map::new(),
        },
    );
    m.insert(
        "claude-plugins-official".into(),
        Marketplace {
            source: "anthropics/claude-plugins-official".into(),
            extra: Map::new(),
        },
    );
    m
}

/// Same values as `DEFAULTS` in lib/config.ts.
impl Default for Config {
    fn default() -> Self {
        Config {
            keys: IndexMap::new(),
            custom: Vec::new(),
            model: default_model(),
            workspace: String::new(),
            mode: Mode::Ask,
            effort: Effort::Medium,
            mcp_servers: Map::new(),
            hooks: IndexMap::new(),
            trusted_workspaces: Vec::new(),
            allow_bash: Vec::new(),
            deny_rules: None,
            ask_rules: None,
            search: SearchProvider::Auto,
            plugins: Map::new(),
            marketplaces: default_marketplaces(),
            context_window: None,
            context_windows: None,
            embedding_model: None,
            memory: None,
            check_updates: None,
            show_tool_details: None,
            theme: None,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// `config.json` is damaged and there is no usable backup. Nothing was
    /// written: saving now would replace the user's keys with defaults.
    #[error("the settings file can't be read: {0}")]
    Unreadable(String),
}

/// User home (`%USERPROFILE%` on Windows, then `HOME`), matching Node `os.homedir()`.
pub fn home_dir() -> PathBuf {
    ["USERPROFILE", "HOME"]
        .iter()
        .find_map(|k| std::env::var_os(k).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Shared resolution: non-empty `OPENCLAUDE_DATA`, else `<home>/.openclaude`.
pub fn resolve_data_dir(explicit: Option<OsString>, home: Option<PathBuf>) -> PathBuf {
    explicit
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.unwrap_or_default().join(".openclaude"))
}

/// TS `resolveDataDir`: `process.env.OPENCLAUDE_DATA || path.join(os.homedir(), '.openclaude')`.
pub fn data_dir() -> PathBuf {
    resolve_data_dir(std::env::var_os("OPENCLAUDE_DATA"), Some(home_dir()))
}

/// Old Tauri 0.3.0 app data dir (`%APPDATA%\OpenClaude`).
pub fn legacy_data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"))
        .join("OpenClaude")
}

const LEGACY_DATA_ENTRIES: [&str; 11] = [
    "config.json",
    ".key",
    "key.bin",
    "chats",
    "memory.db",
    "memory.db-wal",
    "memory.db-shm",
    "schedules.json",
    "plugins",
    "marketplaces",
    "skills",
];

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else if meta.is_file() {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

/// Copy relevant legacy Tauri files into a fresh target dir. Never overwrites existing data.
pub fn migrate_legacy_data(target: &Path, legacy: &Path) -> std::io::Result<bool> {
    if target.exists() || !legacy.is_dir() {
        return Ok(false);
    }
    let entries: Vec<&str> = LEGACY_DATA_ENTRIES
        .iter()
        .copied()
        .filter(|name| legacy.join(name).exists())
        .collect();
    if entries.is_empty() {
        return Ok(false);
    }
    std::fs::create_dir_all(target)?;
    for name in entries {
        let dst = target.join(name);
        if !dst.exists() {
            copy_tree(&legacy.join(name), &dst)?;
        }
    }
    Ok(true)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let absolute = |p: &Path| {
        std::fs::canonicalize(p).unwrap_or_else(|_| {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::env::current_dir().unwrap_or_default().join(p)
            }
        })
    };
    let norm = |p: &Path| {
        let s = absolute(p).to_string_lossy().replace('/', "\\");
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s
        }
    };
    norm(a) == norm(b)
}

/// Startup hook: copy `%APPDATA%\OpenClaude` -> `~/.openclaude` once if the target is absent.
pub fn migrate_legacy_if_default() -> std::io::Result<bool> {
    let target = data_dir();
    let default = resolve_data_dir(None, Some(home_dir()));
    if !same_dir(&target, &default) || target.exists() {
        return Ok(false);
    }
    migrate_legacy_data(&target, &legacy_data_dir())
}

fn config_file() -> PathBuf {
    data_dir().join("config.json")
}

fn salt_file() -> PathBuf {
    data_dir().join(".key")
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)
    }
    #[cfg(not(unix))]
    {
        // Best-effort on Windows: ACLs, not mode bits, guard config.json there.
        std::fs::write(path, bytes)
    }
}

// ---- enc2: machine-bound key format -------------------------------------

/// scrypt(password, salt_hex_as_utf8, N=16384, r=8, p=1) -> 32 bytes.
/// `salt` is the hex STRING from data/.key, not its decoded bytes (Node parity).
pub fn derive_key(password: &str, salt_hex: &str) -> [u8; 32] {
    let params = scrypt::Params::new(14, 8, 1).expect("valid scrypt params");
    let mut out = [0u8; 32];
    scrypt::scrypt(password.as_bytes(), salt_hex.as_bytes(), &params, &mut out)
        .expect("32-byte scrypt output is in range");
    out
}

/// Node `os.arch()` names for the Rust target arches.
fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        "arm" => "arm",
        "riscv64" => "riscv64",
        "loongarch64" => "loong64",
        "powerpc64" => "ppc64",
        "s390x" => "s390x",
        // shortcut: exotic targets fall back to the Rust name; Node would report
        // its own mapping — upgrade when a supported target needs it.
        other => other,
    }
}

/// `{user}@{hostname}:{arch}` — the scrypt password. Injectable for tests.
pub fn machine_identity(user: &str, hostname: &str, arch: &str) -> String {
    format!("{user}@{hostname}:{arch}")
}

fn hostname() -> String {
    // Node os.hostname() on Windows is GetComputerName == %COMPUTERNAME%.
    #[cfg(windows)]
    {
        if let Some(h) = std::env::var_os("COMPUTERNAME") {
            return h.to_string_lossy().into_owned();
        }
    }
    hostname::get()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn machine_password() -> String {
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    machine_identity(&user, &hostname(), node_arch())
}

/// AES-256-GCM with layout `iv(12) || tag(16) || ciphertext`, base64 — same as
/// bin/openclaude.js's OC_KEY crypto. Key and iv are injectable for the
/// cross-language test vector.
pub fn enc2_with(key: &[u8; 32], iv: &[u8; 12], plaintext: &str) -> String {
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
    let ct = cipher
        .encrypt(&Nonce::from(*iv), plaintext.as_bytes())
        .expect("aes-256-gcm encrypt never fails");
    // aead::encrypt returns ciphertext || tag; the wire layout is iv || tag || ct.
    let (ct, tag) = ct.split_at(ct.len() - 16);
    let mut out = Vec::with_capacity(12 + 16 + ct.len());
    out.extend_from_slice(iv);
    out.extend_from_slice(tag);
    out.extend_from_slice(ct);
    B64.encode(out)
}

/// Inverse of [`enc2_with`]. Err on tamper / wrong key (TS keeps the value as-is).
pub fn dec2_with(key: &[u8; 32], b64: &str) -> Result<String, aes_gcm::Error> {
    let raw = B64.decode(b64).map_err(|_| aes_gcm::Error)?;
    if raw.len() < 12 + 16 {
        return Err(aes_gcm::Error);
    }
    let (iv, rest) = raw.split_at(12);
    let (tag, ct) = rest.split_at(16);
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
    let mut buf = ct.to_vec();
    buf.extend_from_slice(tag); // aead::decrypt expects ciphertext || tag
    let pt = cipher.decrypt(
        &Nonce::try_from(iv).expect("12-byte iv"),
        Payload {
            msg: &buf,
            aad: &[],
        },
    )?;
    String::from_utf8(pt).map_err(|_| aes_gcm::Error)
}

/// Per-install salt (random, in data/.key) + machine identity -> derived key,
/// cached per salt value (TS caches the same way).
fn derived_key() -> [u8; 32] {
    static CACHE: Mutex<Option<(String, [u8; 32])>> = Mutex::new(None);

    let salt = match std::fs::read_to_string(salt_file()) {
        Ok(s) => s,
        Err(_) => {
            let mut bytes = [0u8; 16];
            rand::rngs::OsRng.fill_bytes(&mut bytes);
            let salt: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let dir = data_dir();
            let _ = std::fs::create_dir_all(&dir);
            // Failure is non-fatal here: the next call regenerates. TS lets it throw;
            // we surface nothing because enc2 is obfuscation, not protection.
            let _ = write_private(&salt_file(), salt.as_bytes());
            salt
        }
    };
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_salt, key)) = guard.as_ref() {
        if *cached_salt == salt {
            return *key;
        }
    }
    let key = derive_key(&machine_password(), &salt);
    *guard = Some((salt, key));
    key
}

fn enc2(plaintext: &str) -> String {
    let mut iv = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    enc2_with(&derived_key(), &iv, plaintext)
}

/// TS `decrypt`: `enc:` is unreadable without OC_KEY (kept as-is), `enc2:`
/// failures keep the foreign value, plaintext passes through.
fn decrypt(k: &str) -> String {
    if k.starts_with(ENC) {
        return k.to_string(); // no OC_KEY in P0: unreadable but never dropped
    }
    if let Some(b64) = k.strip_prefix(ENC2) {
        return dec2_with(&derived_key(), b64).unwrap_or_else(|_| k.to_string());
    }
    k.to_string()
}

fn encrypt_key(k: &str) -> String {
    if k.starts_with(ENC) || k.starts_with(ENC2) {
        k.to_string()
    } else {
        format!("{ENC2}{}", enc2(k))
    }
}

/// Serializes this process's reads and writes of `config.json`: the GUI, the
/// engine and the scheduler all touch it.
static FILE_LOCK: Mutex<()> = Mutex::new(());

fn file_lock() -> std::sync::MutexGuard<'static, ()> {
    FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn backup_file() -> PathBuf {
    data_dir().join("config.json.bak")
}

/// TS `loadConfig`: decrypt on load; migrate plaintext keys on save; an `enc2:`
/// that fails to decrypt (foreign machine) is NOT stale, so that config is never
/// rewritten. Errors from a failed migration save propagate (TS rejects too).
/// A missing file yields DEFAULTS without touching disk; a damaged one is put
/// aside and replaced by the last good save, or is an error without one.
pub fn load() -> Result<Config, ConfigError> {
    load_noting().map(|(c, _)| c)
}

/// `load`, plus the damaged copy when the backup had to be restored, so the
/// app can say so once.
pub fn load_noting() -> Result<(Config, Option<PathBuf>), ConfigError> {
    let _guard = file_lock();
    load_locked()
}

/// Change one thing: apply `f` to what is on disk now, not to a copy that may
/// be older than another writer's save.
pub fn update(f: impl FnOnce(&mut Config)) -> Result<Config, ConfigError> {
    let _guard = file_lock();
    let (mut c, _) = load_locked()?;
    f(&mut c);
    save_locked(&c)?;
    Ok(c)
}

/// The user chose to start over after `Unreadable`: put the damaged file
/// aside so the next load yields defaults.
pub fn reset_damaged() -> Result<(), ConfigError> {
    let _guard = file_lock();
    // Fixed since the error was shown (say, in an editor): keep it as it is.
    if load_locked().is_ok() {
        return Ok(());
    }
    // Copy into the reserved name: rename would not replace it on Windows.
    let bytes = std::fs::read(config_file())?;
    write_private(&damaged_file()?, &bytes)?;
    std::fs::remove_file(config_file())?;
    Ok(())
}

/// A new file for the damaged copy. `create_new`: never over an earlier copy,
/// even one from the same millisecond.
fn damaged_file() -> Result<PathBuf, std::io::Error> {
    let mut at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    loop {
        let path = data_dir().join(format!("config.damaged-{at}.json"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => at += 1,
            Err(e) => return Err(e),
        }
    }
}

fn load_locked() -> Result<(Config, Option<PathBuf>), ConfigError> {
    let file = config_file();
    let bytes = match std::fs::read(&file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Config::default(), None)),
        Err(e) => return Err(ConfigError::Unreadable(e.to_string())),
    };
    let (c, stale, restored) = match parse(&bytes) {
        Ok((c, stale)) => (c, stale, None),
        // Valid JSON the user can fix: say what's wrong rather than swap in
        // the backup behind their back.
        Err(Bad::Rule(why)) => return Err(ConfigError::Unreadable(why)),
        Err(Bad::Damaged(why)) => {
            let good = std::fs::read(backup_file()).unwrap_or_default();
            let (c, stale) = parse(&good).map_err(|_| ConfigError::Unreadable(why))?;
            let damaged = damaged_file()?;
            write_private(&damaged, &bytes)?;
            write_atomic(&file, &good)?;
            (c, stale, Some(damaged))
        }
    };
    if stale {
        save_locked(&c)?;
    }
    Ok((c, restored))
}

/// Settings that decide what may run. One that can't be understood must not
/// be dropped: a typo in a deny rule would allow what it was meant to block.
const NEVER_DROP: [&str; 7] = [
    "hooks",
    "allowBash",
    "denyRules",
    "askRules",
    "trustedWorkspaces",
    "mcpServers",
    "custom",
];

/// Why settings can't be used.
enum Bad {
    /// Not JSON, or keys that can't be carried over.
    Damaged(String),
    /// Readable, but a `NEVER_DROP` setting has the wrong shape.
    Rule(String),
}

impl From<&str> for Bad {
    fn from(why: &str) -> Self {
        Bad::Damaged(why.to_string())
    }
}

/// File bytes to config, plus whether a plaintext key still needs migrating.
fn parse(bytes: &[u8]) -> Result<(Config, bool), Bad> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes); // Notepad's BOM
    let raw: Value = serde_json::from_slice(bytes).map_err(|e| Bad::Damaged(e.to_string()))?;
    let obj = raw.as_object().ok_or("not a JSON object")?;

    // { ...DEFAULTS, ...raw, keys: mapKeys(raw.keys, decrypt) }
    let defaults = serde_json::to_value(Config::default())
        .expect("default config serializes")
        .as_object()
        .cloned()
        .expect("default config is an object");
    let mut merged = defaults.clone();
    for (k, v) in obj {
        if k != "keys" {
            merged.insert(k.clone(), v.clone());
        }
    }
    for p in merged
        .get_mut("custom")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(p) = p.as_object_mut() {
            if let Some(url) = p.shift_remove("baseUrl") {
                p.entry("baseURL").or_insert(url);
            }
        }
    }
    // migrate: plaintext -> enc2: on save. No OC_KEY here, so an enc2: that fails
    // to decrypt is never stale (foreign machine config stays untouched).
    let mut stale = false;
    let mut keys: Map<String, Value> = Map::new();
    let raw_keys = match obj.get("keys") {
        None | Some(Value::Null) => Map::new(),
        Some(v) => v.as_object().cloned().ok_or("keys is not an object")?,
    };
    for (provider, ks) in &raw_keys {
        let mut decrypted = Vec::new();
        for v in ks.as_array().ok_or("a key list is not a list")? {
            let k = v.as_str().ok_or("a key is not text")?;
            stale |= !k.starts_with(ENC) && !k.starts_with(ENC2);
            decrypted.push(Value::String(decrypt(k)));
        }
        keys.insert(provider.clone(), Value::Array(decrypted));
    }
    merged.insert("keys".into(), Value::Object(keys));

    if let Ok(c) = serde_json::from_value(Value::Object(merged.clone())) {
        return Ok((c, stale));
    }
    // A known field holds something this version can't use (hand-edited, or
    // written by a newer one): only that field falls back to its default.
    for k in obj.keys().filter(|k| *k != "keys") {
        let mut probe = defaults.clone();
        probe.insert(k.clone(), merged[k].clone());
        if let Err(e) = serde_json::from_value::<Config>(Value::Object(probe)) {
            if NEVER_DROP.contains(&k.as_str()) {
                return Err(Bad::Rule(format!("\"{k}\" isn't valid ({e})")));
            }
            match defaults.get(k) {
                Some(d) => merged.insert(k.clone(), d.clone()),
                None => merged.shift_remove(k),
            };
        }
    }
    let c =
        serde_json::from_value(Value::Object(merged)).map_err(|e| Bad::Damaged(e.to_string()))?;
    Ok((c, stale))
}

/// TS `saveConfig`: keys already in `enc:`/`enc2:` form are kept verbatim,
/// plaintext migrates to `enc2:`; never double-prefixed. 0600 on unix.
pub fn save(c: &Config) -> Result<(), ConfigError> {
    let _guard = file_lock();
    save_locked(c)
}

/// The file's text for `c`, keys encrypted.
fn to_file(c: &Config) -> Result<String, ConfigError> {
    let mut out = c.clone();
    out.keys = c
        .keys
        .iter()
        .map(|(p, ks)| (p.clone(), ks.iter().map(|k| encrypt_key(k)).collect()))
        .collect();
    Ok(serde_json::to_string_pretty(&out)?)
}

fn save_locked(c: &Config) -> Result<(), ConfigError> {
    std::fs::create_dir_all(data_dir())?;
    let json = to_file(c)?;
    // The version being replaced becomes the backup, if it is a good one.
    if let Ok(old) = std::fs::read(config_file()) {
        match parse(&old) {
            // Never back up a key in plain text.
            Ok((old, true)) => write_atomic(&backup_file(), to_file(&old)?.as_bytes())?,
            Ok(_) => write_atomic(&backup_file(), &old)?,
            Err(_) => {}
        }
    }
    write_atomic(&config_file(), json.as_bytes())?;
    Ok(())
}

/// Access denied, or Windows' sharing (32) and lock (33) violations, which
/// have no `ErrorKind` of their own.
fn in_use(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::PermissionDenied
        || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)))
}

/// Write a private file so that a crash or a full disk leaves either the old
/// content or the new, never half of it.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    tmp.push(format!(".{}-{n}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    write_private(&tmp, bytes)?;
    // Windows refuses while another program (the web version, a virus scanner)
    // has the file open; that lasts milliseconds.
    let mut tries = 0;
    loop {
        match std::fs::rename(&tmp, path) {
            Err(e) if tries < 10 && in_use(&e) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
            Ok(()) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;
    use serde_json::json;
    use std::path::Path;

    /// Cross-language vector: computed with Node's crypto (scryptSync +
    /// aes-256-gcm, iv = 12 x 0x07). Both outputs must match byte for byte or
    /// keys written by one engine stop decrypting in the other.
    #[test]
    fn enc2_cross_language_vector() {
        let key = derive_key("alice@BOX-PC:x64", "00112233445566778899aabbccddeeff");
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "d4f6c394dcf37048620fac3125096a3e57728d811facda987e03561e1902bd1c"
        );
        let iv = [0x07u8; 12];
        let out = enc2_with(&key, &iv, "supersecret");
        assert_eq!(out, "BwcHBwcHBwcHBwcH2+P+CdLDPBe4dJDiydM7/06W5QrL+9upbZBX");
        assert_eq!(dec2_with(&key, &out).unwrap(), "supersecret");
        // Wrong key / tampered payload must fail, not garble.
        assert!(dec2_with(&[0u8; 32], &out).is_err());
    }

    #[test]
    fn defaults_match_ts_defaults() {
        let c = Config::default();
        assert_eq!(c.model, "open_router/openrouter/free");
        assert_eq!(c.mode, Mode::Ask);
        assert_eq!(c.effort, Effort::Medium);
        assert_eq!(c.search, SearchProvider::Auto);
        assert_eq!(c.workspace, "");
        assert!(c.keys.is_empty() && c.custom.is_empty());
        assert_eq!(c.marketplaces.len(), 2);
        assert_eq!(
            c.marketplaces["anthropic-agent-skills"].source,
            "anthropics/skills"
        );
        assert_eq!(
            c.marketplaces["claude-plugins-official"].source,
            "anthropics/claude-plugins-official"
        );
        assert!(c.deny_rules.is_none() && c.ask_rules.is_none());
    }

    /// Port of scripts/check-keys.ts (#72): plaintext migrates, no plaintext on
    /// disk, no double prefixes, roundtrip, foreign salt leaves disk untouched,
    /// restored salt decrypts again, enc: values kept as-is.
    #[test]
    fn check_keys_port() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let file = dir.path().join("config.json");
        let disk = || std::fs::read_to_string(&file).unwrap_or_default();

        let key = "sk-or-v1-plaintextkey123";
        std::fs::write(
            &file,
            json!({ "keys": { "open_router": [key] } }).to_string(),
        )
        .unwrap();

        // plaintext -> decrypts on load, migrates to enc2: on save
        let c = load().unwrap();
        assert_eq!(c.keys["open_router"], vec![key]);
        let on_disk = disk();
        assert!(!on_disk.contains(key), "plaintext key not migrated");
        assert!(on_disk.contains("enc2:"), "plaintext must migrate to enc2:");

        // save roundtrip: new key lands encrypted, reload decrypts
        let mut c2 = c.clone();
        c2.keys.insert("groq".into(), vec!["gsk_new".into()]);
        save(&c2).unwrap();
        assert!(!disk().contains("gsk_new"));
        let reloaded = load().unwrap();
        assert_eq!(reloaded.keys["open_router"], vec![key]);
        assert_eq!(reloaded.keys["groq"], vec!["gsk_new"]);

        // re-saving never double-encrypts
        save(&load().unwrap()).unwrap();
        assert!(
            !disk().contains("enc2:enc2:"),
            "enc2 keys must not be double-encoded"
        );
        assert!(!disk().contains(key));
        assert_eq!(load().unwrap().keys, reloaded.keys);
        let enc2_val = {
            let v: Value = serde_json::from_str(&disk()).unwrap();
            v["keys"]["open_router"][0].as_str().unwrap().to_string()
        };

        // #72 wrong machine/user: a different salt means a different derived key;
        // the value is kept as-is and the config is never rewritten.
        let salt_path = dir.path().join(".key");
        let salt = std::fs::read_to_string(&salt_path).unwrap();
        let before = disk();
        std::fs::write(&salt_path, "f".repeat(32)).unwrap();
        let c3 = load().unwrap();
        assert_eq!(
            c3.keys["open_router"][0], enc2_val,
            "mismatched machine keeps the enc2 value"
        );
        assert_eq!(
            disk(),
            before,
            "a failed decrypt must never rewrite the config"
        );

        // salt restored -> derived key works again
        std::fs::write(&salt_path, &salt).unwrap();
        assert_eq!(load().unwrap().keys["open_router"], vec![key]);

        // enc: keys (OC_KEY/DPAPI flow) are kept untouched without crypto
        std::fs::write(
            &file,
            json!({ "keys": { "open_router": ["enc:ZZZ"] } }).to_string(),
        )
        .unwrap();
        let c4 = load().unwrap();
        assert_eq!(
            c4.keys["open_router"],
            vec!["enc:ZZZ"],
            "enc: key kept without crypto"
        );
        save(&c4).unwrap();
        assert!(
            disk().contains("enc:ZZZ") && !disk().contains("enc2:enc:"),
            "enc: keys pass through save unchanged"
        );
    }

    /// #48 / check-models.ts: override > global > reported > table > 32k.
    #[test]
    fn window_for_precedence_chain_48() {
        let base = Config::default();
        // Nothing set, unknown model: the conservative floor.
        assert_eq!(window_for(&base, "prov/alpha", None), FALLBACK_WINDOW);
        // No override, not reported: the built-in table (gpt-4o = 128k).
        assert_eq!(window_for(&base, "prov/gpt-4o", None), 128_000);
        // Reported beats the table (zeta reports 200k; no table entry).
        assert_eq!(window_for(&base, "prov/zeta", Some(200_000)), 200_000);
        // The provider's report beats the built-in table (gpt-4o reports 64k here).
        assert_eq!(window_for(&base, "prov/gpt-4o", Some(64_000)), 64_000);
        // Global default beats the report.
        let global = Config {
            context_window: Some(50_000),
            ..Config::default()
        };
        assert_eq!(window_for(&global, "prov/zeta", Some(200_000)), 50_000);
        // Per-model override beats everything (#48: check-models expects 50000
        // for good/zeta even though the provider reports 200000).
        let over = Config {
            context_window: Some(50_000),
            context_windows: Some([("good/zeta".to_string(), 50_000u64)].into_iter().collect()),
            ..Config::default()
        };
        assert_eq!(window_for(&over, "good/zeta", Some(200_000)), 50_000);
        assert_eq!(window_for(&over, "prov/zeta", Some(200_000)), 50_000);
    }

    /// Unknown top-level fields (the TS engine spreads raw JSON) survive load+save.
    #[test]
    fn unknown_fields_roundtrip() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let file = dir.path().join("config.json");
        std::fs::write(
            &file,
            json!({ "model": "groq/x", "someFutureField": { "a": 1 }, "nested": [1, 2] })
                .to_string(),
        )
        .unwrap();
        let c = load().unwrap();
        assert_eq!(c.model, "groq/x");
        assert_eq!(c.extra["someFutureField"], json!({ "a": 1 }));
        save(&c).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v["someFutureField"], json!({ "a": 1 }));
        assert_eq!(v["nested"], json!([1, 2]));
        // no stale keys -> load must not rewrite the file
        let before = std::fs::read_to_string(&file).unwrap();
        load().unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            before,
            "clean config never rewritten"
        );
    }

    #[test]
    fn missing_file_yields_defaults_without_creating_anything() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let c = load().unwrap();
        assert_eq!(c, Config::default());
        assert!(!Path::new(&dir.path().join("config.json")).exists());
        assert!(
            !Path::new(&dir.path().join(".key")).exists(),
            "no salt until an enc2 key is needed"
        );
    }

    #[test]
    fn data_dir_resolution_matches_ts() {
        let _guard = env_lock();
        let home = tempfile::tempdir().expect("tempdir");
        let default = home.path().join(".openclaude");
        assert_eq!(
            resolve_data_dir(None, Some(home.path().to_path_buf())),
            default
        );
        assert_eq!(
            resolve_data_dir(Some(OsString::new()), Some(home.path().to_path_buf())),
            default,
            "empty override falls back to the default"
        );
        let custom = home.path().join("custom-data");
        assert_eq!(
            resolve_data_dir(
                Some(custom.clone().into_os_string()),
                Some(home.path().to_path_buf())
            ),
            custom
        );

        let old_data = std::env::var_os("OPENCLAUDE_DATA");
        let old_profile = std::env::var_os("USERPROFILE");
        let old_home = std::env::var_os("HOME");
        let old_appdata = std::env::var_os("APPDATA");
        std::env::remove_var("OPENCLAUDE_DATA");
        std::env::set_var("USERPROFILE", home.path());
        std::env::set_var("HOME", home.path());
        assert_eq!(data_dir(), default);
        std::env::remove_var("APPDATA");
        assert_eq!(
            legacy_data_dir(),
            home.path()
                .join("AppData")
                .join("Roaming")
                .join("OpenClaude")
        );
        std::env::set_var("APPDATA", home.path().join("Roaming"));
        assert_eq!(
            legacy_data_dir(),
            home.path().join("Roaming").join("OpenClaude")
        );
        std::env::set_var("OPENCLAUDE_DATA", &custom);
        assert_eq!(data_dir(), custom);
        match old_data {
            Some(v) => std::env::set_var("OPENCLAUDE_DATA", v),
            None => std::env::remove_var("OPENCLAUDE_DATA"),
        }
        match old_profile {
            Some(v) => std::env::set_var("USERPROFILE", v),
            None => std::env::remove_var("USERPROFILE"),
        }
        match old_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match old_appdata {
            Some(v) => std::env::set_var("APPDATA", v),
            None => std::env::remove_var("APPDATA"),
        }
    }

    #[test]
    fn migrates_legacy_tauri_data_without_overwriting() {
        let _guard = env_lock();
        let legacy = tempfile::tempdir().expect("legacy");
        for (rel, text) in [
            ("config.json", "{\"keys\":{}}"),
            (".key", "salt"),
            ("key.bin", "legacy"),
            ("chats/a.json", "{\"id\":\"a\"}"),
            ("memory.db", "db"),
            ("memory.db-wal", "wal"),
            ("schedules.json", "[]"),
            ("plugins/p/x.txt", "p"),
            ("marketplaces/m/x.txt", "m"),
            ("skills/s/SKILL.md", "s"),
            ("Cache/junk.bin", "junk"),
        ] {
            let f = legacy.path().join(rel);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
        let parent = tempfile::tempdir().expect("parent");
        let target = parent.path().join(".openclaude");
        assert!(migrate_legacy_data(&target, legacy.path()).unwrap());
        for rel in [
            "config.json",
            ".key",
            "key.bin",
            "chats/a.json",
            "memory.db",
            "memory.db-wal",
            "schedules.json",
            "plugins/p/x.txt",
            "marketplaces/m/x.txt",
            "skills/s/SKILL.md",
        ] {
            assert!(target.join(rel).is_file(), "{rel}");
        }
        assert!(
            !target.join("Cache").exists(),
            "browser cache junk not migrated"
        );

        // Existing target data is never overwritten.
        std::fs::write(legacy.path().join("config.json"), "changed").unwrap();
        std::fs::write(target.join("config.json"), "keep").unwrap();
        assert!(!migrate_legacy_data(&target, legacy.path()).unwrap());
        assert_eq!(
            std::fs::read_to_string(target.join("config.json")).unwrap(),
            "keep"
        );
        assert_eq!(
            std::fs::read_to_string(legacy.path().join("config.json")).unwrap(),
            "changed"
        );

        // Missing legacy or only browser junk: no-op, target not created.
        let junk = tempfile::tempdir().expect("junk");
        std::fs::create_dir(junk.path().join("Cache")).unwrap();
        let target2 = parent.path().join(".openclaude2");
        assert!(!migrate_legacy_data(&target2, junk.path()).unwrap());
        assert!(!target2.exists());
        assert!(!migrate_legacy_data(&target2, &parent.path().join("missing")).unwrap());
    }

    #[test]
    fn startup_migrates_only_into_canonical_default() {
        let _guard = env_lock();
        let home = tempfile::tempdir().expect("home");
        let roaming = tempfile::tempdir().expect("roaming");
        let legacy = roaming.path().join("OpenClaude");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("config.json"), "{}").unwrap();
        std::fs::write(legacy.join("chats.json"), "ignored").unwrap();

        let old_data = std::env::var_os("OPENCLAUDE_DATA");
        let old_profile = std::env::var_os("USERPROFILE");
        let old_home = std::env::var_os("HOME");
        let old_appdata = std::env::var_os("APPDATA");
        std::env::remove_var("OPENCLAUDE_DATA");
        std::env::set_var("USERPROFILE", home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("APPDATA", roaming.path());
        assert!(migrate_legacy_if_default().unwrap());
        let target = home.path().join(".openclaude");
        assert!(target.join("config.json").is_file());
        assert!(!target.join("chats.json").exists());
        assert!(
            !migrate_legacy_if_default().unwrap(),
            "idempotent once target exists"
        );

        // Custom OPENCLAUDE_DATA never auto-imports legacy data into a temp/test dir.
        let custom_home = tempfile::tempdir().expect("custom home");
        std::fs::remove_dir_all(&target).unwrap();
        let custom = custom_home.path().join("data");
        std::env::set_var("OPENCLAUDE_DATA", &custom);
        assert!(!migrate_legacy_if_default().unwrap());
        assert!(!custom.exists());

        match old_data {
            Some(v) => std::env::set_var("OPENCLAUDE_DATA", v),
            None => std::env::remove_var("OPENCLAUDE_DATA"),
        }
        match old_profile {
            Some(v) => std::env::set_var("USERPROFILE", v),
            None => std::env::remove_var("USERPROFILE"),
        }
        match old_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match old_appdata {
            Some(v) => std::env::set_var("APPDATA", v),
            None => std::env::remove_var("APPDATA"),
        }
    }

    /// A data dir holding one saved config with a key, saved twice so that a
    /// backup exists.
    fn saved_twice() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let mut c = Config::default();
        c.keys.insert("groq".into(), vec!["gsk_test".into()]);
        save(&c).unwrap();
        save(&c).unwrap();
        dir
    }

    fn damaged_copies(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.damaged-")
            })
            .count()
    }

    #[test]
    fn damaged_config_restores_backup() {
        let _guard = env_lock();
        for broken in ["{\"keys\":", "", "[]", r#"{"keys":{"groq":"oops"}}"#] {
            let dir = saved_twice();
            std::fs::write(dir.path().join("config.json"), broken).unwrap();
            assert_eq!(load().unwrap().keys["groq"], vec!["gsk_test"], "{broken}");
            assert_eq!(damaged_copies(dir.path()), 1, "the damaged file is kept");
            load().unwrap();
            assert_eq!(damaged_copies(dir.path()), 1, "restored once, not per load");
        }
    }

    #[test]
    fn damaged_without_backup_errors_and_keeps_file() {
        let _guard = env_lock();
        let dir = saved_twice();
        let file = dir.path().join("config.json");
        std::fs::remove_file(dir.path().join("config.json.bak")).unwrap();
        std::fs::write(&file, "{\"keys\":").unwrap();
        assert!(matches!(load(), Err(ConfigError::Unreadable(_))));
        assert!(update(|c| c.mode = Mode::Auto).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"keys\":");
        // The way out: put it aside and start over.
        reset_damaged().unwrap();
        assert!(load().unwrap().keys.is_empty());
        assert_eq!(damaged_copies(dir.path()), 1);
    }

    #[test]
    fn restored_settings_are_reported() {
        let _guard = env_lock();
        let dir = saved_twice();
        std::fs::write(dir.path().join("config.json"), "{\"keys\":").unwrap();
        let (c, restored) = load_noting().unwrap();
        assert_eq!(c.keys["groq"], vec!["gsk_test"]);
        let damaged = restored.expect("the restore is reported");
        assert!(damaged
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("config.damaged-"));
        assert_eq!(std::fs::read_to_string(&damaged).unwrap(), "{\"keys\":");
        // Once per damaged file: the restored file loads quietly.
        assert!(load_noting().unwrap().1.is_none());
    }

    #[test]
    fn reset_rechecks_the_file() {
        let _guard = env_lock();
        let dir = saved_twice();
        let file = dir.path().join("config.json");
        std::fs::remove_file(dir.path().join("config.json.bak")).unwrap();
        std::fs::write(&file, "{\"keys\":").unwrap();
        assert!(load().is_err());
        // Repaired in the editor before the button was pressed.
        let good = r#"{"keys":{"groq":["gsk_test"]}}"#;
        std::fs::write(&file, good).unwrap();
        reset_damaged().unwrap();
        assert!(file.exists(), "the repaired file stays where it is");
        assert_eq!(damaged_copies(dir.path()), 0, "not put aside");
        assert_eq!(load().unwrap().keys["groq"], vec!["gsk_test"]);
    }

    /// Hand-edited in Notepad (BOM), or written by a version that knows more
    /// values: the rest of the settings still loads.
    #[test]
    fn odd_but_readable_config_keeps_its_keys() {
        let _guard = env_lock();
        let dir = saved_twice();
        let file = dir.path().join("config.json");
        let good = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("\u{feff}{good}")).unwrap();
        assert_eq!(load().unwrap().keys["groq"], vec!["gsk_test"]);
        std::fs::write(&file, good.replace("\"medium\"", "\"ultra\"")).unwrap();
        let c = load().unwrap();
        assert_eq!(c.keys["groq"], vec!["gsk_test"]);
        assert_eq!(c.effort, Effort::Medium);
        assert_eq!(damaged_copies(dir.path()), 0);
    }

    #[test]
    fn failed_save_keeps_old_config() {
        let _guard = env_lock();
        let dir = saved_twice();
        let bak = dir.path().join("config.json.bak");
        std::fs::remove_file(&bak).unwrap();
        std::fs::create_dir(&bak).unwrap(); // the backup step can't succeed
        assert!(save(&Config::default()).is_err());
        assert_eq!(load().unwrap().keys["groq"], vec!["gsk_test"]);
    }

    /// Two writers (this app, the web version) each change one setting.
    #[test]
    fn update_keeps_other_writers_changes() {
        let _guard = env_lock();
        let _dir = saved_twice();
        update(|c| c.model = "groq/other".into()).unwrap();
        let after = update(|c| c.mode = Mode::Plan).unwrap();
        assert_eq!(after.model, "groq/other");
        let disk = load().unwrap();
        assert_eq!((disk.model.as_str(), disk.mode), ("groq/other", Mode::Plan));
        assert_eq!(disk.keys["groq"], vec!["gsk_test"]);
    }

    /// Migrating a plaintext key must not leave it readable in the backup.
    #[test]
    fn backup_never_holds_a_plaintext_key() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let file = dir.path().join("config.json");
        std::fs::write(&file, r#"{"keys":{"groq":["gsk_plain"]}}"#).unwrap();
        assert_eq!(load().unwrap().keys["groq"], vec!["gsk_plain"]);
        for name in ["config.json", "config.json.bak"] {
            let text = std::fs::read_to_string(dir.path().join(name)).unwrap();
            assert!(!text.contains("gsk_plain"), "{name}: {text}");
        }
        std::fs::write(&file, "{").unwrap();
        assert_eq!(load().unwrap().keys["groq"], vec!["gsk_plain"]);
    }

    /// A mistyped safety rule stops the app instead of quietly vanishing.
    #[test]
    fn bad_safety_rules_are_never_dropped() {
        let _guard = env_lock();
        let dir = saved_twice();
        let file = dir.path().join("config.json");
        let text = r#"{"mode":"auto","denyRules":"Bash(rm *)"}"#;
        std::fs::write(&file, text).unwrap();
        let err = load().unwrap_err().to_string();
        assert!(err.contains("denyRules"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }

    fn reported(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    /// A chat is sized by what the provider said about its model, below the
    /// user's own settings and above the built-in table.
    #[test]
    fn effective_window_uses_saved_report() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let c = Config::default();
        assert_eq!(effective_window(&c, "p/new"), FALLBACK_WINDOW);
        save_reported_windows(&reported(&[("p/new", 200_000), ("p/gpt-4o", 64_000)])).unwrap();
        assert_eq!(effective_window(&c, "p/new"), 200_000);
        assert_eq!(effective_window(&c, "p/gpt-4o"), 64_000);
        // Another provider's list is merged in; nonsense sizes are not.
        save_reported_windows(&reported(&[("q/m", 9_000), ("p/new", 0)])).unwrap();
        assert_eq!(effective_window(&c, "q/m"), 9_000);
        assert_eq!(effective_window(&c, "p/new"), 200_000);
        let own = Config {
            context_windows: Some([("p/new".to_string(), 50_000u64)].into_iter().collect()),
            ..Config::default()
        };
        assert_eq!(effective_window(&own, "p/new"), 50_000);
    }

    #[test]
    fn bad_window_file_is_ignored() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        std::fs::write(dir.path().join("model-windows.json"), "{nope").unwrap();
        assert_eq!(
            effective_window(&Config::default(), "p/new"),
            FALLBACK_WINDOW
        );
        save_reported_windows(&reported(&[("p/new", 10_000)])).unwrap();
        assert_eq!(effective_window(&Config::default(), "p/new"), 10_000);
    }

    /// Settings the web version saved open here, and are saved back unchanged.
    #[test]
    fn web_settings_roundtrip() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let web = serde_json::json!({
            "keys": {},
            "custom": [{ "id": "mine", "name": "mine", "baseURL": "http://x/v1",
                "keyName": "MINE_API_KEY", "example": "mine/<model-id>" }],
            "model": "mine/m", "workspace": "/w", "mode": "plan", "effort": "xhigh",
            "mcpServers": { "a": { "url": "http://y", "trusted": true } },
            "hooks": { "Stop": [{ "command": "x" }] },
            "trustedWorkspaces": ["/w"], "allowBash": ["ls"],
            "denyRules": ["Bash(rm *)"], "askRules": ["Edit"],
            "search": "duckduckgo",
            "plugins": { "p@m": { "enabled": true, "path": "/p", "marketplace": "m" } },
            "marketplaces": { "m": { "source": "o/r" } },
            "contextWindow": 9000, "contextWindows": { "mine/m": 5000 },
            "embeddingModel": "mine/e", "memory": false
        });
        let file = dir.path().join("config.json");
        std::fs::write(&file, web.to_string()).unwrap();
        let c = load().unwrap();
        assert_eq!(c.custom[0].base_url, "http://x/v1");
        save(&c).unwrap();
        let back: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(back, web);
        // Versions up to 0.4.2 saved it under another name.
        std::fs::write(&file, web.to_string().replace("baseURL", "baseUrl")).unwrap();
        assert_eq!(load().unwrap().custom[0].base_url, "http://x/v1");
        // Some people added both, so that both versions would open the file.
        let both = web
            .to_string()
            .replace("\"keyName\"", "\"baseUrl\":\"http://old\",\"keyName\"");
        std::fs::write(&file, both).unwrap();
        assert_eq!(load().unwrap().custom[0].base_url, "http://x/v1");
    }

    /// Another program sharing the folder may have saved sizes meanwhile.
    #[test]
    fn reported_windows_keep_what_others_saved() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        save_reported_windows(&reported(&[("a/m", 10_000)])).unwrap();
        let file = dir.path().join("model-windows.json");
        std::fs::write(&file, r#"{"a/m":10000,"web/m":20000}"#).unwrap();
        save_reported_windows(&reported(&[("b/m", 30_000)])).unwrap();
        let saved: Reported = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            saved,
            reported(&[("a/m", 10_000), ("web/m", 20_000), ("b/m", 30_000)])
        );
        assert_eq!(reported_window("web/m"), Some(20_000));
    }
}
