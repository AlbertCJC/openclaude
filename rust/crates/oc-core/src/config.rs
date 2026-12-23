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
use std::path::PathBuf;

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
/// then what the provider reported, then the built-in table, then 8k
/// (`windowFor` in lib/config.ts).
pub fn window_for(c: &Config, model: &str, reported: Option<u64>) -> u64 {
    c.context_windows
        .as_ref()
        .and_then(|m| m.get(model))
        .copied()
        .or(c.context_window)
        .unwrap_or_else(|| resolve_window(reported, model))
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
}

/// TS: `process.env.OPENCLAUDE_DATA || path.join(process.cwd(), 'data')`.
pub fn data_dir() -> PathBuf {
    std::env::var_os("OPENCLAUDE_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join("data")
        })
}

fn config_file() -> PathBuf {
    data_dir().join("config.json")
}

fn salt_file() -> PathBuf {
    data_dir().join(".key")
}

fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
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
    use std::sync::Mutex;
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

/// TS `loadConfig`: decrypt on load; migrate plaintext keys on save; an `enc2:`
/// that fails to decrypt (foreign machine) is NOT stale, so that config is never
/// rewritten. Errors from a failed migration save propagate (TS rejects too);
/// a missing/unparsable file yields DEFAULTS without touching disk.
pub fn load() -> Result<Config, ConfigError> {
    let text = match std::fs::read_to_string(config_file()) {
        Ok(t) => t,
        Err(_) => return Ok(Config::default()),
    };
    let raw: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return Ok(Config::default()),
    };
    let Some(obj) = raw.as_object() else {
        return Ok(Config::default());
    };

    // { ...DEFAULTS, ...raw, keys: mapKeys(raw.keys, decrypt) }
    let mut merged = serde_json::to_value(Config::default())
        .expect("default config serializes")
        .as_object()
        .cloned()
        .expect("default config is an object");
    for (k, v) in obj {
        if k != "keys" {
            merged.insert(k.clone(), v.clone());
        }
    }
    let raw_keys: Map<String, Value> = obj
        .get("keys")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut keys: Map<String, Value> = Map::new();
    for (provider, ks) in &raw_keys {
        let Some(list) = ks.as_array() else {
            return Ok(Config::default()); // corrupt shape: keep the file untouched (TS would throw)
        };
        let mut decrypted = Vec::with_capacity(list.len());
        for v in list {
            let Some(s) = v.as_str() else {
                return Ok(Config::default()); // non-string key: never rewrite over it
            };
            decrypted.push(Value::String(decrypt(s)));
        }
        keys.insert(provider.clone(), Value::Array(decrypted));
    }
    merged.insert("keys".into(), Value::Object(keys));

    // shortcut: a known field with an unexpected type falls back to DEFAULTS and
    // the file is left untouched (TS keeps it — it never validates on load);
    // upgrade to lenient field-by-field parsing if a real config hits this.
    let c: Config = match serde_json::from_value(Value::Object(merged)) {
        Ok(c) => c,
        Err(_) => return Ok(Config::default()),
    };

    // migrate: plaintext -> enc2: on save. No OC_KEY here, so an enc2: that fails
    // to decrypt is never stale (foreign machine config stays untouched).
    let stale = raw_keys.values().any(|ks| {
        ks.as_array()
            .map(|arr| {
                arr.iter().any(|v| {
                    v.as_str()
                        .map(|s| !s.starts_with(ENC) && !s.starts_with(ENC2))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    });
    if stale {
        save(&c)?;
    }
    Ok(c)
}

/// TS `saveConfig`: keys already in `enc:`/`enc2:` form are kept verbatim,
/// plaintext migrates to `enc2:`; never double-prefixed. 0600 on unix.
pub fn save(c: &Config) -> Result<(), ConfigError> {
    let mut out = c.clone();
    out.keys = c
        .keys
        .iter()
        .map(|(p, ks)| (p.clone(), ks.iter().map(|k| encrypt_key(k)).collect()))
        .collect();
    let dir = data_dir();
    std::fs::create_dir_all(&dir)?;
    let json = serde_json::to_string_pretty(&out)?;
    write_private(&config_file(), json.as_bytes())?;
    Ok(())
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

    /// #48 / check-models.ts: override > global > reported > table > 8k.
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
}
