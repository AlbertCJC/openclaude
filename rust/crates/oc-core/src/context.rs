//! `lib/context.ts` port — keeps each request inside the model's context
//! window: `[rolling summary of older turns] + [older turns with clipped tool
//! outputs] + [last KEEP_TURNS turns verbatim]`. Same prompts (the compact
//! prompt lives verbatim in `commands::COMPACT_PROMPT`), same window math,
//! same OVERFLOW regex.
//!
//! Memory extraction seam: compaction hands durable facts to a `MemorySink`
//! (default: no-op). P3b provides the real implementation —
//! `memory::StoreSink` — which this module only calls through the trait.

use crate::commands::COMPACT_PROMPT;
use crate::config::{effective_window, Config};
use crate::history::{save_chat, Chat};
use crate::hooks::{load_hooks, run_hooks, HookEvent};
use crate::jail;
use crate::provider::Msg;
use crate::tools;
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::agent::BoxFuture;

pub const COMPACT_AT: f64 = 0.75;
pub const KEEP_TURNS: usize = 4;
const OLD_TOOL_CHARS: usize = 1500;

/// `KINDS` in lib/memory.ts — storage is the parallel branch's; compaction
/// only classifies the facts it extracted.
pub const KINDS: [&str; 4] = ["fact", "decision", "preference", "todo"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub kind: String,
    pub text: String,
}

/// Compaction's output hook for long-term memory. Default: no-op.
/// A sink for durable facts found during compaction. `Send` so the GUI can
/// drive `fit_context` on a spawned task.
pub trait MemorySink: Send {
    fn reconcile(&mut self, facts: &[Fact], workspace: &str, chat_id: Option<&str>);
}

/// The default sink: extraction happens, nothing is stored (P3/parallel branch).
pub struct NoopSink;
impl MemorySink for NoopSink {
    fn reconcile(&mut self, _facts: &[Fact], _workspace: &str, _chat_id: Option<&str>) {}
}

/// One transcript entry: the engine message plus its chat-file id (the TS
/// UIMessage `id` that `summaryUpTo` points at).
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub msg: Msg,
}

impl Entry {
    pub fn new(id: impl Into<String>, msg: Msg) -> Self {
        Entry { id: id.into(), msg }
    }

    pub fn user(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self::new(
            id,
            Msg::User {
                content: text.into(),
            },
        )
    }

    pub fn assistant(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self::new(
            id,
            Msg::Assistant {
                content: Some(text.into()),
                tool_calls: Vec::new(),
            },
        )
    }
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("constant regex")
}

/// `tokens`: chars/4; the learned per-chat overhead absorbs the error.
pub fn tokens(chars: usize) -> u64 {
    chars.div_ceil(4) as u64
}

/// Full text of everything `stash` has shortened, oldest first, for the
/// `read_output` tool. Every request shortens again from the full transcript,
/// which refreshes the entries, so nothing needs to be on disk.
static OUTPUTS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
const OUTPUT_BYTES: usize = 64_000_000;
/// Characters `read_output` returns at a time.
const SECTION: usize = 6000;

/// `clip` for what the model sees, with an id it can reopen. Text that already
/// carries a note is left alone: its id names the original.
fn stash(s: &str, why: &str) -> String {
    static NOTE: OnceLock<Regex> = OnceLock::new();
    static SEED: OnceLock<RandomState> = OnceLock::new();
    let note = NOTE.get_or_init(|| {
        re(r"\n…\[\d+ chars trimmed[^\]]*; full text: read_output id=[0-9a-f]{16}\]$")
    });
    if s.len() <= OLD_TOOL_CHARS || (s.len() < OLD_TOOL_CHARS + 200 && note.is_match(s)) {
        return s.to_string();
    }
    let id = format!("{:016x}", SEED.get_or_init(RandomState::new).hash_one(s));
    let mut kept = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = match kept.iter().position(|(k, _)| *k == id) {
        Some(i) => kept.remove(i),
        None => (id.clone(), s.to_string()),
    };
    kept.push(entry);
    let mut held: usize = kept.iter().map(|(_, v)| v.len()).sum();
    while held > OUTPUT_BYTES && kept.len() > 1 {
        held -= kept.remove(0).1.len();
    }
    clip(
        s,
        OLD_TOOL_CHARS,
        &format!("{why}; full text: read_output id={id}"),
    )
}

/// The `read_output` tool: one section of a shortened text.
pub fn read_output(id: &str, offset: usize) -> String {
    let kept = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some((_, s)) = kept.iter().find(|(k, _)| k == id.trim()) else {
        return "No saved output with this id. Run the original tool again.".to_string();
    };
    let total = s.chars().count();
    if offset >= total {
        return format!("Nothing at offset {offset}: the text has {total} chars.");
    }
    let mut out: String = s.chars().skip(offset).take(SECTION).collect();
    let end = offset + SECTION;
    if end < total {
        out.push_str(&format!(
            "\n…[chars {offset}-{end} of {total}; use offset {end} for more]"
        ));
    }
    out
}

/// The task list as the last `todo_write` in these messages left it.
pub fn latest_todos<'a>(
    messages: impl DoubleEndedIterator<Item = &'a Msg>,
) -> Option<Vec<tools::Todo>> {
    messages.rev().find_map(|m| match m {
        Msg::Assistant { tool_calls, .. } => tool_calls
            .iter()
            .rev()
            .filter(|c| c.name == "todo_write")
            .find_map(|c| tools::todo_list(&serde_json::from_str(&c.arguments).ok()?)),
        _ => None,
    })
}

fn clip(s: &str, n: usize, why: &str) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…[{} chars trimmed{}]", &s[..end], s.len() - n, why)
}

/// `tool_call_id -> output` for the whole slice (the UIMessage tool part
/// carries input and output together).
fn outputs(entries: &[Entry]) -> HashMap<&str, &str> {
    entries
        .iter()
        .filter_map(|e| match &e.msg {
            Msg::Tool {
                tool_call_id,
                content,
            } => Some((tool_call_id.as_str(), content.as_str())),
            _ => None,
        })
        .collect()
}

fn sizes(entries: &[Entry]) -> (usize, usize) {
    let outs = outputs(entries);
    let mut text = 0;
    let mut tools = 0;
    for e in entries {
        match &e.msg {
            Msg::User { content } => text += content.len(),
            Msg::Assistant {
                content,
                tool_calls,
            } => {
                if let Some(t) = content {
                    text += t.len();
                }
                for tc in tool_calls {
                    tools +=
                        tc.arguments.len() + outs.get(tc.id.as_str()).map(|s| s.len()).unwrap_or(0);
                }
            }
            Msg::Tool { .. } => {}
        }
    }
    (text, tools)
}

