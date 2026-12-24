//! Everything that belongs to one chat rather than to the window.

use std::collections::HashMap;

use oc_core::context::CtxStats;

use crate::app::PendingApproval;
use crate::logic::{Queue, Recall, UiMsg};
use crate::transcript::Heights;
use egui_commonmark::CommonMarkCache;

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
    /// Events from older (cancelled) turns of this chat are dropped.
    pub turn: u64,
    pub pending: Option<PendingApproval>,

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
}
