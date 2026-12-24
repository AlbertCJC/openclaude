//! `eframe::App` and the main screen: startup gates, the
//! title bar and the conversation (messages, tool cards, approvals).

use crate::app::{App, View};
use crate::changes_panel;
use crate::diff_view::diff_view;
use crate::logic::{self, Block, BlockGroup, Role, ToolUi};
use crate::review;
use crate::theme::{self, pal, Icon, COLUMN};
use crate::transcript;
use eframe::egui::{self, vec2, RichText, Stroke};
use egui::collapsing_header::CollapsingState;
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use oc_core::config::Mode;
use oc_core::tools::PLAN_APPROVED;

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_dropped(ui.ctx());
        self.render(ui);
        if self.running() > 0 {
            // Long tool runs emit nothing; keep the spinner alive.
            ui.ctx().request_repaint_after(crate::app::FRAME);
        }
    }

    /// Runs even while the window is hidden in the tray, where chats must go
    /// on and a close still has to be answered.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.poll_engine();
        self.poll_bg();
        self.drain_queue();
        if ctx.input(|i| i.viewport().close_requested()) {
            if let Some(question) = logic::quit_question(self.running()) {
                if !crate::shell::setup_is_closing() && !crate::shell::confirm(frame, &question) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }
            }
        }
    }

    /// Closing the window, tray Quit and Setup all end here.
    fn on_exit(&mut self) {
        self.engine.shutdown(std::time::Duration::from_secs(2));
    }
}

impl App {
    pub fn render(&mut self, ui: &mut egui::Ui) {
        if self.cfg_error.is_some() {
            self.settings_error_gate(ui);
            return;
        }
        if self.setup_screen(ui) {
            return;
        }
        self.shortcuts(ui.ctx());
        if self.sidebar_open {
            self.sidebar(ui);
        }
        match self.view {
            View::Chat => {
                if !self.changes_panel(ui) {
                    self.chat_view(ui);
                }
            }
            View::Settings => self.settings_panel(ui),
            View::Schedules => self.schedules_panel(ui),
            View::Memory => self.memory_panel(ui),
        }
        self.shortcut_list(ui.ctx());
    }

    pub fn toggle_settings(&mut self) {
        if self.view == View::Settings {
            self.view = View::Chat;
        } else {
            self.open_settings(self.st.tab);
        }
    }

    /// The button that brings a hidden sidebar back.
    pub fn sidebar_button(&mut self, ui: &mut egui::Ui) {
        if !self.sidebar_open
            && theme::icon_button(ui, Icon::Sidebar, "Show sidebar (Ctrl+B)").clicked()
        {
            self.sidebar_open = true;
        }
    }

    // ------------------------------------------------------------ startup

