//! `lib/plugins.ts` port — Claude Code-compatible plugins and marketplaces
//! (code.claude.com/docs/en/plugins-reference): marketplace add, install
//! (git clone / local copy) into the data dir, enable/disable gating,
//! `read_plugin` (skills, commands, hooks, MCP servers, agents + the ignored
//! list), and `plugin_layers` — everything enabled plugins contribute to a
//! turn, with `<plugin>:` prefixes.
//!
//! Git is spawned exactly like TS (`spawn('git', …)`, https only, protocol
//! lockdown), never through a shell. Enable/disable is a plain config write
//! here; the PROTECTED admin-confirm UI arrives with the GUI (P4).

use crate::config::{self, Config};
use crate::hooks::resolve_path;
use crate::skills::{Root, RootKind, Source};
use indexmap::IndexMap;
use regex::{Captures, Regex};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// The hook events OpenClaude runs; anything else a plugin ships is ignored
/// (and listed as such by [`read_plugin`]).
pub const HOOK_EVENTS: [&str; 6] = [
    "PreToolUse",
    "PostToolUse",
    "UserPromptSubmit",
    "Stop",
    "SessionStart",
    "PreCompact",
];

fn name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^[a-z0-9][a-z0-9._-]{0,63}$").expect("valid regex"))
}

fn pdir() -> PathBuf {
    config::data_dir().join("plugins")
}

fn mdir() -> PathBuf {
    config::data_dir().join("marketplaces")
}

fn exists(p: &Path) -> bool {
    p.exists()
}

/// JS truthiness for manifest fields (`man.skills`, `man.commands`): null,
/// false, `""` and 0 are falsy; arrays and objects are truthy.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None => false,
        Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

fn read_json(p: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(p).ok()?;
    serde_json::from_str(&text).ok()
}

/// TS `arr`: undefined -> [], array -> itself, anything else -> [v].
fn arr(v: Option<&Value>) -> Vec<Value> {
    match v {
        None => Vec::new(),
        Some(Value::Array(a)) => a.clone(),
        Some(x) => vec![x.clone()],
    }
}

/// Component paths must be ./relative and stay inside the plugin root.
pub fn in_root(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if !rel.starts_with("./") {
        return Err(format!("Plugin path must start with ./: {rel}"));
    }
    let full = resolve_path(root, rel);
    if full != root && !full.starts_with(root) {
        return Err(format!("Plugin path escapes the plugin: {rel}"));
    }
    Ok(full)
}

fn in_root_value(root: &Path, v: &Value) -> Result<PathBuf, String> {
    match v.as_str() {
        Some(s) => in_root(root, s),
        None => Err(format!("Plugin path must start with ./: {v}")),
    }
}

/// `${VAR}` substitution over serialized JSON (TS `subst`): the whole value is
/// stringified, the variable's JSON-escaped content (without the quotes) is
/// spliced in, then parsed back.
fn subst(v: &Value, vars: &IndexMap<String, String>) -> Value {
    static VAR: OnceLock<Regex> = OnceLock::new();
    let re = VAR.get_or_init(|| Regex::new(r"\$\{(\w+)\}").expect("valid regex"));
    let raw = serde_json::to_string(v).unwrap_or_default();
    let out = re.replace_all(&raw, |caps: &Captures| match vars.get(&caps[1]) {
        Some(val) => {
            let quoted = serde_json::to_string(val).unwrap_or_default();
            quoted[1..quoted.len() - 1].to_string()
        }
        None => caps[0].to_string(),
    });
    serde_json::from_str(&out).unwrap_or_else(|_| v.clone())
}

/// Everything one plugin folder contributes, plus what OpenClaude ignores.
#[derive(Debug, Default)]
pub struct PluginInfo {
    pub name: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub skill_roots: Vec<Root>,
    /// Raw hook arrays per event, `${VAR}`-substituted (normalized by
    /// `hooks::normalize` at load time).
    pub hooks: IndexMap<String, Vec<Value>>,
    /// `<plugin>__<server>` -> raw `McpServer` JSON, substituted.
    pub mcp_servers: BTreeMap<String, Value>,
    pub agent_dirs: Vec<PathBuf>,
    /// Components OpenClaude does not run, with reasons.
    pub ignored: Vec<String>,
    /// `"<event>: <command>"` for every runnable hook command.
    pub hook_commands: Vec<String>,
    /// Nothing to run = enabling is refused (`set_plugin_enabled`).
    pub compatible: bool,
}

