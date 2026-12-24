//! The sidebar: new chat, schedules, memory, search, and saved chats by date.

use crate::app::{App, View};
use crate::logic;
use crate::session::SessionStatus;
use crate::theme::{self, pal, Icon};
use eframe::egui::{self, pos2, vec2, Align, Color32, FontId, Id, Key, Layout, Popup, RichText};

pub fn search_id() -> Id {
    Id::unique("chat_search")
}

/// What a click in the chat list asked for; applied once drawing is done.
enum Act {
    Open(String),
    Pin(String, bool),
    Rename(String, String),
    AskDelete(String),
    Delete(String),
    Renamed(String, Option<String>),
    Keep,
}

impl App {
    pub fn sidebar(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let frame = egui::Frame::NONE
            .fill(p.panel)
            .inner_margin(egui::Margin::same(10));
        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(264.0)
            .size_range(200.0..=400.0)
            .frame(frame)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    ui.label(RichText::new("OpenClaude").font(theme::serif(19.0)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::icon_button(ui, Icon::Sidebar, "Hide sidebar (Ctrl+B)").clicked()
                        {
                            self.sidebar_open = false;
                        }
                    });
                });
                ui.add_space(6.0);
                if theme::nav_row(ui, Some(Icon::Plus), "New chat", false)
                    .on_hover_text("Ctrl+N")
                    .clicked()
                {
                    self.new_chat();
                }
                let on = self.view == View::Schedules;
                if theme::nav_row(ui, Some(Icon::Clock), "Schedules", on).clicked() {
                    self.open_schedules();
                }
                let on = self.view == View::Memory;
                if theme::nav_row(ui, Some(Icon::Memory), "Memory", on).clicked() {
                    self.open_memory();
                }
                ui.add_space(8.0);

                egui::Panel::bottom("sidebar_foot")
                    .frame(egui::Frame::NONE)
                    .show_separator_line(false)
                    .show(ui, |ui| {
                        ui.add_space(6.0);
                        if let Some(v) = &self.update {
                            if self.cfg.check_updates != Some(false) {
                                ui.horizontal(|ui| {
                                    ui.add_space(8.0);
                                    ui.hyperlink_to(
                                        RichText::new(format!("Update available: {v}")).small(),
                                        oc_core::update::PAGE,
                                    );
                                });
                                ui.add_space(4.0);
                            }
                        }
                        let on = self.view == View::Settings;
                        if theme::nav_row(ui, Some(Icon::Gear), "Settings", on)
                            .on_hover_text("Ctrl+,")
                            .clicked()
                        {
                            self.toggle_settings();
                        }
                    });
                self.chat_list(ui);
            });
    }

    fn chat_list(&mut self, ui: &mut egui::Ui) {
        if !self.chats.is_empty() {
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.chat_q)
                    .id(search_id())
                    .hint_text("Search chats")
                    .margin(egui::Margin::symmetric(10, 6))
                    .desired_width(f32::INFINITY),
            );
            if search.changed() {
                self.regroup();
            }
        }
        let midnight = oc_core::schedule::local_midnight(crate::app::now_ms());
        // A search never hides a chat that is waiting for an answer.
        if midnight != self.grouped_at || self.needing_answer() != self.grouped_need {
            self.regroup();
        }
        if self.chats.is_empty() && !self.chat_loads.loaded {
            return; // still reading the list
        }
        if self.groups.is_empty() {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.weak(if self.chats.is_empty() {
                    "Your chats will appear here."
                } else {
                    "No chats match."
                });
            });
            return;
        }
        let mut act = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for g in &self.groups {
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.small(RichText::new(g.label).weak());
                    });
                    for &i in &g.rows {
                        if let Some(a) = self.chat_row(ui, &self.chats[i]) {
                            act = Some(a);
                        }
                    }
                }
            });
        match act {
            None => {}
            Some(Act::Open(id)) => self.open_chat(&id),
            Some(Act::Pin(id, on)) => self.pin_chat(&id, on),
            Some(Act::Rename(id, title)) => {
                self.renaming = Some((id, title));
                self.confirm_del = None;
            }
            Some(Act::Renamed(id, text)) => {
                self.renaming = None;
                if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
                    self.rename_chat(&id, t.trim());
                }
            }
            Some(Act::AskDelete(id)) => self.confirm_del = Some(id),
            Some(Act::Delete(id)) => self.delete_chat(&id),
            Some(Act::Keep) => self.confirm_del = None,
        }
    }

    fn chat_row(&self, ui: &mut egui::Ui, c: &oc_core::history::ChatSummary) -> Option<Act> {
        let id = || c.id.clone();
        let p = pal(ui);
        if let Some((_, text)) = self.renaming.as_ref().filter(|(i, _)| *i == c.id) {
            let edit = Id::unique(("rename", &c.id));
            // Typed text lives in egui's memory until it is accepted.
            let mut now = ui
                .data(|d| d.get_temp::<String>(edit))
                .unwrap_or_else(|| text.clone());
            let r = ui.add(
                egui::TextEdit::singleline(&mut now)
                    .id(edit)
                    .margin(egui::Margin::symmetric(9, 6))
                    .desired_width(f32::INFINITY),
            );
            let first = ui.data(|d| d.get_temp::<String>(edit)).is_none();
            ui.data_mut(|d| d.insert_temp(edit, now.clone()));
            if first {
                r.request_focus();
            } else if r.lost_focus() {
                ui.data_mut(|d| d.remove_temp::<String>(edit));
                let cancelled = ui.input(|i| i.key_pressed(Key::Escape));
                return Some(Act::Renamed(id(), (!cancelled).then_some(now)));
            }
            return None;
        }
        if self.confirm_del.as_deref() == Some(&c.id) {
            let mut act = None;
            egui::Frame::NONE
                .fill(p.raise)
                .stroke(egui::Stroke::new(1.0, p.border_strong))
                .corner_radius(8)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let title = c.title.as_deref().unwrap_or("Untitled");
                    ui.add(egui::Label::new(format!("Delete \u{201c}{title}\u{201d}?")).wrap());
                    ui.horizontal(|ui| {
                        let red = RichText::new("Delete").color(p.err);
                        if ui.button(red).clicked() {
                            act = Some(Act::Delete(id()));
                        }
                        if ui.button("Keep").clicked() {
                            act = Some(Act::Keep);
                        }
                    });
                });
            return act;
        }

        let title = c.title.as_deref().unwrap_or("Untitled");
        let current = self.view == View::Chat && c.id == self.active;
        let session = self.sessions.get(&c.id);
        let (status, status_text) = session.map_or((SessionStatus::Idle, ""), |s| {
            let active = c.id == self.active;
            (s.status(active), s.status_text(active))
        });
        let size = vec2(ui.available_width(), 32.0);
        let (rect, row) = ui.allocate_exact_size(size, egui::Sense::click());
        if !ui.is_rect_visible(rect) {
            return None;
        }
        row.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, current, title));
        let dots = egui::Rect::from_center_size(
            pos2(rect.right() - 17.0, rect.center().y),
            vec2(26.0, 26.0),
        );
        let menu = ui.interact(dots, row.id.with("menu"), egui::Sense::click());
        menu.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Options for {title}"))
        });
        let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&menu));
        // At the right edge, or beside the menu button while that shows.
        let mut mark = dots;
        let state = (status != SessionStatus::Idle).then(|| {
            let was_hot = ui.rect_contains_pointer(rect) || row.has_focus() || menu.has_focus();
            if was_hot || open {
                mark = dots.translate(vec2(-26.0, 0.0));
            }
            let state = ui.interact(mark, row.id.with("status"), egui::Sense::hover());
            state.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Status, true, status_text));
            state
        });
        let on_mark = state.as_ref().is_some_and(|s| s.hovered());
        let hot = row.hovered()
            || menu.hovered()
            || on_mark
            || row.has_focus()
            || menu.has_focus()
            || open;
        let fill = match (current, hot) {
            (true, _) => p.border,
            (_, true) => p.border.gamma_multiply(0.6),
            _ => Color32::TRANSPARENT,
        };
        ui.painter().rect_filled(rect, 8, fill);
        let marked = if state.is_some() { 22.0 } else { 0.0 };
        let w = rect.width() - if hot { 44.0 } else { 18.0 } - marked;
        let left = pos2(rect.left() + 9.0, rect.center().y);
        theme::paint_text(ui, left, w, title, FontId::proportional(14.0), p.text);
        if hot {
            let color = if menu.hovered() || open {
                p.text
            } else {
                p.muted
            };
            theme::paint_icon(ui.painter(), dots.center(), Icon::Dots, color);
        }
        match status {
            SessionStatus::Idle => {}
            SessionStatus::Working => {
                let area = egui::Rect::from_center_size(mark.center(), vec2(12.0, 12.0));
                egui::Spinner::new().color(p.accent).paint_at(ui, area);
            }
            SessionStatus::NeedsYou => {
                ui.painter().circle_filled(mark.center(), 4.5, p.accent);
            }
            SessionStatus::Finished => {
                ui.painter().circle_filled(mark.center(), 3.5, p.muted);
            }
        }
        if let Some(state) = state {
            state.on_hover_text(status_text);
        }

        let mut act = None;
        let mut items = |ui: &mut egui::Ui| {
            let pin = if c.pinned { "Unpin" } else { "Pin" };
            if theme::menu_item(ui, pin, "", false) {
                act = Some(Act::Pin(id(), !c.pinned));
            }
            if theme::menu_item(ui, "Rename", "", false) {
                act = Some(Act::Rename(id(), title.to_string()));
            }
            if theme::menu_item(ui, "Delete", "", false) {
                act = Some(Act::AskDelete(id()));
            }
        };
        Popup::menu(&menu).width(150.0).show(&mut items);
        Popup::context_menu(&row).width(150.0).show(&mut items);
        if act.is_none() && row.clicked() {
            act = Some(Act::Open(id()));
        }
        if !open && !on_mark {
            let folder = logic::folder_name(c.workspace.as_deref().unwrap_or(""));
            let when = logic::rel_time(c.updated);
            row.on_hover_text(if folder.is_empty() {
                format!("{title}\n{when}")
            } else {
                format!("{title}\n{folder} \u{b7} {when}")
            });
        }
        act
    }
}
