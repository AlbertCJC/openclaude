//! `approvalPolicy` parity with `lib/agent.ts` — the README "Approval policy"
//! table is the spec; one test per table row lives below, plus the #75/#69
//! selfcheck assertions.

use crate::config::Mode;
use crate::jail::{bash_auto_allowed, touches_data, touches_protected};
use serde_json::Value;
use std::sync::OnceLock;

/// TS decision values: `undefined` = run, `'user-approval'` = ask,
/// `{ type: 'denied', reason }` = denied with a user-facing reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Run,
    Ask,
    /// Auto: `judge::judge` decides instead of the user.
    Review,
    Denied(String),
}

/// Claude Code tool names, so plugin matchers like "Edit|Write" hit our tools
/// (CC_NAMES in lib/hooks.ts).
pub fn cc_names(name: &str) -> Option<&'static str> {
    Some(match name {
        "bash" => "Bash",
        "read_file" => "Read",
        "write_file" => "Write",
        "edit_file" => "Edit",
        "list_files" => "Glob",
        "grep" => "Grep",
        "web_fetch" => "WebFetch",
        "web_search" => "WebSearch",
        "notebook_edit" => "NotebookEdit",
        "task" => "Task",
        "skill" => "Skill",
        "todo_write" => "TodoWrite",
        _ => return None,
    })
}

fn name_matches(rule_name: &str, name: &str) -> bool {
    rule_name == name
        || cc_names(name).is_some_and(|cc| rule_name == cc)
        || (name == "edit_file" && rule_name == "MultiEdit")
}

/// `Tool(pattern)` / bare `Tool` parse (same style in skillAllows and ruleMatches).
fn parse_rule(rule: &str) -> Option<(&str, Option<&str>)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    // JS `[\w-]` is ASCII-only; `.*` keeps unicode mode so the pattern stays
    // valid for &str haystacks.
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^([A-Za-z0-9_-]+)(?:\((.*)\))?$").expect("valid regex")
    });
    let caps = re.captures(rule)?;
    Some((caps.get(1)?.as_str(), caps.get(2).map(|m| m.as_str())))
}

/// A skill's `allowed-tools` (Claude Code syntax: Bash, Bash(git add:*), Edit,
/// write_file…) covers this call.
pub fn skill_allows(name: &str, input: &Value, rules: &[String]) -> bool {
    static STAR: OnceLock<regex::Regex> = OnceLock::new();
    rules.iter().any(|r| {
        let Some((rule_name, pattern)) = parse_rule(r.trim()) else {
            return false;
        };
        if !name_matches(rule_name, name) {
            return false;
        }
        match pattern {
            None => true,
            Some("*") => true,
            Some(p) => {
                if name != "bash" {
                    return false;
                }
                // TS skillAllows: /:?\s*\*$/ removed (colon optional), then trimmed.
                let star =
                    STAR.get_or_init(|| regex::Regex::new(r"(:?\s*\*)$").expect("valid regex"));
                let prefix = star.replace(p, "").trim().to_string();
                let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
                bash_auto_allowed(cmd, std::slice::from_ref(&prefix))
            }
        }
    })
}

fn glob(s: &str) -> String {
    let s = s.strip_prefix("./").unwrap_or(s);
    s.replace('\\', "/")
}

