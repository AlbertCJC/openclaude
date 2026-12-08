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
use crate::hooks::{self, HookEvent, HookResult};
use crate::jail::{set_workspace, unsafe_workspace};
use crate::policy::{approval_policy, Decision, PolicyCtx};
use crate::prompt::build_system;
use crate::provider::{ChatClient, Completion, Msg, ProviderError, ToolCall, ToolDef};
use crate::schedule;
use crate::skills::{self, By};
use crate::tools::{self, WRITE_TOOLS};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
/// The approval callback: answers whether one specific tool call may run.
pub type ApprovalCb = Arc<dyn Fn(ToolCall) -> BoxFuture<Decision> + Send + Sync>;
/// A tool that lives outside the static registry (`skill`, `schedule_*`).
pub type DynTool = Arc<dyn Fn(Value) -> BoxFuture<Result<String, String>> + Send + Sync>;

/// Everything a turn needs: the system prompt, the policy context, hooks and
/// the dynamic tools.
pub struct Prepared {
    pub system: String,
    pub policy: PolicyCtx,
    pub hooks: hooks::Hooks,
    /// Turn-scoped grants from skills' `allowed-tools`: the user-invoked skill
    /// pre-granted, model-loaded ones as they load.
    pub grants: Arc<Mutex<Vec<String>>>,
    /// The `skill` + `schedule_*` layer over `tools::execute`.
    pub dynamic: Vec<(ToolDef, DynTool)>,
    /// UserPromptSubmit block, if any (the route answers 400 with it).
    pub blocked: Option<String>,
    /// Session id for the Stop hook payload (None for scheduled prompts).
    pub chat_id: Option<String>,
    /// Workspace for every hook this turn spawns.
    pub workspace: String,
}

#[derive(Debug, Default, Clone)]
pub struct PrepareOpts {
    pub headless: bool,
    pub chat_id: Option<String>,
    /// A user-invoked skill: grants its `allowed-tools` for this turn.
    pub skill: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
}

