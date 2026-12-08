//! The agent loop — `prepare` (system prompt + tool registry + policy ctx) and
//! one turn of stream → approve → execute → continue, capped at 20 steps
//! (`stopWhen: isStepCount(20)`).
//!
//! Approval design (#20 port): a call that `Ask`s does NOT execute; the caller's
//! approval callback answers (CLI: y/N on stdin, tests: scripted answers), an
//! approval runs exactly that call with exactly that input, a denial becomes
//! the tool result and the loop continues, and a second approve for a call id
//! already approved in this turn is refused (`USED_APPROVALS`).
//!
//! Web divergence: the chat route's HMAC-signed approval parts exist because
//! the browser replays the whole transcript back to the server; Rust approvals
//! are in-process callbacks, so only the in-process used-id guard is needed.
//! Headless runs (schedules) turn every `Ask` into a denial — "Scheduled run:
//! no one to approve" — exactly like lib/schedule.ts's toolApproval wrapper.

use crate::config::{Config, Effort};
use crate::jail::{set_workspace, unsafe_workspace};
use crate::policy::{approval_policy, Decision, PolicyCtx};
use crate::prompt::build_system;
use crate::provider::{ChatClient, Completion, Msg, ProviderError, ToolCall};
use crate::tools::{self, WRITE_TOOLS};
use serde_json::Value;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
/// The approval callback: answers whether one specific tool call may run.
pub type ApprovalCb = Arc<dyn Fn(ToolCall) -> BoxFuture<Decision> + Send + Sync>;

/// Everything a turn needs: the system prompt and the policy context.
#[derive(Debug)]
pub struct Prepared {
    pub system: String,
    pub policy: PolicyCtx,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
}

/// `prepareAgent`: validate the workspace (same user-facing error), scope the
/// jail to it, build the system prompt and the policy context.
pub fn prepare(c: &Config, prompt: &str, headless: bool) -> Result<Prepared, String> {
    if c.workspace.is_empty() || unsafe_workspace(&c.workspace) {
        return Err(
            "Open a project folder first. Your home folder or a drive root is too broad to work in."
                .to_string(),
        );
    }
    set_workspace(&c.workspace);
    Ok(Prepared {
        system: build_system(c),
        policy: PolicyCtx {
            mode: c.mode,
            allow_bash: c.allow_bash.clone(),
            deny_rules: c.deny_rules.clone().unwrap_or_default(),
            ask_rules: c.ask_rules.clone().unwrap_or_default(),
            is_write: false,
            user_prompt: prompt.to_string(),
            headless,
            allowed_tools: Vec::new(),
        },
    })
}

#[derive(Debug)]
pub struct TurnResult {
    pub text: String,
    pub steps: usize,
}

const MAX_STEPS: usize = 20;

/// One user turn: stream, run/approve/execute tool calls, repeat until the
/// model answers with text only or the step cap hits.
pub async fn run_turn(
    client: &ChatClient,
    prepared: &Prepared,
    prompt: &str,
    effort: Effort,
    approval: &ApprovalCb,
    on_text: &mut dyn FnMut(&str),
) -> Result<TurnResult, AgentError> {
    let tool_defs = tools::tool_defs();
    let mut messages = vec![Msg::User {
        content: prompt.to_string(),
    }];
    let mut used: HashSet<String> = HashSet::new();
    let mut text = String::new();
    let mut steps = 0;

    for _ in 0..MAX_STEPS {
        steps += 1;
        let completion = client
            .chat(&prepared.system, &messages, &tool_defs, effort, on_text)
            .await?;
        text = completion.content.clone();
        if completion.tool_calls.is_empty() {
            return Ok(TurnResult { text, steps });
        }
        messages.push(assistant_msg(&completion));
        for call in &completion.tool_calls {
            let content = run_call(call, prepared, approval, &mut used).await;
            messages.push(Msg::Tool {
                tool_call_id: call.id.clone(),
                content,
            });
        }
    }
    Ok(TurnResult { text, steps })
}

fn assistant_msg(c: &Completion) -> Msg {
    Msg::Assistant {
        content: if c.content.is_empty() {
            None
        } else {
            Some(c.content.clone())
        },
        tool_calls: c.tool_calls.clone(),
    }
}

