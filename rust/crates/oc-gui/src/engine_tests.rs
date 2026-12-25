//! The engine bridge driven end to end against a scripted local provider:
//! what survives on disk when a turn fails or is stopped.

use crate::engine::{Cmd, Engine, Ev, Marked, MAX_RUNNING};
use oc_core::agent::Question;
use oc_core::config::{self, Config, Mode, Provider};
use oc_core::history::{self, Chat};
use oc_core::policy::Decision;
use oc_core::tools::PLAN_APPROVED;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// `OPENCLAUDE_DATA` is process-global: one engine test at a time.
pub fn env_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

enum Reply {
    Sse(String),
    Status(u16, &'static str),
    /// Accept the request and never answer; counts in `closed` once the
    /// client hangs up.
    Hang,
    /// Stream this text and then nothing more, like a reply still being written.
    Stall(&'static str),
}

struct Server {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
    closed: Arc<AtomicUsize>,
}

fn serve(reply: impl Fn(usize, &str) -> Reply + Send + Sync + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let closed: Arc<AtomicUsize> = Arc::default();
    let (seen2, closed2, reply) = (seen.clone(), closed.clone(), Arc::new(reply));
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let (seen, closed, reply) = (seen2.clone(), closed2.clone(), reply.clone());
            std::thread::spawn(move || answer(s, &seen, &closed, &*reply));
        }
    });
    Server { url, seen, closed }
}

