//! Settings overlay: tabbed forms (providers/model/permissions/MCP/plugins/
//! general) opened from the top bar. Saves go through [`App::save_patch`] —
//! `forms::apply_patch` validates like the TS `ConfigPatch`, and anything in
//! `PROTECTED` waits for the native confirm (rfd) before `config::update`.

use crate::app::{App, Bg, View};
use crate::engine::Cmd;
use crate::forms;
use crate::theme::{self, pal};
use eframe::egui::{self, Align, Layout, RichText};
use oc_core::config::{self, Config, Effort, Mode, Provider, SearchProvider};
use oc_core::mcp::McpStatus;
use oc_core::plugins;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum SetTab {
    #[default]
    Providers,
    Model,
    Permissions,
    Mcp,
    Plugins,
    General,
}

impl SetTab {
    pub const ALL: [(&'static str, SetTab); 6] = [
        ("Providers & keys", SetTab::Providers),
        ("Model", SetTab::Model),
        ("Permissions", SetTab::Permissions),
        ("MCP", SetTab::Mcp),
        ("Plugins", SetTab::Plugins),
        ("General", SetTab::General),
    ];
}

/// The add/edit form for one MCP server. `env`/`headers` are prefilled with
/// `forms::mask` values: secrets are never echoed back verbatim.
#[derive(Clone, Default)]
pub struct McpForm {
    pub name: String,
    pub edit: bool,
    pub stdio: bool,
    pub command: String,
    pub args: String,
    pub env: String,
    pub url: String,
    pub headers: String,
    pub disabled: bool,
}

/// One installed plugin, as `GET /api/plugins` reports it.
#[derive(Clone, Default)]
pub struct InstalledRow {
    pub id: String,
    pub enabled: bool,
    pub version: Option<String>,
    pub description: Option<String>,
    pub compatible: bool,
    pub error: Option<String>,
    pub ignored: Vec<String>,
    pub skills: usize,
    pub agents: usize,
    pub hooks: Vec<String>,
    pub mcp: Vec<String>,
}

#[derive(Clone, Default)]
pub struct MarketPlugin {
    pub name: String,
    pub description: String,
    pub supported: bool,
    pub installed: bool,
}

#[derive(Clone, Default)]
pub struct MarketRow {
    pub name: String,
    pub source: String,
    pub cached: bool,
    pub error: Option<String>,
    pub plugins: Vec<MarketPlugin>,
}

#[derive(Clone, Default)]
pub struct PluginData {
    pub installed: Vec<InstalledRow>,
    pub marketplaces: Vec<MarketRow>,
}

#[derive(Default)]
pub struct SettingsUi {
    pub tab: SetTab,
    /// First open only: seed the drafts from the live config.
    pub init: bool,
    pub err: Option<String>,
    pub msg: Option<String>,
    // Providers & keys
    pub prov_q: String,
    pub open: Option<String>,
    pub key_draft: String,
    pub custom_id: String,
    pub custom_url: String,
    // Model
    pub model_draft: String,
    pub win_draft: String,
    pub win_global_draft: String,
    pub embed_draft: String,
    // Permissions
    pub allow_draft: String,
    pub deny_draft: String,
    pub ask_draft: String,
    // MCP
    pub mcp_status: Option<BTreeMap<String, McpStatus>>,
    pub mcp_form: Option<McpForm>,
    // Plugins
    pub plugins: Option<PluginData>,
    pub plugin_busy: Option<String>,
    pub plugin_err: Option<String>,
    pub plugin_q: String,
    pub plugin_src: String,
    pub plugin_open: Option<String>,
    pub mkt_open: Option<String>,
}

/// The actions one add/remove row list can produce.
pub enum ListAction {
    None,
    Add(String),
    Remove(usize),
}

// ---------------------------------------------------------------- opening

impl App {
    /// Switch to a settings tab (also the `/mcp`, `/plugin`, `/permissions`
    /// slash-command targets and the tab bar's click handler).
    pub fn open_settings(&mut self, tab: SetTab) {
        self.view = View::Settings;
        self.refresh_cfg();
        if self.st.tab != tab {
            self.st.tab = tab;
            self.st.err = None;
            self.st.msg = None;
        }
        if !self.st.init {
            self.st.init = true;
            let pid = self.cfg.model.split('/').next().unwrap_or("").to_string();
            self.st.open = Some(pid);
        }
        if tab == SetTab::Model {
            // Drafts follow the live config (the top bar can change them).
            self.st.model_draft = self.cfg.model.clone();
            self.st.win_global_draft = self
                .cfg
                .context_window
                .map(|n| n.to_string())
                .unwrap_or_default();
            self.st.embed_draft = self.cfg.embedding_model.clone().unwrap_or_default();
        }
        match tab {
            SetTab::Mcp => self.request_mcp(),
            SetTab::Plugins => self.request_plugins(),
            _ => {}
        }
    }

    pub fn request_mcp(&mut self) {
        self.engine.send(Cmd::Mcp { reconnect: None });
    }

