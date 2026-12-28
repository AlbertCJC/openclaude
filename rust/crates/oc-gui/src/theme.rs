//! The look: colours shared with the web version (`app/globals.css`), fonts,
//! spacing, and the few hand-drawn widgets every screen uses.

use eframe::egui::{
    self, epaint::Shadow, pos2, vec2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily,
    FontId, Painter, Rect, Response, RichText, Role, Sense, Stroke, StrokeKind, TextStyle, Theme,
    ThemePreference, Ui, WidgetInfo,
};
use std::sync::Arc;

pub struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub raise: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub err: Color32,
}

const fn rgb(n: u32) -> Color32 {
    Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)
}

pub const LIGHT: Palette = Palette {
    bg: rgb(0xfaf9f5),
    panel: rgb(0xf0eee6),
    raise: rgb(0xffffff),
    text: rgb(0x1f1e1d),
    muted: rgb(0x73726c),
    border: rgb(0xe5e3da),
    border_strong: rgb(0xd3d1c7),
    accent: rgb(0xc96442),
    ok: rgb(0x3b6d11),
    warn: rgb(0xb27a14),
    err: rgb(0xc0392b),
};

pub const DARK: Palette = Palette {
    bg: rgb(0x262624),
    panel: rgb(0x1f1e1d),
    raise: rgb(0x30302e),
    text: rgb(0xf5f4ef),
    muted: rgb(0xa3a29c),
    border: rgb(0x3a3936),
    border_strong: rgb(0x4a4945),
    accent: rgb(0xc96442),
    ok: rgb(0x97c459),
    warn: rgb(0xef9f27),
    err: rgb(0xf09595),
};

pub fn pal(ui: &Ui) -> &'static Palette {
    if ui.visuals().dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

/// Width of the conversation and of settings pages.
pub const COLUMN: f32 = 740.0;

pub fn serif(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("serif".into()))
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

/// `system`, `light` or `dark`; anything else follows the system.
pub fn set_choice(ctx: &egui::Context, choice: Option<&str>) {
    ctx.set_theme(match choice {
        Some("light") => ThemePreference::Light,
        Some("dark") => ThemePreference::Dark,
        _ => ThemePreference::System,
    });
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    for (theme, p) in [(Theme::Light, &LIGHT), (Theme::Dark, &DARK)] {
        ctx.style_mut_of(theme, |s| style(s, p));
    }
}

/// The system's own fonts, as the web version uses them; egui's built-in ones
/// where a file is missing, and behind them for symbols.
fn fonts() -> FontDefinitions {
    let win = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let mut defs = FontDefinitions::default();
    let mut add = |name: &str, family: FontFamily, base: FontFamily, files: [&str; 2]| {
        let mut list = defs.families[&base].clone();
        let paths = [format!("{win}\\Fonts\\{}", files[0]), files[1].to_string()];
        if let Some(bytes) = paths.iter().find_map(|p| std::fs::read(p).ok()) {
            defs.font_data
                .insert(name.into(), Arc::new(FontData::from_owned(bytes)));
            list.insert(0, name.into());
        }
        defs.families.insert(family, list);
    };
    let linux = "/usr/share/fonts/truetype/liberation/Liberation";
    let (sans, mono) = (FontFamily::Proportional, FontFamily::Monospace);
    add(
        "ui",
        sans.clone(),
        sans.clone(),
        ["segoeui.ttf", &format!("{linux}Sans-Regular.ttf")],
    );
    add(
        "bold",
        FontFamily::Name("bold".into()),
        sans.clone(),
        ["seguisb.ttf", &format!("{linux}Sans-Bold.ttf")],
    );
    add(
        "serif",
        FontFamily::Name("serif".into()),
        sans,
        ["georgia.ttf", &format!("{linux}Serif-Regular.ttf")],
    );
    add(
        "mono",
        mono.clone(),
        mono,
        ["consola.ttf", &format!("{linux}Mono-Regular.ttf")],
    );
    defs
}

