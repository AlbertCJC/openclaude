# Plan: fully Rust desktop (native GUI + native engine)

Decision (2026-12-09): the **desktop app** becomes 100% Rust — native GUI (egui) and a Rust agent
engine. The **web / npx path keeps the Node/TS stack** untouched (`bin/openclaude.js`, `app/`, `lib/`).
Two engines exist after this project; they share data on disk, not code.

## Status (all phases merged)

| Phase | PR | Status |
|---|---|---|
| Plan | #106 | merged |
| P0 — Foundation (config crypto, jail, approval policy) | #107 | merged |
| P1 — Headless agent (provider, agent loop, tools) | #108 | merged |
| P3 — MCP + memory | #109 | merged |
| P2 — Session machinery (hooks, skills, history, context, schedules, jobs) | #110 | merged |
| P3b — Integrations (plugin layers, subagents, memory seam) | #112 | merged |
| P4a — GUI chat loop | #113 | merged |
| P4b — Settings + panels | #114 | merged |
| P5 — Shell + packaging (tray/NSIS; `src-tauri/` deleted) | #115 | merged |
| P6 — Parity sweep + closeout (this PR) | — | merged |

## Non-goals

- No change to the web/npx product. `npm run dev`, README, CI stay as they are.
- No React/Tauri hybrid: the new desktop has no webview (Tauri `src-tauri/` is retired in P5).
- No attempt to share implementation code with TS (impossible) — parity is enforced by ported tests.

## Data compatibility (hard requirement)

Both engines read the same `~/.openclaude` (or `OPENCLAUDE_DATA`):

| File | Writer today | Rust must |
|---|---|---|
| `config.json` | lib/config.ts (`enc:` DPAPI, `enc2:` scrypt+AES-GCM, plaintext) | read/write all three forms; same `enc2:` KDF (scrypt N=…, `username@hostname:arch`, salt in `data/.key`) so keys survive switching apps |
| `chats/*.json` | lib/history.ts | same schema (id/title/updated/messages/usage/workspace/summary…) |
| `schedules.json` | lib/schedule.ts | same schema incl. `missed` |
| memory store | lib/memory.ts (node:sqlite) | same file, same schema — port queries verbatim |
| `plugins/`, skills dirs, `.claude/` | lib/plugins.ts, lib/skills.ts | same layout, same trust rules |

A config written by one engine must be safe for the other (serde structs mirror the TS types field
for field; unknown fields tolerated on read, preserved on write).

## Crates (new top-level `rust/` workspace, separate from `src-tauri/`)

```
rust/
  Cargo.toml            # workspace
  crates/oc-core/       # engine: config, provider, tools, agent loop, hooks, skills,
                        # mcp, memory, schedules, history, context, plugins, commands
  crates/oc-cli/        # headless binary: `oc chat "..."`, `oc serve` — engine test harness
                        # and a supported CLI, replaces nothing yet
  crates/oc-gui/        # egui/eframe app (P4+)
```

