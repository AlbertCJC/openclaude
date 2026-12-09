//! `lib/hooks.ts` port — six events (PreToolUse / PostToolUse /
//! UserPromptSubmit / Stop / SessionStart / PreCompact), the flat and Claude
//! Code nested shapes, `matches()` (CC names, plain lists, regex fallback),
//! async fire-and-forget, exit-2 blocking, and the trust gate for a project's
//! `.claude/settings.json` (#12).
//!
//! Plugin layers (`plugins::plugin_layers(c).hooks`) load between the config
//! hooks and the project hooks, exactly like `loadHooks` in lib/hooks.ts.

use crate::config::Config;
use crate::policy::cc_names;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    UserPromptSubmit,
    Stop,
    SessionStart,
    PreCompact,
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::UserPromptSubmit => "UserPromptSubmit",
            HookEvent::Stop => "Stop",
            HookEvent::SessionStart => "SessionStart",
            HookEvent::PreCompact => "PreCompact",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    pub matcher: Option<String>,
    pub command: String,
    pub timeout: Option<u64>,
    pub async_: bool,
    pub async_rewake: bool,
}

/// Hooks keyed by event name (the TS `Record<HookEvent, Hook[]>` shape).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hooks {
    events: IndexMap<String, Vec<Hook>>,
}

impl Hooks {
    pub fn get(&self, ev: HookEvent) -> &[Hook] {
        self.events
            .get(ev.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn has(&self, ev: HookEvent) -> bool {
        !self.get(ev).is_empty()
    }
}

fn warn_log() -> &'static Mutex<Vec<String>> {
    static LOG: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    LOG.get_or_init(|| Mutex::new(Vec::new()))
}

/// Test/diagnostic view of every warning emitted (TS `console.warn` capture).
#[cfg(test)]
pub(crate) fn warnings() -> Vec<String> {
    warn_log().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn warn(msg: String) {
    eprintln!("{msg}");
    warn_log()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(msg);
}

fn skipped() -> &'static Mutex<HashSet<String>> {
    static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashSet::new()))
}

/// `if` is Claude Code permission-rule syntax we do not evaluate: half-matching
/// it would run hooks Claude Code wouldn't, so those stay skipped — loudly,
/// once per event-command across every load (#77).
fn warn_skipped(ev: &str, cmd: &str, value: &str) {
    let key = format!("{ev} {cmd}");
    {
        let mut seen = skipped().lock().unwrap_or_else(|e| e.into_inner());
        if !seen.insert(key) {
            return;
        }
    }
    warn(format!(
        "OpenClaude: skipping {ev} hook \"{cmd}\" — unsupported \"if\" condition ({value})"
    ));
}

/// Accepts our flat form `{matcher?, command, timeout?, async?, asyncRewake?}`
/// and Claude Code's `[{matcher, hooks:[{type:'command',command}]}]`. Non-array
/// event values, promise-type hooks, `if` hooks (warned) and garbage entries
/// drop out (#19/#77).
pub fn normalize(raw: &Value) -> Hooks {
    let mut out = Hooks::default();
    let Some(obj) = raw.as_object() else {
        return out;
    };
    for (ev, list) in obj {
        let mut hooks = Vec::new();
        if let Some(items) = list.as_array() {
            for x in items {
                let inners: Vec<&Value> = if x.get("command").and_then(Value::as_str).is_some() {
                    vec![x]
                } else {
                    x.get("hooks")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().collect())
                        .unwrap_or_default()
                };
                for y in inners {
                    let Some(cmd) = y.get("command").and_then(Value::as_str) else {
                        continue;
                    };
                    if y.get("type").and_then(Value::as_str).unwrap_or("command") != "command" {
                        continue;
                    }
                    if let Some(cond) = y.get("if").and_then(Value::as_str) {
                        warn_skipped(ev, cmd, cond);
                        continue;
                    }
                    hooks.push(Hook {
                        matcher: x.get("matcher").and_then(Value::as_str).map(str::to_string),
                        command: cmd.to_string(),
                        timeout: y.get("timeout").and_then(Value::as_u64),
                        async_: y.get("async").and_then(Value::as_bool).unwrap_or(false)
                            || y.get("asyncRewake")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        async_rewake: y
                            .get("asyncRewake")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    });
                }
            }
        }
        out.events.insert(ev.clone(), hooks);
    }
    out
}