/// `[older, last `keep` turns]`, cut just before a user message so a turn
/// (and its tool calls) is never split.
pub fn split_at_turn(entries: &[Entry], keep: usize) -> (&[Entry], &[Entry]) {
    let mut seen = 0;
    for i in (0..entries.len()).rev() {
        if matches!(entries[i].msg, Msg::User { .. }) {
            seen += 1;
            if seen == keep {
                return entries.split_at(i);
            }
        }
    }
    (&[], entries)
}

fn shrink_artifact(args: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(args) else {
        return args.to_string();
    };
    let Some(html) = v.get("html").and_then(Value::as_str) else {
        return args.to_string();
    };
    let len = html.len();
    let mut v = v;
    v["html"] = Value::String(format!("[artifact HTML, {len} chars, omitted]"));
    serde_json::to_string(&v).unwrap_or_else(|_| args.to_string())
}

/// Older turns: artifact HTML becomes a placeholder and long tool outputs are
/// clipped. The model saw them in full when they were fresh. Never mutates
/// the transcript.
pub fn shrink(entries: &[Entry]) -> Vec<Entry> {
    let clipped: HashMap<&str, String> = outputs(entries)
        .into_iter()
        .map(|(id, out)| {
            let new = if out.len() > OLD_TOOL_CHARS {
                stash(out, " from an earlier turn")
            } else {
                out.to_string()
            };
            (id, new)
        })
        .collect();
    entries
        .iter()
        .map(|e| {
            let mut msg = e.msg.clone();
            if let Msg::Assistant { tool_calls, .. } = &mut msg {
                for tc in tool_calls.iter_mut() {
                    if tc.name == "create_artifact" {
                        tc.arguments = shrink_artifact(&tc.arguments);
                    }
                }
            }
            if let Msg::Tool {
                tool_call_id,
                content,
            } = &mut msg
            {
                if let Some(new) = clipped.get(tool_call_id.as_str()) {
                    *content = new.clone();
                }
            }
            Entry {
                id: e.id.clone(),
                msg,
            }
        })
        .collect()
}

fn render(entries: &[Entry]) -> String {
    let outs = outputs(entries);
    entries
        .iter()
        .filter_map(|e| match &e.msg {
            Msg::User { content } => Some(format!("USER:\n{content}")),
            Msg::Assistant {
                content,
                tool_calls,
            } => {
                let mut lines: Vec<String> = Vec::new();
                if let Some(t) = content {
                    if !t.is_empty() {
                        lines.push(t.clone());
                    }
                }
                for tc in tool_calls {
                    let out = outs.get(tc.id.as_str()).copied().unwrap_or("");
                    lines.push(format!(
                        "[tool {}] {} -> {}",
                        tc.name,
                        clip(&tc.arguments, 400, ""),
                        clip(out, 800, "")
                    ));
                }
                if lines.is_empty() {
                    None
                } else {
                    Some(format!("ASSISTANT:\n{}", lines.join("\n")))
                }
            }
            Msg::Tool { .. } => None, // rendered with its assistant
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn parse_facts(t: &str) -> Vec<Fact> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| re(r"(?m)^\s*[-*]\s*\[([A-Za-z0-9_]+)\]\s*(.+)$"));
    re.captures_iter(t)
        .map(|c| {
            let kind = c[1].to_lowercase();
            Fact {
                kind: if KINDS.contains(&kind.as_str()) {
                    kind
                } else {
                    "fact".to_string()
                },
                text: c[2].trim().to_string(),
            }
        })
        .collect()
}

/// The summarizer: (system, prompt) → text. The agent plugs a `ChatClient`
/// in; tests plug a fake.
/// `+ Send + Sync` so a GUI turn task (tokio::spawn) can hold it across
/// the compaction await.
pub type Summarizer =
    Arc<dyn Fn(String, String) -> BoxFuture<Result<String, String>> + Send + Sync>;

fn split_facts(text: &str) -> (&str, &str) {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| re(r"(?m)^\s*FACTS:\s*$"));
    match re.find(text) {
        Some(m) => (&text[..m.start()], &text[m.end()..]),
        None => (text, ""),
    }
}

