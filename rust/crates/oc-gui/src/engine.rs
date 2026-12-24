//! The engine bridge: owns a `tokio Runtime`, runs turns (prepare →
//! `context::fit_context` → `agent::run_turn`) on it, and talks to the
//! eframe thread over two channels. The UI polls [`Engine::poll`]
//! non-blockingly once per frame; every send pokes egui to repaint.

use oc_core::agent::{self, ApprovalCb, Event, PrepareOpts, Prepared};
use oc_core::config::{self, Config};
use oc_core::context::{self, CtxStats, Entry, FitOpts};
use oc_core::history::{self, Chat};
use oc_core::memory;
use oc_core::policy::Decision;
use oc_core::provider::{ChatClient, Msg};
use oc_core::tools;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

use crate::logic::{
    self, entries_from_history, new_id, pretty_input, title_from, tool_part, transcript,
    user_value, with_refs, OverflowAction, TurnRec,
};

/// UI → engine.
pub enum Cmd {
    /// Run one user turn (skill = name + pre-expanded body). `turn` is the
    /// UI's sequence number: events come back tagged so a cancelled turn's
    /// late emissions can't land in a newer chat.
    Send {
        turn: u64,
        chat_id: String,
        prompt: String,
        skill: Option<(String, String)>,
        files: Vec<String>,
        /// The chat's folder (not necessarily the config's current one).
        workspace: String,
    },
    /// Abort the running turn (pending approvals deny themselves).
    Cancel,
    /// Manual `/compact`: force-summarize this chat's history.
    Compact {
        turn: u64,
        chat_id: String,
        workspace: String,
    },
    /// The app is closing: stop and save the running turn, then answer.
    Shutdown { done: Sender<()> },
    /// Delete a chat; its running turn, if any, is stopped and not saved.
    Delete { chat_id: String },
    /// Refresh the model catalog (providers with a key, plus local servers).
    FetchModels,
    /// Look for a newer release now and then, for as long as the app runs.
    WatchUpdates,
    /// MCP status for the settings tab: connect every configured server
    /// (`get_mcp`), optionally reconnecting one first. Turn `0` = global.
    Mcp { reconnect: Option<String> },
}

/// engine → UI.
pub enum Ev {
    /// A newer version is out.
    Update(String),
    TextDelta(String),
    ToolStart {
        id: String,
        name: String,
        input: String,
    },
    ToolEnd {
        id: String,
        name: String,
        output: String,
        ok: bool,
    },
    /// The turn is waiting on the user; `reply` resolves the approval.
    Approval {
        id: String,
        tool: String,
        pretty_input: String,
        reply: oneshot::Sender<Decision>,
    },
    Usage {
        input: u64,
        output: u64,
    },
    /// The turn is over: final context stats (None on failure).
    TurnDone {
        stats: Option<CtxStats>,
    },
    Error(String),
    Note(String),
    Compacted {
        stats: CtxStats,
    },
    Models(Vec<ModelGroup>),
    /// The chat's file changed outside its running turn: a stopped turn was
    /// written, or the chat was deleted (turn `0`).
    Saved {
        chat_id: String,
    },
    /// MCP server states + tools for the settings tab (turn `0`).
    McpStatus(BTreeMap<String, oc_core::mcp::McpStatus>),
}

/// One engine event tagged with the turn that produced it (`0` = global,
/// e.g. the model catalog).
pub struct Marked {
    pub turn: u64,
    pub ev: Ev,
}

#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub id: String,
    pub context_window: u64,
}

#[derive(Clone, Debug)]
pub struct ModelGroup {
    pub name: String,
    pub models: Vec<ModelInfo>,
    pub error: Option<String>,
}

type Repaint = Arc<dyn Fn() + Send + Sync>;

/// A channel sender bound to one turn's sequence number; every event it
/// emits carries the tag so the UI can drop stale ones.
#[derive(Clone)]
pub struct Tagged {
    tx: Sender<Marked>,
    turn: u64,
}

impl Tagged {
    fn new(tx: Sender<Marked>, turn: u64) -> Self {
        Tagged { tx, turn }
    }
}

