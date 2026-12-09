//! `lib/agents.ts` port (#78) — agent definitions: markdown + YAML
//! frontmatter (name, description, tools, model); the body is the subagent's
//! system prompt. Sources: enabled plugins' `agents/` dirs (namespaced
//! `<plugin>:`) plus the project's `.claude/agents/` for trusted workspaces
//! only.

use crate::config::Config;
use crate::hooks::trusted_workspace;
use crate::plugins;
use crate::skills::{fm_list, fm_str, parse_frontmatter};
use indexmap::IndexMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSource {
    Plugin,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDef {
    pub name: String,
    pub description: Option<String>,
    pub tools: Vec<String>,
    pub model: Option<String>,
    pub prompt: String,
    pub source: AgentSource,
}

fn scan(dir: &Path, source: AgentSource, prefix: Option<&str>) -> Vec<AgentDef> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let file_name = entry.file_name();
        if !file_name.to_string_lossy().ends_with(".md") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let (fm, body) = parse_frontmatter(&text);
        let fallback = file_name
            .to_string_lossy()
            .trim_end_matches(".md")
            .to_string();
        let base = fm_str(fm.get("name")).unwrap_or(fallback);
        let name = prefix.map(|p| format!("{p}:{base}")).unwrap_or(base);
        out.push(AgentDef {
            name,
            description: fm_str(fm.get("description")),
            tools: fm_list(fm.get("tools")),
            model: fm_str(fm.get("model")),
            prompt: body.trim().to_string(),
            source,
        });
    }
    out
}

/// Agent definitions from enabled plugins plus the project's
/// `.claude/agents` — trusted workspaces only (#78). Later entries win on
/// name clashes (the TS `Map.set` order).
pub fn list_agents(c: &Config) -> Vec<AgentDef> {
    let mut out: IndexMap<String, AgentDef> = IndexMap::new();
    for dir in plugins::plugin_layers(c).agents {
        for def in scan(&dir.dir, AgentSource::Plugin, Some(&dir.prefix)) {
            out.insert(def.name.clone(), def);
        }
    }
    if !c.workspace.is_empty() && trusted_workspace(&c.trusted_workspaces, &c.workspace) {
        let proj: PathBuf = Path::new(&c.workspace).join(".claude").join("agents");
        for def in scan(&proj, AgentSource::Project, None) {
            out.insert(def.name.clone(), def);
        }
    }
    out.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::path::Path;

    fn put(file: &Path, text: &str) {
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(file, text).expect("write");
    }

    /// Frontmatter parse, filename fallback and the prefix namespace.
    #[test]
    fn scan_parses_frontmatter_and_falls_back_to_the_filename() {
        let dir = tempfile::tempdir().expect("tempdir");
        put(
            &dir.path().join("helper.md"),
            "---\nname: helper\ndescription: helps\ntools: Read, Grep\nmodel: sonnet\n---\nYou are the helper.",
        );
        put(
            &dir.path().join("plain.md"),
            "---\ndescription: no name\n---\nPlain body.",
        );
        put(&dir.path().join("not-md.txt"), "ignored");
        put(&dir.path().join("empty.md"), "");

        let defs = scan(dir.path(), AgentSource::Plugin, Some("fx"));
        assert_eq!(defs.len(), 2, "{defs:?}");
        let helper = defs.iter().find(|a| a.name == "fx:helper").expect("helper");
        assert_eq!(helper.description.as_deref(), Some("helps"));
        assert_eq!(helper.model.as_deref(), Some("sonnet"));
        assert_eq!(helper.tools, vec!["Read".to_string(), "Grep".to_string()]);
        assert_eq!(helper.prompt, "You are the helper.");
        assert_eq!(helper.source, AgentSource::Plugin);
        assert_eq!(
            defs.iter()
                .find(|a| a.name == "fx:plain")
                .expect("plain")
                .prompt,
            "Plain body.",
            "missing name falls back to the filename"
        );
        // No frontmatter at all: the whole file is the prompt.
        put(&dir.path().join("bare.md"), "Just a prompt.");
        let defs = scan(dir.path(), AgentSource::Project, None);
        let bare = defs.iter().find(|a| a.name == "bare").expect("bare");
        assert_eq!(bare.prompt, "Just a prompt.");
        assert_eq!(bare.source, AgentSource::Project);
    }

    /// A missing agents dir contributes nothing (TS `.catch(() => [])`).
    #[test]
    fn scan_of_a_missing_dir_is_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(scan(&dir.path().join("nope"), AgentSource::Plugin, None).is_empty());
    }

    /// The project `.claude/agents` gate (#78): excluded when untrusted,
    /// present (unprefixed) when trusted.
    #[test]
    fn project_agents_need_exact_path_trust() {
        let ws = tempfile::tempdir().expect("ws");
        put(
            &ws.path().join(".claude").join("agents").join("probe.md"),
            "---\ndescription: project probe\n---\nProject body.",
        );
        let mut c = Config {
            workspace: ws.path().to_string_lossy().into_owned(),
            ..Config::default()
        };
        assert!(
            !list_agents(&c).iter().any(|a| a.name == "probe"),
            "untrusted workspace project agents must not load (#78)"
        );
        // The parent folder being trusted must not unlock this workspace.
        let parent = ws
            .path()
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        c.trusted_workspaces = vec![parent];
        assert!(!list_agents(&c).iter().any(|a| a.name == "probe"));
        c.trusted_workspaces = vec![ws.path().to_string_lossy().into_owned()];
        let trusted = list_agents(&c);
        let probe = trusted.iter().find(|a| a.name == "probe").expect("probe");
        assert_eq!(probe.prompt, "Project body.");
        assert_eq!(probe.source, AgentSource::Project);
    }
}