/// Fold `old` into the previous summary, in chunks that fit the summarizer.
/// Also returns durable facts for long-term memory. `hook_ctx` (PreCompact
/// stdout, #76) is extra context for the summarizer.
pub async fn summarize(
    sum: &Summarizer,
    prev: Option<&str>,
    old: &[Entry],
    budget_chars: usize,
    hook_ctx: &str,
) -> Result<(String, Vec<Fact>), String> {
    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    for m in old {
        let mut r = render(std::slice::from_ref(m));
        if r.len() > budget_chars {
            let mut end = budget_chars.min(r.len());
            while end > 0 && !r.is_char_boundary(end) {
                end -= 1;
            }
            r.truncate(end);
        }
        if !cur.is_empty() && cur.len() + r.len() > budget_chars {
            chunks.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push_str("\n\n");
        }
        cur.push_str(&r);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }

    let mut summary = prev.unwrap_or("").to_string();
    let mut facts: Vec<Fact> = Vec::new();
    for c in chunks {
        let prompt = format!(
            "{}{}<conversation>\n{c}\n</conversation>",
            if hook_ctx.is_empty() {
                String::new()
            } else {
                format!("<hook_context>\n{hook_ctx}\n</hook_context>\n\n")
            },
            if summary.is_empty() {
                String::new()
            } else {
                format!("<previous_summary>\n{summary}\n</previous_summary>\n\n")
            }
        );
        let text = sum(COMPACT_PROMPT.to_string(), prompt).await?;
        let (s, f) = split_facts(&text);
        if s.trim().is_empty() {
            return Err("Summarizer returned nothing".to_string());
        }
        summary = s.trim().to_string();
        for x in parse_facts(f) {
            if !facts.iter().any(|y| y.text == x.text) {
                facts.push(x);
            }
        }
    }
    Ok((summary, facts))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtxParts {
    pub system: u64,
    pub tool_defs: u64,
    pub memories: u64,
    pub summary: u64,
    pub messages: u64,
    pub tool_outputs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtxStats {
    pub window: u64,
    pub used: u64,
    pub parts: CtxParts,
    pub summarized: usize,
    pub summary_at: Option<i64>,
    pub compacted_now: usize,
    /// The provider's real input count (set by the caller at finish).
    pub real: Option<bool>,
    /// Something to tell the user about this chat's window, once.
    pub notice: Option<String>,
}

pub struct FitOpts<'a> {
    pub chat_id: Option<&'a str>,
    pub messages: Vec<Entry>,
    pub cfg: &'a Config,
    pub system: &'a str,
    pub memories: &'a str,
    pub tool_count: usize,
    pub force: bool,
}

pub struct Fit {
    pub messages: Vec<Msg>,
    pub summary: Option<String>,
    pub stats: CtxStats,
    pub estimate_no_overhead: i64,
}

struct Measured {
    view: Vec<Entry>,
    parts: CtxParts,
    used: u64,
}

fn measure(
    rest: &[Entry],
    system: &str,
    memories: &str,
    summary: Option<&str>,
    overhead: u64,
) -> Measured {
    let (old, recent) = split_at_turn(rest, KEEP_TURNS);
    let mut view = shrink(old);
    view.extend_from_slice(recent);
    let (text, tools) = sizes(&view);
    let parts = CtxParts {
        system: tokens(system.len()),
        tool_defs: overhead,
        memories: tokens(memories.len()),
        summary: tokens(summary.map(str::len).unwrap_or(0)),
        messages: tokens(text),
        tool_outputs: tokens(tools),
    };
    let used = parts.system
        + parts.tool_defs
        + parts.memories
        + parts.summary
        + parts.messages
        + parts.tool_outputs;
    Measured { view, parts, used }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// The notice, the first time this chat gets it; `None` after that.
pub(crate) fn first_notice(chat_id: Option<&str>, text: String) -> Option<String> {
    static SEEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let key = format!("{}:{text}", chat_id.unwrap_or_default());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.insert(key).then_some(text)
}

/// `fitContext`: shapes what the model sees, compacting older turns when the
/// estimate passes 75% of the window (or on `force`). PreCompact (#76) runs
/// first; its stdout reaches the summarizer, a hook failure never blocks
/// compaction.
pub async fn fit_context(o: FitOpts<'_>, sum: &Summarizer, sink: &mut dyn MemorySink) -> Fit {
    let chat = o.chat_id.and_then(|id| crate::history::load_chat(id).ok());
    let window = chat_window(o.cfg, chat.as_ref());
    let overhead = chat
        .as_ref()
        .and_then(|c| c.overhead)
        .map(|v| v.max(0) as u64)
        .unwrap_or(o.tool_count as u64 * 120); // tool schemas etc., learned later

    let mut summary = chat.as_ref().and_then(|c| c.summary.clone());
    let mut up_to = chat.as_ref().and_then(|c| c.summary_up_to.clone());
    let mut at = chat.as_ref().and_then(|c| c.summary_at);
    let mut start = match &up_to {
        Some(u) => o
            .messages
            .iter()
            .position(|m| m.id == *u)
            .map(|i| i + 1)
            .unwrap_or(0),
        None => 0,
    };
    if up_to.is_some() && start == 0 {
        // History was edited before the summary point, so it no longer applies.
        summary = None;
        at = None;
    }

    let mut rest: &[Entry] = &o.messages[start..];
    let mut m = measure(rest, o.system, o.memories, summary.as_deref(), overhead);
    let mut compacted_now = 0usize;
    // Summarizing only frees what messages take. When instructions and tools
    // leave little room, wait until half of that is used instead of summarizing
    // every turn; when they leave none, it can't help at all.
    let fixed = m.parts.system + m.parts.tool_defs;
    let at_75 = COMPACT_AT * (window as f64);
    let limit = if fixed >= window {
        f64::INFINITY
    } else {
        at_75.max((fixed + window) as f64 / 2.0)
    };
    let notice = (!o.force && fixed as f64 > at_75)
        .then(|| format!("Instructions and tools take about {fixed} of this model's {window}-token context window, which leaves little room to work. Use a model with a larger window, or correct the size in Settings → Model."))
        .and_then(|n| first_notice(o.chat_id, n));
    if o.force || m.used as f64 > limit {
        // PreCompact (#76): stdout goes to the summarizer as extra context;
        // a hook failure never blocks compaction (sync equivalent of the TS
        // `.catch(() => ({context: ''}))`).
        let hooks = load_hooks(o.cfg);
        let hook_ctx = jail::block_here(|| {
            run_hooks(
                &hooks,
                HookEvent::PreCompact,
                &serde_json::json!({ "trigger": if o.force { "manual" } else { "auto" } }),
                Path::new(&o.cfg.workspace),
            )
        })
        .context;
        for keep in if o.force {
            vec![1]
        } else {
            vec![KEEP_TURNS, 1]
        } {
            let (old, _) = split_at_turn(rest, keep);
            if old.is_empty() {
                continue;
            }
            let old_owned: Vec<Entry> = old.to_vec();
            match summarize(
                sum,
                summary.as_deref(),
                &old_owned,
                (window * 2) as usize,
                &hook_ctx,
            )
            .await
            {
                Ok((s, facts)) => {
                    summary = Some(s);
                    up_to = old_owned.last().map(|e| e.id.clone());
                    at = Some(now_ms());
                    compacted_now += old_owned.len();
                    start += old_owned.len();
                    rest = &rest[old_owned.len()..];
                    m = measure(rest, o.system, o.memories, summary.as_deref(), overhead);
                    if let Some(id) = o.chat_id {
                        let _ = save_chat(&Chat {
                            id: id.to_string(),
                            summary: summary.clone(),
                            summary_up_to: up_to.clone(),
                            summary_at: at,
                            ..Chat::default()
                        });
                    }
                    if o.cfg.memory != Some(false) && !facts.is_empty() {
                        // Embedding and the vote are blocking model calls.
                        jail::block_here(|| {
                            sink.reconcile(&facts, o.cfg.workspace.as_str(), o.chat_id)
                        });
                    }
                }
                // A failed summary sends the turn uncompacted; if that
                // overflows, the caller forces a retry.
                Err(_) => break,
            }
            if m.used as f64 <= limit {
                break;
            }
        }
    }

    // Open tasks must survive summarizing word for word.
    if let Some(s) = &mut summary {
        if latest_todos(rest.iter().map(|e| &e.msg)).is_none() {
            let open: String = latest_todos(o.messages[..start].iter().map(|e| &e.msg))
                .unwrap_or_default()
                .iter()
                .filter(|t| t.open())
                .map(|t| format!("\n- [{}] {}", t.status, t.content))
                .collect();
            if !open.is_empty() {
                s.push_str(&format!(
                    "\n\n## Open tasks (last task list, verbatim){open}"
                ));
            }
        }
    }

    Fit {
        messages: m.view.iter().map(|e| e.msg.clone()).collect(),
        summary,
        stats: CtxStats {
            window,
            used: m.used,
            parts: m.parts,
            summarized: start,
            summary_at: at,
            compacted_now,
            real: None,
            notice,
        },
        estimate_no_overhead: m.used as i64 - overhead as i64,
    }
}

/// Learn this chat's fixed overhead (tool schemas, tokenizer error) from the
/// provider's real input count for step 1.
pub fn learn_overhead(chat_id: Option<&str>, real_input: Option<u64>, estimate_no_overhead: i64) {
    let (Some(id), Some(real)) = (chat_id, real_input) else {
        return;
    };
    let _ = save_chat(&Chat {
        id: id.to_string(),
        overhead: Some((real as i64 - estimate_no_overhead).max(0)),
        ..Chat::default()
    });
}

/// Estimated tokens of a request's messages.
pub fn message_tokens(messages: &[Msg]) -> u64 {
    tokens(serde_json::to_string(messages).unwrap_or_default().len())
}

/// `prepareStep`: if one turn's own tool calls push the payload past 90%,
/// shorten tool results older than the last two messages, then, if that is not
/// enough, the long texts those calls were given (a written file's content).
pub fn trim_step(window: u64, overhead: u64, messages: &[Msg]) -> Option<Vec<Msg>> {
    let full = |m: &[Msg]| (message_tokens(m) + overhead) as f64 >= 0.9 * (window as f64);
    if !full(messages) {
        return None;
    }
    let mut out = messages.to_vec();
    let old = messages.len().saturating_sub(2);
    for msg in &mut out[..old] {
        if let Msg::Tool { content, .. } = msg {
            *content = stash(content, " to fit the context window");
        }
    }
    if full(&out) {
        for msg in &mut out[..old] {
            if let Msg::Assistant { tool_calls, .. } = msg {
                for call in tool_calls {
                    call.arguments = shrink_args(&call.arguments);
                }
            }
        }
    }
    Some(out)
}

/// Shorten a call's long string arguments; the JSON stays valid.
fn shrink_args(args: &str) -> String {
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(args) else {
        return args.to_string();
    };
    for v in map.values_mut() {
        if let Value::String(s) = v {
            *s = stash(s, " to fit the context window");
        }
    }
    Value::Object(map).to_string()
}

/// The last resort when a request in the middle of a turn is still rejected
/// as too long: clip every long tool result, the newest included. `None` when
/// there is nothing left to clip.
pub fn trim_all_tools(messages: &[Msg]) -> Option<Vec<Msg>> {
    let mut clipped = false;
    let out = messages
        .iter()
        .map(|msg| match msg {
            Msg::Tool {
                tool_call_id,
                content,
            } => {
                let short = stash(content, " to fit the context window");
                clipped |= short != *content;
                Msg::Tool {
                    tool_call_id: tool_call_id.clone(),
                    content: short,
                }
            }
            other => other.clone(),
        })
        .collect();
    clipped.then_some(out)
}

/// The provider's "too long" errors, whichever wording it uses (#48).
pub fn is_overflow(msg: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        re(r"(?i)context.{0,20}(length|window|limit)|maximum.{0,30}tokens|too (long|many tokens)|prompt is too long|reduce the length")
    })
    .is_match(msg)
}