- HTTP/SSE: `reqwest` (rustls) — already a dep in the repo's Tauri crate, version-align.
- MCP: `rmcp` (official Rust MCP SDK) for stdio + streamable HTTP; the trusted-`readOnlyHint`
  gate (#70) is re-implemented in Rust.
- SQLite: `rusqlite` (bundled) for memory.
- Markdown: `egui_commonmark` (GUI). Cron: port `lib/schedule.ts` parser (30 lines, exact 5-field
  semantics + `missedTimes` parity). Frontmatter: port `parseFrontmatter` (no YAML dep needed).
- Crypto: `aes-gcm` + `scrypt` + `rand` for `enc2:`; `windows` crate DPAPI for `enc:` parity.

## Phases (each = one PR, gates = `cargo test` + `cargo clippy`)

- **P0 — Foundation**: workspace skeleton; `config.json` load/save/compat (all three key forms)
  with crypto tests; path jail + `bashAutoAllowed` + `touchesProtected` ported **with the exact
  assertions from `scripts/check-jail.mjs`**; `approvalPolicy` port with one test per README
  table row.
- **P1 — Headless agent**: OpenAI-compatible provider client (SSE streaming, multi-key fallback,
  effort/reasoning options), the agent loop with tool calls + signed approvals port, fs/grep/
  write/edit/bash/web_fetch/web_search/jobs tools, system prompt. Done when: `oc-cli chat`
  drives a mock provider (port of check-context's local server) through a write-tool
  approval pause/resume — the #20 test in Rust.
- **P2 — Session machinery**: hooks (6 events, async fire-and-forget, trust gate, deny/ask rules),
  skills + substitution, slash commands, history persistence, context compaction (`fitContext`
  prompts verbatim), schedules (cron + missed-runs), background jobs.
- **P3 — Integrations**: MCP via rmcp (incl. trusted readOnly), memory (sqlite + embeddings),
  plugin layers (marketplace install, agents → `task`), subagent `task` tool.
- **P4 — GUI (egui)**: chat view (markdown stream, tool-call/approval cards, artifacts → system
  browser), composer (slash menu, file attach, queue, ↑ history), sidebar/resume, settings tabs
  (providers, model+window, permissions, MCP, plugins, general), context meter, schedule/memory
  panels. Split into P4a (chat loop UI) / P4b (settings + panels) if the diff gets unwieldy.
- **P5 — Shell + packaging**: tray, single-instance, autostart, native confirm/folder dialogs,
  URL/token handshake replaced by direct in-process engine (no sidecar!), NSIS bundle of the
  egui exe (replace `src-tauri/` + its release-workflow steps; `bin/openclaude.js` loses its
  desktop duties but stays for npx).
- **P6 — Parity sweep**: port every remaining assertion from `scripts/check-*.ts` (mapping below),
  add `cargo test` to CI, README desktop section, close-out.

## Test-port mapping (source of truth for "done")

| TS script | Rust home |
|---|---|
| check-jail.mjs | oc-core::jail (+ fetchPublic pinning tests) |
| check-keys.ts | oc-core::config (enc2 roundtrip, migration, rotation/fallback) |
| check-config.ts | oc-core::config (validation, PROTECTED/admin) |
| selfcheck approval rows | oc-core::policy (README table row per assert) |
| check-chat.ts | oc-core::agent (approval pause/resume, signature replay) against mock SSE server |
| check-context.ts | oc-core::context (compaction, window, overflow) |
| check-plugins.ts | oc-core::{hooks, skills, plugins} |
| check-models / check-memory / check-schedule bits | matching modules |

## Risks

- **Two engines drift.** Mitigation: this mapping table, ported assertions, and a rule — every new
  TS feature lands with a Rust counterpart issue or an explicit "web-only" label.
- **GUI size.** egui UI is the largest phase; it ships last, behind P1–P3 which are independently
  useful (`oc-cli`).
- **rmcp API churn.** Pin the version; wrap it behind `oc-core::mcp` so churn stays local.
- **Signing/packaging** still needs the Windows cert (#24) — unchanged problem, new binary.

## Web-only / cut ledger (P6)

Parity as a decision, not a gap: every assertion family in the test-port mapping, and every
feature the Rust engine deliberately does not carry. Status values:
**ported-in-Rust-Px** (assertion lives in `cargo test`), **web-only** (behavior belongs to the
Next/npx path or is structurally impossible in-process), **cut** (not implemented in Rust yet).

| Feature / assertion (TS source) | Status |
|---|---|
| check-jail: jail, `bashAutoAllowed`, `touchesProtected`, fetchPublic pinning (#71) | ported-in-Rust-P0 (`oc-core::jail`) |
| check-keys: enc2 roundtrip, migration, no double-prefix, foreign salt (#72) | ported-in-Rust-P0 (`config::check_keys_port`) |
| check-config: patch validation, PROTECTED classification, `mask` (the GUI edits MCP values as hidden rows, so it has no `unmask`; web keeps its assertion), workspace guard, `catalog`/unknown-field strip | ported-in-Rust-P4b (`oc-gui::forms`; P6 extended `protected_classification` to all 7 fields) |
| check-config: HTTP status codes (400/403), `x-oc-admin` timing-safe match, masked `GET /api/config` response | web-only — Next route handlers; the Rust GUI gates the same `PROTECTED` list in-process (`forms::protected_changed` + native confirm) and writes `config.json` directly |
| selfcheck: approval-policy rows (#9/#28/#29/#75) | ported-in-Rust-P0 (`oc-core::policy`) |
| check-judge: Auto's safety check and Bypass mode | ported (`judge::tests`, `policy::tests::bypass_runs_all_but_rules_and_data_dir`, `agent::tests::auto_lets_the_safety_check_decide`); the `--allow-bypass` gate is web-only, the desktop shows a native confirm |
| check-chat: #20 approval pause/resume, replay-once refusal | ported-in-Rust-P1 (`oc-core::agent`) |
| check-chat: unanswered-answer refusal ("not an approval") | ported-in-Rust-P6 (`agent::tests::unanswered_approval_is_not_an_approval`) |
| check-chat: HMAC-signed approval parts — forged signature / edited-input refusal | web-only (structural divergence) — Rust approvals are in-process callbacks; there is no signed payload to forge and the executed input is the pending call's own (documented in the `agent.rs` header) |
| check-chat: signing secret and used approvals kept across a restart, record bounded by replacing the secret (#122) | web-only — `lib/approvals.ts`; a Rust approval lives and ends inside its turn, so there is nothing to sign, keep or replay after a restart |
| check-context: split/shrink/facts/trim units, compaction, summary reuse on the next turn, force-compact, PreCompact hook flow (#19), overflow halving, `learn_overhead` | ported-in-Rust-P1/P2 (`oc-core::context`) |
| check-context: overflow retry once, then `/compact` user copy instead of the provider's raw error (#48) | ported-in-Rust-P4a (`oc-gui::logic`; P6 added the copy asserts) |
| check-context: `read_output` ids and sections, old tool inputs shortened last, open tasks kept through compaction, bounded rounds | ported (`oc-core::context`, `agent::tests::rounds_go_on_only_with_progress`) |
| check-context: fixed prompt sized to the window, compaction on the room left | ported (`agent::tests::fixed_prompt_fits_the_window`, `context::tests::compaction_counts_the_room_left`) |
| check-context: Stop aborts the server's remaining steps, `lastStepAsksUser` | web-only — the desktop runs the turn in-process and Stop drops it |
| check-context: SSE `start`-chunk-doesn't-leak assert | web-only — streaming protocol detail of the Next chat route |
| check-memory: FTS search, workspace isolation, FTS-syntax safety, supersede, RRF fusion, reconcile (NOOP/UPDATE/ADD/duplicate), recall cap, `forgetMemory` | ported-in-Rust-P3 (`memory_parity_port_of_check_memory`) |
| check-memory: embedding fallback (no embedding model ⇒ keyword-only, embedder off) | ported-in-Rust-P3 (`embedder_is_off_without_an_embedding_model`) |
| check-models: window precedence chain #48 (override > global > reported > table > 32k), and chats sized by the saved report | ported-in-Rust-P6 (`config::window_for_precedence_chain_48`) |
| check-models: HTTP catalog fetch, 5-min TTL cache / `?refresh` / `?provider` | web-only — `GET /api/models`; the Rust GUI fetches on demand (`Cmd::FetchModels`) with the same per-request window resolution |
| check-context: an overflow shrinks the window of that chat only | ported (`context::tests::shrink_is_per_chat`) |
| selfcheck: `read_file` sections (`offset`, `limit`) | ported (`tools::tests::read_file_sections`) |
| Update notice (`oc-core::update`, `checkUpdates`) | desktop-only: npm tells web users about new versions |
| selfcheck: cron matrix + `missedTimes` (#15) | ported-in-Rust-P2 (`oc-core::schedule`) |
| check-schedule: runs in the schedule's own folder, skipped when it is gone | ported (`schedule::tests::scheduled_run_uses_its_folder`) |
| check-config: damaged `config.json` restores the backup, errors without one | ported (`config::tests::damaged_*`) |
| check-config: a restored backup is reported once (`load_noting`, `takeRestoreNotice`); `reset_damaged` re-reads the file first | ported (`config::tests::restored_settings_are_reported`, `reset_rechecks_the_file`); web reports it through `GET /api/config` |
| check-schedule: one claim per schedule and minute, stale claims expire, same claim file names | ported (`schedule::tests::two_runners_claim_once`, `stale_claim_expires`) |
| selfcheck: jobs (start → read-once → filter → kill) | ported-in-Rust-P2 (`oc-core::jobs`) |
| selfcheck: hooks contract (#19: file_path bridge, default block message, exit-2 stop, stdout accumulate, timeout) | ported-in-Rust-P2 (`oc-core::hooks`) |
| selfcheck: skills frontmatter + description folding | ported-in-Rust-P2 (`oc-core::skills`) |
| selfcheck: `webSearch` brave/tavily/ddg parsing, provider order + fallback, result format | ported-in-Rust-P1/P6 (`tools::search_response_parsing`, `search_order_matrix`, `hit_format_matches_ts`) |
| selfcheck: `list_files` glob filter, `hostInPrompt` | ported-in-Rust-P0/P1 (`jail`, `policy`) |
| selfcheck: `desktop/auth.js authorized()` (npx token gate) | web-only — the npx/web server path; the Rust desktop never serves HTTP |
| `notebook_edit` (selfcheck's insert/replace cells) | cut — not ported; `read_file`'s `.ipynb` rendering is ported (`tools::notebook_rendering`) |
| `todo_write`, `ask_user`, `exit_plan_mode` (lib/tools.ts, answered in app/page.tsx) | ported (`agent::tests::{ask_user_returns_the_answer, todo_counts, approved_plan_allows_writes_in_the_same_turn, …}`); offered only when `PrepareOpts::ask` is set, so never headless |
| `create_artifact`, `diagnostics` | cut — no Rust surface yet (listed as known gaps in the `oc-core::tools` header); transcripts that carry artifact HTML still shrink correctly (`context::shrink`) |
| `window.desktop` bridge (`confirmConfig`, `pickFolder`, `enablePlugin`) | web-only — Tauri-injected shim, gone with `src-tauri/` in P5; the Rust app uses rfd dialogs |
| `/api/chats` HTTP persistence | web-only — same files through `oc-core::history` (the persistence asserts are ported) |

## What's left (honest)

- **Live-provider smoke:** all engine tests drive mock SSE servers; one manual turn against a real
  OpenAI-compatible endpoint has not been run in CI.
- **Installer:** CI installs, upgrades and uninstalls the Setup (`rust/installer/smoke.ps1`), but
  launching the installed app and looking at it is a manual step.
- **Look:** shared colours with the web version (`oc-gui::theme`, checked against `app/globals.css` by `palette_matches_web`); the layout is the desktop app's own.
- **macOS/Linux:** untested — CI and the jail checks are Windows-only.
- **Model catalog:** no TTL cache in `oc-gui` (the web route caches 5 min); it refetches on demand.
- **Cut tools** in the ledger above (`notebook_edit` and friends) if the desktop grows a surface
  for them.
