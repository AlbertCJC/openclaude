//! A file change as lines: numbered, marked and tinted, and only the rows on
//! screen are laid out.

use crate::theme::{self, pal};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect};
use oc_core::diff::{DiffBody, DiffLine, FileChange, LineKind};

#[derive(Debug, PartialEq)]
enum Row<'a> {
    /// Lines left out between two hunks.
    Gap,
    Line(&'a DiffLine),
}

fn rows(hunks: &[Vec<DiffLine>]) -> Vec<Row<'_>> {
    let mut out = Vec::new();
    for (i, hunk) in hunks.iter().enumerate() {
        if i > 0 {
            out.push(Row::Gap);
        }
        out.extend(hunk.iter().map(Row::Line));
    }
    out
}

/// Whether removed and added lines differ in their CRs and nothing else, which
/// would look like a diff of nothing.
fn only_line_endings(hunks: &[Vec<DiffLine>]) -> bool {
    let side = |kind| {
        hunks
            .iter()
            .flatten()
            .filter(move |l| l.kind == kind)
            .map(|l| l.text.trim_end_matches('\r'))
    };
    side(LineKind::Added).next().is_some() && side(LineKind::Added).eq(side(LineKind::Removed))
}

/// What stands in place of lines.
fn sentence(body: &DiffBody) -> Option<&'static str> {
    match body {
        DiffBody::Binary => Some("This is a binary file, so there are no lines to compare."),
        DiffBody::TooLarge => Some("This file is too large to show its changes."),
        DiffBody::Hunks(h) if h.is_empty() => Some("No lines changed."),
        DiffBody::Hunks(_) => None,
    }
}

/// A line longer than any window is cut before it is laid out.
const LINE_CHARS: usize = 600;

/// `height` caps the box; `salt` keeps two boxes' scroll positions apart.
pub fn diff_view(ui: &mut egui::Ui, change: &FileChange, height: f32, salt: &str) {
    if let Some(text) = sentence(&change.body) {
        ui.weak(text);
        return;
    }
    let DiffBody::Hunks(hunks) = &change.body else {
        return;
    };
    if only_line_endings(hunks) {
        ui.weak("Only the line endings changed.");
    }
    let rows = rows(hunks);
    let last = hunks.iter().flatten();
    let widest = last.filter_map(|l| l.old_no.max(l.new_no)).max();
    let digits = widest.unwrap_or(1).to_string().len() as f32;
    egui::Frame::NONE
        .fill(pal(ui).panel)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(0, 6))
        .show(ui, |ui| {
            let font = FontId::monospace(12.5);
            let (row, digit) = ui.fonts_mut(|f| (f.row_height(&font), f.glyph_width(&font, '0')));
            let row = row + 2.0;
            let number = digits * digit + 8.0;
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt(("diff", salt))
                .max_height(height)
                .auto_shrink([false, true])
                .show_rows(ui, row, rows.len(), |ui, shown| {
                    for r in &rows[shown] {
                        let size = vec2(ui.available_width(), row);
                        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                        paint_row(ui, rect, r, number, &font);
                    }
                });
        });
}

fn paint_row(ui: &egui::Ui, rect: Rect, row: &Row, number: f32, font: &FontId) {
    let p = pal(ui);
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let y = rect.center().y;
    let write = |x: f32, align: Align2, text: &str, color: Color32| {
        painter.text(pos2(x, y), align, text, font.clone(), color)
    };
    let Row::Line(line) = row else {
        write(rect.left() + 10.0, Align2::LEFT_CENTER, "\u{22ef}", p.muted);
        return;
    };
    let (mark, tint) = match line.kind {
        LineKind::Same => ("", None),
        LineKind::Added => ("+", Some(p.ok)),
        LineKind::Removed => ("-", Some(p.err)),
    };
    if let Some(tint) = tint {
        painter.rect_filled(rect, 0, tint.gamma_multiply(0.16));
    }
    let mut x = rect.left() + 4.0;
    for no in [line.old_no, line.new_no] {
        x += number;
        let no = no.map_or_else(String::new, |n| n.to_string());
        write(x, Align2::RIGHT_CENTER, &no, p.muted);
    }
    x += 10.0;
    write(x, Align2::LEFT_CENTER, mark, tint.unwrap_or(p.muted));
    x += 16.0;
    let (text, cr) = match line.text.strip_suffix('\r') {
        Some(bare) => (bare, true),
        None => (line.text.as_str(), false),
    };
    let mut end = rect.right() - 8.0;
    if cr {
        let tag = write(end, Align2::RIGHT_CENTER, "CRLF", p.warn);
        end = tag.left() - 8.0;
    }
    let cut = text
        .char_indices()
        .nth(LINE_CHARS)
        .map_or(text.len(), |c| c.0);
    let text = text[..cut].replace('\t', "    ");
    theme::paint_text(ui, pos2(x, y), end - x, &text, font.clone(), p.text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_core::diff::diff_text;

    fn hunks(c: &FileChange) -> &[Vec<DiffLine>] {
        match &c.body {
            DiffBody::Hunks(h) => h,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn hunks_are_separated() {
        let old: String = (0..40).map(|i| format!("{i}\n")).collect();
        let new = old.replace("2\n", "two\n").replace("35\n", "x\n");
        let c = diff_text("a", old.as_bytes(), new.as_bytes());
        let rows = rows(hunks(&c));
        assert_eq!(
            rows.iter().filter(|r| **r == Row::Gap).count(),
            hunks(&c).len() - 1
        );
        assert_ne!(rows.first(), Some(&Row::Gap));
    }

    #[test]
    fn line_ending_changes_are_named() {
        let c = diff_text("a", b"1\n2\n", b"1\r\n2\r\n");
        assert!(only_line_endings(hunks(&c)));
        let c = diff_text("a", b"1\n2\n", b"1\r\n3\r\n");
        assert!(!only_line_endings(hunks(&c)));
        assert!(!only_line_endings(hunks(&diff_text(
            "a", b"1\n", b"1\n2\n"
        ))));
    }

    #[test]
    fn a_long_diff_draws_only_what_is_on_screen() {
        let new: String = (0..5000).map(|i| format!("line {i}\n")).collect();
        let change = diff_text("a", b"", new.as_bytes());
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut shapes = 0;
        for _ in 0..2 {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                diff_view(ui, &change, 200.0, "t");
            });
            shapes = out.shapes.len();
            out.textures_delta.clear(); // no painter to hand them to
        }
        assert!(shapes > 10 && shapes < 200, "{shapes} shapes");
    }
}
