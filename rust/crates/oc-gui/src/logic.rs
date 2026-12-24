//! Pure GUI logic — no egui, no engine: queueing (#68), history recall
//! (#50), the slash menu, the overflow-retry decision (route.ts), and the
//! `chats/*.json` UIMessage transcript ⇄ model-message conversion. Every
//! rule here is unit-tested headlessly.

use oc_core::agent::ToolOutcome;
use oc_core::commands::Command;
use oc_core::context::{self, Entry};
use oc_core::history::ChatSummary;
use oc_core::provider::{Msg, ToolCall};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::ops::Range;

/// #68: queued messages kept while a turn is busy; the oldest drops first.
pub const QUEUE_CAP: usize = 5;
/// Sent-message recall source, capped like the TS localStorage history.
pub const HISTORY_CAP: usize = 50;
/// route.ts `OVERFLOW_MSG`: what the user sees after a failed overflow retry.
pub const OVERFLOW_MSG: &str = "This request exceeded the model's context window. Run /compact to summarize older messages, then resend.";

/// The same, when the reply had already used tools.
pub const OVERFLOW_MID_TURN_MSG: &str = "This reply outgrew the model's context window partway through. What it already did is saved. Run /compact, then ask it to continue.";

// ---------------------------------------------------------------- queue (#68)

#[derive(Clone, Debug, PartialEq)]
pub struct QueueItem {
    pub text: String,
    pub files: Vec<String>,
}

#[derive(Default)]
pub struct Queue {
    items: VecDeque<QueueItem>,
    paused: bool,
}

impl Queue {
    /// Returns true when the queue was full and the oldest item was dropped.
    pub fn push(&mut self, item: QueueItem) -> bool {
        let dropped = self.items.len() >= QUEUE_CAP;
        if dropped {
            self.items.pop_front();
        }
        self.items.push_back(item);
        dropped
    }

    /// The next message to send; none while paused.
    pub fn pop(&mut self) -> Option<QueueItem> {
        if self.paused {
            return None;
        }
        self.items.pop_front()
    }

    /// Stop was pressed: keep what is queued until the user asks for it.
    pub fn pause(&mut self) {
        self.paused = !self.items.is_empty();
    }

