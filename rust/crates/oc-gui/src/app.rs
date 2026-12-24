//! App state and dispatch: engine events → display model, composer
//! semantics (send/queue #68/recall #50/slash), sidebar actions, config
//! saves. Rendering lives in `views.rs`.

use oc_core::commands::{self, Command};
use oc_core::config::{self, Config, Effort, Mode};
use oc_core::context::CtxStats;
use oc_core::diff::FileChange;
use oc_core::history::{self, Chat, ChatSummary};
use oc_core::jail;
use oc_core::memory;
use oc_core::policy::Decision;
use oc_core::skills::{self, By};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::oneshot;

use crate::engine::{Cmd, Engine, Ev, ModelGroup};
use crate::logic::{
    self, folder_name, new_id, slash_insert, slash_matches, title_from, ui_from_value, with_refs,
    Block, ChatFolder, ChatLoads, Queue, QueueItem, Recall, Role, ToolUi, UiMsg, HISTORY_CAP,
    QUEUE_CAP,
};
use crate::review::{PendingQuestion, ReviewState};
use crate::transcript::Heights;
use eframe::egui;
use egui_commonmark::CommonMarkCache;

pub struct PendingApproval {
    pub id: String,
    pub tool: String,
    pub pretty: String,
    /// The diff to approve, for a write that would succeed.
    pub change: Option<FileChange>,
    pub new_file: bool,
    pub reply: oneshot::Sender<Decision>,
}

/// What the main area shows: the chat, or one of the P4b panels.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Chat,
    Settings,
    Schedules,
    Memory,
}

/// Background-thread results (plugin loads/install, memory search) drained
/// once per frame, like the engine's events.
pub enum Bg {
    Plugins(Result<crate::settings::PluginData, String>),
    Memory(Result<Vec<oc_core::memory::Memory>, String>),
    Chats(Vec<ChatSummary>),
    Setup(crate::onboarding::SetupMsg),
}

pub struct App {
    pub engine: Engine,
    pub cfg: Config,
    /// The settings file can't be read; nothing may be saved over it.
    pub cfg_error: Option<String>,
    /// Startup: inline single-field key entry (P4b owns the full forms).
    pub key_input: String,

    pub chat_id: String,
    pub title: String,
    /// The folder this chat works in; `cfg.workspace` is where new chats start.
    pub chat_workspace: String,
    /// Why this chat can't run: its folder is gone or too broad.
    pub folder_problem: Option<String>,
    pub msgs: Vec<UiMsg>,
    pub chats: Vec<ChatSummary>,
    pub chat_loads: ChatLoads,
    pub chat_q: String,
    /// `chats` under their headings, and the midnight that was computed with.
    pub groups: Vec<logic::ChatGroup>,
    pub grouped_at: i64,
    pub sidebar_open: bool,
    pub model_q: String,
    /// Put the cursor in the message box on the next frame.
    pub focus_composer: bool,

    pub composer: String,
    pub composer_focused: bool,
    pub recall: Recall,
    pub sent: Vec<String>,
    pub queue: Queue,
    pub attachments: Vec<String>,
    pub slash_idx: usize,

    pub busy: bool,
    was_busy: bool,
    drain_local: bool,
    pub pending: Option<PendingApproval>,
    pub review: ReviewState,

    pub note: Option<String>,
    pub error: Option<String>,
    pub meter: Option<CtxStats>,
    pub live_used: Option<u64>,
    pub models: Option<Vec<ModelGroup>>,
    models_requested: bool,
    /// A newer version that is out, e.g. `0.5.0`.
    pub update: Option<String>,
    /// Smaller windows this chat learned from overflows, by model.
    window_caps: indexmap::IndexMap<String, u64>,

