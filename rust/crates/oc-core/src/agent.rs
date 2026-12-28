//! The agent loop — `prepare` (system prompt + tool registry + policy ctx) and
//! one turn of stream → approve → execute → continue, in rounds of 20 steps
//! (`roundsDone` in lib/context.ts; see [`Rounds`]).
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

use crate::agents::{self, AgentDef};
use crate::config::{Config, Effort, Mode};
use crate::context::{
    chat_window, first_notice, is_overflow, latest_todos, message_tokens, read_output, tokens,
    trim_all_tools, trim_step,
};
use crate::diff::{shown_path, MAX_DIFF_BYTES};
use crate::hooks::{self, HookEvent, HookResult};
use crate::jail::{self, jail, unsafe_workspace, with_workspace};
use crate::judge;
use crate::mcp::{self, McpServer, McpStatus};
use crate::memory::{self, Embed};
use crate::plugins;
use crate::policy::{approval_policy, Decision, PolicyCtx};
use crate::prompt::{build_system, DOC_CUT, PROMPT_SIZES};
use crate::provider::{
    fresh_call_id, ChatClient, Completion, Msg, ProviderError, ToolCall, ToolDef,
};
use crate::schedule;
use crate::skills::{self, By};
use crate::tools::{self, WRITE_TOOLS};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
/// The approval callback: answers whether one specific tool call may run.
pub type ApprovalCb = Arc<dyn Fn(ToolCall) -> BoxFuture<Decision> + Send + Sync>;

/// What `ask_user` and `exit_plan_mode` put in front of the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    Choice {
        question: String,
        options: Vec<String>,
    },
    Plan {
        markdown: String,
    },
}
/// Puts a [`Question`] to the user; `None` = dismissed. A `Choice` takes any
/// text; a `Plan` is approved only by `tools::PLAN_APPROVED`, after which the
/// caller saves `Mode::Auto` (the turn itself already runs in it).
pub type AskCb = Arc<dyn Fn(Question) -> BoxFuture<Option<String>> + Send + Sync>;

/// Turn lifecycle events for a UI (P4a egui chat): tool cards and the
/// context meter. Text deltas keep flowing through `run_turn`'s `on_text`.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    ToolStart {
        id: String,
        name: String,
        /// The call's raw argument JSON, as offered to the model.
        input: String,
    },
    ToolEnd {
        id: String,
        name: String,
        /// The tool result the model receives (deny reasons included).
        output: String,
        outcome: ToolOutcome,
    },
    /// One streaming step's provider usage, as reported by the stream.
    Usage { input: u64, output: u64 },
    /// A `write_file`/`edit_file` that succeeded, sent before its `ToolEnd`.
    FileChanged {
        /// Relative to the workspace, `/`-separated.
        path: String,
        /// `None`: the file is new.
        before: Option<Vec<u8>>,
        after: Vec<u8>,
        /// Over `diff::MAX_DIFF_BYTES` or unreadable: the file changed, and
        /// `before` and `after` are both left empty.
        omitted: bool,
    },
}
/// How a tool call ended, for the card that shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOutcome {
    Done,
    /// It ran, or tried to, and reported an error.
    Failed,
    /// The user, a rule or a hook said no, so nothing ran.
    Denied,
}
/// The event sink: `None` in headless runs, a channel sender in the GUI.
pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;
/// A tool that lives outside the static registry (`skill`, `schedule_*`,
/// `task`, `memory_*`, `mcp__*`).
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
    /// The `skill` / `schedule_*` / `task` / `memory_*` / `mcp__*` layer over
    /// `tools::execute`.
    pub dynamic: Vec<(ToolDef, DynTool)>,
    /// UserPromptSubmit block, if any (the route answers 400 with it).
    pub blocked: Option<String>,
    /// Session id for the Stop hook payload (None for scheduled prompts).
    pub chat_id: Option<String>,
    /// Workspace for every hook this turn spawns.
    pub workspace: String,
    /// Prefixed `mcp__*` names that skip approval (#70): `isWrite` treats any
    /// other `mcp__*` tool as a write.
    pub mcp_read_only: BTreeSet<String>,
    /// Per-server connection state for the settings UI (getMcp's `status`).
    pub mcp_status: BTreeMap<String, McpStatus>,
    /// Filled by `run_turn` with the turn's model, so the `task` subagent
    /// loop reuses it (lib/agent.ts shares `model` the same way).
    pub client: Arc<OnceLock<Arc<ChatClient>>>,
    /// The model-visible transcript before this turn's user prompt (the
    /// GUI feeds `context::fit_context`'s output here; empty = one-shot).
    pub prior: Vec<Msg>,
    /// UI notifications for this turn (see [`Event`]); `None` headless.
    pub events: Option<EventSink>,
    /// Who answers this turn's questions. `todo_write`, `ask_user` and
    /// `exit_plan_mode` are offered only when it is set, and the system prompt
    /// is written to match, so set it through [`PrepareOpts::ask`].
    pub ask: Option<AskCb>,
    /// The model's window and the fixed part of every request (system prompt
    /// and tool schemas), in tokens: what `trim_step` fits the turn into.
    pub window: u64,
    pub overhead: u64,
    /// Something to tell the user about this chat's prompt, once.
    pub notice: Option<String>,
}

#[derive(Default, Clone)]
pub struct PrepareOpts {
    pub headless: bool,
    pub chat_id: Option<String>,
    /// A user-invoked skill: grants its `allowed-tools` for this turn.
    pub skill: Option<String>,
    /// Ignored when `headless`.
    pub ask: Option<AskCb>,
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
    with_workspace(&c.workspace, prepare_scoped(c, prompt, opts)).await
}

