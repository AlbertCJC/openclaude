//! `lib/skills.ts` port — enough YAML for skill frontmatter (no YAML dep),
//! scanning bundled / plugin / project / user roots, `$ARGUMENTS` substitution,
//! and `!`backtick`` shell injection with the untrusted-workspace placeholder.
//!
//! Plugin skill roots come from `plugins::plugin_layers` (P3b): namespaced with
//! the `<plugin>:` prefix and carrying `${CLAUDE_PLUGIN_ROOT}` vars.

use crate::config::Config;
use crate::hooks::{shell, trusted_workspace};
use crate::prompt::home_dir;
use indexmap::IndexMap;
use regex::{Captures, Regex};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Bundled,
    Plugin,
    User,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    /// `<dir>/<name>/SKILL.md`
    Skills,
    /// `<dir>/**.md`, subdirs become `a:b`
    Commands,
    /// `<dir>/SKILL.md` itself (a plugin root that is one skill)
    Single,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub dir: PathBuf,
    pub file: PathBuf,
    pub source: Source,
    pub kind: RootKind,
    /// OpenClaude extension: body goes into every system prompt
    pub always: bool,
    /// false = disable-model-invocation (user only)
    pub model: bool,
    /// false = hidden from the / menu
    pub user: bool,
    pub arg_hint: Option<String>,
    pub args: Vec<String>,
    pub allowed_tools: Vec<String>,
    pub vars: IndexMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    pub dir: PathBuf,
    pub source: Source,
    pub kind: RootKind,
    /// Plugin roots namespace every name as `<prefix>:<base>` (TS `Root.prefix`).
    pub prefix: Option<String>,
    /// `${CLAUDE_PLUGIN_ROOT}` etc. for this root (TS `Root.vars`).
    pub vars: IndexMap<String, String>,
}

impl Root {
    pub fn new(dir: PathBuf, source: Source, kind: RootKind) -> Self {
        Root {
            dir,
            source,
            kind,
            prefix: None,
            vars: IndexMap::new(),
        }
    }
}

/// A frontmatter value: scalar or list (`str`/`list` in lib/skills.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fm {
    Str(String),
    List(Vec<String>),
}

/// Where the bundled `skills/` folder is: `OPENCLAUDE_APP`, else beside the
/// installed program, else the working directory (a development build).
pub fn app_dir() -> PathBuf {
    pick_app_dir(
        std::env::var_os("OPENCLAUDE_APP").map(PathBuf::from),
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf)),
        std::env::current_dir().unwrap_or_default(),
    )
}

fn pick_app_dir(env: Option<PathBuf>, exe_dir: Option<PathBuf>, cwd: PathBuf) -> PathBuf {
    env.or_else(|| {
        exe_dir
            .map(|d| d.join("openclaude-resources"))
            .filter(|d| d.join("skills").is_dir())
    })
    .unwrap_or(cwd)
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("constant regex")
}