    pub fn resume(&mut self) {
        self.paused = false;
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn iter(&self) -> impl Iterator<Item = &QueueItem> {
        self.items.iter()
    }

    pub fn remove(&mut self, i: usize) {
        self.items.remove(i);
        self.paused &= !self.items.is_empty();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// #68 drain rule (port of the TS effect): on each busy→idle transition send
/// exactly one queued message; keep draining while the last deliver was a
/// local slash command (it never flipped `busy`).
pub fn should_drain(busy: bool, became_idle: bool, queued: usize, last_local: bool) -> bool {
    !busy && queued > 0 && (became_idle || last_local)
}

// ------------------------------------------------------- history recall (#50)

/// Where the ↑/↓ recall cursor points: `None` = not walking history yet.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recall {
    pub index: Option<usize>,
    pub draft: String,
}

/// Shell-style recall: ↑ walks sent messages back, ↓ forward, and past the
/// newest restores the draft. `at_edge` gates on the caret being on the
/// first/last line (the caller only offers single-line text for now).
/// Returns the new state plus the text to put in the composer, or None to
/// leave the input alone.
pub fn recall(
    history: &[String],
    state: Recall,
    up: bool,
    value: &str,
    at_edge: bool,
) -> Option<(Recall, String)> {
    if !at_edge || history.is_empty() {
        return None;
    }
    let cur = state.index.map(|i| i as i64).unwrap_or(-1);
    let next = if up {
        if cur < 0 {
            history.len() as i64 - 1
        } else {
            cur - 1
        }
    } else {
        if cur < 0 {
            return None; // ↓ with no recall active does nothing
        }
        cur + 1
    };
    if next < 0 {
        return None;
    }
    if next as usize >= history.len() {
        // Past the newest: back to a fresh cursor with the saved draft.
        return Some((Recall::default(), state.draft));
    }
    let draft = if state.index.is_none() {
        value.to_string()
    } else {
        state.draft
    };
    Some((
        Recall {
            index: Some(next as usize),
            draft,
        },
        history[next as usize].clone(),
    ))
}

/// Laying out a pasted file of a few megabytes froze the window for seconds.
const SHOWN_MAX: usize = 20_000;

/// The start of a message, as much of it as is drawn.
pub fn shown_part(text: &str) -> &str {
    if text.len() <= SHOWN_MAX {
        return text;
    }
    let end = (0..=SHOWN_MAX).rev().find(|i| text.is_char_boundary(*i));
    &text[..end.unwrap_or(0)]
}

// ------------------------------------------------------------- slash menu

/// Whether the composer holds `/word` with no space yet (TS `slashQuery`).
pub fn slash_open(input: &str) -> bool {
    input.starts_with('/') && !input.contains(char::is_whitespace)
}

/// The menu's rows: prefix matches on the name, or on the part after `:`.
pub fn slash_matches(input: &str, cmds: &[Command]) -> Vec<usize> {
    if !slash_open(input) {
        return Vec::new();
    }
    let q = &input[1..];
    cmds.iter()
        .enumerate()
        .filter(|(_, c)| {
            c.name.starts_with(q) || c.name.split(':').nth(1).is_some_and(|s| s.starts_with(q))
        })
        .map(|(i, _)| i)
        .collect()
}

/// What Enter/Tab on the highlighted row does: replace the composer with the
/// command name (plus its arg hint), or None when the input already is just
/// `/name` — then Enter submits instead (TS behavior).
pub fn slash_insert(input: &str, cmd: &Command) -> Option<String> {
    let insert = format!(
        "/{}{}",
        cmd.name,
        cmd.args
            .as_ref()
            .map(|a| format!(" {a}"))
            .unwrap_or_default()
    );
    (input.trim_end() != format!("/{}", cmd.name)).then_some(insert)
}

// ----------------------------------------------------------- chat folder

/// Where a reopened chat works.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatFolder {
    Ready(String),
    /// The folder was moved or deleted since.
    Missing(String),
    /// A home folder or drive root, saved by an older version.
    Unsafe(String),
}

/// A chat keeps the folder it was started in; one saved without a folder
/// uses the current one.
pub fn chat_folder(
    saved: Option<&str>,
    current: &str,
    exists: impl Fn(&str) -> bool,
) -> ChatFolder {
    let Some(ws) = saved.filter(|w| !w.is_empty()) else {
        return ChatFolder::Ready(current.to_string());
    };
    if !exists(ws) {
        ChatFolder::Missing(ws.to_string())
    } else if oc_core::jail::unsafe_workspace(ws) {
        ChatFolder::Unsafe(ws.to_string())
    } else {
        ChatFolder::Ready(ws.to_string())
    }
}

// ------------------------------------------------------- overflow (#48/#13)

#[derive(Debug, PartialEq)]
pub enum OverflowAction {
    /// Shrink the learned window, force-compact, run the turn once more.
    Retry,
    /// Show this message in the error banner.
    Fail(String),
}

/// route.ts's retry loop as a pure function: an overflow on the first
/// attempt retries (the caller shrinks + compacts first); anything else —
/// or a second overflow — fails, with the user-facing copy rewritten. A turn
/// whose tools already ran is never restarted: they would run twice.
pub fn overflow_action(err: &str, attempt: u8, tools_ran: bool) -> OverflowAction {
    if !context::is_overflow(err) {
        OverflowAction::Fail(err.to_string())
    } else if tools_ran {
        OverflowAction::Fail(OVERFLOW_MID_TURN_MSG.to_string())
    } else if attempt == 0 {
        OverflowAction::Retry
    } else {
        OverflowAction::Fail(OVERFLOW_MSG.to_string())
    }
}

// ----------------------------------------------------------- transcript

/// A new chat/conversation id, `history::file`-safe (`[A-Za-z0-9_-]+`).
pub fn new_id() -> String {
    use rand::Rng;
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let r: u64 = rand::thread_rng().gen();
    format!("{ms:x}-{r:016x}")
}

pub fn title_from(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= 60 {
        t.to_string()
    } else {
        t.chars().take(60).collect()
    }
}

/// TS `deliver`: non-data attachments ride along as `@path` references the
/// model resolves with read_file.
pub fn with_refs(text: &str, files: &[String]) -> String {
    if files.is_empty() {
        return text.to_string();
    }
    let refs = files
        .iter()
        .map(|f| format!("@{f}"))
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() {
        refs
    } else if text.ends_with(' ') {
        format!("{text}{refs}")
    } else {
        format!("{text} {refs}")
    }
}

pub fn user_value(id: &str, text: &str) -> Value {
    json!({ "id": id, "role": "user", "parts": [{ "type": "text", "text": text }] })
}

/// One assistant UIMessage: text part first, then the tool parts collected
/// from the turn's `Event::ToolEnd`s (AI SDK shape, state included).
pub fn assistant_value(id: &str, text: &str, tools: &[Value]) -> Value {
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    parts.extend(tools.iter().cloned());
    json!({ "id": id, "role": "assistant", "parts": parts })
}

/// A `tool-<name>` part in the state the TS transcript uses, so both
/// engines can read the same chat file.
pub fn tool_part(call_id: &str, name: &str, input: &str, output: &str, state: &ToolUi) -> Value {
    let parsed = serde_json::from_str::<Value>(input).unwrap_or(Value::Null);
    let done = *state == ToolUi::Done;
    let mut part = json!({
        "type": format!("tool-{name}"),
        "toolCallId": call_id,
        "state": if done { "output-available" } else { "output-denied" },
        "input": parsed,
        "output": output,
    });
    // `state` stays the AI SDK's, which the web reads; why it didn't succeed
    // rides beside it.
    let why = match state {
        ToolUi::Failed => Some("failed"),
        ToolUi::Denied => Some("denied"),
        ToolUi::Stopped => Some("stopped"),
        ToolUi::Running | ToolUi::Done | ToolUi::Unfinished => None,
    };
    if let Some(why) = why {
        part["outcome"] = why.into();
    }
    part
}

/// A stored part's state. Chats saved before `outcome`, and the web's, say less.
fn part_state(p: &Value) -> ToolUi {
    let str_of = |k: &str| p.get(k).and_then(Value::as_str);
    match str_of("state") {
        Some("output-available") => ToolUi::Done,
        Some("output-error") => ToolUi::Failed,
        Some("output-denied") => match str_of("outcome") {
            Some("failed") => ToolUi::Failed,
            Some("denied") => ToolUi::Denied,
            Some("stopped") => ToolUi::Stopped,
            _ if matches!(str_of("output"), Some(STOPPED_TOOL | NOT_RUN_TOOL)) => ToolUi::Stopped,
            // The web records an answered approval only for a real no.
            _ if p.get("approval").is_some() => ToolUi::Denied,
            _ => ToolUi::Unfinished,
        },
        _ => ToolUi::Running,
    }
}

/// What a tool call that was cut off mid-run reports: it may have changed
/// something, and the model must know that on the next turn.
pub const STOPPED_TOOL: &str = "Stopped before it finished; it may have partly run.";

/// The same for a call that was still waiting on its approval card.
pub const NOT_RUN_TOOL: &str = "Not run: stopped before it was approved.";

/// What a turn produced so far, kept so that a failed or stopped turn is
/// saved like a finished one.
#[derive(Default)]
pub struct TurnRec {
    pub text: String,
    /// Finished tool calls, as transcript parts.
    pub parts: Vec<Value>,
    /// Calls still running: id -> (tool name, input).
    pub running: BTreeMap<String, (String, String)>,
    /// The running call that is still on its approval card.
    pub awaiting: Option<String>,
}

/// The chat file's messages for a turn at any point of its life: everything
/// saved before it, its prompt, then whatever it produced.
pub fn transcript(base: &[Value], user: &Value, rec: &TurnRec) -> Vec<Value> {
    let mut parts = rec.parts.clone();
    parts.extend(rec.running.iter().map(|(id, (name, input))| {
        let why = if rec.awaiting.as_ref() == Some(id) {
            NOT_RUN_TOOL
        } else {
            STOPPED_TOOL
        };
        tool_part(id, name, input, why, &ToolUi::Stopped)
    }));
    let mut out = base.to_vec();
    out.push(user.clone());
    if !rec.text.is_empty() || !parts.is_empty() {
        out.push(assistant_value(&new_id(), &rec.text, &parts));
    }
    out
}

/// The tool a saved part is a call of. The web version stores calls to added
/// servers as `dynamic-tool`, with the name beside it.
fn tool_name(part: &Value) -> Option<&str> {
    match part.get("type")?.as_str()? {
        "dynamic-tool" => Some(
            part.get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool"),
        ),
        ty => ty.strip_prefix("tool-"),
    }
}

/// `convertToModelMessages` port: UIMessage values → the OpenAI wire
/// messages a turn sends. An assistant message becomes one `Assistant`
/// (text + tool_calls) followed by its `Tool` results; unknown part types
/// are skipped (reasoning, files — attachments already ride in the text).
pub fn to_model_msgs(values: &[Value]) -> Vec<Msg> {
    let mut out = Vec::new();
    for m in values {
        let Some(parts) = m.get("parts").and_then(Value::as_array) else {
            continue;
        };
        match m.get("role").and_then(Value::as_str) {
            Some("user") => {
                let text = text_of(parts);
                if !text.is_empty() {
                    out.push(Msg::User { content: text });
                }
            }
            Some("assistant") => {
                let text = text_of(parts);
                let mut calls: Vec<ToolCall> = Vec::new();
                let mut results: Vec<Msg> = Vec::new();
                for p in parts {
                    let Some(name) = tool_name(p) else {
                        continue;
                    };
                    let (Some(call_id), Some(input)) =
                        (p.get("toolCallId").and_then(Value::as_str), p.get("input"))
                    else {
                        continue;
                    };
                    let output = match p.get("output") {
                        Some(Value::String(s)) => s.clone(),
                        Some(v) if !v.is_null() => v.to_string(),
                        _ => "Denied".to_string(),
                    };
                    calls.push(ToolCall {
                        id: call_id.to_string(),
                        name: name.to_string(),
                        arguments: serde_json::to_string(input).unwrap_or_else(|_| "{}".into()),
                    });
                    results.push(Msg::Tool {
                        tool_call_id: call_id.to_string(),
                        content: output,
                    });
                }
                if !text.is_empty() || !calls.is_empty() {
                    out.push(Msg::Assistant {
                        content: (!text.is_empty()).then_some(text),
                        tool_calls: calls,
                    });
                }
                out.extend(results);
            }
            _ => {}
        }
    }
    out
}

fn text_of(parts: &[Value]) -> String {
    parts
        .iter()
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("")
}

/// History → `fit_context` entries. One UIMessage may expand to several
/// wire messages; sub-messages get `id#k` so `summary_up_to` still points
/// at a stable entry after a reload.
pub fn entries_from_history(values: &[Value]) -> Vec<Entry> {
    let mut out = Vec::new();
    for v in values {
        let base = v
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(new_id);
        for (i, m) in to_model_msgs(std::slice::from_ref(v))
            .into_iter()
            .enumerate()
        {
            let id = if i == 0 {
                base.clone()
            } else {
                format!("{base}#{i}")
            };
            out.push(Entry::new(id, m));
        }
    }
    out
}

/// The approval card's pretty input (route/TS: bash shows its command).
pub fn pretty_input(name: &str, args: &str) -> String {
    let parsed = serde_json::from_str::<Value>(args).ok();
    if name == "bash" {
        if let Some(cmd) = parsed
            .as_ref()
            .and_then(|v| v.get("command"))
            .and_then(Value::as_str)
        {
            return cmd.to_string();
        }
    }
    match parsed {
        Some(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| args.to_string()),
        None => args.to_string(),
    }
}

// ----------------------------------------------------------- display model

#[derive(Clone, Debug, PartialEq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ToolUi {
    Running,
    Done,
    /// It ran, or tried to, and reported an error.
    Failed,
    /// The user, a rule or a hook said no.
    Denied,
    /// Cut off by Stop.
    Stopped,
    /// Didn't succeed, in a chat saved before the three were told apart.
    Unfinished,
}