    /// Settings that can't be read must not be saved over: stop here until
    /// the user repairs the file or chooses to start over.
    fn settings_error_gate(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.26);
                ui.heading("Your settings file can't be read");
                ui.add_space(6.0);
                ui.weak("Nothing has been changed.");
                if let Some(e) = &self.cfg_error {
                    ui.weak(e);
                }
                ui.add_space(16.0);
                if theme::primary_button(ui, "Try again").clicked() {
                    self.refresh_cfg();
                    if self.cur().msgs.is_empty() {
                        self.cur_mut().workspace = self.cfg.workspace.clone();
                    }
                    if self.cfg_error.is_none() {
                        self.begin_setup();
                    }
                }
                if ui.button("Open folder").clicked() {
                    crate::shell::open_folder(&oc_core::config::data_dir());
                }
                if ui
                    .button("Start with new settings")
                    .on_hover_text("Keeps the damaged file. You'll need to add your keys again.")
                    .clicked()
                {
                    self.start_with_new_settings();
                }
            });
        });
    }

    // --------------------------------------------------------------- chat

    fn chat_view(&mut self, ui: &mut egui::Ui) {
        let bg = pal(ui).bg;
        let frame = egui::Frame::NONE.fill(bg);
        if self.cur().msgs.is_empty() {
            egui::CentralPanel::default().frame(frame).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    self.sidebar_button(ui);
                });
                ui.add_space((ui.available_height() * 0.27).max(8.0));
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("What should we build?").font(theme::serif(32.0)));
                });
                ui.add_space(18.0);
                theme::column(ui, COLUMN, |ui| self.composer(ui));
            });
            return;
        }
        egui::Panel::top("title")
            .frame(frame.inner_margin(egui::Margin::symmetric(12, 6)))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_height(30.0);
                    self.sidebar_button(ui);
                    ui.add_space(4.0);
                    let title = RichText::new(self.display_title()).font(theme::bold(14.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let review = &mut self.cur_mut().review;
                        if !review.files().is_empty() {
                            let totals = review.totals();
                            if changes_panel::chip(ui, totals).clicked() {
                                review.panel_open = !review.panel_open;
                            }
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(title).truncate());
                        });
                    });
                });
            });
        egui::Panel::bottom("composer")
            .frame(frame.inner_margin(egui::Margin {
                bottom: 14,
                ..Default::default()
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                theme::column(ui, COLUMN, |ui| self.composer(ui));
            });
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(&self.cur().id)
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    theme::column(ui, COLUMN, |ui| self.conversation(ui));
                });
        });
    }

    pub(crate) fn conversation(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        let msgs = std::mem::take(&mut self.cur_mut().msgs);
        // `/clear` and a new folder empty the chat after the frame has begun.
        let last = msgs.len().saturating_sub(1);
        let width = ui.available_width();
        let versions: Vec<u64> = msgs.iter().map(transcript::version).collect();
        // All but the last, which is always drawn: a reply that is still
        // arriving must not take the place its shorter self had.
        let known: Vec<Option<f32>> = msgs[..last]
            .iter()
            .zip(&versions)
            .map(|(m, v)| self.cur_mut().heights.get(&m.id, *v, width))
            .collect();
        let top = ui.cursor().top();
        let clip = ui.clip_rect();
        let near = transcript::visible(
            &known,
            clip.top() - clip.height() - top,
            clip.bottom() + clip.height() - top,
        );
        let mut retry = false;
        for (i, m) in msgs.iter().enumerate() {
            if let Some(&Some(height)) = known.get(i) {
                if !near.contains(&i) {
                    ui.add_space(height);
                    ui.skip_ahead_auto_ids(1);
                    continue;
                }
            }
            let y = ui.cursor().top();
            // Ids that don't depend on which other messages were drawn.
            let id = egui::Id::unique(("message", &self.cur().id, i));
            ui.scope_builder(egui::UiBuilder::new().scope_id(id), |ui| match m.role {
                Role::User => user_bubble(ui, m),
                Role::Assistant => {
                    let again = i == last && logic::retry_prompt(&msgs).is_some();
                    retry |= self.reply(ui, m, i == last, again);
                }
            });
            ui.add_space(12.0);
            self.cur_mut()
                .heights
                .set(&m.id, versions[i], ui.cursor().top() - y);
        }
        self.cur_mut().msgs = msgs;
        if retry {
            self.retry();
        }
        if self.cur().pending.is_some() {
            self.approval_card(ui);
        } else if self.cur().review.question.is_some() {
            self.question(ui);
        } else if self.cur().busy {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(15.0, 15.0), egui::Sense::hover());
                theme::paint_spinner(ui, rect.center(), 15.0);
                ui.weak(if self.cur().waiting {
                    "Waiting for another chat to finish"
                } else {
                    "Working\u{2026}"
                });
            });
        }
        ui.add_space(20.0);
    }

    /// One assistant message; true when its Retry was clicked.
    fn reply(&mut self, ui: &mut egui::Ui, m: &logic::UiMsg, last: bool, again: bool) -> bool {
        let full = self.cfg.show_tool_details == Some(true);
        for group in logic::group_tools(&m.blocks) {
            match group {
                BlockGroup::Reads(range) => read_group(ui, &m.blocks[range], full),
                BlockGroup::One(i) => match &m.blocks[i] {
                    Block::Text(t) => {
                        ui.scope(|ui| {
                            reading_style(ui);
                            let cache = self.cur_mut().md_caches.entry(m.id.clone()).or_default();
                            CommonMarkViewer::new().show(ui, cache, t);
                        });
                        ui.add_space(4.0);
                    }
                    block => {
                        let cache = self.cur_mut().md_caches.entry(m.id.clone()).or_default();
                        tool_block(ui, block, full, cache);
                    }
                },
            }
        }
        let mut retry = false;
        if last && !self.cur().busy {
            let text: Vec<&str> = m
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            ui.horizontal(|ui| {
                if !text.is_empty() && theme::icon_button(ui, Icon::Copy, "Copy reply").clicked() {
                    ui.ctx().copy_text(text.join("\n\n"));
                }
                if again {
                    retry = theme::chip(ui, None, "Retry", false)
                        .on_hover_text("Send your last message again")
                        .clicked();
                }
            });
        }
        retry
    }

    fn approval_card(&mut self, ui: &mut egui::Ui) {
        let Some(ask) = self.cur_mut().pending.take() else {
            return;
        };
        let p = pal(ui);
        let mut answer = None;
        let reason = &mut self.cur_mut().review.reason;
        egui::Frame::NONE
            .fill(p.raise)
            .stroke(Stroke::new(1.0, p.warn))
            .corner_radius(12)
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let bold = |t: String| RichText::new(t).font(theme::bold(14.0));
                match &ask.change {
                    Some(c) => {
                        let verb = if ask.new_file { "Create" } else { "Edit" };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(bold(format!("{verb} {}", c.path)));
                            ui.label(bold(format!("+{}", c.added)).color(p.ok));
                            ui.label(bold(format!("-{}", c.removed)).color(p.err));
                        });
                    }
                    None if ask.tool == "bash" => {
                        ui.label(bold("Run this command?".into()));
                    }
                    // `pretty` is the call's arguments as JSON.
                    None => {
                        let what = logic::tool_title(&ask.tool, &ask.pretty, false);
                        ui.label(bold(format!("{what}?")));
                    }
                }
                ui.add_space(4.0);
                match &ask.change {
                    Some(c) => diff_view(ui, c, 260.0, &ask.id),
                    None => {
                        if matches!(ask.tool.as_str(), "write_file" | "edit_file") {
                            ui.weak("There is no preview: this would fail as it stands.");
                        }
                        code_box(ui, &ask.pretty, 260.0);
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, "Allow").clicked() {
                        answer = Some(oc_core::policy::Decision::Run);
                    }
                    let deny = ui.button("Deny").clicked();
                    let field = ui.add(
                        egui::TextEdit::singleline(reason)
                            .hint_text("Tell it what to do instead")
                            .margin(egui::Margin::symmetric(8, 5))
                            .desired_width(f32::INFINITY),
                    );
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if deny || enter && !reason.trim().is_empty() {
                        answer = Some(review::denial(reason));
                    }
                });
            });
        match answer {
            Some(d) => {
                let _ = ask.reply.send(d);
            }
            None => self.cur_mut().pending = Some(ask),
        }
    }

    fn question(&mut self, ui: &mut egui::Ui) {
        let s = self.cur_mut();
        let Some(ask) = s.review.question.take() else {
            return;
        };
        let cache = s.md_caches.entry(ask.id.clone()).or_default();
        let answer = review::question_card(ui, &ask.question, &mut s.review.answer, cache);
        let Some(answer) = answer else {
            s.review.question = Some(ask);
            return;
        };
        // The turn goes on in Auto; the message box must say so at once.
        if answer == PLAN_APPROVED {
            self.update_cfg(|c| c.mode = Mode::Auto);
        }
        let _ = ask.reply.send(Some(answer));
    }
}