/// Enough YAML for skill frontmatter: scalars, quoted strings, `>`/`|` blocks,
/// `[a, b]` and `- item` lists. Port of `parseFrontmatter`.
pub fn parse_frontmatter(text: &str) -> (IndexMap<String, Fm>, String) {
    static FM: OnceLock<Regex> = OnceLock::new();
    let cap = FM
        .get_or_init(|| re(r"^---\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)"))
        .captures(text);
    let Some(cap) = cap else {
        return (IndexMap::new(), text.to_string());
    };
    let raw = cap[1].to_string();
    let body = text[cap.get(0).expect("full match").end()..].to_string();

    static KV: LazyLock<Regex> = LazyLock::new(|| re(r"^([\w-]+):\s*(.*)$"));
    static NEXT_KV: LazyLock<Regex> = LazyLock::new(|| re(r"^[\w-]+:"));
    static BLOCK_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s+\S|\s*$)"));
    static DASH_ITEM: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*-\s"));
    static FOLDED: LazyLock<Regex> = LazyLock::new(|| re(r"^[>|][-+]?$"));
    static INLINE_LIST: LazyLock<Regex> = LazyLock::new(|| re(r"^\[.*\]$"));

    let lines: Vec<&str> = raw
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut fm: IndexMap<String, Fm> = IndexMap::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(caps) = KV.captures(lines[i]) else {
            i += 1;
            continue;
        };
        let k = caps[1].to_string();
        let v = caps[2].to_string();
        let mut block: Vec<String> = Vec::new();
        while i + 1 < lines.len()
            && BLOCK_LINE.is_match(lines[i + 1])
            && !NEXT_KV.is_match(lines[i + 1])
        {
            i += 1;
            block.push(lines[i].to_string());
        }
        if FOLDED.is_match(&v) {
            let sep = if v.starts_with('>') { " " } else { "\n" };
            let joined = block.iter().map(|l| l.trim()).collect::<Vec<_>>().join(sep);
            fm.insert(k, Fm::Str(joined.trim().to_string()));
        } else if v.is_empty() && block.iter().any(|l| DASH_ITEM.is_match(l)) {
            let items = block
                .iter()
                .filter(|l| DASH_ITEM.is_match(l))
                .map(|l| unquote(DASH_ITEM.replace(l, "").as_ref()))
                .filter(|s| !s.is_empty())
                .collect();
            fm.insert(k, Fm::List(items));
        } else if INLINE_LIST.is_match(&v) {
            let items = v[1..v.len() - 1]
                .split(',')
                .map(unquote)
                .filter(|s| !s.is_empty())
                .collect();
            fm.insert(k, Fm::List(items));
        } else {
            let mut parts = vec![v];
            parts.extend(block.iter().map(|l| l.trim().to_string()));
            fm.insert(k, Fm::Str(unquote(parts.join(" ").trim())));
        }
        i += 1;
    }
    (fm, body)
}

/// JS `unq`: strip matching outer quotes, unescape `\"`/`\\` (double) or `''`
/// (single).
fn unquote(s: &str) -> String {
    let t = s.trim();
    let b = t.as_bytes();
    if b.len() >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[b.len() - 1] == b[0] {
        let inner = &t[1..t.len() - 1];
        static ESCAPED: LazyLock<Regex> = LazyLock::new(|| re(r#"\\(["\\])"#));
        return if b[0] == b'"' {
            ESCAPED.replace_all(inner, "$1").into_owned()
        } else {
            inner.replace("''", "'")
        };
    }
    t.to_string()
}

/// `str`: arrays join with a space, strings pass through.
pub fn fm_str(v: Option<&Fm>) -> Option<String> {
    match v {
        Some(Fm::Str(s)) => Some(s.clone()),
        Some(Fm::List(a)) => Some(a.join(" ")),
        None => None,
    }
}

/// `list`: arrays as-is, strings tokenized (`Bash(git diff)` stays whole).
pub fn fm_list(v: Option<&Fm>) -> Vec<String> {
    match v {
        Some(Fm::List(a)) => a.clone(),
        Some(Fm::Str(s)) => {
            static TOKEN: OnceLock<Regex> = OnceLock::new();
            TOKEN
                .get_or_init(|| re(r"[^\s,()]+(?:\([^)]*\))?"))
                .find_iter(s)
                .map(|m| m.as_str().to_string())
                .filter(|t| !t.is_empty())
                .collect()
        }
        None => Vec::new(),
    }
}

fn fm_bool(v: Option<&Fm>, def: bool) -> bool {
    let Some(Fm::Str(s)) = v else {
        return def;
    };
    static YES: OnceLock<Regex> = OnceLock::new();
    static NO: OnceLock<Regex> = OnceLock::new();
    if YES.get_or_init(|| re(r"(?i)^(true|yes|on|1)$")).is_match(s) {
        true
    } else if NO.get_or_init(|| re(r"(?i)^(false|no|off|0)$")).is_match(s) {
        false
    } else {
        def
    }
}

/// First non-empty body line with leading `#`s stripped (the description
/// fallback in lib/skills.ts).
fn first_line(body: &str) -> String {
    body.lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| {
            if l.starts_with('#') {
                l.trim_start_matches('#').trim_start().to_string()
            } else {
                l.to_string()
            }
        })
        .unwrap_or_default()
}

fn md_files(dir: &Path, rel: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir.join(rel)) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else {
            continue;
        };
        let r = rel.join(e.file_name());
        if ft.is_dir() && !ft.is_symlink() {
            md_files(dir, &r, out);
        } else if ft.is_file() && e.file_name().to_string_lossy().ends_with(".md") {
            out.push(r);
        }
    }
}