fn style(s: &mut egui::Style, p: &Palette) {
    s.text_styles = [
        (TextStyle::Heading, serif(23.0)),
        (TextStyle::Body, FontId::proportional(14.0)),
        (TextStyle::Button, FontId::proportional(14.0)),
        (TextStyle::Small, FontId::proportional(12.0)),
        (TextStyle::Monospace, FontId::monospace(13.0)),
    ]
    .into();

    let sp = &mut s.spacing;
    sp.item_spacing = vec2(8.0, 6.0);
    sp.button_padding = vec2(10.0, 5.0);
    sp.interact_size.y = 28.0;
    sp.menu_margin = egui::Margin::same(6);
    sp.scroll = egui::style::ScrollStyle::floating();

    let round = CornerRadius::same(8);
    let v = &mut s.visuals;
    v.panel_fill = p.bg;
    v.window_fill = p.raise;
    v.window_stroke = Stroke::new(1.0, p.border_strong);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(12);
    let shadow = Shadow {
        offset: [0, 6],
        blur: 20,
        spread: 0,
        color: Color32::from_black_alpha(if v.dark_mode { 90 } else { 28 }),
    };
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    v.extreme_bg_color = p.raise;
    v.faint_bg_color = p.panel;
    v.code.bg_color = p.panel;
    v.weak_text_color = Some(p.muted);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.err;
    v.selection.bg_fill = p.accent.gamma_multiply(0.28);
    v.selection.stroke = Stroke::new(1.0, p.text);

    let w = &mut v.widgets;
    for (state, fill, edge) in [
        (&mut w.noninteractive, p.bg, p.border),
        (&mut w.inactive, p.raise, p.border_strong),
        (&mut w.hovered, p.border, p.muted),
        (&mut w.active, p.border_strong, p.border_strong),
        (&mut w.open, p.border, p.border_strong),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0, edge);
        state.fg_stroke = Stroke::new(1.2, p.text);
        state.corner_radius = round;
        state.expansion = 0.0;
    }
}

// ---------------------------------------------------------------- widgets

#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Plus,
    Clock,
    Memory,
    Gear,
    Folder,
    Dots,
    Chevron,
    Up,
    Stop,
    Close,
    Check,
    Sidebar,
    Copy,
}

/// Like `egui::Spinner`, which asks for the next frame at once. This one turns
/// with the frames a running chat asks for (`app::FRAME`).
pub fn paint_spinner(ui: &egui::Ui, center: egui::Pos2, size: f32) {
    let turn = ui.input(|i| i.time).fract() as f32;
    let arc = (0..=12)
        .map(|i| {
            let a = std::f32::consts::TAU * (turn + 0.7 * i as f32 / 12.0);
            center + (size * 0.5 - 2.0) * egui::vec2(a.cos(), a.sin())
        })
        .collect();
    ui.painter()
        .line(arc, egui::Stroke::new(2.0, pal(ui).accent));
}