pub struct Engine {
    rt: tokio::runtime::Runtime,
    // Async channel: a std mpsc recv() would block a worker thread and
    // Runtime::drop would wait for it forever on shutdown.
    cmd_tx: tokio::sync::mpsc::UnboundedSender<Cmd>,
    ev_rx: Receiver<Marked>,
    /// The supervisor task: owns the current turn handle for Cancel.
    supervisor: tokio::task::JoinHandle<()>,
}

/// How often a reply that is still streaming is written to its chat.
const AUTOSAVE: Duration = Duration::from_secs(5);

impl Engine {
    pub fn new(repaint: Repaint) -> Self {
        Self::with_autosave(repaint, AUTOSAVE)
    }

    pub fn with_autosave(repaint: Repaint, every: Duration) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
        let (ev_tx, ev_rx) = mpsc::channel::<Marked>();
        let supervisor = rt.spawn(supervisor(cmd_rx, ev_tx, repaint, every));
        Engine {
            rt,
            cmd_tx,
            ev_rx,
            supervisor,
        }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Save the running turn before the process ends; false when that took
    /// longer than `wait`.
    pub fn shutdown(&self, wait: Duration) -> bool {
        let (done, saved) = mpsc::channel();
        self.send(Cmd::Shutdown { done });
        saved.recv_timeout(wait).is_ok()
    }

    /// Everything the engine posted since the last frame.
    pub fn poll(&self) -> Vec<Marked> {
        self.ev_rx.try_iter().collect()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.supervisor.abort();
        let _ = &self.rt; // dropping the runtime aborts running turns
    }
}

/// The running turn's saveable state; `None` before it has read the chat and
/// after its final save.
type Live = Arc<Mutex<Option<LiveTurn>>>;

/// Everything needed to write a turn to its chat file at any moment.
struct LiveTurn {
    chat_id: String,
    /// Set for a chat that has none yet, and only until the first save: a
    /// rename while the reply runs must stick.
    title: Option<String>,
    workspace: String,
    /// The chat's messages before this turn.
    base: Vec<Value>,
    user: Value,
    rec: TurnRec,
    /// How much of `rec.text` the last save wrote.
    saved: usize,
}

impl LiveTurn {
    fn save(&mut self) -> Result<(), String> {
        history::save_chat(&Chat {
            id: self.chat_id.clone(),
            title: self.title.clone(),
            updated: Some(now_ms()),
            messages: Some(transcript(&self.base, &self.user, &self.rec)),
            workspace: Some(self.workspace.clone()),
            ..Chat::default()
        })
        .map_err(|e| format!("This chat couldn't be saved: {e}"))?;
        self.title = None;
        self.saved = self.rec.text.len();
        Ok(())
    }
}