/// Replies read like a page: serif, larger than the controls around them.
pub fn reading_style(ui: &mut egui::Ui) {
    use egui::TextStyle::{Body, Heading, Monospace, Small};
    let s = ui.style_mut();
    s.text_styles.insert(Body, theme::serif(16.0));
    s.text_styles.insert(Heading, theme::serif(23.0));
    s.text_styles.insert(Small, theme::serif(14.0));
    s.text_styles
        .insert(Monospace, egui::FontId::monospace(13.5));
    s.spacing.item_spacing.y = 8.0;
    // Rows as tall as their text, so list numbers line up with it.
    let row = ui.text_style_height(&Body);
    ui.spacing_mut().interact_size.y = row;
}

fn user_bubble(ui: &mut egui::Ui, m: &logic::UiMsg) {
    let p = pal(ui);
    let font = egui::FontId::proportional(15.0);
    let full = ui.available_width();
    for b in &m.blocks {
        let Block::Text(all) = b else { continue };
        let t = logic::shown_part(all);
        let max = full * 0.8 - 28.0;
        let galley = ui.fonts_mut(|f| f.layout(t.to_string(), font.clone(), p.text, max));
        let w = galley.size().x.ceil() + 1.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(full - w - 28.0);
            egui::Frame::NONE
                .fill(p.panel)
                .corner_radius(16)
                .inner_margin(egui::Margin::symmetric(14, 9))
                .show(ui, |ui| {
                    ui.set_width(w);
                    ui.add(egui::Label::new(RichText::new(t).font(font.clone())).wrap());
                });
        });
        if t.len() < all.len() {
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::icon_button(ui, Icon::Copy, "Copy the whole message").clicked() {
                        ui.ctx().copy_text(all.clone());
                    }
                    ui.small(RichText::new("Only the start of this long message is shown").weak());
                });
            });
        }
    }
}