/// Drawn, not a font glyph, so they look the same everywhere.
pub fn paint_icon(painter: &Painter, center: egui::Pos2, icon: Icon, color: Color32) {
    let s = Stroke::new(1.5, color);
    let at = |x: f32, y: f32| pos2(center.x + x, center.y + y);
    let line = |pts: &[(f32, f32)]| {
        painter.line(pts.iter().map(|(x, y)| at(*x, *y)).collect(), s);
    };
    let frame = |x: f32, y: f32, w: f32, h: f32, r: u8| {
        painter.rect_stroke(
            Rect::from_min_size(at(x, y), vec2(w, h)),
            CornerRadius::same(r),
            s,
            StrokeKind::Middle,
        );
    };
    match icon {
        Icon::Plus => {
            line(&[(-5.5, 0.0), (5.5, 0.0)]);
            line(&[(0.0, -5.5), (0.0, 5.5)]);
        }
        Icon::Clock => {
            painter.circle_stroke(center, 6.2, s);
            line(&[(0.0, -3.5), (0.0, 0.0), (2.6, 1.6)]);
        }
        Icon::Memory => {
            frame(-5.0, -6.0, 10.0, 12.0, 2);
            line(&[(-2.2, -2.2), (2.2, -2.2)]);
            line(&[(-2.2, 1.0), (2.2, 1.0)]);
        }
        Icon::Gear => {
            for (y, x) in [(-4.0, 2.0), (0.0, -2.5), (4.0, 1.0)] {
                line(&[(-6.0, y), (6.0, y)]);
                painter.circle_filled(at(x, y), 2.1, color);
            }
        }
        Icon::Folder => {
            let mut pts = vec![
                (-6.0, -4.5),
                (-1.5, -4.5),
                (0.0, -2.6),
                (6.0, -2.6),
                (6.0, 5.0),
                (-6.0, 5.0),
            ];
            pts.push(pts[0]);
            line(&pts);
        }
        Icon::Dots => {
            for x in [-4.5, 0.0, 4.5] {
                painter.circle_filled(at(x, 0.0), 1.4, color);
            }
        }
        Icon::Chevron => line(&[(-3.0, -1.5), (0.0, 1.5), (3.0, -1.5)]),
        Icon::Up => {
            line(&[(0.0, 5.5), (0.0, -5.0)]);
            line(&[(-4.5, -0.8), (0.0, -5.3), (4.5, -0.8)]);
        }
        Icon::Stop => {
            painter.rect_filled(Rect::from_center_size(center, vec2(9.0, 9.0)), 2, color);
        }
        Icon::Close => {
            line(&[(-3.8, -3.8), (3.8, 3.8)]);
            line(&[(-3.8, 3.8), (3.8, -3.8)]);
        }
        Icon::Check => line(&[(-4.5, 0.2), (-1.3, 3.4), (4.5, -3.2)]),
        Icon::Sidebar => {
            frame(-6.5, -5.5, 13.0, 11.0, 2);
            line(&[(-2.0, -5.5), (-2.0, 5.5)]);
        }
        Icon::Copy => {
            frame(-3.0, -3.0, 8.5, 8.5, 2);
            line(&[
                (-3.2, 2.5),
                (-5.5, 2.5),
                (-5.5, -5.5),
                (2.5, -5.5),
                (2.5, -3.2),
            ]);
        }
    }
}

/// A frameless icon; `tip` is also what screen readers hear.
pub fn icon_button(ui: &mut Ui, icon: Icon, tip: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), tip));
    let p = pal(ui);
    let lit = r.hovered() || r.has_focus();
    if lit {
        ui.painter().rect_filled(rect, 8, p.border);
    }
    let color = if lit { p.text } else { p.muted };
    paint_icon(ui.painter(), rect.center(), icon, color);
    r.on_hover_text(tip)
}

/// The round-cornered send/stop button.
pub fn send_button(ui: &mut Ui, icon: Icon, tip: &str, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, r) = ui.allocate_exact_size(vec2(32.0, 32.0), sense);
    r.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, tip));
    let p = pal(ui);
    let fill = match (enabled, r.hovered()) {
        (false, _) => p.accent.gamma_multiply(0.4),
        (true, true) => p.accent.gamma_multiply(0.88),
        (true, false) => p.accent,
    };
    ui.painter().rect_filled(rect, 9, fill);
    paint_icon(ui.painter(), rect.center(), icon, Color32::WHITE);
    r.on_hover_text(tip)
}

/// A heading inside a page, set apart from what is above it.
pub fn section(ui: &mut Ui, text: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(text).font(bold(14.0)));
    ui.add_space(2.0);
}

pub fn primary_button(ui: &mut Ui, text: &str) -> Response {
    let fill = pal(ui).accent;
    ui.add(
        egui::Button::new(RichText::new(text).color(Color32::WHITE))
            .fill(fill)
            .stroke(Stroke::new(1.0, fill)),
    )
}

