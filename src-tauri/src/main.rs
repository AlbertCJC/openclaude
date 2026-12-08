// Desktop shell: runs the Next server (bin/openclaude.js) as a Node sidecar on a random 127.0.0.1 port and opens it in a window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use tauri::{Manager, RunEvent, Webview, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

const PROTECTED: [&str; 7] = ["hooks", "allowBash", "denyRules", "askRules", "trustedWorkspaces", "mcpServers", "custom"]; // keep in sync with lib/config.ts

struct Shell { base: String, token: String, admin: String }
static SHELL: OnceLock<Shell> = OnceLock::new();
static SIDECAR: Mutex<Option<Child>> = Mutex::new(None);
static LOG: OnceLock<PathBuf> = OnceLock::new();

fn log(msg: &str) {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let line = format!("{t} {msg}\n"); // unix seconds
    print!("{line}");
    if let Some(p) = LOG.get() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) { let _ = f.write_all(line.as_bytes()); }
    }
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("os rng");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 32-byte key for API-key encryption, stored DPAPI-protected (per Windows user) in <data>/key.bin.
#[cfg(windows)]
fn master_key(data: &Path) -> Option<String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};
    unsafe fn take(b: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let v = std::slice::from_raw_parts(b.pbData, b.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(b.pbData as _)));
        v
    }
    let file = data.join("key.bin");
    if let Ok(mut enc) = std::fs::read(&file) {
        let input = CRYPT_INTEGER_BLOB { cbData: enc.len() as u32, pbData: enc.as_mut_ptr() };
        let mut out = CRYPT_INTEGER_BLOB::default();
        return unsafe { CryptUnprotectData(&input, None, None, None, None, 0, &mut out).ok()?; Some(String::from_utf8(take(out)).ok()?) };
    }
    let mut key = random_hex(32).into_bytes();
    let input = CRYPT_INTEGER_BLOB { cbData: key.len() as u32, pbData: key.as_mut_ptr() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptProtectData(&input, None, None, None, None, 0, &mut out).ok()? };
    std::fs::write(&file, unsafe { take(out) }).ok()?;
    String::from_utf8(key).ok()
}
#[cfg(not(windows))]
fn master_key(_: &Path) -> Option<String> { None } // ponytail: keys stay plaintext off Windows; add keyring crate if we ship mac/linux

/// Starts `node bin/openclaude.js --foreground --no-open` and returns the URL it prints (with the one-time ?t= token).
fn start_sidecar(app_dir: &Path, node: &Path, data: &Path, token: &str, admin: &str) -> Result<String, String> {
    let mut cmd = Command::new(node);
    cmd.arg(app_dir.join("bin").join("openclaude.js")).args(["--foreground", "--no-open"])
        .env("OPENCLAUDE_DATA", data).env("OPENCLAUDE_APP", app_dir).env("OC_TOKEN", token).env("OC_ADMIN", admin)
        .env("WORKSPACE", std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default())
        .stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());
    if let Some(k) = master_key(data) { cmd.env("OC_KEY", k); } else { log("no DPAPI key; API keys use the machine-bound enc2 fallback"); }
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; cmd.creation_flags(0x0800_0000); } // CREATE_NO_WINDOW
    let mut child = cmd.spawn().map_err(|e| format!("spawn {}: {e}", node.display()))?;
    let err = child.stderr.take().unwrap();
    std::thread::spawn(move || BufReader::new(err).lines().map_while(Result::ok).for_each(|l| log(&format!("node: {l}"))));
    let mut out = BufReader::new(child.stdout.take().unwrap()).lines();
    *SIDECAR.lock().unwrap() = Some(child);
    for line in out.by_ref().map_while(Result::ok) {
        log(&format!("node: {}", line.split("?t=").next().unwrap_or(""))); // never log the token
        if let Some(url) = line.strip_prefix("OpenClaude running at ") {
            let url = url.trim().to_string();
            std::thread::spawn(move || out.map_while(Result::ok).for_each(|l| log(&format!("node: {l}"))));
            return Ok(url);
        }
    }
    Err("server exited before it was ready; see main.log".into())
}

