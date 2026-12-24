//! Tool registry — port of `lib/tools.ts` on top of P0's jail: walk/limits,
//! `clip()`, exact output formats, `fetchPublic` pinning (#71) and the SEARCH
//! map (brave/tavily fetch + DuckDuckGo HTML parse).
//!
//! Known gaps vs lib/tools.ts (see docs/rust-desktop-plan.md):
//! `notebook_edit`, `diagnostics` and `create_artifact` are not ported yet;
//! `WRITE_TOOLS` still names `notebook_edit` so the policy table stays exact.
//! `todo_write`, `ask_user` and `exit_plan_mode` are defined here and run by
//! agent.rs, which holds the way to the user. `skill`, `schedule_*` (P2), `task`,
//! `memory_*` and `mcp__*` (P3b) live in agent.rs as a dynamic layer over
//! this registry, not here.
//! Divergence: walk() sorts each directory's entries (readdir order is
//! OS-dependent), so list_files output is deterministic.

use crate::config::{Config, SearchProvider, SEARCH_PROVIDERS};
use crate::jail::{self, Addr, PublicError};
use crate::jobs;
use regex::{Regex, RegexBuilder};
use serde_json::Value;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The write tools, exactly as WRITE_TOOLS in lib/tools.ts (kill_job only
/// stops a job the agent started: never a write, #9).
pub const WRITE_TOOLS: [&str; 4] = ["write_file", "edit_file", "bash", "notebook_edit"];

const CLIP: usize = 20_000;
const BASH_TIMEOUT_MS: u64 = 120_000; // "Run a shell command in the workspace (120s timeout)"

/// `clip` in lib/tools.ts: truncate long tool output with a note.
pub fn clip(s: &str, n: usize) -> String {
    let total = s.chars().count();
    if total <= n {
        return s.to_string();
    }
    let head: String = s.chars().take(n).collect();
    format!("{head}\n…[truncated {} chars]", total - n)
}

// ---- list_files / grep walk ---------------------------------------------

const SKIP_DIRS: [&str; 3] = ["node_modules", ".git", ".next"];

/// TS `walk`: depth > 6 or more than 2000 files stops (the length check runs
/// per directory, like the TS early return), links and data-dir paths skipped,
/// paths relative to the workspace with `/` separators.
fn walk(dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    walk_at(dir, 0, out)
}

fn walk_at(dir: &Path, depth: usize, out: &mut Vec<String>) -> Result<(), String> {
    if depth > 6 || out.len() > 2000 {
        return Ok(());
    }
    let entries = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut entries: Vec<_> = entries
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        if entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
            continue; // links could point outside the jail
        }
        let f = entry.path();
        if jail::in_data(&f) {
            continue;
        }
        if f.is_dir() {
            walk_at(&f, depth + 1, out)?;
        } else {
            let rel = f.strip_prefix(jail::workspace()).unwrap_or(&f);
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

/// Glob (`*`/`**`/`?` over `/`-separated paths) vs plain substring, the way
/// list_files picks its matcher in lib/tools.ts.
fn glob_match(pattern: &str, path: &str) -> bool {
    let mut re = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    if chars.peek() == Some(&'/') {
                        chars.next();
                    }
                    re.push_str(".*");
                } else {
                    re.push_str("[^/]*");
                }
            }
            '?' => re.push_str("[^/]"),
            '.' | '+' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\' => {
                re.push('\\');
                re.push(c);
            }
            other => re.push(other),
        }
    }
    re.push('$');
    Regex::new(&re).is_ok_and(|r| r.is_match(path))
}

fn list_files(dir: &str, filter: Option<&str>) -> Result<String, String> {
    let root = jail::jail(dir).map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    walk(&root, &mut files)?;
    let matched: Vec<&str> = files
        .iter()
        .filter(|f| match filter {
            None => true,
            Some(flt) if flt.contains('*') || flt.contains('?') => glob_match(flt, f),
            Some(flt) => f.contains(flt),
        })
        .take(500)
        .map(String::as_str)
        .collect();
    if matched.is_empty() {
        Ok("No files".to_string())
    } else {
        Ok(matched.join("\n"))
    }
}

/// A count of at least 1. Models send it as text or `5.0`, and fill in null, 0
/// or "" for one they mean to leave out.
fn int(input: &Value, key: &str) -> Option<usize> {
    let v = input.get(key)?;
    let n: f64 = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())?;
    (n >= 1.0).then_some(n as usize)
}

/// A whole file when it fits, else as many whole lines as do, ending with how
/// to read on. `offset` is the 1-based first line.
fn read_file(path: &str, offset: Option<usize>, limit: Option<usize>) -> Result<String, String> {
    let f = jail::jail(path).map_err(|e| e.to_string())?;
    let bytes = std::fs::read(&f).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&bytes);
    let out = if path.ends_with(".ipynb") {
        render_notebook(&text)?
    } else {
        text.into_owned()
    };
    Ok(section(&out, offset.unwrap_or(1).max(1), limit))
}

fn section(text: &str, first: usize, limit: Option<usize>) -> String {
    if first == 1 && limit.is_none() && text.chars().count() <= CLIP {
        return text.to_string();
    }
    let lines: Vec<&str> = text
        .strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect();
    let total = lines.len();
    if first > total {
        return format!("File has {total} lines.");
    }
    let mut out = String::new();
    let mut used = 0;
    let mut last = first - 1; // the last line included, 1-based
    for line in lines[first - 1..]
        .iter()
        .take(limit.unwrap_or(total).max(1))
    {
        let n = line.chars().count();
        if used + n > CLIP && last >= first {
            break;
        }
        if last >= first {
            out.push('\n');
        }
        last += 1;
        if n > CLIP {
            // Only possible for the first line taken: it can't be split further.
            out.extend(line.chars().take(CLIP));
            out.push_str(&format!(
                "\n…[line {last} is {n} chars; only the first {CLIP} are shown]"
            ));
            break;
        }
        out.push_str(line);
        used += n + 1;
    }
    if last < total {
        out.push_str(&format!(
            "\n…[lines {first}-{last} of {total}; call read_file with offset={} to continue]",
            last + 1
        ));
    }
    out
}

