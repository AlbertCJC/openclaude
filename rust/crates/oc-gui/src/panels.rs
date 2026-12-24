//! Sidebar panels: scheduled prompts (#15) and long-term memory. Both are
//! plain `oc-core` calls — no turn loop involved.

use crate::app::{App, Bg, View};
use crate::theme;
use eframe::egui::{self, Align, Layout, RichText};
use oc_core::memory::{self, Memory};
use oc_core::schedule::{self, Schedule};

#[derive(Default)]
pub struct SchedUi {
    pub cron: String,
    pub prompt: String,
    pub err: Option<String>,
    pub list: Vec<Schedule>,
}

#[derive(Default)]
pub struct MemUi {
    pub query: String,
    /// `None` = nothing listed yet (the empty state shows the hint text).
    pub results: Option<Vec<Memory>>,
    pub err: Option<String>,
    pub busy: bool,
}

impl App {
    pub fn open_schedules(&mut self) {
        self.view = View::Schedules;
        self.sched.err = None;
        self.sched.list = schedule::list_schedules();
    }

    pub fn open_memory(&mut self) {
        self.view = View::Memory;
        self.mem.err = None;
        match memory::list_memories(&self.cur().workspace, 50) {
            Ok(list) => self.mem.results = Some(list),
            Err(e) => {
                self.mem.err = Some(format!("Memory error: {e}"));
                self.mem.results = Some(Vec::new());
            }
        }
    }

    // ------------------------------------------------------------ schedules

