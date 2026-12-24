//! Keyboard shortcuts: one table, which the Ctrl+/ list is built from.

use crate::app::{App, View};
use eframe::egui::{self, Key, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    NewChat,
    SearchChats,
    ToggleSidebar,
    NextChat,
    PreviousChat,
    ModeMenu,
    ModelMenu,
    EffortMenu,
    Settings,
    Changes,
    ToolDetails,
    Help,
    Escape,
}

pub const SHORTCUTS: &[(&str, Action, &str)] = &[
    ("Ctrl+N", Action::NewChat, "New chat"),
    ("Ctrl+K", Action::SearchChats, "Search chats"),
    ("Ctrl+B", Action::ToggleSidebar, "Show or hide the sidebar"),
    ("Ctrl+Tab", Action::NextChat, "Next chat"),
    ("Ctrl+Shift+Tab", Action::PreviousChat, "Previous chat"),
    ("Ctrl+Shift+M", Action::ModeMenu, "Mode menu"),
    ("Ctrl+Shift+I", Action::ModelMenu, "Model menu"),
    ("Ctrl+Shift+E", Action::EffortMenu, "Effort menu"),
    (
        "Ctrl+Shift+D",
        Action::Changes,
        "Show or hide changed files",
    ),
    ("Ctrl+O", Action::ToolDetails, "Show tool activity in full"),
    ("Ctrl+,", Action::Settings, "Settings"),
    ("Ctrl+/", Action::Help, "Show shortcuts"),
    (
        "Esc",
        Action::Escape,
        "Close the open menu, else leave Settings, else stop the reply",
    ),
];

/// A table entry as egui's keys; `Ctrl` is Cmd where that is the habit.
fn parse(name: &str) -> Option<(Modifiers, Key)> {
    let mut mods = Modifiers::NONE;
    let mut parts = name.split('+');
    let key = parts.next_back()?;
    for m in parts {
        mods = mods.plus(match m {
            "Ctrl" => Modifiers::COMMAND,
            "Shift" => Modifiers::SHIFT,
            _ => return None,
        });
    }
    Some((mods, Key::from_name(key)?))
}

#[derive(Debug, PartialEq)]
pub enum EscTarget {
    Menu,
    SlashMenu,
    Settings,
    StopReply,
    None,
}

/// What Escape is for, innermost first. `settings` is any page over the chat.
pub fn esc_target(menu: bool, slash: bool, settings: bool, busy: bool) -> EscTarget {
    match () {
        _ if menu => EscTarget::Menu,
        _ if slash => EscTarget::SlashMenu,
        _ if settings => EscTarget::Settings,
        _ if busy => EscTarget::StopReply,
        _ => EscTarget::None,
    }
}

/// The chat after or before `current` in `order`, wrapping around.
pub fn step<'a>(order: &[&'a str], current: &str, forward: bool) -> Option<&'a str> {
    let n = order.len();
    let at = order.iter().position(|id| *id == current);
    let next = match (at, forward) {
        (Some(i), true) => i + 1,
        (Some(i), false) => i + n - 1,
        (None, true) => 0,
        (None, false) => n.wrapping_sub(1),
    };
    order.get(next % n.max(1)).copied()
}

impl App {
    /// Runs before the widgets, so a menu that is open keeps its Escape.
    pub fn shortcuts(&mut self, ctx: &egui::Context) {
        let menu = egui::Popup::is_any_open(ctx) || self.renaming.is_some() || self.show_shortcuts;
        if self.view != View::Chat {
            self.slash = None; // a panel can change which commands there are
        }
        let slash = self.view == View::Chat && !self.slash_menu().is_empty();
        // Ctrl+Tab also matches with Shift held, so Shift goes first.
        let mut table: Vec<_> = SHORTCUTS
            .iter()
            .filter_map(|(name, action, _)| Some((parse(name)?, *action)))
            .collect();
        table.sort_by_key(|((mods, _), _)| !mods.shift);
        for ((mods, key), action) in table {
            let pressed = if action == Action::Escape {
                // Left for the widgets to see too.
                ctx.input(|i| i.key_pressed(key))
            } else {
                ctx.input_mut(|i| i.consume_key(mods, key))
            };
            if pressed {
                self.run_shortcut(ctx, action, menu, slash);
            }
        }
    }

