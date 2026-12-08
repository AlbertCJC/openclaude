# Plan: fully Rust desktop (native GUI + native engine)

Decision (2026-12-09): the **desktop app** becomes 100% Rust — native GUI (egui) and a Rust agent
engine. The **web / npx path keeps the Node/TS stack** untouched (`bin/openclaude.js`, `app/`, `lib/`).
Two engines exist after this project; they share data on disk, not code.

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