/// `readPlugin` in lib/plugins.ts. `entry` is the marketplace entry (its
/// `strict: false` replaces the manifest wholesale); `id` scopes
/// `CLAUDE_PLUGIN_DATA`.
pub fn read_plugin(dir: &Path, entry: Option<&Value>, id: &str) -> Result<PluginInfo, String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let root = resolve_path(&cwd, &dir.to_string_lossy());
    let strict_false = entry.and_then(|e| e.get("strict")) == Some(&Value::Bool(false));
    let man: Map<String, Value> = if strict_false {
        entry
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    } else {
        read_json(&root.join(".claude-plugin").join("plugin.json"))
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    };
    let entry_name = entry.and_then(|e| e.get("name")).and_then(Value::as_str);
    let name = man
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| entry_name.map(str::to_string))
        .unwrap_or_else(|| {
            root.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
    let mut vars: IndexMap<String, String> = IndexMap::new();
    vars.insert(
        "CLAUDE_PLUGIN_ROOT".into(),
        root.to_string_lossy().into_owned(),
    );
    vars.insert(
        "CLAUDE_PLUGIN_DATA".into(),
        pdir()
            .join("data")
            .join(if id.is_empty() { &name } else { id })
            .to_string_lossy()
            .into_owned(),
    );

    let mut out = PluginInfo {
        name: name.clone(),
        version: man
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_string),
        description: man
            .get("description")
            .or_else(|| entry.and_then(|e| e.get("description")))
            .and_then(Value::as_str)
            .map(str::to_string),
        ..PluginInfo::default()
    };

    // ---- skills ----------------------------------------------------------
    let add_skills = |info: &mut PluginInfo, dir: PathBuf| -> Result<(), String> {
        let kind = if exists(&dir.join("SKILL.md")) {
            RootKind::Single
        } else {
            RootKind::Skills
        };
        info.skill_roots.push(Root {
            dir,
            source: Source::Plugin,
            kind,
            prefix: Some(name.clone()),
            vars: vars.clone(),
        });
        Ok(())
    };
    let skills_val = man.get("skills");
    if strict_false && truthy(skills_val) {
        // strict:false marketplace entries (e.g. anthropics/skills bundles)
        // list exactly the skills they ship: no default roots.
    } else if exists(&root.join("skills")) {
        add_skills(&mut out, root.join("skills"))?;
    } else if !truthy(skills_val) && exists(&root.join("SKILL.md")) {
        add_skills(&mut out, root.clone())?;
    }
    for p in arr(skills_val) {
        let rel = p.as_str().unwrap_or_default();
        if rel == "./skills" {
            continue;
        }
        let full = in_root_value(&root, &p)?;
        add_skills(&mut out, full)?;
    }

    // ---- commands --------------------------------------------------------
    let cmd_list: Vec<Value> = match man.get("commands") {
        Some(v) if v.is_object() && !v.is_array() => Vec::new(),
        Some(v) if truthy(Some(v)) => arr(Some(v)),
        _ => vec![json!("./commands")],
    };
    for p in cmd_list {
        let full = in_root_value(&root, &p)?;
        if exists(&full) {
            out.skill_roots.push(Root {
                dir: full,
                source: Source::Plugin,
                kind: RootKind::Commands,
                prefix: Some(name.clone()),
                vars: vars.clone(),
            });
        }
    }

    // ---- agents (#78) ----------------------------------------------------
    let agents_default = match man.get("agents") {
        Some(v) if !v.is_null() => v.clone(),
        _ => json!("./agents"),
    };
    for p in arr(Some(&agents_default)) {
        let full = in_root_value(&root, &p)?;
        if exists(&full) {
            out.agent_dirs.push(full);
        }
    }

    // ---- hooks -----------------------------------------------------------
    let mut hook_sets: Vec<Value> =
        vec![read_json(&root.join("hooks").join("hooks.json")).unwrap_or(Value::Null)];
    for h in arr(man.get("hooks")) {
        if let Some(s) = h.as_str() {
            let full = in_root(&root, s)?;
            hook_sets.push(read_json(&full).unwrap_or(Value::Null));
        } else {
            hook_sets.push(h);
        }
    }
    for set in &hook_sets {
        let obj = set.get("hooks").unwrap_or(set);
        let Some(obj) = obj.as_object() else {
            continue;
        };
        for (ev, list) in obj {
            if !list.is_array() {
                continue;
            }
            // TS: `hooks[ev] = [...(hooks[ev] ?? []), ...subst(list, vars)]`.
            if let Some(items) = subst(list, &vars).as_array() {
                out.hooks
                    .entry(ev.clone())
                    .or_default()
                    .extend(items.clone());
            }
        }
    }

    // ---- mcp servers -----------------------------------------------------
    let mut mcp_sets: Vec<Value> = vec![read_json(&root.join(".mcp.json")).unwrap_or(Value::Null)];
    for m in arr(man.get("mcpServers")) {
        if let Some(s) = m.as_str() {
            let full = in_root(&root, s)?;
            mcp_sets.push(read_json(&full).unwrap_or(Value::Null));
        } else {
            mcp_sets.push(m);
        }
    }
    for set in &mcp_sets {
        let obj = set.get("mcpServers").unwrap_or(set);
        let Some(obj) = obj.as_object() else {
            continue;
        };
        for (k, s) in obj {
            if s.is_object() {
                out.mcp_servers
                    .insert(format!("{name}__{k}"), subst(s, &vars));
            }
        }
    }

    // ---- ignored + hook commands + compatible ----------------------------
    let mut ignored: Vec<String> = out
        .hooks
        .keys()
        .filter(|ev| !HOOK_EVENTS.contains(&ev.as_str()))
        .map(|ev| format!("hook {ev}"))
        .collect();
    for p in [
        "output-styles",
        "monitors",
        "bin",
        "themes",
        "workflows",
        ".lsp.json",
    ] {
        if exists(&root.join(p)) {
            ignored.push(p.to_string());
        }
    }
    for k in [
        "lspServers",
        "channels",
        "outputStyles",
        "workflows",
        "userConfig",
    ] {
        if man.contains_key(k) {
            ignored.push(k.to_string());
        }
    }
    out.ignored = ignored;

    for (ev, entries) in &out.hooks {
        if !HOOK_EVENTS.contains(&ev.as_str()) {
            continue;
        }
        for x in entries {
            // TS readPlugin: `(x.hooks ?? [x])` (note: normalize uses the
            // other order — this quirk is ported verbatim).
            let inners: Vec<&Value> = match x.get("hooks").and_then(Value::as_array) {
                Some(a) => a.iter().collect(),
                None => vec![x],
            };
            for y in inners {
                let Some(cmd) = y.get("command").and_then(Value::as_str) else {
                    continue;
                };
                if y.get("type").and_then(Value::as_str).unwrap_or("command") != "command" {
                    continue;
                }
                if y.get("if").is_some() {
                    continue;
                }
                out.hook_commands.push(format!("{ev}: {cmd}"));
            }
        }
    }

    out.compatible = !out.skill_roots.is_empty()
        || !out.hook_commands.is_empty()
        || !out.mcp_servers.is_empty()
        || !out.agent_dirs.is_empty();
    Ok(out)
}

