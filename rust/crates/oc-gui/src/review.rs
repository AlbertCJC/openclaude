//! Reviewing what a chat does: the question or plan it is waiting on, the files
//! it has changed and its task list.

use crate::logic::{Block, UiMsg};
use crate::theme::{self, pal, Icon};
use eframe::egui::{self, RichText, Stroke};
use egui::collapsing_header::CollapsingState;
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use oc_core::agent::Question;
use oc_core::changes::ChangeSet;
use oc_core::diff::FileChange;
use oc_core::policy::Decision;
use oc_core::tools::{PLAN_APPROVED, PLAN_REJECTED};
use serde::Deserialize;
use std::collections::HashMap;
use tokio::sync::oneshot;

pub struct PendingQuestion {
    /// The asking tool call's.
    pub id: String,
    pub question: Question,
    pub reply: oneshot::Sender<Option<String>>,
}

#[derive(Default)]
pub struct ReviewState {
    pub question: Option<PendingQuestion>,
    /// Typed into the question card.
    pub answer: String,
    /// Typed beside Deny on the approval card.
    pub reason: String,
    pub panel_open: bool,
    /// The next send repeats the last prompt.
    pub retrying: bool,
    /// The panel's file, by place in the list.
    pub selected: usize,
    /// By chat, and kept when another is opened: for as long as the app runs.
    changes: HashMap<String, Tracked>,
}

#[derive(Default)]
struct Tracked {
    set: ChangeSet,
    /// `set.files()`, which copies every diff, so it is not asked each frame.
    files: Vec<FileChange>,
}

impl ReviewState {
    /// A chat was opened or started. A dropped question is dismissed.
    pub fn reset(&mut self) {
        *self = ReviewState {
            changes: std::mem::take(&mut self.changes),
            ..Default::default()
        };
    }

    pub fn record(
        &mut self,
        chat: &str,
        path: String,
        before: Option<Vec<u8>>,
        after: Vec<u8>,
        omitted: bool,
    ) {
        let t = self.changes.entry(chat.to_string()).or_default();
        t.set.record(path, before, after, omitted);
        t.files = t.set.files();
    }

    pub fn files(&self, chat: &str) -> &[FileChange] {
        self.changes.get(chat).map_or(&[], |t| &t.files)
    }

    pub fn totals(&self, chat: &str) -> (u32, u32) {
        self.changes.get(chat).map_or((0, 0), |t| t.set.totals())
    }

    pub fn forget(&mut self, chat: &str) {
        self.changes.remove(chat);
    }
}

/// The answer to an approval card's Deny, with what to do instead if typed.
pub fn denial(reason: &str) -> Decision {
    let reason = reason.trim();
    Decision::Denied(if reason.is_empty() {
        "User denied the tool call".into()
    } else {
        format!("User denied the tool call and said: {reason}")
    })
}

// ------------------------------------------------------------ question, plan

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let p = pal(ui);
    egui::Frame::NONE
        .fill(p.raise)
        .stroke(Stroke::new(1.0, p.warn))
        .corner_radius(12)
        .inner_margin(14.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// `ask_user`'s card or the plan's; the answer once one is given.
pub fn question_card(
    ui: &mut egui::Ui,
    question: &Question,
    typed: &mut String,
    cache: &mut CommonMarkCache,
) -> Option<String> {
    card(ui, |ui| match question {
        Question::Choice { question, options } => {
            ui.label(RichText::new(question).font(theme::bold(14.0)));
            ui.add_space(6.0);
            let mut answer = None;
            ui.horizontal_wrapped(|ui| {
                for (i, option) in options.iter().enumerate() {
                    let clicked = if i == 0 {
                        theme::primary_button(ui, option).clicked()
                    } else {
                        ui.button(option).clicked()
                    };
                    if clicked {
                        answer = Some(option.clone());
                    }
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let send = ui.button("Send").clicked();
                    let field = ui.add(
                        egui::TextEdit::singleline(typed)
                            .hint_text("Or type your own answer")
                            .margin(egui::Margin::symmetric(8, 5))
                            .desired_width(f32::INFINITY),
                    );
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (send || enter) && !typed.trim().is_empty() {
                        answer = Some(typed.trim().to_string());
                    }
                });
            });
            answer
        }
        Question::Plan { markdown } => {
            ui.label(RichText::new("Plan").font(theme::bold(14.0)));
            ui.add_space(4.0);
            CommonMarkViewer::new().show(ui, cache, markdown);
            ui.add_space(8.0);
            let mut answer = None;
            ui.horizontal_wrapped(|ui| {
                if theme::primary_button(ui, "Approve and start").clicked() {
                    answer = Some(PLAN_APPROVED.to_string());
                }
                if ui.button("Keep planning").clicked() {
                    answer = Some(PLAN_REJECTED.to_string());
                }
            });
            answer
        }
    })
}

