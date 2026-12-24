//! First start: folder, then key, then model, one screen at a time.

use crate::app::{App, Bg};
use crate::engine::{self, ModelInfo};
use crate::logic;
use crate::theme::{self, pal};
use eframe::egui::{self, RichText};
use oc_core::config::{self, Config, Provider};

#[derive(Debug, PartialEq)]
pub enum SetupStep {
    Folder,
    Key,
    Model,
    Done,
}

pub fn setup_step(has_folder: bool, has_key: bool, has_model: bool) -> SetupStep {
    match () {
        _ if !has_folder => SetupStep::Folder,
        _ if !has_key => SetupStep::Key,
        _ if !has_model => SetupStep::Model,
        _ => SetupStep::Done,
    }
}

/// Some provider can be used: one has a key (search keys don't count), or
/// the chosen model runs locally.
pub fn has_key(c: &Config) -> bool {
    let chosen = c.model.split('/').next().unwrap_or("");
    config::all_providers(c).iter().any(|p| {
        let keyed = c
            .keys
            .get(&p.id)
            .is_some_and(|ks| ks.iter().any(|k| !k.is_empty()));
        keyed || (p.id == chosen && p.local == Some(true))
    })
}

#[derive(Default)]
pub struct Setup {
    skipped_folder: bool,
    skipped_key: bool,
    model_done: bool,
    /// The provider picked on the key screen; `None` follows the suggestion.
    provider: Option<String>,
    key: String,
    model_q: String,
    /// Counts tests, so a late answer to an edited key is ignored.
    test: u64,
    testing: bool,
    error: Option<String>,
    /// Local servers that answered, with what they serve.
    local: Vec<(String, Vec<ModelInfo>)>,
    /// The connected provider's models, for the last screen.
    models: Vec<ModelInfo>,
}

pub enum SetupMsg {
    LocalServer(String, Vec<ModelInfo>),
    Tested(u64, Result<Vec<ModelInfo>, String>),
}

