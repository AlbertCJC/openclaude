//! Rendering + `eframe::App`: sidebar, top bar (model/mode/effort/context),
//! chat list, message stream (markdown, tool cards, approval), composer
//! (slash menu, queue, recall, banners), startup gates.

use crate::app::{App, Pop};
use crate::engine::Cmd;
use crate::logic::{self, Block, Role, ToolUi};
use eframe::egui::{self, Align, Color32, Key, Layout, Modifiers, RichText};
use egui_commonmark::CommonMarkViewer;

const WARN: Color32 = Color32::from_rgb(196, 140, 30);
const ERR: Color32 = Color32::from_rgb(196, 70, 70);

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
        if self.needs_workspace() && self.view != crate::app::View::Settings {
            self.workspace_gate(ui);
            return;
        }
        self.sidebar(ui);
        self.topbar(ui);
        match self.view {
            crate::app::View::Chat => {
                self.composer_panel(ui);
                self.chat_panel(ui);
            }
            crate::app::View::Settings => self.settings_panel(ui),
            crate::app::View::Schedules => self.schedules_panel(ui),
            crate::app::View::Memory => self.memory_panel(ui),
        }
    }

    // ------------------------------------------------------------ startup

    /// Settings that can't be read must not be saved over: stop here until
    /// the user repairs the file or chooses to start over.
    fn settings_error_gate(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(90.0);
                ui.heading("Your settings file can't be read. Nothing has been changed.");
                ui.add_space(6.0);
                if let Some(e) = &self.cfg_error {
                    ui.label(RichText::new(e).weak());
                }
                ui.add_space(14.0);
                if ui.button("Open folder").clicked() {
                    crate::shell::open_folder(&oc_core::config::data_dir());
                }
                ui.add_space(4.0);
                if ui.button("Try again").clicked() {
                    self.refresh_cfg();
                    if self.msgs.is_empty() {
                        self.chat_workspace = self.cfg.workspace.clone();
                    }
                }
                ui.add_space(4.0);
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
                ui.add_space(90.0);
                ui.heading("Open a project folder");
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "OpenClaude works inside one project folder. Your home folder or a \
                         drive root is too broad to work in.",
                    )
                    .weak(),
                );
                if !self.cfg.workspace.is_empty() {
                    ui.add_space(4.0);
                    ui.small(format!(
                        "Current workspace: {} (empty or unsafe)",
                        self.cfg.workspace
                    ));
                }
                ui.add_space(14.0);
                if ui
                    .add_sized([200.0, 32.0], egui::Button::new("Choose folder…"))
                    .clicked()
                {
                    self.pick_workspace();
                }
                ui.add_space(8.0);
                ui.small("You can switch folders later from the sidebar.");
            });
        });
    }

    // ------------------------------------------------------------ sidebar

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(240.0)
            .size_range(180.0..=380.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                if ui.button("+ New chat").clicked() {
                    self.new_chat();
                }
                ui.add_space(4.0);
                ui.separator();
                let chats = self.chats.clone();
                if chats.is_empty() {
                    ui.add_space(6.0);
                    ui.small("No saved conversations yet.");
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for c in chats {
                        self.chat_row(ui, &c);
                    }
                });
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    let label = self.workspace_label();
                    if ui
                        .button(&label)
                        .on_hover_text(self.chat_workspace.clone())
                        .clicked()
                    {
                        self.pick_workspace();
                    }
                    if let Some(v) = &self.update {
                        if self.cfg.check_updates != Some(false) {
                            ui.hyperlink_to(
                                RichText::new(format!("Update available: {v}")).small(),
                                oc_core::update::PAGE,
                            );
                        }
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui
                            .selectable_label(self.view == crate::app::View::Schedules, "Schedules")
                            .on_hover_text("Scheduled prompts (#15)")
                            .clicked()
                        {
                            self.open_schedules();
                        }
                        if ui
                            .selectable_label(self.view == crate::app::View::Memory, "Memory")
                            .on_hover_text("Search and forget memories")
                            .clicked()
                        {
                            self.open_memory();
                        }
                    });
                });
            });
    }

    fn chat_row(&mut self, ui: &mut egui::Ui, c: &oc_core::history::Chat) {
        let id = c.id.clone();
        let current = id == self.chat_id;
        let editing = self.renaming.as_ref().is_some_and(|(i, _)| *i == id);
        let confirming = self.confirm_del.as_deref() == Some(id.as_str());

        egui::Frame::NONE
            .fill(if current {
                ui.visuals().selection.bg_fill
            } else {
                Color32::TRANSPARENT
            })
            .corner_radius(4)
            .inner_margin(egui::Margin::symmetric(6, 3))
            .show(ui, |ui| {
                if editing {
                    let mut text = self
                        .renaming
                        .as_ref()
                        .map(|(_, t)| t.clone())
                        .unwrap_or_default();
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut text)
                            .desired_width(f32::INFINITY)
                            .hint_text("Title"),
                    );
                    let mut commit = None;
                    if resp.has_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        commit = Some(true);
                    }
                    ui.horizontal(|ui| {
                        if ui.small_button("Save").clicked() {
                            commit = Some(true);
                        }
                        if ui.small_button("Cancel").clicked() {
                            commit = Some(false);
                        }
                    });
                    if let Some(save) = commit {
                        self.renaming = None;
                        if save {
                            let t = text.trim().to_string();
                            if !t.is_empty() {
                                self.rename_chat(&id, &t);
                            }
                        }
                    } else {
                        self.renaming = Some((id.clone(), text));
                    }
                    return;
                }

                ui.horizontal(|ui| {
                    let title = c.title.clone().unwrap_or_else(|| "Untitled".into());
                    if ui
                        .selectable_label(current, title)
                        .on_hover_text(logic::rel_time(c.updated))
                        .clicked()
                    {
                        self.open_chat(&id);
                    }
                    if confirming {
                        if ui.small_button("Yes, delete").clicked() {
                            self.delete_chat(&id);
                        }
                        if ui.small_button("No").clicked() {
                            self.confirm_del = None;
                        }
                    } else {
                        if ui.small_button("Rename").clicked() {
                            self.renaming = Some((id.clone(), c.title.clone().unwrap_or_default()));
                        }
                        if ui.small_button("Del").clicked() {
                            self.confirm_del = Some(id.clone());
                        }
                    }
                });
            });
    }

    // ------------------------------------------------------------ top bar

    fn topbar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("topbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("OpenClaude");
                ui.separator();
                ui.weak(self.display_title());
                self.model_chip(ui);
                self.mode_combo(ui);
                self.effort_combo(ui);
                self.context_chip(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .selectable_label(self.view == crate::app::View::Settings, "Settings")
                        .on_hover_text("Providers, model, permissions, MCP, plugins")
                        .clicked()
                    {
                        if self.view == crate::app::View::Settings {
                            self.view = crate::app::View::Chat;
                        } else {
                            let tab = self.st.tab;
                            self.open_settings(tab);
                        }
                    }
                    if self.busy {
                        ui.add(egui::Spinner::new());
                        ui.label("Working…");
                    } else {
                        ui.label(RichText::new("Idle").weak());
                    }
                });
            });
        });
    }

    fn model_chip(&mut self, ui: &mut egui::Ui) {
        let label = format!(
            "{} \u{2022} {}",
            logic::short_model(&self.cfg.model),
            logic::tok(self.window())
        );
        let resp = ui.selectable_label(self.pop == Pop::Model, label);
        if resp.clicked() {
            self.pop = if self.pop == Pop::Model {
                Pop::None
            } else {
                Pop::Model
            };
            self.request_models();
        }
        if self.pop != Pop::Model {
            return;
        }
        let ctx = ui.ctx().clone();
        let pos = resp.rect.left_bottom() + egui::vec2(0.0, 4.0);
        let mut close = false;
        let mut pick: Option<String> = None;
        let mut refresh = false;
        let area = egui::Area::new(egui::Id::unique("model_pop"))
            .fixed_pos(pos)
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(340.0);
                    ui.set_max_height(440.0);
                    egui::ScrollArea::vertical().show(ui, |ui| match &self.models {
                        None => {
                            ui.add_space(6.0);
                            ui.label("Loading models\u{2026}");
                            ui.add_space(6.0);
                        }
                        Some(groups) if groups.is_empty() => {
                            ui.add_space(6.0);
                            ui.label(
                                "No model lists: add an API key, or set one with \
                                 /model <provider/model>.",
                            );
                            ui.add_space(6.0);
                        }
                        Some(groups) => {
                            for g in groups {
                                ui.add_space(4.0);
                                ui.strong(&g.name);
                                if let Some(e) = &g.error {
                                    ui.colored_label(WARN, format!("Model list unavailable: {e}"));
                                }
                                for m in &g.models {
                                    let selected = m.id == self.cfg.model;
                                    let r = ui.selectable_label(
                                        selected,
                                        format!(
                                            "{}  {}",
                                            logic::short_model(&m.id),
                                            logic::tok(m.context_window)
                                        ),
                                    );
                                    if r.clicked() {
                                        pick = Some(m.id.clone());
                                    }
                                }
                                ui.separator();
                            }
                        }
                    });
                    if ui.button("Refresh").clicked() {
                        refresh = true;
                    }
                });
            });
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            close = true;
        }
        let rect = area.response.rect;
        let outside_click = ui.input(|i| {
            i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p))
        });
        if outside_click {
            close = true;
        }
        if refresh {
            self.engine.send(Cmd::FetchModels);
        }
        if let Some(id) = pick {
            self.set_model(id);
        } else if close {
            self.pop = Pop::None;
        }
    }

    fn mode_combo(&mut self, ui: &mut egui::Ui) {
        use oc_core::config::Mode;
        let label = match self.cfg.mode {
            Mode::Ask => "Manual",
            Mode::Auto => "Auto",
            Mode::Plan => "Plan",
        };
        let mut mode = self.cfg.mode;
        let mut changed = false;
        egui::ComboBox::from_id_salt("mode")
            .selected_text(label)
            .show_ui(ui, |ui| {
                changed |= ui
                    .selectable_value(&mut mode, Mode::Ask, "Manual")
                    .changed();
                changed |= ui.selectable_value(&mut mode, Mode::Auto, "Auto").changed();
                changed |= ui.selectable_value(&mut mode, Mode::Plan, "Plan").changed();
            });
        if changed {
            self.update_cfg(|c| c.mode = mode);
        }
    }

    fn effort_combo(&mut self, ui: &mut egui::Ui) {
        use oc_core::config::Effort;
        let label = match self.cfg.effort {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        };
        let mut effort = self.cfg.effort;
        let mut changed = false;
        egui::ComboBox::from_id_salt("effort")
            .selected_text(label)
            .show_ui(ui, |ui| {
                for (e, text) in [
                    (Effort::Low, "low"),
                    (Effort::Medium, "medium"),
                    (Effort::High, "high"),
                    (Effort::Xhigh, "xhigh"),
                    (Effort::Max, "max"),
                ] {
                    changed |= ui.selectable_value(&mut effort, e, text).changed();
                }
            });
        if changed {
            self.update_cfg(|c| c.effort = effort);
        }
    }

    fn context_chip(&mut self, ui: &mut egui::Ui) {
        let window = self.chat_window();
        let Some(used) = self.meter_used() else {
            ui.label(RichText::new(format!("/ {}", logic::tok(window))).weak());
            return;
        };
        let label = format!("{} / {}", logic::tok(used), logic::tok(window));
        let resp = ui
            .selectable_label(self.pop == Pop::Context, label)
            .on_hover_text("Context window \u{2014} click for details");
        if resp.clicked() {
            self.pop = if self.pop == Pop::Context {
                Pop::None
            } else {
                Pop::Context
            };
        }
        if self.pop != Pop::Context {
            return;
        }
        let ctx = ui.ctx().clone();
        let pos = resp.rect.left_bottom() + egui::vec2(0.0, 4.0);
        let mut close = false;
        let mut compact = false;
        let frac = (used as f64 / window.max(1) as f64) as f32;
        let area = egui::Area::new(egui::Id::unique("ctx_pop"))
            .fixed_pos(pos)
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(280.0);
                    ui.label(format!("{used} / {window} tokens ({:.0}%)", frac * 100.0));
                    ui.add(
                        egui::ProgressBar::new(frac.clamp(0.0, 1.0))
                            .desired_width(260.0)
                            .animate(self.busy),
                    );
                    if let Some(s) = &self.meter {
                        ui.separator();
                        ui.small(format!(
                            "system {} \u{b7} tools {} \u{b7} memories {}\nsummary {} \u{b7} messages {} \u{b7} tool outputs {}",
                            logic::tok(s.parts.system),
                            logic::tok(s.parts.tool_defs),
                            logic::tok(s.parts.memories),
                            logic::tok(s.parts.summary),
                            logic::tok(s.parts.messages),
                            logic::tok(s.parts.tool_outputs),
                        ));
                        if s.compacted_now > 0 {
                            ui.small(format!("compacted now: {}", s.compacted_now));
                        }
                        ui.small(if s.real == Some(true) {
                            "counts are the provider's real usage"
                        } else {
                            "estimate until the next reply"
                        });
                    }
                    if ui.button("Compact").clicked() {
                        compact = true;
                    }
                });
            });
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            close = true;
        }
        let rect = area.response.rect;
        let outside_click = ui.input(|i| {
            i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p))
        });
        if outside_click {
            close = true;
        }
        if compact {
            self.compact_now();
        } else if close {
            self.pop = Pop::None;
        }
    }

    // ------------------------------------------------------------ chat

    fn chat_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.msgs.is_empty() {
                        ui.add_space(60.0);
                        ui.vertical_centered(|ui| {
                            ui.heading("What should we build?");
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(
                                    "I can read and edit files in your workspace, run \
                                     commands, and search the web.",
                                )
                                .weak(),
                            );
                        });
                        ui.add_space(60.0);
                    }
                    let msgs = std::mem::take(&mut self.msgs);
                    for m in &msgs {
                        self.render_msg(ui, m);
                    }
                    self.msgs = msgs;
                    if self.pending.is_some() {
                        self.approval_card(ui);
                    }
                });
        });
    }

    fn render_msg(&mut self, ui: &mut egui::Ui, m: &logic::UiMsg) {
        match m.role {
            Role::User => {
                for b in &m.blocks {
                    if let Block::Text(t) = b {
                        egui::Frame::NONE
                            .fill(ui.visuals().faint_bg_color)
                            .corner_radius(8)
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.set_max_width(640.0);
                                ui.add(egui::Label::new(t).wrap());
                            });
                        ui.add_space(6.0);
                    }
                }
            }
            Role::Assistant => {
                for b in &m.blocks {
                    match b {
                        Block::Text(t) => {
                            let cache = self.md_caches.entry(m.id.clone()).or_default();
                            CommonMarkViewer::new().show(ui, cache, t);
                        }
                        Block::Tool {
                            call_id,
                            name,
                            input,
                            state,
                            output,
                        } => self.tool_card(ui, call_id, name, input, state, output),
                    }
                }
            }
        }
        ui.add_space(4.0);
    }

    fn tool_card(
        &mut self,
        ui: &mut egui::Ui,
        call_id: &str,
        name: &str,
        input: &str,
        state: &ToolUi,
        output: &str,
    ) {
        let (mark, summary) = match state {
            ToolUi::Running => ("\u{25cb}", "running\u{2026}".to_string()),
            ToolUi::Done => {
                let first = output.lines().next().unwrap_or("");
                let s = if first.chars().count() > 60 {
                    format!("{}\u{2026}", first.chars().take(60).collect::<String>())
                } else {
                    first.to_string()
                };
                ("\u{2713}", s)
            }
            ToolUi::Denied => ("\u{2717}", "denied".to_string()),
        };
        let header = format!("{mark} {name}  {summary}");
        egui::CollapsingHeader::new(RichText::new(header).monospace())
            .id_salt(call_id)
            .default_open(matches!(state, ToolUi::Running))
            .show(ui, |ui| {
                ui.label(RichText::new(format!("args: {input}")).monospace().small());
                if !output.is_empty() {
                    ui.separator();
                    ui.label(RichText::new(output).monospace().small());
                }
            });
    }

    fn approval_card(&mut self, ui: &mut egui::Ui) {
        let Some(p) = self.pending.take() else {
            return;
        };
        let mut answer = None;
        egui::Frame::NONE
            .fill(WARN.gamma_multiply(0.15))
            .stroke(egui::Stroke::new(1.0, WARN))
            .corner_radius(8)
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.set_max_width(640.0);
                ui.horizontal(|ui| {
                    ui.strong(format!("{} needs your approval", p.tool));
                    ui.weak(&p.id);
                });
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(&p.pretty).monospace()).wrap());
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Button::new("Allow").fill(WARN.gamma_multiply(0.4)))
                        .clicked()
                    {
                        answer = Some(oc_core::policy::Decision::Run);
                    }
                    if ui.button("Deny").clicked() {
                        answer = Some(oc_core::policy::Decision::Denied(
                            "User denied the tool call".into(),
                        ));
                    }
                });
            });
        ui.add_space(6.0);
        match answer {
            Some(d) => {
                let _ = p.reply.send(d);
            }
            None => self.pending = Some(p),
        }
    }

    // ------------------------------------------------------------ composer

    fn composer_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("composer").show(ui, |ui| {
            let mut compact_clicked = false;
            if let Some((pname, kname)) = self.needs_key() {
                self.key_banner(ui, &pname, &kname);
            }
            if let Some(s) = &self.meter {
                if s.window > 0 && s.used * 10 >= s.window * 9 {
                    egui::Frame::NONE
                        .fill(WARN.gamma_multiply(0.15))
                        .inner_margin(6.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Context almost full. Compact now?");
                                if ui.small_button("Compact").clicked() {
                                    compact_clicked = true;
                                }
                            });
                        });
                }
            }
            if compact_clicked {
                self.compact_now();
            }
            if let Some(e) = self.error.clone() {
                self.banner(ui, &e, ERR);
            }
            if let Some(n) = self.note.clone() {
                self.banner(ui, &n, Color32::GRAY);
            }
            if !self.queue.is_empty() {
                ui.add_space(2.0);
                ui.small(format!(
                    "Queued ({}) \u{b7} sends when the reply finishes",
                    self.queue.len()
                ));
            }
            if !self.attachments.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    let files = self.attachments.clone();
                    for f in files {
                        let name = f.rsplit(['/', '\\']).next().unwrap_or(&f).to_string();
                        if ui.small_button(format!("\u{d7} {name}")).clicked() {
                            self.attachments.retain(|x| *x != f);
                        }
                    }
                });
            }

            if let Some(why) = self.folder_problem.clone() {
                self.folder_banner(ui, &why);
            }
            self.slash_menu_ui(ui);
            self.composer_input(ui);

            ui.horizontal(|ui| {
                if ui
                    .button("Attach")
                    .on_hover_text("Add files \u{2014} sent as @path references")
                    .clicked()
                {
                    self.attach_files();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.busy {
                        if ui.button("Stop").clicked() {
                            self.stop();
                        }
                    } else if ui
                        .add_enabled(
                            self.folder_problem.is_none()
                                && (!self.composer.trim().is_empty()
                                    || !self.attachments.is_empty()),
                            egui::Button::new("Send"),
                        )
                        .clicked()
                    {
                        self.submit();
                    }
                });
            });
            ui.add_space(4.0);
        });
    }

    fn banner(&mut self, ui: &mut egui::Ui, text: &str, color: Color32) {
        let mut clear = false;
        egui::Frame::NONE
            .fill(color.gamma_multiply(0.15))
            .inner_margin(6.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(text).wrap());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("\u{d7}").clicked() {
                            clear = true;
                        }
                    });
                });
            });
        if clear {
            if self.error.as_deref() == Some(text) {
                self.error = None;
            }
            if self.note.as_deref() == Some(text) {
                self.note = None;
            }
        }
    }

    /// The chat can be read but not continued until it has a usable folder.
    fn folder_banner(&mut self, ui: &mut egui::Ui, why: &str) {
        let mut pick = false;
        egui::Frame::NONE
            .fill(WARN.gamma_multiply(0.15))
            .inner_margin(8.0)
            .show(ui, |ui| {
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
        egui::Frame::NONE
            .fill(WARN.gamma_multiply(0.15))
            .inner_margin(8.0)
            .show(ui, |ui| {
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
                    if ui.button("Save key").clicked() {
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
                ui.small(
                    "This saves the key for the current model's provider; every provider, key \
                     and permission lives in Settings.",
                );
            });
        if save {
            self.add_key();
        }
        if open {
            self.open_settings(crate::settings::SetTab::Providers);
        }
    }

    /// Enter sends, Shift+Enter newlines; ↑/↓ walk sent history (#50) or
    /// the slash menu; the composer must have been focused last frame.
    fn composer_input(&mut self, ui: &mut egui::Ui) {
        let menu = self.slash_menu();
        let menu_open = !menu.is_empty();
        let single_line = !self.composer.contains('\n');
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
                self.slash_idx = (self.slash_idx + 1) % n;
            }
            if nav.1 {
                self.slash_idx = (self.slash_idx + n - 1) % n;
            }
            if escape {
                self.composer.clear();
                self.slash_idx = 0;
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

        let resp = egui::TextEdit::multiline(&mut self.composer)
            .hint_text("Describe a task or ask a question")
            .desired_rows(2)
            .desired_width(f32::INFINITY)
            .show(ui);
        self.composer_focused = resp.response.has_focus();
        if resp.response.changed() {
            // Programmatic sets (recall/slash insert) must not reset the
            // cursor; only a real keystroke does (TS onChange).
            if self.last_programmatic.as_deref() != Some(self.composer.as_str()) {
                self.slash_idx = 0;
                self.recall = logic::Recall::default();
            }
        }
        self.last_programmatic = None;
    }

    fn slash_menu_ui(&mut self, ui: &mut egui::Ui) {
        let menu = self.slash_menu();
        if menu.is_empty() {
            return;
        }
        let cmds = oc_core::commands::slash_commands(&self.cfg);
        let idx = self.slash_idx % menu.len();
        let mut pick = false;
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    for (row, &ci) in menu.iter().enumerate() {
                        let c = &cmds[ci];
                        let text = format!(
                            "/{}{}  \u{2014} {}",
                            c.name,
                            c.args.as_ref().map(|a| format!(" {a}")).unwrap_or_default(),
                            c.desc
                        );
                        if ui.selectable_label(row == idx, text).clicked() {
                            self.slash_idx = row;
                            pick = true;
                        }
                    }
                });
        });
        if pick {
            self.slash_pick(false);
        }
    }
}