fn grep(pattern: &str, dir: &str) -> Result<String, String> {
    let root = jail::jail(dir).map_err(|e| e.to_string())?;
    let re = RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    walk(&root, &mut files)?;
    let mut hits: Vec<String> = Vec::new();
    for f in &files {
        let full = jail::jail(f).map_err(|e| e.to_string())?;
        let Ok(bytes) = std::fs::read(&full) else {
            continue; // TS readFile(...).catch(() => '')
        };
        let text = String::from_utf8_lossy(&bytes);
        for (i, line) in text.split('\n').enumerate() {
            if hits.len() >= 200 {
                break;
            }
            if re.is_match(line) {
                hits.push(format!("{f}:{}: {}", i + 1, line.trim()));
            }
        }
        if hits.len() >= 200 {
            break;
        }
    }
    if hits.is_empty() {
        Ok("No matches".to_string())
    } else {
        Ok(hits.join("\n"))
    }
}

/// One writer at a time: chats sharing a folder run side by side, and an edit
/// reads the file before it rewrites it.
static WRITE: Mutex<()> = Mutex::new(());

fn write_file(path: &str, content: &str) -> Result<String, String> {
    let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let f = jail::jail(path).map_err(|e| e.to_string())?;
    if let Some(parent) = f.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&f, content).map_err(|e| e.to_string())?;
    Ok(format!("Wrote {} chars to {path}", content.chars().count()))
}

/// Exact-string replace: `old_string` must occur exactly once (the TS
/// `text.split(old_string).length - 1` count, empty needle included).
pub(crate) fn edited(bytes: &[u8], old: &str, new: &str) -> Result<String, String> {
    let text = String::from_utf8_lossy(bytes);
    let n = if old.is_empty() {
        text.chars().count()
    } else {
        text.matches(old).count()
    };
    if n != 1 {
        return Err(format!("old_string found {n} times; must be exactly 1"));
    }
    Ok(text.replacen(old, new, 1))
}

fn edit_file(path: &str, old: &str, new: &str) -> Result<String, String> {
    let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let f = jail::jail(path).map_err(|e| e.to_string())?;
    let bytes = std::fs::read(&f).map_err(|e| e.to_string())?;
    std::fs::write(&f, edited(&bytes, old, new)?).map_err(|e| e.to_string())?;
    Ok(format!("Edited {path}"))
}

// ---- questions, tasks and plans ------------------------------------------

/// `exit_plan_mode`'s two answers (app/page.tsx).
pub const PLAN_APPROVED: &str = "User approved the plan. Mode is now Auto-edit: implement it.";
pub const PLAN_REJECTED: &str = "User wants to keep planning. Ask what to change.";

/// The tools that need someone at the screen: offered beside `tool_defs` only
/// when the turn can ask (descriptions and schemas from lib/tools.ts).
pub fn question_tool_defs() -> Vec<crate::provider::ToolDef> {
    use serde_json::json;
    let def = |name: &'static str, description: &'static str, props: Value, key: &str| {
        crate::provider::ToolDef {
            name: name.into(),
            description: description.into(),
            parameters: json!({
                "type": "object",
                "properties": props,
                "required": [key],
                "additionalProperties": false
            }),
        }
    };
    vec![
        def(
            "todo_write",
            "Write the full task list for multi-step work (replaces the previous list). Keep exactly one item in_progress.",
            json!({ "todos": { "type": "array", "items": {
                "type": "object",
                "properties": {
                    "content": { "type": "string" },
                    "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                },
                "required": ["content", "status"],
                "additionalProperties": false
            } } }),
            "todos",
        ),
        crate::provider::ToolDef {
            name: "ask_user".into(),
            description: "Ask the user a multiple-choice question when blocked on their decision. The user may also type a custom answer.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" }, "minItems": 2, "maxItems": 4 }
                },
                "required": ["question", "options"],
                "additionalProperties": false
            }),
        },
        def(
            "exit_plan_mode",
            "In plan mode, present the finished plan (markdown) for approval. If approved, mode switches to Auto-edit and you may implement.",
            json!({ "plan": { "type": "string" } }),
            "plan",
        ),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Todo {
    pub content: String,
    pub status: String,
}

impl Todo {
    pub fn open(&self) -> bool {
        self.status != "completed"
    }
}

/// A `todo_write` call's list; `None` if the input is not one.
pub fn todo_list(input: &Value) -> Option<Vec<Todo>> {
    const STATUSES: [&str; 3] = ["pending", "in_progress", "completed"];
    serde_json::from_value(input.get("todos")?.clone())
        .ok()
        .filter(|l: &Vec<Todo>| l.iter().all(|t| STATUSES.contains(&t.status.as_str())))
}

/// `todo_write` keeps nothing: the UI shows the list from the call's input.
pub fn todo_result(input: &Value) -> Result<String, String> {
    let todos =
        todo_list(input).ok_or("Invalid input: todos must be a list of {content, status}")?;
    let done = todos.iter().filter(|t| !t.open()).count();
    Ok(format!("Task list updated ({done}/{} done).", todos.len()))
}

// ---- bash -----------------------------------------------------------------

/// How long the output pipes may stay open after the shell has ended.
const PIPE_GRACE: Duration = Duration::from_millis(500);

/// Wait up to `PIPE_GRACE` for the readers to reach the end of their pipes.
fn drained(readers: &[std::thread::JoinHandle<()>], cancel: &AtomicBool) -> bool {
    let end = Instant::now() + PIPE_GRACE;
    loop {
        if readers.iter().all(|r| r.is_finished()) {
            return true;
        }
        if Instant::now() >= end || cancel.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Run a command to completion (or `timeout_ms`): stdout and stderr captured
/// separately (Node `exec` buffers each), stdout first at composition time.
fn run_shell(
    command: &str,
    cwd: &Path,
    timeout_ms: u64,
    cancel: &AtomicBool,
) -> Result<(String, String, String), String> {
    let (mut child, tree) = jobs::spawn_tree(command, cwd).map_err(|e| e.to_string())?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let err_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let mut readers = Vec::new();
    if let Some(p) = stdout {
        let buf = out_buf.clone();
        readers.push(std::thread::spawn(move || drain_into(p, buf)));
    }
    if let Some(p) = stderr {
        let buf = err_buf.clone();
        readers.push(std::thread::spawn(move || drain_into(p, buf)));
    }

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let (exit, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(st)) => break (Some(st.code().unwrap_or(-1)), false),
            Ok(None) if Instant::now() >= deadline || cancel.load(Ordering::Relaxed) => {
                tree.kill(&mut child);
                let _ = child.wait();
                break (None, true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break (None, false),
        }
    };
    // A process the command left behind can hold the pipes open for good, so
    // the readers are never joined. Only Stop and the timeout end it: it may be
    // an app the command was asked to open.
    let done = drained(&readers, cancel);
    let left_running = !done && !timed_out && !cancel.load(Ordering::Relaxed);
    if done || left_running {
        tree.release();
    } else {
        tree.kill(&mut child);
        drained(&readers, cancel);
    }
    let out = out_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let err = err_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // TS suffix: `[exit N]` for a non-zero code, `[exit error]` when the
    // process was killed (timeout) or died without a code.
    let mut suffix = if timed_out || exit.is_none() {
        "\n[exit error]".to_string()
    } else if let Some(0) = exit {
        String::new()
    } else {
        format!("\n[exit {}]", exit.unwrap_or_default())
    };
    if left_running {
        suffix.push_str("\n[it left a process running; its later output is not shown. Use run_in_background to follow one]");
    }
    Ok((out, err, suffix))
}

fn drain_into(mut pipe: impl std::io::Read, buf: Arc<Mutex<String>>) {
    let mut chunk = [0u8; 8192];
    const MAX: usize = 4 << 20; // exec's maxBuffer; keep draining, stop storing
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut g = buf.lock().unwrap_or_else(|e| e.into_inner());
                if g.len() < MAX {
                    let room = MAX - g.len();
                    g.push_str(&String::from_utf8_lossy(&chunk[..n.min(room)]));
                }
            }
        }
    }
}