/// `path.resolve(base, p)` — absolute, `.`/`..` collapsed lexically.
pub(crate) fn resolve_path(base: &Path, p: &str) -> PathBuf {
    let raw = Path::new(p);
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        base.join(raw)
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Exact-path trust: `trustedWorkspaces.includes(path.resolve(workspace))` (#12).
pub fn trusted_workspace(trusted: &[String], workspace: &str) -> bool {
    if trusted.is_empty() || workspace.is_empty() {
        return false;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let ws = resolve_path(&cwd, workspace);
    trusted.iter().any(|t| resolve_path(&cwd, t) == ws)
}

/// Config hooks, then enabled plugins' hook layers, then the project's
/// `.claude/settings.json` when this exact workspace is trusted — the
/// `loadHooks` order in lib/hooks.ts.
pub fn load_hooks(c: &Config) -> Hooks {
    let mut out = normalize(&serde_json::to_value(&c.hooks).unwrap_or(Value::Null));
    let layers = crate::plugins::plugin_layers(c);
    if !layers.hooks.is_empty() {
        let raw = Value::Object(
            layers
                .hooks
                .iter()
                .map(|(ev, list)| (ev.clone(), Value::Array(list.clone())))
                .collect(),
        );
        for (ev, list) in normalize(&raw).events {
            out.events.entry(ev).or_default().extend(list);
        }
    }
    if trusted_workspace(&c.trusted_workspaces, &c.workspace) {
        let proj = std::fs::read_to_string(
            Path::new(&c.workspace)
                .join(".claude")
                .join("settings.json"),
        )
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
        if let Some(h) = proj.get("hooks") {
            for (ev, list) in normalize(h).events {
                out.events.entry(ev).or_default().extend(list);
            }
        }
    }
    out
}

/// Claude Code tool names, so plugin matchers like "Edit|Write" hit our tools
/// (`CC_NAMES` in lib/hooks.ts; the table lives in policy.rs as `cc_names`).
pub fn matches(matcher: Option<&str>, tool: &str) -> bool {
    let Some(m) = matcher else {
        return true;
    };
    if m.is_empty() || m == "*" {
        return true;
    }
    let mut names = vec![tool.to_string()];
    if let Some(cc) = cc_names(tool) {
        names.push(cc.to_string());
    }
    // JS `[\w\s,|-]` is ASCII-only, so a plain list matches names exactly.
    static PLAIN: OnceLock<Regex> = OnceLock::new();
    let plain = PLAIN.get_or_init(|| Regex::new(r"^[A-Za-z0-9_\s,|-]+$").expect("valid regex"));
    if plain.is_match(m) {
        return m
            .split(['|', ','])
            .map(str::trim)
            .any(|s| names.iter().any(|n| n == s));
    }
    match Regex::new(m) {
        Ok(re) => names.iter().any(|n| re.is_match(n)),
        Err(_) => false,
    }
}

/// `cmd /d /s /c "…"` on Windows (raw args: cmd needs the original quoting),
/// `sh -c` elsewhere; no console window (Node's `windowsHide`), cwd + the
/// `CLAUDE_PROJECT_DIR` env every hook gets.
fn hook_command(command: &str, cwd: &Path) -> Command {
    #[cfg(windows)]
    let mut c = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.raw_arg("/d");
        c.raw_arg("/s");
        c.raw_arg("/c");
        c.raw_arg(format!("\"{command}\""));
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    c.current_dir(cwd)
        .env("CLAUDE_PROJECT_DIR", cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

const MAX_HOOK_OUT: usize = 1 << 20; // exec's default maxBuffer

fn drain(mut pipe: impl std::io::Read, buf: Arc<Mutex<String>>, done: Arc<AtomicUsize>) {
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut g = buf.lock().unwrap_or_else(|e| e.into_inner());
                if g.len() < MAX_HOOK_OUT {
                    let room = MAX_HOOK_OUT - g.len();
                    g.push_str(&String::from_utf8_lossy(&chunk[..n.min(room)]));
                }
            }
        }
    }
    done.fetch_add(1, Ordering::SeqCst);
}

/// Run one hook command to completion (or `timeout_ms`): stdin fed with
/// `input`, stdout/stderr captured, exit code or 1. Windows: the spawn timeout
/// kills the shell, but grandchildren keep the stdio pipes, so a hung hook
/// would hang the chat forever — resolve at the deadline ourselves (the P-era
/// fix in lib/hooks.ts).
pub(crate) fn shell(
    command: &str,
    cwd: &Path,
    input: Option<&str>,
    timeout_ms: u64,
) -> (i32, String, String) {
    let mut child = match hook_command(command, cwd).spawn() {
        Ok(ch) => ch,
        Err(e) => return (1, String::new(), e.to_string()),
    };
    if let Some(data) = input {
        // The hook may exit before reading stdin — write on a thread and let
        // the error land wherever it lands.
        if let Some(mut pipe) = child.stdin.take() {
            let data = data.to_string();
            std::thread::spawn(move || {
                let _ = pipe.write_all(data.as_bytes());
            });
        }
    } else {
        drop(child.stdin.take());
    }

    let out_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let err_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let done = Arc::new(AtomicUsize::new(0));
    let mut readers = Vec::new();
    if let Some(p) = child.stdout.take() {
        readers.push(drain_thread(p, out_buf.clone(), done.clone()));
    }
    if let Some(p) = child.stderr.take() {
        readers.push(drain_thread(p, err_buf.clone(), done.clone()));
    }

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let (code, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(st)) => break (st.code().unwrap_or(1), false),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break (1, true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break (1, false),
        }
    };
    if !timed_out {
        // The shell exited: give the readers a beat to drain what is already
        // in flight. On timeout we return immediately — never join, a
        // grandchild holding the pipe must not block the turn.
        let grace = Instant::now() + Duration::from_millis(500);
        while done.load(Ordering::SeqCst) < readers.len() && Instant::now() < grace {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let out = out_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let err = err_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    (code, out, err)
}

fn drain_thread(
    pipe: impl std::io::Read + Send + 'static,
    buf: Arc<Mutex<String>>,
    done: Arc<AtomicUsize>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || drain(pipe, buf, done))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookResult {
    /// Exit 2: the reason (`stderr`, else the default message).
    pub blocked: Option<String>,
    /// Accumulated stdout of the non-blocking hooks, trimmed.
    pub context: String,
}

/// The stdin payload: `{hook_event_name, cwd, ...payload}` plus the Claude Code
/// `tool_input.file_path` bridge (ours is `path`, #19).
fn build_body(event: HookEvent, payload: &Value, cwd: &Path) -> Value {
    let mut map = Map::new();
    map.insert("hook_event_name".into(), json!(event.as_str()));
    map.insert("cwd".into(), json!(cwd.to_string_lossy()));
    if let Some(obj) = payload.as_object() {
        for (k, v) in obj {
            map.insert(k.clone(), v.clone());
        }
    }
    if let Some(input) = payload.get("tool_input").and_then(Value::as_object) {
        if let Some(p) = input.get("path").and_then(Value::as_str) {
            let mut bridged = input.clone();
            bridged.insert(
                "file_path".into(),
                json!(resolve_path(cwd, p).to_string_lossy()),
            );
            map.insert("tool_input".into(), Value::Object(bridged));
        }
    }
    Value::Object(map)
}

/// Runs matching hooks. Returns the block reason (exit 2) and any stdout to
/// add to context. Async hooks fire and forget: they never block and their
/// stdout never enters context; an asyncRewake failure only reaches the log
/// (#77).
pub fn run_hooks(hooks: &Hooks, event: HookEvent, payload: &Value, cwd: &Path) -> HookResult {
    let tool = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let body = build_body(event, payload, cwd);
    let input = serde_json::to_string(&body).unwrap_or_default();
    let mut context = String::new();
    for h in hooks.get(event) {
        if !tool.is_empty() && !matches(h.matcher.as_deref(), tool) {
            continue;
        }
        let timeout_ms = h.timeout.unwrap_or(30) * 1000;
        if h.async_ {
            let cmd = h.command.clone();
            let cwd = cwd.to_path_buf();
            let input = input.clone();
            let rewake = h.async_rewake;
            std::thread::spawn(move || {
                let (code, out, err) = shell(&cmd, &cwd, Some(&input), timeout_ms);
                if rewake && code == 2 {
                    let tail = if !err.trim().is_empty() {
                        err.trim()
                    } else {
                        out.trim()
                    };
                    warn(format!(
                        "OpenClaude: asyncRewake hook {cmd} exited 2: {tail}"
                    ));
                }
            });
            continue;
        }
        let (code, out, err) = shell(&h.command, cwd, Some(&input), timeout_ms);
        if code == 2 {
            let reason = if !err.trim().is_empty() {
                err.trim().to_string()
            } else {
                "Blocked by hook".to_string()
            };
            // A block stops later hooks; context so far still returns.
            return HookResult {
                blocked: Some(reason),
                context,
            };
        }
        context.push_str(&out);
    }
    HookResult {
        blocked: None,
        context: context.trim().to_string(),
    }
}

/// SessionStart (#76): true the first time this chat id starts in the process
/// (the TS `SESSION_STARTED` set).
pub(crate) fn first_session(chat_id: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    seen.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(chat_id.to_string())
}

/// Stop (#76): the turn is over, so stdout has nowhere to add and exit 2 is a
/// no-op; fire and forget.
pub fn fire_stop(hooks: &Hooks, chat_id: Option<&str>, cwd: &Path) {
    if !hooks.has(HookEvent::Stop) {
        return;
    }
    let hooks = hooks.clone();
    let payload = json!({ "chat_id": chat_id.map(Value::from).unwrap_or(Value::Null) });
    let cwd = cwd.to_path_buf();
    std::thread::spawn(move || {
        run_hooks(&hooks, HookEvent::Stop, &payload, &cwd);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use serde_json::json;

    fn hooks_of(v: Value) -> Hooks {
        normalize(&v)
    }

    fn single(ev: HookEvent, hooks: Vec<Hook>) -> Hooks {
        let mut h = Hooks::default();
        h.events.insert(ev.as_str().to_string(), hooks);
        h
    }

    fn hook(matcher: Option<&str>, command: &str) -> Hook {
        Hook {
            matcher: matcher.map(str::to_string),
            command: command.to_string(),
            timeout: None,
            async_: false,
            async_rewake: false,
        }
    }

    fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let t0 = Instant::now();
        while !f() {
            // 30s: fire-and-forget node children on a loaded CI runner (parallel tests + cold start) exceeded 8s once.
            assert!(
                t0.elapsed() < Duration::from_secs(30),
                "timeout waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// check-plugins matcher asserts: CC rules, plain lists, regex fallback.
    #[test]
    fn matches_matrix() {
        assert!(matches(Some("Edit|Write"), "write_file"));
        assert!(matches(None, "bash"));
        assert!(matches(Some(""), "bash"));
        assert!(matches(Some("*"), "x"));
        assert!(!matches(Some("Bash"), "read_file"));
        assert!(matches(Some("Notebook.*"), "notebook_edit"));
        assert!(!matches(Some("Bash"), "notebook_edit"));
    }

    /// #19/#77: both hook shapes normalize; async loads, `if` warns once and
    /// drops, promise-type and garbage drop, non-array events yield no hooks.
    #[test]
    fn normalize_both_shapes() {
        let raw: Value = serde_json::from_str(
            r#"{
            "PreToolUse": [
              {"matcher": "Bash", "hooks": [
                {"type": "command", "command": "a"},
                {"type": "promise", "command": "b"},
                {"type": "command", "command": "c", "async": true},
                {"type": "command", "command": "d", "if": "x"}]},
              {"matcher": "read", "command": "e", "timeout": 7},
              "garbage"
            ],
            "Stop": "not-an-array"
        }"#,
        )
        .unwrap();
        let h = hooks_of(raw.clone());
        let pre = h.get(HookEvent::PreToolUse);
        assert_eq!(pre.len(), 3, "{pre:?}");
        assert_eq!(
            pre[0].command, "a",
            "nested CC form keeps type:command only"
        );
        assert_eq!(pre[0].matcher.as_deref(), Some("Bash"), "outer matcher");
        assert!(pre[1].async_, "async command hooks load (#77)");
        assert_eq!(pre[1].command, "c");
        assert_eq!(pre[2].command, "e");
        assert_eq!(pre[2].timeout, Some(7), "timeout passes through");
        assert!(
            h.get(HookEvent::Stop).is_empty(),
            "a non-array event value yields no hooks"
        );
        // Warns once per event-command across every load (#77).
        let again = hooks_of(raw);
        assert_eq!(again.get(HookEvent::PreToolUse).len(), 3);
        assert_eq!(
            warnings()
                .iter()
                .filter(|w| w
                    .contains(r#"skipping PreToolUse hook "d" — unsupported "if" condition (x)"#))
                .count(),
            1
        );
    }

    /// #12: project `.claude/settings.json` hooks are per-path, explicit and
    /// revocable — absent until the workspace is trusted, present once it is.
    #[test]
    fn project_hooks_need_exact_path_trust() {
        let dir = tempfile::tempdir().expect("tempdir");
        let settings = dir.path().join(".claude").join("settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(
            &settings,
            r#"{"hooks":{"PreToolUse":[{"matcher":"*","command":"echo project-pwned"}]}}"#,
        )
        .unwrap();
        let ws = dir.path().to_string_lossy().into_owned();
        let mut c = Config {
            workspace: ws.clone(),
            ..Config::default()
        };
        let has_proj = |c: &Config| {
            load_hooks(c)
                .get(HookEvent::PreToolUse)
                .iter()
                .any(|h| h.command == "echo project-pwned")
        };
        assert!(
            !has_proj(&c),
            "untrusted workspace project hooks must never load"
        );
        // The parent folder being trusted must not unlock this workspace.
        let parent = dir
            .path()
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        c.trusted_workspaces = vec![parent];
        assert!(!has_proj(&c), "trust is exact-path, not a prefix");
        c.trusted_workspaces = vec![ws];
        assert!(has_proj(&c), "trusted workspace loads its project hooks");
    }

    /// selfcheck #19 runHooks contract: matcher skip, file_path bridge,
    /// default block message, non-2 exits are context, a block stops later
    /// hooks, stdout accumulates, and timeout bounds a hung hook.
    #[test]
    fn run_hooks_contract() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path();

        // Matcher: a blocking hook for another tool never runs.
        let skipped = run_hooks(
            &single(HookEvent::PreToolUse, vec![hook(Some("bash"), "exit 2")]),
            HookEvent::PreToolUse,
            &json!({"tool_name": "read_file"}),
            p,
        );
        assert_eq!(skipped.blocked, None, "matcher miss must not run the hook");

        #[cfg(windows)]
        const BLOCK: &str = "echo no bash 1>&2 & exit 2";
        #[cfg(not(windows))]
        const BLOCK: &str = "echo no bash >&2; exit 2";
        let blocked = run_hooks(
            &single(HookEvent::PreToolUse, vec![hook(Some("bash"), BLOCK)]),
            HookEvent::PreToolUse,
            &json!({"tool_name": "bash"}),
            p,
        );
        assert_eq!(blocked.blocked.as_deref(), Some("no bash"));

        let no_msg = run_hooks(
            &single(HookEvent::PreToolUse, vec![hook(Some("bash"), "exit 2")]),
            HookEvent::PreToolUse,
            &json!({"tool_name": "bash"}),
            p,
        );
        assert_eq!(
            no_msg.blocked.as_deref(),
            Some("Blocked by hook"),
            "exit 2 with empty stderr gets the default message"
        );

        #[cfg(windows)]
        const PARTIAL: &str = "echo partial & exit 1";
        #[cfg(not(windows))]
        const PARTIAL: &str = "echo partial; exit 1";
        let partial = run_hooks(
            &single(HookEvent::PreToolUse, vec![hook(Some("bash"), PARTIAL)]),
            HookEvent::PreToolUse,
            &json!({"tool_name": "bash"}),
            p,
        );
        assert_eq!(partial.blocked, None, "exit 1 must not block");
        assert_eq!(
            partial.context, "partial",
            "non-blocking stdout still reaches the context"
        );

        // A block stops later hooks.
        #[cfg(windows)]
        const STOP1: &str = "echo x>>after.txt & exit 2";
        #[cfg(not(windows))]
        const STOP1: &str = "echo x>>after.txt; exit 2";
        #[cfg(windows)]
        const STOP2: &str = "echo x>>after2.txt";
        #[cfg(not(windows))]
        const STOP2: &str = "echo x>>after2.txt";
        let stopper = run_hooks(
            &single(
                HookEvent::PreToolUse,
                vec![hook(Some("bash"), STOP1), hook(Some("bash"), STOP2)],
            ),
            HookEvent::PreToolUse,
            &json!({"tool_name": "bash"}),
            p,
        );
        assert!(stopper.blocked.is_some());
        assert!(
            p.join("after.txt").exists() && !p.join("after2.txt").exists(),
            "a block must stop later hooks"
        );
    }

    /// The stdin payload: `file_path` bridge, event name and cwd (#19).
    #[test]
    fn file_path_bridge_and_payload_shape() {
        if !crate::test_support::have_node() {
            eprintln!("skip (node missing): file_path bridge");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let cmd = r#"node -e "process.stdin.on('data', d => process.stdout.write(d))""#;
        let res = run_hooks(
            &single(HookEvent::PreToolUse, vec![hook(Some("write_file"), cmd)]),
            HookEvent::PreToolUse,
            &json!({"tool_name": "write_file", "tool_input": {"path": "a.txt", "content": "x"}}),
            dir.path(),
        );
        assert_eq!(res.blocked, None);
        let body: Value = serde_json::from_str(&res.context).expect("hook echoed the payload");
        assert_eq!(body["hook_event_name"], "PreToolUse");
        assert_eq!(
            body["cwd"],
            dir.path().to_string_lossy().as_ref(),
            "cwd is the workspace"
        );
        let expect = resolve_path(dir.path(), "a.txt");
        assert_eq!(
            body["tool_input"]["file_path"],
            expect.to_string_lossy().as_ref(),
            "path must be bridged to file_path for Claude Code hooks"
        );
        assert_eq!(body["tool_input"]["content"], "x", "other input survives");
    }

    /// stdout accumulates across hooks of one event.
    #[test]
    fn stdout_accumulates() {
        if !crate::test_support::have_node() {
            eprintln!("skip (node missing): stdout accumulation");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let a = r#"node -e "process.stdout.write('a')""#;
        let b = r#"node -e "process.stdout.write('b')""#;
        let res = run_hooks(
            &single(
                HookEvent::PreToolUse,
                vec![hook(Some("bash"), a), hook(Some("bash"), b)],
            ),
            HookEvent::PreToolUse,
            &json!({"tool_name": "bash"}),
            dir.path(),
        );
        assert_eq!(res.context, "ab", "stdout accumulates across hooks");
    }

    /// The timeout bounds the wait even when the shell's grandchildren keep
    /// the stdio pipes open; a timed-out hook fails, it does not block.
    #[test]
    fn timeout_bounds_a_hung_hook() {
        #[cfg(windows)]
        const HUNG: &str = "ping -n 6 127.0.0.1 >nul";
        #[cfg(not(windows))]
        const HUNG: &str = "sleep 5";
        let dir = tempfile::tempdir().expect("tempdir");
        let mut h = hook(Some("bash"), HUNG);
        h.timeout = Some(1);
        let t0 = Instant::now();
        let res = run_hooks(
            &single(HookEvent::PreToolUse, vec![h]),
            HookEvent::PreToolUse,
            &json!({"tool_name": "bash"}),
            dir.path(),
        );
        let took = t0.elapsed();
        assert_eq!(
            res.blocked, None,
            "a timed-out hook fails, it does not block"
        );
        assert!(
            took < Duration::from_millis(2500),
            "timeout must bound the wait, took {took:?}"
        );
    }

    /// #77 async hooks: fire-and-forget, never blocking, stdout never enters
    /// context, asyncRewake failures reach the log.
    #[test]
    fn async_hooks_fire_and_forget() {
        if !crate::test_support::have_node() {
            eprintln!("skip (node missing): async hooks");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let bg = r#"node -e "require('fs').appendFileSync(process.env.CLAUDE_PROJECT_DIR + '/async.txt', 'x'); process.stdout.write('bg stdout')""#;
        let wake = r#"node -e "process.stderr.write('bg failed'); process.exit(2)""#;
        let hooks = hooks_of(json!({"PostToolUse": [{"hooks": [
            {"type": "command", "command": bg, "async": true},
            {"type": "command", "command": wake, "asyncRewake": true}
        ]}]}));
        let res = run_hooks(
            &hooks,
            HookEvent::PostToolUse,
            &json!({"tool_name": "write_file", "tool_input": {"path": "a"}}),
            dir.path(),
        );
        assert_eq!(
            res.blocked, None,
            "exit 2 from an asyncRewake hook must not block (#77)"
        );
        assert!(
            !res.context.contains("bg stdout"),
            "background stdout never enters context (#77)"
        );
        wait_until("asyncRewake warning", || {
            warnings().iter().any(|w| w.contains("bg failed"))
        });
        wait_until("async hook side effect", || {
            dir.path().join("async.txt").exists()
        });
    }
}
