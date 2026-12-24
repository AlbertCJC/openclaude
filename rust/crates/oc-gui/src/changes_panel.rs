//! What the chat has changed: the `+12 -1` chip in the title row, and the
//! panel it opens.

use crate::app::App;
use crate::diff_view::diff_view;
use crate::theme::{self, pal, Icon};
use eframe::egui::{self, pos2, vec2, FontId, RichText};

/// Below this window width the panel covers the chat rather than squeezing it.
pub const NARROW: f32 = 1000.0;

pub fn narrow(ctx: &egui::Context) -> bool {
    ctx.content_rect().width() < NARROW
}

/// `+12` and `-1` in their colours, painted left to right from `left`.
fn paint_counts(ui: &egui::Ui, left: egui::Pos2, (added, removed): (u32, u32)) -> f32 {
    let p = pal(ui);
    let mut x = left.x;
    for (text, color) in [(format!("+{added}"), p.ok), (format!("-{removed}"), p.err)] {
        let at = pos2(x, left.y);
        let font = FontId::monospace(12.0);
        let drawn = ui
            .painter()
            .text(at, egui::Align2::LEFT_CENTER, text, font, color);
        x = drawn.right() + 6.0;
    }
    x - left.x - 6.0
}

fn counts_width(ui: &egui::Ui, (added, removed): (u32, u32)) -> f32 {
    let font = FontId::monospace(12.0);
    let digit = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
    (format!("+{added}-{removed}").len() as f32) * digit + 6.0
}

/// The title row's chip; only when something changed.
pub fn chip(ui: &mut egui::Ui, totals: (u32, u32)) -> egui::Response {
    let size = vec2(counts_width(ui, totals) + 18.0, 28.0);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
    let said = format!("Changes: {} added, {} removed", totals.0, totals.1);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &said));
    let p = pal(ui);
    let fill = if r.hovered() || r.has_focus() {
        p.border
    } else {
        p.panel
    };
    ui.painter().rect_filled(rect, 8, fill);
    paint_counts(ui, pos2(rect.left() + 9.0, rect.center().y), totals);
    r.on_hover_text("Changed files (Ctrl+Shift+D)")
}

/// One file of the list; true when clicked.
fn file_row(ui: &mut egui::Ui, path: &str, counts: (u32, u32), selected: bool) -> bool {
    let size = vec2(ui.available_width(), 28.0);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, path));
    let p = pal(ui);
    if selected || r.hovered() || r.has_focus() {
        ui.painter().rect_filled(rect, 7, p.border);
    }
    let right = rect.right() - counts_width(ui, counts) - 8.0;
    paint_counts(ui, pos2(right, rect.center().y), counts);
    let left = pos2(rect.left() + 8.0, rect.center().y);
    let font = FontId::proportional(13.0);
    theme::paint_text(ui, left, right - left.x - 8.0, path, font, p.text);
    r.on_hover_text(path).clicked()
}

impl App {
    /// Beside the chat in a wide window, over it in a narrow one. True when it
    /// covers the chat, which then isn't drawn.
    pub fn changes_panel(&mut self, ui: &mut egui::Ui) -> bool {
        if !self.cur().review.panel_open {
            return false;
        }
        let p = pal(ui);
        let frame = egui::Frame::NONE.fill(p.bg).inner_margin(10);
        if narrow(ui.ctx()) {
            egui::CentralPanel::default()
                .frame(frame)
                .show(ui, |ui| self.changes_body(ui));
            return true;
        }
        let width = ui.available_width();
        egui::Panel::right("changes")
            .frame(frame)
            .resizable(true)
            .default_size((width * 0.45).min(460.0))
            .size_range(300.0..=(width - 360.0).max(300.0))
            .show(ui, |ui| self.changes_body(ui));
        false
    }

    fn changes_body(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Changes").font(theme::bold(14.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::icon_button(ui, Icon::Close, "Close (Ctrl+Shift+D)").clicked() {
                    self.cur_mut().review.panel_open = false;
                }
            });
        });
        egui::Panel::bottom("changes_footer")
            .frame(egui::Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.add_space(6.0);
                let note = "Changes made by shell commands aren't listed.";
                ui.add(egui::Label::new(RichText::new(note).small().weak()).wrap());
            });
        let mut gone = None;
        let files = self.cur().review.files();
        if files.is_empty() {
            ui.weak("No files changed in this chat.");
            return;
        }
        let selected = self.cur().review.selected.min(files.len() - 1);
        let mut pick = selected;
        egui::ScrollArea::vertical()
            .id_salt("changed_files")
            .max_height((ui.available_height() * 0.3).max(60.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (i, f) in files.iter().enumerate() {
                    if file_row(ui, &f.path, (f.added, f.removed), i == selected) {
                        pick = i;
                    }
                }
            });
        ui.separator();
        let file = &files[selected];
        let full = std::path::Path::new(&self.cur().workspace).join(&file.path);
        ui.horizontal(|ui| {
            // Shown in its folder, never opened: it may be a script.
            if ui
                .button("Open file")
                .on_hover_text("Opens the folder that holds it")
                .clicked()
            {
                match full.parent().filter(|d| d.is_dir()) {
                    Some(dir) => crate::shell::open_folder(dir),
                    None => gone = Some(format!("{} is gone.", file.path)),
                }
            }
            if ui.button("Copy path").clicked() {
                ui.ctx().copy_text(full.to_string_lossy().into_owned());
            }
        });
        ui.add_space(4.0);
        let height = ui.available_height() - 16.0;
        diff_view(ui, file, height.max(60.0), &file.path);
        let s = self.cur_mut();
        s.review.selected = pick;
        if gone.is_some() {
            s.note = gone;
        }
    }
}