/// The bash tool body: 120s timeout, combined output clipped to 20000 chars.
/// Sets the flag when dropped: a stopped turn drops the tool call's future,
/// and the blocking thread behind it sees the flag and kills the command.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn run(command: &str, ws: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let (out, err, suffix) = run_shell(command, ws, BASH_TIMEOUT_MS, cancel)?;
    Ok(clip(&format!("{out}{err}{suffix}"), CLIP))
}

// ---- notebook rendering ---------------------------------------------------

fn join_src(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// `renderNotebook` in lib/tools.ts: `<cell N type>` blocks with sources and
/// outputs (`ename: evalue`, text, `text/plain`, else the data keys).
fn render_notebook(json_text: &str) -> Result<String, String> {
    let nb: Value = serde_json::from_str(json_text).map_err(|e| e.to_string())?;
    let cells = nb
        .get("cells")
        .and_then(Value::as_array)
        .ok_or_else(|| "notebook has no cells".to_string())?;
    let mut blocks = Vec::new();
    for (i, cell) in cells.iter().enumerate() {
        let cell_type = cell.get("cell_type").and_then(Value::as_str).unwrap_or("");
        let source = join_src(cell.get("source"));
        let mut outs = Vec::new();
        if let Some(outputs) = cell.get("outputs").and_then(Value::as_array) {
            for o in outputs {
                let rendered = if let Some(ename) = o.get("ename").and_then(Value::as_str) {
                    let evalue = o.get("evalue").and_then(Value::as_str).unwrap_or("");
                    format!("{ename}: {evalue}")
                } else {
                    let text = join_src(o.get("text"));
                    let plain = join_src(o.get("data").and_then(|d| d.get("text/plain")));
                    if !text.is_empty() {
                        text
                    } else if !plain.is_empty() {
                        plain
                    } else if let Some(data) = o.get("data").and_then(Value::as_object) {
                        format!("[{}]", data.keys().cloned().collect::<Vec<_>>().join(", "))
                    } else {
                        String::new()
                    }
                };
                if !rendered.is_empty() {
                    outs.push(rendered);
                }
            }
        }
        let mut block = format!("<cell {i} {cell_type}>\n{source}");
        if !outs.is_empty() {
            block.push_str(&format!("\n<output>\n{}\n</output>", outs.join("\n")));
        }
        block.push_str("\n</cell>");
        blocks.push(block);
    }
    Ok(blocks.join("\n"))
}

// ---- web_fetch pinning (#71) ---------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error(transparent)]
    Public(#[from] PublicError),
    #[error("Too many redirects")]
    Redirects,
    /// Request/redirect/decoding failures (TS surfaces these as fetch errors).
    #[error("{0}")]
    Http(String),
}

/// `requestPinned`: HTTP against a pre-validated address — the hostname still
/// drives the Host header and TLS SNI, only DNS is bypassed, so a rebinding
/// resolver can't swap in a private IP between check and connect (#71).
pub async fn request_pinned(
    u: &url::Url,
    addrs: &[Addr],
    headers: &[(&str, &str)],
) -> Result<reqwest::Response, FetchError> {
    let host = u
        .host_str()
        .ok_or_else(|| FetchError::Http("URL has no host".to_string()))?;
    let port = u.port_or_known_default().unwrap_or(80);
    let pins: Vec<SocketAddr> = addrs
        .iter()
        .filter_map(|a| {
            let ip: std::net::IpAddr = a.address.parse().ok()?;
            Some(SocketAddr::new(ip, port))
        })
        .collect();
    if pins.is_empty() {
        return Err(FetchError::Http("no address to pin".to_string()));
    }
    let client = reqwest::Client::builder()
        .resolve_to_addrs(host, &pins)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| FetchError::Http(e.to_string()))?;
    let mut req = client.get(u.clone());
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    req.send()
        .await
        .map_err(|e| FetchError::Http(e.to_string()))
}

/// `fetchPublic`: resolve+check once per hop, follow at most 6 redirects by
/// hand (each hop re-resolves and re-pins), never treat an HTTP error status
/// as a failure (TS returns the response body as-is).
pub async fn fetch_public(url: &str, headers: &[(&str, &str)]) -> Result<String, FetchError> {
    let mut url = url.to_string();
    for _ in 0..6 {
        // A DNS lookup blocks.
        let target = url.clone();
        let (u, addrs) = jail::blocking(move || jail::resolve_public(&target))
            .await
            .map_err(|e| FetchError::Http(e.to_string()))??;
        let res = request_pinned(&u, &addrs, headers).await?;
        if res.status().is_redirection() {
            if let Some(loc) = res.headers().get(reqwest::header::LOCATION) {
                let loc = loc.to_str().map_err(|e| FetchError::Http(e.to_string()))?;
                url = u
                    .join(loc)
                    .map_err(|e| FetchError::Http(e.to_string()))?
                    .to_string();
                continue;
            }
        }
        return res
            .text()
            .await
            .map_err(|e| FetchError::Http(e.to_string()));
    }
    Err(FetchError::Redirects)
}

fn strip_html(html: &str) -> String {
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    static STYLE: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    static WS: OnceLock<Regex> = OnceLock::new();
    let script = SCRIPT.get_or_init(|| Regex::new(r"(?is)<script[\s\S]*?</script>").expect("re"));
    let style = STYLE.get_or_init(|| Regex::new(r"(?is)<style[\s\S]*?</style>").expect("re"));
    let tag = TAG.get_or_init(|| Regex::new(r"(?s)<[^>]+>").expect("re"));
    let ws = WS.get_or_init(|| Regex::new(r"(?s)\s+").expect("re"));
    let no_style = style.replace_all(html, "");
    let no_code = script.replace_all(&no_style, "");
    let no_tags = tag.replace_all(&no_code, " ");
    ws.replace_all(&no_tags, " ").into_owned()
}