/// Write the text that streamed in since the last save. Done under the lock,
/// so it can't land after the final save or a delete has taken the turn.
fn autosave(live: &Live) {
    if let Some(t) = lock(live).as_mut() {
        if t.rec.text.len() != t.saved {
            let _ = t.save(); // the final save reports a lasting problem
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The one task Stop acts on. Only a turn or a compaction goes in here:
/// storing anything else would detach the running turn from Stop.
#[derive(Default)]
struct TurnSlot {
    task: Option<(String, tokio::task::JoinHandle<()>, Live)>,
}

impl TurnSlot {
    fn start(&mut self, chat_id: String, handle: tokio::task::JoinHandle<()>, live: Live) {
        self.task = Some((chat_id, handle, live));
    }

    /// Abort the task; its unsaved turn, if it had one.
    async fn abort(&mut self) -> Option<LiveTurn> {
        let (_, handle, live) = self.task.take()?;
        handle.abort();
        let _ = handle.await; // no late event may touch the record we save
        let turn = lock(&live).take();
        turn
    }

    /// Abort the task and save what it produced; the chat id when something
    /// was saved.
    async fn cancel(&mut self) -> Option<(String, Result<(), String>)> {
        let mut turn = self.abort().await?;
        let saved = turn.save();
        Some((turn.chat_id, saved))
    }

    fn is_running(&self, chat_id: &str) -> bool {
        self.task.as_ref().is_some_and(|(id, ..)| id == chat_id)
    }
}

async fn supervisor(
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<Cmd>,
    ev_tx: Sender<Marked>,
    repaint: Repaint,
    every: Duration,
) {
    let mut slot = TurnSlot::default();
    while let Some(cmd) = cmd_rx.recv().await {
        // One turn at a time: a new one replaces (and saves) the old.
        if matches!(
            cmd,
            Cmd::Cancel | Cmd::Send { .. } | Cmd::Compact { .. } | Cmd::Shutdown { .. }
        ) {
            if let Some((chat_id, saved)) = slot.cancel().await {
                let tagged = Tagged::new(ev_tx.clone(), 0);
                match saved {
                    Ok(()) => emit(&tagged, &repaint, Ev::Saved { chat_id }),
                    Err(e) => emit(&tagged, &repaint, Ev::Error(e)),
                }
            }
        }
        let rp = Arc::clone(&repaint);
        match cmd {
            Cmd::Cancel => {}
            Cmd::Shutdown { done } => {
                let _ = done.send(());
                break; // nothing may start once the app is closing
            }
            Cmd::Delete { chat_id } => {
                if slot.is_running(&chat_id) {
                    slot.abort().await;
                }
                let _ = history::delete_chat(&chat_id);
                emit(&Tagged::new(ev_tx.clone(), 0), &rp, Ev::Saved { chat_id });
            }
            Cmd::FetchModels => {
                let tagged = Tagged::new(ev_tx.clone(), 0); // global data
                tokio::spawn(async move {
                    let groups = fetch_models().await;
                    emit(&tagged, &rp, Ev::Models(groups));
                });
            }
            Cmd::WatchUpdates => {
                let tagged = Tagged::new(ev_tx.clone(), 0); // global data
                tokio::spawn(async move {
                    loop {
                        // Read each time, so turning it off takes effect.
                        if config::load().is_ok_and(|c| c.check_updates != Some(false)) {
                            if let Some(v) = oc_core::update::check(env!("OC_VERSION")).await {
                                emit(&tagged, &rp, Ev::Update(v));
                            }
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
                    }
                });
            }
            Cmd::Mcp { reconnect } => {
                let tagged = Tagged::new(ev_tx.clone(), 0); // global data
                tokio::spawn(async move {
                    let status = mcp_refresh(reconnect).await;
                    emit(&tagged, &rp, Ev::McpStatus(status));
                });
            }
            Cmd::Send {
                turn,
                chat_id,
                prompt,
                skill,
                files,
                workspace,
            } => {
                let tagged = Tagged::new(ev_tx.clone(), turn);
                let live = Live::default();
                let live2 = Arc::clone(&live);
                slot.start(
                    chat_id.clone(),
                    tokio::spawn(async move {
                        run_send(
                            chat_id, prompt, skill, files, workspace, live2, every, &tagged, &rp,
                        )
                        .await;
                    }),
                    live,
                );
            }
            Cmd::Compact {
                turn,
                chat_id,
                workspace,
            } => {
                let tagged = Tagged::new(ev_tx.clone(), turn);
                slot.start(
                    chat_id.clone(),
                    tokio::spawn(async move {
                        run_compact(chat_id, workspace, &tagged, &rp).await;
                    }),
                    Live::default(),
                );
            }
        }
    }
}

fn emit(ev: &Tagged, repaint: &Repaint, e: Ev) {
    let _ = ev.tx.send(Marked {
        turn: ev.turn,
        ev: e,
    });
    repaint();
}

/// The model/key gate every task shares: resolve the config's model or say
/// what's missing (P4a shows the inline key form for the key case).
pub fn gate(cfg: &Config) -> Result<(Config, ChatClient), String> {
    let (provider, model_id, keys) = config::resolve_model(cfg, &cfg.model)?;
    if keys.is_empty() && provider.local != Some(true) {
        return Err(format!(
            "Add a key for {} ({}) in Settings \u{2192} Providers.",
            provider.name, provider.key_name
        ));
    }
    let client = ChatClient::new(
        provider.base_url.clone(),
        keys,
        provider.local.unwrap_or(false),
        model_id,
    );
    Ok((cfg.clone(), client))
}

/// Per-turn token usage for the meter and history.
#[derive(Default)]
struct TurnAcc {
    usage: (u64, u64),
    first_input: Option<u64>,
    last: Option<(u64, u64)>,
}

#[allow(clippy::too_many_arguments)] // one call site, unpacking Cmd::Send
async fn run_send(
    chat_id: String,
    prompt: String,
    skill: Option<(String, String)>,
    files: Vec<String>,
    workspace: String,
    live: Live,
    every: Duration,
    ev: &Tagged,
    repaint: &Repaint,
) {
    let cfg0 = match config::load() {
        Ok(c) => Config { workspace, ..c },
        Err(e) => {
            emit(ev, repaint, Ev::Error(format!("config: {e}")));
            emit(ev, repaint, Ev::TurnDone { stats: None });
            return;
        }
    };
    let prompt = with_refs(&prompt, &files);

    // The transcript: everything on disk plus this turn's user message. A
    // file that exists but can't be read must not be mistaken for a new chat.
    let chat = match history::load_chat(&chat_id) {
        Ok(c) => c,
        Err(_) if !history::chat_exists(&chat_id) => Chat::default(),
        Err(e) => {
            let msg = format!("This chat's file can't be read, so nothing was sent: {e}");
            emit(ev, repaint, Ev::Error(msg));
            emit(ev, repaint, Ev::TurnDone { stats: None });
            return;
        }
    };
    let base = chat.messages.clone().unwrap_or_default();
    let mut entries = entries_from_history(&base);
    let user_id = new_id();
    entries.push(Entry::user(user_id.clone(), prompt.clone()));
    let mut turn = LiveTurn {
        chat_id: chat_id.clone(),
        title: chat.title.is_none().then(|| title_from(&prompt)),
        workspace: cfg0.workspace.clone(),
        base,
        user: user_value(&user_id, &prompt),
        rec: TurnRec::default(),
        saved: 0,
    };
    if let Err(e) = turn.save() {
        emit(ev, repaint, Ev::Error(e));
        emit(ev, repaint, Ev::TurnDone { stats: None });
        return;
    }
    *lock(&live) = Some(turn);
    // Every exit saves what the turn produced, then clears `live` so a late
    // Stop can't write it again.
    let finish = |final_text: Option<String>| {
        if let Some(mut t) = lock(&live).take() {
            if let Some(text) = final_text {
                t.rec.text = text;
            }
            if let Err(e) = t.save() {
                emit(ev, repaint, Ev::Error(e));
            }
        }
    };
    let fail = |ev: &Tagged, repaint: &Repaint, msg: String| {
        finish(None);
        emit(ev, repaint, Ev::Error(msg));
        emit(ev, repaint, Ev::TurnDone { stats: None });
    };

    let (cfg, client) = match gate(&cfg0) {
        Ok(x) => x,
        Err(e) => {
            fail(ev, repaint, e);
            return;
        }
    };

    let mut prepared: Prepared = match agent::prepare(
        &cfg,
        &prompt,
        PrepareOpts {
            headless: false,
            chat_id: Some(chat_id.clone()),
            skill: skill.as_ref().map(|(n, _)| n.clone()),
            ask: None,
        },
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            fail(ev, repaint, e);
            return;
        }
    };
    if let Some(reason) = &prepared.blocked {
        fail(
            ev,
            repaint,
            format!("Blocked by UserPromptSubmit hook: {reason}"),
        );
        return;
    }
    if let Some((name, body)) = &skill {
        prepared
            .system
            .push_str(&format!("\n\n# Skill: {name}\n{body}"));
    }
    let base_system = prepared.system.clone();

    // Events: forward to the UI, remember tool parts for the transcript.
    let acc: Arc<Mutex<TurnAcc>> = Arc::new(Mutex::new(TurnAcc::default()));
    let sink_acc = Arc::clone(&acc);
    let sink_live = Arc::clone(&live);
    let ev2 = ev.clone();
    let rp2 = Arc::clone(repaint);
    prepared.events = Some(Arc::new(move |e: Event| match e {
        Event::ToolStart { id, name, input } => {
            if let Some(t) = lock(&sink_live).as_mut() {
                t.rec
                    .running
                    .insert(id.clone(), (name.clone(), input.clone()));
                let _ = t.save(); // quitting mid-call must leave a trace of it
            }
            emit(&ev2, &rp2, Ev::ToolStart { id, name, input });
        }
        Event::ToolEnd {
            id,
            name,
            output,
            ok,
        } => {
            if let Some(t) = lock(&sink_live).as_mut() {
                let (_, input) = t.rec.running.remove(&id).unwrap_or_default();
                t.rec.parts.push(tool_part(&id, &name, &input, &output, ok));
                if !t.rec.text.is_empty() && !t.rec.text.ends_with('\n') {
                    t.rec.text.push_str("\n\n"); // the next step starts a paragraph
                }
                let _ = t.save(); // the final save reports a lasting problem
            }
            emit(
                &ev2,
                &rp2,
                Ev::ToolEnd {
                    id,
                    name,
                    output,
                    ok,
                },
            );
        }
        Event::FileChanged { .. } => {}
        Event::Usage { input, output } => {
            let mut a = sink_acc.lock().unwrap_or_else(|x| x.into_inner());
            a.usage = (a.usage.0 + input, a.usage.1 + output);
            a.first_input.get_or_insert(input);
            a.last = Some((input, output));
            emit(&ev2, &rp2, Ev::Usage { input, output });
        }
    }));

    // Approval: one oneshot per ask; the UI answers or drops it (deny).
    let approval: ApprovalCb = {
        let ev = ev.clone();
        let rp = Arc::clone(repaint);
        let live = Arc::clone(&live);
        Arc::new(move |call| {
            let live = Arc::clone(&live);
            let ev = ev.clone();
            let rp = Arc::clone(&rp);
            Box::pin(async move {
                let awaiting = |id: Option<String>| {
                    if let Some(t) = lock(&live).as_mut() {
                        t.rec.awaiting = id;
                    }
                };
                awaiting(Some(call.id.clone()));
                let (tx, rx) = oneshot::channel();
                emit(
                    &ev,
                    &rp,
                    Ev::Approval {
                        id: call.id.clone(),
                        tool: call.name.clone(),
                        pretty_input: pretty_input(&call.name, &call.arguments),
                        reply: tx,
                    },
                );
                let answer = rx.await;
                awaiting(None);
                match answer {
                    Ok(Decision::Run) => Decision::Run,
                    Ok(d) => d,
                    // Dropped (turn cancelled / card gone) = deny.
                    Err(_) => Decision::Denied("Approval dismissed".to_string()),
                }
            })
        })
    };

    let tool_count = tools::tool_defs().len() + prepared.dynamic.len();

    // Overflow retry (route.ts): shrink the learned window, re-fit, once.
    let mut attempt = 0u8;
    loop {
        let mut sink = memory::StoreSink::new(&cfg);
        let fit = context::fit_context(
            FitOpts {
                chat_id: Some(&chat_id),
                messages: entries.clone(),
                cfg: &cfg,
                system: &prepared.system,
                memories: "",
                tool_count,
                force: attempt > 0,
            },
            &context::summarizer_for(client.clone()),
            &mut sink,
        )
        .await;
        let context::Fit {
            messages: prior,
            summary,
            stats,
            estimate_no_overhead,
        } = fit;
        prepared.system = match &summary {
            Some(s) => format!(
                "{base_system}\n\n# Earlier conversation (summary; older messages were compacted)\n{s}"
            ),
            None => base_system.clone(),
        };
        prepared.window = stats.window;
        prepared.overhead = context::tokens(prepared.system.len()) + stats.parts.tool_defs;
        prepared.prior = prior;
        // The turn's own user prompt travels through `run_turn`, not prior.
        if let Some(Msg::User { content }) = prepared.prior.last() {
            if *content == prompt {
                prepared.prior.pop();
            }
        }

        let result = {
            let ev = ev.clone();
            let rp = Arc::clone(repaint);
            let live = Arc::clone(&live);
            let mut on_text = |t: &str| {
                if let Some(turn) = lock(&live).as_mut() {
                    turn.rec.text.push_str(t);
                }
                emit(&ev, &rp, Ev::TextDelta(t.to_string()));
            };
            let run = agent::run_turn(
                &client,
                &prepared,
                &prompt,
                cfg.effort,
                &approval,
                &mut on_text,
            );
            tokio::pin!(run);
            // The timer lives in this task, so Stop ends both together.
            loop {
                tokio::select! {
                    result = &mut run => break result,
                    _ = tokio::time::sleep(every) => autosave(&live),
                }
            }
        };

        match result {
            Ok(turn) => {
                let (usage, first_input, last) = {
                    let a = lock(&acc);
                    (a.usage, a.first_input, a.last)
                };
                finish(Some(turn.text));
                let _ = history::add_usage(&chat_id, usage.0, usage.1);
                context::learn_overhead(Some(&chat_id), first_input, estimate_no_overhead);

                // The meter: the provider's real step-1 input + this turn's
                // output (route.ts messageMetadata finish).
                let mut stats = stats;
                if let Some((input, _)) = last {
                    stats.parts.messages += usage.1;
                    stats.used = input + usage.1;
                    stats.real = Some(true);
                }
                emit(ev, repaint, Ev::TurnDone { stats: Some(stats) });
                return;
            }
            Err(e) => {
                let msg = e.to_string();
                let tools_ran = lock(&live)
                    .as_ref()
                    .is_some_and(|t| !t.rec.parts.is_empty());
                match logic::overflow_action(&msg, attempt, tools_ran) {
                    OverflowAction::Retry => {
                        attempt += 1;
                        emit(
                            ev,
                            repaint,
                            Ev::Note("Context overflow: shrinking the window and compacting, then retrying once…".into()),
                        );
                        // The forced compaction still helps if this can't be saved.
                        let _ = context::shrink_window(&cfg, &chat_id);
                        continue;
                    }
                    OverflowAction::Fail(user_msg) => {
                        fail(ev, repaint, user_msg);
                        return;
                    }
                }
            }
        }
    }
}

async fn run_compact(chat_id: String, workspace: String, ev: &Tagged, repaint: &Repaint) {
    let cfg0 = match config::load() {
        Ok(c) => Config { workspace, ..c },
        Err(e) => {
            emit(ev, repaint, Ev::Error(format!("config: {e}")));
            return;
        }
    };
    let (cfg, client) = match gate(&cfg0) {
        Ok(x) => x,
        Err(e) => {
            emit(ev, repaint, Ev::Error(e));
            return;
        }
    };
    let chat = history::load_chat(&chat_id).unwrap_or_default();
    let entries = entries_from_history(chat.messages.as_deref().unwrap_or(&[]));
    let prepared = match agent::prepare(
        &cfg,
        "",
        PrepareOpts {
            headless: false,
            chat_id: Some(chat_id.clone()),
            skill: None,
            ask: None,
        },
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            emit(ev, repaint, Ev::Error(e));
            return;
        }
    };
    let tool_count = tools::tool_defs().len() + prepared.dynamic.len();
    let mut sink = memory::StoreSink::new(&cfg);
    let fit = context::fit_context(
        FitOpts {
            chat_id: Some(&chat_id),
            messages: entries,
            cfg: &cfg,
            system: &prepared.system,
            memories: "",
            tool_count,
            force: true,
        },
        &context::summarizer_for(client),
        &mut sink,
    )
    .await;
    if fit.stats.compacted_now == 0 {
        emit(ev, repaint, Ev::Note("Nothing to compact yet.".into()));
    } else {
        emit(
            ev,
            repaint,
            Ev::Note(format!(
                "Context compacted: {} older messages summarized. The full transcript is still here.",
                fit.stats.compacted_now
            )),
        );
    }
    emit(ev, repaint, Ev::Compacted { stats: fit.stats });
}

/// The MCP tab's status poll (TS `GET /api/status?what=mcp`): connect every
/// configured server through the shared cache, reconnecting one first when
/// asked. Servers whose config JSON no longer parses are simply not listed.
async fn mcp_refresh(reconnect: Option<String>) -> BTreeMap<String, oc_core::mcp::McpStatus> {
    let Ok(cfg) = config::load() else {
        return oc_core::mcp::status().await;
    };
    let mut servers = BTreeMap::new();
    for (name, v) in &cfg.mcp_servers {
        if let Ok(s) = serde_json::from_value::<oc_core::mcp::McpServer>(v.clone()) {
            servers.insert(name.clone(), s);
        }
    }
    if let Some(name) = reconnect {
        if let Some(s) = servers.get(&name) {
            oc_core::mcp::reconnect(&name, s).await;
        }
    }
    oc_core::mcp::get_mcp(&servers).await.status
}

/// Port of `app/api/models/route.ts`: the catalog for every provider with
/// a key (or a local server that answers), window per model resolved.
async fn fetch_models() -> Vec<ModelGroup> {
    let cfg = match config::load() {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let http = reqwest::Client::new();
    let mut out = Vec::new();
    let mut found = std::collections::BTreeMap::new();
    for p in config::all_providers(&cfg) {
        let keys: Vec<String> = cfg
            .keys
            .get(&p.id)
            .map(|ks| ks.iter().filter(|k| !k.is_empty()).cloned().collect())
            .unwrap_or_default();
        if keys.is_empty() && p.local != Some(true) {
            continue;
        }
        let url = format!("{}/models", p.base_url.trim_end_matches('/'));
        let mut req = http.get(&url).timeout(std::time::Duration::from_secs(8));
        if !keys.is_empty() && p.local != Some(true) {
            req = req.header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", keys[0]),
            );
        }
        let group = match req.send().await {
            Ok(r) if r.status().is_success() => match r.json::<Value>().await {
                Ok(data) => {
                    let mut models: Vec<ModelInfo> = data
                        .get("data")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(|m| {
                                    let raw = m.get("id").and_then(Value::as_str)?;
                                    let id =
                                        format!("{}/{}", p.id, raw.trim_start_matches("models/"));
                                    let reported = m
                                        .get("context_length")
                                        .or_else(|| m.get("context_window"))
                                        .or_else(|| m.get("max_input_tokens"))
                                        .or_else(|| {
                                            m.get("top_provider")
                                                .and_then(|t| t.get("context_length"))
                                        })
                                        .and_then(Value::as_u64);
                                    let reported = reported.filter(|n| *n >= 1000);
                                    if let Some(n) = reported {
                                        found.insert(id.clone(), n);
                                    }
                                    Some(ModelInfo {
                                        // #48: override > global > reported > table > 32k,
                                        // applied per request like the TS route.
                                        context_window: config::window_for(&cfg, &id, reported),
                                        id,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    models.sort_by(|a, b| a.id.cmp(&b.id));
                    ModelGroup {
                        name: p.name.clone(),
                        models,
                        error: None,
                    }
                }
                Err(e) => ModelGroup {
                    name: p.name.clone(),
                    models: vec![],
                    error: Some(e.to_string()),
                },
            },
            Ok(r) => ModelGroup {
                name: p.name.clone(),
                models: vec![],
                error: Some(format!("HTTP {}", r.status())),
            },
            Err(e) => ModelGroup {
                name: p.name.clone(),
                models: vec![],
                error: Some(e.to_string()),
            },
        };
        // A local server that isn't running is simply not offered.
        if group.error.is_some() && keys.is_empty() {
            continue;
        }
        out.push(group);
    }
    // The list is still useful when the sizes can't be saved.
    let _ = config::save_reported_windows(&found);
    out
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