    /// Reload the plugins view on a background thread (reads + git clone can
    /// take a while; the UI must not block on them).
    pub fn request_plugins(&mut self) {
        if self.st.plugin_busy.is_some() {
            return;
        }
        self.st.plugin_busy = Some("Loading\u{2026}".into());
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Bg::Plugins(load_plugin_data()));
        });
    }

    /// One save: validate the patch, confirm PROTECTED fields natively, then
    /// write `config.json` (keys land as `enc2:` through `config::update`).
    pub fn save_patch(&mut self, patch: serde_json::Map<String, Value>) {
        // Against the file, not our copy: other writers' changes stay, and
        // the confirm below shows what really changes.
        let old = match config::load() {
            Ok(c) => c,
            Err(e) => {
                self.st.err = Some(format!("Settings not saved: {e}"));
                return;
            }
        };
        if let Err(e) = forms::apply_patch(&old, &patch) {
            self.st.err = Some(e);
            return;
        }
        let changed = forms::protected_changed(&old, &patch);
        if !changed.is_empty() && !self.confirm_protected(&changed, &old, &patch) {
            self.st.err = Some("Cancelled: nothing was saved.".into());
            return;
        }
        // Applied once more to the file as it is now: the dialog may have
        // been open for a while.
        let saved = config::update(|c| {
            if let Ok(next) = forms::apply_patch(c, &patch) {
                *c = next;
            }
        });
        match saved {
            Ok(c) => {
                self.cfg = c;
                if self.msgs.is_empty() {
                    self.chat_workspace = self.cfg.workspace.clone();
                }
                self.st.err = None;
                if patch.contains_key("keys") {
                    // New keys change which models the catalog can list.
                    self.reset_models();
                }
            }
            Err(e) => self.st.err = Some(format!("Settings not saved: {e}")),
        }
    }

    /// The native confirm the TS shell asks the desktop app for: the dialog
    /// *is* the confirmation, and it shows exactly what changes.
    fn confirm_protected(
        &mut self,
        changed: &[&str],
        old: &Config,
        patch: &serde_json::Map<String, Value>,
    ) -> bool {
        let cur = serde_json::to_value(old).unwrap_or(Value::Null);
        let diff = changed
            .iter()
            .map(|k| {
                format!(
                    "{k}:\n{}",
                    forms::diff_lines(cur.get(*k).unwrap_or(&Value::Null), &patch[*k]).join("\n")
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        // Never truncate what the user approves.
        if diff.len() > 1000 {
            self.st.err = Some(
                "Change too large to confirm here; edit config.json in the app data folder instead."
                    .into(),
            );
            return false;
        }
        let msg = format!(
            "Change {}?\n\nThese settings let the agent run commands or send API keys to another \
             server \u{2014} this runs commands and holds API keys.\n\n{diff}",
            changed.join(", ")
        );
        rfd::MessageDialog::new()
            .set_title("Confirm settings change")
            .set_description(msg)
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show()
            == rfd::MessageDialogResult::Ok
    }

    /// Native confirm before a plugin is enabled (its hooks and MCP servers
    /// start running commands) — port of `confirm_plugin`.
    fn confirm_plugin(&mut self, row: &InstalledRow) -> bool {
        let list = |v: &[String], tag: &str| {
            v.iter()
                .map(|x| format!("{tag}{x}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let runs = [list(&row.hooks, "hook  "), list(&row.mcp, "mcp   ")].concat();
        let detail = if runs.is_empty() {
            "It adds skills and commands only (no hooks or MCP servers).".to_string()
        } else {
            format!("It will run these commands on your computer:\n\n{runs}")
        };
        if detail.len() > 4000 {
            self.st.plugin_err = Some(
                "Plugin runs too much to confirm here; set it enabled in config.json in the app \
                 data folder instead."
                    .into(),
            );
            return false;
        }
        rfd::MessageDialog::new()
            .set_title("Enable plugin")
            .set_description(format!("Enable {}?\n\n{detail}", row.id))
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show()
            == rfd::MessageDialogResult::Ok
    }

    // ------------------------------------------------------------ panel

    pub fn settings_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("settings_tabs")
            .resizable(false)
            .exact_size(200.0)
            .frame(
                egui::Frame::NONE
                    .fill(pal(ui).bg)
                    .inner_margin(egui::Margin::symmetric(12, 14)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                self.sidebar_button(ui);
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.heading("Settings");
                });
                ui.add_space(10.0);
                for (label, tab) in SetTab::ALL {
                    if theme::nav_row(ui, None, label, self.st.tab == tab).clicked() {
                        self.open_settings(tab);
                    }
                }
            });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                if theme::icon_button(ui, theme::Icon::Close, "Back to chat (Esc)").clicked() {
                    self.view = View::Chat;
                }
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(("set_scroll", self.st.tab as u8))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            theme::column(ui, 700.0, |ui| {
                                ui.add_space(10.0);
                                if let Some(e) = self.st.err.clone() {
                                    self.set_banner(ui, &e, pal(ui).err);
                                }
                                if let Some(m) = self.st.msg.clone() {
                                    self.set_banner(ui, &m, pal(ui).ok);
                                }
                                match self.st.tab {
                                    SetTab::Providers => self.tab_providers(ui),
                                    SetTab::Model => self.tab_model(ui),
                                    SetTab::Permissions => self.tab_permissions(ui),
                                    SetTab::Mcp => self.tab_mcp(ui),
                                    SetTab::Plugins => self.tab_plugins(ui),
                                    SetTab::General => self.tab_general(ui),
                                }
                                ui.add_space(30.0);
                            });
                        });
                });
            });
        });
    }

    fn set_banner(&mut self, ui: &mut egui::Ui, text: &str, color: egui::Color32) {
        let clear = theme::banner(ui, text, color);
        ui.add_space(8.0);
        if clear {
            if self.st.err.as_deref() == Some(text) {
                self.st.err = None;
            }
            if self.st.msg.as_deref() == Some(text) {
                self.st.msg = None;
            }
        }
    }

    // ------------------------------------------------------- providers

    fn tab_providers(&mut self, ui: &mut egui::Ui) {
        ui.heading("Providers & API keys");
        ui.label(
            RichText::new(
                "Keys are stored on this computer only and save automatically. Key 1 is used \
                 first; if it fails with an auth or rate-limit error, the next key is tried.",
            )
            .weak(),
        );
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.st.prov_q)
                .hint_text("Search providers")
                .desired_width(f32::INFINITY),
        );
        ui.add_space(6.0);

        let q = self.st.prov_q.to_lowercase();
        let mut list = config::all_providers(&self.cfg);
        list.extend(forms::search_provider_catalog());
        for p in list {
            if !q.is_empty() && !format!("{}{}", p.name, p.id).to_lowercase().contains(&q) {
                continue;
            }
            self.provider_row(ui, &p);
        }

        ui.separator();
        theme::section(ui, "Custom provider");
        ui.add_space(2.0);
        let mut add = false;
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.st.custom_id)
                    .hint_text("my_provider")
                    .desired_width(160.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.st.custom_url)
                    .hint_text("https://api.example.com/v1")
                    .desired_width(340.0),
            );
            if ui.button("Add provider").clicked() {
                add = true;
            }
        });
        if add {
            self.add_custom_provider();
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "The web-search keys (Brave, Tavily) live here too; pick the provider in \
                 General.",
            )
            .weak(),
        );
    }

    fn provider_row(&mut self, ui: &mut egui::Ui, p: &Provider) {
        let keys = self.cfg.keys.get(&p.id).cloned().unwrap_or_default();
        let n = keys.iter().filter(|k| !k.is_empty()).count();
        let open = self.st.open.as_deref() == Some(p.id.as_str());
        let is_custom = self.cfg.custom.iter().any(|c| c.id == p.id);

        ui.horizontal(|ui| {
            if ui.selectable_label(open, &p.name).clicked() {
                self.st.open = if open { None } else { Some(p.id.clone()) };
                self.st.key_draft.clear();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let status = if n > 0 {
                    format!("{n} key(s)")
                } else if p.local == Some(true) {
                    "local".to_string()
                } else {
                    "not set".to_string()
                };
                ui.weak(status);
            });
        });
        if !open {
            return;
        }

        ui.horizontal_wrapped(|ui| {
            ui.monospace(&p.key_name);
            ui.weak(format!(" \u{b7} {}", p.base_url));
            ui.weak(" \u{b7} e.g. ");
            ui.monospace(&p.example);
            if let Some(u) = &p.keys_url {
                ui.weak(format!(" \u{b7} {u}"));
            }
        });
        ui.add_space(2.0);

        for i in 0..keys.len() {
            let mut dir: Option<i32> = None;
            let mut remove = false;
            ui.horizontal(|ui| {
                ui.weak(format!("Key {}", i + 1));
                ui.monospace(forms::mask(&keys[i]));
                if ui.small_button("\u{25b2}").clicked() && i > 0 {
                    dir = Some(-1);
                }
                if ui.small_button("\u{25bc}").clicked() && i + 1 < keys.len() {
                    dir = Some(1);
                }
                if ui.small_button("\u{d7}").clicked() {
                    remove = true;
                }
            });
            if remove || dir.is_some() {
                let mut ks = keys.clone();
                if remove {
                    ks.remove(i);
                } else if let Some(d) = dir {
                    ks.swap(i, (i as i32 + d) as usize);
                }
                self.save_keys(&p.id, ks);
                return;
            }
        }

        let mut added = false;
        ui.horizontal(|ui| {
            ui.weak(format!("Key {}", keys.len() + 1));
            ui.add(
                egui::TextEdit::singleline(&mut self.st.key_draft)
                    .password(true)
                    .hint_text(format!("{} key", p.key_name))
                    .desired_width(420.0),
            );
            if ui.button("Add").clicked() {
                added = true;
            }
        });
        if added {
            let key = self.st.key_draft.trim().to_string();
            if !key.is_empty() {
                let mut ks = keys.clone();
                ks.push(key);
                self.save_keys(&p.id, ks);
                self.st.key_draft.clear();
                self.st.msg = Some("Key saved.".into());
            }
        }
        if is_custom {
            ui.horizontal(|ui| {
                if ui.button("Remove provider").clicked() {
                    let custom: Vec<Provider> = self
                        .cfg
                        .custom
                        .iter()
                        .filter(|c| c.id != p.id)
                        .cloned()
                        .collect();
                    let mut patch = serde_json::Map::new();
                    patch.insert(
                        "custom".into(),
                        serde_json::to_value(&custom).unwrap_or_default(),
                    );
                    self.save_patch(patch);
                }
            });
        }
    }

    /// Keys are one config field: the patch always carries the whole record.
    fn save_keys(&mut self, provider: &str, rows: Vec<String>) {
        let mut keys = self.cfg.keys.clone();
        if rows.is_empty() {
            keys.shift_remove(provider);
        } else {
            keys.insert(provider.to_string(), rows);
        }
        let mut patch = serde_json::Map::new();
        patch.insert(
            "keys".into(),
            serde_json::to_value(&keys).unwrap_or_default(),
        );
        self.save_patch(patch);
    }

    fn add_custom_provider(&mut self) {
        let existing = config::all_providers(&self.cfg);
        match forms::custom_provider(&self.st.custom_id, &self.st.custom_url, &existing) {
            Ok(p) => {
                let mut custom = self.cfg.custom.clone();
                custom.push(p);
                let mut patch = serde_json::Map::new();
                patch.insert(
                    "custom".into(),
                    serde_json::to_value(&custom).unwrap_or_default(),
                );
                self.save_patch(patch);
                if self.st.err.is_none() {
                    self.st.custom_id.clear();
                    self.st.custom_url.clear();
                }
            }
            Err(e) => self.st.err = Some(e),
        }
    }

    // ---------------------------------------------------------- model

    fn tab_model(&mut self, ui: &mut egui::Ui) {
        ui.heading("Model");
        let providers = config::all_providers(&self.cfg);
        let pid = self.cfg.model.split('/').next().unwrap_or("").to_string();
        let label = providers
            .iter()
            .find(|p| p.id == pid)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("{pid} (no key)"));

        let mut pick: Option<String> = None;
        egui::ComboBox::from_id_salt("set_provider")
            .selected_text(label)
            .show_ui(ui, |ui| {
                for p in &providers {
                    if ui.selectable_label(p.id == pid, &p.name).clicked() {
                        pick = Some(p.id.clone());
                    }
                }
            });
        if let Some(id) = pick {
            // A catalogued provider jumps to its first model; otherwise the
            // user types the id (TS `onChange` of the provider select).
            let pname = providers
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.name.clone());
            let first = self
                .models
                .as_ref()
                .and_then(|groups| groups.iter().find(|g| Some(&g.name) == pname.as_ref()))
                .and_then(|g| g.models.first())
                .map(|m| m.id.clone());
            let model = first.unwrap_or_else(|| format!("{id}/"));
            self.st.model_draft = model.clone();
            let mut patch = serde_json::Map::new();
            patch.insert("model".into(), Value::String(model));
            self.save_patch(patch);
        }

        ui.add_space(4.0);
        let mut use_model = false;
        ui.horizontal(|ui| {
            ui.label("Model");
            ui.add(egui::TextEdit::singleline(&mut self.st.model_draft).desired_width(420.0));
            if ui.button("Use model").clicked() {
                use_model = true;
            }
        });
        if use_model {
            let m = self.st.model_draft.trim().to_string();
            if !forms::valid_model(&m) {
                self.st.err =
                    Some("Model must be <provider-id>/<model-id>, e.g. groq/llama-3.3-70b.".into());
            } else {
                let mut patch = serde_json::Map::new();
                patch.insert("model".into(), Value::String(m));
                self.save_patch(patch);
            }
        }

        ui.add_space(6.0);
        theme::section(ui, "Context window (tokens)");
        let model = self.cfg.model.clone();
        let (value, source) =
            forms::window_source(&self.cfg, &model, config::reported_window(&model));
        ui.label(
            RichText::new(format!("Max input tokens for {model}: {value} ({source}).")).weak(),
        );
        let mut set_win = false;
        let mut clear_win = false;
        ui.horizontal(|ui| {
            ui.label("Override");
            ui.add(
                egui::TextEdit::singleline(&mut self.st.win_draft)
                    .desired_width(120.0)
                    .hint_text("e.g. 200000"),
            );
            if ui.button("Set").clicked() {
                set_win = true;
            }
            if ui.button("Clear").clicked() {
                clear_win = true;
            }
        });
        if set_win || clear_win {
            let mut map = self.cfg.context_windows.clone().unwrap_or_default();
            if clear_win {
                map.shift_remove(&model);
            } else {
                match self.st.win_draft.trim().parse::<u64>() {
                    Ok(n) if n >= 1000 => {
                        map.insert(model.clone(), n);
                        self.st.win_draft.clear();
                    }
                    _ => {
                        self.st.err = Some(
                            "Context window must be an integer of at least 1000 tokens.".into(),
                        );
                        set_win = false;
                    }
                }
            }
            if set_win || clear_win {
                let mut patch = serde_json::Map::new();
                patch.insert(
                    "contextWindows".into(),
                    serde_json::to_value(&map).unwrap_or_default(),
                );
                self.save_patch(patch);
            }
        }

        // Earlier versions saved an override whenever a model ran out of room,
        // so list them all: one for a model not in use is otherwise invisible.
        let others: Vec<(String, u64)> = self
            .cfg
            .context_windows
            .iter()
            .flatten()
            .filter(|(m, _)| **m != model)
            .map(|(m, n)| (m.clone(), *n))
            .collect();
        let mut drop_win = None;
        if !others.is_empty() {
            ui.label("Overrides for other models");
        }
        for (m, n) in &others {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{m}: {n}")).weak());
                if ui.button("Clear").clicked() {
                    drop_win = Some(m.clone());
                }
            });
        }
        if let Some(m) = drop_win {
            let mut map = self.cfg.context_windows.clone().unwrap_or_default();
            map.shift_remove(&m);
            let mut patch = serde_json::Map::new();
            patch.insert(
                "contextWindows".into(),
                serde_json::to_value(&map).unwrap_or_default(),
            );
            self.save_patch(patch);
        }

        ui.add_space(4.0);
        let mut set_glob = false;
        let mut clear_glob = false;
        ui.horizontal(|ui| {
            ui.label("Global default window");
            ui.add(
                egui::TextEdit::singleline(&mut self.st.win_global_draft)
                    .desired_width(180.0)
                    .hint_text("blank = provider size"),
            );
            if ui.button("Set").clicked() {
                set_glob = true;
            }
            if ui.button("Clear").clicked() {
                clear_glob = true;
            }
        });
        if set_glob || clear_glob {
            if clear_glob {
                self.st.win_global_draft.clear();
                let mut patch = serde_json::Map::new();
                patch.insert("contextWindow".into(), Value::Null);
                self.save_patch(patch);
            } else {
                match self.st.win_global_draft.trim().parse::<u64>() {
                    Ok(n) if n >= 1000 => {
                        let mut patch = serde_json::Map::new();
                        patch.insert("contextWindow".into(), json!(n));
                        self.save_patch(patch);
                    }
                    _ => {
                        self.st.err = Some(
                            "Context window must be an integer of at least 1000 tokens.".into(),
                        );
                    }
                }
            }
        }

        ui.add_space(6.0);
        theme::section(ui, "Embedding model");
        ui.label(
            RichText::new(
                "\"<provider-id>/<model-id>\" enables vector memory search; blank turns it off.",
            )
            .weak(),
        );
        let mut set_embed = false;
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.st.embed_draft)
                    .desired_width(360.0)
                    .hint_text("open_router/embed"),
            );
            if ui.button("Set").clicked() {
                set_embed = true;
            }
            if ui.button("Clear").clicked() {
                set_embed = true;
                self.st.embed_draft.clear();
            }
        });
        if set_embed {
            let v = self.st.embed_draft.trim().to_string();
            let mut patch = serde_json::Map::new();
            if v.is_empty() {
                patch.insert("embeddingModel".into(), Value::Null);
                self.save_patch(patch);
            } else if !forms::valid_model(&v) {
                self.st.err = Some("Embedding model must be <provider-id>/<model-id>.".into());
            } else {
                patch.insert("embeddingModel".into(), Value::String(v));
                self.save_patch(patch);
            }
        }

        ui.add_space(6.0);
        theme::section(ui, "Reasoning effort");
        let mut effort = self.cfg.effort;
        let mut changed = false;
        egui::ComboBox::from_id_salt("set_effort")
            .selected_text(effort_label(effort))
            .show_ui(ui, |ui| {
                for e in [
                    Effort::Low,
                    Effort::Medium,
                    Effort::High,
                    Effort::Xhigh,
                    Effort::Max,
                ] {
                    changed |= ui
                        .selectable_value(&mut effort, e, effort_label(e))
                        .clicked();
                }
            });
        if changed {
            let mut patch = serde_json::Map::new();
            patch.insert(
                "effort".into(),
                Value::String(
                    match effort {
                        Effort::Low => "low",
                        Effort::Medium => "medium",
                        Effort::High => "high",
                        Effort::Xhigh => "xhigh",
                        Effort::Max => "max",
                    }
                    .into(),
                ),
            );
            self.save_patch(patch);
        }
        ui.label(RichText::new("The approval mode lives in Permissions.").weak());
    }

    // ----------------------------------------------------- permissions

    fn tab_permissions(&mut self, ui: &mut egui::Ui) {
        ui.heading("Permissions");

        theme::section(ui, "Default approval mode");
        ui.label(
            RichText::new(
                "Manual asks for every write, Auto runs most tools without asking, Plan only \
                 plans.",
            )
            .weak(),
        );
        let mut mode = self.cfg.mode;
        let mut changed = false;
        egui::ComboBox::from_id_salt("set_mode")
            .selected_text(match mode {
                Mode::Ask => "Manual",
                Mode::Auto => "Auto",
                Mode::Plan => "Plan",
            })
            .show_ui(ui, |ui| {
                for (m, label) in [
                    (Mode::Ask, "Manual"),
                    (Mode::Auto, "Auto"),
                    (Mode::Plan, "Plan"),
                ] {
                    changed |= ui.selectable_value(&mut mode, m, label).clicked();
                }
            });
        if changed {
            let mut patch = serde_json::Map::new();
            patch.insert(
                "mode".into(),
                Value::String(
                    match mode {
                        Mode::Ask => "ask",
                        Mode::Auto => "auto",
                        Mode::Plan => "plan",
                    }
                    .into(),
                ),
            );
            self.save_patch(patch);
        }

        ui.add_space(8.0);
        let items = self.cfg.allow_bash.clone();
        let mut draft = std::mem::take(&mut self.st.allow_draft);
        let action = str_list_ui(
            ui,
            "Bash commands that run without asking",
            "Commands starting with one of these prefixes skip the approval prompt (single plain \
             commands only; anything touching .claude, .git, .husky or .vscode always asks). A \
             prefix that runs workspace code, like npm run, node or python, is as powerful as \
             allowing all of bash, because the agent can write that code.",
            &items,
            &mut draft,
            "npm test",
        );
        self.st.allow_draft = draft;
        self.apply_list("allowBash", action);

        let items = self.cfg.deny_rules.clone().unwrap_or_default();
        let mut draft = std::mem::take(&mut self.st.deny_draft);
        let action = str_list_ui(
            ui,
            "Deny rules",
            "Matching calls are refused before anything else \u{2014} deny beats allow commands, \
             skill grants and auto mode. Syntax: Tool(pattern), e.g. Write(secrets/**), Bash(rm \
             *), or a bare tool name (Bash) for every call.",
            &items,
            &mut draft,
            "Write(secrets/**)",
        );
        self.st.deny_draft = draft;
        self.apply_list("denyRules", action);

        let items = self.cfg.ask_rules.clone().unwrap_or_default();
        let mut draft = std::mem::take(&mut self.st.ask_draft);
        let action = str_list_ui(
            ui,
            "Ask rules",
            "Matching calls always show the approval prompt, even in Auto. Same syntax, e.g. \
             Read(./secrets/**), Bash(git push *).",
            &items,
            &mut draft,
            "Bash(git push *)",
        );
        self.st.ask_draft = draft;
        self.apply_list("askRules", action);

        ui.add_space(8.0);
        let items = self.cfg.trusted_workspaces.clone();
        let action = str_list_ui(
            ui,
            "Trusted workspaces",
            "Hooks in these folders' .claude/settings.json are allowed to run. Use /trust in a \
             chat to add the current folder.",
            &items,
            &mut String::new(),
            "",
        );
        self.apply_list("trustedWorkspaces", action);
    }

    fn apply_list(&mut self, field: &str, action: ListAction) {
        let mut items = match field {
            "allowBash" => self.cfg.allow_bash.clone(),
            "denyRules" => self.cfg.deny_rules.clone().unwrap_or_default(),
            "askRules" => self.cfg.ask_rules.clone().unwrap_or_default(),
            _ => self.cfg.trusted_workspaces.clone(),
        };
        match action {
            ListAction::None => return,
            ListAction::Add(v) => {
                if !v.is_empty() && !items.contains(&v) {
                    items.push(v);
                }
            }
            ListAction::Remove(i) if i < items.len() => {
                items.remove(i);
            }
            ListAction::Remove(_) => return,
        }
        let mut patch = serde_json::Map::new();
        patch.insert(
            field.into(),
            serde_json::to_value(&items).unwrap_or_default(),
        );
        self.save_patch(patch);
    }

    // ------------------------------------------------------------- MCP

    fn tab_mcp(&mut self, ui: &mut egui::Ui) {
        ui.heading("MCP servers");
        ui.label(
            RichText::new(
                "Toggle to enable/disable a server; Reconnect to retry an errored one. Secret \
                 values are masked and never echoed back verbatim.",
            )
            .weak(),
        );
        ui.add_space(4.0);

        let mut add_new = false;
        let mut import = false;
        let mut refresh = false;
        ui.horizontal(|ui| {
            if ui.button("Add server").clicked() {
                add_new = true;
            }
            if ui
                .button("Import")
                .on_hover_text("Import servers from ~/.claude.json and ./.mcp.json")
                .clicked()
            {
                import = true;
            }
            if ui.button("Refresh status").clicked() {
                refresh = true;
            }
        });
        if add_new {
            self.st.mcp_form = Some(McpForm {
                stdio: true,
                ..McpForm::default()
            });
        }
        if import {
            let found = forms::import_claude_mcp(&self.chat_workspace);
            if found.is_empty() {
                self.st.err = Some("Nothing to import.".into());
            } else {
                let n = found.len();
                let mut servers = self.cfg.mcp_servers.clone();
                servers = forms::merge_mcp_import(&servers, found);
                let mut patch = serde_json::Map::new();
                patch.insert(
                    "mcpServers".into(),
                    serde_json::to_value(&servers).unwrap_or_default(),
                );
                self.save_patch(patch);
                if self.st.err.is_none() {
                    self.st.msg = Some(format!("Imported {n} server(s)."));
                }
            }
        }
        if refresh {
            self.request_mcp();
        }

        // The add/edit form (taken out of the state so actions can borrow self).
        if let Some(mut form) = self.st.mcp_form.take() {
            let mut close = false;
            self.mcp_form_ui(ui, &mut form, &mut close);
            if !close {
                self.st.mcp_form = Some(form);
            }
        }

        let servers = self.cfg.mcp_servers.clone();
        if servers.is_empty() && self.st.mcp_form.is_none() {
            ui.add_space(4.0);
            ui.label(RichText::new("No MCP servers configured.").weak());
        }
        for (name, raw) in servers {
            self.mcp_row(ui, &name, &raw);
        }
    }

    fn mcp_form_ui(&mut self, ui: &mut egui::Ui, form: &mut McpForm, close: &mut bool) {
        egui::Frame::NONE
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(10)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.strong(if form.edit {
                    format!("Edit {}", form.name)
                } else {
                    "New server".to_string()
                });
                ui.add_space(4.0);
                let mut stdio = form.stdio;
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.add_enabled_ui(!form.edit, |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut form.name)
                                .desired_width(200.0)
                                .hint_text("my-server"),
                        );
                    });
                    ui.label("Transport");
                    egui::ComboBox::from_id_salt("mcp_transport")
                        .selected_text(if stdio {
                            "stdio (command)"
                        } else {
                            "http (URL)"
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut stdio, true, "stdio (command)");
                            ui.selectable_value(&mut stdio, false, "http (URL)");
                        });
                    form.stdio = stdio;
                });
                if form.stdio {
                    ui.horizontal(|ui| {
                        ui.label("Command");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.command)
                                .desired_width(f32::INFINITY)
                                .hint_text("npx"),
                        );
                    });
                    ui.label("Args (JSON array)");
                    ui.add(
                        egui::TextEdit::multiline(&mut form.args)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .hint_text("[\"-y\", \"@modelcontextprotocol/server-everything\"]"),
                    );
                    ui.label("Env (JSON object)");
                    ui.add(
                        egui::TextEdit::multiline(&mut form.env)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .hint_text("{\"API_KEY\": \"…\"}"),
                    );
                } else {
                    ui.horizontal(|ui| {
                        ui.label("URL");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.url)
                                .desired_width(f32::INFINITY)
                                .hint_text("https://example.com/mcp"),
                        );
                    });
                    ui.label("Headers (JSON object)");
                    ui.add(
                        egui::TextEdit::multiline(&mut form.headers)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .hint_text("{\"Authorization\": \"…\"}"),
                    );
                }
                ui.checkbox(&mut form.disabled, "Start disabled");
                ui.add_space(4.0);
                let mut save = false;
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        *close = true;
                    }
                });
                if save {
                    if let Err(e) = self.save_mcp_form(form) {
                        self.st.err = Some(e);
                    } else {
                        *close = true;
                    }
                }
            });
    }

    fn save_mcp_form(&mut self, form: &McpForm) -> Result<(), String> {
        let name = form.name.trim().to_string();
        if name.is_empty() {
            return Err("Name is required.".into());
        }
        if !form.edit && self.cfg.mcp_servers.contains_key(&name) {
            return Err(format!("A server named {name} already exists."));
        }
        let parse = |text: &str, what: &str| -> Result<Value, String> {
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            serde_json::from_str::<Value>(text).map_err(|e| format!("Invalid JSON in {what}: {e}"))
        };
        // Editing keeps the stored trust flag: it is a list-row toggle.
        let trusted = self
            .cfg
            .mcp_servers
            .get(&name)
            .and_then(|v| v.get("trusted"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut server = if form.stdio {
            let args = match parse(&form.args, "args")? {
                Value::Null => json!([]),
                Value::Array(a) => Value::Array(a),
                _ => return Err("Args must be a JSON array.".into()),
            };
            let env = match parse(&form.env, "env")? {
                Value::Null => json!({}),
                Value::Object(o) => {
                    for (k, v) in &o {
                        if !v.is_string() {
                            return Err(format!("Env value for {k} must be a string."));
                        }
                    }
                    Value::Object(o)
                }
                _ => return Err("Env must be a JSON object.".into()),
            };
            json!({
                "command": form.command, "args": args, "env": env,
                "disabled": form.disabled, "trusted": trusted
            })
        } else {
            let headers = match parse(&form.headers, "headers")? {
                Value::Null => json!({}),
                Value::Object(o) => {
                    for (k, v) in &o {
                        if !v.is_string() {
                            return Err(format!("Header value for {k} must be a string."));
                        }
                    }
                    Value::Object(o)
                }
                _ => return Err("Headers must be a JSON object.".into()),
            };
            json!({
                "url": form.url, "headers": headers,
                "disabled": form.disabled, "trusted": trusted
            })
        };
        if form.edit {
            if let Some(old) = self.cfg.mcp_servers.get(&name).cloned() {
                // Prefilled secrets came back masked: restore the stored ones.
                if let (Some(old_env), Some(new_env)) = (
                    old.get("env").and_then(Value::as_object),
                    server.get("env").and_then(Value::as_object),
                ) {
                    let restored = forms::unmask_vals(new_env, Some(old_env));
                    server
                        .as_object_mut()
                        .expect("server object")
                        .insert("env".into(), Value::Object(restored));
                }
                if let (Some(old_h), Some(new_h)) = (
                    old.get("headers").and_then(Value::as_object),
                    server.get("headers").and_then(Value::as_object),
                ) {
                    let restored = forms::unmask_vals(new_h, Some(old_h));
                    server
                        .as_object_mut()
                        .expect("server object")
                        .insert("headers".into(), Value::Object(restored));
                }
            }
        }
        let mut servers = self.cfg.mcp_servers.clone();
        servers.insert(name.clone(), server);
        let mut patch = serde_json::Map::new();
        patch.insert(
            "mcpServers".into(),
            serde_json::to_value(&servers).unwrap_or_default(),
        );
        self.save_patch(patch);
        if self.st.err.is_none() {
            self.request_mcp();
        }
        Ok(())
    }

    fn mcp_row(&mut self, ui: &mut egui::Ui, name: &str, raw: &Value) {
        let status = self
            .st
            .mcp_status
            .as_ref()
            .and_then(|m| m.get(name))
            .cloned();
        let stdio = raw.get("command").is_some();
        let disabled = raw
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let trusted = raw.get("trusted").and_then(Value::as_bool).unwrap_or(false);

        egui::Frame::NONE
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(10)
            .inner_margin(6.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(name);
                    ui.weak(if stdio { "stdio" } else { "http" });
                    let (text, color) = match status.as_ref().map(|s| s.state) {
                        Some(oc_core::mcp::McpState::Connected) => (
                            format!(
                                "connected ({} tools)",
                                status.as_ref().map_or(0, |s| s.tools.len())
                            ),
                            pal(ui).ok,
                        ),
                        Some(oc_core::mcp::McpState::Error) => ("error".to_string(), pal(ui).err),
                        Some(oc_core::mcp::McpState::Disabled) => {
                            ("disabled".to_string(), pal(ui).warn)
                        }
                        None => ("\u{2014}".to_string(), pal(ui).muted),
                    };
                    ui.colored_label(color, text);
                    if let Some(e) = status.as_ref().and_then(|s| s.error.clone()) {
                        ui.weak(e);
                    }
                });

                if let Some(s) = &status {
                    if !s.tools.is_empty() {
                        ui.collapsing(format!("Tools ({})", s.tools.len()), |ui| {
                            for t in &s.tools {
                                ui.monospace(format!(
                                    "{}{}",
                                    t.name,
                                    if t.read_only { "  (read-only)" } else { "" }
                                ));
                            }
                        });
                    }
                }

                let mut patch: Option<serde_json::Map<String, Value>> = None;
                let mut reconnect = false;
                let mut edit = false;
                let mut remove = false;
                ui.horizontal_wrapped(|ui| {
                    let mut t = trusted;
                    if ui
                        .checkbox(&mut t, "trust read-only hints")
                        .on_hover_text(
                            "Honor this server's read-only hints to skip write approval. Only for \
                             servers you trust.",
                        )
                        .changed()
                    {
                        patch = Some(self.mcp_flag(name, raw, "trusted", t));
                    }
                    let mut d = disabled;
                    let d_label = if d { "disabled" } else { "enabled" };
                    if ui.checkbox(&mut d, d_label).changed() {
                        patch = Some(self.mcp_flag(name, raw, "disabled", d));
                    }
                    if ui.button("Reconnect").clicked() {
                        reconnect = true;
                    }
                    if ui.button("Edit").clicked() {
                        edit = true;
                    }
                    if ui.button("Remove").clicked() {
                        remove = true;
                    }
                });
                if let Some(p) = patch {
                    self.save_patch(p);
                }
                if reconnect {
                    self.engine.send(Cmd::Mcp {
                        reconnect: Some(name.to_string()),
                    });
                }
                if edit {
                    self.st.mcp_form = Some(prefill_form(name, raw));
                }
                if remove {
                    let mut servers = self.cfg.mcp_servers.clone();
                    servers.shift_remove(name);
                    let mut patch = serde_json::Map::new();
                    patch.insert(
                        "mcpServers".into(),
                        serde_json::to_value(&servers).unwrap_or_default(),
                    );
                    self.save_patch(patch);
                    if self.st.err.is_none() {
                        self.request_mcp();
                    }
                }
            });
    }

    /// One flag on one server, as a whole-record patch.
    fn mcp_flag(
        &self,
        name: &str,
        raw: &Value,
        flag: &str,
        value: bool,
    ) -> serde_json::Map<String, Value> {
        let mut server = raw.clone();
        server
            .as_object_mut()
            .expect("server object")
            .insert(flag.into(), json!(value));
        let mut servers = self.cfg.mcp_servers.clone();
        servers.insert(name.to_string(), server);
        let mut patch = serde_json::Map::new();
        patch.insert(
            "mcpServers".into(),
            serde_json::to_value(&servers).unwrap_or_default(),
        );
        patch
    }

    // ---------------------------------------------------------- plugins

    fn tab_plugins(&mut self, ui: &mut egui::Ui) {
        ui.heading("Plugins");
        ui.label(
            RichText::new(
                "Claude Code plugins: skills, commands, hooks, agents and MCP servers in one \
                 package. New plugins install disabled; enabling one lets its hooks and MCP \
                 servers run commands on your computer.",
            )
            .weak(),
        );
        if let Some(e) = self.st.plugin_err.clone() {
            ui.colored_label(pal(ui).err, e);
        }
        ui.add_space(4.0);
        theme::section(ui, "Installed");
        let data = self.st.plugins.clone();
        let Some(data) = data else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak(if self.st.plugin_busy.is_some() {
                    "Loading\u{2026}"
                } else {
                    "Open again to load plugins."
                });
            });
            return;
        };
        if data.installed.is_empty() {
            ui.label(RichText::new("(none)").weak());
        }
        for p in &data.installed {
            self.installed_row(ui, p);
        }

        ui.add_space(8.0);
        theme::section(ui, "Marketplaces");
        ui.add(
            egui::TextEdit::singleline(&mut self.st.plugin_q)
                .hint_text("Search plugins")
                .desired_width(f32::INFINITY),
        );
        for m in &data.marketplaces {
            self.marketplace_row(ui, m);
        }

        ui.add_space(6.0);
        let mut add = false;
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.st.plugin_src)
                    .hint_text("owner/repo, https git URL, or a local plugin folder")
                    .desired_width(460.0),
            );
            ui.add_enabled_ui(self.st.plugin_busy.is_none(), |ui| {
                if ui.button("Add").clicked() {
                    add = true;
                }
            });
        });
        if add {
            self.plugin_add_source();
        }
        if let Some(b) = &self.st.plugin_busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak(b);
            });
        }
    }

    fn installed_row(&mut self, ui: &mut egui::Ui, p: &InstalledRow) {
        let mut toggle = false;
        let mut uninstall = false;
        let mut expand = false;
        egui::Frame::NONE
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(10)
            .inner_margin(6.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(
                            self.st.plugin_open.as_deref() == Some(p.id.as_str()),
                            &p.id,
                        )
                        .clicked()
                    {
                        expand = true;
                    }
                    if let Some(v) = &p.version {
                        ui.weak(format!("v{v}"));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                self.st.plugin_busy.is_none(),
                                egui::Button::new("Uninstall"),
                            )
                            .clicked()
                        {
                            uninstall = true;
                        }
                        if p.compatible {
                            let mut on = p.enabled;
                            if ui
                                .add_enabled(
                                    self.st.plugin_busy.is_none(),
                                    egui::Checkbox::new(&mut on, "Enabled"),
                                )
                                .changed()
                            {
                                toggle = true;
                            }
                        } else {
                            ui.weak("Not compatible");
                        }
                    });
                });
                match &p.error {
                    Some(e) => {
                        ui.colored_label(pal(ui).err, e);
                    }
                    None => {
                        ui.label(
                            RichText::new(format!(
                                "{} \u{b7} {} skill folder(s) \u{b7} {} agent(s) \u{b7} {} hook(s) \
                                 \u{b7} {} MCP server(s)",
                                p.description.clone().unwrap_or_default(),
                                p.skills,
                                p.agents,
                                p.hooks.len(),
                                p.mcp.len()
                            ))
                            .weak(),
                        );
                    }
                }
                if !p.ignored.is_empty() {
                    ui.label(
                        RichText::new(format!(
                            "Not supported in OpenClaude (ignored): {}",
                            p.ignored.join(", ")
                        ))
                        .weak(),
                    );
                }
                if self.st.plugin_open.as_deref() == Some(p.id.as_str()) {
                    ui.monospace(format!("skills: {}", p.skills));
                    ui.monospace(format!("agents (#78): {}", p.agents));
                    for h in &p.hooks {
                        ui.monospace(format!("hook  {h}"));
                    }
                    for m in &p.mcp {
                        ui.monospace(format!("mcp   {m}"));
                    }
                }
            });
        if expand {
            self.st.plugin_open = if self.st.plugin_open.as_deref() == Some(p.id.as_str()) {
                None
            } else {
                Some(p.id.clone())
            };
        }
        if toggle {
            if p.enabled {
                self.plugin_action(
                    &format!("disable {}", p.id),
                    |id| plugins::set_plugin_enabled(id, false),
                    &p.id,
                );
            } else if self.confirm_plugin(p) {
                self.plugin_action(
                    &format!("enable {}", p.id),
                    |id| plugins::set_plugin_enabled(id, true),
                    &p.id,
                );
            }
        }
        if uninstall {
            let ok = rfd::MessageDialog::new()
                .set_title("Uninstall plugin")
                .set_description(format!(
                    "Uninstall {}?\n\nIts folder is deleted from the app data folder.",
                    p.id
                ))
                .set_buttons(rfd::MessageButtons::OkCancel)
                .show()
                == rfd::MessageDialogResult::Ok;
            if ok {
                let id = p.id.clone();
                self.plugin_action(
                    &format!("uninstall {id}"),
                    |id| plugins::uninstall_plugin(id, true),
                    &id,
                );
            }
        }
    }

    /// A fast, synchronous plugin action; the result shows as an inline error
    /// (enable/disable/uninstall touch config + files only).
    fn plugin_action<F>(&mut self, label: &str, f: F, id: &str)
    where
        F: FnOnce(&str) -> Result<(), String>,
    {
        self.st.plugin_busy = Some(label.to_string());
        match f(id) {
            Ok(()) => {
                self.st.plugin_err = None;
                self.st.plugin_busy = None;
                self.request_plugins();
            }
            Err(e) => {
                self.st.plugin_err = Some(e);
                self.st.plugin_busy = None;
                self.request_plugins();
            }
        }
    }

    fn marketplace_row(&mut self, ui: &mut egui::Ui, m: &MarketRow) {
        let open = self.st.mkt_open.as_deref() == Some(m.name.as_str());
        let q = self.st.plugin_q.to_lowercase();
        let mut refresh = false;
        ui.horizontal(|ui| {
            if ui
                .selectable_label(open, format!("\u{25be} {}", m.name))
                .clicked()
            {
                self.st.mkt_open = if open { None } else { Some(m.name.clone()) };
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if m.error.is_some() {
                    ui.weak("error");
                } else if m.cached {
                    ui.weak(format!("{} plugins", m.plugins.len()));
                } else {
                    ui.weak("not downloaded");
                }
            });
        });
        if !open {
            return;
        }
        ui.horizontal(|ui| {
            ui.monospace(&m.source);
            if ui
                .add_enabled(
                    self.st.plugin_busy.is_none(),
                    egui::Button::new(if m.cached {
                        "Refresh"
                    } else {
                        "Download catalog"
                    }),
                )
                .clicked()
            {
                refresh = true;
            }
        });
        if let Some(e) = &m.error {
            ui.colored_label(pal(ui).err, e);
        }
        if refresh {
            let source = m.source.clone();
            self.st.plugin_busy = Some(format!("Updating {}", m.name));
            let tx = self.bg_tx.clone();
            std::thread::spawn(move || {
                // Re-adding the same source is the refresh path (clone + swap).
                let r = plugins::add_marketplace(&source).map(|_| ());
                let _ = tx.send(Bg::Plugins(r.and_then(|_| load_plugin_data())));
            });
        }
        for p in &m.plugins {
            if !q.is_empty()
                && !format!("{}{}", p.name, p.description)
                    .to_lowercase()
                    .contains(&q)
            {
                continue;
            }
            let mut install = false;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.strong(&p.name);
                    ui.weak(&p.description);
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if p.installed {
                        ui.weak("Installed");
                    } else if !p.supported {
                        ui.weak("Unsupported source");
                    } else if ui
                        .add_enabled(self.st.plugin_busy.is_none(), egui::Button::new("Install"))
                        .clicked()
                    {
                        install = true;
                    }
                });
            });
            if install {
                let mkt = m.name.clone();
                let name = p.name.clone();
                self.st.plugin_busy = Some(format!("Installing {name}"));
                let tx = self.bg_tx.clone();
                std::thread::spawn(move || {
                    let r = plugins::install_plugin(&mkt, &name).map(|_| ());
                    let _ = tx.send(Bg::Plugins(r.and_then(|_| load_plugin_data())));
                });
            }
        }
    }

    fn plugin_add_source(&mut self) {
        let src = self.st.plugin_src.trim().to_string();
        if src.is_empty() || self.st.plugin_busy.is_some() {
            return;
        }
        self.st.plugin_src.clear();
        self.st.plugin_busy = Some("Adding\u{2026}".into());
        let tx = self.bg_tx.clone();
        // Same routing as the TS form: a local folder installs in place, an
        // owner/repo (or https URL) is added as a marketplace.
        let local = {
            let lower = src.to_lowercase();
            (lower.starts_with("./")
                || lower.starts_with("../")
                || lower.starts_with('/')
                || lower.starts_with('.')
                || (lower.len() > 1 && lower.as_bytes()[1] == b':'))
                && !lower.ends_with(".git")
        };
        std::thread::spawn(move || {
            let r = if local {
                plugins::install_local(std::path::Path::new(&src)).map(|_| ())
            } else {
                plugins::add_marketplace(&src).map(|_| ())
            };
            let _ = tx.send(Bg::Plugins(r.and_then(|_| load_plugin_data())));
        });
    }

    // ---------------------------------------------------------- general

    fn tab_general(&mut self, ui: &mut egui::Ui) {
        ui.heading("General");

        theme::section(ui, "Workspace");
        ui.horizontal(|ui| {
            ui.monospace(self.cfg.workspace.clone());
            if ui.button("Choose folder\u{2026}").clicked() {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    let mut patch = serde_json::Map::new();
                    patch.insert(
                        "workspace".into(),
                        Value::String(dir.to_string_lossy().into_owned()),
                    );
                    self.save_patch(patch);
                }
            }
        });
        ui.label(
            RichText::new(
                "New chats start in this folder; existing chats keep their own. Your home folder \
                 or a drive root is too broad to work in.",
            )
            .weak(),
        );

        ui.add_space(8.0);
        theme::section(ui, "Long-term memory");
        let mut mem = self.cfg.memory.unwrap_or(true);
        if ui
            .checkbox(&mut mem, "Save and recall memories across chats")
            .changed()
        {
            let mut patch = serde_json::Map::new();
            patch.insert("memory".into(), json!(mem));
            self.save_patch(patch);
        }
        ui.label(
            RichText::new(
                "Memories are saved from compacted chats, or when you ask to remember something.",
            )
            .weak(),
        );

        ui.add_space(8.0);
        theme::section(ui, "Web search");
        let mut search = self.cfg.search;
        let mut changed = false;
        egui::ComboBox::from_id_salt("set_search")
            .selected_text(search_label(search))
            .show_ui(ui, |ui| {
                for s in [
                    SearchProvider::Auto,
                    SearchProvider::Brave,
                    SearchProvider::Tavily,
                    SearchProvider::Duckduckgo,
                ] {
                    changed |= ui
                        .selectable_value(&mut search, s, search_label(s))
                        .clicked();
                }
            });
        if changed {
            let mut patch = serde_json::Map::new();
            patch.insert("search".into(), Value::String(search.as_str().into()));
            self.save_patch(patch);
        }
        ui.label(
            RichText::new(
                "Add Brave or Tavily keys under Providers & keys. DuckDuckGo is always the \
                 fallback.",
            )
            .weak(),
        );

        ui.add_space(8.0);
        theme::section(ui, "Startup");
        let mut autostart = crate::shell::autostart::enabled();
        if ui
            .checkbox(&mut autostart, "Start OpenClaude when I sign in")
            .changed()
        {
            crate::shell::autostart::set(autostart);
        }
        ui.label(
            RichText::new("Adds OpenClaude to Windows startup; the window opens at sign-in.")
                .weak(),
        );

        ui.add_space(8.0);
        theme::section(ui, "Appearance");
        let now = self.cfg.theme.clone().unwrap_or_else(|| "system".into());
        ui.horizontal(|ui| {
            for (label, value) in [("System", "system"), ("Light", "light"), ("Dark", "dark")] {
                if ui.selectable_label(now == value, label).clicked() {
                    self.update_cfg(|c| c.theme = Some(value.into()));
                    theme::set_choice(ui.ctx(), Some(value));
                }
            }
        });

        ui.add_space(8.0);
        theme::section(ui, "Updates");
        let mut check = self.cfg.check_updates != Some(false);
        if ui.checkbox(&mut check, "Check for updates").changed() {
            self.update_cfg(|c| c.check_updates = Some(check));
        }
        ui.label(
            RichText::new(concat!(
                "This is version ",
                env!("OC_VERSION"),
                ". Asks GitHub once a day and shows a link; nothing is downloaded by itself.",
            ))
            .weak(),
        );

        ui.add_space(8.0);
        ui.label(
            RichText::new(
                "One home per setting: approval mode lives in Permissions, reasoning effort and \
                 the context window in Model, API keys in Providers & keys.",
            )
            .weak(),
        );
    }
}