// ---- web_search (the SEARCH map) -----------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct Hit {
    title: String,
    url: String,
    snippet: Option<String>,
}

/// The `json()` helper: non-2xx is an error carrying just the status.
async fn checked_text(res: reqwest::Response) -> Result<String, String> {
    if !res.status().is_success() {
        return Err(format!("HTTP {}", res.status().as_u16()));
    }
    res.text().await.map_err(|e| e.to_string())
}

fn brave_hits(body: &str) -> Result<Vec<Hit>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    Ok(v.get("web")
        .and_then(|w| w.get("results"))
        .and_then(Value::as_array)
        .map(|rs| {
            rs.iter()
                .map(|r| Hit {
                    title: r.get("title").and_then(Value::as_str).unwrap_or("").into(),
                    url: r.get("url").and_then(Value::as_str).unwrap_or("").into(),
                    snippet: r
                        .get("description")
                        .and_then(Value::as_str)
                        .map(String::from),
                })
                .collect()
        })
        .unwrap_or_default())
}

fn tavily_hits(body: &str) -> Result<Vec<Hit>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    Ok(v.get("results")
        .and_then(Value::as_array)
        .map(|rs| {
            rs.iter()
                .map(|r| Hit {
                    title: r.get("title").and_then(Value::as_str).unwrap_or("").into(),
                    url: r.get("url").and_then(Value::as_str).unwrap_or("").into(),
                    snippet: r.get("content").and_then(Value::as_str).map(String::from),
                })
                .collect()
        })
        .unwrap_or_default())
}

fn ddg_hits(html: &str) -> Vec<Hit> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"class="result__a" href="([^"]+)"[^>]*>([\s\S]*?)</a>"#).expect("re")
    });
    re.captures_iter(html)
        .map(|c| {
            let raw = c.get(1).map(|m| m.as_str()).unwrap_or("");
            let title = strip_tags(c.get(2).map(|m| m.as_str()).unwrap_or(""));
            let base = url::Url::parse("https://duckduckgo.com").expect("static url");
            let url = base
                .join(raw)
                .ok()
                .and_then(|u| {
                    u.query_pairs()
                        .find(|(k, _)| k == "uddg")
                        .map(|(_, v)| v.into_owned())
                })
                .unwrap_or_else(|| raw.to_string());
            Hit {
                title,
                url,
                snippet: None,
            }
        })
        .collect()
}

fn strip_tags(s: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| Regex::new(r"<[^>]+>").expect("re"));
    tag.replace_all(s, "").into_owned()
}

fn ws_collapse(s: &str) -> String {
    static WS: OnceLock<Regex> = OnceLock::new();
    let ws = WS.get_or_init(|| Regex::new(r"\s+").expect("re"));
    ws.replace_all(s, " ").into_owned()
}

fn key_for(c: &Config, id: &str) -> String {
    c.keys
        .get(id)
        .and_then(|ks| ks.iter().find(|k| !k.is_empty()))
        .cloned()
        .unwrap_or_default()
}

/// `webSearch` in lib/tools.ts: preferred provider first (even without a key),
/// else every keyed provider, DuckDuckGo always last, duplicates dropped.
fn search_order(c: &Config) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    if c.search != SearchProvider::Auto {
        order.push(c.search.as_str().to_string());
    } else {
        for id in SEARCH_PROVIDERS {
            if !key_for(c, id).is_empty() {
                order.push(id.to_string());
            }
        }
    }
    order.push("duckduckgo".into());
    let mut seen: Vec<String> = Vec::new();
    for id in order {
        if !seen.contains(&id) {
            seen.push(id);
        }
    }
    seen
}