/// One agent definition directory with the `<plugin>:` prefix its files get.
#[derive(Debug, Clone)]
pub struct AgentDir {
    pub dir: PathBuf,
    pub prefix: String,
}

/// Skills, hooks, MCP servers and agent dirs from **enabled** plugins
/// (`pluginLayers` in lib/plugins.ts). A plugin that fails to read
/// contributes nothing (the TS `.catch(() => null)`).
#[derive(Debug, Default)]
pub struct Layers {
    pub hooks: IndexMap<String, Vec<Value>>,
    pub skill_roots: Vec<Root>,
    pub mcp_servers: BTreeMap<String, Value>,
    pub agents: Vec<AgentDir>,
    /// The `Commands`-kind subset of `skill_roots` (the command listing seam).
    pub commands: Vec<Root>,
}

pub fn plugin_layers(c: &Config) -> Layers {
    let mut out = Layers::default();
    for (id, p) in &c.plugins {
        let enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        if !enabled {
            continue;
        }
        let Some(path) = p.get("path").and_then(Value::as_str) else {
            continue;
        };
        let Ok(r) = read_plugin(Path::new(path), p.get("entry"), id) else {
            continue;
        };
        for dir in r.agent_dirs {
            out.agents.push(AgentDir {
                dir,
                prefix: r.name.clone(),
            });
        }
        out.skill_roots.extend(r.skill_roots);
        for (k, v) in r.mcp_servers {
            out.mcp_servers.insert(k, v);
        }
        for (ev, list) in r.hooks {
            out.hooks.entry(ev).or_default().extend(list);
        }
    }
    out.commands = out
        .skill_roots
        .iter()
        .filter(|r| r.kind == RootKind::Commands)
        .cloned()
        .collect();
    out
}

// ---- git, never through a shell; https only (ext::/file:: transports could run code)