/// Monospace text in a tinted box that scrolls past `height`.
fn code_box(ui: &mut egui::Ui, text: &str, height: f32) {
    egui::Frame::NONE
        .fill(pal(ui).panel)
        .corner_radius(8)
        .inner_margin(10.0)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("code", ui.next_auto_id()))
                .max_height(height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text).monospace()).wrap());
                });
        });
}

/// The line at the top of a card; click to open what is under it.
fn card_header(ui: &mut egui::Ui, fold: &mut CollapsingState, title: &str, state: &ToolUi) {
    let p = pal(ui);
    let size = vec2(ui.available_width(), 34.0);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::DisclosureTriangle, true, title));
    if r.hovered() || r.has_focus() {
        ui.painter().rect_filled(rect, 10, p.panel);
    }
    let y = rect.center().y;
    let at = egui::pos2(rect.left() + 18.0, y);
    match state {
        ToolUi::Running => theme::paint_spinner(ui, at, 13.0),
        ToolUi::Done => theme::paint_icon(ui.painter(), at, Icon::Check, p.ok),
        ToolUi::Stopped => theme::paint_icon(ui.painter(), at, Icon::Stop, p.muted),
        ToolUi::Failed | ToolUi::Denied | ToolUi::Unfinished => {
            theme::paint_icon(ui.painter(), at, Icon::Close, p.err)
        }
    }
    let note = logic::tool_note(state);
    let right = rect.right() - 18.0;
    theme::paint_icon(
        ui.painter(),
        egui::pos2(right, y),
        Icon::Chevron,
        if r.hovered() { p.text } else { p.muted },
    );
    let font = egui::FontId::proportional(13.0);
    let left = rect.left() + 34.0;
    let end = right - if note.is_empty() { 16.0 } else { 110.0 };
    let pos = egui::pos2(left, y);
    theme::paint_text(ui, pos, end - left, title, font.clone(), p.muted);
    if !note.is_empty() {
        theme::paint_text(ui, egui::pos2(end + 8.0, y), 92.0, note, font, p.err);
    }
    if r.clicked() {
        fold.toggle(ui);
    }
}