/// Only the entries that differ, so a long harmless value can't push the real change out of view.
fn diff_lines(a: &Value, b: &Value) -> Vec<String> {
    let j = |x: &Value| x.to_string();
    if a.is_array() || b.is_array() {
        let (e, a2, b2) = (vec![], a.as_array(), b.as_array());
        let av: Vec<String> = a2.unwrap_or(&e).iter().map(j).collect();
        let bv: Vec<String> = b2.unwrap_or(&e).iter().map(j).collect();
        return bv.iter().filter(|x| !av.contains(x)).map(|x| format!("+ {x}"))
            .chain(av.iter().filter(|x| !bv.contains(x)).map(|x| format!("- {x}"))).collect();
    }
    let (e, n) = (serde_json::Map::new(), Value::Null);
    let (am, bm) = (a.as_object().unwrap_or(&e), b.as_object().unwrap_or(&e));
    bm.iter().filter(|(k, v)| j(am.get(*k).unwrap_or(&n)) != j(v)).map(|(k, v)| format!("+ {k}: {}", j(v)))
        .chain(am.keys().filter(|k| !bm.contains_key(*k)).map(|k| format!("- {k}"))).collect()
}

fn shell(webview: &Webview) -> Result<&'static Shell, String> {
    let s = SHELL.get().ok_or("not ready")?;
    let u = webview.url().map_err(|e| e.to_string())?;
    if !u.as_str().starts_with(&format!("{}/", s.base)) { return Err("forbidden".into()); }
    Ok(s)
}

fn req(s: &Shell, m: reqwest::Method, path: &str, admin: bool) -> reqwest::RequestBuilder {
    let r = reqwest::Client::new().request(m, format!("{}{path}", s.base)).header("cookie", format!("oc_token={}", s.token));
    if admin { r.header("x-oc-admin", &s.admin) } else { r }
}

async fn confirm(app: &tauri::AppHandle, title: &str, message: String, ok: &str) -> bool {
    let d = app.dialog().message(message).title(title).kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(ok.into(), "Cancel".into()));
    tauri::async_runtime::spawn_blocking(move || d.blocking_show()).await.unwrap_or(false)
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle, webview: Webview) -> Result<Option<String>, String> {
    shell(&webview)?;
    let d = app.dialog().file();
    Ok(tauri::async_runtime::spawn_blocking(move || d.blocking_pick_folder()).await.map_err(|e| e.to_string())?.map(|p| p.to_string()))
}

// Protected settings (hooks, allowBash, ...) can run commands, so the user confirms them in a native dialog the page can't fake.
#[tauri::command]
async fn confirm_config(app: tauri::AppHandle, webview: Webview, patch: Value) -> Result<Value, String> {
    let s = shell(&webview)?;
    let p = patch.as_object().ok_or("bad patch")?;
    let cur: Value = req(s, reqwest::Method::GET, "/api/config", false).send().await.map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
    let changed: Vec<&str> = PROTECTED.into_iter().filter(|k| p.get(*k).is_some_and(|v| Some(v) != cur.get(*k))).collect();
    let mut admin = false;
    if !changed.is_empty() {
        let diff = changed.iter().map(|k| format!("{k}:\n{}", diff_lines(cur.get(*k).unwrap_or(&Value::Null), &p[*k]).join("\n"))).collect::<Vec<_>>().join("\n\n");
        // Never truncate what the user approves.
        if diff.len() > 1000 { return Err("Change too large to confirm here; edit config.json in the app data folder instead.".into()); }
        let msg = format!("Change {}? These settings let the agent run commands or send API keys to another server.\n\n{diff}", changed.join(", "));
        if !confirm(&app, "Confirm settings change", msg, "Apply").await { return Ok(Value::Null); }
        admin = true;
    }
    let r = req(s, reqwest::Method::PUT, "/api/config", admin).json(&patch).send().await.map_err(|e| e.to_string())?;
    let status = r.status();
    let body: Value = r.json().await.map_err(|e| e.to_string())?;
    if !status.is_success() { return Err(body["error"].as_str().map(String::from).unwrap_or(format!("HTTP {status}"))); }
    Ok(body)
}