/// Load a provider's models on a thread of their own.
fn load_models(
    cfg: Config,
    p: Provider,
    key: Option<String>,
    done: impl FnOnce(Result<Vec<ModelInfo>, String>) + Send + 'static,
) {
    std::thread::spawn(move || {
        let run = async {
            let http = reqwest::Client::new();
            // OpenRouter lists its models to anyone; this address wants a
            // real key.
            if let (Some(key), "open_router") = (&key, p.id.as_str()) {
                let url = format!("{}/key", p.base_url.trim_end_matches('/'));
                let req = http.get(url).bearer_auth(key);
                let req = req.timeout(std::time::Duration::from_secs(8));
                let r = req.send().await.map_err(|e| e.to_string())?;
                if !r.status().is_success() {
                    return Err(format!("HTTP {}", r.status()));
                }
            }
            let mut sizes = Default::default();
            engine::provider_models(&cfg, &http, &p, key.as_deref(), &mut sizes).await
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        done(
            rt.map_err(|e| e.to_string())
                .and_then(|rt| rt.block_on(run)),
        );
    });
}

impl App {
    /// Start the guided setup when there is no folder or no way to reach a
    /// model. Anyone with both never sees it.
    pub fn begin_setup(&mut self) {
        let ready = has_key(&self.cfg);
        if ready && !self.needs_workspace() {
            return;
        }
        self.setup = Some(Setup {
            model_done: ready,
            ..Setup::default()
        });
        if ready {
            return;
        }
        for p in config::all_providers(&self.cfg) {
            if p.local != Some(true) {
                continue;
            }
            let (tx, ctx, id) = (self.bg_tx.clone(), self.ctx.clone(), p.id.clone());
            load_models(self.cfg.clone(), p, None, move |r| {
                if let Ok(models) = r {
                    let _ = tx.send(Bg::Setup(SetupMsg::LocalServer(id, models)));
                    ctx.request_repaint();
                }
            });
        }
    }

    pub fn on_setup(&mut self, msg: SetupMsg) {
        let Some(s) = &mut self.setup else {
            return;
        };
        match msg {
            SetupMsg::LocalServer(id, models) => s.local.push((id, models)),
            SetupMsg::Tested(test, result) if test == s.test && s.testing => {
                s.testing = false;
                match result {
                    Ok(models) => {
                        let (_, p) = self.choices();
                        self.connect(p, models);
                    }
                    Err(e) => s.error = Some(e),
                }
            }
            SetupMsg::Tested(..) => {}
        }
    }

    /// Draw the current setup screen; false when there is none to draw.
    pub fn setup_screen(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(s) = &self.setup else {
            return false;
        };
        let step = setup_step(
            !self.needs_workspace() || s.skipped_folder,
            has_key(&self.cfg) || s.skipped_key,
            s.model_done,
        );
        if step == SetupStep::Done {
            self.setup = None;
            self.cur_mut().note = None;
            self.cur_mut().workspace = self.cfg.workspace.clone();
            self.cur_mut().folder_problem = self.missing_folder();
            self.focus_composer = true;
            return false;
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(ui.available_height() * 0.16);
            let (title, about) = match step {
                SetupStep::Folder => (
                    "Welcome to OpenClaude",
                    "Choose the project folder to work in. It only touches files inside it.",
                ),
                SetupStep::Key => ("Connect a model", "Keys are stored on this computer only."),
                _ => ("Choose a model", "You can change it at any time."),
            };
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(title).font(theme::serif(32.0)));
                ui.add_space(8.0);
                ui.weak(about);
            });
            ui.add_space(18.0);
            theme::column(ui, 420.0, |ui| match step {
                SetupStep::Folder => self.folder_step(ui),
                SetupStep::Key => self.key_step(ui),
                _ => self.model_step(ui),
            });
        });
        true
    }

    fn folder_step(&mut self, ui: &mut egui::Ui) {
        let mut skip = false;
        ui.vertical_centered(|ui| {
            if !self.cfg.workspace.is_empty() {
                ui.weak(format!(
                    "{} can't be used: it is missing, or too broad to work in.",
                    self.cfg.workspace
                ));
            }
            if let Some(n) = &self.cur().note {
                ui.colored_label(pal(ui).warn, n);
            }
            if theme::primary_button(ui, "Choose folder\u{2026}").clicked() {
                self.pick_workspace();
            }
            ui.add_space(8.0);
            skip = skip_button(ui);
        });
        if let (true, Some(s)) = (skip, &mut self.setup) {
            s.skipped_folder = true;
            self.cur_mut().note = None;
        }
    }

    /// The providers to offer, running local ones first, and the one shown.
    fn choices(&self) -> (Vec<Provider>, Provider) {
        let s = self.setup.as_ref().expect("in setup");
        let mut all = config::all_providers(&self.cfg);
        let running = |p: &Provider| s.local.iter().any(|(id, _)| *id == p.id);
        all.sort_by_key(|p| !running(p));
        let chosen = self.cfg.model.split('/').next().unwrap_or("");
        let want = s.provider.as_deref();
        let shown = want
            .and_then(|id| all.iter().find(|p| p.id == id))
            .or_else(|| all.iter().find(|p| running(p)))
            .or_else(|| all.iter().find(|p| p.id == chosen))
            .unwrap_or(&all[0])
            .clone();
        (all, shown)
    }

    fn key_step(&mut self, ui: &mut egui::Ui) {
        let (all, p) = self.choices();
        let local = p.local == Some(true);
        let Some(s) = &mut self.setup else {
            return;
        };
        let mut pick = p.id.clone();
        egui::ComboBox::from_id_salt("setup_provider")
            .selected_text(&p.name)
            .width(ui.available_width())
            .height(260.0)
            .show_ui(ui, |ui| {
                for q in &all {
                    ui.selectable_value(&mut pick, q.id.clone(), &q.name);
                }
            });
        let mut changed = pick != p.id;
        if changed {
            s.provider = Some(pick);
            s.key.clear();
        }
        ui.add_space(6.0);
        let mut enter = false;
        if local {
            let up = s.local.iter().any(|(id, _)| *id == p.id);
            ui.weak(if up {
                "Running on this computer. No key needed."
            } else {
                "Runs on this computer and needs no key. Start it, then continue."
            });
        } else {
            if let Some(url) = &p.keys_url {
                ui.hyperlink_to("Get a key", url);
            }
            let field = ui.add(
                egui::TextEdit::singleline(&mut s.key)
                    .password(true)
                    .hint_text(format!("Paste your {} key", p.name))
                    .margin(egui::Margin::symmetric(10, 7))
                    .desired_width(f32::INFINITY),
            );
            if field.changed() {
                // A server answering later must not switch the screen away.
                s.provider = Some(p.id.clone());
                changed = true;
            }
            enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        }
        if changed {
            // A test under way was for something else.
            s.test += 1;
            s.testing = false;
            s.error = None;
        }
        let ready = !s.testing && (local || !s.key.trim().is_empty());
        let (mut test, mut anyway, mut skip) = (false, false, false);
        if let Some(e) = &s.error {
            ui.add_space(6.0);
            ui.colored_label(pal(ui).err, format!("Couldn't load models: {e}"));
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_enabled_ui(ready, |ui| {
                test = theme::primary_button(ui, "Continue").clicked();
            });
            if s.error.is_some() {
                anyway = ui.button("Save anyway").clicked();
            }
            if s.testing {
                ui.add(egui::Spinner::new().size(15.0).color(pal(ui).accent));
                ui.weak("Checking\u{2026}");
            }
            skip = skip_button(ui);
        });
        if skip {
            s.skipped_key = true;
            s.model_done = true; // nothing to list without a provider
        }
        if anyway {
            self.connect(p, Vec::new());
        } else if ready && (test || enter) {
            self.test_provider(p);
        }
    }

    fn test_provider(&mut self, p: Provider) {
        let Some(s) = &mut self.setup else {
            return;
        };
        s.provider = Some(p.id.clone());
        s.error = None;
        if let Some((_, models)) = s.local.iter().find(|(id, _)| *id == p.id) {
            let models = models.clone();
            self.connect(p, models);
            return;
        }
        s.test += 1;
        s.testing = true;
        let key = (p.local != Some(true)).then(|| s.key.trim().to_string());
        let (tx, ctx, test) = (self.bg_tx.clone(), self.ctx.clone(), s.test);
        load_models(self.cfg.clone(), p, key, move |r| {
            let _ = tx.send(Bg::Setup(SetupMsg::Tested(test, r)));
            ctx.request_repaint();
        });
    }

    /// Keep the key and move the chosen model to this provider.
    fn connect(&mut self, p: Provider, models: Vec<ModelInfo>) {
        let Some(s) = &self.setup else {
            return;
        };
        let key = s.key.trim().to_string();
        let example = models.iter().any(|m| m.id == p.example);
        let model = match models.first() {
            Some(first) if !example => first.id.clone(),
            _ => p.example.clone(),
        };
        let saved = self.update_cfg(|c| {
            if p.local != Some(true) && !key.is_empty() {
                c.keys.entry(p.id.clone()).or_default().push(key);
            }
            if !c.model.starts_with(&format!("{}/", p.id)) {
                c.model = model;
            }
        });
        if !saved {
            let why = self.cur_mut().note.take();
            if let Some(s) = &mut self.setup {
                s.error = why;
            }
            return;
        }
        if let Some(s) = &mut self.setup {
            s.key.clear();
            s.models = models;
        }
        self.reset_models();
    }

    fn model_step(&mut self, ui: &mut egui::Ui) {
        let current = self.cfg.model.clone();
        let Some(s) = &mut self.setup else {
            return;
        };
        let mut pick = None;
        if s.models.is_empty() {
            ui.vertical_centered(|ui| {
                ui.weak(format!(
                    "No list to choose from. You'll start with {current}."
                ));
            });
        } else {
            ui.add(
                egui::TextEdit::singleline(&mut s.model_q)
                    .hint_text("Search models")
                    .margin(egui::Margin::symmetric(10, 7))
                    .desired_width(f32::INFINITY),
            );
            let q = s.model_q.trim().to_lowercase();
            let hits: Vec<&ModelInfo> = s
                .models
                .iter()
                .filter(|m| m.id.to_lowercase().contains(&q))
                .collect();
            let height = (ui.available_height() - 50.0).max(90.0);
            // Only the rows in view: some providers list hundreds.
            egui::ScrollArea::vertical().max_height(height).show_rows(
                ui,
                30.0,
                hits.len(),
                |ui, rows| {
                    for m in &hits[rows] {
                        let title = logic::short_model(&m.id);
                        if theme::menu_item(ui, title, "", m.id == current) {
                            pick = Some(m.id.clone());
                        }
                    }
                },
            );
        }
        ui.add_space(8.0);
        let mut done = false;
        ui.vertical_centered(|ui| {
            done = if s.models.is_empty() {
                theme::primary_button(ui, "Continue").clicked()
            } else {
                skip_button(ui)
            };
        });
        s.model_done = done || pick.is_some();
        if let Some(id) = pick {
            self.set_model(id);
        }
    }
}

fn skip_button(ui: &mut egui::Ui) -> bool {
    let text = RichText::new("Skip").weak();
    ui.add(egui::Button::new(text).frame(false)).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_step_order() {
        use SetupStep::*;
        assert_eq!(setup_step(false, false, false), Folder);
        assert_eq!(setup_step(false, true, true), Folder);
        assert_eq!(setup_step(true, false, false), Key);
        assert_eq!(setup_step(true, false, true), Key);
        assert_eq!(setup_step(true, true, false), Model);
        assert_eq!(setup_step(true, true, true), Done);
    }

    #[test]
    fn a_local_provider_counts_as_having_a_key() {
        let mut c = oc_core::config::Config::default();
        assert!(!has_key(&c));
        c.keys.insert("brave".into(), vec!["search-only".into()]);
        assert!(!has_key(&c), "a search key can't run a chat");
        c.model = "ollama/qwen2.5".into();
        assert!(has_key(&c));
        c.model = oc_core::config::Config::default().model;
        c.keys.insert("groq".into(), vec!["gsk".into()]);
        assert!(has_key(&c), "another provider's key still means set up");
    }
}
