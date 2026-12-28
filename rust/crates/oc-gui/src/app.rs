//! App state and dispatch: engine events → display model, composer
//! semantics (send/queue #68/recall #50/slash), sidebar actions, config
//! saves. Rendering lives in `views.rs`.

use oc_core::commands::{self, Command};
use oc_core::config::{self, Config, Effort, Mode};
use oc_core::diff::FileChange;
use oc_core::history::{self, Chat, ChatSummary};
use oc_core::jail;
use oc_core::memory;
use oc_core::policy::Decision;
use oc_core::skills::{self, By};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use tokio::sync::oneshot;

use crate::composer::composer_id;
use crate::engine::{Cmd, Engine, Ev, Marked, ModelGroup};
use crate::logic::{
    self, folder_name, new_id, slash_insert, slash_matches, title_from, with_refs, Block,
    ChatFolder, ChatLoads, QueueItem, Recall, Role, UiMsg, HISTORY_CAP, QUEUE_CAP,
};
use crate::review::PendingQuestion;
use crate::session::Session;
use eframe::egui;

/// Time between frames while a reply runs. Each frame lays out the reply
/// again, so drawing at the screen's own rate kept a processor core busy.
pub const FRAME: std::time::Duration = std::time::Duration::from_millis(50);

/// Idle chats kept in memory besides the one on screen.
const KEEP_IDLE: usize = 5;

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

    /// The chats in memory, by id, and the one on screen.
    pub sessions: HashMap<String, Session>,
    pub active: String,
    /// Numbers turns and visits. One counter for all chats, so a turn of a
    /// chat that was dropped and reopened can't be taken for a new one.
    seq: u64,
    pub chats: Vec<ChatSummary>,
    pub chat_loads: ChatLoads,
    pub chat_q: String,
    /// The chats that needed an answer when `groups` was built.
    pub grouped_need: BTreeSet<String>,
    /// `chats` under their headings, and the midnight that was computed with.
    pub groups: Vec<logic::ChatGroup>,
    pub grouped_at: i64,
    pub sidebar_open: bool,
    pub model_q: String,
    /// Put the cursor in the message box on the next frame.
    pub focus_composer: bool,

    pub composer_focused: bool,
    pub models: Option<Vec<ModelGroup>>,
    models_requested: bool,
    /// A newer version that is out, e.g. `0.5.0`.
    pub update: Option<String>,

    pub renaming: Option<(String, String)>,
    pub confirm_del: Option<String>,
    /// The guided first start, while it is on screen.
    pub setup: Option<crate::onboarding::Setup>,
    /// A menu asked for by its shortcut, until the message box opens it.
    pub menu_key: Option<crate::shortcuts::Action>,
    pub show_shortcuts: bool,
    /// The slash menu's commands and the folder they are for, while it is
    /// open: listing them reads every skill file, too slow for each frame.
    pub slash: Option<(String, Vec<Command>)>,
    /// Wakes the window when a background thread has a result.
    pub ctx: egui::Context,
    /// P4b: which panel owns the main area.
    pub view: View,
    pub st: crate::settings::SettingsUi,
    pub sched: crate::panels::SchedUi,
    pub mem: crate::panels::MemUi,
    pub bg_tx: std::sync::mpsc::Sender<Bg>,
    bg_rx: std::sync::mpsc::Receiver<Bg>,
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
        // #15: record runs missed while the app was closed, then tick.
        oc_core::schedule::ensure_scheduler();
        let app = App::with(cc.egui_ctx.clone(), cfg, cfg_error, note);
        app.engine.send(Cmd::WatchUpdates);
        app
    }

    /// The app without its window, fonts and background checks.
    pub fn with(
        context: egui::Context,
        cfg: Config,
        cfg_error: Option<String>,
        note: Option<String>,
    ) -> Self {
        let ctx = context.clone();
        // A reply arrives in many small pieces; one frame shows several.
        let engine = Engine::new(Arc::new(move || ctx.request_repaint_after(FRAME)));
        let (bg_tx, bg_rx) = std::sync::mpsc::channel();
        let chat_workspace = cfg.workspace.clone();
        let mut first = Session::new(new_id(), chat_workspace);
        first.note = note;
        let mut app = App {
            active: first.id.clone(),
            sessions: HashMap::from([(first.id.clone(), first)]),
            engine,
            cfg,
            cfg_error,
            key_input: String::new(),
            chats: Vec::new(),
            chat_loads: Default::default(),
            chat_q: String::new(),
            grouped_need: BTreeSet::new(),
            seq: 0,
            groups: Vec::new(),
            grouped_at: 0, // grouped on the first frame
            sidebar_open: true,
            model_q: String::new(),
            focus_composer: true,
            composer_focused: false,
            models: None,
            models_requested: false,
            update: None,
            renaming: None,
            confirm_del: None,
            setup: None,
            menu_key: None,
            show_shortcuts: false,
            slash: None,
            ctx: context,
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
        app
    }

    // ------------------------------------------------------------ sessions

    /// The chat on screen.
    pub fn cur(&self) -> &Session {
        &self.sessions[&self.active]
    }

    pub fn cur_mut(&mut self) -> &mut Session {
        self.sessions
            .get_mut(&self.active)
            .expect("the chat on screen is in memory")
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// How many chats have a reply running or waiting to run.
    pub fn running(&self) -> usize {
        self.sessions.values().filter(|s| s.busy).count()
    }

    /// The chats that wait for the user.
    pub fn needing_answer(&self) -> BTreeSet<String> {
        let waiting = self.sessions.values().filter(|s| s.needs_answer());
        waiting.map(|s| s.id.clone()).collect()
    }

    /// Whether another chat is at work in the folder of the one on screen.
    pub fn folder_shared(&self) -> bool {
        let here = &self.cur().workspace;
        self.sessions.values().any(|s| {
            s.busy && s.id != self.active && logic::same_folder(&s.workspace, here, cfg!(windows))
        })
    }

    /// Forget idle chats that can be read back from disk, but the last few.
    fn evict(&mut self) {
        let mut idle: Vec<(u64, String)> = self
            .sessions
            .values()
            .filter(|s| s.id != self.active && s.droppable())
            .filter(|s| s.msgs.is_empty() || history::chat_exists(&s.id))
            .map(|s| (s.seen, s.id.clone()))
            .collect();
        idle.sort_by_key(|(seen, _)| std::cmp::Reverse(*seen));
        for (_, id) in idle.into_iter().skip(KEEP_IDLE) {
            self.sessions.remove(&id);
        }
    }

    // ------------------------------------------------------------ engine I/O

    pub fn poll_engine(&mut self) {
        for marked in self.engine.poll() {
            self.on_event(marked);
        }
    }

    /// Each event goes to the chat it is about; the global ones, to the one
    /// on screen.
    pub fn on_event(&mut self, marked: Marked) {
        let id = marked.chat_id.unwrap_or_else(|| self.active.clone());
        // A write happened whether or not its turn is still wanted.
        if let Ev::FileChanged {
            path,
            before,
            after,
            omitted,
        } = marked.ev
        {
            if let Some(s) = self.sessions.get_mut(&id) {
                s.review.record(path, before, after, omitted);
            }
            return;
        }
        // A cancelled turn's late events are dropped, as are a gone chat's:
        // its approval or question is thereby refused.
        if marked.turn != 0 && self.sessions.get(&id).is_none_or(|s| s.turn != marked.turn) {
            return;
        }
        // A card that needs an answer mustn't wait behind the changes panel.
        let narrow = crate::changes_panel::narrow(&self.ctx);
        match marked.ev {
            Ev::Waiting => {
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.waiting = true;
                }
                self.refresh_chats(); // a new chat's file is written by now
            }
            Ev::Started => {
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.waiting = false;
                }
                self.refresh_chats();
            }
            Ev::FileChanged { .. } => {} // recorded above
            Ev::TextDelta(t) => {
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.on_text(t);
                }
            }
            Ev::ToolStart {
                id: call,
                name,
                input,
            } => {
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.on_tool_start(call, name, input);
                }
            }
            Ev::ToolEnd {
                id: call,
                name,
                output,
                outcome,
            } => {
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.on_tool_end(call, name, output, outcome.into());
                }
            }
            Ev::Approval {
                id: call,
                tool,
                pretty_input,
                change,
                reply,
            } => {
                // Only one ask at a time per chat; a replaced card drops its
                // sender, which denies the older ask.
                if let Some(s) = self.sessions.get_mut(&id) {
                    let ws = std::path::Path::new(&s.workspace);
                    let new_file = change.as_ref().is_some_and(|c| !ws.join(&c.path).exists());
                    s.review.reason.clear();
                    s.review.panel_open &= !narrow;
                    s.pending = Some(PendingApproval {
                        id: call,
                        tool,
                        pretty: pretty_input,
                        change,
                        new_file,
                        reply,
                    });
                }
            }
            Ev::Usage { input, output } => {
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.live_used = Some(input + output);
                }
            }
            Ev::TurnDone { stats, .. } => {
                let away = id != self.active;
                if let Some(s) = self.sessions.get_mut(&id) {
                    if let Some(stats) = stats {
                        s.meter = Some(stats);
                    }
                    s.reload_window_caps();
                    s.live_used = None;
                    s.busy = false;
                    s.waiting = false;
                    s.pending = None;
                    s.review.question = None;
                    s.finished = away;
                    s.restore_reply();
                }
                self.refresh_chats();
            }
            // A save that failed is told wherever the user is.
            Ev::Error(m) => match self.sessions.get_mut(&id) {
                Some(s) => s.error = Some(m),
                None => self.cur_mut().error = Some(m),
            },
            Ev::Note(n) => {
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.note = Some(n);
                }
            }
            Ev::Compacted { stats } => {
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.meter = Some(stats);
                }
                self.refresh_chats();
            }
            Ev::Question {
                id: call,
                question,
                reply,
            } => {
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.review.answer.clear();
                    s.review.panel_open &= !narrow;
                    s.review.question = Some(PendingQuestion {
                        id: call,
                        question,
                        reply,
                    });
                }
            }
            Ev::Saved => {
                self.refresh_chats();
                // Reopened before the stopped turn was written: show it.
                if let Some(s) = self.sessions.get_mut(&id) {
                    if !s.busy {
                        s.reload_messages();
                    }
                }
            }
            Ev::Update(v) => self.update = Some(v),
            Ev::Models(groups) => self.models = Some(groups),
            Ev::McpStatus(status) => self.st.mcp_status = Some(status),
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

    /// #68: on each busy→idle transition of a chat, send exactly one of its
    /// queued messages; keep draining while the last deliver was a local
    /// slash command.
    pub fn drain_queue(&mut self) {
        let mut due = Vec::new();
        for s in self.sessions.values_mut() {
            let became_idle = s.was_busy && !s.busy;
            s.was_busy = s.busy;
            if logic::should_drain(s.busy, became_idle, s.queue.len(), s.drain_local) {
                due.push(s.id.clone());
            }
        }
        for id in due {
            self.send_next(&id);
        }
    }

    fn send_next(&mut self, id: &str) {
        let Some(item) = self.sessions.get_mut(id).and_then(|s| s.queue.pop()) else {
            return;
        };
        let local = !self.deliver(id, item.text, item.files);
        if let Some(s) = self.sessions.get_mut(id) {
            s.drain_local = local;
        }
    }

    /// "Send now" on a queue that Stop paused.
    pub fn send_queued(&mut self) {
        self.cur_mut().queue.resume();
        if !self.cur().busy {
            let id = self.active.clone();
            self.send_next(&id);
        }
    }

    pub fn handle_dropped(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for f in dropped {
            let path = f.path().to_path_buf();
            if path.as_os_str().is_empty() {
                self.cur_mut().note = Some(
                    "A dropped file had no path on disk; attach it with the paperclip instead."
                        .into(),
                );
            } else {
                self.cur_mut()
                    .attachments
                    .push(path.to_string_lossy().into_owned());
            }
        }
    }

    // ------------------------------------------------------------ composer

    /// Send `text` in chat `id`; true when it starts a turn (busy follows).
    /// A built-in acts on the chat on screen: they are never queued, so only
    /// that one can send them.
    fn deliver(&mut self, id: &str, text: String, files: Vec<String>) -> bool {
        let cfg = self.chat_cfg(id);
        let cmds = commands::slash_commands(&cfg);
        if let Some((name, arg)) = commands::parse_command(&text, &cmds) {
            let builtin = commands::builtin_commands().iter().any(|c| c.name == name);
            if builtin {
                self.run_builtin(&name, &arg);
                return false;
            }
            // Skill or `.claude/commands` file: expand server-side style
            // (TS runSkill), then the turn gets that skill's grants.
            return match skills::load_skill(&cfg, &name, &arg, By::User) {
                Ok(l) => {
                    self.start_turn(id, text, Some((name, l.text)), files);
                    true
                }
                Err(e) => {
                    if let Some(s) = self.sessions.get_mut(id) {
                        s.note = Some(e);
                    }
                    false
                }
            };
        }
        self.start_turn(id, text, None, files);
        true
    }

    fn start_turn(
        &mut self,
        id: &str,
        text: String,
        skill: Option<(String, String)>,
        files: Vec<String>,
    ) {
        self.refresh_cfg();
        let turn = self.next_seq();
        let mode = self.cfg.mode;
        let Some(s) = self.sessions.get_mut(id) else {
            return;
        };
        let display = with_refs(&text, &files);
        s.msgs.push(UiMsg {
            id: new_id(),
            role: Role::User,
            blocks: vec![Block::Text(display)],
        });
        s.error = None;
        s.note = None;
        s.busy = true;
        s.finished = false;
        s.turn = turn;
        let (chat_id, workspace) = (s.id.clone(), s.workspace.clone());
        let retry = std::mem::take(&mut s.review.retrying);
        self.engine.send(Cmd::Send {
            turn,
            chat_id,
            prompt: text,
            skill,
            files,
            workspace,
            retry,
            mode,
        });
    }

    /// Send the last prompt again, in place of its reply.
    pub fn retry(&mut self) {
        let s = self.cur_mut();
        if s.busy || s.folder_problem.is_some() {
            return;
        }
        let Some(prompt) = logic::retry_prompt(&s.msgs).map(str::to_string) else {
            return;
        };
        let end = s.msgs.len();
        s.review.retrying = true;
        let id = self.active.clone();
        let sent = self.deliver(&id, prompt, Vec::new());
        let s = self.cur_mut();
        if sent {
            s.review.replaced = s.msgs.drain(end - 2..end).next_back();
        }
        s.review.retrying = false;
    }

    /// Every tool card open and in full, or one line each.
    pub fn toggle_tool_details(&mut self) {
        let on = self.cfg.show_tool_details != Some(true);
        self.update_cfg(|c| c.show_tool_details = Some(on));
        for s in self.sessions.values_mut() {
            s.heights.clear(); // off-screen messages change height too
        }
    }

    /// Port of `submit`: queue while busy (#68), else deliver.
    pub fn submit(&mut self) {
        if self.cur().composer.trim().is_empty() && self.cur().attachments.is_empty() {
            return;
        }
        if self.cur().folder_problem.is_some() {
            return; // the banner says why, and the text stays in the box
        }
        let id = self.active.clone(); // `/clear` moves on to another
        let text = std::mem::take(&mut self.cur_mut().composer);
        let files = std::mem::take(&mut self.cur_mut().attachments);
        let cmds = commands::slash_commands(&self.chat_cfg(&self.active));
        let local = commands::parse_command(&text, &cmds)
            .is_some_and(|(name, _)| commands::builtin_commands().iter().any(|c| c.name == name));
        if self.cur().busy && !local {
            let dropped = self.cur_mut().queue.push(QueueItem {
                text: text.clone(),
                files,
            });
            if dropped {
                self.cur_mut().note = Some(format!(
                    "Queue full ({QUEUE_CAP}): dropped the oldest queued message."
                ));
            }
        } else if self.deliver(&id, text.clone(), files) {
            self.cur_mut().queue.resume(); // a new message takes the queue along
        }
        let Some(s) = self.sessions.get_mut(&id) else {
            return;
        };
        if !text.trim().is_empty() {
            // Recall source: dedupe, newest last, capped (TS localStorage).
            s.sent.retain(|x| *x != text);
            s.sent.push(text);
            if s.sent.len() > HISTORY_CAP {
                let over = s.sent.len() - HISTORY_CAP;
                s.sent.drain(..over);
            }
        }
        s.recall = Recall::default();
        s.slash_idx = 0;
    }

    /// #50: walk sent messages; source = session history then this chat's
    /// user messages (first occurrence wins, like the TS Set).
    pub fn do_recall(&mut self, up: bool) {
        let mut source = self.cur().sent.clone();
        for m in &self.cur().msgs {
            if m.role != Role::User {
                continue;
            }
            if let Some(Block::Text(t)) = m.blocks.first() {
                if !source.contains(t) {
                    source.push(t.clone());
                }
            }
        }
        let value = self.cur().composer.clone();
        // Single-line composer: the caret is always at both edges.
        let at_edge = !self.cur().composer.contains('\n');
        if let Some((state, text)) =
            logic::recall(&source, self.cur().recall.clone(), up, &value, at_edge)
        {
            self.cur_mut().recall = state;
            self.cur_mut().last_programmatic = Some(text.clone());
            self.cur_mut().composer = text;
        }
    }

    /// The slash menu's rows for the current input (empty = closed).
    pub fn slash_menu(&mut self) -> Vec<usize> {
        if !logic::slash_open(&self.cur().composer) {
            self.slash = None;
            return Vec::new();
        }
        let ws = &self.cur().workspace;
        if self.slash.as_ref().is_none_or(|(at, _)| at != ws) {
            let cfg = self.chat_cfg(&self.active);
            let cmds = commands::slash_commands(&cfg);
            self.slash = Some((cfg.workspace, cmds));
        }
        let cmds = self.slash.as_ref().map_or(&[][..], |(_, cmds)| cmds);
        slash_matches(&self.cur().composer, cmds)
    }

    /// Enter/Tab on the highlighted slash row: replace the composer, or
    /// submit when the input already is exactly `/name`.
    pub fn slash_pick(&mut self, submit_instead: bool) {
        let matches = self.slash_menu();
        let Some((_, cmds)) = self.slash.as_ref().filter(|_| !matches.is_empty()) else {
            return;
        };
        let cmd: &Command = &cmds[matches[self.cur().slash_idx % matches.len()]];
        match slash_insert(&self.cur().composer, cmd) {
            Some(insert) => {
                self.cur_mut().last_programmatic = Some(insert.clone());
                self.cur_mut().composer = insert;
            }
            None if submit_instead => self.submit(),
            None => {}
        }
    }

    pub fn attach_files(&mut self) {
        if let Some(files) = rfd::FileDialog::new().pick_files() {
            for f in files {
                self.cur_mut()
                    .attachments
                    .push(f.to_string_lossy().into_owned());
            }
        }
    }

    // ------------------------------------------------------------ local commands

    fn run_builtin(&mut self, name: &str, arg: &str) {
        match name {
            "plan" | "auto" | "ask" | "bypass" => {
                let mode = match name {
                    "plan" => Mode::Plan,
                    "auto" => Mode::Auto,
                    "bypass" => Mode::Bypass,
                    _ => Mode::Ask,
                };
                self.set_mode(mode);
            }
            "model" => {
                if arg.is_empty() {
                    self.cur_mut().note = Some(format!(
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
                _ => self.cur_mut().note = Some("Usage: /effort low|medium|high|xhigh|max".into()),
            },
            "clear" => self.new_chat(),
            "help" => {
                let list = commands::slash_commands(&self.chat_cfg(&self.active))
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
                self.cur_mut().note = Some(list);
            }
            "resume" => {
                self.cur_mut().note = Some("Open a previous conversation from the sidebar.".into());
            }
            "rename" => {
                if arg.is_empty() {
                    self.cur_mut().note = Some("Usage: /rename <title>".into());
                } else {
                    self.cur_mut().title = arg.to_string();
                    if !self.cur().msgs.is_empty() {
                        let _ = history::save_chat(&Chat {
                            id: self.cur().id.clone(),
                            title: Some(arg.to_string()),
                            updated: Some(now_ms()),
                            ..Chat::default()
                        });
                        let id = self.cur().id.clone();
                        self.edit_row(&id, |c| c.title = Some(arg.to_string()));
                        self.refresh_chats();
                    }
                }
            }
            "cost" => match history::load_chat(&self.cur().id) {
                Ok(c) => {
                    let u = c.usage.unwrap_or_default();
                    self.cur_mut().note = Some(format!(
                        "This conversation: {} input + {} output tokens.",
                        u.input, u.output
                    ));
                }
                Err(_) => {
                    self.cur_mut().note =
                        Some("This conversation: 0 input + 0 output tokens.".into())
                }
            },
            "compact" => self.compact_now(),
            "context" => match &self.cur().meter {
                Some(s) => {
                    self.cur_mut().note = Some(format!(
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
                    self.cur_mut().note =
                        Some("No context usage yet: send a message first.".into());
                }
            },
            "memory" => self.memory_cmd(arg),
            // P4b panels.
            "mcp" => self.open_settings(crate::settings::SetTab::Mcp),
            "plugin" => self.open_settings(crate::settings::SetTab::Plugins),
            "permissions" => self.open_settings(crate::settings::SetTab::Permissions),
            "schedule" => self.open_schedules(),
            "trust" => self.trust_workspace(),
            "tasks" => {
                self.cur_mut().note = Some("Background jobs arrive with a later phase.".into())
            }
            _ => self.cur_mut().note = Some(format!("Unknown command /{name}")),
        }
    }

    fn memory_cmd(&mut self, arg: &str) {
        let forget = arg.strip_prefix("forget ").map(str::trim);
        if let Some(id) = forget.and_then(|s| s.parse::<i64>().ok()) {
            match memory::forget_memory(id) {
                Ok(true) => self.cur_mut().note = Some(format!("Forgot memory #{id}.")),
                Ok(false) => self.cur_mut().note = Some(format!("No memory #{id}.")),
                Err(e) => self.cur_mut().note = Some(format!("Forget failed: {e}")),
            }
            return;
        }
        let rows = if arg.is_empty() {
            memory::list_memories(&self.cur().workspace, 50)
        } else {
            let embed = memory::embedder(&self.cfg);
            memory::search_memory(arg, &self.cur().workspace, embed.as_deref(), Some(20))
        };
        match rows {
            Ok(list) if !list.is_empty() => {
                self.cur_mut().note = Some(
                    list.iter()
                        .map(|m| format!("#{} [{}] {}", m.id, m.kind, m.text))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
            Ok(_) if arg.is_empty() => {
                self.cur_mut().note = Some(
                    "No memories yet. They are saved from compacted chats, or when you ask me to remember something."
                        .into(),
                );
            }
            Ok(_) => self.cur_mut().note = Some("No matching memories.".into()),
            Err(e) => self.cur_mut().note = Some(format!("Memory error: {e}")),
        }
    }

    pub fn compact_now(&mut self) {
        if self.cur().busy {
            self.cur_mut().note = Some("Wait for the reply to finish, then compact.".into());
            return;
        }
        let users = self
            .cur()
            .msgs
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        if users < 2 {
            self.cur_mut().note = Some("Nothing to compact yet.".into());
            return;
        }
        let turn = self.next_seq();
        let s = self.cur_mut();
        s.turn = turn;
        let (chat_id, workspace) = (s.id.clone(), s.workspace.clone());
        self.engine.send(Cmd::Compact {
            turn,
            chat_id,
            workspace,
        });
    }

    // ------------------------------------------------------------ chat actions

    pub fn stop(&mut self) {
        self.engine.send(Cmd::Cancel {
            chat_id: self.active.clone(),
        });
        let turn = self.next_seq(); // invalidate the dying turn's late events
        let s = self.cur_mut();
        s.turn = turn;
        s.stop();
        s.restore_reply();
    }

    /// An empty chat: the one already there, with its draft, or a new one.
    pub fn new_chat(&mut self) {
        let blank = self
            .sessions
            .values()
            .filter(|s| s.is_blank() && !history::chat_exists(&s.id))
            .max_by_key(|s| (s.id == self.active, s.seen))
            .map(|s| s.id.clone());
        let id = blank.unwrap_or_else(new_id);
        let workspace = self.cfg.workspace.clone();
        let problem = self.missing_folder();
        let s = self
            .sessions
            .entry(id.clone())
            .or_insert_with(|| Session::new(id.clone(), String::new()));
        s.workspace = workspace;
        s.folder_problem = problem;
        s.title.clear();
        s.meter = None;
        s.error = None;
        s.note = None;
        self.show(id);
    }

    pub fn open_chat(&mut self, id: &str) {
        if id != self.active {
            match history::load_chat(id) {
                Ok(c) => self.load_session(&c),
                // A chat that hasn't been written yet is only in memory.
                Err(_) if self.sessions.contains_key(id) => {}
                Err(e) => {
                    self.cur_mut().note = Some(format!("Conversation not found: {e}"));
                    return;
                }
            }
        }
        self.show(id.to_string());
    }

    /// Put `c` in memory, or bring an idle chat there up to date with it.
    fn load_session(&mut self, c: &Chat) {
        if self
            .sessions
            .get(&c.id)
            .is_some_and(|s| s.busy || s.waiting)
        {
            return; // what is in memory is newer
        }
        let exists = |p: &str| std::path::Path::new(p).is_dir();
        let (workspace, problem) =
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
        let s = self
            .sessions
            .entry(c.id.clone())
            .or_insert_with(|| Session::new(c.id.clone(), String::new()));
        s.workspace = workspace;
        s.folder_problem = problem;
        s.title = c.title.clone().unwrap_or_default();
        s.window_caps = c.window_caps.clone().unwrap_or_default();
        s.recall = Recall::default(); // the cursor pointed into the old messages
        s.set_messages(c);
    }

    /// Make `id`, which is in memory, the chat on screen.
    fn show(&mut self, id: String) {
        if id != self.active {
            // The message box is one widget: its undo history must not carry
            // one chat's draft into another.
            self.ctx
                .data_mut(|d| d.remove::<egui::text_edit::TextEditState>(composer_id()));
        }
        self.active = id;
        let seen = self.next_seq();
        let s = self.cur_mut();
        s.seen = seen;
        s.finished = false;
        self.view = View::Chat;
        self.focus_composer = true;
        self.renaming = None;
        self.confirm_del = None;
        self.evict();
    }

    pub fn delete_chat(&mut self, id: &str) {
        // The engine stops a running turn without saving it, then deletes the file.
        self.engine.send(Cmd::Delete {
            chat_id: id.to_string(),
        });
        self.chat_loads.forget(id);
        self.chats.retain(|c| c.id != id);
        self.sessions.remove(id); // refuses whatever it was asking
        self.confirm_del = None;
        if id == self.active {
            self.new_chat();
        }
        self.regroup();
    }

    pub fn rename_chat(&mut self, id: &str, title: &str) {
        let saved = history::save_chat(&Chat {
            id: id.to_string(),
            title: Some(title.to_string()),
            ..Chat::default()
        });
        if let Err(e) = saved {
            self.cur_mut().note = Some(format!("Not renamed: {e}"));
            return;
        }
        if let Some(s) = self.sessions.get_mut(id) {
            s.title = title.to_string();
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
            Err(e) => self.cur_mut().note = Some(format!("Not pinned: {e}")),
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
        self.grouped_need = self.needing_answer();
        let need = &self.grouped_need;
        self.groups = logic::group_chats(&self.chats, &self.chat_q, self.grouped_at, need);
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
                self.cur_mut().note = Some(format!("Settings not saved: {e}"));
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
        let ws = self.cur().workspace.clone();
        if ws.is_empty() {
            self.cur_mut().note = Some("Open a project folder first.".into());
            return;
        }
        if self.cfg.trusted_workspaces.contains(&ws) {
            self.cur_mut().note = Some("This folder is already trusted.".into());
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
            self.cur_mut().note = Some(e);
        } else {
            self.cur_mut().note = Some("Workspace trusted: its .claude hooks can run.".into());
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
            self.cur_mut().note = Some(format!(
                "Unknown provider in model \"{}\". Use /model <provider/model>.",
                self.cfg.model
            ));
            return;
        }
        if !self.update_cfg(|c| c.keys.entry(pid).or_default().push(key)) {
            return; // the note says why; the key stays in the box
        }
        self.key_input.clear();
        self.cur_mut().note = Some("Key saved.".into());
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
            self.cur_mut().note = Some(
                "Your home folder or a drive root is too broad to work in. Choose a project folder."
                    .into(),
            );
            return;
        }
        if self.cur().folder_problem.is_some() && !self.cur().msgs.is_empty() {
            let _ = history::save_chat(&Chat {
                id: self.cur().id.clone(),
                workspace: Some(dir.clone()),
                ..Chat::default()
            });
            self.cur_mut().workspace = dir;
            self.cur_mut().folder_problem = None;
            return;
        }
        if !self.update_cfg(|c| c.workspace = dir) {
            return;
        }
        if self.cur().msgs.is_empty() {
            self.cur_mut().workspace = self.cfg.workspace.clone();
            self.cur_mut().folder_problem = None;
        } else {
            self.new_chat();
        }
    }

    /// The config as chat `id` sees it: same settings, its own folder.
    fn chat_cfg(&self, id: &str) -> Config {
        let workspace = self.sessions.get(id).map(|s| s.workspace.clone());
        Config {
            workspace: workspace.unwrap_or_default(),
            ..self.cfg.clone()
        }
    }

    /// Switch permission mode. Allowed while busy (e.g. during a pending approval):
    /// `config::update` saves synchronously under a file lock (rolling back / leaving
    /// `self.cfg` unchanged on failure), and any in-flight turn keeps its snapshotted
    /// mode while the next turn picks up the new mode.
    pub fn set_mode(&mut self, mode: Mode) -> bool {
        if mode == Mode::Bypass && self.cfg.mode != Mode::Bypass && !crate::shell::confirm_bypass()
        {
            return false;
        }
        if !self.update_cfg(|c| c.mode = mode) {
            return false;
        }
        if self.cur().busy {
            let label = match mode {
                Mode::Ask => "Manual",
                Mode::Auto => "Auto",
                Mode::Plan => "Plan",
                Mode::Bypass => "Bypass permissions",
            };
            let note = format!("Mode set to {label} \u{2014} applies to the next turn.");
            self.cur_mut().note = Some(note);
        }
        true
    }

    pub fn set_model(&mut self, id: String) {
        self.update_cfg(|c| c.model = id);
        // The window belongs to the old model.
        self.sessions.values_mut().for_each(|s| s.meter = None);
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
        let name = folder_name(&self.cur().workspace);
        if name.is_empty() {
            "Open folder".to_string()
        } else {
            name.to_string()
        }
    }

    /// The context chip's numbers: the last turn's stats, or the live
    /// step usage while a turn runs.
    pub fn meter_used(&self) -> Option<u64> {
        if let Some(u) = self.cur().live_used {
            return Some(u);
        }
        self.cur().meter.as_ref().map(|s| s.used)
    }

    pub fn window(&self) -> u64 {
        config::effective_window(&self.cfg, &self.cfg.model)
    }

    /// The window this chat is fitted into (`context::chat_window`).
    pub fn chat_window(&self) -> u64 {
        let cap = self.cur().window_caps.get(&self.cfg.model);
        cap.map_or(self.window(), |cap| self.window().min(*cap))
    }

    /// TS `shortModel`-style title for the current chat before the engine
    /// saves one: first user text, 60 chars.
    pub fn display_title(&self) -> String {
        if !self.cur().title.is_empty() {
            return self.cur().title.clone();
        }
        self.cur()
            .msgs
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

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