// ---------------------------------------------------------------- helpers

fn effort_label(e: Effort) -> &'static str {
    match e {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::Xhigh => "xhigh",
        Effort::Max => "max",
    }
}

fn search_label(s: SearchProvider) -> &'static str {
    match s {
        SearchProvider::Auto => "Auto (first provider with a key, then DuckDuckGo)",
        SearchProvider::Brave => "Brave Search",
        SearchProvider::Tavily => "Tavily",
        SearchProvider::Duckduckgo => "DuckDuckGo (no key)",
    }
}

/// One add/remove row list (allowBash, denyRules, askRules, trusted
/// workspaces); the caller applies the action through `apply_list`.
fn str_list_ui(
    ui: &mut egui::Ui,
    title: &str,
    hint: &str,
    items: &[String],
    draft: &mut String,
    placeholder: &str,
) -> ListAction {
    ui.strong(title);
    ui.label(RichText::new(hint).weak());
    if items.is_empty() {
        ui.label(RichText::new("(none)").weak());
    }
    let mut action = ListAction::None;
    for (i, x) in items.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.monospace(x);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("\u{d7}").clicked() {
                    action = ListAction::Remove(i);
                }
            });
        });
    }
    if !placeholder.is_empty() {
        let mut add = false;
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(draft)
                    .desired_width(360.0)
                    .hint_text(placeholder),
            );
            if ui.button("Add").clicked() {
                add = true;
            }
        });
        if add {
            let v = draft.trim().to_string();
            if !v.is_empty() {
                *draft = String::new();
                action = ListAction::Add(v);
            }
        }
    }
    ui.add_space(6.0);
    action
}

