//! `eframe::App` and the main screen: startup gates, keyboard shortcuts, the
//! title bar and the conversation (messages, tool cards, approvals).

use crate::app::{App, View};
use crate::logic::{self, Block, Role, ToolUi};
use crate::theme::{self, pal, Icon, COLUMN};
use crate::transcript;
use eframe::egui::{self, vec2, Key, Modifiers, RichText, Stroke};
use egui::collapsing_header::CollapsingState;
use egui_commonmark::CommonMarkViewer;

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_engine();
        self.poll_bg();
        self.drain_queue();
        self.handle_dropped(ui.ctx());
        self.render(ui);
        if self.busy {
            // Long tool runs emit nothing; keep the spinner alive.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
    }
}

impl App {
    pub fn render(&mut self, ui: &mut egui::Ui) {
        if self.cfg_error.is_some() {
            self.settings_error_gate(ui);
            return;
        }
        if self.needs_workspace() && self.view != View::Settings {
            self.workspace_gate(ui);
            return;
        }
        self.shortcuts(ui.ctx());
        if self.sidebar_open {
            self.sidebar(ui);
        }
        match self.view {
            View::Chat => self.chat_view(ui),
            View::Settings => self.settings_panel(ui),
            View::Schedules => self.schedules_panel(ui),
            View::Memory => self.memory_panel(ui),
        }
    }

    /// Runs before the widgets, so a menu that is open keeps its Escape.
    fn shortcuts(&mut self, ctx: &egui::Context) {
        let menu = egui::Popup::is_any_open(ctx)
            || self.renaming.is_some()
            || (self.view == View::Chat && !self.slash_menu().is_empty());
        let press = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        if press(Modifiers::COMMAND, Key::N) {
            self.new_chat();
        }
        if press(Modifiers::COMMAND, Key::K) {
            self.sidebar_open = true;
            ctx.memory_mut(|m| m.request_focus(crate::sidebar::search_id()));
        }
        if press(Modifiers::COMMAND, Key::B) {
            self.sidebar_open = !self.sidebar_open;
        }
        if press(Modifiers::COMMAND, Key::Comma) {
            self.toggle_settings();
        }
        if !menu && ctx.input(|i| i.key_pressed(Key::Escape)) {
            if self.view != View::Chat {
                self.view = View::Chat;
                self.focus_composer = true;
            } else if self.busy {
                self.stop();
            }
        }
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
                    if self.msgs.is_empty() {
                        self.chat_workspace = self.cfg.workspace.clone();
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

    fn workspace_gate(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.26);
                ui.label(RichText::new("Welcome to OpenClaude").font(theme::serif(32.0)));
                ui.add_space(8.0);
                ui.weak("Choose the project folder to work in. It only touches files inside it.");
                if !self.cfg.workspace.is_empty() {
                    ui.weak(format!(
                        "{} can't be used: it is missing, or too broad to work in.",
                        self.cfg.workspace
                    ));
                }
                ui.add_space(18.0);
                if theme::primary_button(ui, "Choose folder\u{2026}").clicked() {
                    self.pick_workspace();
                }
                ui.add_space(8.0);
                ui.small(RichText::new("You can switch folders at any time.").weak());
            });
        });
    }

    // --------------------------------------------------------------- chat

    fn chat_view(&mut self, ui: &mut egui::Ui) {
        let bg = pal(ui).bg;
        let frame = egui::Frame::NONE.fill(bg);
        if self.msgs.is_empty() {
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
                    ui.add(egui::Label::new(title).truncate());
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
                .id_salt(&self.chat_id)
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    theme::column(ui, COLUMN, |ui| self.conversation(ui));
                });
        });
    }

    fn conversation(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        let msgs = std::mem::take(&mut self.msgs);
        let last = msgs.len() - 1;
        let width = ui.available_width();
        let versions: Vec<u64> = msgs.iter().map(transcript::version).collect();
        // All but the last, which is always drawn: a reply that is still
        // arriving must not take the place its shorter self had.
        let known: Vec<Option<f32>> = msgs[..last]
            .iter()
            .zip(&versions)
            .map(|(m, v)| self.heights.get(&m.id, *v, width))
            .collect();
        let top = ui.cursor().top();
        let clip = ui.clip_rect();
        let near = transcript::visible(
            &known,
            clip.top() - clip.height() - top,
            clip.bottom() + clip.height() - top,
        );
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
            let id = egui::Id::unique(("message", &self.chat_id, i));
            ui.scope_builder(egui::UiBuilder::new().scope_id(id), |ui| match m.role {
                Role::User => user_bubble(ui, m),
                Role::Assistant => self.reply(ui, m, i == last),
            });
            ui.add_space(12.0);
            self.heights.set(&m.id, versions[i], ui.cursor().top() - y);
        }
        self.msgs = msgs;
        if self.pending.is_some() {
            self.approval_card(ui);
        } else if self.busy {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(15.0).color(pal(ui).accent));
                ui.weak("Working\u{2026}");
            });
        }
        ui.add_space(20.0);
    }

    fn reply(&mut self, ui: &mut egui::Ui, m: &logic::UiMsg, last: bool) {
        for b in &m.blocks {
            match b {
                Block::Text(t) => {
                    ui.scope(|ui| {
                        reading_style(ui);
                        let cache = self.md_caches.entry(m.id.clone()).or_default();
                        CommonMarkViewer::new().show(ui, cache, t);
                    });
                    ui.add_space(4.0);
                }
                Block::Tool {
                    call_id,
                    name,
                    input,
                    state,
                    output,
                } => tool_card(ui, call_id, name, input, state, output),
            }
        }
        if last && !self.busy {
            let text: Vec<&str> = m
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            if !text.is_empty() && theme::icon_button(ui, Icon::Copy, "Copy reply").clicked() {
                ui.ctx().copy_text(text.join("\n\n"));
            }
        }
    }

    fn approval_card(&mut self, ui: &mut egui::Ui) {
        let Some(ask) = self.pending.take() else {
            return;
        };
        let p = pal(ui);
        let mut answer = None;
        egui::Frame::NONE
            .fill(p.raise)
            .stroke(Stroke::new(1.0, p.warn))
            .corner_radius(12)
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let title = match ask.tool.as_str() {
                    "bash" => "Run this command?".to_string(),
                    // `pretty` is the call's arguments as JSON.
                    tool => format!("{}?", logic::tool_title(tool, &ask.pretty, false)),
                };
                ui.label(RichText::new(title).font(theme::bold(14.0)));
                ui.add_space(4.0);
                code_box(ui, &ask.pretty);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, "Allow").clicked() {
                        answer = Some(oc_core::policy::Decision::Run);
                    }
                    if ui.button("Deny").clicked() {
                        answer = Some(oc_core::policy::Decision::Denied(
                            "User denied the tool call".into(),
                        ));
                    }
                });
            });
        match answer {
            Some(d) => {
                let _ = ask.reply.send(d);
            }
            None => self.pending = Some(ask),
        }
    }
}