/// `prepareAgent`: validate the workspace (same user-facing error), scope the
/// jail to it, load hooks (SessionStart once per chat, UserPromptSubmit),
/// build the system prompt with the skills sections, and assemble the policy
/// context plus the dynamic tools.
pub async fn prepare(c: &Config, prompt: &str, opts: PrepareOpts) -> Result<Prepared, String> {
    if c.workspace.is_empty() || unsafe_workspace(&c.workspace) {
        return Err(
            "Open a project folder first. Your home folder or a drive root is too broad to work in."
                .to_string(),
        );
    }
    set_workspace(&c.workspace);
    let ws_path = Path::new(&c.workspace);
    let hooks = hooks::load_hooks(c);

    // SessionStart (#76): once per chat. No chatId (scheduled prompt) = a
    // fresh session; no prompt (manual compact) = not one.
    let first_turn = match &opts.chat_id {
        Some(id) => hooks::first_session(id),
        None => !prompt.is_empty(),
    };
    let session_ctx = if first_turn {
        hooks::run_hooks(&hooks, HookEvent::SessionStart, &json!({}), ws_path).context
    } else {
        String::new()
    };
    let prompt_hook = if prompt.is_empty() {
        HookResult::default()
    } else {
        hooks::run_hooks(
            &hooks,
            HookEvent::UserPromptSubmit,
            &json!({ "prompt": prompt }),
            ws_path,
        )
    };

    let mut system = build_system(c);
    let listed_skills = skills::list_skills(c);
    let grants: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    if let Some(name) = &opts.skill {
        if let Some(s) = listed_skills.iter().find(|s| &s.name == name) {
            grants
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend(s.allowed_tools.iter().cloned());
        }
    }
    // Always-on skills capped at 4 KB total so small free models keep room;
    // make one lazy if it grows.
    let mut budget = 4000usize;
    for s in listed_skills.iter().filter(|s| s.always && s.model) {
        let loaded = skills::load_skill(c, &s.name, "", By::Model);
        if let Ok(l) = loaded {
            if !l.text.is_empty() && l.text.len() <= budget {
                system.push_str(&format!("\n\n# Default skill: {}\n{}", s.name, l.text));
                budget -= l.text.len();
            }
        }
    }
    let listed: Vec<&skills::Skill> = listed_skills
        .iter()
        .filter(|s| s.model && !s.always)
        .collect();
    if !listed.is_empty() {
        system.push_str("\n\n# Skills\nWhen a task matches one of these, call the skill tool with its name (and args) before acting:\n");
        system.push_str(
            &listed
                .iter()
                .map(|s| format!("- {}: {}", s.name, s.description))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let hook_ctx = [session_ctx.as_str(), prompt_hook.context.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if !hook_ctx.is_empty() {
        system.push_str(&format!("\n\n# Hook context\n{hook_ctx}"));
    }

    // Dynamic tools: `skill` always; schedule tools only where someone can
    // approve them (headless runs filter them out, like lib/schedule.ts).
    let mut dynamic = vec![skill_tool(c, Arc::clone(&grants))];
    if !opts.headless {
        dynamic.extend(schedule_tools());
    }

    Ok(Prepared {
        system,
        policy: PolicyCtx {
            mode: c.mode,
            allow_bash: c.allow_bash.clone(),
            deny_rules: c.deny_rules.clone().unwrap_or_default(),
            ask_rules: c.ask_rules.clone().unwrap_or_default(),
            is_write: false,
            user_prompt: prompt.to_string(),
            headless: opts.headless,
            allowed_tools: Vec::new(),
        },
        hooks,
        grants,
        dynamic,
        blocked: prompt_hook.blocked,
        chat_id: opts.chat_id,
        workspace: c.workspace.clone(),
    })
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": props,
        "required": required,
        "additionalProperties": false
    })
}

/// The `skill` tool: load a skill body and turn its `allowed-tools` into
/// turn-scoped grants.
fn skill_tool(c: &Config, grants: Arc<Mutex<Vec<String>>>) -> (ToolDef, DynTool) {
    let c = c.clone();
    (
        ToolDef {
            name: "skill",
            description: "Load a skill (packaged instructions) by name and follow it. Available skills are listed in the system prompt.",
            parameters: obj(
                json!({
                    "name": { "type": "string" },
                    "args": { "type": "string", "description": "Arguments for the skill, if any" }
                }),
                &["name"],
            ),
        },
        Arc::new(move |input: Value| {
            let c = c.clone();
            let grants = Arc::clone(&grants);
            let name = input
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let args = input
                .get("args")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Box::pin(async move {
                let loaded = skills::load_skill(&c, &name, &args, By::Model)?;
                grants
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(loaded.skill.allowed_tools.iter().cloned());
                Ok(loaded.text)
            })
        }),
    )
}

/// `schedule_create` / `schedule_list` / `schedule_delete` (#28 rows: create
/// and delete always ask, list always runs).
fn schedule_tools() -> Vec<(ToolDef, DynTool)> {
    vec![
        (
            ToolDef {
                name: "schedule_create",
                description: "Schedule a prompt to run automatically on a 5-field cron (local time). Runs only while OpenClaude is open; each run saves a new chat.",
                parameters: obj(
                    json!({
                        "cron": { "type": "string" },
                        "prompt": { "type": "string" }
                    }),
                    &["cron", "prompt"],
                ),
            },
            Arc::new(|input: Value| {
                let cron = input
                    .get("cron")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let prompt = input
                    .get("prompt")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                Box::pin(async move {
                    let s = schedule::add_schedule(&cron, &prompt)?;
                    Ok(format!("Scheduled {}", s.id))
                })
            }),
        ),
        (
            ToolDef {
                name: "schedule_list",
                description: "List scheduled prompts.",
                parameters: obj(json!({}), &[]),
            },
            Arc::new(|_input: Value| {
                Box::pin(async move {
                    Ok(
                        serde_json::to_string_pretty(&schedule::list_schedules())
                            .unwrap_or_else(|_| "[]".into()),
                    )
                })
            }),
        ),
        (
            ToolDef {
                name: "schedule_delete",
                description: "Delete a scheduled prompt by id.",
                parameters: obj(json!({ "id": { "type": "string" } }), &["id"]),
            },
            Arc::new(|input: Value| {
                let id = input
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                Box::pin(async move {
                    schedule::delete_schedule(&id)?;
                    Ok(format!("Deleted {id}"))
                })
            }),
        ),
    ]
}

#[derive(Debug)]
pub struct TurnResult {
    pub text: String,
    pub steps: usize,
}

const MAX_STEPS: usize = 20;

/// One user turn: stream, run/approve/execute tool calls, repeat until the
/// model answers with text only or the step cap hits. Stop (#76) fires when
/// the turn finishes (fire and forget).
pub async fn run_turn(
    client: &ChatClient,
    prepared: &Prepared,
    prompt: &str,
    effort: Effort,
    approval: &ApprovalCb,
    on_text: &mut (dyn FnMut(&str) + Send),
) -> Result<TurnResult, AgentError> {
    let mut tool_defs = tools::tool_defs();
    tool_defs.extend(prepared.dynamic.iter().map(|(d, _)| d.clone()));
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
            fire_stop(prepared);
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
    fire_stop(prepared);
    Ok(TurnResult { text, steps })
}

fn fire_stop(prepared: &Prepared) {
    hooks::fire_stop(
        &prepared.hooks,
        prepared.chat_id.as_deref(),
        Path::new(&prepared.workspace),
    );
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
    let ws = Path::new(&prepared.workspace);

    // PreToolUse runs before approval: a blocked call is denied, never asked.
    let pre = hooks::run_hooks(
        &prepared.hooks,
        HookEvent::PreToolUse,
        &json!({ "tool_name": call.name, "tool_input": input }),
        ws,
    );
    if let Some(reason) = pre.blocked {
        return reason;
    }

    let mut ctx = prepared.policy.clone();
    ctx.is_write = WRITE_TOOLS.contains(&call.name.as_str());
    ctx.allowed_tools.extend(
        prepared
            .grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned(),
    );
    let mut decision = approval_policy(&call.name, &input, &ctx);
    if ctx.headless && decision == Decision::Ask {
        decision = Decision::Denied("Scheduled run: no one to approve".to_string());
    }
    let result = match decision {
        // Denied calls never execute — and never reach PostToolUse, like the
        // AI SDK's rejected toolApproval.
        Decision::Denied(reason) => return reason,
        Decision::Run => exec(call, prepared, &input).await,
        Decision::Ask => {
            if used.contains(&call.id) {
                return "This tool approval was already used.".to_string();
            }
            match approval(call.clone()).await {
                Decision::Run => {
                    used.insert(call.id.clone());
                    exec(call, prepared, &input).await
                }
                Decision::Denied(reason) => return reason,
                // A callback answers yes or no; anything else is not an approval.
                Decision::Ask => return "Approval was not answered.".to_string(),
            }
        }
    };
    // Tool errors land in the result without PostToolUse (the TS wrapper only
    // runs after a successful execute).
    let out = match result {
        Ok(o) => o,
        Err(e) => return e,
    };

    // PostToolUse: hook stdout is appended to the tool result.
    let post = hooks::run_hooks(
        &prepared.hooks,
        HookEvent::PostToolUse,
        &json!({ "tool_name": call.name, "tool_input": input, "tool_response": out }),
        ws,
    );
    if post.context.is_empty() {
        out
    } else {
        format!("{out}\n[hook] {}", post.context)
    }
}

async fn exec(call: &ToolCall, prepared: &Prepared, input: &Value) -> Result<String, String> {
    if let Some((_, f)) = prepared.dynamic.iter().find(|(d, _)| d.name == call.name) {
        f(input.clone()).await
    } else {
        tools::execute(&call.name, input).await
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
        let prepared = prepare(&cfg, "create the note", PrepareOpts::default())
            .await
            .expect("prepare");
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
        let prepared = prepare(&cfg, "write it", PrepareOpts::default())
            .await
            .expect("prepare");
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
        let prepared = prepare(&cfg, "write both", PrepareOpts::default())
            .await
            .expect("prepare");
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
        let prepared = prepare(
            &cfg,
            "write it",
            PrepareOpts {
                headless: true,
                ..PrepareOpts::default()
            },
        )
        .await
        .expect("prepare");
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
        let prepared = prepare(&cfg, prompt, PrepareOpts::default())
            .await
            .expect("prepare");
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
    #[tokio::test]
    async fn prepare_refuses_home_and_root() {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .expect("home dir");
        let mut c = Config {
            workspace: String::new(),
            ..Config::default()
        };
        let e = prepare(&c, "x", PrepareOpts::default())
            .await
            .err()
            .expect("prepare must refuse");
        assert!(e.contains("Open a project folder first"), "{e}");
        c.workspace = home.to_string_lossy().into_owned();
        assert!(prepare(&c, "x", PrepareOpts::default()).await.is_err());
        // A real workspace passes and scopes the jail.
        let ws = workspace();
        let p = prepare(&config(&ws), "x", PrepareOpts::default())
            .await
            .expect("prepare");
        assert!(p.system.contains("You are OpenClaude"));
        assert!(!p.policy.headless);
        assert!(crate::jail::jail("f.txt").unwrap().starts_with(ws.path()));
    }

    /// #76 SessionStart: once per chat — stdout reaches the system prompt the
    /// first time, never again; the hook body ran exactly once.
    #[tokio::test]
    async fn session_start_runs_once_per_chat() {
        let ws = workspace();
        let mut cfg = config(&ws);
        #[cfg(windows)]
        let cmd = "echo x>>ss.txt & echo session start ok";
        #[cfg(not(windows))]
        let cmd = "echo x>>ss.txt; echo session start ok";
        cfg.hooks
            .insert("SessionStart".to_string(), vec![json!({ "command": cmd })]);

        let opts = PrepareOpts {
            chat_id: Some("ss-once-test".into()),
            ..PrepareOpts::default()
        };
        let s1 = prepare(&cfg, "hi", opts.clone()).await.expect("prepare");
        assert!(
            s1.system.contains("# Hook context\nsession start ok"),
            "SessionStart stdout appended to the system prompt"
        );
        let s2 = prepare(&cfg, "hi", opts).await.expect("prepare");
        assert!(
            !s2.system.contains("session start ok"),
            "SessionStart must not run again for the same chat"
        );
        let ran = std::fs::read_to_string(ws.path().join("ss.txt")).expect("hook file");
        assert_eq!(ran.matches('x').count(), 1, "SessionStart ran exactly once");
    }

    /// The UserPromptSubmit block reaches the caller (the route answers 400).
    #[tokio::test]
    async fn user_prompt_submit_can_block() {
        let ws = workspace();
        let mut cfg = config(&ws);
        #[cfg(windows)]
        let cmd = "echo no thanks 1>&2 & exit 2";
        #[cfg(not(windows))]
        let cmd = "echo no thanks >&2; exit 2";
        cfg.hooks.insert(
            "UserPromptSubmit".to_string(),
            vec![json!({ "command": cmd })],
        );
        let p = prepare(&cfg, "hello", PrepareOpts::default())
            .await
            .expect("prepare");
        assert_eq!(p.blocked.as_deref(), Some("no thanks"));
        // A chat with no prompt never runs it.
        let p2 = prepare(&cfg, "", PrepareOpts::default())
            .await
            .expect("prepare");
        assert_eq!(p2.blocked, None);
    }

    /// #19 wiring: PreToolUse blocks before the approval callback ever sees the
    /// call, PostToolUse stdout is appended to the tool result, and Stop fires
    /// when the turn ends (#76).
    #[tokio::test]
    async fn hooks_gate_and_decorate_tool_results_and_stop() {
        let ws = workspace();
        std::fs::write(ws.path().join("README.md"), "# hi").unwrap();
        let mut cfg = config(&ws);
        #[cfg(windows)]
        let block = "echo hook says no 1>&2 & exit 2";
        #[cfg(not(windows))]
        let block = "echo hook says no >&2; exit 2";
        #[cfg(windows)]
        let stop = "echo x>>stop.txt";
        #[cfg(not(windows))]
        let stop = "echo x>>stop.txt";
        cfg.hooks.insert(
            "PreToolUse".to_string(),
            vec![json!({ "matcher": "bash", "command": block })],
        );
        cfg.hooks.insert(
            "PostToolUse".to_string(),
            vec![json!({ "matcher": "read_file", "command": "echo [extra]" })],
        );
        cfg.hooks
            .insert("Stop".to_string(), vec![json!({ "command": stop })]);

        // Script with no answers: anything that reaches approval is denied.
        let script = Script::new(vec![]);
        let mock = spawn_mock(Arc::new(|r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let answered = body["messages"]
                .as_array()
                .map(|ms| ms.iter().filter(|m| m["role"] == "tool").count())
                .unwrap_or(0);
            let res = match answered {
                0 => tool_turn(&[
                    (
                        "c_bash",
                        "bash",
                        json!({ "command": "echo should-not-run" }),
                    ),
                    ("c_read", "read_file", json!({ "path": "README.md" })),
                ]),
                _ => text_turn("done"),
            };
            (200, "text/event-stream".into(), res)
        }));

        let prepared = prepare(&cfg, "do things", PrepareOpts::default())
            .await
            .expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        run_turn(
            &client,
            &prepared,
            "do things",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");

        assert!(
            script.asked.lock().unwrap().is_empty(),
            "a PreToolUse block never reaches the approval callback"
        );
        let reqs = mock.requests.lock().unwrap();
        let last: Value = serde_json::from_str(&reqs.last().unwrap().body).unwrap();
        let results: Vec<String> = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0], "hook says no", "exit-2 stderr is the denial");
        assert!(
            results[1].contains("\n[hook] [extra]"),
            "PostToolUse stdout appended to the tool result: {}",
            results[1]
        );
        drop(reqs);

        // Stop fires at turn end (fire and forget).
        let stop_file = ws.path().join("stop.txt");
        let t0 = std::time::Instant::now();
        while !stop_file.exists() {
            assert!(
                t0.elapsed() < std::time::Duration::from_secs(8),
                "Stop hook never ran"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(
            std::fs::read_to_string(&stop_file)
                .unwrap()
                .matches('x')
                .count(),
            1
        );
    }

    /// The `skill` tool turns a skill's `allowed-tools` into turn-scoped
    /// grants that feed `skill_allows` (P0) — and headless runs drop the
    /// schedule tools.
    #[tokio::test]
    async fn skill_tool_grants_allowed_tools() {
        let ws = workspace();
        std::fs::write(ws.path().join("README.md"), "# hi").unwrap();
        let skill_dir = ws.path().join(".claude").join("skills").join("grant");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\ndescription: grants bash\ndefaults: x\nallowed-tools: Bash(git diff)\n---\nDo the thing.",
        )
        .unwrap();
        let cfg = config(&ws);

        // User-invoked pre-grant: the skill's rules are loaded up front.
        let pre = prepare(
            &cfg,
            "go",
            PrepareOpts {
                skill: Some("grant".into()),
                ..PrepareOpts::default()
            },
        )
        .await
        .expect("prepare");
        assert_eq!(
            *pre.grants.lock().unwrap(),
            vec!["Bash(git diff)".to_string()],
            "user-invoked skill pre-grants its allowed-tools"
        );
        assert!(
            pre.dynamic.iter().any(|(d, _)| d.name == "skill")
                && pre.dynamic.iter().any(|(d, _)| d.name == "schedule_create"),
            "interactive runs register skill + schedule tools"
        );

        let mock = spawn_mock(Arc::new(|r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let answered = body["messages"]
                .as_array()
                .map(|ms| ms.iter().filter(|m| m["role"] == "tool").count())
                .unwrap_or(0);
            let res = match answered {
                0 => tool_turn(&[("c1", "skill", json!({ "name": "grant" }))]),
                1 => tool_turn(&[("c2", "bash", json!({ "command": "git diff" }))]),
                _ => text_turn("done"),
            };
            (200, "text/event-stream".into(), res)
        }));

        let script = Script::new(vec![]);
        let prepared = prepare(&cfg, "use the skill", PrepareOpts::default())
            .await
            .expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        run_turn(
            &client,
            &prepared,
            "use the skill",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");

        assert!(
            script.asked.lock().unwrap().is_empty(),
            "the grant covered the bash call — no approval was asked"
        );

        // Headless runs (schedules) never offer schedule tools.
        let headless = prepare(
            &cfg,
            "x",
            PrepareOpts {
                headless: true,
                ..PrepareOpts::default()
            },
        )
        .await
        .expect("prepare");
        assert!(
            headless.dynamic.iter().all(|(d, _)| d.name == "skill"),
            "headless drops schedule_* tools"
        );

        let reqs = mock.requests.lock().unwrap();
        let last: Value = serde_json::from_str(&reqs.last().unwrap().body).unwrap();
        let bash_result = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .nth(1)
            .map(|m| m["content"].as_str().unwrap_or_default().to_string())
            .unwrap_or_default();
        assert!(
            !bash_result.contains("User denied") && !bash_result.contains("Denied"),
            "grant-fed bash ran instead of being denied: {bash_result}"
        );
    }
}