/// The window to fit this chat into: the model's, or less if this chat has
/// overflowed it before.
pub fn chat_window(c: &Config, chat: Option<&Chat>) -> u64 {
    let window = effective_window(c, &c.model);
    chat.and_then(|c| c.window_caps.as_ref())
        .and_then(|caps| caps.get(&c.model))
        .map_or(window, |cap| window.min(*cap))
}

/// The model rejected the prompt as too long: use a smaller window for it in
/// this chat, so the next estimate compacts earlier (halving, floor 2000).
pub fn shrink_window(c: &Config, chat_id: &str) -> Result<u64, String> {
    let chat = crate::history::load_chat(chat_id).ok();
    let half = (chat_window(c, chat.as_ref()) / 2).max(2000);
    let mut caps = chat.and_then(|c| c.window_caps).unwrap_or_default();
    caps.insert(c.model.clone(), half);
    save_chat(&Chat {
        id: chat_id.to_string(),
        window_caps: Some(caps),
        ..Chat::default()
    })?;
    Ok(half)
}

/// A summarizer backed by a real (mock) provider: non-tools streaming call,
/// same as the TS `generateText({model, system: PROMPTS.compact, prompt})`.
pub fn summarizer_for(client: crate::provider::ChatClient) -> Summarizer {
    let client = Arc::new(client);
    Arc::new(move |system, prompt| {
        let client = Arc::clone(&client);
        Box::pin(async move {
            let msgs = vec![Msg::User { content: prompt }];
            let mut out = String::new();
            let c = client
                .chat(
                    &system,
                    &msgs,
                    &[],
                    crate::config::Effort::Medium,
                    &mut |t| out.push_str(t),
                )
                .await
                .map_err(|e| e.to_string())?;
            Ok(if out.is_empty() { c.content } else { out })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{ChatClient, ToolCall};
    use crate::test_support::{env_lock, spawn_mock};
    use serde_json::json;
    use std::sync::Mutex;

    /// check-context units: turn splitting never cuts a turn.
    #[test]
    fn split_at_turn_matrix() {
        let tool = Msg::Tool {
            tool_call_id: "t1".into(),
            content: "o".repeat(5000),
        };
        let msgs = vec![
            Entry::user("u1", "a"),
            Entry::new("a1", tool),
            Entry::user("u2", "b"),
            Entry::assistant("a2", "c"),
            Entry::user("u3", "d"),
        ];
        let (old, recent) = split_at_turn(&msgs, 2);
        fn ids(s: &[Entry]) -> Vec<&str> {
            s.iter().map(|e| e.id.as_str()).collect()
        }
        assert_eq!(ids(old), vec!["u1", "a1"]);
        assert_eq!(ids(recent), vec!["u2", "a2", "u3"]);
        assert!(split_at_turn(&msgs, 9).0.is_empty());
        assert!(split_at_turn(&msgs, 0).0.is_empty(), "keep=0 never splits");
    }

    /// check-context units: shrink clips old outputs and artifact HTML but
    /// never mutates the transcript.
    #[test]
    fn shrink_clips_without_mutation() {
        let tool = Msg::Tool {
            tool_call_id: "t1".into(),
            content: "o".repeat(5000),
        };
        let art_args = json!({"title": "T", "html": "<p>".repeat(3000)}).to_string();
        let art = Msg::Assistant {
            content: None,
            tool_calls: vec![ToolCall {
                id: "t2".into(),
                name: "create_artifact".into(),
                arguments: art_args,
            }],
        };
        let entries = vec![
            Entry::new(
                "a1",
                Msg::Assistant {
                    content: None,
                    tool_calls: vec![ToolCall {
                        id: "t1".into(),
                        name: "bash".into(),
                        arguments: r#"{"command":"ls"}"#.into(),
                    }],
                },
            ),
            Entry::new("a2", tool.clone()),
            Entry::new("a3", art),
        ];
        let shrunk = shrink(&entries);
        let out = match &shrunk[1].msg {
            Msg::Tool { content, .. } => content.clone(),
            _ => panic!("tool message"),
        };
        assert!(
            out.len() < 1700 && out.contains("trimmed"),
            "old tool output clipped"
        );
        assert!(out.contains("from an earlier turn"), "clip says why: {out}");
        match &shrunk[2].msg {
            Msg::Assistant { tool_calls, .. } => assert!(
                tool_calls[0]
                    .arguments
                    .starts_with(r#"{"title":"T","html":"[artifact HTML, 9000 chars"#),
                "{}",
                tool_calls[0].arguments
            ),
            _ => panic!("assistant message"),
        }
        match &entries[1].msg {
            Msg::Tool { content, .. } => {
                assert_eq!(content.len(), 5000, "shrink mutated the transcript")
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn parse_facts_matrix() {
        assert_eq!(
            parse_facts("x\n- [preference] Uses pnpm\n* [weird] Kind falls back"),
            vec![
                Fact {
                    kind: "preference".into(),
                    text: "Uses pnpm".into()
                },
                Fact {
                    kind: "fact".into(),
                    text: "Kind falls back".into()
                }
            ]
        );
    }

    #[test]
    fn trim_step_matrix() {
        let big = vec![
            Msg::Tool {
                tool_call_id: "a".into(),
                content: "z".repeat(40_000),
            },
            Msg::User {
                content: "hi".into(),
            },
            Msg::Assistant {
                content: Some("ok".into()),
                tool_calls: Vec::new(),
            },
        ];
        assert_eq!(trim_step(100_000, 0, &big), None, "under 90% stays whole");
        let trimmed = trim_step(5_000, 0, &big).expect("over 90% trims");
        match &trimmed[0] {
            Msg::Tool { content, .. } => {
                assert!(content.len() < 1700, "prepareStep did not clip")
            }
            _ => panic!("tool message"),
        }
        match &big[0] {
            Msg::Tool { content, .. } => assert_eq!(content.len(), 40_000),
            _ => unreachable!(),
        }
        // The last two messages are never clipped.
        let tail = vec![
            Msg::User {
                content: "hi".into(),
            },
            Msg::Tool {
                tool_call_id: "b".into(),
                content: "z".repeat(40_000),
            },
        ];
        let kept = trim_step(5_000, 0, &tail).expect("trims");
        match &kept[1] {
            Msg::Tool { content, .. } => assert_eq!(content.len(), 40_000, "last two stay whole"),
            _ => panic!(),
        }
    }

    fn id_of(s: &str) -> String {
        let (_, id) = s.rsplit_once("read_output id=").expect("a trim note");
        id.trim_end_matches(']').to_string()
    }

    /// A trim note's id gives back the original in sections, and trimming a
    /// trimmed text again keeps that id.
    #[test]
    fn read_output_returns_the_original() {
        let orig: String = (0..9000)
            .map(|i| if i % 10 == 0 { 'é' } else { 'x' })
            .collect();
        let once = stash(&orig, " to fit the context window");
        assert!(once.len() < 1700, "{}", once.len());
        assert_eq!(stash(&once, " to fit the context window"), once);
        let chars = |a: usize, n: usize| orig.chars().skip(a).take(n).collect::<String>();
        let id = id_of(&once);
        assert_eq!(
            read_output(&id, 0),
            format!(
                "{}\n…[chars 0-6000 of 9000; use offset 6000 for more]",
                chars(0, 6000)
            )
        );
        assert_eq!(read_output(&id, 6000), chars(6000, 3000));
        assert!(read_output(&id, 9000).starts_with("Nothing at offset"));
        assert!(read_output("nope", 0).starts_with("No saved output"));
    }

    /// Long tool inputs go only when shortening outputs was not enough.
    #[test]
    fn trim_step_shortens_old_inputs_last() {
        let body = "w".repeat(9000);
        let write = |output: &str| {
            vec![
                Msg::Assistant {
                    content: None,
                    tool_calls: vec![ToolCall {
                        id: "w".into(),
                        name: "write_file".into(),
                        arguments: json!({ "path": "a.txt", "content": body }).to_string(),
                    }],
                },
                Msg::Tool {
                    tool_call_id: "w".into(),
                    content: output.to_string(),
                },
                Msg::User {
                    content: "hi".into(),
                },
                Msg::User {
                    content: "hi".into(),
                },
            ]
        };
        let args = |m: &[Msg]| match &m[0] {
            Msg::Assistant { tool_calls, .. } => {
                serde_json::from_str::<Value>(&tool_calls[0].arguments).expect("valid JSON")
            }
            _ => panic!(),
        };
        let outputs_only = trim_step(5_000, 0, &write(&"z".repeat(40_000))).expect("trims");
        assert_eq!(args(&outputs_only)["content"], body);
        let both = args(&trim_step(1_000, 0, &write("ok")).expect("trims"));
        assert_eq!(both["path"], "a.txt");
        let short = both["content"].as_str().unwrap();
        assert!(short.len() < 1700);
        assert_eq!(read_output(&id_of(short), 6000), "w".repeat(3000));
    }

    /// Open tasks from the summarized part reach the model word for word.
    #[tokio::test]
    async fn open_tasks_survive_compaction() {
        let mut messages = long_chat(6, 10);
        messages[1].msg = Msg::Assistant {
            content: None,
            tool_calls: vec![ToolCall {
                id: "td".into(),
                name: "todo_write".into(),
                arguments: json!({ "todos": [
                    { "content": "Ship the quokka page", "status": "in_progress" },
                    { "content": "Old step", "status": "completed" },
                ] })
                .to_string(),
            }],
        };
        let cfg = Config {
            memory: Some(false),
            ..Config::default()
        };
        let (sum, _) = scripted("summary");
        let opts = FitOpts {
            chat_id: None,
            messages,
            cfg: &cfg,
            system: "",
            memories: "",
            tool_count: 0,
            force: true,
        };
        let fit = fit_context(opts, &sum, &mut NoopSink).await;
        assert_eq!(
            fit.summary.as_deref(),
            Some("summary\n\n## Open tasks (last task list, verbatim)\n- [in_progress] Ship the quokka page")
        );
    }

    /// check-context.ts 10: compaction runs on the room messages have, not on
    /// what it can't shrink.
    #[tokio::test]
    async fn compaction_counts_the_room_left() {
        let cfg = Config {
            memory: Some(false),
            context_window: Some(8_000),
            ..Config::default()
        };
        let fit = |system_tokens: usize, size: usize| {
            let cfg = cfg.clone();
            async move {
                let (sum, _) = scripted("summary");
                let system = "s".repeat(system_tokens * 4);
                let opts = FitOpts {
                    chat_id: None,
                    messages: long_chat(6, size),
                    cfg: &cfg,
                    system: &system,
                    memories: "",
                    tool_count: 0,
                    force: false,
                };
                fit_context(opts, &sum, &mut NoopSink).await.stats
            }
        };
        let little = fit(7_000, 10).await;
        assert!(little
            .notice
            .expect("told")
            .contains("7000 of this model's 8000"));
        assert_eq!(little.compacted_now, 0);
        assert_eq!(fit(8_000, 1_000).await.compacted_now, 0, "can't help");
        let roomy = fit(1_000, 2_500).await;
        assert!(
            roomy.compacted_now > 0 && roomy.notice.is_none(),
            "75% rule"
        );
        assert!(
            fit(6_500, 400).await.compacted_now > 0,
            "half the room used"
        );
    }

    #[test]
    fn overflow_regex() {
        assert!(is_overflow(
            "This model's maximum context length is 20000 tokens. Please reduce the length of the messages."
        ));
        assert!(is_overflow("prompt is too long"));
        assert!(is_overflow("Reduce the length of the input"));
        assert!(!is_overflow("rate limit exceeded"));
    }

    fn long_chat(n: usize, size: usize) -> Vec<Entry> {
        let mut out = Vec::new();
        for i in 0..n {
            out.push(Entry::user(
                format!("u{i}"),
                format!("question {i} {}", "q".repeat(size)),
            ));
            out.push(Entry::assistant(
                format!("a{i}"),
                format!("answer {i} {}", "a".repeat(size)),
            ));
        }
        out
    }

    struct RecordingSink {
        seen: Vec<Vec<Fact>>,
    }
    impl MemorySink for RecordingSink {
        fn reconcile(&mut self, facts: &[Fact], _w: &str, _id: Option<&str>) {
            self.seen.push(facts.to_vec());
        }
    }

    /// A summarizer that records every (system, prompt) it was called with.
    struct Scripted {
        calls: Mutex<Vec<(String, String)>>,
        reply: String,
    }
    fn scripted(reply: &str) -> (Summarizer, Arc<Scripted>) {
        let st = Arc::new(Scripted {
            calls: Mutex::new(Vec::new()),
            reply: reply.to_string(),
        });
        let st2 = Arc::clone(&st);
        let sum: Summarizer = Arc::new(move |system, prompt| {
            st2.calls.lock().unwrap().push((system, prompt));
            let reply = st2.reply.clone();
            Box::pin(async move { Ok(reply) })
        });
        (sum, st)
    }

    /// Compaction runs hooks and the memory write on a runtime thread, which
    /// other chats' tasks share.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn slow_compact_hook_does_not_stall_the_runtime() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let ws = tempfile::tempdir().expect("ws");
        let slow = if cfg!(windows) {
            "ping -n 2 127.0.0.1 >NUL"
        } else {
            "sleep 1"
        };
        let cfg = Config {
            workspace: ws.path().to_string_lossy().into_owned(),
            memory: Some(false),
            hooks: [("PreCompact".to_string(), vec![json!({"command": slow})])]
                .into_iter()
                .collect(),
            ..Config::default()
        };
        let started = std::time::Instant::now();
        let compact = tokio::spawn(async move {
            let (sum, _) = scripted("summary");
            let mut sink = RecordingSink { seen: Vec::new() };
            let opts = FitOpts {
                chat_id: None,
                messages: long_chat(3, 10),
                cfg: &cfg,
                system: "",
                memories: "",
                tool_count: 0,
                force: true,
            };
            fit_context(opts, &sum, &mut sink).await.stats.compacted_now
        });
        let timer = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            started.elapsed()
        });
        let late = timer.await.unwrap();
        assert!(compact.await.unwrap() > 0);
        assert!(late.as_millis() < 700, "stalled for {late:?}");
    }

    // The env lock is held across the compaction awaits on purpose: it must    // serialize whole tests, not single statements.
    #[allow(clippy::await_holding_lock)]
    /// check-context scenario 1 in Rust: a 30-turn chat in a 20k window —
    /// older turns summarize, the last 4 stay verbatim, the transcript is
    /// untouched, PreCompact stdout reaches the summarizer and an exit-2 hook
    /// after it never blocks (#19/#76).
    #[tokio::test]
    async fn fit_context_compacts_and_saves_the_summary() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let ws = tempfile::tempdir().expect("ws");
        std::fs::write(ws.path().join("PRECOMPACT-SENTINEL"), "").unwrap();

        let cfg = Config {
            workspace: ws.path().to_string_lossy().into_owned(),
            context_window: Some(20_000),
            hooks: [(
                "PreCompact".to_string(),
                vec![
                    json!({"command": "echo PRECOMPACT-OK"}),
                    json!({"command": "echo refused 1>&2 & exit 2"}),
                ],
            )]
            .into_iter()
            .collect(),
            ..Config::default()
        };

        let msgs = long_chat(30, 3000);
        let n_msgs = msgs.len() + 1;
        let mut all = msgs;
        all.push(Entry::user("u30", "what next?"));
        crate::history::save_chat(&Chat {
            id: "ctx1".into(),
            title: Some("t".into()),
            updated: Some(1),
            messages: Some(vec![json!({"id":"u0","role":"user"})]),
            ..Chat::default()
        })
        .unwrap();

        let (sum, st) = scripted(
            "## Goal\n- SUMMARY-MARK 1\nFACTS:\n- [decision] The project uses a quokka mascot",
        );
        let mut sink = RecordingSink { seen: Vec::new() };
        let system = "You are OpenClaude";
        let fit = fit_context(
            FitOpts {
                chat_id: Some("ctx1"),
                messages: all.clone(),
                cfg: &cfg,
                system,
                memories: "",
                tool_count: 10,
                force: false,
            },
            &sum,
            &mut sink,
        )
        .await;

        assert_eq!(fit.stats.window, 20_000);
        assert_eq!(
            fit.stats.compacted_now, 54,
            "everything before the last 4 turns summarized"
        );
        assert_eq!(fit.stats.summarized, 54);
        assert_eq!(
            fit.messages.len(),
            n_msgs - 54,
            "the last 4 turns stay verbatim"
        );
        assert_eq!(
            fit.messages
                .iter()
                .filter(|m| matches!(m, Msg::User { .. }))
                .count(),
            4,
            "4 user turns reach the model"
        );
        assert!(fit
            .summary
            .as_deref()
            .unwrap_or("")
            .contains("SUMMARY-MARK"));

        // The transcript on disk is untouched; the summary fields landed.
        let saved = crate::history::load_chat("ctx1").unwrap();
        assert!(saved
            .summary
            .as_deref()
            .unwrap_or("")
            .contains("SUMMARY-MARK"));
        assert_eq!(saved.summary_up_to.as_deref(), Some("a26"));
        assert!(saved.summary_at.is_some());
        assert_eq!(
            saved.messages.as_ref().map(Vec::len),
            Some(1),
            "stored transcript unchanged"
        );

        // #19/#76: PreCompact stdout reaches the summarizer prompt; the
        // exit-2 hook after it never blocks compaction. The 162k-char
        // transcript chunks at window*2 = 40k, so several calls happen.
        let calls = st.calls.lock().unwrap().clone();
        assert!(
            calls.len() >= 2,
            "the transcript chunks at window*2: {}",
            calls.len()
        );
        let (sys, prompt) = &calls[0];
        assert_eq!(sys, COMPACT_PROMPT, "compact prompt verbatim");
        assert!(
            prompt.contains("<hook_context>") && prompt.contains("PRECOMPACT-OK"),
            "PreCompact hook stdout must reach the summarizer: {prompt}"
        );
        assert!(prompt.contains("<conversation>"), "conversation block");
        assert!(
            !prompt.contains("<previous_summary>"),
            "no previous summary yet"
        );
        assert!(
            calls[1].1.contains("<previous_summary>\n"),
            "later chunks chain the previous summary"
        );

        // The facts seam fired (memory is the parallel branch's; we only prove
        // the call).
        assert_eq!(sink.seen.len(), 1);
        assert_eq!(sink.seen[0][0].kind, "decision");
        let first_fit_calls = st.calls.lock().unwrap().len();

        // Scenario 2: the next turn reuses the summary without summarizing.
        let mut all2 = all.clone();
        all2.push(Entry::assistant("a30", "done"));
        all2.push(Entry::user("u31", "ok"));
        let fit2 = fit_context(
            FitOpts {
                chat_id: Some("ctx1"),
                messages: all2,
                cfg: &cfg,
                system,
                memories: "",
                tool_count: 10,
                force: false,
            },
            &sum,
            &mut sink,
        )
        .await;
        assert_eq!(
            st.calls.lock().unwrap().len(),
            first_fit_calls,
            "summarized again although the rolling summary covered it"
        );
        assert_eq!(fit2.stats.summarized, 54, "summary position reused");
        assert!(fit2.summary.is_some());
    }

    #[allow(clippy::await_holding_lock)]
    /// A failed summarizer sends the turn uncompacted (no save, no facts).
    #[tokio::test]
    async fn failed_summary_keeps_the_turn_intact() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let cfg = Config {
            context_window: Some(1_000),
            ..Config::default()
        };
        let sum: Summarizer = Arc::new(|_, _| Box::pin(async { Err("no model".into()) }));
        let mut sink = NoopSink;
        let msgs = long_chat(10, 500);
        let fit = fit_context(
            FitOpts {
                chat_id: None,
                messages: msgs.clone(),
                cfg: &cfg,
                system: "s",
                memories: "",
                tool_count: 1,
                force: false,
            },
            &sum,
            &mut sink,
        )
        .await;
        assert_eq!(fit.summary, None);
        assert_eq!(fit.stats.compacted_now, 0);
        assert_eq!(fit.messages.len(), msgs.len(), "nothing was dropped");
    }

    #[allow(clippy::await_holding_lock)]
    /// force compaction keeps only the last turn (the /compact path).
    #[tokio::test]
    async fn force_compact_keeps_one_turn() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let cfg = Config {
            context_window: Some(20_000),
            ..Config::default()
        };
        let (sum, st) = scripted("## Goal\n- FORCED\nFACTS:");
        let mut sink = NoopSink;
        let mut msgs = long_chat(6, 500);
        msgs.push(Entry::user("last", "go"));
        let fit = fit_context(
            FitOpts {
                chat_id: None,
                messages: msgs.clone(),
                cfg: &cfg,
                system: "s",
                memories: "",
                tool_count: 1,
                force: true,
            },
            &sum,
            &mut sink,
        )
        .await;
        assert_eq!(
            fit.stats.compacted_now,
            msgs.len() - 1,
            "force keeps only the last turn"
        );
        assert_eq!(fit.messages.len(), 1);
        assert_eq!(st.calls.lock().unwrap().len(), 1);
        let prompt = &st.calls.lock().unwrap()[0].1;
        assert!(!prompt.contains("<previous_summary>"));
    }

    #[allow(clippy::await_holding_lock)]
    /// P3b MemorySink hookup: compaction's FACTS block flows through
    /// `memory::StoreSink` into memory.db — the decide vote runs when the
    /// fact has neighbours — and `memory: false` stops extraction at the
    /// fit_context gate.
    #[tokio::test]
    async fn compaction_extracts_facts_into_memory() {
        let _g = env_lock();
        let data = tempfile::tempdir().expect("data");
        std::env::set_var("OPENCLAUDE_DATA", data.path());
        crate::memory::close();
        let ws = tempfile::tempdir().expect("ws");
        let workspace = ws.path().to_string_lossy().into_owned();
        crate::memory::add_memory(
            "The dev server rust port is live",
            "fact",
            &workspace,
            None,
            None,
            None,
        )
        .expect("seed");
        let cfg = Config {
            workspace: workspace.clone(),
            context_window: Some(20_000),
            ..Config::default()
        };
        let msgs = long_chat(6, 500);
        let (sum, _st) = scripted("## Goal\n- x\nFACTS:\n- [decision] Ship the rust port");

        let votes = Arc::new(Mutex::new(0usize));
        let v2 = Arc::clone(&votes);
        let mut sink = crate::memory::StoreSink::with(
            None,
            Box::new(move |_fact: &str, _near: &[crate::memory::Memory]| {
                *v2.lock().unwrap() += 1;
                "ADD".to_string()
            }),
        );
        let fit = fit_context(
            FitOpts {
                chat_id: None,
                messages: msgs.clone(),
                cfg: &cfg,
                system: "s",
                memories: "",
                tool_count: 1,
                force: true,
            },
            &sum,
            &mut sink,
        )
        .await;
        assert!(fit.stats.compacted_now > 0, "the summary ran");
        assert_eq!(
            *votes.lock().unwrap(),
            1,
            "the decide vote ran for a fact with neighbours"
        );
        let rows = crate::memory::list_memories(&workspace, 10).expect("list");
        assert!(
            rows.iter()
                .any(|m| m.kind == "decision" && m.text == "Ship the rust port"),
            "the extracted fact was stored: {rows:?}"
        );

        // memory: false: same compaction, no extraction.
        let off_votes = Arc::new(Mutex::new(0usize));
        let o2 = Arc::clone(&off_votes);
        let mut off_sink = crate::memory::StoreSink::with(
            None,
            Box::new(move |_fact: &str, _near: &[crate::memory::Memory]| {
                *o2.lock().unwrap() += 1;
                "ADD".to_string()
            }),
        );
        let mut cfg_off = cfg.clone();
        cfg_off.memory = Some(false);
        fit_context(
            FitOpts {
                chat_id: None,
                messages: msgs,
                cfg: &cfg_off,
                system: "s",
                memories: "",
                tool_count: 1,
                force: true,
            },
            &sum,
            &mut off_sink,
        )
        .await;
        assert_eq!(
            *off_votes.lock().unwrap(),
            0,
            "memory: false stops extraction"
        );
        crate::memory::close();
    }

    /// Mock-provider summarizer (the P1 mock server): the request really
    /// carries the compact prompt as system and the summary blocks.
    #[tokio::test]
    async fn summarizer_prompt_shape_against_mock_provider() {
        let mock = spawn_mock(Arc::new(|_r: &crate::test_support::Record| {
            (
                200,
                "text/event-stream".into(),
                crate::test_support::text_turn("## Goal\n- MOCK\nFACTS:\n- [fact] A fact"),
            )
        }));
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let sum = summarizer_for(client);
        let (summary, facts) = summarize(
            &sum,
            Some("OLD SUMMARY"),
            &[Entry::user("u1", "hello"), Entry::assistant("a1", "hi")],
            10_000,
            "hook out",
        )
        .await
        .expect("summarize");
        assert!(summary.contains("- MOCK"));
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].text, "A fact");

        let reqs = mock.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let body: Value = serde_json::from_str(&reqs[0].body).unwrap();
        assert_eq!(body["model"], "x");
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(
            msgs[0]["content"], COMPACT_PROMPT,
            "system is the compact prompt verbatim"
        );
        let prompt = msgs[1]["content"].as_str().unwrap();
        assert!(
            prompt.contains("<previous_summary>\nOLD SUMMARY\n</previous_summary>")
                && prompt.contains("<hook_context>\nhook out\n</hook_context>")
                && prompt
                    .contains("<conversation>\nUSER:\nhello\n\nASSISTANT:\nhi\n</conversation>"),
            "{prompt}"
        );
    }

    /// #48: an overflow rejection halves the model's learned window (floor 2000).
    /// An overflow shrinks the window for the chat it happened in, not for
    /// the model everywhere.
    #[test]
    fn shrink_is_per_chat() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let cfg = Config {
            model: "oc_test/x".into(),
            context_window: Some(20_000),
            ..Config::default()
        };
        crate::config::save(&cfg).unwrap();
        let before = std::fs::read(dir.path().join("config.json")).unwrap();
        assert_eq!(shrink_window(&cfg, "one"), Ok(10_000));
        assert_eq!(
            shrink_window(&cfg, "one"),
            Ok(5_000),
            "shrinks from the cap"
        );
        let window = |id: &str| chat_window(&cfg, crate::history::load_chat(id).ok().as_ref());
        assert_eq!(window("one"), 5_000);
        assert_eq!(window("two"), 20_000);
        assert_eq!(
            std::fs::read(dir.path().join("config.json")).unwrap(),
            before
        );
        // Another model in the same chat starts from its own size.
        let other = Config {
            model: "oc_test/y".into(),
            ..cfg.clone()
        };
        let chat = crate::history::load_chat("one").unwrap();
        assert_eq!(chat_window(&other, Some(&chat)), 20_000);
        let small = Config {
            context_window: Some(2_500),
            ..cfg
        };
        assert_eq!(shrink_window(&small, "three"), Ok(2_000), "floor");
    }

    /// learnOverhead persists the real input count minus the estimate.
    #[test]
    fn learn_overhead_persists() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        crate::history::save_chat(&Chat {
            id: "ovh".into(),
            ..Chat::default()
        })
        .unwrap();
        learn_overhead(None, Some(9000), 100); // no chat id: nothing
        learn_overhead(Some("ovh"), None, 100); // no real count: nothing
        assert_eq!(crate::history::load_chat("ovh").unwrap().overhead, None);
        learn_overhead(Some("ovh"), Some(9000), 6000);
        assert_eq!(
            crate::history::load_chat("ovh").unwrap().overhead,
            Some(3000)
        );
        // Never negative.
        learn_overhead(Some("ovh"), Some(10), 6000);
        assert_eq!(crate::history::load_chat("ovh").unwrap().overhead, Some(0));
    }
}