impl From<ToolOutcome> for ToolUi {
    fn from(o: ToolOutcome) -> Self {
        match o {
            ToolOutcome::Done => ToolUi::Done,
            ToolOutcome::Failed => ToolUi::Failed,
            ToolOutcome::Denied => ToolUi::Denied,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Text(String),
    Tool {
        call_id: String,
        name: String,
        /// Raw argument JSON (pretty-printed on expand).
        input: String,
        state: ToolUi,
        output: String,
    },
}

/// One rendered chat message: role plus ordered blocks (text/tool cards),
/// in arrival order — what the message list paints.
#[derive(Clone, Debug, PartialEq)]
pub struct UiMsg {
    pub id: String,
    pub role: Role,
    pub blocks: Vec<Block>,
}

/// A stored UIMessage → the display model (chat files written by either
/// engine). Unknown part types (reasoning, files) are skipped.
pub fn ui_from_value(v: &Value) -> Option<UiMsg> {
    let id = v.get("id")?.as_str()?.to_string();
    let role = match v.get("role").and_then(Value::as_str)? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return None,
    };
    let parts = v.get("parts").and_then(Value::as_array)?;
    let mut blocks = Vec::new();
    for p in parts {
        let Some(ty) = p.get("type").and_then(Value::as_str) else {
            continue;
        };
        if ty == "text" {
            blocks.push(Block::Text(
                p.get("text").and_then(Value::as_str).unwrap_or("").into(),
            ));
        } else if let Some(name) = tool_name(p) {
            let state = part_state(p);
            let input = match p.get("input") {
                Some(v) if !v.is_null() => serde_json::to_string(v).unwrap_or_default(),
                _ => "{}".to_string(),
            };
            let output = match p.get("output").or_else(|| p.get("errorText")) {
                Some(Value::String(s)) => s.clone(),
                Some(v) if !v.is_null() => v.to_string(),
                _ => String::new(),
            };
            blocks.push(Block::Tool {
                call_id: p
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .into(),
                name: name.into(),
                input,
                state,
                output,
            });
        }
    }
    Some(UiMsg { id, role, blocks })
}

/// `shortModel`: the id after the provider prefix.
pub fn short_model(m: &str) -> &str {
    match m.split_once('/') {
        Some((_, rest)) => rest,
        None => m,
    }
}

/// `tok()` for context windows: 1.2M / 128k / 8k.
pub fn tok(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}k", (n + 500) / 1_000)
    } else {
        n.to_string()
    }
}

