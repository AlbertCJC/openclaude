//! The engine bridge driven end to end against a scripted local provider:
//! what survives on disk when a turn fails or is stopped.

use crate::engine::{Cmd, Engine, Ev};
use oc_core::config::{self, Config, Mode, Provider};
use oc_core::history::{self, Chat};
use oc_core::policy::Decision;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// `OPENCLAUDE_DATA` is process-global: one engine test at a time.
fn env_lock() -> MutexGuard<'static, ()> {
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
        self.engine.send(Cmd::Send {
            turn: 1,
            chat_id: "c1".into(),
            prompt: prompt.into(),
            skill: None,
            files: vec![],
            workspace: self.ws.path().to_string_lossy().into_owned(),
        });
    }

    /// Poll events (approving every ask) until `stop` says so.
    fn run_until(&self, what: &str, mut stop: impl FnMut(&Ev) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            for m in self.engine.poll() {
                let done = stop(&m.ev);
                if let Ev::Approval { reply, .. } = m.ev {
                    let _ = reply.send(Decision::Run);
                }
                if done {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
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
    history::load_chat("c1")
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
    rig.engine.send(Cmd::Cancel);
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
    rig.engine.send(Cmd::Cancel);
    wait("Stop to close the request", || {
        server.closed.load(Ordering::SeqCst) == 1
    });
}

/// Deleting the chat whose reply is running must not let the stop-time save
/// bring the file back.
#[test]
fn deleted_running_chat_stays_deleted() {
    let server = serve(|_, _| Reply::Hang);
    let rig = Rig::new(&server);
    rig.seed_history();
    rig.send("go");
    wait("chat request", || server.seen.lock().unwrap().len() == 1);
    rig.engine.send(Cmd::Delete {
        chat_id: "c1".into(),
    });
    rig.run_until("Saved", |e| matches!(e, Ev::Saved { .. }));
    rig.engine.send(Cmd::Cancel);
    wait("client hang-up", || {
        server.closed.load(Ordering::SeqCst) == 1
    });
    std::thread::sleep(Duration::from_millis(100));
    assert!(!history::chat_exists("c1"));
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
    rig.engine.send(Cmd::Cancel);
    // Stop is immediate: it doesn't wait for the hook.
    let asked = Instant::now();
    rig.run_until("Saved", |e| matches!(e, Ev::Saved { .. }));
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
    rig.engine.send(Cmd::Cancel);
    rig.run_until("Saved", |e| matches!(e, Ev::Saved { .. }));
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
    rig.run_until("Saved", |e| matches!(e, Ev::Saved { .. }));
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
    rig.engine.send(Cmd::Cancel);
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
    rig.engine.send(Cmd::Cancel);
    rig.run_until("Saved", |e| matches!(e, Ev::Saved { .. }));
    std::thread::sleep(Duration::from_millis(500));
    let stopped_at = size();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(size(), stopped_at, "ping is still writing");
}