    pub renaming: Option<(String, String)>,
    pub confirm_del: Option<String>,
    pub md_caches: HashMap<String, CommonMarkCache>,
    /// Heights of the messages that needn't be laid out every frame.
    pub heights: Heights,
    /// The guided first start, while it is on screen.
    pub setup: Option<crate::onboarding::Setup>,
    /// A menu asked for by its shortcut, until the message box opens it.
    pub menu_key: Option<crate::shortcuts::Action>,
    pub show_shortcuts: bool,
    /// Wakes the window when a background thread has a result.
    pub ctx: egui::Context,
    /// P4b: which panel owns the main area.
    pub view: View,
    pub st: crate::settings::SettingsUi,
    pub sched: crate::panels::SchedUi,
    pub mem: crate::panels::MemUi,
    pub bg_tx: std::sync::mpsc::Sender<Bg>,
    bg_rx: std::sync::mpsc::Receiver<Bg>,
    /// Text the app wrote into the composer this frame (recall/slash), so
    /// the TextEdit's `changed` can tell keystrokes from programmatic sets.
    pub last_programmatic: Option<String>,
    /// Monotonic turn id: events from older (cancelled) turns are dropped.
    turn_seq: u64,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (cfg, cfg_error, note) = match config::load_noting() {
            Ok((c, restored)) => (
                c,
                None,
                restored.map(|damaged| {
                    format!(
                        "Your settings file was damaged, so the last good copy was restored. The damaged file is kept as {}.",
                        damaged.file_name().unwrap_or_default().to_string_lossy()
                    )
                }),
            ),
            Err(e) => (Config::default(), Some(e.to_string()), None),
        };
        crate::theme::install(&cc.egui_ctx);
        crate::theme::set_choice(&cc.egui_ctx, cfg.theme.as_deref());
        let ctx = cc.egui_ctx.clone();
        let engine = Engine::new(Arc::new(move || ctx.request_repaint()));
        let (bg_tx, bg_rx) = std::sync::mpsc::channel();
        // #15: record runs missed while the app was closed, then tick.
        oc_core::schedule::ensure_scheduler();
        let chat_workspace = cfg.workspace.clone();
        let mut app = App {
            engine,
            cfg,
            cfg_error,
            key_input: String::new(),
            chat_id: new_id(),
            title: String::new(),
            chat_workspace,
            folder_problem: None,
            msgs: Vec::new(),
            chats: Vec::new(),
            chat_loads: Default::default(),
            chat_q: String::new(),
            groups: Vec::new(),
            grouped_at: 0, // grouped on the first frame
            sidebar_open: true,
            model_q: String::new(),
            focus_composer: true,
            composer: String::new(),
            composer_focused: false,
            recall: Recall::default(),
            sent: Vec::new(),
            queue: Queue::default(),
            attachments: Vec::new(),
            slash_idx: 0,
            busy: false,
            was_busy: false,
            drain_local: false,
            pending: None,
            review: Default::default(),
            note,
            error: None,
            meter: None,
            live_used: None,
            models: None,
            models_requested: false,
            update: None,
            window_caps: Default::default(),
            renaming: None,
            confirm_del: None,
            md_caches: HashMap::new(),
            heights: Default::default(),
            setup: None,
            menu_key: None,
            show_shortcuts: false,
            ctx: cc.egui_ctx.clone(),
            last_programmatic: None,
            turn_seq: 0,
            view: View::Chat,
            st: Default::default(),
            sched: Default::default(),
            mem: Default::default(),
            bg_tx,
            bg_rx,
        };
        app.reset_models();
        app.refresh_chats();
        if app.cfg_error.is_none() {
            app.begin_setup();
        }
        app.engine.send(Cmd::WatchUpdates);
        app
    }

    // ------------------------------------------------------------ engine I/O

    pub fn poll_engine(&mut self) {
        for marked in self.engine.poll() {
            // A write happened whether or not its turn is still wanted.
            if let Ev::FileChanged {
                path,
                before,
                after,
                omitted,
            } = marked.ev
            {
                if let Some(chat) = &marked.chat_id {
                    self.review.record(chat, path, before, after, omitted);
                }
                continue;
            }
            // A cancelled/switched-away turn's late events are dropped.
            if marked.turn != 0 && marked.turn != self.turn_seq {
                continue;
            }
            match marked.ev {
                // One chat on screen for now: nothing queues behind another.
                // Recorded above.
                Ev::Waiting | Ev::Started | Ev::FileChanged { .. } => {}
                Ev::TextDelta(t) => self.on_text(t),
                Ev::ToolStart { id, name, input } => self.on_tool_start(id, name, input),
                Ev::ToolEnd {
                    id,
                    name,
                    output,
                    outcome,
                } => self.on_tool_end(id, name, output, outcome.into()),
                Ev::Approval {
                    id,
                    tool,
                    pretty_input,
                    change,
                    reply,
                } => {
                    let ws = std::path::Path::new(&self.chat_workspace);
                    let new_file = change.as_ref().is_some_and(|c| !ws.join(&c.path).exists());
                    self.review.reason.clear();
                    self.uncover_chat();
                    // Only one ask at a time; a replaced card drops its
                    // sender, which denies the older ask.
                    self.pending = Some(PendingApproval {
                        id,
                        tool,
                        pretty: pretty_input,
                        change,
                        new_file,
                        reply,
                    });
                }
                Ev::Usage { input, output } => {
                    self.live_used = Some(input + output);
                }
                Ev::TurnDone { stats, .. } => {
                    if let Some(s) = stats {
                        self.meter = Some(s);
                    }
                    self.reload_window_caps();
                    self.live_used = None;
                    self.busy = false;
                    self.pending = None;
                    self.review.question = None;
                    self.refresh_chats();
                }
                Ev::Error(m) => self.error = Some(m),
                Ev::Note(n) => self.note = Some(n),
                Ev::Compacted { stats } => {
                    self.meter = Some(stats);
                    self.refresh_chats();
                }
                Ev::Question {
                    id,
                    question,
                    reply,
                } => {
                    self.review.answer.clear();
                    self.uncover_chat();
                    self.review.question = Some(PendingQuestion {
                        id,
                        question,
                        reply,
                    });
                }
                Ev::Saved => {
                    self.refresh_chats();
                    // Reopened before the stopped turn was written: show it.
                    if marked.chat_id.as_ref() == Some(&self.chat_id) && !self.busy {
                        self.reload_messages();
                    }
                }
                Ev::Update(v) => self.update = Some(v),
                Ev::Models(groups) => self.models = Some(groups),
                Ev::McpStatus(status) => self.st.mcp_status = Some(status),
            }
        }
    }

    /// Background-thread results: plugin loads/installs and memory searches.
    pub fn poll_bg(&mut self) {
        let arrived: Vec<Bg> = self.bg_rx.try_iter().collect();
        for msg in arrived {
            match msg {
                Bg::Chats(list) => {
                    let (list, again) = self.chat_loads.finish(list);
                    if let Some(list) = list {
                        self.chats = list;
                        self.regroup();
                    }
                    if again {
                        self.load_chats();
                    }
                }
                Bg::Setup(msg) => self.on_setup(msg),
                Bg::Plugins(r) => {
                    self.st.plugin_busy = None;
                    match r {
                        Ok(data) => {
                            self.st.plugins = Some(data);
                            self.st.plugin_err = None;
                        }
                        Err(e) => self.st.plugin_err = Some(e),
                    }
                }
                Bg::Memory(r) => {
                    self.mem.busy = false;
                    match r {
                        Ok(rows) => self.mem.results = Some(rows),
                        Err(e) => {
                            self.mem.err = Some(e);
                            self.mem.results = Some(Vec::new());
                        }
                    }
                }
            }
        }
    }

    /// #68: on each busy→idle transition send exactly one queued message;
    /// keep draining while the last deliver was a local slash command.
    pub fn drain_queue(&mut self) {
        let became_idle = self.was_busy && !self.busy;
        self.was_busy = self.busy;
        if logic::should_drain(self.busy, became_idle, self.queue.len(), self.drain_local) {
            if let Some(item) = self.queue.pop() {
                self.drain_local = !self.deliver(item.text, item.files);
            }
        }
    }

    /// "Send now" on a queue that Stop paused.
    pub fn send_queued(&mut self) {
        self.queue.resume();
        if !self.busy {
            if let Some(item) = self.queue.pop() {
                self.drain_local = !self.deliver(item.text, item.files);
            }
        }
    }

    pub fn handle_dropped(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for f in dropped {
            let path = f.path().to_path_buf();
            if path.as_os_str().is_empty() {
                self.note = Some(
                    "A dropped file had no path on disk; attach it with the paperclip instead."
                        .into(),
                );
            } else {
                self.attachments.push(path.to_string_lossy().into_owned());
            }
        }
    }

    fn on_text(&mut self, t: String) {
        if let Some(last) = self.msgs.last_mut() {
            if last.role == Role::Assistant {
                match last.blocks.last_mut() {
                    Some(Block::Text(s)) => s.push_str(&t),
                    _ => last.blocks.push(Block::Text(t)),
                }
                return;
            }
        }
        self.msgs.push(UiMsg {
            id: new_id(),
            role: Role::Assistant,
            blocks: vec![Block::Text(t)],
        });
    }

    fn on_tool_start(&mut self, id: String, name: String, input: String) {
        self.ensure_assistant();
        let last = self.msgs.last_mut().expect("assistant message exists");
        if last
            .blocks
            .iter()
            .any(|b| matches!(b, Block::Tool { call_id, .. } if *call_id == id))
        {
            return;
        }
        last.blocks.push(Block::Tool {
            call_id: id,
            name,
            input,
            state: ToolUi::Running,
            output: String::new(),
        });
    }

    fn on_tool_end(&mut self, id: String, name: String, output: String, end: ToolUi) {
        self.ensure_assistant();
        let last = self.msgs.last_mut().expect("assistant message exists");
        if let Some(b) = last
            .blocks
            .iter_mut()
            .find(|b| matches!(b, Block::Tool { call_id, .. } if *call_id == id))
        {
            if let Block::Tool {
                state, output: o, ..
            } = b
            {
                *state = end;
                *o = output;
            }
            return;
        }
        last.blocks.push(Block::Tool {
            call_id: id,
            name,
            input: String::new(),
            state: end,
            output,
        });
    }

    fn ensure_assistant(&mut self) {
        let needs = !matches!(self.msgs.last(), Some(m) if m.role == Role::Assistant);
        if needs {
            self.msgs.push(UiMsg {
                id: new_id(),
                role: Role::Assistant,
                blocks: Vec::new(),
            });
        }
    }

    // ------------------------------------------------------------ composer

    /// Returns true when the item starts a turn (busy follows).
    pub fn deliver(&mut self, text: String, files: Vec<String>) -> bool {
        let cmds = commands::slash_commands(&self.chat_cfg());
        if let Some((name, arg)) = commands::parse_command(&text, &cmds) {
            let builtin = commands::builtin_commands().iter().any(|c| c.name == name);
            if builtin {
                self.run_builtin(&name, &arg);
                return false;
            }
            // Skill or `.claude/commands` file: expand server-side style
            // (TS runSkill), then the turn gets that skill's grants.
            return match skills::load_skill(&self.chat_cfg(), &name, &arg, By::User) {
                Ok(l) => {
                    self.start_turn(text, Some((name, l.text)), files);
                    true
                }
                Err(e) => {
                    self.note = Some(e);
                    false
                }
            };
        }
        self.start_turn(text, None, files);
        true
    }

    fn start_turn(&mut self, text: String, skill: Option<(String, String)>, files: Vec<String>) {
        self.refresh_cfg();
        let display = with_refs(&text, &files);
        self.msgs.push(UiMsg {
            id: new_id(),
            role: Role::User,
            blocks: vec![Block::Text(display)],
        });
        self.error = None;
        self.note = None;
        self.busy = true;
        self.turn_seq += 1;
        self.engine.send(Cmd::Send {
            turn: self.turn_seq,
            chat_id: self.chat_id.clone(),
            prompt: text,
            skill,
            files,
            workspace: self.chat_workspace.clone(),
            retry: std::mem::take(&mut self.review.retrying),
        });
    }

    /// Send the last prompt again, in place of its reply.
    pub fn retry(&mut self) {
        if self.busy || self.folder_problem.is_some() {
            return;
        }
        let Some(prompt) = logic::retry_prompt(&self.msgs).map(str::to_string) else {
            return;
        };
        let end = self.msgs.len();
        self.review.retrying = true;
        if self.deliver(prompt, Vec::new()) {
            self.msgs.drain(end - 2..end);
        }
        self.review.retrying = false;
    }

    /// A card that needs an answer mustn't wait behind the changes panel.
    fn uncover_chat(&mut self) {
        if crate::changes_panel::narrow(&self.ctx) {
            self.review.panel_open = false;
        }
    }

    /// Every tool card open and in full, or one line each.
    pub fn toggle_tool_details(&mut self) {
        let on = self.cfg.show_tool_details != Some(true);
        self.update_cfg(|c| c.show_tool_details = Some(on));
        self.heights.clear(); // off-screen messages change height too
    }

    /// Port of `submit`: queue while busy (#68), else deliver.
    pub fn submit(&mut self) {
        if self.composer.trim().is_empty() && self.attachments.is_empty() {
            return;
        }
        if self.folder_problem.is_some() {
            return; // the banner says why, and the text stays in the box
        }
        let text = std::mem::take(&mut self.composer);
        let files = std::mem::take(&mut self.attachments);
        let cmds = commands::slash_commands(&self.chat_cfg());
        let local = commands::parse_command(&text, &cmds)
            .is_some_and(|(name, _)| commands::builtin_commands().iter().any(|c| c.name == name));
        if self.busy && !local {
            let dropped = self.queue.push(QueueItem {
                text: text.clone(),
                files,
            });
            if dropped {
                self.note = Some(format!(
                    "Queue full ({QUEUE_CAP}): dropped the oldest queued message."
                ));
            }
        } else if self.deliver(text.clone(), files) {
            self.queue.resume(); // a new message takes the queue along
        }
        if !text.trim().is_empty() {
            // Recall source: dedupe, newest last, capped (TS localStorage).
            self.sent.retain(|x| *x != text);
            self.sent.push(text);
            if self.sent.len() > HISTORY_CAP {
                let over = self.sent.len() - HISTORY_CAP;
                self.sent.drain(..over);
            }
        }
        self.recall = Recall::default();
        self.slash_idx = 0;
    }

    /// #50: walk sent messages; source = session history then this chat's
    /// user messages (first occurrence wins, like the TS Set).
    pub fn do_recall(&mut self, up: bool) {
        let mut source = self.sent.clone();
        for m in &self.msgs {
            if m.role != Role::User {
                continue;
            }
            if let Some(Block::Text(t)) = m.blocks.first() {
                if !source.contains(t) {
                    source.push(t.clone());
                }
            }
        }
        let value = self.composer.clone();
        // Single-line composer: the caret is always at both edges.
        let at_edge = !self.composer.contains('\n');
        if let Some((state, text)) =
            logic::recall(&source, self.recall.clone(), up, &value, at_edge)
        {
            self.recall = state;
            self.last_programmatic = Some(text.clone());
            self.composer = text;
        }
    }

    /// The slash menu's rows for the current input (empty = closed).
    pub fn slash_menu(&self) -> Vec<usize> {
        slash_matches(&self.composer, &commands::slash_commands(&self.chat_cfg()))
    }

    /// Enter/Tab on the highlighted slash row: replace the composer, or
    /// submit when the input already is exactly `/name`.
    pub fn slash_pick(&mut self, submit_instead: bool) {
        let cmds = commands::slash_commands(&self.chat_cfg());
        let matches = slash_matches(&self.composer, &cmds);
        if matches.is_empty() {
            return;
        }
        let cmd: &Command = &cmds[matches[self.slash_idx % matches.len()]];
        match slash_insert(&self.composer, cmd) {
            Some(insert) => {
                self.last_programmatic = Some(insert.clone());
                self.composer = insert;
            }
            None if submit_instead => self.submit(),
            None => {}
        }
    }

    pub fn attach_files(&mut self) {
        if let Some(files) = rfd::FileDialog::new().pick_files() {
            for f in files {
                self.attachments.push(f.to_string_lossy().into_owned());
            }
        }
    }

    // ------------------------------------------------------------ local commands

    fn run_builtin(&mut self, name: &str, arg: &str) {
        match name {
            "plan" | "auto" | "ask" => {
                let mode = match name {
                    "plan" => Mode::Plan,
                    "auto" => Mode::Auto,
                    _ => Mode::Ask,
                };
                self.update_cfg(|c| c.mode = mode);
            }
            "model" => {
                if arg.is_empty() {
                    self.note = Some(format!(
                        "Model: {}. Usage: /model <provider/model>",
                        self.cfg.model
                    ));
                } else {
                    self.set_model(arg.to_string());
                }
            }
            "effort" => match arg {
                "low" | "medium" | "high" | "xhigh" | "max" => {
                    let effort = match arg {
                        "low" => Effort::Low,
                        "medium" => Effort::Medium,
                        "high" => Effort::High,
                        "xhigh" => Effort::Xhigh,
                        _ => Effort::Max,
                    };
                    self.update_cfg(|c| c.effort = effort);
                }
                _ => self.note = Some("Usage: /effort low|medium|high|xhigh|max".into()),
            },
            "clear" => self.new_chat(),
            "help" => {
                let list = commands::slash_commands(&self.chat_cfg())
                    .iter()
                    .map(|c| {
                        format!(
                            "/{}{} \u{2014} {}",
                            c.name,
                            c.args.as_ref().map(|a| format!(" {a}")).unwrap_or_default(),
                            c.desc
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                self.note = Some(list);
            }
            "resume" => {
                self.note = Some("Open a previous conversation from the sidebar.".into());
            }
            "rename" => {
                if arg.is_empty() {
                    self.note = Some("Usage: /rename <title>".into());
                } else {
                    self.title = arg.to_string();
                    if !self.msgs.is_empty() {
                        let _ = history::save_chat(&Chat {
                            id: self.chat_id.clone(),
                            title: Some(arg.to_string()),
                            updated: Some(now_ms()),
                            ..Chat::default()
                        });
                        let id = self.chat_id.clone();
                        self.edit_row(&id, |c| c.title = Some(arg.to_string()));
                        self.refresh_chats();
                    }
                }
            }
            "cost" => match history::load_chat(&self.chat_id) {
                Ok(c) => {
                    let u = c.usage.unwrap_or_default();
                    self.note = Some(format!(
                        "This conversation: {} input + {} output tokens.",
                        u.input, u.output
                    ));
                }
                Err(_) => self.note = Some("This conversation: 0 input + 0 output tokens.".into()),
            },
            "compact" => self.compact_now(),
            "context" => match &self.meter {
                Some(s) => {
                    self.note = Some(format!(
                        "{}/{} tokens ({:.0}%){}",
                        s.used,
                        s.window,
                        (s.used as f64 / s.window.max(1) as f64) * 100.0,
                        if s.real == Some(true) {
                            " real"
                        } else {
                            " estimate"
                        }
                    ))
                }
                None => {
                    self.note = Some("No context usage yet: send a message first.".into());
                }
            },
            "memory" => self.memory_cmd(arg),
            // P4b panels.
            "mcp" => self.open_settings(crate::settings::SetTab::Mcp),
            "plugin" => self.open_settings(crate::settings::SetTab::Plugins),
            "permissions" => self.open_settings(crate::settings::SetTab::Permissions),
            "schedule" => self.open_schedules(),
            "trust" => self.trust_workspace(),
            "tasks" => self.note = Some("Background jobs arrive with a later phase.".into()),
            _ => self.note = Some(format!("Unknown command /{name}")),
        }
    }

    fn memory_cmd(&mut self, arg: &str) {
        let forget = arg.strip_prefix("forget ").map(str::trim);
        if let Some(id) = forget.and_then(|s| s.parse::<i64>().ok()) {
            match memory::forget_memory(id) {
                Ok(true) => self.note = Some(format!("Forgot memory #{id}.")),
                Ok(false) => self.note = Some(format!("No memory #{id}.")),
                Err(e) => self.note = Some(format!("Forget failed: {e}")),
            }
            return;
        }
        let rows = if arg.is_empty() {
            memory::list_memories(&self.chat_workspace, 50)
        } else {
            let embed = memory::embedder(&self.cfg);
            memory::search_memory(arg, &self.chat_workspace, embed.as_deref(), Some(20))
        };
        match rows {
            Ok(list) if !list.is_empty() => {
                self.note = Some(
                    list.iter()
                        .map(|m| format!("#{} [{}] {}", m.id, m.kind, m.text))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
            Ok(_) if arg.is_empty() => {
                self.note = Some(
                    "No memories yet. They are saved from compacted chats, or when you ask me to remember something."
                        .into(),
                );
            }
            Ok(_) => self.note = Some("No matching memories.".into()),
            Err(e) => self.note = Some(format!("Memory error: {e}")),
        }
    }

    pub fn compact_now(&mut self) {
        if self.busy {
            self.note = Some("Wait for the reply to finish, then compact.".into());
            return;
        }
        let users = self.msgs.iter().filter(|m| m.role == Role::User).count();
        if users < 2 {
            self.note = Some("Nothing to compact yet.".into());
            return;
        }
        self.turn_seq += 1;
        self.engine.send(Cmd::Compact {
            turn: self.turn_seq,
            chat_id: self.chat_id.clone(),
            workspace: self.chat_workspace.clone(),
        });
    }

    // ------------------------------------------------------------ chat actions

    pub fn stop(&mut self) {
        self.engine.send(Cmd::Cancel {
            chat_id: self.chat_id.clone(),
        });
        self.turn_seq += 1; // invalidate the dying turn's late events
        self.busy = false;
        self.queue.pause();
        // Dropped reply = denied; that call never started.
        let asked = self.review.question.take().map(|q| q.id);
        let unanswered = self.pending.take().map(|p| p.id).or(asked);
        for b in self.msgs.iter_mut().flat_map(|m| m.blocks.iter_mut()) {
            if let Block::Tool {
                call_id,
                state,
                output,
                ..
            } = b
            {
                if *state == ToolUi::Running {
                    *state = ToolUi::Stopped;
                    let why = if unanswered.as_ref() == Some(call_id) {
                        logic::NOT_RUN_TOOL
                    } else {
                        logic::STOPPED_TOOL
                    };
                    *output = why.to_string();
                }
            }
        }
        self.live_used = None;
    }

    pub fn new_chat(&mut self) {
        self.stop();
        self.review.reset();
        self.chat_id = new_id();
        self.window_caps.clear();
        self.chat_workspace = self.cfg.workspace.clone();
        self.folder_problem = self.missing_folder();
        self.title.clear();
        self.msgs.clear();
        self.queue = Queue::default();
        self.recall = Recall::default();
        self.meter = None;
        self.error = None;
        self.note = None;
        self.view = View::Chat;
        self.focus_composer = true;
        self.renaming = None;
        self.confirm_del = None;
        self.md_caches.clear();
        self.heights.clear();
    }

    pub fn open_chat(&mut self, id: &str) {
        let c = match history::load_chat(id) {
            Ok(c) => c,
            Err(e) => {
                self.note = Some(format!("Conversation not found: {e}"));
                return;
            }
        };
        self.stop();
        self.review.reset();
        self.queue = Queue::default();
        self.chat_id = c.id.clone();
        let exists = |p: &str| std::path::Path::new(p).is_dir();
        let (folder, problem) =
            match logic::chat_folder(c.workspace.as_deref(), &self.cfg.workspace, exists) {
                ChatFolder::Ready(ws) if ws.is_empty() => (ws, self.missing_folder()),
                ChatFolder::Ready(ws) => (ws, None),
                ChatFolder::Missing(ws) => {
                    let why = format!("This chat's folder no longer exists: {ws}");
                    (ws, Some(why))
                }
                ChatFolder::Unsafe(ws) => {
                    let why = format!("This chat's folder is too broad to work in: {ws}");
                    (ws, Some(why))
                }
            };
        self.chat_workspace = folder;
        self.folder_problem = problem;
        self.view = View::Chat;
        self.focus_composer = true;
        self.title = c.title.clone().unwrap_or_default();
        self.msgs = ui_msgs(&c);
        self.window_caps = c.window_caps.unwrap_or_default();
        self.meter = None;
        self.error = None;
        self.note = None;
        self.renaming = None;
        self.confirm_del = None;
        self.recall = Recall::default(); // cursor pointed into the old chat
        self.md_caches.clear();
        self.heights.clear();
    }

    fn reload_messages(&mut self) {
        if let Ok(c) = history::load_chat(&self.chat_id) {
            self.msgs = ui_msgs(&c);
            self.md_caches.clear();
            self.heights.clear();
        }
    }

    pub fn delete_chat(&mut self, id: &str) {
        // The engine deletes the file, after any running turn has let go of it.
        self.engine.send(Cmd::Delete {
            chat_id: id.to_string(),
        });
        self.review.forget(id);
        self.chat_loads.forget(id);
        self.chats.retain(|c| c.id != id);
        self.regroup();
        self.confirm_del = None;
        if id == self.chat_id {
            self.new_chat();
        }
    }

    pub fn rename_chat(&mut self, id: &str, title: &str) {
        let saved = history::save_chat(&Chat {
            id: id.to_string(),
            title: Some(title.to_string()),
            ..Chat::default()
        });
        if let Err(e) = saved {
            self.note = Some(format!("Not renamed: {e}"));
            return;
        }
        if id == self.chat_id {
            self.title = title.to_string();
        }
        self.renaming = None;
        self.edit_row(id, |c| c.title = Some(title.to_string()));
        self.refresh_chats();
    }

    pub fn pin_chat(&mut self, id: &str, on: bool) {
        let saved = history::save_chat(&Chat {
            id: id.to_string(),
            pinned: Some(on),
            ..Chat::default()
        });
        match saved {
            Ok(()) => self.edit_row(id, |c| c.pinned = on),
            Err(e) => self.note = Some(format!("Not pinned: {e}")),
        }
        self.refresh_chats();
    }

    /// Read the list again, off the UI thread: it opens every chat file.
    pub fn refresh_chats(&mut self) {
        if self.chat_loads.request() {
            self.load_chats();
        }
    }

    fn load_chats(&self) {
        let (tx, ctx) = (self.bg_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Bg::Chats(history::list_summaries()));
            ctx.request_repaint();
        });
    }

    /// Show a change at once, rather than the old row until the list is read.
    fn edit_row(&mut self, id: &str, f: impl FnOnce(&mut ChatSummary)) {
        if let Some(c) = self.chats.iter_mut().find(|c| c.id == id) {
            f(c);
            self.regroup();
        }
    }

    pub fn regroup(&mut self) {
        self.grouped_at = oc_core::schedule::local_midnight(now_ms());
        self.groups = logic::group_chats(&self.chats, &self.chat_q, self.grouped_at);
    }

    // ------------------------------------------------------------ config

    /// Change settings: `f` runs on what is on disk now, so changes made by
    /// the web version or the engine since we last looked survive.
    pub fn update_cfg(&mut self, f: impl FnOnce(&mut Config)) -> bool {
        match config::update(f) {
            Ok(c) => {
                self.cfg = c;
                true
            }
            Err(e) => {
                self.note = Some(format!("Settings not saved: {e}"));
                false
            }
        }
    }

    /// Show what is on disk, which is what the engine will act on.
    pub fn refresh_cfg(&mut self) {
        match config::load() {
            Ok(c) => {
                self.cfg = c;
                self.cfg_error = None;
            }
            Err(e) => self.cfg_error = Some(e.to_string()),
        }
    }

    /// The settings file is damaged beyond recovery and the user chose to
    /// start over; the damaged file is kept beside the new one.
    pub fn start_with_new_settings(&mut self) {
        if let Err(e) = config::reset_damaged() {
            self.cfg_error = Some(e.to_string());
            return;
        }
        self.refresh_cfg();
        self.new_chat();
        self.begin_setup();
    }

    /// `/trust`: allow this folder's `.claude/settings.json` hooks to run.
    /// PROTECTED, so the native confirm guards it like any other patch.
    pub fn trust_workspace(&mut self) {
        let ws = self.chat_workspace.clone();
        if ws.is_empty() {
            self.note = Some("Open a project folder first.".into());
            return;
        }
        if self.cfg.trusted_workspaces.contains(&ws) {
            self.note = Some("This folder is already trusted.".into());
            return;
        }
        let mut list = self.cfg.trusted_workspaces.clone();
        list.push(ws);
        let mut patch = serde_json::Map::new();
        patch.insert(
            "trustedWorkspaces".into(),
            serde_json::to_value(&list).unwrap_or_default(),
        );
        self.save_patch(patch);
        // Chat-initiated saves surface in the composer banner.
        if let Some(e) = self.st.err.take() {
            self.note = Some(e);
        } else {
            self.note = Some("Workspace trusted: its .claude hooks can run.".into());
        }
    }

    pub fn needs_workspace(&self) -> bool {
        self.cfg.workspace.is_empty() || jail::unsafe_workspace(&self.cfg.workspace)
    }

    /// What to say above the message box while no folder has been chosen.
    pub fn missing_folder(&self) -> Option<String> {
        self.needs_workspace()
            .then(|| "Choose a project folder to start.".to_string())
    }

    /// The chosen provider has no key (and isn't local): show the inline
    /// single-field key form (P4b builds the full settings screens).
    pub fn needs_key(&self) -> Option<(String, String)> {
        let pid = self.cfg.model.split('/').next().unwrap_or("");
        let p = config::all_providers(&self.cfg)
            .into_iter()
            .find(|p| p.id == pid)?;
        let has_key = self
            .cfg
            .keys
            .get(&p.id)
            .is_some_and(|ks| ks.iter().any(|k| !k.is_empty()));
        if has_key || p.local == Some(true) {
            None
        } else {
            Some((p.name, p.key_name))
        }
    }

    pub fn add_key(&mut self) {
        let key = self.key_input.trim().to_string();
        if key.is_empty() {
            return;
        }
        let pid = self.cfg.model.split('/').next().unwrap_or("").to_string();
        if !config::all_providers(&self.cfg).iter().any(|p| p.id == pid) {
            self.note = Some(format!(
                "Unknown provider in model \"{}\". Use /model <provider/model>.",
                self.cfg.model
            ));
            return;
        }
        if !self.update_cfg(|c| c.keys.entry(pid).or_default().push(key)) {
            return; // the note says why; the key stays in the box
        }
        self.key_input.clear();
        self.note = Some("Key saved.".into());
        self.reset_models();
    }

    /// Choose the folder to work in. A chat belongs to one folder, so with
    /// messages on screen this starts a new chat there; a chat whose folder
    /// is gone is pointed at the new one instead.
    pub fn pick_workspace(&mut self) {
        let Some(dir) = rfd::FileDialog::new().pick_folder() else {
            return;
        };
        let dir = dir.to_string_lossy().into_owned();
        if jail::unsafe_workspace(&dir) {
            self.note = Some(
                "Your home folder or a drive root is too broad to work in. Choose a project folder."
                    .into(),
            );
            return;
        }
        if self.folder_problem.is_some() && !self.msgs.is_empty() {
            let _ = history::save_chat(&Chat {
                id: self.chat_id.clone(),
                workspace: Some(dir.clone()),
                ..Chat::default()
            });
            self.chat_workspace = dir;
            self.folder_problem = None;
            return;
        }
        if !self.update_cfg(|c| c.workspace = dir) {
            return;
        }
        if self.msgs.is_empty() {
            self.chat_workspace = self.cfg.workspace.clone();
            self.folder_problem = None;
        } else {
            self.new_chat();
        }
    }

    /// The config as this chat sees it: same settings, its own folder.
    fn chat_cfg(&self) -> Config {
        Config {
            workspace: self.chat_workspace.clone(),
            ..self.cfg.clone()
        }
    }

    pub fn set_model(&mut self, id: String) {
        self.update_cfg(|c| c.model = id);
        self.meter = None; // window belongs to the old model
    }

    pub fn request_models(&mut self) {
        if !self.models_requested {
            self.models_requested = true;
            self.engine.send(Cmd::FetchModels);
        }
    }

    /// The model catalog is out of date: at launch, and when keys change.
    /// Fetched right away, because chats are sized by what it reports.
    pub fn reset_models(&mut self) {
        self.models = None;
        self.models_requested = false;
        let pid = self.cfg.model.split('/').next().unwrap_or("");
        let local = config::all_providers(&self.cfg)
            .iter()
            .any(|p| p.id == pid && p.local == Some(true));
        if local || self.cfg.keys.values().flatten().any(|k| !k.is_empty()) {
            self.request_models();
        }
    }

    pub fn workspace_label(&self) -> String {
        let name = folder_name(&self.chat_workspace);
        if name.is_empty() {
            "Open folder".to_string()
        } else {
            name.to_string()
        }
    }

    /// The context chip's numbers: the last turn's stats, or the live
    /// step usage while a turn runs.
    pub fn meter_used(&self) -> Option<u64> {
        if let Some(u) = self.live_used {
            return Some(u);
        }
        self.meter.as_ref().map(|s| s.used)
    }

    pub fn window(&self) -> u64 {
        config::effective_window(&self.cfg, &self.cfg.model)
    }

    /// The window this chat is fitted into (`context::chat_window`).
    pub fn chat_window(&self) -> u64 {
        let cap = self.window_caps.get(&self.cfg.model);
        cap.map_or(self.window(), |cap| self.window().min(*cap))
    }

    fn reload_window_caps(&mut self) {
        self.window_caps = history::load_chat(&self.chat_id)
            .ok()
            .and_then(|c| c.window_caps)
            .unwrap_or_default();
    }

    /// TS `shortModel`-style title for the current chat before the engine
    /// saves one: first user text, 60 chars.
    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            return self.title.clone();
        }
        self.msgs
            .iter()
            .find(|m| m.role == Role::User)
            .and_then(|m| m.blocks.first())
            .and_then(|b| match b {
                Block::Text(t) => Some(title_from(t)),
                _ => None,
            })
            .unwrap_or_else(|| "New chat".into())
    }
}

fn ui_msgs(c: &Chat) -> Vec<UiMsg> {
    c.messages
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(ui_from_value)
        .collect()
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