/// Last path segment of the workspace (the sidebar's folder name).
pub fn folder_name(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

// ---------------------------------------------------------------- sidebar

#[derive(Clone, Debug, PartialEq)]
pub struct ChatGroup {
    pub label: &'static str,
    /// Indexes into the list that was grouped.
    pub rows: Vec<usize>,
}

/// Whether two paths name one folder; Windows ignores case and either slash.
pub fn same_folder(a: &str, b: &str, windows: bool) -> bool {
    let key = |p: &str| {
        let p = p.trim_end_matches(['/', '\\']);
        if windows {
            p.replace('\\', "/").to_lowercase()
        } else {
            p.to_string()
        }
    };
    !a.is_empty() && key(a) == key(b)
}

/// What to ask before closing with `running` replies under way.
pub fn quit_question(running: usize) -> Option<String> {
    match running {
        0 => None,
        1 => Some("1 chat is still working. Stop it and quit?".into()),
        n => Some(format!("{n} chats are still working. Stop them and quit?")),
    }
}

/// Newest-first chats under Pinned and date headings, filtered by the words in
/// `query`. `midnight` is the start of today in local time. The chats in `keep`
/// wait for the user, so no search hides them.
pub fn group_chats(
    chats: &[ChatSummary],
    query: &str,
    midnight: i64,
    keep: &BTreeSet<String>,
) -> Vec<ChatGroup> {
    const DAY: i64 = 86_400_000;
    let query = query.to_lowercase();
    let mut groups = [
        "Pinned",
        "Today",
        "Yesterday",
        "Previous 7 days",
        "Previous 30 days",
        "Older",
    ]
    .map(|label| ChatGroup {
        label,
        rows: Vec::new(),
    });
    for (i, c) in chats.iter().enumerate() {
        let title = c.title.as_deref().unwrap_or("Untitled").to_lowercase();
        if !keep.contains(&c.id) && !query.split_whitespace().all(|w| title.contains(w)) {
            continue;
        }
        let at = c.updated.unwrap_or(0);
        let g = match () {
            _ if c.pinned => 0,
            _ if at >= midnight => 1,
            _ if at >= midnight - DAY => 2,
            _ if at >= midnight - 7 * DAY => 3,
            _ if at >= midnight - 30 * DAY => 4,
            _ => 5,
        };
        groups[g].rows.push(i);
    }
    groups.into_iter().filter(|g| !g.rows.is_empty()).collect()
}

/// Loading the chat list off the UI thread: one load at a time, and what was
/// asked for meanwhile is served by one more.
#[derive(Default)]
pub struct ChatLoads {
    running: bool,
    again: bool,
    /// A list has arrived, so an empty one means there are no chats.
    pub loaded: bool,
    /// Deleted chats, whose files the engine may not have removed yet.
    gone: HashSet<String>,
}

impl ChatLoads {
    /// True when the caller should start a load now.
    pub fn request(&mut self) -> bool {
        self.again |= self.running;
        !std::mem::replace(&mut self.running, true)
    }

    pub fn forget(&mut self, id: &str) {
        self.gone.insert(id.to_string());
    }

    /// The list to show, and whether to start the next load. A list asked for
    /// again while it was read may predate that change, so it isn't shown.
    pub fn finish(&mut self, mut list: Vec<ChatSummary>) -> (Option<Vec<ChatSummary>>, bool) {
        if std::mem::take(&mut self.again) {
            return (None, true);
        }
        self.running = false;
        self.loaded = true;
        list.retain(|c| !self.gone.contains(&c.id));
        (Some(list), false)
    }
}

// ------------------------------------------------------------- chat display

/// What a tool call did, in a few words; `done` is false while it hasn't.
pub fn tool_title(name: &str, input: &str, done: bool) -> String {
    let v: Value = serde_json::from_str(input).unwrap_or_default();
    let arg = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .and_then(|s| s.lines().next())
            .filter(|s| !s.is_empty())
    };
    let (did, will, key) = match name {
        "read_file" => ("Read", "Read", "path"),
        "write_file" => ("Wrote", "Write", "path"),
        "edit_file" => ("Edited", "Edit", "path"),
        "bash" => ("Ran", "Run", "command"),
        "grep" => ("Searched for", "Search for", "pattern"),
        "web_search" => ("Searched the web for", "Search the web for", "query"),
        "web_fetch" => ("Opened", "Open", "url"),
        "skill" => ("Used the skill", "Use the skill", "name"),
        "ask_user" => ("Asked", "Ask", "question"),
        "todo_write" => {
            return if done {
                "Updated tasks"
            } else {
                "Update tasks"
            }
            .into()
        }
        "exit_plan_mode" => return "Plan".into(),
        "list_files" => return if done { "Listed files" } else { "List files" }.into(),
        _ => ("", "", ""),
    };
    let said = arg(key).map(|a| format!("{} {a}", if done { did } else { will }));
    said.unwrap_or_else(|| {
        name.strip_prefix("mcp__")
            .and_then(|m| m.split_once("__"))
            .map(|(server, tool)| format!("{server}: {tool}"))
            .unwrap_or_else(|| name.replace('_', " "))
    })
}

/// The label on a card whose tool didn't succeed. An old chat doesn't say why,
/// so it must not claim that nothing ran.
pub fn tool_note(state: &ToolUi) -> &'static str {
    match state {
        ToolUi::Failed => "Failed",
        ToolUi::Denied => "Denied",
        ToolUi::Stopped => "Stopped",
        ToolUi::Unfinished => "Not completed",
        ToolUi::Running | ToolUi::Done => "",
    }
}

/// How a reply's blocks are drawn.
#[derive(Debug, PartialEq)]
pub enum BlockGroup {
    One(usize),
    /// Two or more reads in a row, under one line.
    Reads(Range<usize>),
}