fn card_frame(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::NONE
        .stroke(Stroke::new(1.0, pal(ui).border))
        .corner_radius(10)
}

/// Consecutive reads under one line.
fn read_group(ui: &mut egui::Ui, reads: &[Block], full: bool) {
    let Some(Block::Tool { call_id, .. }) = reads.first() else {
        return;
    };
    let running = reads.iter().any(|b| {
        matches!(
            b,
            Block::Tool {
                state: ToolUi::Running,
                ..
            }
        )
    });
    let (state, verb) = if running {
        (ToolUi::Running, "Reading")
    } else {
        (ToolUi::Done, "Read")
    };
    let id = ui.make_persistent_id(("reads", call_id, full));
    let mut fold = CollapsingState::load_with_default_open(ui.ctx(), id, full);
    card_frame(ui).show(ui, |ui| {
        card_header(
            ui,
            &mut fold,
            &format!("{verb} {} files", reads.len()),
            &state,
        );
        fold.show_body_unindented(ui, |ui| {
            egui::Frame::NONE.inner_margin(8.0).show(ui, |ui| {
                for b in reads {
                    tool_card(ui, b, full);
                }
            });
        });
    });
}

/// A tool call, or the short line the question, plan and task tools get.
fn tool_block(ui: &mut egui::Ui, block: &Block, full: bool, cache: &mut CommonMarkCache) {
    let Block::Tool {
        call_id,
        name,
        input,
        state,
        output,
    } = block
    else {
        return;
    };
    match (name.as_str(), state) {
        // Its card is up, waiting for the answer.
        ("ask_user" | "exit_plan_mode", ToolUi::Running) => {}
        ("todo_write", ToolUi::Done | ToolUi::Running) if !full => {
            ui.weak(logic::tool_title(name, input, *state == ToolUi::Done));
        }
        ("exit_plan_mode", ToolUi::Done) => {
            let plan = serde_json::from_str::<serde_json::Value>(input).unwrap_or_default();
            let said = if output == PLAN_APPROVED {
                "approved"
            } else {
                "answered"
            };
            let id = ui.make_persistent_id(("tool", call_id, full));
            let mut fold = CollapsingState::load_with_default_open(ui.ctx(), id, full);
            card_frame(ui).show(ui, |ui| {
                card_header(ui, &mut fold, &format!("Plan \u{b7} {said}"), state);
                fold.show_body_unindented(ui, |ui| {
                    egui::Frame::NONE.inner_margin(10.0).show(ui, |ui| {
                        let markdown = plan["plan"].as_str().unwrap_or_default();
                        CommonMarkViewer::new().show(ui, cache, markdown);
                    });
                });
            });
        }
        _ => tool_card(ui, block, full),
    }
}

/// One line saying what a tool did; click for its input and output.
fn tool_card(ui: &mut egui::Ui, block: &Block, full: bool) {
    let Block::Tool {
        call_id,
        name,
        input,
        state,
        output,
    } = block
    else {
        return;
    };
    let failed = *state == ToolUi::Failed;
    // In the id, so a card opens when its call fails or details are turned on,
    // and can still be closed.
    let id = ui.make_persistent_id(("tool", call_id, full, failed));
    let mut fold = CollapsingState::load_with_default_open(ui.ctx(), id, full || failed);
    let title = logic::tool_title(name, input, *state == ToolUi::Done);
    let height = if full { f32::INFINITY } else { 260.0 };
    card_frame(ui).show(ui, |ui| {
        card_header(ui, &mut fold, &title, state);
        fold.show_body_unindented(ui, |ui| {
            egui::Frame::NONE.inner_margin(10.0).show(ui, |ui| {
                ui.small(RichText::new("Input").weak());
                code_box(ui, &logic::pretty_input(name, input), height);
                if !output.is_empty() {
                    ui.add_space(4.0);
                    ui.small(RichText::new("Result").weak());
                    code_box(ui, output, height);
                }
            });
        });
    });
}