/// The edit form for an existing server, secrets masked (TS masks `env` and
/// `headers` in the config response).
fn prefill_form(name: &str, raw: &Value) -> McpForm {
    let text = |f: &str| raw.get(f).and_then(Value::as_str).unwrap_or("").to_string();
    let json_of = |f: &str, mask_secrets: bool| -> String {
        match raw.get(f).and_then(Value::as_object) {
            None => String::new(),
            Some(m) => {
                let v = if mask_secrets {
                    Value::Object(forms::mask_vals(m))
                } else {
                    Value::Object(m.clone())
                };
                serde_json::to_string_pretty(&v).unwrap_or_default()
            }
        }
    };
    McpForm {
        name: name.to_string(),
        edit: true,
        stdio: raw.get("command").is_some(),
        command: text("command"),
        args: raw.get("args").map(|v| v.to_string()).unwrap_or_default(),
        env: json_of("env", true),
        url: text("url"),
        headers: json_of("headers", true),
        disabled: raw
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

/// Everything the plugins tab shows, read off disk (run on a background
/// thread: marketplace clones can take seconds). Port of `GET /api/plugins`.
pub fn load_plugin_data() -> Result<PluginData, String> {
    let c = config::load().map_err(|e| e.to_string())?;
    let mut installed = Vec::new();
    for (id, p) in &c.plugins {
        let enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        let path = p.get("path").and_then(Value::as_str).unwrap_or("");
        match plugins::read_plugin(std::path::Path::new(path), p.get("entry"), id) {
            Ok(r) => installed.push(InstalledRow {
                id: id.clone(),
                enabled,
                version: r.version,
                description: r.description,
                compatible: r.compatible,
                error: None,
                ignored: r.ignored,
                skills: r.skill_roots.len(),
                agents: r.agent_dirs.len(),
                hooks: r.hook_commands,
                mcp: r
                    .mcp_servers
                    .iter()
                    .map(|(k, s)| {
                        format!(
                            "{k}: {}",
                            s.get("url")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    let cmd =
                                        s.get("command").and_then(Value::as_str).unwrap_or("");
                                    let args: Vec<String> = s
                                        .get("args")
                                        .and_then(Value::as_array)
                                        .map(|a| {
                                            a.iter()
                                                .filter_map(Value::as_str)
                                                .map(str::to_string)
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    std::iter::once(cmd.to_string())
                                        .chain(args)
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                })
                        )
                    })
                    .collect(),
            }),
            Err(e) => installed.push(InstalledRow {
                id: id.clone(),
                enabled,
                error: Some(e),
                ..InstalledRow::default()
            }),
        }
    }

    let mut marketplaces = Vec::new();
    for name in c.marketplaces.keys() {
        match plugins::read_marketplace(&c, name) {
            Ok(m) => marketplaces.push(MarketRow {
                name: name.clone(),
                source: m.source,
                cached: m.cached,
                error: None,
                plugins: m
                    .plugins
                    .iter()
                    .map(|e| MarketPlugin {
                        name: e
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        description: e
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        supported: plugins::source_supported(e),
                        installed: c.plugins.contains_key(&format!(
                            "{}@{}",
                            e.get("name").and_then(Value::as_str).unwrap_or(""),
                            name
                        )),
                    })
                    .collect(),
            }),
            Err(e) => marketplaces.push(MarketRow {
                name: name.clone(),
                error: Some(e),
                ..MarketRow::default()
            }),
        }
    }
    Ok(PluginData {
        installed,
        marketplaces,
    })
}
