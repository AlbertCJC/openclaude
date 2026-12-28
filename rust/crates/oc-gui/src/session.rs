//! Everything that belongs to one chat rather than to the window.

use std::collections::HashMap;

use oc_core::context::CtxStats;
use oc_core::history::{self, Chat};

use crate::app::PendingApproval;
use crate::logic::{self, new_id, ui_from_value, Block, Queue, Recall, Role, ToolUi, UiMsg};
use crate::review::ReviewState;
use crate::transcript::Heights;
use egui_commonmark::CommonMarkCache;

/// What a chat is doing, as its sidebar row shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Idle,
    Working,
    NeedsYou,
    Finished,
}

/// One chat in memory. State that belongs to a chat goes here, not on `App`.
#[derive(Default)]
pub struct Session {
    pub id: String,
    pub title: String,
    /// The folder this chat works in; `cfg.workspace` is where new chats start.
    pub workspace: String,
    /// Why this chat can't run: its folder is gone or too broad.
    pub folder_problem: Option<String>,
    pub msgs: Vec<UiMsg>,

    /// The draft in the message box.
    pub composer: String,
    pub attachments: Vec<String>,
    pub queue: Queue,
    pub recall: Recall,
    pub sent: Vec<String>,
    pub slash_idx: usize,
    /// Text the app wrote into the composer this frame (recall/slash), so
    /// the TextEdit's `changed` can tell keystrokes from programmatic sets.
    pub last_programmatic: Option<String>,

    pub busy: bool,
    pub was_busy: bool,
    pub drain_local: bool,
    /// Behind [`crate::engine::MAX_RUNNING`] other chats.
    pub waiting: bool,
    /// A reply ended while another chat was on screen.
    pub finished: bool,
    /// When this chat was last shown; the higher, the later.
    pub seen: u64,
    /// Events from older (cancelled) turns of this chat are dropped.
    pub turn: u64,
    pub pending: Option<PendingApproval>,
    pub review: ReviewState,

    pub note: Option<String>,
    pub error: Option<String>,
    pub meter: Option<CtxStats>,
    pub live_used: Option<u64>,
    /// Smaller windows this chat learned from overflows, by model.
    pub window_caps: indexmap::IndexMap<String, u64>,

    pub md_caches: HashMap<String, CommonMarkCache>,
    /// Heights of the messages that needn't be laid out every frame.
    pub heights: Heights,
}

impl Session {
    pub fn new(id: String, workspace: String) -> Session {
        Session {
            id,
            workspace,
            ..Session::default()
        }
    }
    /// A card is up that only the user can answer.
    pub fn needs_answer(&self) -> bool {
        self.pending.is_some() || self.review.question.is_some()
    }

    pub fn status(&self, active: bool) -> SessionStatus {
        if self.needs_answer() {
            SessionStatus::NeedsYou
        } else if self.busy || self.waiting {
            SessionStatus::Working
        } else if self.finished && !active {
            SessionStatus::Finished
        } else {
            SessionStatus::Idle
        }
    }