fn escape_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(
            c,
            '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// #75: a permission rule `Tool(pattern)` or bare `Tool`. The pattern is a glob
/// (`*` = any characters) over the bash command or the file path; other tools
/// match by name only — a pattern rule never applies to them.
pub fn rule_matches(name: &str, input: &Value, rule: &str) -> bool {
    let Some((rule_name, pattern)) = parse_rule(rule.trim()) else {
        return false;
    };
    if !name_matches(rule_name, name) {
        return false;
    }
    let Some(pattern) = pattern else { return true };
    if pattern == "*" {
        return true;
    }
    let target = if name == "bash" {
        input.get("command").and_then(Value::as_str).unwrap_or("")
    } else if matches!(
        name,
        "read_file" | "write_file" | "edit_file" | "notebook_edit"
    ) {
        input.get("path").and_then(Value::as_str).unwrap_or("")
    } else {
        ""
    };
    if target.is_empty() {
        return false;
    }
    // TS ruleMatches: /:\s*\*$/ (colon required) becomes " *", then glob both sides.
    static COLON_STAR: OnceLock<regex::Regex> = OnceLock::new();
    let colon_star =
        COLON_STAR.get_or_init(|| regex::Regex::new(r"(:\s*\*)$").expect("valid regex"));
    let pattern = colon_star.replace(pattern, " *");
    let re: String = glob(&pattern)
        .split('*')
        .map(escape_literal)
        .collect::<Vec<_>>()
        .join(".*");
    let re = regex::Regex::new(&format!("^{re}$")).expect("escaped glob is a valid regex");
    re.is_match(&glob(target))
}

/// True when the URL's host literally appears in the user's own prompt.
pub fn host_in_prompt(url: &str, prompt: &str) -> bool {
    match url::Url::parse(url) {
        Ok(u) => {
            let h = u.host_str().unwrap_or("").to_lowercase();
            !h.is_empty() && prompt.to_lowercase().contains(&h)
        }
        Err(_) => false,
    }
}

/// Inputs to `approval_policy` (PolicyCtx in lib/agent.ts).
#[derive(Debug, Clone, Default)]
pub struct PolicyCtx {
    pub mode: Mode,
    pub allow_bash: Vec<String>,
    pub deny_rules: Vec<String>,
    pub ask_rules: Vec<String>,
    pub is_write: bool,
    pub user_prompt: String,
    pub headless: bool,
    pub allowed_tools: Vec<String>,
}

const PLAN_READONLY: &str = "Plan mode is read-only";

/// Approval decision after PreToolUse hooks: Run = run, Ask = ask, Review = the
/// safety check decides, Denied = refused.
/// Order is exact — see lib/agent.ts; the README "Approval policy" table is the spec.
pub fn approval_policy(name: &str, input: &Value, c: &PolicyCtx) -> Decision {
    // #75: deny rules beat everything — plan mode, protected folders, skill
    // grants, allowBash, auto.
    if let Some(rule) = c.deny_rules.iter().find(|r| rule_matches(name, input, r)) {
        return Decision::Denied(format!("Denied by permission rule: {rule}"));
    }
    // Bypass: the user confirmed that nothing asks, except their own ask rules
    // and commands that name the folder with the API keys.
    if c.mode == Mode::Bypass {
        let asks =
            touches_data(name, input) || c.ask_rules.iter().any(|r| rule_matches(name, input, r));
        return if asks { Decision::Ask } else { Decision::Run };
    }
    // In Auto a separate model call decides instead of the user. Nobody could
    // answer when it is unsure in a headless run, so those keep the plain rules.
    let ask = if c.mode == Mode::Auto && !c.headless {
        Decision::Review
    } else {
        Decision::Ask
    };
    // Schedules create unattended persistence: always ask, in every other mode (#28).
    if name == "schedule_create" || name == "schedule_delete" {
        return if c.mode == Mode::Plan {
            Decision::Denied(PLAN_READONLY.to_string())
        } else {
            Decision::Ask
        };
    }
    // #75: ask rules force the prompt even in auto (or under allowBash/skill
    // grants); plan mode still denies its writes.
    if c.ask_rules.iter().any(|r| rule_matches(name, input, r)) {
        return if c.mode == Mode::Plan && c.is_write {
            Decision::Denied(PLAN_READONLY.to_string())
        } else {
            Decision::Ask
        };
    }
    // web_fetch can exfiltrate via the URL (#29): ask in headless runs, and for
    // hosts the user didn't name.
    if name == "web_fetch" {
        let url = input.get("url").and_then(Value::as_str).unwrap_or("");
        return if c.headless || !host_in_prompt(url, &c.user_prompt) {
            ask
        } else {
            Decision::Run
        };
    }
    if !c.is_write {
        return Decision::Run;
    }
    if c.mode == Mode::Plan {
        return Decision::Denied(PLAN_READONLY.to_string());
    }
    // Protected writes always ask, whatever a skill's allowed-tools grants (#69).
    if touches_protected(name, input) {
        return Decision::Ask;
    }
    if skill_allows(name, input, &c.allowed_tools) {
        return Decision::Run; // turn-scoped; never past plan mode or protected paths
    }
    if name == "bash" {
        let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
        return if bash_auto_allowed(cmd, &c.allow_bash) {
            Decision::Run
        } else {
            ask
        };
    }
    if c.mode == Mode::Auto {
        Decision::Run
    } else {
        Decision::Ask
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// The selfcheck base ctx: auto mode, prompt names docs.example.com.
    fn base() -> PolicyCtx {
        PolicyCtx {
            mode: Mode::Auto,
            user_prompt: "summarize https://docs.example.com/x".into(),
            ..PolicyCtx::default()
        }
    }

    fn ask() -> PolicyCtx {
        PolicyCtx {
            mode: Mode::Ask,
            ..base()
        }
    }

    fn plan() -> PolicyCtx {
        PolicyCtx {
            mode: Mode::Plan,
            ..base()
        }
    }

    fn writing(c: PolicyCtx) -> PolicyCtx {
        PolicyCtx {
            is_write: true,
            ..c
        }
    }

    fn denied(rule: &str) -> Decision {
        Decision::Denied(format!("Denied by permission rule: {rule}"))
    }

    /// README "Approval policy" table — one assert per row.
    #[test]
    fn readme_approval_table_rows() {
        // Row 1: reads and other non-writes run everywhere.
        for c in [plan(), ask(), base()] {
            assert_eq!(
                approval_policy("read_file", &json!({}), &c),
                Decision::Run,
                "reads"
            );
        }
        assert_eq!(
            approval_policy("grep", &json!({ "pattern": "x" }), &base()),
            Decision::Run
        );
        assert_eq!(
            approval_policy("web_search", &json!({ "q": "x" }), &plan()),
            Decision::Run
        );

        // Row 2: web_fetch of a host named in your prompt runs everywhere.
        let named = json!({ "url": "https://docs.example.com/y" });
        for c in [plan(), ask(), base()] {
            assert_eq!(
                approval_policy("web_fetch", &named, &c),
                Decision::Run,
                "named host"
            );
        }

        // Row 3: web_fetch of any other host: ask / ask / safety check; headless asks.
        let foreign = json!({ "url": "https://attacker.com/x" });
        for (c, want) in [
            (plan(), Decision::Ask),
            (ask(), Decision::Ask),
            (base(), Decision::Review),
        ] {
            assert_eq!(
                approval_policy("web_fetch", &foreign, &c),
                want,
                "foreign host"
            );
        }
        let headless = PolicyCtx {
            headless: true,
            ..base()
        };
        assert_eq!(
            approval_policy("web_fetch", &named, &headless),
            Decision::Ask,
            "headless fetch"
        );

        // Row 4: schedule_create / schedule_delete deny in plan, ask otherwise.
        for (tool, c, want) in [
            (
                "schedule_create",
                plan(),
                Decision::Denied(PLAN_READONLY.into()),
            ),
            ("schedule_create", ask(), Decision::Ask),
            ("schedule_create", base(), Decision::Ask),
            (
                "schedule_delete",
                plan(),
                Decision::Denied(PLAN_READONLY.into()),
            ),
            ("schedule_delete", ask(), Decision::Ask),
            ("schedule_delete", base(), Decision::Ask),
            ("schedule_list", plan(), Decision::Run),
        ] {
            assert_eq!(approval_policy(tool, &json!({}), &c), want, "{tool}");
        }

        // Row 5: write covered by a loaded skill's allowed-tools: deny/run/run.
        let covered = PolicyCtx {
            allowed_tools: strs(&["Write"]),
            ..writing(plan())
        };
        assert_eq!(
            approval_policy("write_file", &json!({ "path": "a" }), &covered),
            Decision::Denied(PLAN_READONLY.into())
        );
        let covered = PolicyCtx {
            allowed_tools: strs(&["Write"]),
            ..writing(ask())
        };
        assert_eq!(
            approval_policy("write_file", &json!({ "path": "a" }), &covered),
            Decision::Run
        );
        let covered = PolicyCtx {
            allowed_tools: strs(&["Write"]),
            ..writing(base())
        };
        assert_eq!(
            approval_policy("write_file", &json!({ "path": "a" }), &covered),
            Decision::Run
        );

        // Row 6: writes outside protected folders: deny / ask / run.
        assert_eq!(
            approval_policy("write_file", &json!({ "path": "a" }), &writing(plan())),
            Decision::Denied(PLAN_READONLY.into())
        );
        assert_eq!(
            approval_policy("write_file", &json!({ "path": "a" }), &writing(ask())),
            Decision::Ask
        );
        assert_eq!(
            approval_policy("write_file", &json!({ "path": "a" }), &writing(base())),
            Decision::Run
        );

        // Row 7: writes to protected folders deny / ask / ask — even with a skill grant.
        for (c, want) in [
            (writing(plan()), Decision::Denied(PLAN_READONLY.into())),
            (writing(ask()), Decision::Ask),
            (writing(base()), Decision::Ask),
        ] {
            let granted = PolicyCtx {
                allowed_tools: strs(&["Write", "Bash"]),
                ..c
            };
            assert_eq!(
                approval_policy("write_file", &json!({ "path": ".git/config" }), &granted),
                want,
                "protected write"
            );
        }

        // Row 8: bash matching Allow commands: deny / run / run.
        let allowed = PolicyCtx {
            allow_bash: strs(&["git status"]),
            ..writing(plan())
        };
        assert_eq!(
            approval_policy("bash", &json!({ "command": "git status" }), &allowed),
            Decision::Denied(PLAN_READONLY.into())
        );
        let allowed = PolicyCtx {
            allow_bash: strs(&["git status"]),
            ..writing(ask())
        };
        assert_eq!(
            approval_policy("bash", &json!({ "command": "git status" }), &allowed),
            Decision::Run
        );
        let allowed = PolicyCtx {
            allow_bash: strs(&["git status"]),
            ..writing(base())
        };
        assert_eq!(
            approval_policy("bash", &json!({ "command": "git status" }), &allowed),
            Decision::Run
        );
        // prefix match + word boundary
        let prefix = PolicyCtx {
            allow_bash: strs(&["npm"]),
            ..writing(ask())
        };
        assert_eq!(
            approval_policy("bash", &json!({ "command": "npm run lint" }), &prefix),
            Decision::Run
        );
        assert_eq!(
            approval_policy("bash", &json!({ "command": "npmx run" }), &prefix),
            Decision::Ask,
            "prefix needs a word boundary"
        );

        // Row 9: bash not matching: deny / ask / safety check.
        assert_eq!(
            approval_policy("bash", &json!({ "command": "rm x" }), &writing(plan())),
            Decision::Denied(PLAN_READONLY.into())
        );
        assert_eq!(
            approval_policy("bash", &json!({ "command": "rm x" }), &writing(ask())),
            Decision::Ask
        );
        assert_eq!(
            approval_policy("bash", &json!({ "command": "rm x" }), &writing(base())),
            Decision::Review
        );
        let headless = PolicyCtx {
            headless: true,
            ..writing(base())
        };
        assert_eq!(
            approval_policy("bash", &json!({ "command": "rm x" }), &headless),
            Decision::Ask,
            "a scheduled run is never left to the safety check"
        );

        // Row 10: job read/stop always run.
        for c in [plan(), ask(), base()] {
            assert_eq!(
                approval_policy("bash_output", &json!({}), &c),
                Decision::Run,
                "bash_output"
            );
            assert_eq!(
                approval_policy("kill_job", &json!({ "id": "j1" }), &c),
                Decision::Run,
                "kill_job"
            );
        }
    }

    /// Bypass: nothing asks except deny/ask rules and the data dir (check-judge).
    #[test]
    fn bypass_runs_all_but_rules_and_data_dir() {
        let by = PolicyCtx {
            mode: Mode::Bypass,
            ..writing(base())
        };
        for (name, input) in [
            ("bash", json!({ "command": "rm -rf build" })),
            ("write_file", json!({ "path": ".git/config" })),
            ("web_fetch", json!({ "url": "https://other.example" })),
            ("schedule_create", json!({})),
            ("mcp__a__b", json!({})),
        ] {
            assert_eq!(approval_policy(name, &input, &by), Decision::Run, "{name}");
        }
        let keys = format!("type {}", crate::config::data_dir().display());
        assert_eq!(
            approval_policy("bash", &json!({ "command": keys }), &by),
            Decision::Ask
        );
        let push = json!({ "command": "git push" });
        let ruled = PolicyCtx {
            ask_rules: strs(&["Bash(git push*)"]),
            ..by.clone()
        };
        assert_eq!(approval_policy("bash", &push, &ruled), Decision::Ask);
        let ruled = PolicyCtx {
            deny_rules: strs(&["Bash(git push*)"]),
            ..by
        };
        assert_eq!(
            approval_policy("bash", &push, &ruled),
            denied("Bash(git push*)")
        );
    }

    /// #75: deny beats allowBash, skill grants and auto; ask rules force a
    /// prompt even in auto; plan mode still wins over ask (selfcheck asserts).
    #[test]
    fn deny_and_ask_rules() {
        let auto = writing(base());
        assert_eq!(
            approval_policy(
                "bash",
                &json!({ "command": "rm x" }),
                &PolicyCtx {
                    allow_bash: strs(&["rm x"]),
                    deny_rules: strs(&["Bash(rm *)"]),
                    ..auto.clone()
                }
            ),
            denied("Bash(rm *)"),
            "deny beats allowBash"
        );
        assert_eq!(
            approval_policy(
                "write_file",
                &json!({ "path": "secrets/key.pem" }),
                &PolicyCtx {
                    allowed_tools: strs(&["Write"]),
                    deny_rules: strs(&["Write(secrets/**)"]),
                    ..auto.clone()
                }
            ),
            denied("Write(secrets/**)"),
            "deny beats a skill grant"
        );
        assert_eq!(
            approval_policy(
                "bash",
                &json!({ "command": "git diff" }),
                &PolicyCtx {
                    mode: Mode::Plan,
                    deny_rules: strs(&["Bash"]),
                    ..writing(base())
                }
            ),
            denied("Bash"),
            "deny even in plan mode, with the rule's reason"
        );
        assert_eq!(
            approval_policy(
                "bash",
                &json!({ "command": "git status" }),
                &PolicyCtx {
                    allow_bash: strs(&["git status"]),
                    ask_rules: strs(&["Bash(git status)"]),
                    ..auto.clone()
                }
            ),
            Decision::Ask,
            "ask beats allowBash in auto"
        );
        assert_eq!(
            approval_policy(
                "write_file",
                &json!({ "path": "a" }),
                &PolicyCtx {
                    ask_rules: strs(&["Write"]),
                    ..auto.clone()
                }
            ),
            Decision::Ask,
            "ask forces asking in auto"
        );
        assert_eq!(
            approval_policy(
                "read_file",
                &json!({ "path": "secrets/x" }),
                &PolicyCtx {
                    ask_rules: strs(&["Read(secrets/**)"]),
                    ..auto.clone()
                }
            ),
            Decision::Ask,
            "reads too"
        );
        assert_eq!(
            approval_policy(
                "write_file",
                &json!({ "path": "a" }),
                &PolicyCtx {
                    mode: Mode::Plan,
                    ask_rules: strs(&["Write"]),
                    ..writing(base())
                }
            ),
            Decision::Denied(PLAN_READONLY.into()),
            "ask never weakens plan"
        );
        assert_eq!(
            approval_policy(
                "bash",
                &json!({ "command": "git status" }),
                &PolicyCtx {
                    allow_bash: strs(&["git status"]),
                    deny_rules: strs(&["Bash(rm *)"]),
                    ..auto.clone()
                }
            ),
            Decision::Run,
            "non-matching deny changes nothing"
        );
        assert_eq!(
            approval_policy(
                "bash",
                &json!({ "command": "git status" }),
                &PolicyCtx {
                    allow_bash: strs(&["git status"]),
                    ask_rules: strs(&["Read(secrets/**)"]),
                    ..auto
                }
            ),
            Decision::Run,
            "pattern rule skips other tools"
        );
    }

    /// #69: a protected bash command asks despite the skill's allowed-tools grant.
    #[test]
    fn protected_bash_asks_despite_skill_grant() {
        let ctx = PolicyCtx {
            allowed_tools: strs(&["Bash"]),
            ..writing(ask())
        };
        assert_eq!(
            approval_policy("bash", &json!({ "command": "node x.js .claude" }), &ctx),
            Decision::Ask
        );
    }

    #[test]
    fn skill_allows_matrix() {
        let write = json!({ "path": "a" });
        assert!(skill_allows("write_file", &write, &strs(&["Write"])));
        assert!(!skill_allows("write_file", &write, &strs(&["Edit"])));
        assert!(skill_allows("read_file", &json!({}), &strs(&["Read"])));
        assert!(skill_allows("edit_file", &json!({}), &strs(&["MultiEdit"])));
        assert!(skill_allows(
            "bash",
            &json!({ "command": "git add x" }),
            &strs(&["Bash(git add:*)"])
        ));
        assert!(!skill_allows(
            "bash",
            &json!({ "command": "git push" }),
            &strs(&["Bash(git add:*)"])
        ));
        assert!(skill_allows(
            "bash",
            &json!({ "command": "anything here" }),
            &strs(&["Bash"])
        ));
        assert!(skill_allows(
            "bash",
            &json!({ "command": "anything here" }),
            &strs(&["Bash(*)"])
        ));
        // A specific pattern never covers a different tool name.
        assert!(!skill_allows("web_fetch", &json!({}), &strs(&["Bash"])));
        // CC names map to their own tools only: Glob is list_files, not read_file.
        assert!(skill_allows("list_files", &json!({}), &strs(&["Glob"])));
        assert!(!skill_allows("read_file", &json!({}), &strs(&["Glob"])));
    }

    #[test]
    fn rule_matches_glob_semantics() {
        // Bare tool name matches every call of that tool.
        assert!(rule_matches("bash", &json!({ "command": "rm x" }), "Bash"));
        assert!(!rule_matches("read_file", &json!({ "path": "x" }), "Bash"));
        // Glob over the bash command / file path.
        assert!(rule_matches(
            "bash",
            &json!({ "command": "rm -rf x" }),
            "Bash(rm *)"
        ));
        assert!(!rule_matches(
            "bash",
            &json!({ "command": "git rm x" }),
            "Bash(rm *)"
        ));
        assert!(rule_matches(
            "read_file",
            &json!({ "path": "secrets/key" }),
            "Read(secrets/**)"
        ));
        assert!(!rule_matches(
            "read_file",
            &json!({ "path": "src/key" }),
            "Read(secrets/**)"
        ));
        // `cmd:*` → `cmd *` (colon before the star is part of the pattern syntax).
        assert!(rule_matches(
            "bash",
            &json!({ "command": "git add ." }),
            "Bash(git add:*)"
        ));
        assert!(!rule_matches(
            "bash",
            &json!({ "command": "git push" }),
            "Bash(git add:*)"
        ));
        // `./` stripped and backslashes normalized on both sides.
        assert!(rule_matches(
            "write_file",
            &json!({ "path": "./a" }),
            "Write(a)"
        ));
        assert!(rule_matches(
            "write_file",
            &json!({ "path": "sub\\a" }),
            "Write(sub/a)"
        ));
        // Pattern rules never apply to tools that match by name only.
        assert!(!rule_matches(
            "web_fetch",
            &json!({ "url": "http://x/" }),
            "Read(secrets/**)"
        ));
        // Malformed rules never match.
        assert!(!rule_matches(
            "bash",
            &json!({ "command": "x" }),
            "not a rule"
        ));
        assert!(!rule_matches(
            "bash",
            &json!({ "command": "x" }),
            "Bash(unterminated"
        ));
    }

    #[test]
    fn host_in_prompt_matrix() {
        assert!(host_in_prompt(
            "https://docs.example.com/y",
            "see https://docs.example.com/x please"
        ));
        assert!(!host_in_prompt(
            "https://attacker.com/x",
            "see https://docs.example.com/x please"
        ));
        assert!(!host_in_prompt(
            "https://docs.example.com/y",
            "no urls at all"
        ));
        assert!(!host_in_prompt("not a url", "docs.example.com"));
        // Host match is case-insensitive, like toLowerCase on both sides.
        assert!(host_in_prompt(
            "https://DOCS.example.com/",
            "docs.example.com"
        ));
    }
}