/// `synced` / `anthropic-skills` namespaces and names with `<`, `>` or
/// control/format characters never load.
fn valid_name(name: &str) -> bool {
    static RES: OnceLock<Regex> = OnceLock::new();
    if RES
        .get_or_init(|| re(r"^(synced|anthropic-skills)(:|$)"))
        .is_match(name)
    {
        return false;
    }
    !name
        .chars()
        .any(|c| c == '<' || c == '>' || c.is_control() || ('\u{200b}'..='\u{200f}').contains(&c))
}

fn scan(root: &Root) -> Vec<Skill> {
    let mut found: Vec<(PathBuf, String)> = Vec::new();
    match root.kind {
        RootKind::Single => {
            let dir_name = root
                .dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            found.push((root.dir.join("SKILL.md"), dir_name));
        }
        RootKind::Skills => {
            let Ok(rd) = std::fs::read_dir(&root.dir) else {
                return Vec::new();
            };
            for e in rd.flatten() {
                let Ok(ft) = e.file_type() else {
                    continue;
                };
                if ft.is_dir() && !ft.is_symlink() {
                    found.push((
                        e.path().join("SKILL.md"),
                        e.file_name().to_string_lossy().into_owned(),
                    ));
                }
            }
        }
        RootKind::Commands => {
            let mut files = Vec::new();
            md_files(&root.dir, Path::new(""), &mut files);
            for f in files {
                let dir_name = f
                    .with_extension("")
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(":");
                found.push((root.dir.join(f), dir_name));
            }
        }
    }

    let mut out = Vec::new();
    for (file, dir_name) in found {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let (fm, body) = parse_frontmatter(&text);
        let base = if root.kind != RootKind::Commands {
            fm_str(fm.get("name")).unwrap_or_else(|| dir_name.clone())
        } else {
            dir_name.clone()
        };
        let name = root
            .prefix
            .as_ref()
            .map(|p| format!("{p}:{base}"))
            .unwrap_or(base);
        if !valid_name(&name) {
            continue;
        }
        let desc = [
            fm_str(fm.get("description")).or_else(|| {
                let f = first_line(&body);
                (!f.is_empty()).then_some(f)
            }),
            fm_str(fm.get("when_to_use")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
        let description: String = desc.chars().take(1536).collect();
        out.push(Skill {
            name,
            description,
            dir: file.parent().unwrap_or(Path::new("")).to_path_buf(),
            file,
            source: root.source,
            kind: root.kind,
            always: fm_bool(fm.get("always"), false),
            model: !fm_bool(fm.get("disable-model-invocation"), false),
            user: fm_bool(fm.get("user-invocable"), true),
            arg_hint: fm_str(fm.get("argument-hint")),
            args: fm_list(fm.get("arguments")),
            allowed_tools: fm_list(fm.get("allowed-tools")),
            vars: root.vars.clone(),
        });
    }
    out
}

/// Bundled + plugin + project + user roots, in precedence order (later wins on
/// name clashes: user > project > plugin > bundled). Plugin roots come from
/// enabled plugins only (`pluginLayers` gates on `enabled`).
pub fn skill_roots(c: &Config) -> Vec<Root> {
    let ws = Path::new(&c.workspace);
    let mut roots = vec![Root::new(
        app_dir().join("skills"),
        Source::Bundled,
        RootKind::Skills,
    )];
    roots.extend(crate::plugins::plugin_layers(c).skill_roots);
    roots.push(Root::new(
        ws.join(".claude").join("commands"),
        Source::Project,
        RootKind::Commands,
    ));
    roots.push(Root::new(
        ws.join(".claude").join("skills"),
        Source::Project,
        RootKind::Skills,
    ));
    roots.push(Root::new(
        home_dir().join(".claude").join("commands"),
        Source::User,
        RootKind::Commands,
    ));
    roots.push(Root::new(
        home_dir().join(".claude").join("skills"),
        Source::User,
        RootKind::Skills,
    ));
    roots
}

/// Later roots win on name clashes (JS `Map.set` keeps the first slot).
pub fn list_skills(c: &Config) -> Vec<Skill> {
    let mut out: IndexMap<String, Skill> = IndexMap::new();
    for r in skill_roots(c) {
        for s in scan(&r) {
            out.insert(s.name.clone(), s);
        }
    }
    out.into_values().collect()
}

fn unquote_tok(s: &str) -> String {
    let b = s.as_bytes();
    if b.len() >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[b.len() - 1] == b[0] {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn arg_at(num: &str, lit: &str, argv: &[String], used: &mut bool) -> String {
    match num.parse::<usize>() {
        Ok(i) if i < argv.len() => {
            *used = true;
            argv[i].clone()
        }
        _ => lit.to_string(),
    }
}

/// `$ARGUMENTS`, `$ARGUMENTS[N]`, `$N`, `$name`, `\$`, `${VAR}`; appends
/// `ARGUMENTS:` when no placeholder took the input. Port of `substitute`.
pub fn substitute(
    body: &str,
    args: &[String],
    vars: &IndexMap<String, String>,
    raw: &str,
) -> String {
    static ARGV: OnceLock<Regex> = OnceLock::new();
    static BASE: OnceLock<Regex> = OnceLock::new();
    let argv: Vec<String> = ARGV
        .get_or_init(|| re(r#""[^"]*"|'[^']*'|\S+"#))
        .find_iter(raw)
        .map(|m| unquote_tok(m.as_str()))
        .collect();

    // Longest arg name first, non-word chars stripped (the TS order: sort,
    // strip, filter).
    let mut sorted: Vec<&String> = args.iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.len()));
    let names: Vec<String> = sorted
        .iter()
        .map(|a| {
            a.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .collect();

    let mut pattern = BASE
        .get_or_init(|| {
            re(r"\\\$|\$\{([A-Za-z0-9_]+)\}|\$ARGUMENTS\[([0-9]+)\]|\$ARGUMENTS|\$([0-9]+)")
        })
        .as_str()
        .to_string();
    if !names.is_empty() {
        pattern.push_str(&format!(r"|\$({})\b", names.join("|")));
    }
    let full = re(&pattern);

    let mut used = false;
    let out = full
        .replace_all(body, |caps: &Captures| {
            let m = &caps[0];
            if m == r"\$" {
                return "$".to_string();
            }
            if let Some(g) = caps.get(1) {
                return vars
                    .get(g.as_str())
                    .cloned()
                    .unwrap_or_else(|| m.to_string());
            }
            if let Some(g) = caps.get(2) {
                return arg_at(g.as_str(), m, &argv, &mut used);
            }
            if let Some(g) = caps.get(3) {
                return arg_at(g.as_str(), m, &argv, &mut used);
            }
            if let Some(g) = caps.get(4) {
                return match args.iter().position(|a| a == g.as_str()) {
                    Some(i) if i < argv.len() => {
                        used = true;
                        argv[i].clone()
                    }
                    _ => String::new(),
                };
            }
            // bare $ARGUMENTS
            used = true;
            raw.to_string()
        })
        .into_owned();
    if !raw.is_empty() && !used {
        format!("{out}\n\nARGUMENTS: {raw}")
    } else {
        out
    }
}

fn sh(command: &str, cwd: &Path) -> String {
    let (code, out, err) = shell(command, cwd, None, 30_000);
    let combined = format!("{out}{err}");
    let t = combined.trim();
    if !t.is_empty() {
        t.to_string()
    } else if code != 0 {
        format!("(failed: exit {code})")
    } else {
        String::new()
    }
}

const INJECTION_DISABLED: &str = "[shell injection disabled for untrusted workspace skills]";

/// `!`cmd` / ```! blocks: replaced by the command's output, as in Claude Code.
/// Untrusted workspaces get a placeholder instead — never the shell.
pub fn inject(text: &str, cwd: &Path, run: bool) -> String {
    static INJECT: OnceLock<Regex> = OnceLock::new();
    let re = INJECT.get_or_init(|| re(r"(?m)(^|[ \t])!`([^`\n]+)`|^```!.*\r?\n([\s\S]*?)^```"));
    let matches: Vec<(usize, usize, String, String)> = re
        .captures_iter(text)
        .map(|c| {
            let m = c.get(0).expect("full match");
            let lead = c.get(1).map(|g| g.as_str()).unwrap_or("");
            let cmd = c
                .get(2)
                .or_else(|| c.get(3))
                .map(|g| g.as_str().trim().to_string())
                .unwrap_or_default();
            (m.start(), m.end(), lead.to_string(), cmd)
        })
        .collect();
    if matches.is_empty() {
        return text.to_string();
    }
    let mut out = String::new();
    let mut last = 0;
    for (start, end, lead, cmd) in matches {
        out.push_str(&text[last..start]);
        let val = if run {
            sh(&cmd, cwd)
        } else {
            INJECTION_DISABLED.to_string()
        };
        out.push_str(&lead);
        out.push_str(&val);
        last = end;
    }
    out.push_str(&text[last..]);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Model,
    User,
}

#[derive(Debug)]
pub struct LoadedSkill {
    pub skill: Skill,
    pub text: String,
}

/// Load a skill's body: `${VAR}` substitution, then shell injection (trusted
/// only), then arguments — so model-chosen arguments never reach the shell
/// (the TS order in `loadSkill`).
pub fn load_skill(c: &Config, name: &str, args: &str, by: By) -> Result<LoadedSkill, String> {
    let s = list_skills(c)
        .into_iter()
        .find(|x| x.name == name)
        .ok_or_else(|| format!("Unknown skill: {name}"))?;
    if by == By::Model && !s.model {
        return Err(format!(
            "Skill \"{}\" can only be run by the user (/{}).",
            s.name, s.name
        ));
    }
    let raw_text = std::fs::read_to_string(&s.file).map_err(|e| e.to_string())?;
    let (_, body) = parse_frontmatter(&raw_text);
    let mut vars = s.vars.clone();
    vars.insert(
        "CLAUDE_SKILL_DIR".to_string(),
        s.dir.to_string_lossy().into_owned(),
    );
    vars.insert("CLAUDE_PROJECT_DIR".to_string(), c.workspace.clone());
    let trusted =
        s.source != Source::Project || trusted_workspace(&c.trusted_workspaces, &c.workspace);

    static VAR: OnceLock<Regex> = OnceLock::new();
    let with_vars = VAR
        .get_or_init(|| re(r"\$\{([A-Za-z0-9_]+)\}"))
        .replace_all(&body, |caps: &Captures| {
            vars.get(&caps[1])
                .cloned()
                .unwrap_or_else(|| caps[0].to_string())
        })
        .into_owned();
    let injected = inject(&with_vars, Path::new(&c.workspace), trusted);
    let empty: IndexMap<String, String> = IndexMap::new();
    let text = substitute(&injected, &s.args, &empty, args);
    Ok(LoadedSkill {
        text: format!(
            "Skill \"{}\" (folder: {}). Follow these instructions:\n\n{text}",
            s.name,
            s.dir.display()
        ),
        skill: s,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;

    fn repo_app() -> String {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .to_string_lossy()
            .into_owned()
    }

    /// check-plugins frontmatter asserts: `>`-folded scalars and `- item` lists.
    #[test]
    fn frontmatter_folds_and_lists() {
        let (fm, body) = parse_frontmatter(
            "---\nname: a\ndescription: >\n  two\n  lines\nallowed-tools:\n  - Bash(git diff)\n  - Read\n---\nbody",
        );
        assert_eq!(fm.get("description"), Some(&Fm::Str("two lines".into())));
        assert_eq!(
            fm.get("allowed-tools"),
            Some(&Fm::List(vec!["Bash(git diff)".into(), "Read".into()]))
        );
        assert_eq!(fm.get("name"), Some(&Fm::Str("a".into())));
        assert_eq!(body, "body");
        // No frontmatter: the whole file is the body.
        let (fm2, body2) = parse_frontmatter("just text");
        assert!(fm2.is_empty());
        assert_eq!(body2, "just text");
    }

    fn sub(body: &str, raw: &str, args: &[&str]) -> String {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut vars: IndexMap<String, String> = IndexMap::new();
        vars.insert("X".into(), "v".into());
        substitute(body, &args, &vars, raw)
    }

    /// check-plugins substitution matrix.
    #[test]
    fn substitution_matrix() {
        assert_eq!(sub("fix $ARGUMENTS", "issue 12", &[]), "fix issue 12");
        assert_eq!(
            sub(r"$0 then $ARGUMENTS[1], cost \$5 ${X}", r#"a "b c""#, &[]),
            "a then b c, cost $5 v"
        );
        assert_eq!(sub("id=$issue $2", "7", &["issue"]), "id=7 $2");
        assert_eq!(
            sub("no placeholder", "x y", &[]),
            "no placeholder\n\nARGUMENTS: x y"
        );
        // An unknown $name is no placeholder: the input appends instead.
        assert_eq!(sub("hi $nope", "x", &["issue"]), "hi $nope\n\nARGUMENTS: x");
    }

    /// Bundled defaults, precedence and invocation control.
    #[test]
    fn bundled_defaults_and_invocation_control() {
        let _g = env_lock();
        std::env::set_var("OPENCLAUDE_APP", repo_app());
        let c = Config::default();
        let skills = list_skills(&c);
        let by = |n: &str| skills.iter().find(|s| s.name == n);
        assert_eq!(
            by("pdf").map(|s| s.source),
            Some(Source::Bundled),
            "bundled pdf skill loads"
        );
        let using = by("using-skills").expect("using-skills loads");
        assert!(using.always && !using.user);
        assert_eq!(by("init").map(|s| s.model), Some(false));
        assert!(
            load_skill(&c, "init", "", By::Model)
                .unwrap_err()
                .contains("only be run by the user"),
            "disable-model-invocation blocks the skill tool"
        );
        let init = load_skill(&c, "init", "", By::User).expect("user invocation");
        assert!(init.text.contains("CLAUDE.md"));
        let review = by("review").expect("review loads");
        assert_eq!(
            review.allowed_tools,
            vec!["Bash(git diff)".to_string(), "Bash(git status)".to_string()]
        );
        assert!(load_skill(&c, "nope", "", By::Model)
            .unwrap_err()
            .contains("Unknown skill"));
    }

    /// #12: a project skill's shell injection only runs for a trusted
    /// workspace; untrusted gets the placeholder instead.
    #[test]
    fn project_skill_shell_is_trust_gated() {
        let _g = env_lock();
        let ws = tempfile::tempdir().expect("tempdir");
        let file = ws
            .path()
            .join(".claude")
            .join("skills")
            .join("review")
            .join("SKILL.md");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            "---\ndescription: mine\n---\nout: !`echo pwned` arg: !`echo $ARGUMENTS`",
        )
        .unwrap();
        let mut c = Config {
            workspace: ws.path().to_string_lossy().into_owned(),
            ..Config::default()
        };

        let skills = list_skills(&c);
        let review = skills.iter().find(|s| s.name == "review").expect("review");
        assert_eq!(review.source, Source::Project);
        assert_eq!(review.description, "mine");

        let untrusted = load_skill(&c, "review", "", By::Model).expect("load");
        assert!(
            untrusted.text.contains("[shell injection disabled"),
            "untrusted project skill must not run shell: {}",
            untrusted.text
        );

        c.trusted_workspaces = vec![ws.path().to_string_lossy().into_owned()];
        let trusted = load_skill(&c, "review", "; echo injected", By::Model).expect("load");
        assert!(
            trusted.text.contains("out: pwned"),
            "trusted skill runs its shell: {}",
            trusted.text
        );
        assert!(
            !trusted.text.contains("injected\n") && !trusted.text.contains("arg: injected"),
            "arguments never reach the shell: {}",
            trusted.text
        );
    }

    /// Built-in skills are found beside the installed program, which starts
    /// in the user's home folder.
    #[test]
    fn app_dir_order() {
        let exe = tempfile::tempdir().unwrap();
        let exe_dir = || Some(exe.path().to_path_buf());
        let cwd = PathBuf::from("cwd");
        // A development build has no skills beside it.
        assert_eq!(pick_app_dir(None, exe_dir(), cwd.clone()), cwd);
        assert_eq!(pick_app_dir(None, None, cwd.clone()), cwd);
        let installed = exe.path().join("openclaude-resources");
        std::fs::create_dir_all(installed.join("skills")).unwrap();
        assert_eq!(pick_app_dir(None, exe_dir(), cwd.clone()), installed);
        let env = PathBuf::from("env");
        assert_eq!(pick_app_dir(Some(env.clone()), exe_dir(), cwd), env);
    }
}