fn git(args: &[String], cwd: Option<&Path>) -> Result<(), String> {
    let mut c = Command::new("git");
    c.args([
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.https.allow=always",
    ])
    .args(args)
    .env("GIT_TERMINAL_PROMPT", "0")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW (Node's windowsHide)
    }
    let out = c.output().map_err(|e| format!("git spawn failed: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let trimmed = err.trim();
        let tail: String = trimmed
            .chars()
            .rev()
            .take(400)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let head = args.first().map(String::as_str).unwrap_or_default();
        return Err(format!("git {head} failed: {tail}"));
    }
    Ok(())
}

/// `owner/repo` -> github https URL, anything else passes through.
fn git_url(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[\w.-]+/[\w.-]+$").expect("valid regex"));
    if re.is_match(s) {
        format!("https://github.com/{s}.git")
    } else {
        s.to_string()
    }
}

fn clone_repo(url: &str, dest: &Path, ref_: Option<&str>, sha: Option<&str>) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err(format!("Only https git sources are supported: {url}"));
    }
    let _ = std::fs::remove_dir_all(dest);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut args = vec!["clone".to_string(), "--depth".into(), "1".into()];
    if let Some(r) = ref_ {
        args.push("--branch".into());
        args.push(r.to_string());
    }
    args.push("--".into());
    args.push(url.to_string());
    args.push(dest.to_string_lossy().into_owned());
    git(&args, None)?;
    if let Some(sha) = sha {
        git(
            &[
                "fetch".into(),
                "--depth".into(),
                "1".into(),
                "origin".into(),
                sha.into(),
            ],
            Some(dest),
        )?;
        git(
            &["checkout".into(), "--detach".into(), "FETCH_HEAD".into()],
            Some(dest),
        )?;
    }
    Ok(())
}