/// One line of text cut to `width` with an ellipsis, painted left-centered.
pub fn paint_text(ui: &Ui, left: egui::Pos2, width: f32, text: &str, font: FontId, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let y = left.y - galley.size().y / 2.0;
    ui.painter().galley(pos2(left.x, y), galley, color);
}

/// A full-width sidebar or settings entry.
pub fn nav_row(ui: &mut Ui, icon: Option<Icon>, text: &str, selected: bool) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, text));
    let p = pal(ui);
    if selected || r.hovered() || r.has_focus() {
        let fill = if selected {
            p.border
        } else {
            p.border.gamma_multiply(0.6)
        };
        ui.painter().rect_filled(rect, 8, fill);
    }
    let mut x = rect.left() + 10.0;
    if let Some(icon) = icon {
        paint_icon(ui.painter(), pos2(x + 7.0, rect.center().y), icon, p.text);
        x += 24.0;
    }
    paint_text(
        ui,
        pos2(x, rect.center().y),
        rect.right() - x - 8.0,
        text,
        FontId::proportional(14.0),
        p.text,
    );
    r
}

/// A small text button with a chevron that opens a menu.
pub fn chip(ui: &mut Ui, icon: Option<Icon>, text: &str, menu: bool) -> Response {
    chip_in(ui, icon, text, menu, None)
}

/// A menu chip in the error colour, for a state the user should not forget.
pub fn danger_chip(ui: &mut Ui, text: &str) -> Response {
    let color = pal(ui).err;
    chip_in(ui, None, text, true, Some(color))
}

fn chip_in(
    ui: &mut Ui,
    icon: Option<Icon>,
    text: &str,
    menu: bool,
    fixed: Option<Color32>,
) -> Response {
    let p = pal(ui);
    let font = FontId::proportional(13.0);
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, p.muted);
    job.wrap = egui::text::TextWrapping::truncate_at_width(190.0);
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let before = if icon.is_some() { 20.0 } else { 0.0 };
    let after = if menu { 14.0 } else { 0.0 };
    let size = vec2(galley.size().x + before + after + 16.0, 28.0);
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), text));
    let lit = r.hovered() || r.has_focus();
    if lit {
        ui.painter()
            .rect_filled(rect, 8, p.border.gamma_multiply(0.7));
    }
    let color = fixed.unwrap_or(if lit { p.text } else { p.muted });
    let mut x = rect.left() + 8.0;
    if let Some(icon) = icon {
        paint_icon(ui.painter(), pos2(x + 6.0, rect.center().y), icon, color);
        x += before;
    }
    let y = rect.center().y - galley.size().y / 2.0;
    let end = x + galley.size().x;
    ui.painter()
        .galley_with_override_text_color(pos2(x, y), galley, color);
    if menu {
        let at = pos2(end + 10.0, rect.center().y);
        paint_icon(ui.painter(), at, Icon::Chevron, color);
    }
    r
}

/// A menu entry: title, optional line of explanation, a check when current.
pub fn menu_item(ui: &mut Ui, title: &str, note: &str, current: bool) -> bool {
    let two = !note.is_empty();
    let size = vec2(ui.available_width(), if two { 46.0 } else { 30.0 });
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Button, true, current, title));
    let p = pal(ui);
    if r.hovered() || r.has_focus() {
        ui.painter()
            .rect_filled(rect, 7, p.border.gamma_multiply(0.7));
    }
    let x = rect.left() + 10.0;
    let w = rect.width() - 44.0;
    let y = if two {
        rect.top() + 15.0
    } else {
        rect.center().y
    };
    paint_text(ui, pos2(x, y), w, title, FontId::proportional(14.0), p.text);
    if two {
        let font = FontId::proportional(12.0);
        paint_text(ui, pos2(x, rect.top() + 33.0), w, note, font, p.muted);
    }
    if current {
        let at = pos2(rect.right() - 16.0, rect.center().y);
        paint_icon(ui.painter(), at, Icon::Check, p.accent);
    }
    r.clicked()
}

