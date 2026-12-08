//! `lib/commands.ts` port — the built-in slash-command list, `/name args`
//! parsing, and the verbatim rolling-summary prompt (`PROMPTS.compact`).
//!
//! Custom `.claude/commands/*.md` files and skills-as-commands come from
//! `skills::list_skills` (roots of kind `Commands`); `slash_commands` merges
//! the three for a CLI listing (the GUI slash menu is P4).

use crate::config::Config;
use crate::skills::{list_skills, RootKind};
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub args: Option<String>,
    pub desc: String,
    /// A skill behind the command (user-invocable skills double as commands).
    pub skill: bool,
    pub source: Option<String>,
}

/// Server-side prompts. (/init and /review are bundled skills in skills/.)
pub const COMPACT_PROMPT: &str = r#"You maintain the running summary of a long coding-agent conversation so work can continue after older messages are dropped.
Merge <previous_summary> (if any) with the new <conversation> into ONE updated summary. Keep every still-relevant item from the previous summary; drop only what was superseded.
Use exactly these markdown sections, terse bullets, no preamble:
## Goal
## Decisions
## Files changed
## Current state
## Open TODOs
## Key facts (paths, ids, commands, URLs, versions)
## User preferences
Then a line containing only FACTS: followed by up to 8 durable facts worth remembering in future chats, one per line as "- [fact|decision|preference|todo] text". Write "FACTS:" with nothing after it if there are none."#;

/// The `COMMANDS` list, verbatim from lib/commands.ts.
pub fn builtin_commands() -> Vec<Command> {
    let cmd = |name: &str, args: Option<&str>, desc: &str| Command {
        name: name.to_string(),
        args: args.map(str::to_string),
        desc: desc.to_string(),
        skill: false,
        source: Some("builtin".to_string()),
    };
    vec![
        cmd("plan", None, "Plan mode: read-only, then propose a plan"),
        cmd("auto", None, "Auto-edit mode: edits without asking"),
        cmd("ask", None, "Ask before every edit"),
        cmd("model", Some("<provider/model>"), "Switch model"),
        cmd(
            "effort",
            Some("low|medium|high|xhigh|max"),
            "Set reasoning effort",
        ),
        cmd("clear", None, "Start a new conversation"),
        cmd("resume", None, "Open a previous conversation"),
        cmd("rename", Some("<title>"), "Rename this conversation"),
        cmd(
            "compact",
            None,
            "Summarize older messages now to free context",
        ),
        cmd("context", None, "Show how full the context window is"),
        cmd(
            "memory",
            Some("[query | forget <id>]"),
            "List or search long-term memory",
        ),
        cmd("cost", None, "Tokens used in this conversation"),
        cmd("mcp", None, "MCP server status"),
        cmd(
            "plugin",
            None,
            "Installed plugins (manage in Settings → Plugins)",
        ),
        cmd("tasks", None, "Background jobs"),
        cmd("schedule", None, "Scheduled prompts"),
        cmd(
            "permissions",
            Some("[add|remove <bash prefix>]"),
            "Bash commands that skip approval",
        ),
        cmd(
            "trust",
            None,
            "Run this workspace's .claude/settings.json hooks",
        ),
        cmd("help", None, "List commands"),
    ]
}

/// `/name args…` → the command and its trimmed argument, or None.
pub fn parse_command(text: &str, all: &[Command]) -> Option<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^/(\S+)\s*([\s\S]*)$").expect("valid regex"));
    let caps = re.captures(text.trim())?;
    let name = caps[1].to_string();
    let cmd = all.iter().find(|c| c.name == name)?;
    Some((cmd.name.clone(), caps[2].trim().to_string()))
}

/// Custom `.claude/commands/*.md` (project + user roots) as commands.
fn custom_commands(c: &Config) -> Vec<Command> {
    list_skills(c)
        .into_iter()
        .filter(|s| s.kind == RootKind::Commands)
        .map(|s| Command {
            name: s.name.clone(),
            args: s.arg_hint.clone(),
            desc: s.description.clone(),
            skill: false,
            source: Some(format!("{:?}", s.source).to_lowercase()),
        })
        .collect()
}