fn answer(
    mut s: TcpStream,
    seen: &Mutex<Vec<String>>,
    closed: &AtomicUsize,
    reply: &(dyn Fn(usize, &str) -> Reply + Send + Sync),
) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let (head, body) = loop {
        let n = s.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        let text = String::from_utf8_lossy(&buf).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let want = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().unwrap_or(0))
            })
            .unwrap_or(0);
        if body.len() >= want {
            break (head.to_string(), body.to_string());
        }
    };
    if head.starts_with("GET") {
        // The model catalog: not a chat request, never recorded.
        send(
            &mut s,
            200,
            "application/json",
            r#"{"data":[{"id":"x","context_length":131072},{"id":"y"},{"id":"z","context_length":0}]}"#,
        );
        return;
    }
    let n = {
        let mut v = seen.lock().unwrap();
        v.push(body.clone());
        v.len()
    };
    match reply(n, &body) {
        Reply::Sse(b) => send(&mut s, 200, "text/event-stream", &b),
        Reply::Status(c, b) => send(&mut s, c, "application/json", b),
        Reply::Hang => {
            while s.read(&mut tmp).is_ok_and(|n| n > 0) {}
            closed.fetch_add(1, Ordering::SeqCst);
        }
        Reply::Stall(t) => {
            // No Content-Length: the body lasts as long as the connection.
            let chunk = json!({"id":"1","object":"chat.completion.chunk","created":0,"model":"x",
                "choices":[{"index":0,"delta":{"role":"assistant","content":t},"finish_reason":null}]});
            let _ = write!(
                s,
                "HTTP/1.1 200 X\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {chunk}\n\n"
            );
            while s.read(&mut tmp).is_ok_and(|n| n > 0) {}
            closed.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn send(s: &mut TcpStream, code: u16, ty: &str, body: &str) {
    let _ = write!(
        s,
        "HTTP/1.1 {code} X\r\nContent-Type: {ty}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.shutdown(Shutdown::Write);
}

fn sse(delta: Value, finish: &str) -> String {
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"id":"1","object":"chat.completion.chunk","created":0,"model":"x","choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
        json!({"id":"1","object":"chat.completion.chunk","created":0,"model":"x","choices":[{"index":0,"delta":{},"finish_reason":finish}]}),
    )
}

fn text(t: &str) -> Reply {
    Reply::Sse(sse(json!({"role":"assistant","content":t}), "stop"))
}

fn call(id: &str, name: &str, input: Value) -> Reply {
    Reply::Sse(sse(
        json!({"role":"assistant","tool_calls":[{"index":0,"id":id,"type":"function",
            "function":{"name":name,"arguments":input.to_string()}}]}),
        "tool_calls",
    ))
}

struct Rig {
    // Dropped in this order: the engine stops before its folders go, and the
    // lock is held until the last late save has nowhere wrong to land.
    engine: Engine,
    ws: TempDir,
    _data: TempDir,
    _lock: MutexGuard<'static, ()>,
}

impl Rig {
    fn new(server: &Server) -> Rig {
        let lock = env_lock();
        let data = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", data.path());
        let ws = tempfile::tempdir().unwrap();
        config::save(&Config {
            custom: vec![Provider {
                id: "mock".into(),
                name: "Mock".into(),
                base_url: server.url.clone(),
                key_name: "Mock".into(),
                keys_url: None,
                example: "mock/x".into(),
                local: Some(true),
            }],
            model: "mock/x".into(),
            workspace: ws.path().to_string_lossy().into_owned(),
            mode: Mode::Auto,
            memory: Some(false),
            ..Config::default()
        })
        .unwrap();
        Rig {
            _lock: lock,
            _data: data,
            ws,
            engine: Engine::new(Arc::new(|| {})),
        }
    }

    fn seed_history(&self) {
        history::save_chat(&Chat {
            id: "c1".into(),
            title: Some("Old".into()),
            messages: Some(vec![
                json!({"id":"m1","role":"user","parts":[{"type":"text","text":"first"}]}),
                json!({"id":"m2","role":"assistant","parts":[{"type":"text","text":"reply"}]}),
            ]),
            workspace: Some(self.ws.path().to_string_lossy().into_owned()),
            ..Chat::default()
        })
        .unwrap();
    }

    fn send(&self, prompt: &str) {
        self.send_to("c1", prompt);
    }

    fn send_to(&self, chat: &str, prompt: &str) {
        self.send_in(chat, prompt, self.ws.path());
    }

    fn send_in(&self, chat: &str, prompt: &str, folder: &Path) {
        self.engine.send(Cmd::Send {
            turn: 1,
            chat_id: chat.into(),
            prompt: prompt.into(),
            skill: None,
            files: vec![],
            retry: false,
            mode: Mode::Auto,
            workspace: folder.to_string_lossy().into_owned(),
        });
    }

    fn cancel(&self, chat: &str) {
        self.engine.send(Cmd::Cancel {
            chat_id: chat.into(),
        });
    }

    /// Hand every event over until `stop` says so.
    fn events_until(&self, what: &str, mut stop: impl FnMut(Marked) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            for m in self.engine.poll() {
                if stop(m) {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    /// Wait for an event of one chat.
    fn event(&self, chat: &str, what: &str, mut want: impl FnMut(&Ev) -> bool) {
        self.events_until(what, |m| m.chat_id.as_deref() == Some(chat) && want(&m.ev));
    }

    /// Poll events (approving every ask) until `stop` says so.
    fn run_until(&self, what: &str, mut stop: impl FnMut(&Ev) -> bool) {
        self.events_until(what, |m| {
            let done = stop(&m.ev);
            if let Ev::Approval { reply, .. } = m.ev {
                let _ = reply.send(Decision::Run);
            }
            done
        });
    }

    fn turn_done(&self) {
        self.run_until("TurnDone", |e| matches!(e, Ev::TurnDone { .. }));
    }
}

fn wait(what: &str, ok: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !ok() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn saved() -> Vec<Value> {
    saved_in("c1")
}

fn saved_in(chat: &str) -> Vec<Value> {
    history::load_chat(chat)
        .ok()
        .and_then(|c| c.messages)
        .unwrap_or_default()
}

/// A rate limit must not replace the whole saved chat with the last prompt.
#[test]
fn failed_request_keeps_saved_history() {
    let server = serve(|_, _| Reply::Status(400, r#"{"error":{"message":"rate limited"}}"#));
    let rig = Rig::new(&server);
    rig.seed_history();
    rig.send("second");
    rig.turn_done();
    let msgs = saved();
    assert_eq!(msgs.len(), 3, "{msgs:?}");
    assert_eq!(msgs[0]["id"], "m1");
    assert_eq!(msgs[1]["id"], "m2");
    assert_eq!(msgs[2]["parts"][0]["text"], "second");
}

/// Tools that already ran stay in the transcript when a later step fails.
#[test]
fn failure_after_a_tool_keeps_the_tool() {
    let server = serve(|n, _| match n {
        1 => call("w1", "write_file", json!({"path":"a.txt","content":"hi"})),
        _ => Reply::Status(400, r#"{"error":{"message":"boom"}}"#),
    });
    let rig = Rig::new(&server);
    rig.seed_history();
    rig.send("write it");
    rig.turn_done();
    let msgs = saved();
    assert_eq!(msgs.len(), 4, "{msgs:?}");
    assert_eq!(msgs[3]["parts"][0]["type"], "tool-write_file");
    assert_eq!(msgs[3]["parts"][0]["state"], "output-available");
}

/// Stop keeps the prompt and the finished tools, so the next turn knows
/// which files already changed.
#[test]
fn stopped_reply_is_saved() {
    let server = serve(|n, _| match n {
        1 => call("w1", "write_file", json!({"path":"a.txt","content":"hi"})),
        2 => Reply::Hang,
        _ => text("ok"),
    });
    let rig = Rig::new(&server);
    rig.seed_history();
    rig.send("write it");
    wait("second request", || server.seen.lock().unwrap().len() == 2);
    rig.cancel("c1");
    wait("client hang-up", || {
        server.closed.load(Ordering::SeqCst) == 1
    });
    rig.send("and now?");
    rig.turn_done();
    let sent = server.seen.lock().unwrap().last().unwrap().clone();
    assert!(
        sent.contains("write it"),
        "stopped prompt forgotten: {sent}"
    );
    assert!(sent.contains("a.txt"), "finished tool forgotten: {sent}");
    assert_eq!(saved().len(), 6);
}

/// Opening the model list mid-reply must not detach the turn from Stop.
#[test]
fn fetching_models_does_not_detach_the_turn() {
    let server = serve(|_, _| Reply::Hang);
    let rig = Rig::new(&server);
    rig.send("go");
    wait("chat request", || server.seen.lock().unwrap().len() == 1);
    rig.engine.send(Cmd::FetchModels);
    rig.run_until("Models", |e| matches!(e, Ev::Models(_)));
    rig.cancel("c1");
    wait("Stop to close the request", || {
        server.closed.load(Ordering::SeqCst) == 1
    });
}

/// Neither the stop-time save, the periodic one nor a queued turn may bring a
/// deleted chat back.
#[test]
fn deleted_chat_stays_deleted() {
    let server = serve(|_, _| Reply::Stall("two words"));
    let mut rig = Rig::new(&server);
    let every = Duration::from_millis(20);
    rig.engine = Engine::with_autosave(Arc::new(|| {}), every);
    let chats = ["c1", "c2", "c3", "c4", "c5"];
    for c in &chats[..MAX_RUNNING] {
        rig.send_to(c, "go");
    }
    wait("four requests", || server.seen.lock().unwrap().len() == 4);
    rig.send_to("c5", "go");
    rig.event("c5", "c5 to wait", |e| matches!(e, Ev::Waiting));
    wait("the periodic save", || {
        chats[..4].iter().any(|c| saved_in(c).len() == 2)
    });
    // The waiting one first, so it can't slip into a freed place.
    for c in chats.iter().rev() {
        rig.engine.send(Cmd::Delete {
            chat_id: (*c).into(),
        });
        rig.event(c, "Saved", |e| matches!(e, Ev::Saved));
        rig.cancel(c);
    }
    wait("client hang-ups", || {
        server.closed.load(Ordering::SeqCst) == MAX_RUNNING
    });
    std::thread::sleep(every * 10);
    for c in chats {
        assert!(!history::chat_exists(c), "{c} came back");
    }
    assert_eq!(server.seen.lock().unwrap().len(), MAX_RUNNING);
}

/// A chat works in its own folder even when the app's current one differs.
#[test]
fn turn_runs_in_the_chats_folder() {
    let server = serve(|n, _| match n {
        1 => call("w1", "write_file", json!({"path":"a.txt","content":"hi"})),
        _ => text("ok"),
    });
    let rig = Rig::new(&server);
    let own = tempfile::tempdir().unwrap();
    let own_path = own.path().to_string_lossy().into_owned();
    rig.engine.send(Cmd::Send {
        turn: 1,
        chat_id: "c1".into(),
        prompt: "go".into(),
        skill: None,
        files: vec![],
        workspace: own_path.clone(),
        retry: false,
        mode: Mode::Auto,
    });
    rig.turn_done();
    assert!(own.path().join("a.txt").exists());
    assert!(!rig.ws.path().join("a.txt").exists());
    let chat = history::load_chat("c1").unwrap();
    assert_eq!(chat.workspace, Some(own_path));
}

/// Overflowing after a command ran must not run the command again.
#[test]
fn overflow_after_a_tool_does_not_restart_the_turn() {
    let server = serve(|n, _| match n {
        1 => call("w1", "write_file", json!({"path":"a.txt","content":"hi"})),
        _ => Reply::Status(400, r#"{"error":{"message":"maximum context length"}}"#),
    });
    let rig = Rig::new(&server);
    rig.send("go");
    rig.turn_done();
    assert_eq!(server.seen.lock().unwrap().len(), 2, "turn was restarted");
    assert_eq!(saved().len(), 2);
}

/// An overflow shrinks the window for this chat and leaves the settings alone.
#[test]
fn overflow_retry_shrinks_only_this_chat() {
    let server = serve(|n, _| match n {
        1 => Reply::Status(400, r#"{"error":{"message":"maximum context length"}}"#),
        _ => text("done"),
    });
    let rig = Rig::new(&server);
    let before = config::load().unwrap();
    rig.send("go");
    rig.turn_done();
    let chat = history::load_chat("c1").unwrap();
    assert_eq!(chat.window_caps.unwrap()["mock/x"], 16_000);
    assert_eq!(saved().len(), 2);
    assert_eq!(config::load().unwrap(), before);
}

/// Listing models records the sizes the provider reports, for chats to use.
#[test]
fn model_list_saves_reported_windows() {
    let server = serve(|_, _| text("hi"));
    let rig = Rig::new(&server);
    rig.engine.send(Cmd::FetchModels);
    rig.run_until("Models", |e| matches!(e, Ev::Models(_)));
    let window = |m: &str| config::effective_window(&config::load().unwrap(), m);
    assert_eq!(window("mock/x"), 131_072);
    assert_eq!(window("mock/y"), config::FALLBACK_WINDOW);
    assert_eq!(window("mock/z"), config::FALLBACK_WINDOW);
}

/// Stop during a slow hook: the write it was guarding never happens.
#[test]
fn stop_during_a_hook_prevents_the_write() {
    let server = serve(|_, _| call("w1", "write_file", json!({"path":"a.txt","content":"hi"})));
    let rig = Rig::new(&server);
    let slow = if cfg!(windows) {
        "echo x> started.txt & ping -n 2 127.0.0.1 >NUL"
    } else {
        "echo x > started.txt; sleep 1"
    };
    config::update(|c| {
        c.hooks.insert(
            "PreToolUse".into(),
            vec![json!({"hooks":[{"type":"command","command":slow}]})],
        );
    })
    .unwrap();
    rig.send("go");
    wait("the hook to start", || {
        rig.ws.path().join("started.txt").exists()
    });
    rig.cancel("c1");
    // Stop is immediate: it doesn't wait for the hook.
    let asked = Instant::now();
    rig.run_until("Saved", |e| matches!(e, Ev::Saved));
    assert!(asked.elapsed() < Duration::from_millis(700));
    std::thread::sleep(Duration::from_millis(1800));
    assert!(!rig.ws.path().join("a.txt").exists());
}

/// A call stopped on its approval card never ran, and is saved as such.
#[test]
fn stop_on_the_approval_card_says_not_run() {
    let server = serve(|_, _| call("w1", "write_file", json!({"path":"a.txt","content":"hi"})));
    let rig = Rig::new(&server);
    config::update(|c| c.mode = Mode::Ask).unwrap();
    rig.send("go");
    let end = Instant::now() + Duration::from_secs(10);
    let reply = loop {
        assert!(Instant::now() < end, "no approval card");
        let ask = rig.engine.poll().into_iter().find_map(|m| match m.ev {
            Ev::Approval { reply, .. } => Some(reply),
            _ => None,
        });
        if let Some(r) = ask {
            break r;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    rig.cancel("c1");
    rig.run_until("Saved", |e| matches!(e, Ev::Saved));
    drop(reply);
    assert_eq!(saved()[1]["parts"][0]["output"], crate::logic::NOT_RUN_TOOL);
}

/// Closing the app mid-reply keeps the text that had arrived (#136).
#[test]
fn quit_during_reply_saves_partial_text() {
    let server = serve(|_, _| Reply::Stall("two words"));
    let rig = Rig::new(&server);
    rig.seed_history();
    rig.send("go");
    rig.run_until("text", |e| matches!(e, Ev::TextDelta(_)));
    assert!(rig.engine.shutdown(Duration::from_secs(2)));
    let msgs = saved();
    assert_eq!(msgs.len(), 4, "{msgs:?}");
    assert_eq!(msgs[3]["parts"].as_array().unwrap().len(), 1, "{msgs:?}");
    assert_eq!(msgs[3]["parts"][0]["text"], "two words");
}

/// A crash or power cut loses little: text is written while it streams, and
/// those writes never undo a delete.
#[test]
fn long_reply_is_saved_while_streaming() {
    let server = serve(|_, _| Reply::Stall("two words"));
    let mut rig = Rig::new(&server);
    let every = Duration::from_millis(20);
    rig.engine = Engine::with_autosave(Arc::new(|| {}), every);
    rig.seed_history();
    rig.send("go");
    wait("the periodic save", || saved().len() == 4);
    assert_eq!(saved()[3]["parts"][0]["text"], "two words");
    rig.engine.send(Cmd::Delete {
        chat_id: "c1".into(),
    });
    rig.run_until("Saved", |e| matches!(e, Ev::Saved));
    std::thread::sleep(every * 5);
    assert!(!history::chat_exists("c1"));
}

/// Whether the process is still doing anything: a zombie has ended.
#[cfg(unix)]
fn alive(pid: &str) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// Stop ends what the command started, not only the shell (#138).
#[cfg(unix)]
#[test]
fn stop_ends_grandchildren() {
    let server = serve(|_, _| {
        let command = "sh -c 'sleep 60 & echo $! > pid.txt; wait'";
        call("b1", "bash", json!({ "command": command }))
    });
    let rig = Rig::new(&server);
    rig.send("go");
    rig.run_until("the ask", |e| matches!(e, Ev::Approval { .. }));
    let file = rig.ws.path().join("pid.txt");
    let pid = || std::fs::read_to_string(&file).unwrap_or_default();
    wait("the grandchild", || pid().ends_with('\n'));
    let pid = pid().trim().to_string();
    assert!(alive(&pid));
    rig.cancel("c1");
    wait("the grandchild to end", || !alive(&pid));
}

/// The Windows twin: a ping that keeps writing until something ends it.
#[cfg(windows)]
#[test]
fn stop_ends_grandchildren() {
    let server = serve(|_, _| {
        let command = "start /b ping -n 60 127.0.0.1 > ticks.txt & ping -n 60 127.0.0.1 >nul";
        call("b1", "bash", json!({ "command": command }))
    });
    let rig = Rig::new(&server);
    rig.send("go");
    rig.run_until("the ask", |e| matches!(e, Ev::Approval { .. }));
    let file = rig.ws.path().join("ticks.txt");
    let size = || std::fs::metadata(&file).map_or(0, |m| m.len());
    wait("the grandchild", || size() > 0);
    rig.cancel("c1");
    rig.run_until("Saved", |e| matches!(e, Ev::Saved));
    std::thread::sleep(Duration::from_millis(500));
    let stopped_at = size();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(size(), stopped_at, "ping is still writing");
}

#[test]
fn two_chats_run_together() {
    let server = serve(|_, _| Reply::Hang);
    let rig = Rig::new(&server);
    rig.send_to("a", "in a");
    rig.send_to("b", "in b");
    wait("both requests", || server.seen.lock().unwrap().len() == 2);
    assert_eq!(server.closed.load(Ordering::SeqCst), 0);
}

#[test]
fn cancel_stops_only_one() {
    let server = serve(|_, _| Reply::Hang);
    let rig = Rig::new(&server);
    rig.send_to("a", "in a");
    rig.send_to("b", "in b");
    wait("both requests", || server.seen.lock().unwrap().len() == 2);
    rig.cancel("a");
    rig.event("a", "Saved", |e| matches!(e, Ev::Saved));
    wait("a to hang up", || server.closed.load(Ordering::SeqCst) == 1);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(server.closed.load(Ordering::SeqCst), 1, "b was stopped too");
}

/// Both turns are mid-request at once, so a workspace shared between them
/// would put one file in the wrong folder.
#[test]
fn parallel_chats_write_to_their_own_folders() {
    let both = Arc::new(std::sync::Barrier::new(2));
    let server = serve(move |_, body| {
        if body.contains(r#""role":"tool""#) {
            return text("ok");
        }
        both.wait();
        let file = if body.contains("in-a") {
            "a.txt"
        } else {
            "b.txt"
        };
        call("w1", "write_file", json!({"path":file,"content":"hi"}))
    });
    let rig = Rig::new(&server);
    let other = tempfile::tempdir().unwrap();
    rig.send_to("a", "in-a");
    rig.send_in("b", "in-b", other.path());
    let mut done = 0;
    rig.run_until("both turns", |e| {
        done += usize::from(matches!(e, Ev::TurnDone { .. }));
        done == 2
    });
    assert!(rig.ws.path().join("a.txt").exists());
    assert!(other.path().join("b.txt").exists());
    assert!(!rig.ws.path().join("b.txt").exists());
    assert!(!other.path().join("a.txt").exists());
}

#[test]
fn fifth_chat_waits() {
    let release = Arc::new(AtomicBool::new(false));
    let release2 = release.clone();
    let server = serve(move |_, body| {
        if body.contains("in c1") {
            while !release2.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            return text("done");
        }
        Reply::Hang
    });
    let rig = Rig::new(&server);
    for c in ["c1", "c2", "c3", "c4"] {
        rig.send_to(c, &format!("in {c}"));
    }
    wait("four requests", || server.seen.lock().unwrap().len() == 4);
    rig.send_to("c5", "in c5");
    rig.event("c5", "Waiting", |e| matches!(e, Ev::Waiting));
    // Its prompt is on disk while it waits, so the chat can be reopened.
    assert_eq!(saved_in("c5").len(), 1);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(server.seen.lock().unwrap().len(), 4);
    release.store(true, Ordering::SeqCst);
    rig.event("c5", "Started", |e| matches!(e, Ev::Started));
    wait("the fifth request", || {
        server.seen.lock().unwrap().len() == 5
    });
    let sent = server.seen.lock().unwrap()[4].clone();
    assert_eq!(sent.matches("in c5").count(), 1, "prompt sent once: {sent}");
}

#[test]
fn cancelled_waiting_chat_never_starts() {
    let server = serve(|_, _| Reply::Hang);
    let rig = Rig::new(&server);
    for c in ["c1", "c2", "c3", "c4"] {
        rig.send_to(c, "go");
    }
    wait("four requests", || server.seen.lock().unwrap().len() == 4);
    rig.send_to("c5", "in c5");
    rig.event("c5", "Waiting", |e| matches!(e, Ev::Waiting));
    rig.cancel("c5");
    rig.cancel("c1");
    wait("c1 to hang up", || {
        server.closed.load(Ordering::SeqCst) == 1
    });
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(server.seen.lock().unwrap().len(), 4);
    assert_eq!(saved_in("c5").len(), 1);
}

#[test]
fn same_chat_never_runs_twice() {
    let server = serve(|_, _| Reply::Hang);
    let rig = Rig::new(&server);
    rig.send("first");
    wait("first request", || server.seen.lock().unwrap().len() == 1);
    rig.send("second");
    wait("second request", || server.seen.lock().unwrap().len() == 2);
    wait("the first to hang up", || {
        server.closed.load(Ordering::SeqCst) == 1
    });
    let sent = server.seen.lock().unwrap()[1].clone();
    assert!(sent.contains("first"), "replaced turn not saved: {sent}");
    assert_eq!(saved().len(), 2);
}

/// Stopping a turn that takes a while to unwind (compaction in a hook) holds
/// up neither that Stop's save nor anyone else's commands.
#[test]
fn slow_stop_does_not_delay_other_chats() {
    let server = serve(|_, _| text("ok"));
    let rig = Rig::new(&server);
    rig.seed_history();
    let slow = if cfg!(windows) {
        "echo x> started.txt & ping -n 4 127.0.0.1 >NUL"
    } else {
        "echo x > started.txt; sleep 3"
    };
    config::update(|c| {
        c.hooks
            .insert("PreCompact".into(), vec![json!({"command": slow})]);
    })
    .unwrap();
    rig.engine.send(Cmd::Compact {
        turn: 1,
        chat_id: "c1".into(),
        workspace: rig.ws.path().to_string_lossy().into_owned(),
    });
    wait("the hook to start", || {
        rig.ws.path().join("started.txt").exists()
    });
    let asked = Instant::now();
    rig.cancel("c1");
    rig.send_to("b", "go");
    rig.event("b", "b's reply", |e| matches!(e, Ev::TurnDone { .. }));
    assert!(asked.elapsed() < Duration::from_millis(1500));
}

#[test]
fn shutdown_saves_every_chat() {
    let server = serve(|_, _| Reply::Stall("two words"));
    let rig = Rig::new(&server);
    let chats = ["a", "b", "c", "d"];
    for c in chats {
        rig.send_to(c, "go");
    }
    let mut got = 0;
    rig.run_until("text in every chat", |e| {
        got += usize::from(matches!(e, Ev::TextDelta(_)));
        got == chats.len()
    });
    rig.send_to("e", "queued");
    assert!(rig.engine.shutdown(Duration::from_secs(2)));
    for c in chats {
        assert_eq!(saved_in(c)[1]["parts"][0]["text"], "two words", "{c}");
    }
    assert_eq!(saved_in("e").len(), 1);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(server.seen.lock().unwrap().len(), 4, "e started on exit");
}

/// Waits for the next question and hands back what answers it.
fn question(
    rig: &Rig,
) -> (
    String,
    Question,
    tokio::sync::oneshot::Sender<Option<String>>,
) {
    let mut got = None;
    rig.events_until("a question", |m| {
        if let Ev::Question {
            id,
            question,
            reply,
        } = m.ev
        {
            got = Some((id, question, reply));
        }
        got.is_some()
    });
    got.unwrap()
}

fn ask() -> Reply {
    call(
        "q1",
        "ask_user",
        json!({"question":"Which?","options":["red","blue"]}),
    )
}

#[test]
fn question_answer_reaches_the_model() {
    let server = serve(|n, _| match n {
        1 => ask(),
        _ => text("ok"),
    });
    let rig = Rig::new(&server);
    rig.send("go");
    let (id, asked, reply) = question(&rig);
    assert_eq!(id, "q1", "the card belongs to the tool call");
    assert!(matches!(asked, Question::Choice { options, .. } if options.len() == 2));
    reply.send(Some("teal-ish".into())).unwrap();
    rig.turn_done();
    let sent = server.seen.lock().unwrap()[1].clone();
    assert!(sent.contains("teal-ish"), "{sent}");
    assert!(server.seen.lock().unwrap()[0].contains("exit_plan_mode"));
}

#[test]
fn stop_during_a_question_saves_the_partial_reply() {
    let server = serve(|_, _| {
        Reply::Sse(sse(
            json!({"role":"assistant","content":"Before I start:","tool_calls":[{"index":0,
                "id":"q1","type":"function","function":{"name":"ask_user",
                "arguments":r#"{"question":"Which?","options":["a","b"]}"#}}]}),
            "tool_calls",
        ))
    });
    let rig = Rig::new(&server);
    rig.send("go");
    let (_, _, reply) = question(&rig);
    rig.cancel("c1");
    rig.event("c1", "Saved", |e| matches!(e, Ev::Saved));
    wait("the question to be dropped", || reply.is_closed());
    let msgs = saved();
    assert_eq!(msgs[1]["parts"][0]["text"], "Before I start:", "{msgs:?}");
    assert_eq!(msgs[1]["parts"][1]["output"], crate::logic::NOT_RUN_TOOL);
    assert_eq!(server.seen.lock().unwrap().len(), 1);
}

/// Approving a plan is saved, so the next turn doesn't start in Plan again.
#[test]
fn approved_plan_saves_auto_mode() {
    let server = serve(|n, _| match n {
        1 => call("p1", "exit_plan_mode", json!({"plan":"do it"})),
        _ => text("ok"),
    });
    let rig = Rig::new(&server);
    config::update(|c| c.mode = Mode::Plan).unwrap();
    rig.send("go");
    let (_, _, reply) = question(&rig);
    reply.send(Some(PLAN_APPROVED.into())).unwrap();
    rig.turn_done();
    assert_eq!(config::load().unwrap().mode, Mode::Auto);
}

#[test]
fn approval_carries_the_diff_and_the_write_is_reported() {
    let server = serve(|n, _| match n {
        1 => call(
            "w1",
            "write_file",
            json!({"path":"a.txt","content":"new\n"}),
        ),
        _ => text("ok"),
    });
    let rig = Rig::new(&server);
    std::fs::write(rig.ws.path().join("a.txt"), "old\n").unwrap();
    config::update(|c| c.mode = Mode::Ask).unwrap();
    rig.send("go");
    let (mut asked, mut reported) = (None, None);
    rig.events_until("TurnDone", |m| match m.ev {
        Ev::Approval { change, reply, .. } => {
            asked = change;
            let _ = reply.send(Decision::Run);
            false
        }
        Ev::FileChanged {
            path,
            before,
            after,
            omitted,
        } => {
            reported = Some((path, before, after, omitted));
            false
        }
        e => matches!(e, Ev::TurnDone { .. }),
    });
    let change = asked.expect("diff on the approval");
    assert_eq!(
        (change.path.as_str(), change.added, change.removed),
        ("a.txt", 1, 1)
    );
    let want = (
        "a.txt".to_string(),
        Some(b"old\n".to_vec()),
        b"new\n".to_vec(),
        false,
    );
    assert_eq!(reported, Some(want));
}

#[test]
fn retry_does_not_repeat_the_prompt() {
    let server = serve(|n, _| {
        text(if n == 1 {
            "first answer"
        } else {
            "second answer"
        })
    });
    let rig = Rig::new(&server);
    rig.send("go");
    rig.turn_done();
    rig.engine.send(Cmd::Send {
        turn: 2,
        chat_id: "c1".into(),
        prompt: "go".into(),
        skill: None,
        files: vec![],
        workspace: rig.ws.path().to_string_lossy().into_owned(),
        retry: true,
        mode: Mode::Auto,
    });
    rig.turn_done();
    let msgs = saved();
    assert_eq!(msgs.len(), 2, "{msgs:?}");
    assert_eq!(msgs[1]["parts"][0]["text"], "second answer");
    let sent = server.seen.lock().unwrap()[1].clone();
    assert!(!sent.contains("first answer"), "{sent}");
}

/// Send "first" again in the seeded chat, whose reply is "reply".
fn retry_first(rig: &Rig) {
    rig.seed_history();
    rig.engine.send(Cmd::Send {
        turn: 2,
        chat_id: "c1".into(),
        prompt: "first".into(),
        skill: None,
        files: vec![],
        workspace: rig.ws.path().to_string_lossy().into_owned(),
        retry: true,
        mode: Mode::Auto,
    });
}

#[test]
fn failed_retry_keeps_the_old_reply() {
    let server = serve(|_, _| Reply::Status(400, "{}"));
    let rig = Rig::new(&server);
    retry_first(&rig);
    rig.turn_done();
    let msgs = saved();
    assert_eq!(msgs.len(), 2, "{msgs:?}");
    assert_eq!(msgs[1]["parts"][0]["text"], "reply");
    let sent = server.seen.lock().unwrap()[0].clone();
    assert!(!sent.contains("reply"), "the model starts afresh: {sent}");
}

#[test]
fn stopped_retry_keeps_the_old_reply() {
    let server = serve(|_, _| Reply::Hang);
    let rig = Rig::new(&server);
    retry_first(&rig);
    wait("the request", || !server.seen.lock().unwrap().is_empty());
    assert_eq!(saved().len(), 2, "kept on disk while the retry runs");
    rig.cancel("c1");
    rig.event("c1", "Saved", |e| matches!(e, Ev::Saved));
    let msgs = saved();
    assert_eq!(msgs.len(), 2, "{msgs:?}");
    assert_eq!(msgs[1]["parts"][0]["text"], "reply");
}

/// A chat that waits keeps the mode it was sent in, even if another chat's
/// approved plan has turned Auto on since.
#[test]
fn waiting_chat_keeps_its_mode() {
    let release = Arc::new(AtomicBool::new(false));
    let release2 = release.clone();
    let server = serve(move |_, body| {
        if body.contains("in c5") {
            return call("w", "write_file", json!({"path": "f.txt", "content": "x"}));
        }
        while !release2.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
        text("done")
    });
    let rig = Rig::new(&server); // saved settings: Auto
    for c in ["c1", "c2", "c3", "c4"] {
        rig.send_to(c, &format!("in {c}"));
    }
    wait("four requests", || server.seen.lock().unwrap().len() == 4);
    rig.engine.send(Cmd::Send {
        turn: 1,
        chat_id: "c5".into(),
        prompt: "in c5".into(),
        skill: None,
        files: vec![],
        workspace: rig.ws.path().to_string_lossy().into_owned(),
        retry: false,
        mode: Mode::Ask,
    });
    rig.event("c5", "Waiting", |e| matches!(e, Ev::Waiting));
    release.store(true, Ordering::SeqCst);
    rig.event("c5", "Approval", |e| matches!(e, Ev::Approval { .. }));
    assert!(!rig.ws.path().join("f.txt").exists());
}

/// Switching mode while a turn is busy saves immediately without changing the
/// in-flight turn's mode, and takes effect on the next turn.
#[test]
fn busy_mode_switch_applies_to_next_turn() {
    let server = serve(|n, _| match n {
        1 => call("w1", "write_file", json!({"path":"f1.txt","content":"a"})),
        2 => text("turn 1 done"),
        3 => call("w2", "write_file", json!({"path":"f2.txt","content":"b"})),
        _ => text("turn 2 done"),
    });
    let rig = Rig::new(&server);
    config::update(|c| c.mode = Mode::Ask).unwrap();

    // Turn 1 starts in Ask and pauses for approval.
    rig.engine.send(Cmd::Send {
        turn: 1,
        chat_id: "c1".into(),
        prompt: "first".into(),
        skill: None,
        files: vec![],
        workspace: rig.ws.path().to_string_lossy().into_owned(),
        retry: false,
        mode: Mode::Ask,
    });
    let mut reply = None;
    rig.events_until("Approval", |m| match m.ev {
        Ev::Approval { reply: r, .. } => {
            reply = Some(r);
            true
        }
        _ => false,
    });

    // Mode switch while busy persists to config immediately.
    config::update(|c| c.mode = Mode::Auto).unwrap();
    assert_eq!(config::load().unwrap().mode, Mode::Auto);

    // Finish Turn 1 (still running under its snapshotted Ask mode).
    reply.unwrap().send(Decision::Run).unwrap();
    rig.turn_done();
    let f1 = std::fs::read_to_string(rig.ws.path().join("f1.txt")).unwrap();
    assert_eq!(f1, "a");

    // Turn 2 picks up Auto and writes without asking.
    rig.engine.send(Cmd::Send {
        turn: 2,
        chat_id: "c1".into(),
        prompt: "second".into(),
        skill: None,
        files: vec![],
        workspace: rig.ws.path().to_string_lossy().into_owned(),
        retry: false,
        mode: Mode::Auto,
    });
    rig.turn_done();
    let f2 = std::fs::read_to_string(rig.ws.path().join("f2.txt")).unwrap();
    assert_eq!(f2, "b");
}