    pub fn schedules_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            self.sidebar_button(ui);
            egui::ScrollArea::vertical()
                .id_salt("schedules_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    theme::column(ui, theme::COLUMN, |ui| self.schedules_page(ui));
                });
        });
    }

    fn schedules_page(&mut self, ui: &mut egui::Ui) {
        ui.add_space(24.0);
        {
            ui.heading("Schedules");
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Prompts that run on a 5-field cron in local time. Runs missed while the \
                     app was closed show up as a count.",
                )
                .weak(),
            );
            if let Some(e) = self.sched.err.clone() {
                self.panel_banner(ui, &e);
            }
            ui.add_space(6.0);

            let mut add = false;
            ui.horizontal(|ui| {
                ui.label("Cron");
                ui.add(
                    egui::TextEdit::singleline(&mut self.sched.cron)
                        .desired_width(160.0)
                        .hint_text("30 9 * * 1-5"),
                );
                ui.label("Prompt");
                ui.add(
                    egui::TextEdit::singleline(&mut self.sched.prompt)
                        .desired_width(ui.available_width() - 70.0)
                        .hint_text("Summarise yesterday's CI failures"),
                );
                if ui.button("Add").clicked() {
                    add = true;
                }
            });
            if add {
                self.add_schedule();
            }

            ui.add_space(8.0);
            if self.sched.list.is_empty() {
                ui.label(RichText::new("No schedules yet.").weak());
            }
            for s in self.sched.list.clone() {
                self.schedule_row(ui, &s);
            }
        }
    }

    fn add_schedule(&mut self) {
        let cron = self.sched.cron.trim().to_string();
        let prompt = self.sched.prompt.trim().to_string();
        if prompt.is_empty() {
            self.sched.err = Some("Enter a prompt to run.".into());
            return;
        }
        // Validate here so the form can show the error inline; `add_schedule`
        // runs the same parser before anything is written.
        if let Err(e) = crate::forms::validate_cron(&cron) {
            self.sched.err = Some(e);
            return;
        }
        match schedule::add_schedule(&cron, &prompt, &self.cur().workspace) {
            Ok(_) => {
                schedule::ensure_scheduler();
                self.sched.cron.clear();
                self.sched.prompt.clear();
                self.sched.err = None;
                self.sched.list = schedule::list_schedules();
            }
            Err(e) => self.sched.err = Some(e),
        }
    }

    fn schedule_row(&mut self, ui: &mut egui::Ui, s: &Schedule) {
        let id = s.id.clone();
        let mut toggle: Option<bool> = None;
        let mut remove = false;
        egui::Frame::NONE
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(10)
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let mut on = s.enabled;
                    if ui.checkbox(&mut on, "").changed() {
                        toggle = Some(on);
                    }
                    ui.monospace(&s.cron);
                    ui.label(&s.prompt);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Delete").clicked() {
                            remove = true;
                        }
                        let missed = s.missed.as_ref().map(|m| m.len()).unwrap_or(0);
                        if missed > 0 {
                            ui.weak(format!("{missed} missed"));
                        }
                    });
                });
                ui.label(
                    RichText::new(match s.last_run {
                        Some(ms) => format!("last run {}", crate::logic::rel_time(Some(ms))),
                        None => "never run".to_string(),
                    })
                    .weak(),
                );
                let folder = s.workspace.as_deref().unwrap_or("the current folder");
                ui.label(RichText::new(format!("runs in {folder}")).weak());
            });
        if let Some(on) = toggle {
            match schedule::set_schedule_enabled(&id, on) {
                Ok(()) => self.sched.list = schedule::list_schedules(),
                Err(e) => self.sched.err = Some(e),
            }
        }
        if remove {
            match schedule::delete_schedule(&id) {
                Ok(()) => self.sched.list = schedule::list_schedules(),
                Err(e) => self.sched.err = Some(e),
            }
        }
    }

    // -------------------------------------------------------------- memory

    pub fn memory_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            self.sidebar_button(ui);
            egui::ScrollArea::vertical()
                .id_salt("memory_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    theme::column(ui, theme::COLUMN, |ui| self.memory_page(ui));
                });
        });
    }

    fn memory_page(&mut self, ui: &mut egui::Ui) {
        ui.add_space(24.0);
        {
            ui.heading("Memory");
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Durable facts saved from compacted chats, or when you ask me to remember \
                     something.",
                )
                .weak(),
            );
            if let Some(e) = self.mem.err.clone() {
                self.panel_banner(ui, &e);
            }
            ui.add_space(6.0);

            let mut search = false;
            let mut all = false;
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.mem.query)
                        .hint_text("Search memories")
                        .desired_width(420.0),
                );
                if ui
                    .add_enabled(!self.mem.busy, egui::Button::new("Search"))
                    .clicked()
                {
                    search = true;
                }
                if ui.small_button("Show all").clicked() {
                    all = true;
                }
            });
            if search {
                self.memory_search();
            }
            if all {
                self.mem.query.clear();
                self.open_memory();
            }

            ui.add_space(8.0);
            if self.mem.busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("Searching\u{2026}");
                });
                return;
            }
            let Some(rows) = self.mem.results.clone() else {
                ui.label(
                    RichText::new(
                        "No memories yet. They are saved from compacted chats, or when you ask \
                         me to remember something.",
                    )
                    .weak(),
                );
                return;
            };
            if rows.is_empty() {
                ui.label(RichText::new("No matching memories.").weak());
                return;
            }
            for m in rows {
                self.memory_row(ui, &m);
            }
        }
    }

    fn memory_search(&mut self) {
        let q = self.mem.query.trim().to_string();
        if q.is_empty() {
            self.open_memory();
            return;
        }
        self.mem.busy = true;
        self.mem.err = None;
        let ws = self.cur().workspace.clone();
        let cfg = self.cfg.clone();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let embed = memory::embedder(&cfg);
            let r = memory::search_memory(&q, &ws, embed.as_deref(), Some(20))
                .map_err(|e| format!("Memory error: {e}"));
            let _ = tx.send(Bg::Memory(r));
        });
    }

    fn memory_row(&mut self, ui: &mut egui::Ui, m: &Memory) {
        let id = m.id;
        let mut forget = false;
        egui::Frame::NONE
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(10)
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.monospace(format!("#{id} [{}]", m.kind));
                    ui.add(egui::Label::new(&m.text).wrap());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Forget").clicked() {
                            forget = true;
                        }
                    });
                });
            });
        if forget {
            match memory::forget_memory(id) {
                Ok(true) => self.open_memory(),
                Ok(false) => self.mem.err = Some(format!("No memory #{id}.")),
                Err(e) => self.mem.err = Some(format!("Forget failed: {e}")),
            }
        }
    }

    fn panel_banner(&mut self, ui: &mut egui::Ui, text: &str) {
        let clear = theme::banner(ui, text, theme::pal(ui).err);
        if clear {
            if self.sched.err.as_deref() == Some(text) {
                self.sched.err = None;
            }
            if self.mem.err.as_deref() == Some(text) {
                self.mem.err = None;
            }
        }
    }
}