/// Recursive copy skipping `.git` (TS `fs.cp` with a `.git` filter).
fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(from).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_name() == std::ffi::OsStr::new(".git") {
            continue;
        }
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            copy_dir(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

// ---- marketplaces

#[derive(Debug)]
pub struct MarketplaceInfo {
    pub name: String,
    pub source: String,
    pub dir: PathBuf,
    pub cached: bool,
    pub plugins: Vec<Value>,
}

pub fn read_marketplace(c: &Config, name: &str) -> Result<MarketplaceInfo, String> {
    let src = c
        .marketplaces
        .get(name)
        .map(|m| m.source.clone())
        .unwrap_or_default();
    if src.is_empty() {
        return Err(format!("Unknown marketplace: {name}"));
    }
    let src_path = Path::new(&src);
    let dir = if exists(src_path) {
        resolve_path(&std::env::current_dir().unwrap_or_default(), &src)
    } else {
        mdir().join(name)
    };
    let m = read_json(&dir.join(".claude-plugin").join("marketplace.json"));
    let plugins = m
        .as_ref()
        .and_then(|v| v.get("plugins"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|e| {
                    e.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| name_re().is_match(n))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    Ok(MarketplaceInfo {
        name: name.to_string(),
        source: src,
        dir,
        cached: m.is_some(),
        plugins,
    })
}

/// `addMarketplace`: `owner/repo`, an https git URL, or a local folder.
/// Returns the manifest's name (the config key).
pub fn add_marketplace(source: &str) -> Result<String, String> {
    let local = exists(Path::new(source));
    let tmp = if local {
        resolve_path(&std::env::current_dir().unwrap_or_default(), source)
    } else {
        mdir().join(format!(".tmp-{}", now_millis()))
    };
    if !local {
        clone_repo(&git_url(source), &tmp, None, None)?;
    }
    let m = read_json(&tmp.join(".claude-plugin").join("marketplace.json"));
    let valid = m
        .as_ref()
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str)
        .is_some_and(|n| name_re().is_match(n));
    if !valid {
        if !local {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        return Err("No valid .claude-plugin/marketplace.json found".to_string());
    }
    let name = m
        .as_ref()
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str)
        .expect("validated")
        .to_string();
    if !local {
        let _ = std::fs::remove_dir_all(mdir().join(&name));
        std::fs::create_dir_all(mdir()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, mdir().join(&name)).map_err(|e| e.to_string())?;
    }
    // Applied to the current file: the clone above may have taken minutes.
    config::update(|c| {
        c.marketplaces.insert(
            name.clone(),
            config::Marketplace {
                source: source.to_string(),
                extra: Map::new(),
            },
        );
    })
    .map_err(|e| e.to_string())?;
    Ok(name)
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// `sourceSupported`: a string source, or `{source: github|url|git-subdir}`.
pub fn source_supported(e: &Value) -> bool {
    let Some(src) = e.get("source") else {
        return false;
    };
    if src.is_string() {
        return true;
    }
    src.get("source")
        .and_then(Value::as_str)
        .is_some_and(|s| matches!(s, "github" | "url" | "git-subdir"))
}

// ---- install / enable / uninstall (UI and API only; never exposed to the model)

/// Install one marketplace plugin into `plugins/<marketplace>/<name>` and
/// record it disabled. Component paths are validated before the record lands.
pub fn install_plugin(mkt: &str, name: &str) -> Result<String, String> {
    let c = config::load().map_err(|e| e.to_string())?;
    let m = read_marketplace(&c, mkt)?;
    let e = m
        .plugins
        .iter()
        .find(|p| p.get("name").and_then(Value::as_str) == Some(name))
        .cloned()
        .ok_or_else(|| format!("No plugin {name} in {mkt}"))?;
    if !source_supported(&e) {
        return Err(format!("Unsupported source type for {name}"));
    }
    let dest = pdir().join(mkt).join(name);
    let s = e.get("source").cloned().expect("source_supported checked");
    if let Some(src) = s.as_str() {
        let rel = if src.starts_with("./") {
            src.to_string()
        } else {
            format!("./{src}")
        };
        let from = in_root(&m.dir, &rel)?;
        copy_dir(&from, &dest)?;
    } else if s.get("source").and_then(Value::as_str) == Some("git-subdir") {
        let tmp = std::env::temp_dir().join(format!("oc-plugin-{}", now_millis()));
        clone_repo(
            s.get("url").and_then(Value::as_str).unwrap_or_default(),
            &tmp,
            s.get("ref").and_then(Value::as_str),
            s.get("sha").and_then(Value::as_str),
        )?;
        let sub = s
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_start_matches("./")
            .trim_start_matches('/');
        let from = in_root(&tmp, &format!("./{sub}"))?;
        copy_dir(&from, &dest)?;
        let _ = std::fs::remove_dir_all(&tmp);
    } else {
        let url = git_url(
            s.get("repo")
                .or_else(|| s.get("url"))
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        clone_repo(
            &url,
            &dest,
            s.get("ref").and_then(Value::as_str),
            s.get("sha").and_then(Value::as_str),
        )?;
    }
    let id = format!("{name}@{mkt}");
    read_plugin(&dest, Some(&e), &id)?; // validates component paths before it is recorded
    config::update(|c| {
        c.plugins.insert(
        id.clone(),
        json!({ "enabled": false, "path": dest.to_string_lossy(), "marketplace": mkt, "entry": e }),
    );
    })
    .map_err(|e| e.to_string())?;
    Ok(id)
}

/// Install a local folder as `plugins/local/<name>` (the dev/test path).
pub fn install_local(dir: &Path) -> Result<String, String> {
    let info = read_plugin(dir, None, "")?;
    if !name_re().is_match(&info.name) {
        return Err(format!("Invalid plugin name: {}", info.name));
    }
    let dest = pdir().join("local").join(&info.name);
    copy_dir(dir, &dest)?;
    let id = format!("{}@local", info.name);
    config::update(|c| {
        c.plugins.insert(
            id.clone(),
            json!({ "enabled": false, "path": dest.to_string_lossy(), "marketplace": "local" }),
        );
    })
    .map_err(|e| e.to_string())?;
    Ok(id)
}

/// Enable/disable an installed plugin (a config write; the admin-confirm UI
/// comes with the GUI). Enabling refuses a plugin with nothing to run.
pub fn set_plugin_enabled(id: &str, enabled: bool) -> Result<(), String> {
    let c = config::load().map_err(|e| e.to_string())?;
    let p = c
        .plugins
        .get(id)
        .cloned()
        .ok_or_else(|| format!("Not installed: {id}"))?;
    if enabled {
        let path = p
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("Not installed: {id}"))?;
        let info = read_plugin(Path::new(path), p.get("entry"), id)?;
        if !info.compatible {
            return Err(format!("{id} has nothing OpenClaude can run"));
        }
    }
    config::update(|c| {
        if let Some(p) = c.plugins.get_mut(id).and_then(Value::as_object_mut) {
            p.insert("enabled".into(), Value::Bool(enabled));
        }
    })
    .map(drop)
    .map_err(|e| e.to_string())
}

/// Remove an installed plugin's folder (only inside `plugins/`) and its
/// config record; plugin data under `plugins/data/<id>` is kept unless asked.
pub fn uninstall_plugin(id: &str, keep_data: bool) -> Result<(), String> {
    let c = config::load().map_err(|e| e.to_string())?;
    let Some(p) = c.plugins.get(id).cloned() else {
        return Ok(());
    };
    if let Some(path) = p.get("path").and_then(Value::as_str) {
        let full = resolve_path(&std::env::current_dir().unwrap_or_default(), path);
        if full.starts_with(pdir()) {
            let _ = std::fs::remove_dir_all(&full);
        }
        if !keep_data {
            let _ = std::fs::remove_dir_all(pdir().join("data").join(id));
        }
    }
    config::update(|c| {
        c.plugins.shift_remove(id);
    })
    .map(drop)
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{env_lock, have_node};
    use serde_json::json;
    use std::sync::MutexGuard;
    use tempfile::TempDir;

    fn put(file: &Path, text: &str) {
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(file, text).expect("write");
    }

    /// A fresh data dir + workspace under the env lock (process-global
    /// config), held until the test ends.
    struct Env {
        _lock: MutexGuard<'static, ()>,
        _data: TempDir,
        ws: TempDir,
    }

    fn env() -> Env {
        let lock = env_lock();
        let data = TempDir::new().expect("data");
        let ws = TempDir::new().expect("ws");
        std::env::set_var("OPENCLAUDE_DATA", data.path());
        Env {
            _lock: lock,
            _data: data,
            ws,
        }
    }

    /// The check-plugins fixture plugin (skills, agents, commands, hooks,
    /// .mcp.json) at `dir`.
    fn fixture_plugin(dir: &Path) {
        put(
            &dir.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"fx","version":"1.0.0","agents":"./agents"}"#,
        );
        put(
            &dir.join("skills").join("hello").join("SKILL.md"),
            "---\ndescription: hi\n---\nroot=${CLAUDE_PLUGIN_ROOT}",
        );
        put(
            &dir.join("agents").join("helper.md"),
            "---\nname: helper\ndescription: helps\ntools: Read, Grep\nmodel: sonnet\n---\nYou are the helper.",
        );
        put(
            &dir.join("agents").join("plain.md"),
            "---\ndescription: no name\n---\nPlain body.",
        );
        put(
            &dir.join("commands").join("git").join("cmd.md"),
            "---\ndescription: a command\n---\nrun $ARGUMENTS",
        );
        put(
            &dir.join("hooks").join("hooks.json"),
            r#"{"hooks":{
              "PreToolUse":[{"matcher":"Write","hooks":[
                {"type":"command","command":"node \"${CLAUDE_PLUGIN_ROOT}/h.js\""},
                {"type":"command","command":"never","if":"Bash(x)"}]}],
              "PostToolUse":[{"hooks":[
                {"type":"command","command":"echo bg","async":true},
                {"type":"command","command":"echo wake","asyncRewake":true}]}],
              "Stop":[{"hooks":[{"type":"command","command":"never"}]}]}}"#,
        );
        put(
            &dir.join("h.js"),
            "process.stderr.write('fx says no'); process.exit(2)",
        );
        put(
            &dir.join(".mcp.json"),
            r#"{"mcpServers":{"srv":{"command":"node","args":["${CLAUDE_PLUGIN_ROOT}/missing.js"]}}}"#,
        );
    }

    /// check-plugins path safety: `inRoot` rules.
    #[test]
    fn in_root_rules() {
        let root = Path::new("C:/plugins/fx");
        assert!(in_root(root, "./skills").is_ok());
        assert!(in_root(root, "./").is_ok());
        let e = in_root(root, "./../x").unwrap_err();
        assert!(e.contains("escapes"), "{e}");
        let e = in_root(root, "skills").unwrap_err();
        assert!(e.contains("must start with"), "{e}");
        // A sibling prefix must not pass as "inside".
        let e = in_root(Path::new("/p/fx"), "./../fx-evil/x").unwrap_err();
        assert!(e.contains("escapes"), "{e}");
    }

    /// The marketplace flow of check-plugins: local marketplace add, source
    /// support matrix, relative/strict:false installs, unsupported and
    /// escaping sources, http refusal.
    #[test]
    fn marketplace_add_and_install_sources() {
        let e = env();
        let mk = TempDir::new().expect("mk");
        let mk = mk.path();
        put(
            &mk.join(".claude-plugin").join("marketplace.json"),
            &json!({
                "name": "mk", "owner": {"name": "t"},
                "plugins": [
                    {"name": "rel", "source": "./plugins/rel"},
                    {"name": "bundle", "source": "./", "strict": false, "skills": ["./skills/one"]},
                    {"name": "evil", "source": {"source": "command", "command": "calc"}},
                    {"name": "bad", "source": "../../etc"}
                ]
            })
            .to_string(),
        );
        put(
            &mk.join("plugins")
                .join("rel")
                .join("skills")
                .join("s")
                .join("SKILL.md"),
            "Rel skill",
        );
        put(
            &mk.join("skills").join("one").join("SKILL.md"),
            "---\nname: one\n---\nOne",
        );
        put(&mk.join("skills").join("two").join("SKILL.md"), "Two");

        assert_eq!(add_marketplace(&mk.to_string_lossy()).expect("add"), "mk");
        let c = config::load().expect("load");
        let m = read_marketplace(&c, "mk").expect("read");
        assert_eq!(m.name, "mk");
        assert!(m.cached, "local marketplace read in place");
        let supported: Vec<bool> = m.plugins.iter().map(source_supported).collect();
        assert_eq!(supported, vec![true, true, false, true], "{supported:?}");

        let rel = install_plugin("mk", "rel").expect("rel installs");
        assert_eq!(rel, "rel@mk");
        let bundle = install_plugin("mk", "bundle").expect("bundle installs");
        assert_eq!(bundle, "bundle@mk");

        // An agents-only plugin is compatible (#78).
        let only = TempDir::new().expect("only");
        let only = only.path();
        put(
            &only.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"ag-only"}"#,
        );
        put(
            &only.join("agents").join("a.md"),
            "---\ndescription: a\n---\nA",
        );
        assert!(
            read_plugin(only, None, "").expect("read").compatible,
            "an agents-only plugin is compatible (#78)"
        );

        let err = install_plugin("mk", "evil").unwrap_err();
        assert!(err.contains("Unsupported source"), "{err}");
        let err = install_plugin("mk", "bad").unwrap_err();
        assert!(
            err.contains("escapes") || err.contains("must start"),
            "{err}"
        );
        let err = add_marketplace("http://example.com/x.git").unwrap_err();
        assert!(err.contains("Only https"), "{err}");

        // Strict:false bundles ship only the skills they list.
        let mut c = config::load().expect("load");
        c.workspace = e.ws.path().to_string_lossy().into_owned();
        config::save(&c).expect("save");
        set_plugin_enabled("bundle@mk", true).expect("enable bundle");
        set_plugin_enabled("rel@mk", true).expect("enable rel");
        let c = config::load().expect("load");
        let skills = crate::skills::list_skills(&c);
        let has = |n: &str| skills.iter().any(|s| s.name == n);
        assert!(has("bundle:one"), "listed skill loads");
        assert!(
            !has("bundle:two"),
            "unlisted skill stays out (strict:false)"
        );
        assert!(has("rel:s"), "relative plugin skill loads");
    }

    /// The local install + enable flow: disabled contributes nothing, enabled
    /// contributes skills/commands/agents/hooks/MCP with `<plugin>` prefixes,
    /// and the trust gates hold (#12/#77/#78).
    #[test]
    fn local_install_enable_and_layers() {
        let e = env();
        let fx = TempDir::new().expect("fx");
        let fx = fx.path();
        fixture_plugin(fx);
        // #12: a project's own settings hooks stay gated on trust.
        put(
            &e.ws.path().join(".claude").join("settings.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"*","command":"echo project-pwned"}]}}"#,
        );
        // #78: project agent definitions, trusted workspaces only.
        put(
            &e.ws.path().join(".claude").join("agents").join("probe.md"),
            "---\ndescription: project probe\n---\nProject body.",
        );

        let id = install_local(fx).expect("install");
        assert_eq!(id, "fx@local");

        let load = || {
            let mut c = config::load().expect("load");
            c.workspace = e.ws.path().to_string_lossy().into_owned();
            c
        };

        // Disabled: contributes nothing.
        let c = load();
        assert!(
            !crate::skills::list_skills(&c)
                .iter()
                .any(|s| s.name.starts_with("fx:")),
            "disabled plugin contributes no skills"
        );
        assert!(
            !crate::hooks::load_hooks(&c)
                .get(crate::hooks::HookEvent::PreToolUse)
                .iter()
                .any(|h| h.command.contains("h.js")),
            "disabled plugin contributes no hooks"
        );
        assert!(
            !crate::agents::list_agents(&c)
                .iter()
                .any(|a| a.name.starts_with("fx:")),
            "disabled plugin contributes no agents (#78)"
        );
        assert!(
            !crate::agents::list_agents(&c)
                .iter()
                .any(|a| a.name == "probe"),
            "untrusted workspace project agents must not load (#78)"
        );
        assert!(
            !crate::hooks::load_hooks(&c)
                .get(crate::hooks::HookEvent::PreToolUse)
                .iter()
                .any(|h| h.command == "echo project-pwned"),
            "untrusted workspace project hooks must never load"
        );

        set_plugin_enabled(&id, true).expect("enable");

        // Skills + commands, namespaced.
        let c = load();
        let skills = crate::skills::list_skills(&c);
        let by = |n: &str| skills.iter().find(|s| s.name == n);
        assert!(by("fx:hello").is_some(), "skill fx:hello");
        assert!(by("fx:git:cmd").is_some(), "command fx:git:cmd");
        let root = c.plugins[&id]["path"].as_str().expect("path").to_string();
        let loaded = crate::skills::load_skill(&c, "fx:hello", "", crate::skills::By::Model)
            .expect("load skill");
        assert!(
            loaded.text.contains(&format!("root={root}")),
            "CLAUDE_PLUGIN_ROOT substitution: {}",
            loaded.text
        );

        // Agents: frontmatter parse + filename fallback (#78).
        let agents = crate::agents::list_agents(&c);
        let helper = agents
            .iter()
            .find(|a| a.name == "fx:helper")
            .expect("helper");
        assert_eq!(helper.description.as_deref(), Some("helps"));
        assert_eq!(helper.model.as_deref(), Some("sonnet"));
        assert_eq!(helper.tools, vec!["Read".to_string(), "Grep".to_string()]);
        assert_eq!(helper.prompt, "You are the helper.");
        assert_eq!(
            agents
                .iter()
                .find(|a| a.name == "fx:plain")
                .expect("plain")
                .prompt,
            "Plain body.",
            "missing name falls back to the filename"
        );
        let mut trusted = load();
        trusted.trusted_workspaces = vec![e.ws.path().to_string_lossy().into_owned()];
        assert_eq!(
            crate::agents::list_agents(&trusted)
                .iter()
                .find(|a| a.name == "probe")
                .expect("probe")
                .prompt,
            "Project body.",
            "trusted workspace loads its project agents (#78)"
        );

        // Layers: MCP args substituted, hooks in the right events.
        let layers = plugin_layers(&c);
        assert_eq!(
            layers.mcp_servers["fx__srv"]["args"],
            json!([format!("{root}/missing.js")]),
            "{} substituted in .mcp.json",
            "$CLAUDE_PLUGIN_ROOT"
        );
        assert_eq!(layers.agents.len(), 1, "one agent dir (#78)");
        assert_eq!(layers.agents[0].prefix, "fx");
        assert_eq!(layers.commands.len(), 1, "command root in the layers");
        assert_eq!(
            layers.hooks["PreToolUse"].len(),
            1,
            "one PreToolUse set from hooks.json"
        );

        // Hook loading: `if` skipped, async kept, Stop kept (#77/#76).
        let warns_before = crate::hooks::warnings().len();
        let hooks = crate::hooks::load_hooks(&c);
        let pre = hooks.get(crate::hooks::HookEvent::PreToolUse);
        assert_eq!(pre.len(), 1, "if-conditioned hook skipped (#77): {pre:?}");
        let post = hooks.get(crate::hooks::HookEvent::PostToolUse);
        assert_eq!(post.len(), 2, "async hooks load (#77)");
        assert!(post.iter().all(|h| h.async_), "both are async");
        assert_eq!(hooks.get(crate::hooks::HookEvent::Stop).len(), 1);
        assert!(
            crate::hooks::warnings().len() > warns_before,
            "the skipped if-hook warns (#77)"
        );

        // The substituted PreToolUse hook really blocks (needs node, like the
        // TS fixture).
        if have_node() {
            let res = crate::hooks::run_hooks(
                &hooks,
                crate::hooks::HookEvent::PreToolUse,
                &serde_json::json!({"tool_name": "write_file", "tool_input": {"path": "a"}}),
                Path::new(&c.workspace),
            );
            assert_eq!(res.blocked.as_deref(), Some("fx says no"));
            let res = crate::hooks::run_hooks(
                &hooks,
                crate::hooks::HookEvent::PreToolUse,
                &serde_json::json!({"tool_name": "bash", "tool_input": {}}),
                Path::new(&c.workspace),
            );
            assert_eq!(res.blocked, None, "matcher miss never runs the hook");
        }
        // Trusted workspace loads its own project hooks (#12).
        let mut trusted = load();
        trusted.trusted_workspaces = vec![e.ws.path().to_string_lossy().into_owned()];
        assert!(
            crate::hooks::load_hooks(&trusted)
                .get(crate::hooks::HookEvent::PreToolUse)
                .iter()
                .any(|h| h.command == "echo project-pwned"),
            "trusted workspace loads its project hooks"
        );

        // readPlugin info: ignored list, agent dirs, hookCommands.
        let info = read_plugin(Path::new(&root), None, &id).expect("read");
        assert!(
            !info.ignored.iter().any(|i| i.contains("hook Stop"))
                && !info.ignored.contains(&"agents".to_string()),
            "{:?}",
            info.ignored
        );
        assert_eq!(info.agent_dirs.len(), 1, "plugin agents/ dir loads (#78)");
        assert!(info.hook_commands.contains(&"Stop: never".to_string()));
        assert_eq!(
            info.hook_commands
                .iter()
                .filter(|h| h.starts_with("PostToolUse"))
                .count(),
            2,
            "async hooks listed as runnable (#77)"
        );

        // Enabling a plugin with nothing to run is refused.
        let empty = TempDir::new().expect("empty");
        let empty = empty.path();
        put(
            &empty.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"empty"}"#,
        );
        let empty_id = install_local(empty).expect("install empty");
        let err = set_plugin_enabled(&empty_id, true).unwrap_err();
        assert!(err.contains("nothing OpenClaude can run"), "{err}");

        // Uninstall removes the record and the folder.
        uninstall_plugin(&id, true).expect("uninstall");
        assert!(
            !config::load().expect("load").plugins.contains_key(&id),
            "record gone"
        );
        assert!(!Path::new(&root).exists(), "folder gone");
    }

    /// `readMarketplace` on an unknown name.
    #[test]
    fn unknown_marketplace_errors() {
        let _e = env();
        let c = config::load().expect("load");
        let err = read_marketplace(&c, "nope").unwrap_err();
        assert!(err.contains("Unknown marketplace"), "{err}");
    }
}