    fn run_shortcut(&mut self, ctx: &egui::Context, action: Action, menu: bool, slash: bool) {
        match action {
            Action::NewChat => self.new_chat(),
            Action::SearchChats => {
                self.sidebar_open = true;
                ctx.memory_mut(|m| m.request_focus(crate::sidebar::search_id()));
            }
            Action::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Action::NextChat | Action::PreviousChat => {
                let rows = self.groups.iter().flat_map(|g| &g.rows);
                let order: Vec<&str> = rows.map(|&i| self.chats[i].id.as_str()).collect();
                let next = step(&order, &self.cur().id, action == Action::NextChat);
                if let Some(id) = next.map(str::to_string) {
                    self.open_chat(&id);
                }
            }
            // The message box draws these, and opens the one asked for.
            Action::ModeMenu | Action::ModelMenu | Action::EffortMenu => {
                self.view = View::Chat;
                self.menu_key = Some(action);
            }
            Action::Settings => self.toggle_settings(),
            Action::Changes => {
                let away = self.view != View::Chat;
                let review = &mut self.cur_mut().review;
                review.panel_open = !review.panel_open || away;
                self.view = View::Chat;
            }
            Action::ToolDetails => self.toggle_tool_details(),
            Action::Help => {
                self.show_shortcuts = !self.show_shortcuts;
                // Or Enter would send the draft behind the list.
                ctx.memory_mut(|m| m.stop_text_input());
                self.focus_composer = !self.show_shortcuts;
            }
            Action::Escape => {
                match esc_target(menu, slash, self.over_chat(ctx), self.cur().busy) {
                    EscTarget::Settings => {
                        if self.view == View::Chat {
                            self.cur_mut().review.panel_open = false;
                        }
                        self.view = View::Chat;
                        self.focus_composer = true;
                    }
                    EscTarget::StopReply => self.stop(),
                    // The menu closes itself.
                    EscTarget::Menu | EscTarget::SlashMenu | EscTarget::None => {}
                }
            }
        }
    }

    /// Whether a page or the changes panel hides the chat.
    fn over_chat(&self, ctx: &egui::Context) -> bool {
        self.view != View::Chat || self.cur().review.panel_open && crate::changes_panel::narrow(ctx)
    }

    /// The Ctrl+/ list.
    pub fn shortcut_list(&mut self, ctx: &egui::Context) {
        if !self.show_shortcuts {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("shortcuts")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading("Keyboard shortcuts");
            ui.add_space(8.0);
            egui::Grid::new("shortcut_rows")
                .num_columns(2)
                .spacing([20.0, 6.0])
                .show(ui, |ui| {
                    for (keys, _, what) in SHORTCUTS {
                        ui.monospace(*keys);
                        ui.add(egui::Label::new(*what).wrap());
                        ui.end_row();
                    }
                });
            ui.add_space(6.0);
        });
        if modal.should_close() {
            self.show_shortcuts = false;
            self.focus_composer = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_are_unique() {
        let mut keys = std::collections::HashSet::new();
        for (name, _, _) in SHORTCUTS {
            let k = parse(name).unwrap_or_else(|| panic!("{name} can't be read"));
            assert!(keys.insert(k), "{name} is used twice");
        }
        for (i, (_, a, _)) in SHORTCUTS.iter().enumerate() {
            assert!(SHORTCUTS[i + 1..].iter().all(|(_, b, _)| a != b), "{a:?}");
        }
    }

    #[test]
    fn esc_closes_menus_before_stopping() {
        use EscTarget::*;
        assert_eq!(esc_target(true, true, true, true), Menu);
        assert_eq!(esc_target(false, true, true, true), SlashMenu);
        assert_eq!(esc_target(false, false, true, true), Settings);
        assert_eq!(esc_target(false, false, false, true), StopReply);
        assert_eq!(esc_target(false, false, false, false), None);
    }

    #[test]
    fn next_and_previous_chat_wrap_in_sidebar_order() {
        let order = ["a", "b", "c"];
        assert_eq!(step(&order, "a", true), Some("b"));
        assert_eq!(step(&order, "c", true), Some("a"));
        assert_eq!(step(&order, "a", false), Some("c"));
        // A new chat is not in the list yet.
        assert_eq!(step(&order, "new", true), Some("a"));
        assert_eq!(step(&order, "new", false), Some("c"));
        assert_eq!(step(&[], "new", true), Option::None);
    }
}