async fn run_call(
    call: &ToolCall,
    prepared: &Prepared,
    approval: &ApprovalCb,
    used: &mut HashSet<String>,
) -> String {
    let input: Value = match serde_json::from_str(&call.arguments) {
        Ok(v) => v,
        Err(e) => return format!("Invalid tool arguments: {e}"),
    };
    let mut ctx = prepared.policy.clone();
    ctx.is_write = WRITE_TOOLS.contains(&call.name.as_str());
    let mut decision = approval_policy(&call.name, &input, &ctx);
    if ctx.headless && decision == Decision::Ask {
        decision = Decision::Denied("Scheduled run: no one to approve".to_string());
    }
    match decision {
        Decision::Denied(reason) => reason,
        Decision::Run => exec(&call.name, &input).await,
        Decision::Ask => {
            if used.contains(&call.id) {
                return "This tool approval was already used.".to_string();
            }
            match approval(call.clone()).await {
                Decision::Run => {
                    used.insert(call.id.clone());
                    exec(&call.name, &input).await
                }
                Decision::Denied(reason) => reason,
                // A callback answers yes or no; anything else is not an approval.
                Decision::Ask => "Approval was not answered.".to_string(),
            }
        }
    }
}

async fn exec(name: &str, input: &Value) -> String {
    match tools::execute(name, input).await {
        Ok(out) => out,
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{spawn_mock, text_turn, tool_turn};
    use serde_json::json;
    use std::sync::Mutex;
    use tempfile::TempDir;

    /// Scripted approvals: record every question, answer from the queue
    /// (default deny), and let a hook observe state at ask time.
    type AskHook = Box<dyn Fn(&ToolCall) + Send + Sync>;

    struct Script {
        answers: Vec<Decision>,
        asked: Mutex<Vec<String>>,
        at_ask: Option<AskHook>,
    }

    impl Script {
        fn new(answers: Vec<Decision>) -> Arc<Self> {
            Arc::new(Script {
                answers,
                asked: Mutex::new(Vec::new()),
                at_ask: None,
            })
        }

        fn with_hook(mut self: Arc<Self>, hook: AskHook) -> Arc<Self> {
            Arc::get_mut(&mut self).expect("unique").at_ask = Some(hook);
            self
        }

        fn cb(self: &Arc<Self>) -> ApprovalCb {
            let me = Arc::clone(self);
            Arc::new(move |call: ToolCall| {
                let me = Arc::clone(&me);
                Box::pin(async move {
                    if let Some(hook) = &me.at_ask {
                        hook(&call);
                    }
                    let idx = {
                        let mut asked = me.asked.lock().unwrap();
                        asked.push(call.id.clone());
                        asked.len() - 1
                    };
                    me.answers
                        .get(idx)
                        .cloned()
                        .unwrap_or_else(|| Decision::Denied("User denied the tool call".into()))
                })
            })
        }
    }

    fn workspace() -> TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        crate::jail::set_workspace(&dir.path().to_string_lossy());
        dir
    }

    fn config(ws: &TempDir) -> Config {
        Config {
            workspace: ws.path().to_string_lossy().into_owned(),
            mode: crate::config::Mode::Ask,
            ..Config::default()
        }
    }

    /// check-chat.ts #20 in Rust: the mock asks for a write_file, nothing is
    /// written during the approval pause, the scripted approve writes exactly
    /// that call's input and the turn finishes with text.
    #[tokio::test]
    async fn approval_pause_resume() {
        let ws = workspace();
        let note = ws.path().join("note.txt");
        let script = Script::new(vec![Decision::Run]).with_hook(Box::new({
            let note = note.clone();
            move |_| {
                assert!(!note.exists(), "write_file ran during the approval pause");
            }
        }));

        let mock = spawn_mock(Arc::new(|r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let is_tool_result = body["messages"]
                .as_array()
                .is_some_and(|ms| ms.iter().any(|m| m["role"] == "tool"));
            if is_tool_result {
                (200, "text/event-stream".into(), text_turn("done"))
            } else {
                (
                    200,
                    "text/event-stream".into(),
                    tool_turn(&[(
                        "call_w",
                        "write_file",
                        json!({ "path": "note.txt", "content": "hello" }),
                    )]),
                )
            }
        }));

        let cfg = config(&ws);
        let prepared = prepare(&cfg, "create the note", false).expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let mut streamed = String::new();
        let result = run_turn(
            &client,
            &prepared,
            "create the note",
            Effort::Medium,
            &script.cb(),
            &mut |t: &str| streamed.push_str(t),
        )
        .await
        .expect("turn");

        assert_eq!(*script.asked.lock().unwrap(), vec!["call_w".to_string()]);
        assert_eq!(
            std::fs::read_to_string(&note).expect("approved write ran"),
            "hello"
        );
        assert_eq!(result.text, "done");
        assert_eq!(result.steps, 2);
        assert_eq!(streamed, "done");

        // The tool result the model saw after the approval is the write output.
        let reqs = mock.requests.lock().unwrap();
        let last: Value = serde_json::from_str(&reqs.last().unwrap().body).unwrap();
        let tool_msgs: Vec<&Value> = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .collect();
        assert_eq!(tool_msgs.len(), 1);
        assert_eq!(tool_msgs[0]["tool_call_id"], "call_w");
        assert!(
            tool_msgs[0]["content"]
                .as_str()
                .unwrap()
                .starts_with("Wrote 5 chars"),
            "{}",
            tool_msgs[0]["content"]
        );
    }

    /// A denial yields the reason as the tool result, nothing executes, and
    /// the loop continues to the text answer.
    #[tokio::test]
    async fn denied_write_skips_execution_and_continues() {
        let ws = workspace();
        let script = Script::new(vec![Decision::Denied("nope, not today".to_string())]);

        let mock = spawn_mock(Arc::new(|r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let answered = body["messages"]
                .as_array()
                .is_some_and(|ms| ms.iter().any(|m| m["role"] == "tool"));
            if answered {
                (200, "text/event-stream".into(), text_turn("done"))
            } else {
                (
                    200,
                    "text/event-stream".into(),
                    tool_turn(&[(
                        "call_d",
                        "write_file",
                        json!({ "path": "denied.txt", "content": "x" }),
                    )]),
                )
            }
        }));

        let cfg = config(&ws);
        let prepared = prepare(&cfg, "write it", false).expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let result = run_turn(
            &client,
            &prepared,
            "write it",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");

        assert!(!ws.path().join("denied.txt").exists(), "denied write ran");
        assert_eq!(result.text, "done");
        let reqs = mock.requests.lock().unwrap();
        let last: Value = serde_json::from_str(&reqs.last().unwrap().body).unwrap();
        let tool_msg = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool")
            .expect("tool result sent back");
        assert_eq!(tool_msg["content"], "nope, not today");
    }

    /// USED_APPROVALS: two calls with the same id in one turn — the second
    /// approve is refused with the route's message and executes nothing.
    #[tokio::test]
    async fn repeat_approve_same_id_is_refused() {
        let ws = workspace();
        let script = Script::new(vec![Decision::Run, Decision::Run]);

        let mock = spawn_mock(Arc::new(|r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let answered = body["messages"]
                .as_array()
                .is_some_and(|ms| ms.iter().any(|m| m["role"] == "tool"));
            if answered {
                (200, "text/event-stream".into(), text_turn("done"))
            } else {
                (
                    200,
                    "text/event-stream".into(),
                    tool_turn(&[
                        (
                            "dup",
                            "write_file",
                            json!({ "path": "first.txt", "content": "1" }),
                        ),
                        (
                            "dup",
                            "write_file",
                            json!({ "path": "second.txt", "content": "2" }),
                        ),
                    ]),
                )
            }
        }));

        let cfg = config(&ws);
        let prepared = prepare(&cfg, "write both", false).expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        run_turn(
            &client,
            &prepared,
            "write both",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");

        assert!(ws.path().join("first.txt").exists(), "first approval ran");
        assert!(
            !ws.path().join("second.txt").exists(),
            "replayed approval must not run"
        );
        assert_eq!(
            script.asked.lock().unwrap().len(),
            1,
            "the second call never reaches the callback"
        );
        let reqs = mock.requests.lock().unwrap();
        let last: Value = serde_json::from_str(&reqs.last().unwrap().body).unwrap();
        let tool_msgs: Vec<&Value> = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .collect();
        assert_eq!(tool_msgs.len(), 2);
        assert_eq!(
            tool_msgs[1]["content"],
            "This tool approval was already used."
        );
    }

    /// Headless (scheduled) runs: anything that would ask is denied instead,
    /// without ever calling the approval callback.
    #[tokio::test]
    async fn headless_denies_what_would_ask() {
        let ws = workspace();
        let script = Script::new(vec![Decision::Run]); // would approve if asked

        let mock = spawn_mock(Arc::new(|r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let answered = body["messages"]
                .as_array()
                .is_some_and(|ms| ms.iter().any(|m| m["role"] == "tool"));
            if answered {
                (200, "text/event-stream".into(), text_turn("done"))
            } else {
                (
                    200,
                    "text/event-stream".into(),
                    tool_turn(&[(
                        "call_h",
                        "write_file",
                        json!({ "path": "scheduled.txt", "content": "x" }),
                    )]),
                )
            }
        }));

        let cfg = config(&ws);
        let prepared = prepare(&cfg, "write it", true).expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        run_turn(
            &client,
            &prepared,
            "write it",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");

        assert!(!ws.path().join("scheduled.txt").exists());
        assert!(
            script.asked.lock().unwrap().is_empty(),
            "headless never asks"
        );
        let reqs = mock.requests.lock().unwrap();
        let last: Value = serde_json::from_str(&reqs.last().unwrap().body).unwrap();
        let tool_msg = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool")
            .expect("denial sent back");
        assert_eq!(tool_msg["content"], "Scheduled run: no one to approve");
    }

    /// A web_fetch whose host is named in the prompt runs in an interactive
    /// turn (policy row), and the step cap stops a runaway tool loop at 20.
    #[tokio::test]
    async fn named_host_runs_and_step_cap_stops_tool_loops() {
        let ws = workspace();
        // Script: one web_fetch (runs without asking, host named in prompt),
        // then a loop the model never ends with text.
        let script = Script::new(vec![]);
        let mock = spawn_mock(Arc::new(|r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let n = body["messages"].as_array().map(|m| m.len()).unwrap_or(0);
            if n <= 2 {
                (
                    200,
                    "text/event-stream".into(),
                    tool_turn(&[(
                        "call_f",
                        "web_fetch",
                        json!({ "url": "http://127.0.0.1/x" }),
                    )]),
                )
            } else {
                (
                    200,
                    "text/event-stream".into(),
                    tool_turn(&[("call_l", "read_file", json!({ "path": "README.md" }))]),
                )
            }
        }));
        // NOTE: web_fetch of a loopback URL would be refused by resolve_public
        // — that is fine: the policy decision (Run, host named) is what's under
        // test, the tool error lands in the result.
        std::fs::write(ws.path().join("README.md"), "# hi").unwrap();

        let cfg = config(&ws);
        let prompt = "fetch http://127.0.0.1/x then read README.md";
        let prepared = prepare(&cfg, prompt, false).expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let result = run_turn(
            &client,
            &prepared,
            prompt,
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");

        assert!(
            script.asked.lock().unwrap().is_empty(),
            "named-host web_fetch runs without asking"
        );
        assert_eq!(result.steps, MAX_STEPS, "step cap");
        assert_eq!(
            mock.requests.lock().unwrap().len(),
            MAX_STEPS,
            "no model call after the cap"
        );
    }

    /// prepare refuses the same unsafe workspaces as prepareAgent.
    #[test]
    fn prepare_refuses_home_and_root() {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .expect("home dir");
        let mut c = Config {
            workspace: String::new(),
            ..Config::default()
        };
        let e = prepare(&c, "x", false).unwrap_err();
        assert!(e.contains("Open a project folder first"), "{e}");
        c.workspace = home.to_string_lossy().into_owned();
        assert!(prepare(&c, "x", false).is_err());
        // A real workspace passes and scopes the jail.
        let ws = workspace();
        let p = prepare(&config(&ws), "x", false).expect("prepare");
        assert!(p.system.contains("You are OpenClaude"));
        assert!(!p.policy.headless);
        assert!(crate::jail::jail("f.txt").unwrap().starts_with(ws.path()));
    }
}