/// TS hit rendering: `title — url`, then a one-line snippet capped at 300 chars.
fn format_hits(hits: &[Hit]) -> String {
    hits.iter()
        .map(|h| {
            let mut line = format!("{} \u{2014} {}", h.title, h.url);
            if let Some(sn) = &h.snippet {
                let sn: String = ws_collapse(sn).chars().take(300).collect();
                line.push_str(&format!("\n  {sn}"));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `webSearch` in lib/tools.ts: first non-empty answer wins, otherwise
/// `web_search failed (…)`.
async fn web_search_with(query: &str, c: &Config) -> Result<String, String> {
    let seen = search_order(c);

    let client = reqwest::Client::new();
    let mut errors: Vec<String> = Vec::new();
    for id in seen {
        let key = key_for(c, &id);
        let result: Result<Vec<Hit>, String> = match id.as_str() {
            "brave" => {
                let mut u =
                    url::Url::parse("https://api.search.brave.com/res/v1/web/search").expect("url");
                u.query_pairs_mut()
                    .append_pair("count", "8")
                    .append_pair("q", query);
                match client
                    .get(u)
                    .header("Accept", "application/json")
                    .header("X-Subscription-Token", &key)
                    .send()
                    .await
                {
                    Ok(res) => checked_text(res).await.and_then(|b| brave_hits(&b)),
                    Err(e) => Err(e.to_string()),
                }
            }
            "tavily" => {
                let body = serde_json::json!({ "query": query, "max_results": 8 });
                match client
                    .post("https://api.tavily.com/search")
                    .header("Content-Type", "application/json")
                    .header("Authorization", format!("Bearer {key}"))
                    .json(&body)
                    .send()
                    .await
                {
                    Ok(res) => checked_text(res).await.and_then(|b| tavily_hits(&b)),
                    Err(e) => Err(e.to_string()),
                }
            }
            _ => {
                // Fallback: scrapes DuckDuckGo HTML, breaks when their markup changes.
                let mut u = url::Url::parse("https://html.duckduckgo.com/html/").expect("url");
                u.query_pairs_mut().append_pair("q", query);
                match client
                    .get(u)
                    .header("User-Agent", "Mozilla/5.0")
                    .send()
                    .await
                {
                    Ok(res) => checked_text(res).await.map(|b| ddg_hits(&b)),
                    Err(e) => Err(e.to_string()),
                }
            }
        };
        match result {
            Ok(hits) => {
                let hits: Vec<Hit> = hits.into_iter().take(8).collect();
                if hits.is_empty() && id != "duckduckgo" {
                    errors.push(format!("{id}: no results"));
                    continue;
                }
                let text = format_hits(&hits);
                return Ok(if text.is_empty() {
                    "No results".to_string()
                } else {
                    text
                });
            }
            Err(e) => errors.push(format!("{id}: {e}")),
        }
    }
    Err(format!("web_search failed ({})", errors.join("; ")))
}

async fn web_search(query: &str) -> Result<String, String> {
    let c = crate::config::load().map_err(|e| e.to_string())?;
    web_search_with(query, &c).await
}

// ---- registry -------------------------------------------------------------

/// The `tools` array sent to the model (descriptions verbatim from
/// lib/tools.ts; P1 cut tools are listed in the module doc).
pub fn tool_defs() -> Vec<crate::provider::ToolDef> {
    use serde_json::json;
    let obj = |props: Value, required: &[&str]| {
        json!({
            "type": "object",
            "properties": props,
            "required": required,
            "additionalProperties": false
        })
    };
    vec![
        crate::provider::ToolDef {
            name: "list_files".into(),
            description: "List files in the workspace (recursive). Optional filter: a glob like \"src/**/*.ts\" or a plain substring.".into(),
            parameters: obj(
                json!({
                    "dir": { "type": "string", "description": "Directory to list, relative to the workspace root (default \".\")" },
                    "filter": { "type": "string", "description": "Glob or substring to filter by" }
                }),
                &[],
            ),
        },
        crate::provider::ToolDef {
            name: "read_file".into(),
            description: "Read a text file from the workspace. Large files are returned in sections; use offset and limit to read more.".into(),
            parameters: obj(
                json!({
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "description": "First line to read, starting at 1" },
                    "limit": { "type": "integer", "description": "Number of lines to read" }
                }),
                &["path"],
            ),
        },
        crate::provider::ToolDef {
            name: "grep".into(),
            description: "Search file contents in the workspace with a regex. Returns path:line: text.".into(),
            parameters: obj(
                json!({
                    "pattern": { "type": "string" },
                    "dir": { "type": "string", "description": "Directory to search (default \".\")" }
                }),
                &["pattern"],
            ),
        },
        crate::provider::ToolDef {
            name: "write_file".into(),
            description: "Create or overwrite a file in the workspace.".into(),
            parameters: obj(
                json!({ "path": { "type": "string" }, "content": { "type": "string" } }),
                &["path", "content"],
            ),
        },
        crate::provider::ToolDef {
            name: "edit_file".into(),
            description: "Replace an exact, unique string in a file.".into(),
            parameters: obj(
                json!({
                    "path": { "type": "string" },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" }
                }),
                &["path", "old_string", "new_string"],
            ),
        },
        crate::provider::ToolDef {
            name: "bash".into(),
            description: "Run a shell command in the workspace (120s timeout). Set run_in_background for servers/watchers/long builds; then read output with bash_output.".into(),
            parameters: obj(
                json!({
                    "command": { "type": "string" },
                    "run_in_background": { "type": "boolean" }
                }),
                &["command"],
            ),
        },
        crate::provider::ToolDef {
            name: "bash_output".into(),
            description: "Read new output from a background job since the last read, plus its status. Optional regex filter on lines.".into(),
            parameters: obj(
                json!({
                    "id": { "type": "string" },
                    "filter": { "type": "string" }
                }),
                &["id"],
            ),
        },
        crate::provider::ToolDef {
            name: "kill_job".into(),
            description: "Stop a background job.".into(),
            parameters: obj(json!({ "id": { "type": "string" } }), &["id"]),
        },
        crate::provider::ToolDef {
            name: "web_fetch".into(),
            description: "Fetch a URL and return its text content (HTML stripped).".into(),
            parameters: obj(json!({ "url": { "type": "string", "format": "uri" } }), &["url"]),
        },
        crate::provider::ToolDef {
            name: "web_search".into(),
            description: "Search the web. Returns titles and URLs.".into(),
            parameters: obj(json!({ "query": { "type": "string" } }), &["query"]),
        },
    ]
}

fn file_tool(name: &str, input: &Value) -> Result<String, String> {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    let dir = || input.get("dir").and_then(Value::as_str).unwrap_or(".");
    match name {
        "list_files" => list_files(dir(), input.get("filter").and_then(Value::as_str)),
        "read_file" => read_file(s("path"), int(input, "offset"), int(input, "limit")),
        "grep" => grep(s("pattern"), dir()),
        "write_file" => write_file(s("path"), s("content")),
        "edit_file" => edit_file(s("path"), s("old_string"), s("new_string")),
        other => Err(format!("Unknown tool: {other}")),
    }
}

/// Execute one tool call. Errors are returned as the tool result text (the
/// model sees them, like the AI SDK's error results).
pub async fn execute(name: &str, input: &Value) -> Result<String, String> {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    match name {
        "list_files" | "read_file" | "grep" | "write_file" | "edit_file" => {
            let (name, input) = (name.to_string(), input.clone());
            jail::blocking(move || file_tool(&name, &input))
                .await
                .map_err(|e| e.to_string())?
        }
        "bash" => {
            let bg = input
                .get("run_in_background")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if bg {
                let id = jobs::start_job(s("command"), &jail::workspace());
                Ok(format!("Started {id}. Read output with bash_output."))
            } else {
                // The cwd must be resolved on this task: the jail's workspace
                // is thread-local, spawn_blocking runs elsewhere.
                let ws = jail::workspace();
                let command = s("command").to_string();
                let guard = CancelOnDrop(Arc::default());
                let cancel = Arc::clone(&guard.0);
                tokio::task::spawn_blocking(move || run(&command, &ws, &cancel))
                    .await
                    .map_err(|e| e.to_string())?
            }
        }
        "bash_output" => jobs::read_job(s("id"), input.get("filter").and_then(Value::as_str)),
        "kill_job" => jobs::kill_job(s("id")),
        "web_fetch" => {
            let body = fetch_public(s("url"), &[("User-Agent", "OpenClaude/0.1")])
                .await
                .map_err(|e| e.to_string())?;
            Ok(clip(&strip_html(&body), CLIP))
        }
        "web_search" => web_search(s("query")).await,
        other => Err(format!("Unknown tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn setup() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        jail::set_workspace(&dir.path().to_string_lossy());
        dir
    }

    /// Two chats can work in one folder: an edit must not be lost to another
    /// that read the file at the same time.
    #[test]
    fn concurrent_edits_lose_nothing() {
        let dir = setup();
        let ws = dir.path().to_string_lossy().into_owned();
        let marks: String = (0..160).map(|i| format!("<{i}>\n")).collect();
        std::fs::write(dir.path().join("a.txt"), marks + &"x\n".repeat(20_000)).unwrap();
        std::thread::scope(|s| {
            for t in 0..8 {
                let ws = &ws;
                s.spawn(move || {
                    jail::set_workspace(ws);
                    for i in (t..160).step_by(8) {
                        edit_file("a.txt", &format!("<{i}>"), "done").unwrap();
                    }
                });
            }
        });
        let text = std::fs::read_to_string(dir.path().join("a.txt")).unwrap();
        assert_eq!(text.matches("done").count(), 160);
    }

    #[test]
    fn edit_file_requires_a_unique_match() {
        let dir = setup();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, "hello world").unwrap();

        assert_eq!(
            edit_file("a.txt", "world", "there").unwrap(),
            "Edited a.txt"
        );
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "hello there",
            "exactly one replacement"
        );

        // 0 and 2 occurrences both refuse, with the TS message.
        let e = edit_file("a.txt", "zebra", "x").unwrap_err();
        assert_eq!(e, "old_string found 0 times; must be exactly 1");
        let e = edit_file("a.txt", "l", "x").unwrap_err();
        assert_eq!(e, "old_string found 2 times; must be exactly 1");
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "hello there",
            "a refused edit never writes"
        );
        // Missing file: the io error surfaces.
        assert!(edit_file("nope.txt", "a", "b").is_err());
        // Outside the jail.
        assert!(edit_file("../escape.txt", "a", "b")
            .unwrap_err()
            .contains("outside workspace"));
    }

    #[test]
    fn write_read_roundtrip_and_clip() {
        let _dir = setup();
        let hello = "héllo wörld";
        assert_eq!(
            write_file("sub/deep/x.txt", hello).unwrap(),
            format!("Wrote {} chars to sub/deep/x.txt", hello.chars().count())
        );
        assert_eq!(read_file("sub/deep/x.txt", None, None).unwrap(), hello);

        // Overwrite + create parents.
        write_file("sub/deep/x.txt", "new").unwrap();
        assert_eq!(read_file("sub/deep/x.txt", None, None).unwrap(), "new");

        // clip: 20000 chars, then the TS truncation note.
        let big = "a".repeat(CLIP + 50);
        let clipped = clip(&big, CLIP);
        assert_eq!(
            clipped,
            format!("{}\n…[truncated 50 chars]", "a".repeat(CLIP))
        );
        assert_eq!(clip("short", CLIP), "short");
        assert!(read_file("missing.txt", None, None).is_err());
        assert!(read_file("../escape.txt", None, None)
            .unwrap_err()
            .contains("outside workspace"));
    }

    /// renderNotebook port: cells, sources as array or string, every output
    /// shape (error, text, text/plain, bare data keys).
    #[test]
    fn notebook_rendering() {
        let nb = r##"{"cells":[
            {"cell_type":"code","source":["print(1)\n","print(2)"],"outputs":[
                {"text":["1\n","2\n"]},
                {"data":{"text/plain":["<IP>"],"image/png":"..."}},
                {"data":{"image/png":"..."}},
                {"ename":"ValueError","evalue":"boom"}]},
            {"cell_type":"markdown","source":"# Title"},
            {"cell_type":"code","source":[],"outputs":[]}
        ]}"##;
        let out = render_notebook(nb).unwrap();
        // Divergence-free quirks of the TS chain: join_src keeps the output's
        // trailing \n before outs.join adds its separator, and text/plain wins
        // over the `[keys]` form (which only shows when data has no text/plain).
        assert_eq!(
            out,
            "<cell 0 code>\nprint(1)\nprint(2)\n<output>\n1\n2\n\n<IP>\n[image/png]\nValueError: boom\n</output>\n</cell>\n\
             <cell 1 markdown>\n# Title\n</cell>\n\
             <cell 2 code>\n\n</cell>"
        );
        assert!(render_notebook("not json").is_err());
        assert!(render_notebook("{}").is_err());
    }

    #[test]
    fn list_files_walk_limits_and_filters() {
        let dir = setup();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        std::fs::write(root.join("src/nested/deep.rs"), "").unwrap();
        std::fs::write(root.join("README.md"), "").unwrap();
        std::fs::write(root.join("node_modules/pkg/skip.rs"), "").unwrap();

        let all = list_files(".", None).unwrap();
        assert!(all.contains("src/main.rs"), "{all}");
        assert!(all.contains("src/nested/deep.rs"), "{all}");
        assert!(all.contains("README.md"), "{all}");
        assert!(!all.contains("node_modules"), "node_modules skipped: {all}");

        let globbed = list_files(".", Some("src/**/*.rs")).unwrap();
        assert!(globbed.contains("src/main.rs"), "{globbed}");
        assert!(globbed.contains("src/nested/deep.rs"), "{globbed}");
        assert!(!globbed.contains("README.md"), "{globbed}");
        let plain = list_files(".", Some("main")).unwrap();
        assert!(
            plain.contains("src/main.rs") && !plain.contains("lib.rs"),
            "{plain}"
        );
        assert_eq!(
            list_files(".", Some("nothing-matches")).unwrap(),
            "No files"
        );
        assert_eq!(list_files(".", Some("")).unwrap().lines().count(), 4);

        // Depth limit: files past depth 6 never appear (TS `depth > 6`).
        let deep = root.join("a/b/c/d/e/f/g");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("too-deep.txt"), "").unwrap();
        let all = list_files(".", None).unwrap();
        assert!(
            !all.contains("too-deep.txt"),
            "depth 7 must be skipped: {all}"
        );

        // File-count limit: checked per directory, so a big directory fills the
        // budget and later directories are skipped (TS early return). Walk
        // entries are sorted, so `aaa` deterministically precedes `zzz`.
        std::fs::create_dir_all(root.join("aaa")).unwrap();
        for i in 0..2001 {
            std::fs::write(root.join("aaa").join(format!("f{i}.txt")), "").unwrap();
        }
        std::fs::create_dir_all(root.join("zzz")).unwrap();
        std::fs::write(root.join("zzz/last.txt"), "").unwrap();
        let all = list_files(".", None).unwrap();
        assert!(
            !all.contains("zzz/last.txt"),
            "walk must stop after 2000 files: {}",
            all.lines().count()
        );

        assert!(list_files("..", None)
            .unwrap_err()
            .contains("outside workspace"));
    }

    #[test]
    fn grep_format_and_caps() {
        let _dir = setup();
        let root = jail::workspace();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "fn main() {}\n// TODO later\n").unwrap();
        std::fs::write(root.join("src/b.rs"), "todo!()\n").unwrap();
        std::fs::write(root.join("README.md"), "nothing here\n").unwrap();

        let hits = grep("todo", ".").unwrap();
        assert!(hits.contains("src/a.rs:2: // TODO later"), "{hits}"); // case-insensitive, trimmed
        assert!(hits.contains("src/b.rs:1: todo!()"), "{hits}");
        assert!(!hits.contains("README"), "{hits}");
        assert_eq!(grep("nomatch", ".").unwrap(), "No matches");
        assert!(
            grep("(", ".").unwrap_err().contains("regex"),
            "bad pattern surfaces"
        );

        // 200-hit cap.
        let big: String = (0..300).map(|i| format!("needle {i}\n")).collect();
        std::fs::write(root.join("big.txt"), big).unwrap();
        let capped = grep("needle", ".").unwrap();
        assert_eq!(capped.lines().count(), 200, "cap at 200 hits");
    }

    #[test]
    fn bash_foreground_output_and_suffix() {
        let _dir = setup();
        let (out, _, suffix) = run_shell(
            "echo hello-bash",
            &jail::workspace(),
            10_000,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(out.contains("hello-bash"), "{out}");
        assert_eq!(suffix, "");

        // Non-zero exit carries `[exit N]` like the TS exec callback.
        let (_, _, suffix) = run_shell(
            "exit 3",
            &jail::workspace(),
            10_000,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(suffix, "\n[exit 3]");

        // Timeout kills the child and reports `[exit error]`.
        #[cfg(windows)]
        let cmd = "ping -n 11 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let cmd = "sleep 11";
        let (_, _, suffix) =
            run_shell(cmd, &jail::workspace(), 300, &AtomicBool::new(false)).unwrap();
        assert_eq!(suffix, "\n[exit error]");
        // A failing command still exits cleanly (stderr carries the message).
        assert!(run_shell(
            "definitely-not-a-command-xyz",
            &jail::workspace(),
            10_000,
            &AtomicBool::new(false)
        )
        .is_ok());
    }

    fn timed(command: &str, timeout_ms: u64) -> (String, Duration) {
        let start = Instant::now();
        let never = AtomicBool::new(false);
        let (out, err, suffix) =
            run_shell(command, &jail::workspace(), timeout_ms, &never).unwrap();
        (format!("{out}{err}{suffix}"), start.elapsed())
    }

    /// A child left holding the output pipe must not hang the tool (#138).
    #[test]
    fn a_leftover_child_does_not_hang_the_command() {
        let _dir = setup();
        #[cfg(windows)]
        let command = "start /b ping -n 60 127.0.0.1 & echo done";
        #[cfg(not(windows))]
        let command = "sleep 60 & echo done";
        let (out, took) = timed(command, 30_000);
        assert!(out.contains("done"), "{out}");
        assert!(out.contains("run_in_background"), "{out}");
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    /// The timeout ends the whole tree, so its pipes close.
    #[test]
    fn a_timeout_ends_grandchildren() {
        let _dir = setup();
        #[cfg(windows)]
        let command = "start /b ping -n 60 127.0.0.1 & ping -n 60 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let command = "sleep 60 & sleep 60";
        let (out, took) = timed(command, 300);
        assert!(out.ends_with("[exit error]"), "{out}");
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    /// It may be an app the command opened, whether or not it kept the pipes.
    #[cfg(unix)]
    #[test]
    fn a_detached_child_outlives_the_command() {
        let dir = setup();
        for (i, to) in [">/dev/null 2>&1", ""].into_iter().enumerate() {
            timed(&format!("(sleep 1; echo x > late{i}) {to} &"), 10_000);
            let late = jail::workspace().join(format!("late{i}"));
            let end = Instant::now() + Duration::from_secs(10);
            while !late.exists() {
                assert!(Instant::now() < end, "the child was ended");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        drop(dir);
    }

    /// fetchPublic #8: private/loopback targets are refused before any dial.
    #[tokio::test]
    async fn fetch_public_refuses_private_targets() {
        for u in [
            "http://127.0.0.1:3000/api/config",
            "http://localhost/",
            "http://[::1]/",
            "http://169.254.169.254/latest",
            "http://10.0.0.1/",
            "http://2130706433/",
            "file:///etc/passwd",
        ] {
            let e = fetch_public(u, &[]).await.expect_err(u).to_string();
            assert!(
                e.contains("private or loopback") || e.contains("Only http"),
                "{u}: {e}"
            );
        }
    }

    /// One raw-HTTP server helper: reads one request, hands the head to the
    /// callback, writes its answer, closes.
    fn serve_once(
        listener: std::net::TcpListener,
        reply: impl Fn(&str) -> String + Send + 'static,
    ) {
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n) = s.read(&mut tmp) else { break };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let resp = reply(&head);
                let _ = std::io::Write::write_all(&mut s, resp.as_bytes());
                let _ = s.shutdown(std::net::Shutdown::Write);
            }
        });
    }

    fn host_of(head: &str) -> String {
        head.lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("host")
                    .then(|| v.trim().to_string())
            })
            .unwrap_or_default()
    }

    /// #71: the checked address is pinned for the connection — a hostname that
    /// doesn't resolve still reaches the pinned IP, and the hostname survives
    /// as the Host header. (check-jail.mjs's requestPinned assert.)
    #[tokio::test]
    async fn request_pinned_connects_to_the_checked_address() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        serve_once(listener, move |head| {
            seen2.lock().unwrap().push(host_of(head));
            "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\npinned".to_string()
        });

        // oc-pin-test.invalid does not resolve: only the pin can get us there.
        let u = url::Url::parse(&format!("http://oc-pin-test.invalid:{port}/")).unwrap();
        let addrs = vec![Addr {
            address: "127.0.0.1".into(),
            family: 4,
        }];
        let res = request_pinned(&u, &addrs, &[])
            .await
            .expect("pinned connect");
        assert_eq!(res.status().as_u16(), 200);
        assert_eq!(res.text().await.unwrap(), "pinned");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![format!("oc-pin-test.invalid:{port}")],
            "hostname survives as the Host header"
        );
    }

    /// fetchPublic's manual redirect loop (≤6 hops, re-resolving each hop) is
    /// not covered offline: every hop goes through resolve_public, which
    /// refuses loopback and needs real DNS for hostnames — see the pin test
    /// above for the per-hop connection path.

    #[test]
    fn search_response_parsing() {
        let html = r#"
            <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fx&amp;rut=abc">Example <b>Title</b></a>
            <a class="result__a" href="https://plain.example/y">Plain</a>"#;
        let hits = ddg_hits(html);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Example Title");
        assert_eq!(hits[0].url, "https://example.com/x");
        assert_eq!(hits[1].url, "https://plain.example/y");
        assert!(hits.iter().all(|h| h.snippet.is_none()));

        let brave = brave_hits(
            r#"{"web":{"results":[{"title":"T","url":"http://a/","description":"D"}]}}"#,
        )
        .unwrap();
        assert_eq!(
            brave,
            vec![Hit {
                title: "T".into(),
                url: "http://a/".into(),
                snippet: Some("D".into())
            }]
        );
        assert!(brave_hits("{}").unwrap().is_empty());
        assert!(brave_hits("nope").is_err());

        let tavily =
            tavily_hits(r#"{"results":[{"title":"T","url":"http://a/","content":"C"}]}"#).unwrap();
        assert_eq!(tavily[0].snippet.as_deref(), Some("C"));
        assert!(tavily_hits("{}").unwrap().is_empty());

        // No keys: brave/tavily are never even tried (web_search_with would go
        // straight to DuckDuckGo).
        let c = Config::default();
        assert!(key_for(&c, "brave").is_empty());
    }

    /// selfcheck's webSearch matrix, minus the network: which providers are
    /// tried in which order.
    #[test]
    fn search_order_matrix() {
        let mut c = Config::default(); // auto, no keys
        assert_eq!(search_order(&c), vec!["duckduckgo"]);

        c.keys.insert("brave".into(), vec!["k".into()]);
        assert_eq!(search_order(&c), vec!["brave", "duckduckgo"]);
        c.keys.insert("tavily".into(), vec!["t".into()]);
        assert_eq!(search_order(&c), vec!["brave", "tavily", "duckduckgo"]);

        // An explicit provider is tried first even without a key, and
        // DuckDuckGo stays the fallback.
        c.search = SearchProvider::Tavily;
        assert_eq!(search_order(&c), vec!["tavily", "duckduckgo"]);
        c.search = SearchProvider::Duckduckgo;
        assert_eq!(search_order(&c), vec!["duckduckgo"], "deduped");
        c.search = SearchProvider::Brave;
        c.keys.shift_remove("brave");
        assert_eq!(search_order(&c), vec!["brave", "duckduckgo"]);
    }

    /// TS `${title} — ${url}` + one-line snippet capped at 300 chars.
    #[test]
    fn hit_format_matches_ts() {
        let hits = vec![Hit {
            title: "B".into(),
            url: "https://b.dev".into(),
            snippet: Some("snip".into()),
        }];
        assert_eq!(format_hits(&hits), "B \u{2014} https://b.dev\n  snip");
        assert_eq!(
            format_hits(&[Hit {
                title: "T".into(),
                url: "https://t.dev".into(),
                snippet: None,
            }]),
            "T \u{2014} https://t.dev"
        );
        // Whitespace collapses, then the cap applies.
        let long = Hit {
            title: "L".into(),
            url: "https://l.dev".into(),
            snippet: Some(format!("a\n  b {}", "x".repeat(400))),
        };
        let out = format_hits(&[long]);
        let second = out.lines().nth(1).expect("snippet line");
        assert!(second.starts_with("  a b x"), "{second}");
        assert!(
            second.chars().count() <= 2 + 300,
            "{}",
            second.chars().count()
        );
        assert_eq!(format_hits(&[]), "");
    }

    /// Stop drops the tool call's future: the command must end with it
    /// instead of running on in the background.
    #[tokio::test]
    async fn dropped_bash_call_kills_the_command() {
        let dir = tempfile::tempdir().unwrap();
        jail::set_workspace(&dir.path().to_string_lossy());
        let command = if cfg!(windows) {
            "ping -n 4 127.0.0.1 >NUL & echo x> marker.txt"
        } else {
            "sleep 3; echo x > marker.txt"
        };
        let input = serde_json::json!({ "command": command });
        let call = execute("bash", &input);
        assert!(tokio::time::timeout(Duration::from_millis(500), call)
            .await
            .is_err());
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!dir.path().join("marker.txt").exists());
    }

    #[tokio::test]
    async fn read_file_sections() {
        let dir = tempfile::tempdir().unwrap();
        jail::set_workspace(&dir.path().to_string_lossy());
        let read = |input: Value| async move { execute("read_file", &input).await.unwrap() };
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();

        write("small.txt", "a\nb\nc\nd\ne\n");
        assert_eq!(
            read(serde_json::json!({"path": "small.txt"})).await,
            "a\nb\nc\nd\ne\n"
        );
        assert_eq!(
            read(serde_json::json!({"path": "small.txt", "offset": 3, "limit": 2})).await,
            "c\nd\n…[lines 3-4 of 5; call read_file with offset=5 to continue]"
        );
        assert_eq!(
            read(serde_json::json!({"path": "small.txt", "offset": "5"})).await,
            "e"
        );
        assert_eq!(
            read(serde_json::json!({"path": "small.txt", "offset": 9})).await,
            "File has 5 lines."
        );

        // Models fill optional arguments with all sorts.
        for whole in [
            serde_json::json!({"path": "small.txt", "offset": null, "limit": null}),
            serde_json::json!({"path": "small.txt", "offset": 0, "limit": 0}),
            serde_json::json!({"path": "small.txt", "offset": -1, "limit": ""}),
        ] {
            assert_eq!(read(whole).await, "a\nb\nc\nd\ne\n");
        }
        assert_eq!(
            read(serde_json::json!({"path": "small.txt", "offset": 5.0})).await,
            "e"
        );

        // Following the offsets reaches every line once.
        let lines: Vec<String> = (1..=3000).map(|n| format!("line {n} é")).collect();
        write("big.txt", &lines.join("\n"));
        let (mut got, mut offset, mut calls) = (Vec::new(), 1, 0);
        loop {
            calls += 1;
            assert!(calls < 20, "never ends");
            let out = read(serde_json::json!({"path": "big.txt", "offset": offset})).await;
            assert!(out.chars().count() < 20_200);
            let (body, next) = match out.split_once("\n…[lines ") {
                Some((b, note)) => {
                    let n = note.split("offset=").nth(1).unwrap();
                    (b.to_string(), n.split(' ').next().unwrap().parse().unwrap())
                }
                None => (out, 0),
            };
            got.extend(body.split('\n').map(String::from));
            if next == 0 {
                break;
            }
            offset = next;
        }
        assert_eq!(got, lines);

        // One huge line is cut and said so, and the rest stays reachable.
        write("min.js", &format!("{}\nend", "x".repeat(50_000)));
        let out = read(serde_json::json!({"path": "min.js"})).await;
        assert!(out.contains("[line 1 is 50000 chars; only the first 20000 are shown]"));
        assert!(out.ends_with("offset=2 to continue]"));
    }
}