async fn prepare_scoped(c: &Config, prompt: &str, opts: PrepareOpts) -> Result<Prepared, String> {
    if c.workspace.is_empty() || unsafe_workspace(&c.workspace) {
        return Err(
            "Open a project folder first. Your home folder or a drive root is too broad to work in."
                .to_string(),
        );
    }
    let ws_path = Path::new(&c.workspace);
    if !ws_path.is_dir() {
        return Err(format!("This folder no longer exists: {}", c.workspace));
    }
    let hooks = hooks::load_hooks(c);

    // SessionStart (#76): once per chat. No chatId (scheduled prompt) = a
    // fresh session; no prompt (manual compact) = not one.
    let first_turn = match &opts.chat_id {
        Some(id) => hooks::first_session(id),
        None => !prompt.is_empty(),
    };
    let session_ctx = if first_turn {
        off_thread_hooks(&hooks, &c.workspace, HookEvent::SessionStart, json!({}))
            .await
            .context
    } else {
        String::new()
    };
    let prompt_hook = if prompt.is_empty() {
        HookResult::default()
    } else {
        let payload = json!({ "prompt": prompt });
        off_thread_hooks(&hooks, &c.workspace, HookEvent::UserPromptSubmit, payload).await
    };

    let ask = opts.ask.filter(|_| !opts.headless);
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
    // make one lazy if it grows. Loading one can run shell commands.
    // idea-first waits for the user's yes, which a scheduled or CLI run never gets.
    let always: Vec<String> = listed_skills
        .iter()
        .filter(|s| s.always && s.model && (ask.is_some() || s.name != "idea-first"))
        .map(|s| s.name.clone())
        .collect();
    let mut always_text = String::new();
    if !always.is_empty() {
        let c = c.clone();
        always_text = jail::blocking(move || {
            let mut budget = 4000usize;
            let mut out = String::new();
            for name in always {
                if let Ok(l) = skills::load_skill(&c, &name, "", By::Model) {
                    if !l.text.is_empty() && l.text.len() <= budget {
                        out.push_str(&format!("\n\n# Default skill: {name}\n{}", l.text));
                        budget -= l.text.len();
                    }
                }
            }
            out
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    let listed: Vec<&skills::Skill> = listed_skills
        .iter()
        .filter(|s| s.model && !s.always)
        .collect();
    let skill_list = |n: usize| {
        if listed.is_empty() {
            return String::new();
        }
        let lines: String = listed
            .iter()
            .map(|s| match s.description.char_indices().nth(n) {
                _ if n == 0 => format!("\n- {}", s.name),
                Some((end, _)) => format!("\n- {}: {}…", s.name, &s.description[..end]),
                None => format!("\n- {}: {}", s.name, s.description),
            })
            .collect();
        format!("\n\n# Skills\nWhen a task matches one of these, call the skill tool with its name (and args) before acting:{lines}")
    };
    // Compaction can't shrink any of this, so it gets a quarter of the window:
    // window / 4 tokens is about `window` chars.
    let chat = opts.chat_id.as_deref();
    let window = chat_window(
        c,
        chat.and_then(|id| crate::history::load_chat(id).ok())
            .as_ref(),
    );
    let mut system = String::new();
    for (desc, docs) in PROMPT_SIZES {
        system = build_system(c, ask.is_some(), docs) + &always_text + &skill_list(desc);
        if system.len() as u64 <= window {
            break;
        }
    }
    let notice = (!prompt.is_empty() && system.contains(DOC_CUT))
        .then(|| format!("This model's context window is small ({window} tokens), so your CLAUDE.md or memory files were shortened to fit. A model with a larger window gets them in full."))
        .and_then(|n| first_notice(chat, n));
    let hook_ctx = [session_ctx.as_str(), prompt_hook.context.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if !hook_ctx.is_empty() {
        system.push_str(&format!("\n\n# Hook context\n{hook_ctx}"));
    }

    // Long-term memory: one embedder shared by `recall` and the `memory_*`
    // tools (the TS cached `embed()`), off when `memory: false` and absent
    // without an `embeddingModel` (keyword-only search).
    let embed: Option<Arc<Embed>> = memory::embedder(c).map(Arc::from);
    let memories = if c.memory == Some(false) {
        String::new()
    } else {
        let (prompt, ws, embed) = (prompt.to_string(), c.workspace.clone(), embed.clone());
        jail::blocking(move || memory::recall(&prompt, &ws, embed.as_deref(), None))
            .await
            .map_err(|e| e.to_string())?
            .unwrap_or_default()
    };
    if !memories.is_empty() {
        system.push_str(&format!(
            "\n\n# Relevant memories (from earlier chats; may be outdated)\n{memories}"
        ));
    }

    // MCP: plugin-layer servers merged with the config's (config wins on a
    // key clash, the TS spread order). A connection failure lands in the
    // status, never in the turn (getMcp behavior); an unparseable config
    // entry becomes an error status entry too.
    let layers = plugins::plugin_layers(c);
    let mut servers: BTreeMap<String, McpServer> = BTreeMap::new();
    let mut bad: Vec<(String, String)> = Vec::new();
    let mut layer_servers = layers.mcp_servers;
    layer_servers.extend(c.mcp_servers.clone());
    for (name, raw) in layer_servers {
        match serde_json::from_value(raw) {
            Ok(s) => {
                servers.insert(name, s);
            }
            Err(e) => bad.push((name, format!("invalid server config: {e}"))),
        }
    }
    let mcp = mcp::get_mcp(&servers).await;
    let mut mcp_status = mcp.status.clone();
    for (name, error) in bad {
        mcp_status.insert(
            name,
            McpStatus {
                state: mcp::McpState::Error,
                error: Some(error),
                tools: Vec::new(),
            },
        );
    }

    // #78: loaded agent definitions, offered on the task tool so the model
    // can pick one.
    let agent_defs = agents::list_agents(c);
    let agent_list = agent_defs
        .iter()
        .map(|a| {
            format!(
                "- {}: {}",
                a.name,
                a.description.clone().unwrap_or_else(|| "subagent".into())
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    // Dynamic tools: `skill` always; schedule tools only where someone can
    // approve them (headless runs filter them out, like lib/schedule.ts).
    let client_slot: Arc<OnceLock<Arc<ChatClient>>> = Arc::new(OnceLock::new());
    let mut dynamic = vec![skill_tool(c, Arc::clone(&grants))];
    if !opts.headless {
        dynamic.extend(schedule_tools(&c.workspace));
    }
    dynamic.push(task_tool(
        c,
        prompt,
        opts.headless,
        agent_defs,
        &agent_list,
        Arc::clone(&client_slot),
    ));
    dynamic.push(memory_save_tool(c, embed.clone()));
    dynamic.push(memory_search_tool(c, embed.clone()));
    dynamic.push(read_output_tool());
    for (full, def) in &mcp.tools {
        if let Some((server, raw)) = split_mcp_name(&servers, full) {
            dynamic.push(mcp_tool(full, def, &server, &raw));
        }
    }

    let mut tool_count = tools::tool_defs().len() + dynamic.len();
    if ask.is_some() {
        tool_count += tools::question_tool_defs().len();
    }
    Ok(Prepared {
        window,
        notice,
        overhead: tokens(system.len()) + tool_count as u64 * 120,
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
        mcp_read_only: mcp.read_only,
        mcp_status,
        client: client_slot,
        prior: Vec::new(),
        events: None,
        ask,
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
            name: "skill".into(),
            description: "Load a skill (packaged instructions) by name and follow it. Available skills are listed in the system prompt.".into(),
            parameters: obj(
                json!({
                    "name": { "type": "string" },
                    "args": { "type": "string", "description": "Arguments for the skill, if any" }
                }),
                &["name"],
            ),
        },
        Arc::new(move |input: Value| {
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
            let c = c.clone();
            Box::pin(async move {
                // A skill body can run shell commands while it loads.
                let loaded = jail::blocking(move || skills::load_skill(&c, &name, &args, By::Model))
                    .await
                    .map_err(|e| e.to_string())??;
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
fn schedule_tools(workspace: &str) -> Vec<(ToolDef, DynTool)> {
    let workspace = workspace.to_string();
    vec![
        (
            ToolDef {
                name: "schedule_create".into(),
                description: "Schedule a prompt to run automatically on a 5-field cron (local time). Runs only while OpenClaude is open; each run saves a new chat.".into(),
                parameters: obj(
                    json!({
                        "cron": { "type": "string" },
                        "prompt": { "type": "string" }
                    }),
                    &["cron", "prompt"],
                ),
            },
            Arc::new(move |input: Value| {
                let workspace = workspace.clone();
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
                    let s = schedule::add_schedule(&cron, &prompt, &workspace)?;
                    Ok(format!("Scheduled {}", s.id))
                })
            }),
        ),
        (
            ToolDef {
                name: "schedule_list".into(),
                description: "List scheduled prompts.".into(),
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
                name: "schedule_delete".into(),
                description: "Delete a scheduled prompt by id.".into(),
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

/// `taskSystem` (#78): a chosen agent definition's body becomes the
/// subagent's system prompt, else the default read-only prompt; an unknown
/// agent name is an error the model sees as the tool result.
pub fn task_system(
    agents: &[AgentDef],
    agent: Option<&str>,
    fallback: &str,
) -> Result<String, String> {
    let Some(agent) = agent else {
        return Ok(fallback.to_string());
    };
    agents
        .iter()
        .find(|a| a.name == agent)
        .map(|d| d.prompt.clone())
        .ok_or_else(|| format!("Unknown agent: {agent}"))
}

/// The subagent's step cap (`stopWhen: isStepCount(15)` in lib/agent.ts).
const SUBAGENT_STEPS: usize = 15;

/// The `task` tool (#78): a nested loop over a read-only tool subset
/// (list/read/grep/web; `web_fetch` only when interactive, and only for hosts
/// the user named — a subagent can't ask for permission).
fn task_tool(
    c: &Config,
    user_prompt: &str,
    headless: bool,
    agents: Vec<AgentDef>,
    agent_list: &str,
    client_slot: Arc<OnceLock<Arc<ChatClient>>>,
) -> (ToolDef, DynTool) {
    let base = "Delegate a broad read-only research task to a subagent (list/read/grep/web). Returns only its final answer.";
    let description = if agent_list.is_empty() {
        base.to_string()
    } else {
        format!(
            "{base}\nAgents (the optional \"agent\" input makes its definition the subagent's system prompt):\n{agent_list}"
        )
    };
    let workspace = c.workspace.clone();
    let effort = c.effort;
    let user_prompt = user_prompt.to_string();
    let mut sub_defs: Vec<ToolDef> = tools::tool_defs()
        .into_iter()
        .filter(|d| {
            matches!(
                d.name.as_ref(),
                "list_files" | "read_file" | "grep" | "web_search" | "web_fetch"
            )
        })
        .collect();
    if headless {
        sub_defs.retain(|d| d.name.as_ref() != "web_fetch");
    }
    (
        ToolDef {
            name: "task".into(),
            description: description.into(),
            parameters: obj(
                json!({
                    "description": { "type": "string" },
                    "prompt": { "type": "string" },
                    "agent": {
                        "type": "string",
                        "description": "Name of a loaded agent definition whose body becomes the subagent system prompt"
                    }
                }),
                &["description", "prompt"],
            ),
        },
        Arc::new(move |input: Value| {
            let prompt = input
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let agent = input
                .get("agent")
                .and_then(Value::as_str)
                .map(str::to_string);
            let agents = agents.clone();
            let sub_defs = sub_defs.clone();
            let slot = Arc::clone(&client_slot);
            let user_prompt = user_prompt.clone();
            let fallback = format!(
                "You are a read-only research subagent in workspace {workspace}. Investigate, then reply with a concise conclusion citing path:line."
            );
            Box::pin(async move {
                let system = task_system(&agents, agent.as_deref(), &fallback)?;
                let client = slot
                    .get()
                    .cloned()
                    .ok_or_else(|| "Subagent model is not ready.".to_string())?;
                let mut messages = vec![Msg::User { content: prompt }];
                let mut text = String::new();
                for _ in 0..SUBAGENT_STEPS {
                    let completion = client
                        .chat(&system, &messages, &sub_defs, effort, &mut |_| {})
                        .await
                        .map_err(|e| e.to_string())?;
                    text = completion.content.clone();
                    if completion.tool_calls.is_empty() {
                        return Ok(text);
                    }
                    messages.push(assistant_msg(&completion));
                    for call in &completion.tool_calls {
                        let sub_input: Value = serde_json::from_str(&call.arguments)
                            .unwrap_or_else(|_| Value::Object(Default::default()));
                        let out = sub_exec(&call.name, &sub_input, &user_prompt)
                            .await
                            .unwrap_or_else(|e| e);
                        messages.push(Msg::Tool {
                            tool_call_id: call.id.clone(),
                            content: out,
                        });
                    }
                }
                Ok(text)
            })
        }),
    )
}

/// One subagent tool call: the read-only registry, with the #29 host check in
/// front of `web_fetch` (the TS `subagentFetch` wrapper).
async fn sub_exec(name: &str, input: &Value, user_prompt: &str) -> Result<String, String> {
    if name == "web_fetch" {
        let url = input.get("url").and_then(Value::as_str).unwrap_or("");
        if !crate::policy::host_in_prompt(url, user_prompt) {
            return Err(
                "Subagent may only fetch hosts named in the user prompt; fetch it from the main agent instead."
                    .to_string(),
            );
        }
    }
    tools::execute(name, input).await
}

/// The `memory_save` tool: one self-contained sentence into long-term memory.
fn memory_save_tool(c: &Config, embed: Option<Arc<Embed>>) -> (ToolDef, DynTool) {
    let workspace = c.workspace.clone();
    let embed_model = c.embedding_model.clone();
    (
        ToolDef {
            name: "memory_save".into(),
            description: "Save a durable fact, decision, preference or todo to long-term memory so future chats can recall it. Keep it one self-contained sentence.".into(),
            parameters: obj(
                json!({
                    "text": { "type": "string" },
                    "kind": { "type": "string", "enum": memory::KINDS, "default": "fact" }
                }),
                &["text"],
            ),
        },
        Arc::new(move |input: Value| {
            let text = input
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let kind = input
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("fact")
                .to_string();
            let workspace = workspace.clone();
            let embed = embed.clone();
            let embed_model = embed_model.clone();
            Box::pin(async move {
                // Embedding is a blocking request.
                let id = jail::blocking(move || {
                    memory::add_memory(
                        &text,
                        &kind,
                        &workspace,
                        None,
                        embed.as_deref(),
                        embed_model.as_deref(),
                    )
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
                Ok(format!("Saved memory #{id}"))
            })
        }),
    )
}

/// The `memory_search` tool: top 10 hybrid results, TS line format.
fn memory_search_tool(c: &Config, embed: Option<Arc<Embed>>) -> (ToolDef, DynTool) {
    let workspace = c.workspace.clone();
    (
        ToolDef {
            name: "memory_search".into(),
            description: "Search long-term memory (facts from earlier chats in this workspace)."
                .into(),
            parameters: obj(json!({ "query": { "type": "string" } }), &["query"]),
        },
        Arc::new(move |input: Value| {
            let query = input
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let workspace = workspace.clone();
            let embed = embed.clone();
            Box::pin(async move {
                let rows = jail::blocking(move || {
                    memory::search_memory(&query, &workspace, embed.as_deref(), Some(10))
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
                let out = rows
                    .iter()
                    .map(|m| format!("#{} [{}] {}", m.id, m.kind, m.text))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(if out.is_empty() {
                    "No matching memories.".to_string()
                } else {
                    out
                })
            })
        }),
    )
}

/// The `read_output` tool: what `trim_step` and `shrink` cut, on demand.
fn read_output_tool() -> (ToolDef, DynTool) {
    (
        ToolDef {
            name: "read_output".into(),
            description: "Read the full version of a text that was trimmed to save context. The id is in the trim note; long texts come in sections, so use offset to read on.".into(),
            parameters: obj(
                json!({
                    "id": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 0 }
                }),
                &["id"],
            ),
        },
        Arc::new(|input: Value| {
            let id = input.get("id").and_then(Value::as_str).unwrap_or_default();
            let offset = input.get("offset").and_then(Value::as_u64).unwrap_or(0);
            let out = read_output(id, offset as usize);
            Box::pin(async move { Ok(out) })
        }),
    )
}

/// `mcp__<server>__<tool>` -> (config key, raw tool name). The config key is
/// the cache identity; the longest matching server name wins, so a server
/// named `fx` never steals `fx__srv`'s tools.
fn split_mcp_name(servers: &BTreeMap<String, McpServer>, full: &str) -> Option<(String, String)> {
    servers
        .keys()
        .filter(|name| full.starts_with(&format!("mcp__{name}__")))
        .max_by_key(|name| name.len())
        .map(|name| {
            let rest = full
                .strip_prefix(&format!("mcp__{name}__"))
                .expect("prefix checked above");
            (name.clone(), rest.to_string())
        })
}

/// One MCP tool as a dynamic tool: definition from the server's `tools/list`,
/// execution through the shared client cache (`mcp::call_tool`).
fn mcp_tool(full: &str, def: &mcp::McpToolDef, server: &str, raw: &str) -> (ToolDef, DynTool) {
    let server = server.to_string();
    let raw = raw.to_string();
    (
        ToolDef {
            name: full.to_string().into(),
            description: def.description.clone().into(),
            parameters: def.input_schema.clone(),
        },
        Arc::new(move |input: Value| {
            let server = server.clone();
            let raw = raw.clone();
            Box::pin(async move {
                mcp::call_tool(&server, &raw, input)
                    .await
                    .map_err(|e| e.to_string())
            })
        }),
    )
}

#[derive(Debug)]
pub struct TurnResult {
    pub text: String,
    pub steps: usize,
}

/// Steps in a round, and rounds in a turn.
const MAX_STEPS: usize = 20;
const MAX_ROUNDS: usize = 5;

/// Whether a turn may go on after a round: only while tasks are open and the
/// round completed one, so a model going in circles still stops at 20 steps.
#[derive(Default)]
struct Rounds {
    /// Tasks already completed when the round began.
    done: HashSet<String>,
    /// The round's last task list, if it wrote one.
    last: Option<Vec<tools::Todo>>,
    progressed: bool,
}

impl Rounds {
    fn new(before: Option<Vec<tools::Todo>>) -> Self {
        let mut r = Rounds::default();
        r.begin(before.unwrap_or_default());
        r
    }

    fn begin(&mut self, list: Vec<tools::Todo>) {
        let done = list.into_iter().filter(|t| !t.open());
        self.done = done.map(|t| t.content).collect();
        self.last = None;
        self.progressed = false;
    }

    fn saw(&mut self, list: Vec<tools::Todo>) {
        self.progressed |= list
            .iter()
            .any(|t| !t.open() && !self.done.contains(&t.content));
        self.last = Some(list);
    }

    /// Ends the round; true starts the next.
    fn go_on(&mut self) -> bool {
        let Some(list) = self.last.take() else {
            return false;
        };
        let more = self.progressed && list.iter().any(tools::Todo::open);
        self.begin(list);
        more
    }
}

/// One user turn: stream, run/approve/execute tool calls, repeat until the
/// model answers with text only or its rounds are used up. Stop (#76) fires when
/// the turn finishes (fire and forget).
pub async fn run_turn(
    client: &ChatClient,
    prepared: &Prepared,
    prompt: &str,
    effort: Effort,
    approval: &ApprovalCb,
    on_text: &mut (dyn FnMut(&str) + Send),
) -> Result<TurnResult, AgentError> {
    let turn = run_steps(client, prepared, prompt, effort, approval, on_text);
    with_workspace(&prepared.workspace, turn).await
}

async fn run_steps(
    client: &ChatClient,
    prepared: &Prepared,
    prompt: &str,
    effort: Effort,
    approval: &ApprovalCb,
    on_text: &mut (dyn FnMut(&str) + Send),
) -> Result<TurnResult, AgentError> {
    // The `task` subagent reuses this turn's model (lib/agent.ts shares the
    // `model` object the same way).
    let _ = prepared.client.get_or_init(|| Arc::new(client.clone()));
    let mut tool_defs = tools::tool_defs();
    if prepared.ask.is_some() {
        tool_defs.extend(tools::question_tool_defs());
    }
    tool_defs.extend(prepared.dynamic.iter().map(|(d, _)| d.clone()));
    // An approved plan changes it for the calls that follow.
    let mut mode = prepared.policy.mode;
    let mut messages = prepared.prior.clone();
    messages.push(Msg::User {
        content: prompt.to_string(),
    });
    let mut used: HashSet<String> = HashSet::new();
    // Provider ids are only unique within one response on some servers: a blank or reused id across
    // steps would collide in `used` and refuse a genuine second approval. Explicit duplicates within
    // the same response stay intact so replay protection still catches them.
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut text = String::new();
    let mut steps = 0;
    let mut window = prepared.window;
    let mut rounds = Rounds::new(latest_todos(prepared.prior.iter()));

    while steps == 0 || steps % MAX_STEPS != 0 || (steps < MAX_STEPS * MAX_ROUNDS && rounds.go_on())
    {
        steps += 1;
        // Only what is sent gets trimmed; `messages` keeps the full results.
        let trimmed = trim_step(window, prepared.overhead, &messages);
        let request = trimmed.as_ref().unwrap_or(&messages);
        let sent = client
            .chat(&prepared.system, request, &tool_defs, effort, on_text)
            .await;
        let mut completion = match sent {
            // Too long after tools have run: redo this step only, smaller. A
            // first step has run nothing yet, so the caller can compact.
            Err(e) if steps > 1 && is_overflow(&e.to_string()) => {
                let Some(smaller) = trim_all_tools(request) else {
                    return Err(e.into());
                };
                // The real window is below this request: trim sooner from here.
                window = window.min(message_tokens(request) + prepared.overhead);
                client
                    .chat(&prepared.system, &smaller, &tool_defs, effort, on_text)
                    .await?
            }
            other => other?,
        };
        if let Some(u) = &completion.usage {
            emit(
                prepared,
                Event::Usage {
                    input: u.prompt_tokens,
                    output: u.completion_tokens,
                },
            );
        }
        text = completion.content.clone();
        if completion.tool_calls.is_empty() {
            fire_stop(prepared);
            return Ok(TurnResult { text, steps });
        }
        let mut step_ids = HashSet::new();
        for call in &mut completion.tool_calls {
            if seen_ids.contains(&call.id) {
                call.id = fresh_call_id();
            }
            step_ids.insert(call.id.clone());
        }
        seen_ids.extend(step_ids);
        messages.push(assistant_msg(&completion));
        for call in &completion.tool_calls {
            let content = run_call(call, prepared, approval, &mut used, &mut mode).await;
            if call.name == "todo_write" {
                let input = serde_json::from_str(&call.arguments).unwrap_or_default();
                if let Some(list) = tools::todo_list(&input) {
                    rounds.saw(list);
                }
            }
            messages.push(Msg::Tool {
                tool_call_id: call.id.clone(),
                content,
            });
        }
    }
    // Scheduled and command-line runs have no one to send "continue".
    if prepared.ask.is_some() {
        let note = format!(
            "Stopped after {steps} steps, so this may be unfinished. Send \"continue\" to go on."
        );
        let gap = if text.is_empty() { "" } else { "\n\n" };
        on_text(&format!("{gap}{note}"));
        text = format!("{text}{gap}{note}");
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
    mode: &mut Mode,
) -> String {
    emit(
        prepared,
        Event::ToolStart {
            id: call.id.clone(),
            name: call.name.clone(),
            input: call.arguments.clone(),
        },
    );
    let (output, outcome) = run_call_inner(call, prepared, approval, used, mode).await;
    emit(
        prepared,
        Event::ToolEnd {
            id: call.id.clone(),
            name: call.name.clone(),
            output: output.clone(),
            outcome,
        },
    );
    output
}

fn emit(prepared: &Prepared, event: Event) {
    if let Some(sink) = &prepared.events {
        sink(event);
    }
}

async fn run_call_inner(
    call: &ToolCall,
    prepared: &Prepared,
    approval: &ApprovalCb,
    used: &mut HashSet<String>,
    mode: &mut Mode,
) -> (String, ToolOutcome) {
    use ToolOutcome::{Denied, Done, Failed};
    let input: Value = match serde_json::from_str(&call.arguments) {
        Ok(v) => v,
        Err(e) => return (format!("Invalid tool arguments: {e}"), Failed),
    };
    // Stop takes effect where the turn yields: give it a chance before every
    // call, so the rest of a batch doesn't run on after it.
    tokio::task::yield_now().await;

    // PreToolUse runs before approval: a blocked call is denied, never asked.
    let pre = off_thread_hooks(
        &prepared.hooks,
        &prepared.workspace,
        HookEvent::PreToolUse,
        json!({ "tool_name": call.name, "tool_input": input }),
    )
    .await;
    if let Some(reason) = pre.blocked {
        return (reason, Denied);
    }

    let mut ctx = prepared.policy.clone();
    ctx.mode = *mode;
    // #70: an MCP tool is a write unless its (trusted) server declared it
    // read-only — `isWrite` in lib/agent.ts prepareAgent.
    ctx.is_write = WRITE_TOOLS.contains(&call.name.as_str())
        || (call.name.starts_with("mcp__") && !prepared.mcp_read_only.contains(&call.name));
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
    if decision == Decision::Review {
        decision = match prepared.client.get() {
            Some(client) => {
                let mut said: Vec<String> = prepared
                    .prior
                    .iter()
                    .filter_map(|m| match m {
                        Msg::User { content } => Some(content.clone()),
                        _ => None,
                    })
                    .collect();
                said.push(ctx.user_prompt.clone());
                judge::judge(client, &said, &prepared.workspace, &call.name, &input).await
            }
            None => Decision::Ask,
        };
    }
    let target = write_target(&call.name, &input);
    match decision {
        // Denied calls never execute — and never reach PostToolUse, like the
        // AI SDK's rejected toolApproval.
        Decision::Denied(reason) => return (reason, Denied),
        Decision::Run => {}
        Decision::Ask | Decision::Review => {
            if used.contains(&call.id) {
                return ("This tool approval was already used.".to_string(), Denied);
            }
            let seen = target.as_deref().map(file_state);
            match approval(call.clone()).await {
                Decision::Run => {}
                Decision::Denied(reason) => return (reason, Denied),
                // A callback answers yes or no; anything else is not an approval.
                Decision::Ask | Decision::Review => {
                    return ("Approval was not answered.".to_string(), Denied)
                }
            }
            used.insert(call.id.clone());
            // The answer was about the file as it was when asked.
            if target.as_deref().map(file_state) != seen {
                return (
                    "The file changed on disk while this call waited for approval, so nothing was written. Read the file again, then retry.".to_string(),
                    Failed,
                );
            }
        }
    }
    // Only a listener needs the old content.
    let watched = target.filter(|_| prepared.events.is_some());
    let before = watched.as_deref().map(contents);
    // Tool errors land in the result without PostToolUse (the TS wrapper only
    // runs after a successful execute).
    let result = match (&prepared.ask, call.name.as_str()) {
        (Some(ask), "todo_write" | "ask_user" | "exit_plan_mode") => {
            interact(ask, &call.name, &input, mode).await
        }
        _ => exec(call, prepared, &input).await,
    };
    let out = match result {
        Ok(o) => o,
        Err(e) => return (e, Failed),
    };

    // PostToolUse: hook stdout is appended to the tool result.
    let post = off_thread_hooks(
        &prepared.hooks,
        &prepared.workspace,
        HookEvent::PostToolUse,
        json!({ "tool_name": call.name, "tool_input": input, "tool_response": out }),
    )
    .await;
    // Read after the hook, so a formatter's work is part of the change.
    if let (Some(path), Some(before)) = (&watched, before) {
        report_change(prepared, path, before);
    }
    if post.context.is_empty() {
        (out, Done)
    } else {
        (format!("{out}\n[hook] {}", post.context), Done)
    }
}

/// The file a `write_file`/`edit_file` call is about, inside the jail.
fn write_target(name: &str, input: &Value) -> Option<PathBuf> {
    if !matches!(name, "write_file" | "edit_file") {
        return None;
    }
    jail(input.get("path")?.as_str()?).ok()
}

/// Everything an approval depends on; a missing file is a state too.
fn file_state(path: &Path) -> Result<Vec<u8>, std::io::ErrorKind> {
    std::fs::read(path).map_err(|e| e.kind())
}

/// A file's bytes for [`Event::FileChanged`]: `Some(None)` if there is no file,
/// `None` if it is too big or can't be read.
fn contents(path: &Path) -> Option<Option<Vec<u8>>> {
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
        Ok(m) if m.len() <= MAX_DIFF_BYTES as u64 => std::fs::read(path).ok().map(Some),
        _ => None,
    }
}

fn report_change(prepared: &Prepared, path: &Path, before: Option<Option<Vec<u8>>>) {
    let (before, after, omitted) = match (before, contents(path)) {
        (_, Some(None)) => return, // a hook removed it
        (Some(before), Some(Some(after))) => (before, after, false),
        _ => (None, Vec::new(), true),
    };
    emit(
        prepared,
        Event::FileChanged {
            path: shown_path(path),
            before,
            after,
            omitted,
        },
    );
}

/// Hooks off the async threads: they can take 30 seconds, and neither Stop
/// nor other chats' turns should have to wait for them.
async fn off_thread_hooks(
    hooks: &hooks::Hooks,
    ws: &str,
    event: HookEvent,
    payload: Value,
) -> HookResult {
    if hooks.get(event).is_empty() {
        return HookResult::default();
    }
    let hooks = hooks.clone();
    let ws = ws.to_string();
    tokio::task::spawn_blocking(move || hooks::run_hooks(&hooks, event, &payload, Path::new(&ws)))
        .await
        .unwrap_or_else(|e| HookResult {
            // A guard that crashed has not said yes.
            blocked: Some(format!("Hook failed: {e}")),
            ..HookResult::default()
        })
}

/// `todo_write`, `ask_user` and `exit_plan_mode`; on the web the last two are
/// answered by the page (app/page.tsx).
async fn interact(
    ask: &AskCb,
    name: &str,
    input: &Value,
    mode: &mut Mode,
) -> Result<String, String> {
    let text = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("Invalid input: {key} must be a non-empty string"))
    };
    match name {
        "ask_user" => {
            let question = text("question")?;
            let options: Vec<String> = input
                .get("options")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .filter(|o: &Vec<String>| (2..=4).contains(&o.len()))
                .ok_or("Invalid input: options must be 2 to 4 strings")?;
            let answer = ask(Question::Choice { question, options }).await;
            Ok(answer
                .unwrap_or_else(|| "User dismissed the question without answering.".to_string()))
        }
        "exit_plan_mode" => {
            let markdown = text("plan")?;
            let answer = ask(Question::Plan { markdown })
                .await
                .unwrap_or_else(|| tools::PLAN_REJECTED.to_string());
            if answer == tools::PLAN_APPROVED {
                *mode = Mode::Auto;
            }
            Ok(answer)
        }
        _ => tools::todo_result(input),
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
    use crate::test_support::{env_lock, spawn_mock, text_turn, tool_turn};
    use serde_json::json;
    use std::sync::Mutex;
    use std::time::Duration;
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

    /// P4a GUI seam: `prepared.prior` seeds the transcript ahead of this
    /// turn's prompt, and the event sink sees tool lifecycle + usage events.
    #[tokio::test]
    async fn prior_messages_and_event_sink() {
        let ws = workspace();
        let script = Script::new(vec![Decision::Run]);
        let log: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));

        let mock = spawn_mock(Arc::new(move |r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let answered = body["messages"]
                .as_array()
                .is_some_and(|ms| ms.iter().any(|m| m["role"] == "tool"));
            if answered {
                (
                    200,
                    "text/event-stream".into(),
                    crate::test_support::sse(&[
                        serde_json::json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"done"},"finish_reason":null}]}),
                        serde_json::json!({"usage":{"prompt_tokens":9000,"completion_tokens":5,"total_tokens":9005}}),
                        serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
                    ]),
                )
            } else {
                (
                    200,
                    "text/event-stream".into(),
                    tool_turn(&[(
                        "call_p",
                        "write_file",
                        json!({ "path": "p.txt", "content": "x" }),
                    )]),
                )
            }
        }));

        let cfg = config(&ws);
        let mut prepared = prepare(&cfg, "again", PrepareOpts::default())
            .await
            .expect("prepare");
        prepared.prior = vec![Msg::User {
            content: "earlier turn".into(),
        }];
        prepared.events = Some(Arc::new({
            let log = Arc::clone(&log);
            move |e| log.lock().unwrap_or_else(|x| x.into_inner()).push(e)
        }));
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let result = run_turn(
            &client,
            &prepared,
            "again",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");
        assert_eq!(result.text, "done");

        // The model saw the prior transcript before this turn's prompt.
        let reqs = mock.requests.lock().unwrap();
        let first: Value = serde_json::from_str(&reqs[0].body).unwrap();
        let msgs = first["messages"].as_array().unwrap();
        assert_eq!(msgs[1]["content"], "earlier turn");
        assert_eq!(msgs[2]["content"], "again");

        let log = log.lock().unwrap_or_else(|e| e.into_inner());
        let names: Vec<(&str, Option<ToolOutcome>)> = log
            .iter()
            .filter_map(|e| match e {
                Event::ToolStart { name, .. } => Some((name.as_str(), None)),
                Event::ToolEnd { name, outcome, .. } => Some((name.as_str(), Some(*outcome))),
                Event::Usage { .. } | Event::FileChanged { .. } => None,
            })
            .collect();
        assert_eq!(
            names,
            vec![
                ("write_file", None),
                ("write_file", Some(ToolOutcome::Done))
            ]
        );
        assert!(
            log.iter().any(|e| matches!(
                e,
                Event::Usage {
                    input: 9000,
                    output: 5
                }
            )),
            "usage event emitted: {log:?}"
        );
    }

    /// A denial yields the reason as the tool result, nothing executes, and
    /// the loop continues to the text answer.
    #[tokio::test]
    async fn outcomes_tell_denied_from_failed() {
        let ws = workspace();
        let script = Script::new(vec![Decision::Denied("no".to_string())]);
        let mock = spawn_mock(Arc::new(|r: &crate::test_support::Record| {
            let turn = if r.body.contains("\"role\":\"tool\"") {
                text_turn("done")
            } else {
                tool_turn(&[
                    ("c1", "write_file", json!({ "path": "a", "content": "x" })),
                    ("c2", "read_file", json!({ "path": "missing" })),
                ])
            };
            (200, "text/event-stream".into(), turn)
        }));
        let mut prepared = prepare(&config(&ws), "go", PrepareOpts::default())
            .await
            .expect("prepare");
        let seen: Arc<Mutex<Vec<ToolOutcome>>> = Arc::default();
        let sink = Arc::clone(&seen);
        prepared.events = Some(Arc::new(move |e| {
            if let Event::ToolEnd { outcome, .. } = e {
                sink.lock().unwrap().push(outcome);
            }
        }));
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        run_turn(
            &client,
            &prepared,
            "go",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");
        assert_eq!(
            *seen.lock().unwrap(),
            [ToolOutcome::Denied, ToolOutcome::Failed]
        );
    }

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

    /// Blank or reused tool-call ids across consecutive steps must not collide in
    /// USED_APPROVALS: each genuine approval runs with a fresh id.
    #[tokio::test]
    async fn blank_and_reused_ids_across_steps_still_approve() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ws = workspace();
        let script = Script::new(vec![Decision::Run, Decision::Run, Decision::Run]);
        let turn = Arc::new(AtomicUsize::new(0));

        let mock = spawn_mock(Arc::new(move |_: &crate::test_support::Record| {
            let i = turn.fetch_add(1, Ordering::Relaxed);
            let body = match i {
                0 => tool_turn(&[("", "write_file", json!({ "path": "a.txt", "content": "a" }))]),
                1 => tool_turn(&[(
                    "call_same",
                    "write_file",
                    json!({ "path": "b.txt", "content": "b" }),
                )]),
                2 => tool_turn(&[(
                    "call_same",
                    "write_file",
                    json!({ "path": "c.txt", "content": "c" }),
                )]),
                _ => text_turn("done"),
            };
            (200, "text/event-stream".into(), body)
        }));

        let cfg = config(&ws);
        let prepared = prepare(&cfg, "write three", PrepareOpts::default())
            .await
            .expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let result = run_turn(
            &client,
            &prepared,
            "write three",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");

        assert_eq!(result.text, "done");
        for name in ["a.txt", "b.txt", "c.txt"] {
            assert!(
                ws.path().join(name).exists(),
                "{name} should have been written after approval"
            );
        }
        let asked = script.asked.lock().unwrap();
        assert_eq!(asked.len(), 3);
        let unique: HashSet<&String> = asked.iter().collect();
        assert_eq!(unique.len(), 3, "approval ids must be distinct: {asked:?}");
    }

    /// A callback answer that is not yes/no (the in-process analogue of a
    /// forged approval — there is no wire format to sign) executes nothing
    /// and reports it as the tool result.
    #[tokio::test]
    async fn unanswered_approval_is_not_an_approval() {
        let ws = workspace();
        let script = Script::new(vec![Decision::Ask]);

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
                        "call_u",
                        "write_file",
                        json!({ "path": "unanswered.txt", "content": "x" }),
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

        assert!(
            !ws.path().join("unanswered.txt").exists(),
            "an unanswered approval must not execute"
        );
        assert_eq!(result.text, "done");
        let reqs = mock.requests.lock().unwrap();
        let last: Value = serde_json::from_str(&reqs.last().unwrap().body).unwrap();
        let tool_msg = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool")
            .expect("tool result sent back");
        assert_eq!(tool_msg["content"], "Approval was not answered.");
        // The approval id was not consumed: a later call may still ask.
        assert_eq!(*script.asked.lock().unwrap(), vec!["call_u".to_string()]);
    }

    /// Auto: the safety check's answer decides a command, and the user is asked
    /// only when it gives none (check-judge).
    #[tokio::test]
    async fn auto_lets_the_safety_check_decide() {
        for (answer, runs, asks) in [
            ("ALLOW", true, 0),
            ("BLOCK: not part of the task", false, 0),
            ("not sure", false, 1),
        ] {
            let ws = workspace();
            let mock = spawn_mock(Arc::new(move |r: &crate::test_support::Record| {
                let body: Value = serde_json::from_str(&r.body).unwrap();
                let msgs = body["messages"].as_array().unwrap();
                let reply = if msgs[0]["content"] == judge::JUDGE_SYSTEM {
                    let shown = msgs[1]["content"].as_str().unwrap();
                    assert!(shown.contains("make the file") && shown.contains("echo ok> ran.txt"));
                    text_turn(answer)
                } else if msgs.iter().any(|m| m["role"] == "tool") {
                    text_turn("done")
                } else {
                    tool_turn(&[("call_j", "bash", json!({ "command": "echo ok> ran.txt" }))])
                };
                (200, "text/event-stream".into(), reply)
            }));
            let cfg = Config {
                mode: crate::config::Mode::Auto,
                ..config(&ws)
            };
            let prepared = prepare(&cfg, "make the file", PrepareOpts::default())
                .await
                .expect("prepare");
            let script = Script::new(vec![Decision::Denied("no".into())]);
            run_turn(
                &ChatClient::new(mock.base_url.clone(), vec![], true, "x"),
                &prepared,
                "make the file",
                Effort::Medium,
                &script.cb(),
                &mut |_| {},
            )
            .await
            .expect("turn");
            assert_eq!(ws.path().join("ran.txt").exists(), runs, "{answer}");
            assert_eq!(script.asked.lock().unwrap().len(), asks, "{answer}");
        }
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
            headless
                .dynamic
                .iter()
                .all(|(d, _)| !d.name.starts_with("schedule_")),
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

    /// The repo root (bundled `skills/`), like skills.rs's `repo_app`.
    fn repo_app() -> String {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .to_string_lossy()
            .into_owned()
    }

    /// A local fixture plugin (agents + one skill) installed in `dir`.
    fn fixture_plugin(dir: &Path) {
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::write(
            dir.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"fx","agents":"./agents"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("helper.md"),
            "---\nname: helper\ndescription: helps\ntools: Read, Grep\nmodel: sonnet\n---\nYou are the helper.",
        )
        .unwrap();
        std::fs::write(
            dir.join("agents").join("plain.md"),
            "---\ndescription: no name\n---\nPlain body.",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("skills").join("hello")).unwrap();
        std::fs::write(
            dir.join("skills").join("hello").join("SKILL.md"),
            "---\ndescription: hi\n---\nhello",
        )
        .unwrap();
    }

    fn plugin_config(ws: &TempDir, fx: &TempDir) -> Config {
        let mut cfg = config(ws);
        cfg.plugins.insert(
            "fx@local".into(),
            json!({
                "enabled": true,
                "path": fx.path().to_string_lossy(),
                "marketplace": "local"
            }),
        );
        cfg
    }

    /// #78 check-plugins asserts: the task tool lists loaded agent
    /// definitions (plugin prefixed, project gated on trust), accepts an
    /// optional `agent` input, `task_system` picks the body or errors on an
    /// unknown name — and the system prompt lists the plugin's skill like any
    /// other.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn task_tool_lists_agents_and_task_system() {
        let _g = env_lock();
        std::env::set_var("OPENCLAUDE_APP", repo_app());
        let ws = workspace();
        let proj = ws.path().join(".claude").join("agents");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("probe.md"),
            "---\ndescription: project probe\n---\nProject body.",
        )
        .unwrap();
        let fx = TempDir::new().expect("fx");
        fixture_plugin(fx.path());

        let cfg = plugin_config(&ws, &fx);
        let prepared = prepare(&cfg, "hi", PrepareOpts::default())
            .await
            .expect("prepare");
        let (task_def, _) = prepared
            .dynamic
            .iter()
            .find(|(d, _)| d.name == "task")
            .expect("task tool registered");
        let desc = task_def.description.to_string();
        assert!(desc.contains("- fx:helper: helps"), "{desc}");
        assert!(desc.contains("- fx:plain: no name"), "{desc}");
        assert!(
            !desc.contains("probe"),
            "untrusted project agents stay hidden from the task tool (#78)"
        );
        let props = &task_def.parameters["properties"];
        assert!(
            props.get("agent").is_some() && props.get("prompt").is_some(),
            "task accepts an optional agent name: {props}"
        );

        // System prompt: bundled always-on skill inlined, plugin skill listed,
        // user-only bundled skills never offered to the model.
        assert!(
            prepared.system.contains("# Default skill: using-skills"),
            "default skill inlined"
        );
        assert!(
            prepared.system.contains("- fx:hello:"),
            "plugin skill listed"
        );
        assert!(
            !prepared.system.contains("- init:"),
            "user-only skill hidden"
        );
        // idea-first: only where someone can say yes.
        assert!(
            !prepared.system.contains("idea-first"),
            "a run nobody answers must not wait for a yes"
        );
        let (ask, _) = answering(None);
        let chat = prepare(&cfg, "hi", ask.clone()).await.expect("prepare");
        assert!(
            chat.system.contains("# Default skill: idea-first")
                && chat.system.contains("# Default skill: using-skills")
                && chat.system.contains("# Default skill: working-rules"),
            "the bundled always-on skills fit the budget together"
        );
        let scheduled = PrepareOpts {
            headless: true,
            ..ask
        };
        let scheduled = prepare(&cfg, "hi", scheduled).await.expect("prepare");
        assert!(!scheduled.system.contains("idea-first"));

        let defs = crate::agents::list_agents(&cfg);
        assert_eq!(
            task_system(&defs, Some("fx:helper"), "default").unwrap(),
            "You are the helper.",
            "an agent's body becomes the subagent system prompt"
        );
        assert_eq!(
            task_system(&defs, None, "default").unwrap(),
            "default",
            "no agent keeps the default subagent prompt"
        );
        let err = task_system(&defs, Some("nope"), "default").unwrap_err();
        assert!(err.contains("Unknown agent: nope"), "{err}");

        let mut trusted = cfg.clone();
        trusted.trusted_workspaces = vec![ws.path().to_string_lossy().into_owned()];
        assert!(
            crate::agents::list_agents(&trusted)
                .iter()
                .any(|a| a.name == "probe"),
            "trusted workspace loads its project agents (#78)"
        );
    }

    /// #78 end to end: `task` runs a nested loop on the turn's model with the
    /// chosen agent's body as its system prompt, over exactly the read-only
    /// tool subset (list/read/grep/web_fetch/web_search).
    #[tokio::test]
    async fn task_subagent_runs_with_the_agent_prompt() {
        let ws = workspace();
        let fx = TempDir::new().expect("fx");
        fixture_plugin(fx.path());
        let cfg = plugin_config(&ws, &fx);

        let sub_tools: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&sub_tools);
        let mock = spawn_mock(Arc::new(move |r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).expect("json");
            let msgs = body["messages"].as_array().cloned().unwrap_or_default();
            let system = msgs
                .first()
                .and_then(|m| m["content"].as_str())
                .unwrap_or("");
            let answered = msgs.iter().any(|m| m["role"] == "tool");
            if system.contains("You are the helper.") {
                *seen.lock().unwrap() = Some(body["tools"].clone());
                (200, "text/event-stream".into(), text_turn("subagent done"))
            } else if answered {
                (200, "text/event-stream".into(), text_turn("main done"))
            } else {
                (
                    200,
                    "text/event-stream".into(),
                    tool_turn(&[(
                        "call_t",
                        "task",
                        json!({"description": "d", "prompt": "p", "agent": "fx:helper"}),
                    )]),
                )
            }
        }));

        let prepared = prepare(&cfg, "delegate", PrepareOpts::default())
            .await
            .expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let script = Script::new(vec![]);
        let result = run_turn(
            &client,
            &prepared,
            "delegate",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");

        assert_eq!(result.text, "main done");
        assert!(
            script.asked.lock().unwrap().is_empty(),
            "task is read-only: never asks"
        );
        let tools = sub_tools
            .lock()
            .unwrap()
            .clone()
            .expect("the subagent request went out");
        let names: Vec<&str> = tools
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap_or_default())
            .collect();
        for want in ["list_files", "read_file", "grep", "web_search", "web_fetch"] {
            assert!(names.contains(&want), "subagent has {want}: {names:?}");
        }
        assert_eq!(names.len(), 5, "read-only subset only: {names:?}");
    }

    /// Headless subagents get no `web_fetch` at all (they can't ask for an
    /// approval, so they can't fetch either).
    #[tokio::test]
    async fn task_subagent_headless_has_no_web_fetch() {
        let ws = workspace();
        let fx = TempDir::new().expect("fx");
        fixture_plugin(fx.path());
        let cfg = plugin_config(&ws, &fx);

        let sub_tools: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&sub_tools);
        let mock = spawn_mock(Arc::new(move |r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).expect("json");
            let msgs = body["messages"].as_array().cloned().unwrap_or_default();
            let system = msgs
                .first()
                .and_then(|m| m["content"].as_str())
                .unwrap_or("");
            let answered = msgs.iter().any(|m| m["role"] == "tool");
            if system.contains("You are the helper.") {
                *seen.lock().unwrap() = Some(body["tools"].clone());
                (200, "text/event-stream".into(), text_turn("subagent done"))
            } else if answered {
                (200, "text/event-stream".into(), text_turn("main done"))
            } else {
                (
                    200,
                    "text/event-stream".into(),
                    tool_turn(&[(
                        "call_t",
                        "task",
                        json!({"description": "d", "prompt": "p", "agent": "fx:helper"}),
                    )]),
                )
            }
        }));

        let prepared = prepare(
            &cfg,
            "delegate",
            PrepareOpts {
                headless: true,
                ..PrepareOpts::default()
            },
        )
        .await
        .expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let script = Script::new(vec![]);
        run_turn(
            &client,
            &prepared,
            "delegate",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");

        let tools = sub_tools
            .lock()
            .unwrap()
            .clone()
            .expect("the subagent request went out");
        let names: Vec<&str> = tools
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap_or_default())
            .collect();
        assert!(
            !names.contains(&"web_fetch"),
            "headless subagent drops web_fetch: {names:?}"
        );
        assert!(names.contains(&"web_search"), "{names:?}");
    }

    /// `memory_save` / `memory_search` roundtrip through the tools with the
    /// config's embedder stubbed by a local `/embeddings` endpoint, and the
    /// saved fact lands in the next turn's system prompt via `recall`.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn memory_tools_roundtrip_and_recall() {
        let _g = env_lock();
        let data = TempDir::new().expect("data");
        std::env::set_var("OPENCLAUDE_DATA", data.path());
        crate::memory::close();
        let ws = workspace();

        // Stub embedder: an embeddings endpoint whose vector depends on the
        // text, so vector search doesn't match everything.
        let emb = spawn_mock(Arc::new(|r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap_or(Value::Null);
            let text = body["input"].as_str().unwrap_or("").to_lowercase();
            let v = vec![
                if text.contains("port") { 1.0 } else { 0.0 },
                if text.contains("server") { 1.0 } else { 0.0 },
                0.01,
            ];
            (
                200,
                "application/json".into(),
                json!({ "data": [{ "embedding": v }] }).to_string(),
            )
        }));

        let mut cfg = config(&ws);
        cfg.custom.push(crate::config::Provider {
            id: "mock".into(),
            name: "Mock".into(),
            base_url: emb.base_url.clone(),
            key_name: "MOCK_KEY".into(),
            keys_url: None,
            example: "mock/x".into(),
            local: None,
        });
        cfg.embedding_model = Some("mock/x".into());
        cfg.keys.insert("mock".into(), vec!["k".into()]);

        let prepared = prepare(&cfg, "port", PrepareOpts::default())
            .await
            .expect("prepare");
        let tool = |p: &Prepared, n: &str| {
            p.dynamic
                .iter()
                .find(|(d, _)| d.name == n)
                .unwrap_or_else(|| panic!("{n} registered"))
                .1
                .clone()
        };

        // Nothing saved yet: keyword search has nothing to return.
        let none = tool(&prepared, "memory_search")(json!({ "query": "zzz nomatch zzz" }))
            .await
            .expect("search");
        assert_eq!(none, "No matching memories.");

        let out =
            tool(&prepared, "memory_save")(json!({ "text": "The dev server runs on port 3000" }))
                .await
                .expect("save");
        assert!(out.starts_with("Saved memory #"), "{out}");

        let found = tool(&prepared, "memory_search")(json!({ "query": "which port does it use" }))
            .await
            .expect("search");
        assert!(found.contains("port 3000"), "{found}");
        assert!(
            emb.requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.body.contains("\"model\":\"x\"") && r.body.contains("\"input\"")),
            "the stubbed embedder was called"
        );

        let again = prepare(&cfg, "port", PrepareOpts::default())
            .await
            .expect("prepare");
        assert!(
            again.system.contains("# Relevant memories"),
            "recall section: {}",
            again.system
        );
        assert!(again.system.contains("port 3000"), "{}", again.system);
        crate::memory::close();
    }

    /// Run one `write_file` for a turn prepared in one folder while the
    /// thread's fallback folder is another; returns (its folder, the other,
    /// approvals asked).
    async fn write_from_elsewhere(
        path: &str,
        mode: crate::config::Mode,
    ) -> (TempDir, TempDir, usize) {
        let own = workspace();
        let cfg = Config {
            mode,
            ..config(&own)
        };
        let path = path.to_string();
        let mock = spawn_mock(Arc::new(move |r: &crate::test_support::Record| {
            let body = if r.body.contains("tool_call_id") {
                text_turn("done")
            } else {
                tool_turn(&[("w", "write_file", json!({ "path": path, "content": "x" }))])
            };
            (200, "text/event-stream".into(), body)
        }));
        let prepared = prepare(&cfg, "go", PrepareOpts::default()).await.unwrap();
        let other = workspace(); // now the thread points somewhere else
        let script = Script::new(vec![Decision::Run]);
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        run_turn(
            &client,
            &prepared,
            "go",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .unwrap();
        let asked = script.asked.lock().unwrap().len();
        (own, other, asked)
    }

    #[tokio::test]
    async fn turn_uses_prepared_workspace() {
        let (own, other, _) = write_from_elsewhere("note.txt", crate::config::Mode::Ask).await;
        assert!(own.path().join("note.txt").exists());
        assert!(!other.path().join("note.txt").exists());
    }

    /// How late a 50 ms timer fires beside `work` on this one thread.
    async fn timer_beside<T>(work: impl std::future::Future<Output = T>) -> (T, Duration) {
        let started = std::time::Instant::now();
        tokio::join!(work, async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            started.elapsed()
        })
    }

    /// A shell command that takes about a second.
    fn slow_command() -> &'static str {
        if cfg!(windows) {
            "ping -n 2 127.0.0.1 >NUL"
        } else {
            "sleep 1"
        }
    }

    /// Other chats share the runtime: a slow hook must not hold its thread.
    #[tokio::test]
    async fn slow_prompt_hook_does_not_stall_the_runtime() {
        let ws = workspace();
        let mut c = config(&ws);
        c.hooks.insert(
            "UserPromptSubmit".into(),
            vec![json!({"hooks":[{"type":"command","command":slow_command()}]})],
        );
        let (p, late) = timer_beside(prepare(&c, "x", PrepareOpts::default())).await;
        p.expect("prepare");
        assert!(late < Duration::from_millis(700), "stalled for {late:?}");
    }

    #[tokio::test]
    async fn slow_skill_does_not_stall_the_runtime() {
        let ws = workspace();
        let dir = ws.path().join(".claude/skills/slow");
        std::fs::create_dir_all(&dir).unwrap();
        let body = format!("---\ndescription: slow\n---\n!`{}`\ndone\n", slow_command());
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
        let mut c = config(&ws);
        c.trusted_workspaces = vec![c.workspace.clone()];
        let p = prepare(&c, "x", PrepareOpts::default())
            .await
            .expect("prepare");
        let skill = p.dynamic.iter().find(|(d, _)| d.name == "skill").unwrap();
        let (out, late) = timer_beside((skill.1)(json!({"name":"slow"}))).await;
        assert!(out.expect("skill").contains("done"));
        assert!(late < Duration::from_millis(700), "stalled for {late:?}");
    }

    #[tokio::test]
    async fn protected_check_uses_prepared_workspace() {
        let (own, other, asked) =
            write_from_elsewhere(".git/config", crate::config::Mode::Auto).await;
        assert_eq!(asked, 1, "protected write must ask in Auto");
        assert!(own.path().join(".git/config").exists());
        assert!(!other.path().join(".git").exists());
    }

    /// A provider that rejects any request longer than `cap` bytes the way
    /// OpenAI does, and otherwise plays `script[n]` for the n-th accepted one.
    fn capped_mock(cap: usize, script: Vec<String>) -> crate::test_support::MockServer {
        let accepted = Mutex::new(0usize);
        spawn_mock(Arc::new(move |r: &crate::test_support::Record| {
            if r.body.len() > cap {
                return (
                    400,
                    "application/json".into(),
                    r#"{"error":{"message":"This model's maximum context length is 8192 tokens."}}"#
                        .into(),
                );
            }
            let mut n = accepted.lock().unwrap();
            let body = script[(*n).min(script.len() - 1)].clone();
            *n += 1;
            (200, "text/event-stream".into(), body)
        }))
    }

    /// One turn's own tool output must not grow past the window: older
    /// results are clipped before the request is sent.
    #[tokio::test]
    async fn long_turn_trims_old_tool_output() {
        let ws = workspace();
        std::fs::write(ws.path().join("big.txt"), "z".repeat(18_000)).unwrap();
        let read = |id: &str| tool_turn(&[(id, "read_file", json!({ "path": "big.txt" }))]);
        let mock = capped_mock(usize::MAX, vec![read("r1"), read("r2"), text_turn("done")]);
        let mut prepared = prepare(&config(&ws), "go", PrepareOpts::default())
            .await
            .unwrap();
        prepared.window = 10_000;
        prepared.overhead = 0;
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let cb = Script::new(vec![]).cb();
        run_turn(&client, &prepared, "go", Effort::Medium, &cb, &mut |_| {})
            .await
            .unwrap();
        let reqs = mock.requests.lock().unwrap();
        assert!(!reqs[1].body.contains("to fit the context window"));
        assert!(
            reqs[2].body.contains("to fit the context window"),
            "the first read should have been clipped by request 3"
        );
    }

    /// An overflow after a write resumes at the failed step: the write is
    /// neither asked for nor run again.
    #[tokio::test]
    async fn overflow_mid_turn_resumes_the_step() {
        let ws = workspace();
        std::fs::write(ws.path().join("big.txt"), "z".repeat(18_000)).unwrap();
        let prepared = prepare(&config(&ws), "go", PrepareOpts::default())
            .await
            .unwrap();
        // Room for the prompt and tools, not for the 18,000 chars read on top.
        let mock = capped_mock(
            prepared.system.len() + 20_000,
            vec![
                tool_turn(&[
                    (
                        "w",
                        "write_file",
                        json!({ "path": "a.txt", "content": "x" }),
                    ),
                    ("r", "read_file", json!({ "path": "big.txt" })),
                ]),
                text_turn("done"),
            ],
        );
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let script = Script::new(vec![Decision::Run]);
        let out = run_turn(
            &client,
            &prepared,
            "go",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("the trimmed retry fits");
        assert_eq!(out.text, "done");
        assert_eq!(*script.asked.lock().unwrap(), vec!["w".to_string()]);
        assert_eq!(mock.requests.lock().unwrap().len(), 3);
    }

    /// Nothing left to trim: the overflow is reported, not retried forever.
    #[tokio::test]
    async fn overflow_with_nothing_to_trim_fails_once() {
        let ws = workspace();
        let first = Mutex::new(true);
        let mock = spawn_mock(Arc::new(move |_: &crate::test_support::Record| {
            if std::mem::take(&mut *first.lock().unwrap()) {
                let call = tool_turn(&[("l", "list_files", json!({}))]);
                return (200, "text/event-stream".into(), call);
            }
            let err = r#"{"error":{"message":"maximum context length exceeded"}}"#;
            (400, "application/json".into(), err.into())
        }));
        let prepared = prepare(&config(&ws), "go", PrepareOpts::default())
            .await
            .unwrap();
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let cb = Script::new(vec![]).cb();
        let Err(err) = run_turn(&client, &prepared, "go", Effort::Medium, &cb, &mut |_| {}).await
        else {
            panic!("still too long");
        };
        assert!(crate::context::is_overflow(&err.to_string()), "{err}");
        assert_eq!(mock.requests.lock().unwrap().len(), 2);
    }

    /// Nothing runs in a folder that is gone.
    #[tokio::test]
    async fn missing_folder_is_refused() {
        let ws = workspace();
        let cfg = config(&ws);
        drop(ws);
        let err = prepare(&cfg, "go", PrepareOpts::default()).await.err();
        assert!(err.unwrap_or_default().contains("no longer exists"));
    }

    /// The model makes `calls` one per step, then says "done".
    fn calls_mock(calls: Vec<(&'static str, Value)>) -> crate::test_support::MockServer {
        spawn_mock(Arc::new(move |r: &crate::test_support::Record| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let done = body["messages"]
                .as_array()
                .map_or(0, |ms| ms.iter().filter(|m| m["role"] == "tool").count());
            let turn = match calls.get(done) {
                Some((name, args)) => tool_turn(&[(&format!("call_{done}"), name, args.clone())]),
                None => text_turn("done"),
            };
            (200, "text/event-stream".into(), turn)
        }))
    }

    struct Ran {
        /// Tool results, in call order.
        results: Vec<String>,
        /// The `FileChanged` events.
        changes: Vec<Event>,
    }

    /// One whole turn of `calls`.
    async fn run_calls(
        cfg: &Config,
        opts: PrepareOpts,
        script: &Arc<Script>,
        calls: Vec<(&'static str, Value)>,
    ) -> Ran {
        let mock = calls_mock(calls);
        let mut prepared = prepare(cfg, "go", opts).await.expect("prepare");
        let changes: Arc<Mutex<Vec<Event>>> = Arc::default();
        prepared.events = Some(Arc::new({
            let changes = Arc::clone(&changes);
            move |e| {
                if matches!(e, Event::FileChanged { .. }) {
                    changes.lock().unwrap().push(e);
                }
            }
        }));
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        run_turn(
            &client,
            &prepared,
            "go",
            Effort::Medium,
            &script.cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");
        let reqs = mock.requests.lock().unwrap();
        let last: Value = serde_json::from_str(&reqs.last().unwrap().body).unwrap();
        let results = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].as_str().unwrap().to_string())
            .collect();
        let changes = changes.lock().unwrap().clone();
        Ran { results, changes }
    }

    fn changed(path: &str, before: Option<&str>, after: &str) -> Event {
        Event::FileChanged {
            path: path.into(),
            before: before.map(|b| b.as_bytes().to_vec()),
            after: after.as_bytes().to_vec(),
            omitted: false,
        }
    }

    /// Nobody approves one thing and gets another: a file that moved on while
    /// the question was open is left alone, a missing file counting as a state.
    #[tokio::test]
    async fn changed_since_approval() {
        let ws = workspace();
        std::fs::write(ws.path().join("a.txt"), "old").unwrap();
        std::fs::write(ws.path().join("b.txt"), "old").unwrap();
        let root = ws.path().to_path_buf();
        let script = Script::new(vec![Decision::Run; 3]).with_hook(Box::new(move |call| {
            // Someone else edits, creates and deletes while the user reads.
            match call.id.as_str() {
                "call_0" => std::fs::write(root.join("a.txt"), "old, theirs").unwrap(),
                "call_1" => std::fs::write(root.join("new.txt"), "theirs").unwrap(),
                _ => std::fs::remove_file(root.join("b.txt")).unwrap(),
            }
        }));
        let ran = run_calls(
            &config(&ws),
            PrepareOpts::default(),
            &script,
            vec![
                (
                    "edit_file",
                    json!({ "path": "a.txt", "old_string": "old", "new_string": "mine" }),
                ),
                (
                    "write_file",
                    json!({ "path": "new.txt", "content": "mine" }),
                ),
                ("write_file", json!({ "path": "b.txt", "content": "mine" })),
            ],
        )
        .await;

        let read = |f: &str| std::fs::read_to_string(ws.path().join(f));
        assert_eq!(read("a.txt").unwrap(), "old, theirs");
        assert_eq!(read("new.txt").unwrap(), "theirs");
        assert!(read("b.txt").is_err(), "a deleted file was written back");
        assert_eq!(ran.results.len(), 3);
        for r in &ran.results {
            assert!(
                r.contains("nothing was written. Read the file again"),
                "{r}"
            );
        }
        assert!(ran.changes.is_empty());
    }

    #[tokio::test]
    async fn denied_write_reports_no_change() {
        let ws = workspace();
        let ran = run_calls(
            &config(&ws),
            PrepareOpts::default(),
            &Script::new(vec![Decision::Denied("no".into())]),
            vec![
                ("write_file", json!({ "path": "a.txt", "content": "x" })),
                // Allowed, but fails: there is nothing to edit.
                (
                    "edit_file",
                    json!({ "path": "a.txt", "old_string": "x", "new_string": "y" }),
                ),
            ],
        )
        .await;
        assert_eq!(ran.results[0], "no");
        assert!(ran.changes.is_empty(), "{:?}", ran.changes);
    }

    #[tokio::test]
    async fn successful_writes_report_before_and_after() {
        let ws = workspace();
        let big = "x".repeat(crate::diff::MAX_DIFF_BYTES + 1);
        std::fs::write(ws.path().join("big.txt"), &big).unwrap();
        let cfg = Config {
            mode: crate::config::Mode::Auto,
            ..config(&ws)
        };
        let ran = run_calls(
            &cfg,
            PrepareOpts::default(),
            &Script::new(vec![]),
            vec![
                (
                    "write_file",
                    json!({ "path": "./d/a.txt", "content": "one" }),
                ),
                (
                    "edit_file",
                    json!({ "path": "d/a.txt", "old_string": "one", "new_string": "two" }),
                ),
                (
                    "write_file",
                    json!({ "path": "big.txt", "content": "small" }),
                ),
            ],
        )
        .await;
        assert_eq!(
            ran.changes,
            vec![
                changed("d/a.txt", None, "one"),
                changed("d/a.txt", Some("one"), "two"),
                Event::FileChanged {
                    path: "big.txt".into(),
                    before: None,
                    after: Vec::new(),
                    omitted: true,
                },
            ]
        );
    }

    /// Answers every question with `answer` and records it.
    fn answering(answer: Option<&'static str>) -> (PrepareOpts, Arc<Mutex<Vec<Question>>>) {
        let asked: Arc<Mutex<Vec<Question>>> = Arc::default();
        let log = Arc::clone(&asked);
        let ask: AskCb = Arc::new(move |q| {
            log.lock().unwrap().push(q);
            Box::pin(async move { answer.map(str::to_string) })
        });
        let opts = PrepareOpts {
            ask: Some(ask),
            ..PrepareOpts::default()
        };
        (opts, asked)
    }

    fn question() -> (&'static str, Value) {
        (
            "ask_user",
            json!({ "question": "Which one?", "options": ["a", "b"] }),
        )
    }

    fn write(path: &str) -> (&'static str, Value) {
        ("write_file", json!({ "path": path, "content": "x" }))
    }

    fn plan_config(ws: &TempDir) -> Config {
        Config {
            mode: crate::config::Mode::Plan,
            ..config(ws)
        }
    }

    #[tokio::test]
    async fn ask_user_returns_the_answer() {
        let ws = workspace();
        let (opts, asked) = answering(Some("b, but smaller"));
        let script = Script::new(vec![]);
        let ran = run_calls(&config(&ws), opts, &script, vec![question()]).await;
        assert_eq!(ran.results, ["b, but smaller"]);
        assert_eq!(
            *asked.lock().unwrap(),
            [Question::Choice {
                question: "Which one?".into(),
                options: vec!["a".into(), "b".into()],
            }]
        );
        assert!(script.asked.lock().unwrap().is_empty(), "asked to approve");
    }

    #[tokio::test]
    async fn dismissed_question_continues() {
        let ws = workspace();
        let (opts, _) = answering(None);
        let ran = run_calls(
            &config(&ws),
            opts,
            &Script::new(vec![]),
            vec![question(), ("read_file", json!({ "path": "gone" }))],
        )
        .await;
        assert_eq!(ran.results.len(), 2, "the turn went on");
        assert_eq!(
            ran.results[0],
            "User dismissed the question without answering."
        );
    }

    #[tokio::test]
    async fn headless_offers_no_question_tools() {
        let ws = workspace();
        let (opts, asked) = answering(Some("a"));
        for opts in [
            PrepareOpts::default(),
            PrepareOpts {
                headless: true,
                ..opts
            },
        ] {
            let mock = calls_mock(vec![question()]);
            let prepared = prepare(&plan_config(&ws), "go", opts)
                .await
                .expect("prepare");
            let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
            run_turn(
                &client,
                &prepared,
                "go",
                Effort::Medium,
                &Script::new(vec![]).cb(),
                &mut |_| {},
            )
            .await
            .expect("turn");
            let reqs = mock.requests.lock().unwrap();
            for name in ["todo_write", "ask_user", "exit_plan_mode"] {
                assert!(!reqs[0].body.contains(name), "{name} offered");
            }
            assert!(reqs[1].body.contains("Unknown tool: ask_user"));
        }
        assert!(asked.lock().unwrap().is_empty());

        let (opts, _) = answering(Some("a"));
        let mock = calls_mock(vec![]);
        let prepared = prepare(&plan_config(&ws), "go", opts)
            .await
            .expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        run_turn(
            &client,
            &prepared,
            "go",
            Effort::Medium,
            &Script::new(vec![]).cb(),
            &mut |_| {},
        )
        .await
        .expect("turn");
        let body: Value = serde_json::from_str(&mock.requests.lock().unwrap()[0].body).unwrap();
        let names: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        for name in ["todo_write", "ask_user", "exit_plan_mode"] {
            assert!(names.contains(&name), "{name} missing from {names:?}");
        }
        assert!(prepared.system.contains("call exit_plan_mode"));
    }

    #[tokio::test]
    async fn approved_plan_allows_writes_in_the_same_turn() {
        let ws = workspace();
        let (opts, asked) = answering(Some(crate::tools::PLAN_APPROVED));
        let cfg = Config {
            deny_rules: Some(vec!["Write(secret.txt)".into()]),
            ..plan_config(&ws)
        };
        let script = Script::new(vec![]);
        let ran = run_calls(
            &cfg,
            opts,
            &script,
            vec![
                write("early.txt"),
                ("exit_plan_mode", json!({ "plan": "# Do it" })),
                write("done.txt"),
                write("secret.txt"),
                write(".git/config"),
            ],
        )
        .await;
        assert_eq!(ran.results[0], "Plan mode is read-only");
        assert_eq!(ran.results[1], crate::tools::PLAN_APPROVED);
        assert_eq!(
            *asked.lock().unwrap(),
            [Question::Plan {
                markdown: "# Do it".into()
            }]
        );
        assert!(ws.path().join("done.txt").exists());
        assert!(!ws.path().join("early.txt").exists());
        // Deny rules still win, and protected writes still ask.
        assert!(ran.results[3].starts_with("Denied by permission rule"));
        assert!(!ws.path().join("secret.txt").exists());
        assert_eq!(*script.asked.lock().unwrap(), ["call_4"]);
        assert!(!ws.path().join(".git").exists());
    }

    #[tokio::test]
    async fn rejected_plan_stays_read_only() {
        for answer in [Some(crate::tools::PLAN_REJECTED), None] {
            let ws = workspace();
            let (opts, _) = answering(answer);
            let ran = run_calls(
                &plan_config(&ws),
                opts,
                &Script::new(vec![]),
                vec![("exit_plan_mode", json!({ "plan": "p" })), write("a.txt")],
            )
            .await;
            assert_eq!(
                ran.results,
                [crate::tools::PLAN_REJECTED, "Plan mode is read-only"]
            );
            assert!(!ws.path().join("a.txt").exists());
        }
    }

    /// A turn of up to 200 calls by `call(n)`, n from 1: the steps it took and
    /// what it said.
    async fn run_rounds(call: impl Fn(usize) -> Option<(&'static str, Value)>) -> TurnResult {
        let ws = workspace();
        let (opts, _) = answering(None);
        let mock = calls_mock((1..200).map_while(call).collect());
        let prepared = prepare(&config(&ws), "go", opts).await.expect("prepare");
        let client = ChatClient::new(mock.base_url.clone(), vec![], true, "x");
        let cb = Script::new(vec![]).cb();
        let mut said = String::new();
        let mut on_text = |t: &str| said.push_str(t);
        let turn = run_turn(&client, &prepared, "go", Effort::Medium, &cb, &mut on_text)
            .await
            .expect("turn");
        assert_eq!(said, turn.text, "what is shown is what is saved");
        assert_eq!(mock.requests.lock().unwrap().len(), turn.steps);
        turn
    }

    /// Nine tasks, the first `done` completed.
    fn nine(done: usize) -> (&'static str, Value) {
        let todos: Vec<Value> = (0..9)
            .map(|i| {
                let status = if i < done { "completed" } else { "pending" };
                json!({ "content": format!("t{i}"), "status": status })
            })
            .collect();
        ("todo_write", json!({ "todos": todos }))
    }

    /// check-context.ts 7: past 20 steps only while tasks get completed, 100
    /// steps at most, and a turn a limit ended says so.
    #[tokio::test]
    async fn rounds_go_on_only_with_progress() {
        let look = || ("list_files", json!({}));
        let working = |n: usize| {
            if n % 20 == 10 {
                nine(n.div_ceil(20))
            } else {
                look()
            }
        };
        let finished = run_rounds(move |n| (n <= 45).then(|| working(n))).await;
        assert_eq!((finished.steps, finished.text.as_str()), (46, "done"));
        let endless = run_rounds(move |n| Some(working(n))).await;
        assert_eq!(endless.steps, MAX_STEPS * MAX_ROUNDS);
        assert!(endless.text.contains("Stopped after 100 steps"));
        // Writing the same list again is not progress.
        let stuck = run_rounds(move |n| Some(if n % 20 == 10 { nine(1) } else { look() })).await;
        assert_eq!(stuck.steps, 2 * MAX_STEPS);
        let idle = run_rounds(move |n| Some(if n == 1 { nine(0) } else { look() })).await;
        assert_eq!(idle.steps, MAX_STEPS);
        let all_done = run_rounds(move |n| Some(if n == 1 { nine(9) } else { look() })).await;
        assert_eq!(all_done.steps, MAX_STEPS);

        // Tasks completed in an earlier turn don't count for this one.
        let list = |n: usize| tools::todo_list(&nine(n).1);
        let mut rounds = Rounds::new(list(2));
        rounds.saw(list(2).unwrap());
        assert!(!rounds.go_on());
        rounds.saw(list(3).unwrap());
        assert!(rounds.go_on() && !rounds.go_on());
    }

    /// check-context.ts 9: a small window gets short files and bare skill names,
    /// and the chat is told once.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn fixed_prompt_fits_the_window() {
        let _g = env_lock();
        std::env::set_var("OPENCLAUDE_APP", repo_app());
        let ws = workspace();
        std::fs::write(ws.path().join("CLAUDE.md"), "R".repeat(15_000)).unwrap();
        let get = |window: u64| {
            let cfg = Config {
                context_window: Some(window),
                ..config(&ws)
            };
            let opts = PrepareOpts {
                chat_id: Some("cap-test".into()),
                ..PrepareOpts::default()
            };
            async move { prepare(&cfg, "hi", opts).await.expect("prepare") }
        };
        let wide = get(400_000).await;
        assert!(wide.system.contains(&"R".repeat(15_000)));
        assert!(wide.notice.is_none());
        let tiny = get(4_000).await;
        assert_eq!(tiny.window, 4_000);
        assert!(!tiny.system.contains(&"R".repeat(1_001)));
        assert!(tiny.system.contains("read_file CLAUDE.md has the rest"));
        assert!(tiny.system.contains("# Instruction boundary"));
        assert!(tiny.system.contains("# Default skill: working-rules"));
        assert!(tiny.system.lines().any(|l| l == "- pdf"), "names only");
        assert!(tiny.notice.expect("told").contains("4000 tokens"));
        assert!(get(4_000).await.notice.is_none(), "told once");
    }

    #[tokio::test]
    async fn todo_counts() {
        let ws = workspace();
        let (opts, _) = answering(None);
        let item = |content: &str, status: &str| json!({ "content": content, "status": status });
        let ran = run_calls(
            &plan_config(&ws),
            opts,
            &Script::new(vec![]),
            vec![
                (
                    "todo_write",
                    json!({ "todos": [
                        item("a", "completed"),
                        item("b", "in_progress"),
                        item("c", "pending"),
                    ] }),
                ),
                ("todo_write", json!({ "todos": "all of them" })),
            ],
        )
        .await;
        assert_eq!(ran.results[0], "Task list updated (1/3 done).");
        assert!(ran.results[1].contains("todos"), "{}", ran.results[1]);
    }
}