    /// The status in words, for hover text and screen readers.
    pub fn status_text(&self, active: bool) -> &'static str {
        match self.status(active) {
            SessionStatus::Idle => "",
            SessionStatus::Working if self.waiting => "Waiting for another chat to finish",
            SessionStatus::Working => "Working",
            SessionStatus::NeedsYou => "Needs your answer",
            SessionStatus::Finished => "Finished",
        }
    }

    /// Nothing has been said in it, and nothing is about to be.
    pub fn is_blank(&self) -> bool {
        self.msgs.is_empty() && !self.busy && !self.waiting && self.queue.is_empty()
    }

    /// Nothing would be lost by reading it from disk again.
    pub fn droppable(&self) -> bool {
        !self.busy
            && !self.waiting
            && !self.finished
            && !self.needs_answer()
            && self.queue.is_empty()
            && self.composer.trim().is_empty()
            && self.attachments.is_empty()
            && self.error.is_none()
            && self.review.files().is_empty() // only known here
    }

    /// The window's side of Stop; the engine is told separately.
    pub fn stop(&mut self) {
        self.busy = false;
        self.waiting = false;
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

    pub fn set_messages(&mut self, c: &Chat) {
        self.msgs = c
            .messages
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter_map(ui_from_value)
            .collect();
        self.md_caches.clear();
        self.heights.clear();
    }

    pub fn reload_messages(&mut self) {
        if let Ok(c) = history::load_chat(&self.id) {
            self.set_messages(&c);
        }
    }

    pub fn reload_window_caps(&mut self) {
        self.window_caps = history::load_chat(&self.id)
            .ok()
            .and_then(|c| c.window_caps)
            .unwrap_or_default();
    }

    pub fn on_text(&mut self, t: String) {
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

    pub fn on_tool_start(&mut self, id: String, name: String, input: String) {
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

    pub fn on_tool_end(&mut self, id: String, name: String, output: String, end: ToolUi) {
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

    /// The turn is over: a retry that brought nothing leaves the old reply.
    pub fn restore_reply(&mut self) {
        let old = self.review.replaced.take();
        if self.msgs.last().is_some_and(|m| m.role == Role::User) {
            self.msgs.extend(old);
        }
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, View};
    use crate::engine::{Ev, Marked};
    use crate::engine_tests::env_lock;
    use oc_core::config::{self, Config, Mode};
    use oc_core::policy::Decision;
    use std::sync::MutexGuard;
    use tempfile::TempDir;
    use tokio::sync::oneshot;

    struct Rig {
        // Dropped in this order: the engine stops before its folders go.
        app: App,
        _data: TempDir,
        _lock: MutexGuard<'static, ()>,
    }

    /// The app without a window. Its sends go nowhere (no key, so the engine
    /// only reports that); the tests deliver the events themselves.
    fn rig() -> Rig {
        let lock = env_lock();
        let data = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", data.path());
        let cfg = Config {
            workspace: data.path().join("ws").to_string_lossy().into_owned(),
            mode: Mode::Ask,
            memory: Some(false),
            ..Config::default()
        };
        std::fs::create_dir(&cfg.workspace).unwrap();
        config::save(&cfg).unwrap();
        Rig {
            app: App::with(eframe::egui::Context::default(), cfg, None, None),
            _data: data,
            _lock: lock,
        }
    }

    impl Rig {
        /// Send `prompt` in the chat on screen; returns its id.
        fn send(&mut self, prompt: &str) -> String {
            self.app.cur_mut().composer = prompt.into();
            self.app.submit();
            self.app.active.clone()
        }

        fn event(&mut self, chat: &str, ev: Ev) {
            let turn = self.app.sessions.get(chat).map_or(1, |s| s.turn);
            let chat_id = Some(chat.to_string());
            self.app.on_event(Marked { chat_id, turn, ev });
        }

        /// Ask to approve a command; the answer is read from the receiver.
        fn ask(&mut self, chat: &str) -> oneshot::Receiver<Decision> {
            let (reply, answer) = oneshot::channel();
            let ev = Ev::Approval {
                id: "t1".into(),
                tool: "bash".into(),
                pretty_input: "ls".into(),
                change: None,
                reply,
            };
            self.event(chat, ev);
            answer
        }

        fn text(&self, chat: &str) -> String {
            let blocks = self.app.sessions[chat].msgs.iter().flat_map(|m| &m.blocks);
            blocks
                .filter_map(|b| match b {
                    Block::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("|")
        }
    }

    const DONE: Ev = Ev::TurnDone { stats: None };

    /// The menu is asked for on every frame, so it must not read the disk each
    /// time: that made the whole window stutter.
    #[test]
    fn slash_menu_reads_the_commands_once_while_open() {
        let mut r = rig();
        let dir = std::path::Path::new(&r.app.cur().workspace).join(".claude/commands");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("zz-one.md"), "One").unwrap();
        r.app.cur_mut().composer = "/zz-".into();
        assert_eq!(r.app.slash_menu().len(), 1);
        std::fs::write(dir.join("zz-two.md"), "Two").unwrap();
        assert_eq!(r.app.slash_menu().len(), 1, "read again while open");

        // Closing it forgets the list, so new commands show up next time.
        r.app.cur_mut().composer = "hello".into();
        assert!(r.app.slash_menu().is_empty());
        r.app.cur_mut().composer = "/zz-".into();
        assert_eq!(r.app.slash_menu().len(), 2);
    }

    #[test]
    fn event_goes_to_its_own_session() {
        let mut r = rig();
        let a = r.send("first");
        r.app.new_chat();
        let b = r.send("second");
        assert_eq!(r.app.running(), 2, "starting one does not stop the other");
        r.event(&a, Ev::TextDelta("for a".into()));
        r.event(&b, Ev::TextDelta("for b".into()));
        assert_eq!(r.text(&a), "first|for a");
        assert_eq!(r.text(&b), "second|for b");
        r.event(&a, Ev::Error("a failed".into()));
        r.event(&a, Ev::Note("about a".into()));
        assert_eq!(r.app.sessions[&a].error.as_deref(), Some("a failed"));
        assert_eq!(r.app.sessions[&a].note.as_deref(), Some("about a"));
        assert_eq!((&r.app.cur().error, &r.app.cur().note), (&None, &None));

        // A stopped turn's late events are dropped.
        let late = r.app.sessions[&b].turn;
        r.app.stop();
        r.app.on_event(Marked {
            chat_id: Some(b.clone()),
            turn: late,
            ev: Ev::TextDelta("too late".into()),
        });
        assert_eq!(r.text(&b), "second|for b");

        // Nobody can answer for a chat that is not there: that refuses.
        let mut answer = r.ask("gone");
        assert!(matches!(
            answer.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        r.event("gone", Ev::TextDelta("x".into()));
        r.event("gone", DONE);
        assert!(!r.app.sessions.contains_key("gone"));
    }

    #[test]
    fn switching_keeps_draft_and_queue() {
        let mut r = rig();
        let a = r.send("first");
        r.send("queued");
        r.app.cur_mut().composer = "draft".into();
        r.app.cur_mut().attachments = vec!["f.txt".into()];
        r.app.new_chat();
        let b = r.app.active.clone();
        assert_ne!(a, b);
        assert_eq!(r.app.cur().composer, "");
        assert!(r.app.cur().attachments.is_empty() && r.app.cur().queue.is_empty());
        // A draft in a chat that has no row yet must stay reachable.
        r.app.cur_mut().composer = "unsent".into();
        r.app.open_chat(&a);
        assert_eq!(r.app.cur().composer, "draft");
        assert_eq!(r.app.cur().attachments, ["f.txt"]);
        assert_eq!(r.app.cur().queue.len(), 1);
        assert!(r.app.cur().busy, "opening it again stops nothing");
        r.app.new_chat();
        assert_eq!(r.app.active, b);
        assert_eq!(r.app.cur().composer, "unsent");
    }

    #[test]
    fn status_matrix() {
        use SessionStatus::*;
        let mut s = Session::new("a".into(), String::new());
        assert_eq!(s.status(false), Idle);
        s.finished = true;
        assert_eq!((s.status(false), s.status(true)), (Finished, Idle));
        s.busy = true;
        assert_eq!(
            (s.status(false), s.status_text(false)),
            (Working, "Working")
        );
        s.waiting = true;
        assert_eq!(s.status_text(false), "Waiting for another chat to finish");
        let (reply, _answer) = oneshot::channel();
        s.pending = Some(crate::app::PendingApproval {
            id: "t".into(),
            tool: "bash".into(),
            pretty: String::new(),
            change: None,
            new_file: false,
            reply,
        });
        assert_eq!((s.status(true), s.status(false)), (NeedsYou, NeedsYou));

        // Finished is news until the chat is opened.
        let mut r = rig();
        let a = r.send("first");
        r.app.new_chat();
        r.event(&a, Ev::Waiting);
        assert_eq!(
            r.app.sessions[&a].status_text(false),
            "Waiting for another chat to finish"
        );
        r.event(&a, Ev::Started);
        assert_eq!(r.app.sessions[&a].status_text(false), "Working");
        r.event(&a, DONE);
        assert_eq!(r.app.sessions[&a].status(false), Finished);
        r.app.open_chat(&a);
        r.app.new_chat();
        assert_eq!(r.app.sessions[&a].status(false), Idle);
    }

    #[test]
    fn a_background_chat_finishing_leaves_the_one_on_screen_alone() {
        let mut r = rig();
        let a = r.send("first");
        r.send("next for a");
        r.app.new_chat();
        let b = r.send("second");
        r.app.cur_mut().composer = "typing".into();
        r.app.drain_queue();
        r.app.view = View::Settings;
        let mut answer = r.ask(&a);
        assert_eq!(r.app.needing_answer(), [a.clone()].into());
        assert!(r.app.cur().pending.is_none());
        assert!(answer
            .try_recv()
            .is_err_and(|e| e == oneshot::error::TryRecvError::Empty));
        assert!(!r.app.sessions[&a].droppable());

        r.event(&a, DONE);
        r.app.drain_queue();
        assert!(r.app.active == b && r.app.view == View::Settings);
        assert!(r.app.cur().busy && r.app.cur().composer == "typing");
        assert_eq!(r.text(&b), "second");
        // Its queue went on in the background, in its own chat.
        assert!(r.app.sessions[&a].busy && r.app.sessions[&a].queue.is_empty());
        assert_eq!(r.text(&a), "first|next for a");
    }

    #[test]
    fn chats_working_in_one_folder_are_noticed() {
        let mut r = rig();
        r.send("first");
        assert!(!r.app.folder_shared(), "its own work is not another's");
        r.app.new_chat();
        assert!(r.app.folder_shared());
        r.app.cur_mut().workspace.push_str("-other");
        assert!(!r.app.folder_shared());
    }

    #[test]
    fn only_idle_saved_chats_without_a_draft_are_dropped() {
        let mut r = rig();
        let saved = |r: &mut Rig, id: &str| {
            history::save_chat(&Chat {
                id: id.into(),
                messages: Some(vec![serde_json::json!(
                    {"id":"m","role":"user","parts":[{"type":"text","text":id}]}
                )]),
                ..Chat::default()
            })
            .unwrap();
            r.app.open_chat(id);
        };
        saved(&mut r, "busy");
        r.app.cur_mut().busy = true;
        saved(&mut r, "asking");
        let _answer = r.ask("asking");
        saved(&mut r, "queued");
        r.app.cur_mut().queue.push(crate::logic::QueueItem {
            text: "q".into(),
            files: vec![],
        });
        r.app.cur_mut().queue.pause();
        saved(&mut r, "draft");
        r.app.cur_mut().composer = "d".into();
        saved(&mut r, "failed");
        r.app.cur_mut().error = Some("no".into());
        saved(&mut r, "unread");
        r.app.cur_mut().finished = true;
        for i in 0..9 {
            saved(&mut r, &format!("idle{i}"));
        }
        let mut kept: Vec<_> = r.app.sessions.keys().cloned().collect();
        kept.sort();
        assert_eq!(
            kept,
            [
                "asking", "busy", "draft", "failed", "idle3", "idle4", "idle5", "idle6", "idle7",
                "idle8", "queued", "unread"
            ]
        );
    }

    #[test]
    fn a_background_question_waits_in_its_own_chat() {
        let mut r = rig();
        let a = r.send("first");
        r.app.new_chat();
        r.send("second");
        let (reply, mut answer) = oneshot::channel();
        let question = oc_core::agent::Question::Choice {
            question: "Which?".into(),
            options: vec!["x".into(), "y".into()],
        };
        let id = "q".to_string();
        r.event(
            &a,
            Ev::Question {
                id,
                question,
                reply,
            },
        );
        assert_eq!(r.app.sessions[&a].status(false), SessionStatus::NeedsYou);
        assert!(r.app.cur().review.question.is_none() && !r.app.sessions[&a].droppable());
        assert!(answer
            .try_recv()
            .is_err_and(|e| e == oneshot::error::TryRecvError::Empty));
        r.app.open_chat(&a);
        r.app.stop();
        assert!(answer
            .try_recv()
            .is_err_and(|e| e == oneshot::error::TryRecvError::Closed));
    }

    #[test]
    fn changes_stay_with_their_chat() {
        let mut r = rig();
        let a = r.send("first");
        r.app.new_chat();
        let changed = |after: &str| Ev::FileChanged {
            path: "f".into(),
            before: None,
            after: after.as_bytes().to_vec(),
            omitted: false,
        };
        r.event(&a, changed("1\n"));
        // Written just before Stop: the file changed all the same.
        r.app.on_event(Marked {
            chat_id: Some(a.clone()),
            turn: 999,
            ev: changed("1\n2\n"),
        });
        assert_eq!(r.app.sessions[&a].review.totals(), (2, 0));
        assert!(r.app.cur().review.files().is_empty());
        r.event(&a, DONE);
        r.app.open_chat(&a);
        assert_eq!(r.app.cur().review.files().len(), 1);
        assert!(!r.app.cur().droppable(), "the list is only in memory");
    }

    #[test]
    fn deleted_chat_stays_deleted() {
        let mut r = rig();
        let a = r.send("first");
        let mut answer = r.ask(&a);
        r.app.delete_chat(&a);
        assert!(r.app.active != a && r.app.cur().msgs.is_empty());
        assert!(matches!(
            answer.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        r.event(&a, Ev::TextDelta("late".into()));
        r.event(&a, Ev::Saved);
        r.event(&a, DONE);
        assert!(!r.app.sessions.contains_key(&a));
    }

    /// `/clear` and a new folder empty the chat after the frame has begun.
    #[test]
    fn empty_chat_can_be_drawn() {
        let mut r = rig();
        assert!(r.app.cur().msgs.is_empty());
        let ctx = eframe::egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| r.app.conversation(ui));
        out.textures_delta.clear();
    }

    /// Every frame lays the reply out again, so a running chat must leave time
    /// between frames; `App::ui` asks for the next one.
    #[test]
    fn a_running_chat_does_not_redraw_nonstop() {
        let mut r = rig();
        r.app.setup = None;
        crate::theme::install(&r.app.ctx);
        let a = r.send("hi");
        r.event(&a, Ev::TextDelta("reply".into()));
        let (id, name, input) = ("c".into(), "bash".into(), "{}".into());
        r.event(&a, Ev::ToolStart { id, name, input });
        assert!(r.app.cur().busy);
        let ctx = r.app.ctx.clone();
        let mut delay = None;
        for i in 0..60 {
            let input = eframe::egui::RawInput {
                time: Some(f64::from(i) * 0.05),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| r.app.render(ui));
            out.textures_delta.clear();
            delay = out.viewport_output.values().map(|v| v.repaint_delay).min();
        }
        assert!(delay.is_some_and(|d| !d.is_zero()), "{delay:?}");
    }

    /// Draws a few frames; returns how many texts starting with `prefix` are
    /// wholly in view.
    fn rows_in_view(r: &mut Rig, prefix: &str) -> usize {
        use eframe::egui::{pos2, Rect, Shape};
        let ctx = r.app.ctx.clone();
        let mut shapes = Vec::new();
        for _ in 0..4 {
            let input = eframe::egui::RawInput {
                screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(1180.0, 780.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| r.app.render(ui));
            out.textures_delta.clear();
            shapes = out.shapes;
        }
        shapes
            .iter()
            .filter(|s| match &s.shape {
                Shape::Text(t) => {
                    t.galley.text().starts_with(prefix)
                        && s.clip_rect.contains_rect(t.visual_bounding_rect())
                }
                _ => false,
            })
            .count()
    }

    /// A search with one hit shrinks a list; the next one must get the room back.
    #[test]
    fn filtered_menus_grow_back() {
        let mut r = rig();
        r.app.setup = None;
        crate::theme::install(&r.app.ctx);

        r.app.cur_mut().composer = "/".into();
        let all = rows_in_view(&mut r, "/");
        assert!(all > 3, "{all} commands in view");
        r.app.cur_mut().composer = "/bypass".into();
        rows_in_view(&mut r, "/");
        r.app.cur_mut().composer = "/".into();
        assert_eq!(rows_in_view(&mut r, "/"), all, "commands");
        r.app.cur_mut().composer.clear();

        let model = |i: usize| crate::engine::ModelInfo {
            id: format!("p/nemo-{i}"),
            context_window: 32_000,
        };
        r.app.models = Some(vec![crate::engine::ModelGroup {
            name: "P".into(),
            models: (0..20).map(model).collect(),
            error: None,
        }]);
        r.app.menu_key = Some(crate::shortcuts::Action::ModelMenu);
        let all = rows_in_view(&mut r, "nemo-");
        assert!(all > 3, "{all} models in view");
        r.app.model_q = "mo-19".into();
        assert_eq!(rows_in_view(&mut r, "nemo-"), 1);
        r.app.model_q = "mo".into();
        assert_eq!(rows_in_view(&mut r, "nemo-"), all, "models");
    }

    #[test]
    fn failed_retry_shows_the_old_reply_again() {
        let mut r = rig();
        let a = r.send("hi");
        r.event(&a, Ev::TextDelta("old".into()));
        r.event(&a, DONE);
        r.app.retry();
        assert_eq!(r.text(&a), "hi");
        r.event(&a, Ev::Error("offline".into()));
        r.event(&a, DONE);
        assert_eq!(r.text(&a), "hi|old");
        // Stopped before anything arrived.
        r.app.retry();
        r.app.stop();
        assert_eq!(r.text(&a), "hi|old");
        // A new reply takes its place.
        r.app.retry();
        r.event(&a, Ev::TextDelta("new".into()));
        r.event(&a, DONE);
        assert_eq!(r.text(&a), "hi|new");
    }
}
