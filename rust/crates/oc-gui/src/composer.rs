//! The message box and everything in it: banners, attachments, the slash menu,
//! and the folder, mode, model, effort and context controls.

use crate::app::App;
use crate::engine::Cmd;
use crate::logic::{self, MeterLevel};
use crate::shortcuts::Action;
use crate::theme::{self, pal, Icon};
use eframe::egui::{self, pos2, vec2, Align, Id, Key, Layout, Modifiers, Popup, RichText, Stroke};
use egui::PopupCloseBehavior::CloseOnClickOutside;

pub fn composer_id() -> Id {
    Id::unique("composer_text")
}

fn notice(ui: &egui::Ui) -> egui::Frame {
    let warn = pal(ui).warn;
    egui::Frame::NONE
        .fill(warn.gamma_multiply(0.1))
        .stroke(Stroke::new(1.0, warn.gamma_multiply(0.45)))
        .corner_radius(10)
        .inner_margin(12.0)
}

impl App {
    /// Drawn under the conversation, or under the greeting of an empty chat.
    pub fn composer(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        if let Some((pname, kname)) = self.needs_key() {
            self.key_banner(ui, &pname, &kname);
        }
        if let Some(e) = self.cur().error.clone() {
            if theme::banner(ui, &e, p.err) {
                self.cur_mut().error = None;
            }
        }
        if let Some(n) = self.cur().note.clone() {
            if theme::banner(ui, &n, p.muted) {
                self.cur_mut().note = None;
            }
        }
        if let Some(why) = self.cur().folder_problem.clone() {
            self.folder_banner(ui, &why);
        }
        if let Some(todos) = crate::review::latest_todos(&self.cur().msgs) {
            crate::review::task_list(ui, &todos);
        }
        self.queued(ui);
        self.slash_menu_ui(ui);
        if self.folder_shared() {
            ui.small(RichText::new("Another chat is working in this folder.").weak());
        }

        let edge = if self.composer_focused {
            p.muted.gamma_multiply(0.7)
        } else {
            p.border_strong
        };
        egui::Frame::NONE
            .fill(p.raise)
            .stroke(Stroke::new(1.0, edge))
            .corner_radius(18)
            .shadow(egui::epaint::Shadow {
                offset: [0, 2],
                blur: 12,
                spread: 0,
                color: egui::Color32::from_black_alpha(14),
            })
            .inner_margin(egui::Margin::symmetric(10, 10))
            .show(ui, |ui| {
                self.attached(ui);
                self.composer_input(ui);
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if theme::icon_button(ui, Icon::Plus, "Attach files").clicked() {
                        self.attach_files();
                    }
                    let folder = self.workspace_label();
                    if theme::chip(ui, Some(Icon::Folder), &folder, false)
                        .on_hover_text(format!(
                            "{}\nClick to work in another folder",
                            self.cur().workspace
                        ))
                        .clicked()
                    {
                        self.pick_workspace();
                    }
                    self.mode_menu(ui);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.send_or_stop(ui);
                        ui.add_space(4.0);
                        self.effort_menu(ui);
                        self.model_menu(ui);
                        self.context_meter(ui);
                    });
                });
            });
    }

    fn send_or_stop(&mut self, ui: &mut egui::Ui) {
        let empty = self.cur().composer.trim().is_empty() && self.cur().attachments.is_empty();
        if self.cur().busy && empty {
            if theme::send_button(ui, Icon::Stop, "Stop (Esc)", true).clicked() {
                self.stop();
            }
            return;
        }
        let tip = if self.cur().busy {
            "Send when the reply finishes (Enter)"
        } else {
            "Send (Enter)"
        };
        let ready = !empty && self.cur().folder_problem.is_none();
        if theme::send_button(ui, Icon::Up, tip, ready).clicked() {
            self.submit();
        }
    }

    fn queued(&mut self, ui: &mut egui::Ui) {
        if self.cur().queue.is_empty() {
            return;
        }
        let mut send = false;
        if self.cur().queue.is_paused() {
            ui.horizontal(|ui| {
                ui.small(RichText::new("Paused by Stop").weak());
                send = ui.small_button("Send now").clicked();
            });
        } else {
            ui.small(RichText::new("Sends when the reply finishes").weak());
        }
        let mut remove = None;
        for (i, item) in self.cur().queue.iter().enumerate() {
            ui.horizontal(|ui| {
                if theme::icon_button(ui, Icon::Close, "Don't send").clicked() {
                    remove = Some(i);
                }
                ui.add(egui::Label::new(&item.text).truncate());
            });
        }
        if let Some(i) = remove {
            self.cur_mut().queue.remove(i);
        }
        if send {
            self.send_queued();
        }
    }

    fn attached(&mut self, ui: &mut egui::Ui) {
        if self.cur().attachments.is_empty() {
            return;
        }
        let mut remove = None;
        ui.horizontal_wrapped(|ui| {
            for (i, f) in self.cur().attachments.iter().enumerate() {
                let name = f.rsplit(['/', '\\']).next().unwrap_or(f);
                if ui
                    .button(RichText::new(format!("{name}  \u{d7}")).small())
                    .on_hover_text(format!("{f}\nClick to remove"))
                    .clicked()
                {
                    remove = Some(i);
                }
            }
        });
        if let Some(i) = remove {
            self.cur_mut().attachments.remove(i);
        }
        ui.add_space(4.0);
    }

    // --------------------------------------------------------------- menus

    /// Whether this menu's shortcut was pressed; if so it opens or closes.
    fn menu_shortcut(&mut self, chip: &egui::Response, menu: Action) -> bool {
        if self.menu_key != Some(menu) {
            return false;
        }
        self.menu_key = None;
        Popup::toggle_id(&chip.ctx, Popup::default_response_id(chip));
        // Or Enter would send the draft while the menu is up.
        chip.ctx.memory_mut(|m| m.stop_text_input());
        true
    }

    fn mode_menu(&mut self, ui: &mut egui::Ui) {
        use oc_core::config::Mode;
        const MODES: [(Mode, &str, &str); 4] = [
            (Mode::Ask, "Manual", "Asks before every change"),
            (Mode::Auto, "Auto", "An AI check blocks risky commands"),
            (Mode::Plan, "Plan", "Reads only, changes nothing"),
            (Mode::Bypass, "Bypass permissions", "No safety check at all"),
        ];
        let now = self.cfg.mode;
        let label = MODES.iter().find(|m| m.0 == now).map_or("", |m| m.1);
        let chip = if now == Mode::Bypass {
            theme::danger_chip(ui, label)
        } else {
            theme::chip(ui, None, label, true)
        };
        let r = chip.on_hover_text("Mode (Ctrl+Shift+M)");
        self.menu_shortcut(&r, Action::ModeMenu);
        let mut pick = None;
        Popup::menu(&r).width(270.0).show(|ui| {
            for (mode, title, note) in MODES {
                if theme::menu_item(ui, title, note, mode == now) {
                    pick = Some(mode);
                }
            }
        });
        if let Some(mode) = pick {
            self.set_mode(mode);
        }
    }

    fn effort_menu(&mut self, ui: &mut egui::Ui) {
        use oc_core::config::Effort;
        const EFFORTS: [(Effort, &str); 5] = [
            (Effort::Low, "Low"),
            (Effort::Medium, "Medium"),
            (Effort::High, "High"),
            (Effort::Xhigh, "Very high"),
            (Effort::Max, "Max"),
        ];
        let now = self.cfg.effort;
        let label = EFFORTS.iter().find(|e| e.0 == now).map_or("", |e| e.1);
        let r = theme::chip(ui, None, label, true).on_hover_text("Reasoning effort (Ctrl+Shift+E)");
        self.menu_shortcut(&r, Action::EffortMenu);
        let mut pick = None;
        Popup::menu(&r).width(170.0).show(|ui| {
            ui.small(RichText::new("Reasoning effort").weak());
            for (effort, title) in EFFORTS {
                if theme::menu_item(ui, title, "", effort == now) {
                    pick = Some(effort);
                }
            }
        });
        if let Some(effort) = pick {
            self.update_cfg(|c| c.effort = effort);
        }
    }

    fn model_menu(&mut self, ui: &mut egui::Ui) {
        let label = logic::short_model(&self.cfg.model).to_string();
        let tip = format!("{} (Ctrl+Shift+I)", self.cfg.model);
        let r = theme::chip(ui, None, &label, true).on_hover_text(tip);
        let opening = self.menu_shortcut(&r, Action::ModelMenu) || r.clicked();
        if opening {
            self.model_q.clear();
            self.request_models();
        }
        let mut pick = None;
        let mut refresh = false;
        let mut searched = false;
        Popup::menu(&r)
            .width(360.0)
            .close_behavior(CloseOnClickOutside)
            .show(|ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        refresh = ui.button("Refresh").clicked();
                        let search = ui.add(
                            egui::TextEdit::singleline(&mut self.model_q)
                                .hint_text("Search models")
                                .background_color(pal(ui).panel)
                                .margin(egui::Margin::symmetric(8, 5))
                                .desired_width(f32::INFINITY),
                        );
                        searched = search.changed();
                        if opening {
                            search.request_focus();
                        }
                    });
                });
                ui.add_space(4.0);
                // A popup offers only its last height, so without a minimum the
                // list could never grow back after a search with few hits.
                let mut list = egui::ScrollArea::vertical()
                    .max_height(340.0)
                    .min_scrolled_height(340.0);
                if searched {
                    list = list.vertical_scroll_offset(0.0);
                }
                list.show(ui, |ui| pick = self.model_list(ui));
                if pick.is_some() {
                    ui.close();
                }
            });
        if refresh {
            self.engine.send(Cmd::FetchModels);
        }
        if let Some(id) = pick {
            self.set_model(id);
        }
    }

    fn model_list(&self, ui: &mut egui::Ui) -> Option<String> {
        ui.set_width(ui.available_width());
        let Some(groups) = &self.models else {
            ui.weak("Loading models\u{2026}");
            return None;
        };
        if groups.is_empty() {
            ui.weak("No models listed yet. Add an API key in Settings.");
        }
        let q = self.model_q.trim().to_lowercase();
        let mut pick = None;
        for g in groups {
            let hits: Vec<_> = g
                .models
                .iter()
                .filter(|m| m.id.to_lowercase().contains(&q))
                .collect();
            if hits.is_empty() && g.error.is_none() {
                continue;
            }
            ui.add_space(4.0);
            ui.small(RichText::new(&g.name).weak());
            if let Some(e) = &g.error {
                ui.colored_label(pal(ui).warn, format!("List unavailable: {e}"));
            }
            for m in hits {
                let note = format!("{} tokens", logic::tok(m.context_window));
                let title = logic::short_model(&m.id);
                if theme::menu_item(ui, title, &note, m.id == self.cfg.model) {
                    pick = Some(m.id.clone());
                }
            }
        }
        pick
    }

    /// A ring that fills with the context window.
    fn context_meter(&mut self, ui: &mut egui::Ui) {
        let window = self.chat_window();
        let Some(used) = self.meter_used() else {
            return; // nothing sent in this chat yet
        };
        let p = pal(ui);
        let color = match logic::meter_level(used, window) {
            MeterLevel::Normal => p.muted,
            MeterLevel::High => p.warn,
            MeterLevel::Full => p.err,
        };
        let share = (used as f64 / window.max(1) as f64).clamp(0.0, 1.0) as f32;
        let text = format!(
            "{} of {} tokens used ({:.0}%)",
            logic::tok(used),
            logic::tok(window),
            share * 100.0
        );
        let (rect, r) = ui.allocate_exact_size(vec2(30.0, 30.0), egui::Sense::click());
        r.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Context: {text}"))
        });
        if r.hovered() || r.has_focus() {
            ui.painter().rect_filled(rect, 8, p.border);
        }
        let c = rect.center();
        ui.painter()
            .circle_stroke(c, 7.0, Stroke::new(2.5, p.border_strong));
        let n = (share * 40.0).ceil().max(1.0) as usize;
        let arc = (0..=n)
            .map(|i| {
                let a = share * std::f32::consts::TAU * i as f32 / n as f32;
                pos2(c.x + 7.0 * a.sin(), c.y - 7.0 * a.cos())
            })
            .collect();
        ui.painter().line(arc, Stroke::new(2.5, color));
        let r = r.on_hover_text(&text);

        let mut compact = false;
        Popup::menu(&r)
            .width(270.0)
            .close_behavior(CloseOnClickOutside)
            .show(|ui| {
                ui.label(RichText::new("Context window").font(theme::bold(14.0)));
                ui.label(&text);
                if let Some(s) = &self.cur().meter {
                    ui.add_space(4.0);
                    for (name, n) in [
                        ("Messages", s.parts.messages),
                        ("Tool results", s.parts.tool_outputs),
                        ("Instructions", s.parts.system),
                        ("Tools", s.parts.tool_defs),
                        ("Memories", s.parts.memories),
                        ("Summary", s.parts.summary),
                    ] {
                        ui.horizontal(|ui| {
                            ui.weak(name);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(logic::tok(n));
                            });
                        });
                    }
                    if s.real != Some(true) {
                        ui.small(RichText::new("Estimated until the next reply").weak());
                    }
                }
                ui.add_space(4.0);
                ui.small(
                    RichText::new("Older messages are summarized automatically at 75%.").weak(),
                );
                if ui
                    .add_enabled(!self.cur().busy, egui::Button::new("Summarize now"))
                    .clicked()
                {
                    compact = true;
                    ui.close();
                }
            });
        if compact {
            self.compact_now();
        }
    }

    // ------------------------------------------------------------- notices

    /// The chat can be read but not continued until it has a usable folder.
    fn folder_banner(&mut self, ui: &mut egui::Ui, why: &str) {
        let mut pick = false;
        notice(ui).show(ui, |ui| {
            ui.add(egui::Label::new(why).wrap());
            if ui.button("Choose folder\u{2026}").clicked() {
                pick = true;
            }
        });
        if pick {
            self.pick_workspace();
        }
    }

    fn key_banner(&mut self, ui: &mut egui::Ui, provider: &str, key_name: &str) {
        let mut save = false;
        let mut open = false;
        notice(ui).show(ui, |ui| {
            ui.label(format!(
                "No API key for {provider} \u{2014} add one to use {}.",
                logic::short_model(&self.cfg.model)
            ));
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.key_input)
                        .password(true)
                        .hint_text(format!("{key_name} key"))
                        .desired_width(320.0),
                );
                if theme::primary_button(ui, "Save key").clicked() {
                    save = true;
                }
                if ui
                    .button("Open settings")
                    .on_hover_text("Providers & keys, model, permissions, MCP, plugins")
                    .clicked()
                {
                    open = true;
                }
            });
        });
        if save {
            self.add_key();
        }
        if open {
            self.open_settings(crate::settings::SetTab::Providers);
        }
    }

    // --------------------------------------------------------------- input

    /// Enter sends, Shift+Enter newlines; ↑/↓ walk sent history (#50) or
    /// the slash menu; the composer must have been focused last frame.
    fn composer_input(&mut self, ui: &mut egui::Ui) {
        let menu = self.slash_menu();
        let menu_open = !menu.is_empty();
        let single_line = !self.cur().composer.contains('\n');
        let focused = self.composer_focused;
        let mut send = false;
        let mut nav = (false, false); // down, up
        let mut escape = false;
        let mut tab = false;
        let mut enter = false;
        let mut recall = (false, false); // up, down

        if focused {
            ui.ctx().input_mut(|i| {
                if menu_open {
                    if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                        nav.0 = true;
                    }
                    if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                        nav.1 = true;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Escape) {
                        escape = true;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Tab) {
                        tab = true;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Enter) {
                        enter = true;
                    }
                } else {
                    if i.consume_key(Modifiers::NONE, Key::Enter) {
                        send = true;
                    }
                    if single_line {
                        if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                            recall.0 = true;
                        }
                        if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                            recall.1 = true;
                        }
                    }
                }
            });
        }

        if menu_open {
            let n = menu.len();
            if nav.0 {
                self.cur_mut().slash_idx = (self.cur().slash_idx + 1) % n;
            }
            if nav.1 {
                self.cur_mut().slash_idx = (self.cur().slash_idx + n - 1) % n;
            }
            if escape {
                self.cur_mut().composer.clear();
                self.cur_mut().slash_idx = 0;
            }
            if tab {
                self.slash_pick(false);
            }
            if enter {
                self.slash_pick(true);
            }
        } else {
            if recall.0 {
                self.do_recall(true);
            }
            if recall.1 {
                self.do_recall(false);
            }
            if send {
                self.submit();
            }
        }

        let hint = if self.cur().msgs.is_empty() {
            "Describe a task or ask a question"
        } else {
            "Reply\u{2026}"
        };
        let resp = egui::ScrollArea::vertical()
            .id_salt("composer_scroll")
            .max_height(220.0)
            .show(ui, |ui| {
                egui::TextEdit::multiline(&mut self.cur_mut().composer)
                    .id(composer_id())
                    .hint_text(hint)
                    .font(egui::FontId::proportional(15.0))
                    .frame(egui::Frame::NONE)
                    .margin(egui::Margin::symmetric(4, 2))
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .return_key(egui::KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                    .show(ui)
            })
            .inner;
        if std::mem::take(&mut self.focus_composer) {
            ui.memory_mut(|m| m.request_focus(composer_id()));
        }
        self.composer_focused = resp.response.has_focus();
        if resp.response.changed() {
            // Programmatic sets (recall/slash insert) must not reset the
            // cursor; only a real keystroke does (TS onChange).
            if self.cur().last_programmatic.as_deref() != Some(self.cur().composer.as_str()) {
                self.cur_mut().slash_idx = 0;
                self.cur_mut().recall = logic::Recall::default();
            }
        }
        self.cur_mut().last_programmatic = None;
    }

    fn slash_menu_ui(&mut self, ui: &mut egui::Ui) {
        let menu = self.slash_menu();
        if menu.is_empty() {
            return;
        }
        let Some((_, cmds)) = &self.slash else {
            return;
        };
        let mut hit = None;
        let idx = self.cur().slash_idx % menu.len();
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    for (row, &ci) in menu.iter().enumerate() {
                        let c = &cmds[ci];
                        let args = c.args.as_ref().map(|a| format!(" {a}"));
                        let text = format!("/{}{}", c.name, args.unwrap_or_default());
                        if theme::slash_row(ui, &text, &c.desc, row == idx) {
                            hit = Some(row);
                        }
                    }
                });
        });
        if let Some(row) = hit {
            self.cur_mut().slash_idx = row;
            self.slash_pick(false);
        }
    }
}