/// Only reads are grouped: writes and commands each stay in view, and so does
/// a read that didn't succeed.
pub fn group_tools(blocks: &[Block]) -> Vec<BlockGroup> {
    let read = |b: &Block| {
        matches!(b, Block::Tool { name, state, .. }
            if name == "read_file" && matches!(state, ToolUi::Running | ToolUi::Done))
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < blocks.len() {
        let n = blocks[i..].iter().take_while(|b| read(b)).count();
        if n > 1 {
            out.push(BlockGroup::Reads(i..i + n));
            i += n;
        } else {
            out.push(BlockGroup::One(i));
            i += 1;
        }
    }
    out
}

/// The prompt Retry would send again: the one before the last reply, and only
/// if that reply ran no tools, so nothing happens twice.
pub fn retry_prompt(msgs: &[UiMsg]) -> Option<&str> {
    let [.., user, reply] = msgs else {
        return None;
    };
    let text_only = reply.blocks.iter().all(|b| matches!(b, Block::Text(_)));
    if user.role != Role::User || reply.role != Role::Assistant || !text_only {
        return None;
    }
    match user.blocks.first() {
        Some(Block::Text(t)) => Some(t),
        _ => None,
    }
}

/// For a retry: take the last exchange off a chat's stored messages and hand
/// back its prompt message, to be saved again rather than twice, and its reply,
/// to be put back if the retry brings nothing. A reply that ran tools stays.
pub fn take_exchange(messages: &mut Vec<Value>, prompt: &str) -> Option<(Value, Option<Value>)> {
    let role = |m: &Value| m.get("role").and_then(Value::as_str).map(str::to_string);
    let parts = |m: &Value| m.get("parts").and_then(Value::as_array).cloned();
    let mut keep = messages.len();
    let last = messages.last()?;
    if role(last).as_deref() == Some("assistant") {
        if parts(last)?.iter().any(|p| tool_name(p).is_some()) {
            return None;
        }
        keep -= 1;
    }
    let user = messages.get(keep.checked_sub(1)?)?;
    if role(user).as_deref() != Some("user") || text_of(&parts(user)?) != prompt {
        return None;
    }
    let mut taken = messages.split_off(keep - 1).into_iter();
    Some((taken.next()?, taken.next()))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MeterLevel {
    Normal,
    High,
    Full,
}

/// Older messages are summarized from 75%.
pub fn meter_level(used: u64, window: u64) -> MeterLevel {
    match used * 100 {
        _ if window == 0 => MeterLevel::Normal,
        n if n >= window * 90 => MeterLevel::Full,
        n if n >= window * 75 => MeterLevel::High,
        _ => MeterLevel::Normal,
    }
}

/// Sidebar timestamp: relative for recent chats, date otherwise.
pub fn rel_time(updated: Option<i64>) -> String {
    let Some(ms) = updated else {
        return String::new();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let mins = (now - ms).max(0) / 60_000;
    match mins {
        0 => "just now".to_string(),
        1..=59 => format!("{mins}m ago"),
        60..=1439 => format!("{}h ago", mins / 60),
        _ => format!("{}d ago", mins / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_core::commands::builtin_commands;

    // ---- queue (#68) ----
    #[test]
    fn queue_caps_at_five_dropping_oldest() {
        let mut q = Queue::default();
        let mut dropped = Vec::new();
        for i in 0..7 {
            let d = q.push(QueueItem {
                text: format!("m{i}"),
                files: vec![],
            });
            if d {
                dropped.push(i);
            }
        }
        assert_eq!(q.len(), QUEUE_CAP);
        assert_eq!(dropped, vec![5, 6], "full at the 6th and 7th push");
        assert_eq!(q.pop().map(|i| i.text), Some("m2".into()));
        assert_eq!(q.len(), 4);
    }

    #[test]
    fn drain_sends_one_on_idle_and_keeps_draining_local_commands() {
        // busy → idle with a queued message: drain exactly once.
        assert!(should_drain(false, true, 2, false));
        // still idle, last deliver was a turn: stop (the turn owns the loop).
        assert!(!should_drain(false, false, 2, false));
        // last deliver was a local slash command: keep draining.
        assert!(should_drain(false, false, 1, true));
        // busy or empty: never.
        assert!(!should_drain(true, true, 3, true));
        assert!(!should_drain(false, true, 0, true));
    }

    // ---- chat list ----
    fn summary(id: &str) -> ChatSummary {
        serde_json::from_value(json!({ "id": id })).unwrap()
    }

    #[test]
    fn refresh_runs_once_more() {
        let mut l = ChatLoads::default();
        assert!(l.request(), "the first starts a load");
        for _ in 0..3 {
            assert!(!l.request(), "one at a time");
        }
        // The first list may predate what was asked for since: dropped.
        assert_eq!(l.finish(vec![summary("old")]), (None, true));
        let (list, again) = l.finish(vec![summary("new")]);
        assert_eq!(list, Some(vec![summary("new")]));
        assert!(!again, "exactly one further load");
        assert!(l.request());
    }

    #[test]
    fn a_deleted_chat_does_not_come_back() {
        let mut l = ChatLoads::default();
        l.request();
        l.forget("a");
        // The engine may not have removed the file yet.
        let (list, _) = l.finish(vec![summary("a"), summary("b")]);
        assert_eq!(list, Some(vec![summary("b")]));
    }

    // ---- recall (#50) ----
    fn h(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn recall_walks_back_then_forward_and_restores_draft() {
        let history = h(&["one", "two", "three"]);
        // ↑ from fresh: newest first, draft captured.
        let (s, text) = recall(&history, Recall::default(), true, "draft", true).unwrap();
        assert_eq!((s.index, text.as_str()), (Some(2), "three"));
        // ↑ ↑ older.
        let (s, text) = recall(&history, s, true, "ignored", true).unwrap();
        assert_eq!((s.index, text.as_str()), (Some(1), "two"));
        // ↓ forward.
        let (s, text) = recall(&history, s, false, "ignored", true).unwrap();
        assert_eq!((s.index, text.as_str()), (Some(2), "three"));
        // ↓ past the newest: draft comes back, cursor resets.
        let (s, text) = recall(&history, s, false, "ignored", true).unwrap();
        assert_eq!((s.index, text.as_str()), (None, "draft"));
        // ↑ works again after the reset.
        let (_, text) = recall(&history, s, true, "x", true).unwrap();
        assert_eq!(text, "three");
    }

    #[test]
    fn recall_guards() {
        let history = h(&["only"]);
        // ↑ past the oldest: no change.
        assert!(recall(
            &history,
            Recall {
                index: Some(0),
                draft: String::new()
            },
            true,
            "v",
            true
        )
        .is_none());
        // ↓ with no active cursor: no change.
        assert!(recall(&history, Recall::default(), false, "v", true).is_none());
        // Caret not at the edge: no change.
        assert!(recall(&history, Recall::default(), true, "v", false).is_none());
        // Empty history: no change.
        assert!(recall(&[], Recall::default(), true, "v", true).is_none());
    }

    // ---- slash menu ----
    #[test]
    fn slash_menu_filters_by_prefix_and_colon_suffix() {
        let cmds = builtin_commands();
        // Typing "/" offers everything (TS: slashQuery = "").
        assert_eq!(slash_matches("/", &cmds).len(), cmds.len());
        // Prefix narrows; a word after a space ends the menu.
        let co = slash_matches("/co", &cmds);
        let names: Vec<&str> = co.iter().map(|&i| cmds[i].name.as_str()).collect();
        assert_eq!(names, vec!["compact", "context", "cost"]);
        assert!(slash_matches("/compact now", &cmds).is_empty());
        assert!(slash_matches("hello", &cmds).is_empty());
        assert!(slash_matches("/nope", &cmds).is_empty());
        // Colon names match after the colon (agent:review style).
        let mut with_colon = builtin_commands();
        with_colon.push(Command {
            name: "agent:review".into(),
            args: None,
            desc: "d".into(),
            skill: false,
            source: None,
        });
        let hit = slash_matches("/rev", &with_colon);
        assert_eq!(hit.len(), 1);
        assert_eq!(with_colon[hit[0]].name, "agent:review");
    }

    #[test]
    fn shown_part_cuts_only_long_text_and_between_characters() {
        assert_eq!(shown_part("short"), "short");
        let exact = "a".repeat(SHOWN_MAX);
        assert_eq!(shown_part(&exact), exact);
        let wide = format!("a{}", "\u{20ac}".repeat(SHOWN_MAX)); // 3 bytes each
        let cut = shown_part(&wide);
        assert!(cut.len() <= SHOWN_MAX && cut.len() > SHOWN_MAX - 3);
        assert!(wide.starts_with(cut));
    }

    #[test]
    fn slash_insert_replaces_partial_input_but_not_bare_name() {
        let cmds = builtin_commands();
        let rename = cmds.iter().find(|c| c.name == "rename").unwrap();
        assert_eq!(
            slash_insert("/ren", rename).as_deref(),
            Some("/rename <title>")
        );
        // Enter on the exact name submits instead of re-inserting.
        assert_eq!(slash_insert("/rename", rename), None);
        let compact = cmds.iter().find(|c| c.name == "compact").unwrap();
        assert_eq!(slash_insert("/compact", compact), None);
    }

    // ---- overflow retry ----
    #[test]
    fn overflow_retries_once_then_fails_with_user_copy() {
        let overflow = "This model's maximum context length is 8192 tokens";
        assert_eq!(overflow_action(overflow, 0, false), OverflowAction::Retry);
        assert_eq!(
            overflow_action(overflow, 1, false),
            OverflowAction::Fail(OVERFLOW_MSG.into())
        );
        assert_eq!(
            overflow_action("rate limit exceeded", 0, false),
            OverflowAction::Fail("rate limit exceeded".into())
        );
        // #48: the user copy offers /compact and never leaks the provider's raw error.
        assert!(OVERFLOW_MSG.contains("/compact"), "{OVERFLOW_MSG}");
        assert!(
            !OVERFLOW_MSG.contains("maximum context length"),
            "{OVERFLOW_MSG}"
        );
    }

    // ---- transcript ----
    #[test]
    fn model_msgs_roundtrip_user_assistant_tools() {
        let user = user_value("u1", "hi");
        let tools = vec![tool_part(
            "c1",
            "bash",
            r#"{"command":"ls"}"#,
            "file.txt",
            &ToolUi::Done,
        )];
        let asst = assistant_value("a1", "done", &tools);
        let msgs = to_model_msgs(&[user, asst]);
        assert_eq!(msgs.len(), 3);
        assert_eq!(
            msgs[0],
            Msg::User {
                content: "hi".into()
            }
        );
        match &msgs[1] {
            Msg::Assistant {
                content,
                tool_calls,
            } => {
                assert_eq!(content.as_deref(), Some("done"));
                assert_eq!(tool_calls.len(), 1);
                assert_eq!(tool_calls[0].name, "bash");
                let args: Value = serde_json::from_str(&tool_calls[0].arguments).unwrap();
                assert_eq!(args["command"], "ls");
            }
            other => panic!("expected assistant, got {other:?}"),
        }
        assert_eq!(
            msgs[2],
            Msg::Tool {
                tool_call_id: "c1".into(),
                content: "file.txt".into()
            }
        );
    }

    #[test]
    fn entries_keep_stable_ids_for_summary_up_to() {
        let asst = assistant_value(
            "a1",
            "",
            &[
                tool_part("c1", "bash", "{}", "x", &ToolUi::Done),
                tool_part("c2", "bash", "{}", "y", &ToolUi::Done),
            ],
        );
        let entries = entries_from_history(&[user_value("u1", "go"), asst.clone()]);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["u1", "a1", "a1#1", "a1#2"]);
        // The sub-id scheme is deterministic across reloads.
        assert_eq!(entries_from_history(&[asst])[1].id, "a1#1");
    }

    #[test]
    fn display_model_reads_stored_messages() {
        let user = user_value("u1", "hi");
        let asst = assistant_value(
            "a1",
            "done",
            &[
                tool_part(
                    "c1",
                    "bash",
                    r#"{"command":"ls"}"#,
                    "file.txt",
                    &ToolUi::Done,
                ),
                tool_part(
                    "c2",
                    "write_file",
                    "{}",
                    "User denied the tool call",
                    &ToolUi::Denied,
                ),
            ],
        );
        let u = ui_from_value(&user).unwrap();
        assert_eq!(u.role, Role::User);
        assert_eq!(u.blocks, vec![Block::Text("hi".into())]);
        let a = ui_from_value(&asst).unwrap();
        assert_eq!(a.blocks.len(), 3);
        assert_eq!(a.blocks[0], Block::Text("done".into()));
        match &a.blocks[1] {
            Block::Tool {
                name,
                state,
                output,
                ..
            } => {
                assert_eq!(name, "bash");
                assert_eq!(*state, ToolUi::Done);
                assert_eq!(output, "file.txt");
            }
            other => panic!("expected tool block, got {other:?}"),
        }
        assert!(matches!(
            &a.blocks[2],
            Block::Tool {
                state: ToolUi::Denied,
                ..
            }
        ));
        // Reasoning/file parts and unknown roles are skipped, not fatal.
        let weird = json!({"id":"x","role":"assistant","parts":[{"type":"reasoning","text":"hmm"},{"type":"file","url":"u"}]});
        let w = ui_from_value(&weird).unwrap();
        assert!(w.blocks.is_empty());
        assert!(ui_from_value(&json!({"id":"x","role":"tool","parts":[]})).is_none());
    }

    #[test]
    fn with_refs_appends_at_paths() {
        assert_eq!(with_refs("look", &[]), "look");
        assert_eq!(with_refs("look", &["a.txt".into()]), "look @a.txt");
        assert_eq!(with_refs("look ", &["a.txt".into()]), "look @a.txt");
        assert_eq!(
            with_refs("", &["a.txt".into(), "b.txt".into()]),
            "@a.txt @b.txt"
        );
    }

    #[test]
    fn pretty_input_shows_bash_command() {
        assert_eq!(
            pretty_input("bash", r#"{"command":"npm test","timeout":1}"#),
            "npm test"
        );
        let p = pretty_input("write_file", r#"{"path":"a.txt"}"#);
        assert!(p.contains("\"path\": \"a.txt\""), "{p}");
        assert_eq!(pretty_input("bash", "not json"), "not json");
    }

    #[test]
    fn display_helpers() {
        assert_eq!(short_model("open_router/x/y"), "x/y");
        assert_eq!(short_model("local"), "local");
        assert_eq!(tok(1_048_576), "1.0M");
        assert_eq!(tok(128_000), "128k");
        assert_eq!(tok(8000), "8k");
        assert_eq!(folder_name("C:\\Users\\me\\proj\\"), "proj");
        assert_eq!(folder_name("/a/b"), "b");
        assert_eq!(title_from("  hello world  "), "hello world");
        let long: String = "x".repeat(80);
        assert_eq!(title_from(&long).chars().count(), 60);
    }

    #[test]
    fn failed_turn_keeps_history() {
        let base = [user_value("a", "one"), assistant_value("b", "two", &[])];
        let user = user_value("c", "three");
        let out = transcript(&base, &user, &TurnRec::default());
        assert_eq!(out.len(), 3);
        assert_eq!(out[..2], base);
        assert_eq!(out[2], user);
    }

    #[test]
    fn partial_turn_keeps_tools_and_text() {
        let part = tool_part("t", "bash", "{}", "out", &ToolUi::Done);
        let rec = TurnRec {
            text: "working".into(),
            parts: vec![part.clone()],
            ..TurnRec::default()
        };
        let out = transcript(&[], &user_value("u", "go"), &rec);
        assert_eq!(out[1]["parts"][0]["text"], "working");
        assert_eq!(out[1]["parts"][1], part);
    }

    #[test]
    fn running_tool_is_marked_stopped() {
        let mut rec = TurnRec::default();
        rec.running
            .insert("t".into(), ("bash".into(), r#"{"command":"x"}"#.into()));
        let out = transcript(&[], &user_value("u", "go"), &rec);
        let p = &out[1]["parts"][0];
        assert_eq!(p["state"], "output-denied");
        assert_eq!(p["output"], STOPPED_TOOL);
        assert_eq!(p["input"]["command"], "x");
    }

    #[test]
    fn chat_folder_matrix() {
        let (own, cur) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let own = own.path().to_string_lossy().into_owned();
        let cur = cur.path().to_string_lossy().into_owned();
        let there = |p: &str| p != "/gone";
        assert_eq!(
            chat_folder(Some(&own), &cur, there),
            ChatFolder::Ready(own.clone()),
            "the chat's own folder wins"
        );
        for none in [None, Some("")] {
            assert_eq!(
                chat_folder(none, &cur, there),
                ChatFolder::Ready(cur.clone())
            );
        }
        assert_eq!(
            chat_folder(Some("/gone"), &cur, there),
            ChatFolder::Missing("/gone".into())
        );
        let home = oc_core::config::home_dir().to_string_lossy().into_owned();
        assert_eq!(
            chat_folder(Some(&home), &cur, there),
            ChatFolder::Unsafe(home.clone())
        );
    }

    /// Restarting a turn whose tools already ran would run them twice.
    #[test]
    fn no_restart_after_tools() {
        let msg = "maximum context length exceeded";
        assert_eq!(overflow_action(msg, 0, false), OverflowAction::Retry);
        assert_eq!(
            overflow_action(msg, 0, true),
            OverflowAction::Fail(OVERFLOW_MID_TURN_MSG.to_string())
        );
    }

    // ---- sidebar

    #[test]
    fn group_chats_matrix() {
        let day = 86_400_000;
        let midnight = 100 * day;
        let chat = |id: &str, updated: i64, pinned: bool| ChatSummary {
            id: id.into(),
            title: Some(format!("Title {id}")),
            updated: Some(updated),
            workspace: None,
            pinned,
        };
        let chats = [
            chat("now", midnight + 5, false),
            chat("eve", midnight - 1, false),
            chat("pin", midnight - 2, true),
            chat("week", midnight - 5 * day, false),
            chat("old", midnight - 40 * day, false),
        ];
        let shape = |q: &str| -> Vec<(&str, Vec<usize>)> {
            group_chats(&chats, q, midnight, &BTreeSet::new())
                .into_iter()
                .map(|g| (g.label, g.rows))
                .collect()
        };
        assert_eq!(
            shape(""),
            vec![
                ("Pinned", vec![2]),
                ("Today", vec![0]),
                ("Yesterday", vec![1]),
                ("Previous 7 days", vec![3]),
                ("Older", vec![4]),
            ]
        );
        assert_eq!(shape(" TITLE old "), vec![("Older", vec![4])]);
        assert!(shape("nothing").is_empty());
        // One that waits for an answer is shown whatever is searched for.
        let keep = BTreeSet::from(["eve".to_string()]);
        let rows: Vec<_> = group_chats(&chats, "nothing", midnight, &keep)
            .into_iter()
            .flat_map(|g| g.rows)
            .collect();
        assert_eq!(rows, [1]);
    }

    #[test]
    fn same_folder_matrix() {
        assert!(same_folder("/a/b", "/a/b/", false));
        assert!(same_folder(r"C:\Work\App", "c:/work/app", true));
        assert!(!same_folder("/a/B", "/a/b", false));
        assert!(!same_folder("/a/b", "/a/bc", true));
        assert!(!same_folder("", "", true), "no folder is shared by none");
    }

    #[test]
    fn quit_question_counts_the_chats() {
        assert_eq!(quit_question(0), None);
        assert_eq!(
            quit_question(1).as_deref(),
            Some("1 chat is still working. Stop it and quit?")
        );
        assert_eq!(
            quit_question(2).as_deref(),
            Some("2 chats are still working. Stop them and quit?")
        );
    }

    #[test]
    fn tool_titles_say_what_happened() {
        for (name, input, want) in [
            ("read_file", r#"{"path":"src/a.rs"}"#, "Read src/a.rs"),
            (
                "write_file",
                r#"{"path":"b.txt","content":"x"}"#,
                "Wrote b.txt",
            ),
            ("edit_file", r#"{"path":"b.txt"}"#, "Edited b.txt"),
            ("bash", r#"{"command":"npm test\nls"}"#, "Ran npm test"),
            ("grep", r#"{"pattern":"foo"}"#, "Searched for foo"),
            (
                "web_search",
                r#"{"query":"egui"}"#,
                "Searched the web for egui",
            ),
            ("web_fetch", r#"{"url":"https://x"}"#, "Opened https://x"),
            ("list_files", r#"{}"#, "Listed files"),
            ("mcp__git__log", r#"{"n":1}"#, "git: log"),
            ("read_file", "not json", "read file"),
        ] {
            assert_eq!(tool_title(name, input, true), want);
        }
        // Not run yet, or refused: it must not read as done.
        for (name, input, want) in [
            ("bash", r#"{"command":"npm test"}"#, "Run npm test"),
            ("write_file", r#"{"path":"b.txt"}"#, "Write b.txt"),
            ("web_fetch", r#"{"url":"https://x"}"#, "Open https://x"),
        ] {
            assert_eq!(tool_title(name, input, false), want);
        }
    }

    #[test]
    fn an_unfinished_tool_does_not_claim_it_never_ran() {
        assert_eq!(tool_note(&ToolUi::Unfinished), "Not completed");
        assert_eq!(tool_note(&ToolUi::Stopped), "Stopped");
        assert_eq!(tool_note(&ToolUi::Done), "");
    }

    #[test]
    fn meter_level_edges() {
        for (used, level) in [
            (74, MeterLevel::Normal),
            (75, MeterLevel::High),
            (89, MeterLevel::High),
            (90, MeterLevel::Full),
            (140, MeterLevel::Full),
        ] {
            assert_eq!(meter_level(used, 100), level, "{used}");
        }
        assert_eq!(meter_level(5, 0), MeterLevel::Normal);
    }

    #[test]
    fn a_queued_message_can_be_removed() {
        let mut q = Queue::default();
        for t in ["a", "b", "c"] {
            q.push(QueueItem {
                text: t.into(),
                files: vec![],
            });
        }
        q.remove(1);
        q.remove(9);
        let left: Vec<&str> = q.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(left, ["a", "c"]);
    }

    /// Stop means stop: what was queued waits to be asked for (#137).
    #[test]
    fn stop_pauses_the_queue() {
        let item = |t: &str| QueueItem {
            text: t.into(),
            files: vec![],
        };
        let mut q = Queue::default();
        q.pause();
        assert!(!q.is_paused(), "nothing queued, nothing to pause");
        q.push(item("a"));
        q.push(item("b"));
        q.pause();
        assert!(q.is_paused());
        assert_eq!(q.pop(), None);
        assert_eq!(q.len(), 2, "still listed");
        q.resume();
        assert_eq!(q.pop(), Some(item("a")));
        q.pause();
        q.remove(0);
        assert!(!q.is_paused(), "an emptied queue starts fresh");
    }

    fn tool(name: &str, state: ToolUi) -> Block {
        Block::Tool {
            call_id: "c".into(),
            name: name.into(),
            input: "{}".into(),
            state,
            output: String::new(),
        }
    }

    #[test]
    fn consecutive_reads_group() {
        use BlockGroup::{One, Reads};
        use ToolUi::{Done, Failed, Running};
        let read = || tool("read_file", Done);
        assert_eq!(
            group_tools(&[read(), read(), tool("read_file", Running)]),
            [Reads(0..3)]
        );
        assert_eq!(
            group_tools(&[read(), Block::Text("x".into()), read()]),
            [One(0), One(1), One(2)]
        );
        for name in ["write_file", "edit_file", "bash"] {
            let two = [tool(name, Done), tool(name, Done)];
            assert_eq!(group_tools(&two), [One(0), One(1)], "{name}");
        }
        let with_failure = [read(), read(), tool("read_file", Failed), read()];
        assert_eq!(group_tools(&with_failure), [Reads(0..2), One(2), One(3)]);
    }

    #[test]
    fn saved_outcomes_are_told_apart() {
        let back = |part: Value| {
            let v = json!({ "id": "m", "role": "assistant", "parts": [part] });
            match ui_from_value(&v).unwrap().blocks.remove(0) {
                Block::Tool { state, output, .. } => (state, output),
                Block::Text(_) => panic!("text"),
            }
        };
        for state in [
            ToolUi::Done,
            ToolUi::Failed,
            ToolUi::Denied,
            ToolUi::Stopped,
        ] {
            let part = tool_part("c", "bash", "{}", "o", &state);
            // The web knows these two states only.
            assert!(matches!(
                part["state"].as_str(),
                Some("output-available" | "output-denied")
            ));
            assert_eq!(back(part).0, state);
        }
        let old = |output: &str| {
            json!({ "type": "tool-bash", "toolCallId": "c", "state": "output-denied",
                    "input": {}, "output": output })
        };
        assert_eq!(back(old("boom")).0, ToolUi::Unfinished);
        assert_eq!(back(old(STOPPED_TOOL)).0, ToolUi::Stopped);
        assert_eq!(back(old(NOT_RUN_TOOL)).0, ToolUi::Stopped);
        // The web's own chats.
        let web = json!({ "type": "tool-bash", "toolCallId": "c", "state": "output-error",
                          "input": {}, "errorText": "bad" });
        assert_eq!(back(web), (ToolUi::Failed, "bad".to_string()));
        let web = json!({ "type": "tool-bash", "toolCallId": "c", "state": "output-denied",
                          "input": {}, "approval": { "id": "a", "approved": false } });
        assert_eq!(back(web).0, ToolUi::Denied);
    }

    #[test]
    fn retry_replaces_the_last_exchange_only() {
        let user = user_value("u", "hi");
        let answer = assistant_value("a", "yo", &[]);
        let earlier = user_value("u0", "hi");
        let mut msgs = vec![earlier.clone(), user.clone(), answer.clone()];
        assert_eq!(
            take_exchange(&mut msgs, "hi"),
            Some((user.clone(), Some(answer)))
        );
        assert_eq!(msgs, std::slice::from_ref(&earlier));
        // No reply: just the prompt.
        let mut msgs = vec![earlier.clone(), user.clone()];
        assert_eq!(take_exchange(&mut msgs, "hi"), Some((user.clone(), None)));
        assert_eq!(msgs.len(), 1);
        let ran = tool_part("c", "bash", "{}", "o", &ToolUi::Done);
        let mut msgs = vec![user.clone(), assistant_value("a", "", &[ran])];
        assert_eq!(take_exchange(&mut msgs, "hi"), None);
        assert_eq!(msgs.len(), 2);
        let mut msgs = vec![user];
        assert_eq!(take_exchange(&mut msgs, "something else"), None);
        assert_eq!(msgs.len(), 1);
    }

    #[test]
    fn retry_is_offered_only_without_tools() {
        let msg = |role, blocks| UiMsg {
            id: "m".into(),
            role,
            blocks,
        };
        let user = msg(Role::User, vec![Block::Text("hi".into())]);
        let text = msg(Role::Assistant, vec![Block::Text("yo".into())]);
        let ran = msg(Role::Assistant, vec![tool("bash", ToolUi::Done)]);
        assert_eq!(retry_prompt(&[user.clone(), text]), Some("hi"));
        assert_eq!(retry_prompt(&[user.clone(), ran]), None);
        assert_eq!(retry_prompt(&[user]), None);
    }

    /// The web version stores calls to added servers under their own type.
    #[test]
    fn web_mcp_calls_are_tools() {
        let call = json!({ "type": "dynamic-tool", "toolName": "mcp__x__send", "toolCallId": "c",
                           "state": "output-available", "input": {"a": 1}, "output": "sent" });
        let mut msgs = vec![user_value("u", "hi"), assistant_value("a", "ok", &[call])];
        let shown: Vec<UiMsg> = msgs.iter().filter_map(ui_from_value).collect();
        assert!(shown[1].blocks.iter().any(|b| matches!(
            b, Block::Tool { name, output, .. } if name == "mcp__x__send" && output == "sent")));
        assert_eq!(retry_prompt(&shown), None);
        assert_eq!(
            to_model_msgs(&msgs).len(),
            3,
            "call and result reach the model"
        );
        assert!(take_exchange(&mut msgs, "hi").is_none());
        assert_eq!(msgs.len(), 2);
    }
}