/// Replies read like a page: serif, larger than the controls around them.
fn reading_style(ui: &mut egui::Ui) {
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
        let Block::Text(t) = b else { continue };
        let max = full * 0.8 - 28.0;
        let galley = ui.fonts_mut(|f| f.layout(t.clone(), font.clone(), p.text, max));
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
    }
}

/// Monospace text in a tinted box that scrolls when long.
fn code_box(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(pal(ui).panel)
        .corner_radius(8)
        .inner_margin(10.0)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("code", ui.next_auto_id()))
                .max_height(260.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text).monospace()).wrap());
                });
        });
}

/// One line saying what a tool did; click for its input and output.
fn tool_card(
    ui: &mut egui::Ui,
    call_id: &str,
    name: &str,
    input: &str,
    state: &ToolUi,
    output: &str,
) {
    let p = pal(ui);
    let id = ui.make_persistent_id(("tool", call_id));
    let mut fold = CollapsingState::load_with_default_open(ui.ctx(), id, false);
    let title = logic::tool_title(name, input, *state == ToolUi::Done);
    egui::Frame::NONE
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(10)
        .show(ui, |ui| {
            let size = vec2(ui.available_width(), 34.0);
            let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
            r.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::DisclosureTriangle, true, &title)
            });
            if r.hovered() || r.has_focus() {
                ui.painter().rect_filled(rect, 10, p.panel);
            }
            let y = rect.center().y;
            let at = egui::pos2(rect.left() + 18.0, y);
            match state {
                ToolUi::Running => {
                    let area = egui::Rect::from_center_size(at, vec2(13.0, 13.0));
                    ui.put(area, egui::Spinner::new().size(13.0).color(p.accent));
                }
                ToolUi::Done => theme::paint_icon(ui.painter(), at, Icon::Check, p.ok),
                ToolUi::Denied => theme::paint_icon(ui.painter(), at, Icon::Close, p.err),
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
            theme::paint_text(ui, pos, end - left, &title, font.clone(), p.muted);
            if !note.is_empty() {
                theme::paint_text(ui, egui::pos2(end + 8.0, y), 92.0, note, font, p.err);
            }
            if r.clicked() {
                fold.toggle(ui);
            }
            fold.show_body_unindented(ui, |ui| {
                egui::Frame::NONE.inner_margin(10.0).show(ui, |ui| {
                    ui.small(RichText::new("Input").weak());
                    code_box(ui, &logic::pretty_input(name, input));
                    if !output.is_empty() {
                        ui.add_space(4.0);
                        ui.small(RichText::new("Result").weak());
                        code_box(ui, output);
                    }
                });
            });
        });
}
