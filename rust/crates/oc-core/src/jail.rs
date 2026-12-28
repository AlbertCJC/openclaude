//! Path jail, bash/protected-write checks and public-address resolution —
//! ported from `lib/tools.ts` (exact error strings) with the assertions of
//! `scripts/check-jail.mjs`.
//!
//! Known gaps vs lib/tools.ts (P0 scope, see docs/rust-desktop-plan.md):
//! - `fetchPublic` / `requestPinned` live in `tools.rs` (P1) with their own
//!   pin test; the blocked-address matrix is tested through `resolve_public`.

use crate::config::data_dir;
use regex::Regex;
use serde_json::Value;
use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use thiserror::Error;

tokio::task_local! {
    // The running turn's folder, like TS AsyncLocalStorage (#13).
    static SCOPE: PathBuf;
}

thread_local! {
    // The setWorkspace fallback for code outside a turn (tests). A turn never
    // relies on it: tokio may resume the turn on another thread.
    static WORKSPACE: RefCell<PathBuf> = RefCell::new(initial_workspace());
}

fn initial_workspace() -> PathBuf {
    match std::env::var_os("WORKSPACE") {
        Some(w) if !w.is_empty() => resolve(&w.to_string_lossy()),
        _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

pub fn set_workspace(w: &str) {
    WORKSPACE.with(|x| *x.borrow_mut() = resolve(w));
}

/// Run `fut` with `ws` as its workspace, on whichever threads it is polled
/// (`runWithWorkspace`, #13). Tasks and threads it spawns don't inherit the
/// scope: hand them the folder explicitly.
pub async fn with_workspace<F: std::future::Future>(ws: &str, fut: F) -> F::Output {
    SCOPE.scope(resolve(ws), fut).await
}

/// Run blocking work away from the async threads, which every chat's turn
/// shares. The task's workspace goes with it.
pub async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    let ws = workspace();
    tokio::task::spawn_blocking(move || SCOPE.sync_scope(ws, f)).await
}

/// The same for work that holds borrows: it stays on this thread, and the
/// runtime moves its other tasks elsewhere (which only a multi-thread one can).
pub(crate) fn block_here<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

pub fn workspace() -> PathBuf {
    SCOPE
        .try_with(PathBuf::clone)
        .unwrap_or_else(|_| WORKSPACE.with(|x| x.borrow().clone()))
}

/// Node `path.resolve` for a single path (cwd-relative, `.`/`..` collapsed,
/// trailing separators stripped, rooted Windows paths get the cwd's drive).
pub fn resolve(p: &str) -> PathBuf {
    let joined = if Path::new(p).is_absolute() {
        PathBuf::from(p)
    } else if cfg!(windows) && (p.starts_with('/') || p.starts_with('\\')) {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let prefix = cwd
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        PathBuf::from(format!("{prefix}{p}"))
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    };
    normalize(&joined)
}

/// `path.resolve(base, p)`: an absolute (or rooted) `p` wins, otherwise join.
fn resolve_in(base: &Path, p: &str) -> PathBuf {
    if Path::new(p).is_absolute() || (cfg!(windows) && (p.starts_with('/') || p.starts_with('\\')))
    {
        resolve(p)
    } else {
        normalize(&base.join(p))
    }
}

/// Collapse `.`/`..`/duplicate separators the way Node's path.resolve does.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // At a root/prefix ".." is a no-op (Node behavior).
                if let Some(Component::Normal(_)) = out.components().next_back() {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// JS `toLowerCase` on paths: case-fold on win32/darwin (macos) only.
fn fold(s: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

fn lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Home dir or a drive/filesystem root: the path jail would cover far more
/// than one project. Mirrors `unsafeWorkspace` (Node os.homedir parity).
pub fn unsafe_workspace(p: &str) -> bool {
    let r = resolve(p);
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| resolve(&h.to_string_lossy()));
    let root: PathBuf = r.components().take(2).collect();
    let fr = fold(&lossy(&r));
    home.map(|h| fold(&lossy(&h))).as_deref() == Some(fr.as_str()) || fold(&lossy(&root)) == fr
}

/// True when `child` is `parent` or below it (case-folded on win32/darwin),
/// compared component-wise so `C:\ws` never claims `C:\wsx\x`.
pub fn is_inside(child: &Path, parent: &Path) -> bool {
    let c: Vec<String> = child
        .components()
        .map(|x| fold(&x.as_os_str().to_string_lossy()))
        .collect();
    let p: Vec<String> = parent
        .components()
        .map(|x| fold(&x.as_os_str().to_string_lossy()))
        .collect();
    if p.is_empty() {
        return false;
    }
    c.len() >= p.len() && c.iter().zip(&p).all(|(a, b)| a == b)
}

/// `path.relative(base, target)` — used by `touches_protected` to split the
/// input path into segments the way the TS code does.
fn relative(base: &Path, target: &Path) -> String {
    let b: Vec<String> = base
        .components()
        .map(|x| fold(&x.as_os_str().to_string_lossy()))
        .collect();
    let t: Vec<String> = target
        .components()
        .map(|x| fold(&x.as_os_str().to_string_lossy()))
        .collect();
    let mut i = 0;
    while i < b.len() && i < t.len() && b[i] == t[i] {
        i += 1;
    }
    let mut out: Vec<String> = std::iter::repeat_n("..".to_string(), b.len() - i).collect();
    out.extend(t[i..].iter().cloned());
    out.join("/")
}

/// Realpath of the nearest existing ancestor, so symlinks/junctions, 8.3 names
/// and trailing dots resolve to the real target (same walk-up as the TS `real`).
pub fn real(p: &Path) -> PathBuf {
    let mut cur = p.to_path_buf();
    let mut rest = PathBuf::new();
    loop {
        match std::fs::canonicalize(&cur) {
            Ok(c) => return c.join(rest),
            Err(_) => match cur.parent() {
                Some(parent) if parent != cur => {
                    let name = cur.file_name().map(PathBuf::from).unwrap_or_default();
                    rest = name.join(rest);
                    cur = parent.to_path_buf();
                }
                _ => return p.to_path_buf(),
            },
        }
    }
}

fn data_dirs() -> Vec<PathBuf> {
    let d = data_dir();
    vec![d.clone(), real(&d)]
}

/// True when the path is inside the app data dir (config.json holds API keys).
pub(crate) fn in_data(p: &Path) -> bool {
    data_dirs().iter().any(|d| is_inside(p, d))
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum JailError {
    #[error("Path outside workspace: {0}")]
    Outside(String),
    #[error("Path is in app data dir: {0}")]
    DataDir(String),
}

/// Workspace jail: the path must resolve inside the workspace (after realpath)
/// and never inside the app data dir (config.json holds API keys, hooks, allowBash).
pub fn jail(p: &str) -> Result<PathBuf, JailError> {
    let ws = workspace();
    let full = resolve_in(&ws, p);
    let r = real(&full);
    if !is_inside(&full, &ws) || !is_inside(&r, &real(&ws)) {
        return Err(JailError::Outside(p.to_string()));
    }
    if in_data(&full) || in_data(&r) {
        return Err(JailError::DataDir(p.to_string()));
    }
    Ok(full)
}

/// `allowBash` auto-approves only a plain single command: no separators,
/// expansions, redirects or quotes on either shell (#7).
pub fn bash_auto_allowed(cmd: &str, allow: &[String]) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?-u)^[\w ./:=@+,-]+$").expect("valid regex"));
    re.is_match(cmd)
        && allow
            .iter()
            .any(|p| !p.is_empty() && (cmd == p || cmd.starts_with(&format!("{p} "))))
}

// Folders whose files run as code later: our hooks/skills, git hooks/config,
// husky hooks, VS Code tasks.
const CODE_DIRS: [&str; 4] = [".claude", ".git", ".husky", ".vscode"];

/// Writes that can plant code which runs without approval, or reach app data,
/// must always ask, in every mode (#27, #69).
pub fn touches_protected(name: &str, input: &Value) -> bool {
    if matches!(name, "write_file" | "edit_file" | "notebook_edit") {
        let p = input.get("path").and_then(Value::as_str).unwrap_or("");
        let full = resolve_in(&workspace(), p);
        return relative(&workspace(), &full).split(['/', '\\']).any(|seg| {
            let seg = seg.trim_end_matches(['.', ' ']);
            CODE_DIRS.iter().any(|d| *d == seg.to_lowercase())
        });
    }
    if name == "bash" {
        let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
        static RE: OnceLock<Regex> = OnceLock::new();
        let re = RE.get_or_init(|| {
            Regex::new(r#"(?i)(^|[\\/\s"'=])\.(claude|git|husky|vscode)[. ]*([\\/\s"']|$)"#)
                .expect("valid regex")
        });
        if re.is_match(cmd) {
            return true;
        }
        return touches_data(name, input);
    }
    false
}

/// A command that names the app data dir (API keys, settings) asks even in
/// Bypass. File tools can't reach it at all (`jail`).
pub fn touches_data(name: &str, input: &Value) -> bool {
    if name != "bash" {
        return false;
    }
    let cmd = fold(input.get("command").and_then(Value::as_str).unwrap_or(""));
    data_dirs().iter().any(|d| cmd.contains(&fold(&lossy(d))))
}

// ---- blocked addresses (Node net.BlockList parity) -----------------------
// Separate v4/v6 lists: Node tests an IPv4 address against IPv6 rules too (as
// ::ffff:a.b.c.d), so a shared list containing ::ffff:0:0/96 would refuse every
// public IPv4 host. `blocked` keeps the split.

const BLOCK4: [(&str, u32); 9] = [
    ("0.0.0.0", 8),
    ("10.0.0.0", 8),
    ("100.64.0.0", 10),
    ("127.0.0.0", 8),
    ("169.254.0.0", 16),
    ("172.16.0.0", 12),
    ("192.168.0.0", 16),
    ("198.18.0.0", 15),
    ("224.0.0.0", 4),
];

const BLOCK6: [(&str, u32); 7] = [
    ("::", 128),
    ("::1", 128),
    ("::ffff:0:0", 96),
    ("64:ff9b::", 96),
    ("2002::", 16),
    ("fc00::", 7),
    ("fe80::", 10),
];

fn in_v4_net(net: &str, len: u32, ip: Ipv4Addr) -> bool {
    let net: u32 = net.parse::<Ipv4Addr>().expect("valid subnet").into();
    let ip: u32 = ip.into();
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    (ip & mask) == (net & mask)
}

fn in_v6_net(net: &str, len: u32, ip: Ipv6Addr) -> bool {
    let net: u128 = net.parse::<Ipv6Addr>().expect("valid subnet").into();
    let ip: u128 = ip.into();
    let mask = if len == 0 {
        0
    } else {
        u128::MAX << (128 - len)
    };
    (ip & mask) == (net & mask)
}

/// `family` is 4 or 6. An IPv4 address is only ever checked against BLOCK4
/// (the Node BlockList lesson above).
pub fn blocked(address: &str, family: u8) -> bool {
    if family == 6 {
        address
            .parse::<Ipv6Addr>()
            .map(|ip| BLOCK6.iter().any(|(net, len)| in_v6_net(net, *len, ip)))
            .unwrap_or(false)
    } else {
        address
            .parse::<Ipv4Addr>()
            .map(|ip| BLOCK4.iter().any(|(net, len)| in_v4_net(net, *len, ip)))
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addr {
    pub address: String,
    pub family: u8,
}

#[derive(Debug, Error)]
pub enum PublicError {
    #[error("Only http(s) URLs")]
    Scheme,
    #[error("Refusing private or loopback address: {0}")]
    Private(String),
    #[error("invalid url: {0}")]
    Url(#[from] url::ParseError),
    #[error("{0}")]
    Dns(String),
}

/// Resolve the URL host once and refuse private ranges (#8, #71). Returns the
/// URL plus the addresses a connection must pin (HTTP itself is P1).
pub fn resolve_public(raw: &str) -> Result<(url::Url, Vec<Addr>), PublicError> {
    let u = url::Url::parse(raw)?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return Err(PublicError::Scheme);
    }
    let host = u.host_str().unwrap_or("");
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<Addr> = match bare.parse::<IpAddr>() {
        Ok(ip) => vec![Addr {
            address: ip.to_string(),
            family: if ip.is_ipv4() { 4 } else { 6 },
        }],
        Err(_) => (bare, 0u16)
            .to_socket_addrs()
            .map_err(|e| PublicError::Dns(e.to_string()))?
            .map(|s| Addr {
                address: s.ip().to_string(),
                family: if s.is_ipv4() { 4 } else { 6 },
            })
            .collect(),
    };
    if addrs.iter().any(|a| blocked(&a.address, a.family)) {
        // JS `URL.host`: hostname plus port when the port is non-default.
        let display = match u.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_string(),
        };
        return Err(PublicError::Private(display));
    }
    Ok((u, addrs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;
    use serde_json::json;

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Everything in scripts/check-jail.mjs that touches process-global state.
    #[test]
    fn check_jail_port() {
        let _guard = env_lock();
        let ws = tempfile::tempdir().expect("workspace tempdir");
        let outside = tempfile::tempdir().expect("outside tempdir");
        let ws_path = ws.path().to_path_buf();
        let data = ws_path.join("data");
        std::env::set_var("OPENCLAUDE_DATA", &data);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("config.json"), "{}").unwrap();

        // unsafeWorkspace: home dir, home + sep, drive/filesystem root
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .expect("home dir");
        let home = home.to_string_lossy().into_owned();
        for bad in [
            home.clone(),
            format!("{home}{}", std::path::MAIN_SEPARATOR),
            drive_root(),
            "/".to_string(),
        ] {
            assert!(unsafe_workspace(&bad), "unsafe: {bad}");
        }
        #[cfg(windows)]
        assert!(unsafe_workspace(&home.to_uppercase()), "case-folded home");
        assert!(
            !unsafe_workspace(&ws_path.to_string_lossy()),
            "workspace is safe"
        );

        set_workspace(&ws_path.to_string_lossy());
        let ws_now = workspace();

        assert!(jail("README.md").unwrap().ends_with("README.md"));
        assert_eq!(
            jail(".").unwrap(),
            ws_now,
            "the workspace root itself is inside the jail"
        );
        assert!(
            jail("..foo").unwrap().ends_with("..foo"),
            "a name starting with dots is not a parent ref"
        );
        for bad in [
            "../x",
            "..",
            "../../Windows/win.ini",
            "C:/Windows/win.ini",
            "/etc/passwd",
        ] {
            let e = jail(bad).expect_err(bad);
            assert!(e.to_string().contains("outside workspace"), "{bad}: {e}");
        }
        #[cfg(windows)]
        {
            let e = jail("..\\Windows\\win.ini").expect_err("backslash escape");
            assert!(e.to_string().contains("outside workspace"), "{e}");

            // Trailing dots: where Win32 resolves "data." to "data" the jail must
            // reject the resolved target; where the name stays literal the path is
            // a different file that must never reach the data dir.
            if let Ok(probe) = jail("data./config.json") {
                std::fs::create_dir_all(probe.parent().unwrap()).unwrap();
                std::fs::write(&probe, "pwned").unwrap();
                assert_ne!(
                    std::fs::read_to_string(data.join("config.json")).unwrap(),
                    "pwned",
                    "trailing-dot write must not reach the data dir"
                );
            }
        }

        // #26: app data dir is off-limits even inside the workspace, whatever
        // the case or spelling.
        let data_bads: Vec<&str> = vec!["data/config.json", "data", "./data/../data/config.json"];
        #[cfg(windows)]
        let data_bads = [data_bads, vec!["DATA/Config.json"]].concat();
        #[cfg(not(windows))]
        let data_bads = [data_bads, vec!["data/x"]].concat();
        for bad in data_bads {
            let e = jail(bad).expect_err(bad);
            assert!(e.to_string().contains("app data dir"), "{bad}: {e}");
        }

        // Symlink/junction escape (TS uses a junction; skip if the platform
        // refuses link creation, like the TS EPERM skip).
        #[cfg(windows)]
        {
            let link = ws_path.join("link");
            match junction_or_skip(outside.path(), &link) {
                Ok(()) => {
                    let e = jail("link/secret.txt").expect_err("junction escape");
                    assert!(e.to_string().contains("outside workspace"), "{e}");
                    match jail("link./secret.txt") {
                        Ok(td) => assert!(
                            std::fs::read(&td).is_err(),
                            "literal trailing-dot path must not read through the junction"
                        ),
                        Err(e) => assert!(
                            e.to_string().contains("outside workspace"),
                            "trailing-dot junction escape: {e}"
                        ),
                    }
                    let dlink = ws_path.join("dlink");
                    junction_or_skip(&data, &dlink).expect("data junction");
                    let e = jail("dlink/config.json").expect_err("data junction");
                    assert!(
                        e.to_string().contains("outside workspace")
                            || e.to_string().contains("app data dir"),
                        "{e}"
                    );
                    match jail("dlink./config.json") {
                        Ok(td) => assert!(
                            std::fs::read(&td).is_err(),
                            "literal trailing-dot path must not read the data dir"
                        ),
                        Err(e) => assert!(
                            e.to_string().contains("outside workspace")
                                || e.to_string().contains("app data dir"),
                            "trailing-dot data junction: {e}"
                        ),
                    }
                }
                Err(e) => println!("symlink tests skipped ({e})"),
            }
        }
        let _ = outside;

        // #27: anything that can plant .claude hooks/skills, or touch app data,
        // always asks — ported verbatim from check-jail.mjs.
        let protected: Vec<(&str, Value)> = vec![
            ("write_file", json!({ "path": ".claude/settings.json" })),
            ("edit_file", json!({ "path": ".Claude\\settings.json" })),
            ("notebook_edit", json!({ "path": "sub/.claude./x" })),
            (
                "bash",
                json!({ "command": "echo x > .claude/settings.json" }),
            ),
            ("bash", json!({ "command": "node x.js .claude" })),
            ("write_file", json!({ "path": ".git/hooks/pre-commit" })),
            ("edit_file", json!({ "path": ".git/config" })),
            ("write_file", json!({ "path": ".husky/pre-commit" })),
            ("write_file", json!({ "path": ".vscode/tasks.json" })),
            (
                "bash",
                json!({ "command": "node x.js .git/hooks/post-checkout" }),
            ),
            (
                "bash",
                json!({ "command": format!("type {}", data.join("config.json").display()) }),
            ),
            ("bash", json!({ "command": "cp src .CLAUDE/settings.json" })),
        ];
        for (name, input) in &protected {
            assert!(touches_protected(name, input), "{name} {input}");
        }
        #[cfg(windows)]
        assert!(
            touches_protected(
                "bash",
                &json!({ "command": format!("type {}", data.join("config.json").display().to_string().to_uppercase()) })
            ),
            "uppercase data path in command"
        );
        let free: Vec<(&str, Value)> = vec![
            ("write_file", json!({ "path": "src/claude.ts" })),
            ("write_file", json!({ "path": ".github/workflows/ci.yml" })),
            ("write_file", json!({ "path": "docs/git.md" })),
            ("bash", json!({ "command": "git status" })),
            ("read_file", json!({ "path": ".claude/x" })),
        ];
        for (name, input) in &free {
            assert!(!touches_protected(name, input), "{name} {input}");
        }
    }

    /// #7: allowBash only auto-approves a plain single command.
    #[test]
    fn bash_auto_allowed_matrix() {
        let allow = strs(&["git status", "npm test"]);
        assert!(bash_auto_allowed("git status", &allow));
        assert!(bash_auto_allowed("git status --short", &allow));
        assert!(
            !bash_auto_allowed("git status", &[]),
            "no allow list, no auto-approval"
        );
        assert!(
            !bash_auto_allowed("git status", &strs(&[""])),
            "an empty allow entry never matches"
        );
        assert!(
            !bash_auto_allowed("git státus", &strs(&["git státus"])),
            "non-ASCII commands are never auto-approved"
        );
        let bad = [
            "git status\nrm -rf x",
            "git status\r\nrm x",
            "git status\trm",
            "git status & del x",
            "git status && x",
            "git status | x",
            "git status; x",
            "git status `x`",
            "git status $(x)",
            "git status %COMSPEC%",
            "git status ^& x",
            "git status (x)",
            "git status > f",
            "git status \"x\"",
            "git statusx",
            " git status",
        ];
        for b in bad {
            assert!(!bash_auto_allowed(b, &allow), "{b:?}");
        }
    }

    /// The blocked-address matrix from check-jail.mjs (via resolve_public,
    /// which is where the TS test asserts it) plus a direct blocked() check.
    #[test]
    fn resolve_public_matrix() {
        let blocked_urls = [
            "http://127.0.0.1:3000/api/config",
            "http://localhost/",
            "http://[::1]/",
            "http://[::ffff:7f00:1]/",
            "http://169.254.169.254/latest",
            "http://10.0.0.1/",
            "http://[64:ff9b::7f00:1]/",
            "http://[2002:7f00:1::]/",
            "http://198.18.0.1/",
            "http://224.0.0.1/",
            "http://2130706433/",
            "file:///etc/passwd",
        ];
        for u in blocked_urls {
            let e = resolve_public(u).expect_err(u).to_string();
            assert!(
                e.contains("private or loopback") || e.contains("Only http"),
                "{u}: {e}"
            );
        }

        // #71: IP literal, no DNS needed — exact addrs the connection must pin.
        let (_, addrs) = resolve_public("http://8.8.8.8/").unwrap();
        assert_eq!(
            addrs,
            vec![Addr {
                address: "8.8.8.8".into(),
                family: 4
            }]
        );

        // Public addresses are allowed (skip when offline: DNS is not the point
        // of this assert, refusal-vs-allow is).
        match resolve_public("http://example.com/") {
            Ok((_, addrs)) => {
                assert!(!addrs.is_empty());
                assert!(addrs.iter().all(|a| !blocked(&a.address, a.family)));
            }
            Err(PublicError::Dns(_)) => println!("example.com resolve skipped (offline)"),
            Err(e) => panic!("example.com must be allowed: {e}"),
        }

        // Direct matrix incl. the Node BlockList lesson: v4 never tested vs v6 rules.
        for a in [
            "127.0.0.1",
            "169.254.169.254",
            "10.0.0.1",
            "198.18.0.1",
            "224.0.0.1",
            "8.8.8.8", // must NOT trip the ::ffff:0:0/96 v6 rule
        ] {
            let expect_block = a != "8.8.8.8";
            assert_eq!(blocked(a, 4), expect_block, "v4 {a}");
        }
        for a in [
            "::1",
            "::ffff:7f00:1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            "2001:4860:4860::8888",
        ] {
            let expect_block = a != "2001:4860:4860::8888";
            assert_eq!(blocked(a, 6), expect_block, "v6 {a}");
        }
        assert!(
            !blocked("192.168.1.1", 6),
            "a v4 literal is never checked against v6 rules"
        );
    }

    /// Windows: `junction` needs no privilege (matches the TS test's
    /// fs.symlinkSync(..., 'junction'); std symlink_dir would need admin).
    #[cfg(windows)]
    fn junction_or_skip(target: &Path, link: &Path) -> std::io::Result<()> {
        junction::create(target, link)
    }

    fn drive_root() -> String {
        let cwd = std::env::current_dir().unwrap();
        let mut out = PathBuf::new();
        for c in cwd.components().take(2) {
            out.push(c);
        }
        out.to_string_lossy().into_owned()
    }

    /// Two turns in different folders on a shared pool never see each
    /// other's folder, however often they move between threads.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scopes_do_not_leak() {
        let tasks: Vec<_> = ["a", "b", "c"]
            .into_iter()
            .map(|n| {
                let dir = std::env::temp_dir().join(n);
                tokio::spawn(async move {
                    with_workspace(&dir.to_string_lossy(), async {
                        for _ in 0..200 {
                            assert_eq!(workspace(), dir);
                            tokio::time::sleep(std::time::Duration::from_micros(50)).await;
                        }
                    })
                    .await
                })
            })
            .collect();
        for t in tasks {
            t.await.expect("folder stayed put");
        }
    }
}