/// A slash command: name, then what it does.
pub fn slash_row(ui: &mut Ui, name: &str, desc: &str, selected: bool) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, name));
    let p = pal(ui);
    if selected || r.hovered() {
        ui.painter().rect_filled(rect, 7, p.border);
    }
    if selected {
        r.scroll_to_me(None);
    }
    let y = rect.center().y;
    let x = rect.left() + 10.0;
    paint_text(ui, pos2(x, y), 190.0, name, bold(13.0), p.text);
    let w = rect.width() - 220.0;
    let font = FontId::proportional(13.0);
    paint_text(ui, pos2(x + 200.0, y), w, desc, font, p.muted);
    r.clicked()
}

/// Content centered in a column at most `max` wide.
pub fn column<R>(ui: &mut Ui, max: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let avail = ui.available_width();
    let w = (avail - 40.0).min(max);
    let gap = ui.spacing().item_spacing.x;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space((avail - w) / 2.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.set_width(w);
            add(ui)
        })
        .inner
    })
    .inner
}

/// A message with a close button; true when it was closed.
pub fn banner(ui: &mut Ui, text: &str, color: Color32) -> bool {
    egui::Frame::NONE
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.45)))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(12, 4))
        .show(ui, |ui| {
            // Top-down inside: a centered layout would take all the height left.
            ui.horizontal_top(|ui| {
                let width = ui.available_width() - 38.0;
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(text).wrap());
                    ui.add_space(6.0);
                });
                icon_button(ui, Icon::Close, "Dismiss").clicked()
            })
            .inner
        })
        .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One palette for both versions: the `:root` blocks are the source.
    #[test]
    fn palette_matches_web() {
        let css = include_str!("../../../../app/globals.css");
        let blocks: Vec<&str> = css
            .split(":root {")
            .skip(1)
            .map(|b| b.split('}').next().unwrap())
            .collect();
        let var = |block: &str, name: &str| -> Option<Color32> {
            let hex = block.split(&format!("--{name}:#")).nth(1)?.get(..6)?;
            let n = u32::from_str_radix(hex, 16).unwrap();
            Some(rgb(n))
        };
        for (pal, block) in [(LIGHT, blocks[0]), (DARK, blocks[1])] {
            for (name, ours) in [
                ("bg", pal.bg),
                ("panel", pal.panel),
                ("raise", pal.raise),
                ("text", pal.text),
                ("muted", pal.muted),
                ("border", pal.border),
                ("border-strong", pal.border_strong),
                ("accent", pal.accent),
                ("ok", pal.ok),
                ("warn", pal.warn),
                ("err", pal.err),
            ] {
                // The dark block only lists what differs from the light one.
                let web = var(block, name).or_else(|| var(blocks[0], name)).unwrap();
                assert_eq!(ours, web, "{name}");
            }
        }
    }

    #[test]
    fn text_contrast() {
        let lum = |c: Color32| {
            let f = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
        };
        let ratio = |a: Color32, b: Color32| {
            let (a, b) = (lum(a), lum(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        for p in [LIGHT, DARK] {
            for bg in [p.bg, p.panel, p.raise] {
                assert!(ratio(p.text, bg) >= 4.5);
                assert!(ratio(p.muted, bg) >= 4.0);
            }
        }
    }

    /// It once filled the window: as tall as its text, whatever room there is.
    #[test]
    fn banner_is_as_tall_as_its_text() {
        let ctx = egui::Context::default();
        install(&ctx);
        let mut heights = Vec::new();
        for text in ["HTTP 501".to_string(), "two lines ".repeat(30)] {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                ui.set_width(400.0);
                let top = ui.cursor().top();
                banner(ui, &text, Color32::RED);
                heights.push(ui.cursor().top() - top);
            });
            out.textures_delta.clear(); // nothing is painted here
        }
        let (short, long) = (heights[0], heights[heights.len() - 1]);
        assert!(short < 60.0, "{short}");
        assert!(long > short + 20.0 && long < 200.0, "{long}");
    }
}
