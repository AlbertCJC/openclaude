//! Headless CLI for the engine core: `oc chat` drives one turn against a real
//! provider (approvals = y/N on stdin), `config-show`/`--version` for triage.

use oc_core::agent::{self, ApprovalCb, Prepared};
use oc_core::config::{self, Config};
use oc_core::policy::Decision;
use oc_core::provider::{ChatClient, ToolCall};
use std::io::Write;
use std::sync::Arc;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let _ = oc_core::config::migrate_legacy_if_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") | Some("-V") => println!("oc-cli {}", env!("CARGO_PKG_VERSION")),
        Some("config-show") => config_show(),
        Some("commands") => commands(),
        Some("chat") => chat(&args[1..]).await,
        _ => {
            eprintln!(
                "usage: oc-cli --version | oc-cli config-show | oc-cli commands | oc-cli chat \"prompt\" [--workspace DIR] [--model provider/id]"
            );
            std::process::exit(2);
        }
    }
}

/// `oc-cli commands`: every slash command a chat would offer — built-ins,
/// `.claude/commands/*.md` custom files, and user-invocable skills (the
/// skills-as-commands listing; the GUI slash menu is P4).
fn commands() {
    let cfg = config::load().unwrap_or_else(|e| {
        eprintln!("config: {e}");
        std::process::exit(1);
    });
    for c in oc_core::commands::slash_commands(&cfg) {
        let hint = c
            .args
            .as_deref()
            .map(|a| format!(" {a}"))
            .unwrap_or_default();
        let via = if c.skill {
            "skill".to_string()
        } else {
            c.source.unwrap_or_default()
        };
        println!(
            "/{name}{hint}\t{desc}\t({via})",
            name = c.name,
            desc = c.desc
        );
    }
}

fn config_show() {
    match config::load() {
        Ok(c) => {
            // Never prints key material - only which providers have keys.
            println!("model: {}", c.model);
            println!("workspace: {}", c.workspace);
            let providers: Vec<&str> = c.keys.keys().map(String::as_str).collect();
            if providers.is_empty() {
                println!("keys: none");
            } else {
                println!("keys: {}", providers.join(", "));
            }
        }
        Err(e) => {
            eprintln!("config: {e}");
            std::process::exit(1);
        }
    }
}

/// Interactive approval: print the call, read y/N (default deny).
fn interactive_approval() -> ApprovalCb {
    Arc::new(|call: ToolCall| {
        Box::pin(async move {
            print!("Approve {} {}? [y/N] ", call.name, call.arguments);
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            let answered = std::io::stdin().read_line(&mut line).is_ok();
            let yes = answered && matches!(line.trim().to_lowercase().as_str(), "y" | "yes");
            if yes {
                Decision::Run
            } else {
                Decision::Denied("User denied the tool call".to_string())
            }
        })
    })
}

async fn chat(args: &[String]) {
    let mut positional: Vec<&str> = Vec::new();
    let mut workspace: Option<String> = None;
    let mut model: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--workspace" => {
                i += 1;
                workspace = args.get(i).cloned();
                if workspace.is_none() {
                    usage_and_exit();
                }
            }
            "--model" => {
                i += 1;
                model = args.get(i).cloned();
                if model.is_none() {
                    usage_and_exit();
                }
            }
            other => positional.push(other),
        }
        i += 1;
    }
    let prompt = positional.join(" ");
    if prompt.is_empty() {
        usage_and_exit();
    }

    let mut cfg: Config = match config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config: {e}");
            std::process::exit(1);
        }
    };
    if let Some(w) = workspace {
        cfg.workspace = w;
    }
    if let Some(m) = model {
        cfg.model = m;
    }

    let (provider, model_id, keys) = match config::resolve_model(&cfg, &cfg.model) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if keys.is_empty() && provider.local != Some(true) {
        // Skip cleanly, like makeModel's user-facing error but without failing
        // the process: there is nothing to run against yet.
        println!(
            "Add a key for {} ({}) in Providers.",
            provider.name, provider.key_name
        );
        return;
    }

    let prepared: Prepared = match agent::prepare(
        &cfg,
        &prompt,
        agent::PrepareOpts {
            headless: false,
            chat_id: None,
            skill: None,
            ask: None,
        },
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if let Some(reason) = &prepared.blocked {
        println!("Blocked by UserPromptSubmit hook: {reason}");
        return;
    }
    let client = ChatClient::new(
        provider.base_url,
        keys,
        provider.local.unwrap_or(false),
        model_id,
    );
    let approval = interactive_approval();
    let mut out = std::io::stdout();
    let result = agent::run_turn(
        &client,
        &prepared,
        &prompt,
        cfg.effort,
        &approval,
        &mut |t: &str| {
            print!("{t}");
            let _ = out.flush();
        },
    )
    .await;

    match result {
        Ok(_) => println!(),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

fn usage_and_exit() -> ! {
    eprintln!("usage: oc-cli chat \"prompt\" [--workspace DIR] [--model provider/id]");
    std::process::exit(2);
}