// ------------------------------------------------------------------ tasks

#[derive(Debug, PartialEq, Deserialize)]
pub struct Todo {
    pub content: String,
    pub status: String,
}

/// The list as the chat's last `todo_write` left it.
pub fn latest_todos(msgs: &[UiMsg]) -> Option<Vec<Todo>> {
    #[derive(Deserialize)]
    struct Input {
        todos: Vec<Todo>,
    }
    let blocks = msgs.iter().rev().flat_map(|m| m.blocks.iter().rev());
    blocks
        .filter_map(|b| match b {
            Block::Tool { name, input, .. } if name == "todo_write" => {
                serde_json::from_str::<Input>(input).ok()
            }
            _ => None,
        })
        .map(|i| i.todos)
        .next()
        .filter(|t| !t.is_empty())
}

/// The collapsible list above the message box.
pub fn task_list(ui: &mut egui::Ui, todos: &[Todo]) {
    let p = pal(ui);
    let done = todos.iter().filter(|t| t.status == "completed").count();
    let title = format!("Tasks \u{b7} {done} of {} done", todos.len());
    let id = ui.make_persistent_id("tasks");
    let mut fold = CollapsingState::load_with_default_open(ui.ctx(), id, true);
    egui::Frame::NONE
        .fill(p.raise)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if theme::chip(ui, None, &title, true).clicked() {
                fold.toggle(ui);
            }
            fold.show_body_unindented(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(120.0)
                    .show(ui, |ui| {
                        for t in todos {
                            todo_row(ui, t);
                        }
                    });
            });
        });
    ui.add_space(4.0);
}

fn todo_row(ui: &mut egui::Ui, t: &Todo) {
    let p = pal(ui);
    let size = egui::vec2(ui.available_width(), 22.0);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::hover());
    let label = format!("{}: {}", t.status.replace('_', " "), t.content);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &label));
    let at = egui::pos2(rect.left() + 12.0, rect.center().y);
    let color = match t.status.as_str() {
        "completed" => {
            theme::paint_icon(ui.painter(), at, Icon::Check, p.ok);
            p.muted
        }
        "in_progress" => {
            ui.painter()
                .circle_stroke(at, 5.0, Stroke::new(1.5, p.accent));
            ui.painter().circle_filled(at, 2.0, p.accent);
            p.text
        }
        _ => {
            ui.painter()
                .circle_stroke(at, 5.0, Stroke::new(1.5, p.muted));
            p.text
        }
    };
    let left = egui::pos2(rect.left() + 28.0, rect.center().y);
    let font = egui::FontId::proportional(13.0);
    theme::paint_text(ui, left, rect.right() - left.x, &t.content, font, color);
    r.on_hover_text(&t.content);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logic::{Role, ToolUi};

    fn todo_msg(input: &str) -> UiMsg {
        UiMsg {
            id: "m".into(),
            role: Role::Assistant,
            blocks: vec![Block::Tool {
                call_id: "c".into(),
                name: "todo_write".into(),
                input: input.into(),
                state: ToolUi::Done,
                output: String::new(),
            }],
        }
    }

    #[test]
    fn the_latest_task_list_wins() {
        let list = |s: &str| {
            todo_msg(&format!(
                r#"{{"todos":[{{"content":"a","status":"{s}"}}]}}"#
            ))
        };
        let msgs = [
            list("pending"),
            list("completed"),
            todo_msg(r#"{"todos":"no"}"#),
        ];
        assert_eq!(latest_todos(&msgs).unwrap()[0].status, "completed");
        assert_eq!(latest_todos(&[]), None);
        assert_eq!(
            latest_todos(&[list("pending"), todo_msg(r#"{"todos":[]}"#)]),
            None
        );
    }

    #[test]
    fn changes_stay_with_their_chat() {
        let mut r = ReviewState::default();
        r.record("a", "f".into(), None, b"1\n".to_vec(), false);
        r.panel_open = true;
        r.reason = "x".into();
        r.reset();
        assert!(!r.panel_open && r.reason.is_empty());
        assert_eq!(r.totals("a"), (1, 0));
        assert_eq!(r.files("a").len(), 1);
        assert!(r.files("b").is_empty());
        r.forget("a");
        assert!(r.files("a").is_empty());
    }

    #[test]
    fn deny_sends_what_was_typed() {
        assert_eq!(
            denial("  "),
            Decision::Denied("User denied the tool call".into())
        );
        assert_eq!(
            denial(" use tabs "),
            Decision::Denied("User denied the tool call and said: use tabs".into())
        );
    }
}