/// Skills listed as commands (CLI-side listing; the GUI slash menu is P4).
fn skill_commands(c: &Config) -> Vec<Command> {
    list_skills(c)
        .into_iter()
        .filter(|s| s.kind == RootKind::Skills && s.user)
        .map(|s| Command {
            name: s.name.clone(),
            args: s.arg_hint.clone(),
            desc: s.description.clone(),
            skill: true,
            source: Some(format!("{:?}", s.source).to_lowercase()),
        })
        .collect()
}

/// Everything a slash menu would offer: built-ins, custom command files,
/// user-invocable skills.
pub fn slash_commands(c: &Config) -> Vec<Command> {
    let mut out = builtin_commands();
    out.extend(custom_commands(c));
    out.extend(skill_commands(c));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;

    /// check-context / commands: the compact prompt keeps its shape (the
    /// summarizer prompt is asserted verbatim in context tests too).
    #[test]
    fn compact_prompt_shape() {
        assert!(COMPACT_PROMPT.contains("## Goal"));
        assert!(COMPACT_PROMPT.contains("FACTS:"));
        assert!(COMPACT_PROMPT.contains("<previous_summary>"));
        assert!(COMPACT_PROMPT.contains("<conversation>"));
        assert!(COMPACT_PROMPT.contains("- [fact|decision|preference|todo] text"));
        assert!(COMPACT_PROMPT.starts_with("You maintain the running summary"));
    }

    /// `parseCommand`: slash name + args, unknown commands stay None.
    #[test]
    fn parse_slash_commands() {
        let all = builtin_commands();
        assert_eq!(builtin_commands().len(), 19);
        assert_eq!(
            parse_command("/model open_router/x", &all),
            Some(("model".into(), "open_router/x".into()))
        );
        assert_eq!(
            parse_command("  /compact  ", &all),
            Some(("compact".into(), String::new()))
        );
        assert_eq!(
            parse_command("/rename multi\nline title", &all),
            Some(("rename".into(), "multi\nline title".into()))
        );
        assert_eq!(parse_command("/nope", &all), None);
        assert_eq!(parse_command("hello", &all), None);
    }

    /// Built-in list parity: same names, same arg hints.
    #[test]
    fn builtin_list_matches_ts() {
        let all = builtin_commands();
        let names: Vec<&str> = all.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "plan",
                "auto",
                "ask",
                "model",
                "effort",
                "clear",
                "resume",
                "rename",
                "compact",
                "context",
                "memory",
                "cost",
                "mcp",
                "plugin",
                "tasks",
                "schedule",
                "permissions",
                "trust",
                "help",
            ]
        );
        let effort = all.iter().find(|c| c.name == "effort").unwrap();
        assert_eq!(effort.args.as_deref(), Some("low|medium|high|xhigh|max"));
    }

    /// Custom command files from `.claude/commands` join the listing with
    /// their first body line as the description.
    #[test]
    fn custom_commands_list() {
        let _g = env_lock();
        let ws = tempfile::tempdir().expect("tempdir");
        let f = ws.path().join(".claude").join("commands").join("ship.md");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, "# Ship it\n\nPush the current branch.\n").unwrap();
        let c = Config {
            workspace: ws.path().to_string_lossy().into_owned(),
            ..Config::default()
        };
        let custom: Vec<Command> = slash_commands(&c)
            .into_iter()
            .filter(|x| x.name == "ship")
            .collect();
        assert_eq!(custom.len(), 1, "custom command listed once");
        assert_eq!(custom[0].desc, "Ship it", "desc is the first body line");
        assert_eq!(
            parse_command("/ship now", &slash_commands(&c)).unwrap().1,
            "now"
        );
    }
}