// Enabling a plugin turns on its hooks and MCP servers; what it runs comes from the server, not the page.
#[tauri::command]
async fn confirm_plugin(app: tauri::AppHandle, webview: Webview, id: String) -> Result<bool, String> {
    let s = shell(&webview)?;
    let all: Value = req(s, reqwest::Method::GET, "/api/plugins", false).send().await.map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
    let p = all["installed"].as_array().and_then(|a| a.iter().find(|x| x["id"] == id.as_str())).ok_or(format!("Not installed: {id}"))?;
    if let Some(e) = p["error"].as_str() { return Err(e.into()); }
    let list = |k: &str, tag: &str| p[k].as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(|x| format!("{tag}{x}")).collect::<Vec<_>>();
    let runs = [list("hooks", "hook  "), list("mcp", "mcp   ")].concat();
    let detail = if runs.is_empty() { "It adds skills and commands only (no hooks or MCP servers).".to_string() }
        else { format!("It will run these commands on your computer:\n\n{}", runs.join("\n")) };
    // Never truncate what the user approves.
    if detail.len() > 4000 { return Err("Plugin runs too much to confirm here; set it enabled in config.json in the app data folder instead.".into()); }
    if !confirm(&app, "Enable plugin", format!("Enable {id}?\n\n{detail}"), "Enable").await { return Ok(false); }
    let r = req(s, reqwest::Method::POST, "/api/plugins", true).json(&json!({ "action": "enable", "id": id })).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() { return Err(r.text().await.unwrap_or_default()); }
    Ok(true)
}

const BRIDGE: &str = "window.desktop = { \
  pickFolder: () => window.__TAURI_INTERNALS__.invoke('pick_folder'), \
  confirmConfig: patch => window.__TAURI_INTERNALS__.invoke('confirm_config', { patch }), \
  enablePlugin: id => window.__TAURI_INTERNALS__.invoke('confirm_plugin', { id }) };";

fn setup(app: &tauri::AppHandle) -> Result<(), String> {
    // Electron's userData path, so existing chats and config carry over.
    let data = app.path().config_dir().map_err(|e| e.to_string())?.join("OpenClaude");
    std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    let _ = LOG.set(data.join("main.log"));
    log(&format!("start {}", app.package_info().version));
    let (app_dir, node) = if cfg!(debug_assertions) {
        (PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."), PathBuf::from("node"))
    } else {
        let r = app.path().resource_dir().map_err(|e| e.to_string())?;
        (r.join("app"), r.join("node.exe"))
    };
    let (token, admin) = (random_hex(32), random_hex(32));
    let url = start_sidecar(&app_dir, &node, &data, &token, &admin)?;
    let base = url.split("/?").next().unwrap_or(&url).to_string();
    let _ = SHELL.set(Shell { base: base.clone(), token, admin });
    let opener = app.clone();
    let opener2 = app.clone();
    WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url.parse().map_err(|e| format!("{e}"))?))
        .title("OpenClaude").inner_size(1280.0, 820.0).background_color(tauri::window::Color(0x26, 0x26, 0x24, 255))
        .initialization_script(BRIDGE)
        .on_page_load(|_, p| if let tauri::webview::PageLoadEvent::Finished = p.event() { log(&format!("loaded {}", p.url().path())) })
        .on_navigation(move |u| {
            if u.as_str().starts_with(&base) { return true; }
            if matches!(u.scheme(), "http" | "https") { let _ = opener.opener().open_url(u.as_str(), None::<&str>); }
            false
        })
        .on_new_window(move |u, _| {
            if matches!(u.scheme(), "http" | "https") { let _ = opener2.opener().open_url(u.as_str(), None::<&str>); }
            tauri::webview::NewWindowResponse::Deny
        })
        .build().map_err(|e| e.to_string())?;
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(w) = app.get_webview_window("main") { let _ = w.set_focus(); }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![pick_folder, confirm_config, confirm_plugin])
        .setup(|app| {
            if let Err(e) = setup(app.handle()) {
                log(&format!("startup failed: {e}"));
                app.dialog().message(format!("OpenClaude failed to start: {e}")).kind(MessageDialogKind::Error).blocking_show();
                std::process::exit(1);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("tauri build")
        .run(|_, e| if let RunEvent::Exit = e {
            if let Some(mut c) = SIDECAR.lock().unwrap().take() { let _ = c.kill(); }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diff_lines_matches_js() {
        assert_eq!(diff_lines(&json!(["git status"]), &json!(["git status", "ls"])), vec!["+ \"ls\""]);
        assert_eq!(diff_lines(&json!({"a": 1, "b": 2}), &json!({"a": 1, "c": 3})), vec!["+ c: 3", "- b"]);
        assert_eq!(diff_lines(&Value::Null, &json!({"x": true})), vec!["+ x: true"]);
    }
}
