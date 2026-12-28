# CLAUDE.md

Agent-facing doc for working on OpenClaude itself. `buildSystem` (`lib/systemPrompt.ts`) also injects this file into the assistant's system prompt whenever this repo is opened as a workspace, so keep every claim here true to the code.

OpenClaude is a Claude-style assistant that works with any OpenAI-compatible model: it reads/edits files in a chosen workspace, runs commands, searches the web and builds HTML artifacts, asking before it changes anything.

## Stack

Two engines after the Rust desktop project (see `docs/rust-desktop-plan.md`); they share data on
disk (`~/.openclaude`), not code.

- **Web / npx (unchanged):** Next.js 15.5 (App Router) + React 19 + TypeScript on `127.0.0.1` (`npm run dev`, turbopack); agent core in `lib/` runs inside the Next server; `bin/openclaude.js` → npm package `@albertcjc/openclaude` (Node >= 22.13); `desktop/auth.js` gates the npx server's token
- **Desktop (Rust):** `rust/` workspace — `oc-core` engine (config/provider/tools/agent/policy/hooks/skills/mcp/memory/history/context, the `lib/` port with its assertions in `cargo test`), `oc-cli` headless binary, `oc-gui` egui app (tray, single-instance, autostart, rfd native confirm/dialogs, NSIS installer via `rust/installer/`); runs in-process, no sidecar, no webview
- No TS test framework: `npm test` runs plain assert-based check scripts in `scripts/` via `tsx`; the Rust side is `cargo test --workspace`
- `middleware.ts` blocks non-local hosts and mismatched origins on `/api/*` (CSRF / DNS-rebind)

## Layout

- `app/` — one chat page (`page.tsx`, plus `Menu`/`Settings`/`Providers`/`ContextMeter`) and route handlers under `app/api/`: `chat`, `chats`, `compact`, `config`, `memory`, `models`, `pick-folder`, `plugins`, `skills`, `status`, `upload`
- `lib/` — agent core: `agent.ts` (agent loop, `approvalPolicy`), `approvals.ts` (web: approval signing secret and used approvals), `tools.ts` (tool definitions, path jail, workspace storage), `config.ts` (zod config, `PROTECTED`, `isAdmin`, `mask`), `systemPrompt.ts`, `context.ts`, `skills.ts`, `plugins.ts`, `hooks.ts`, `mcp.ts`, `memory.ts`, `schedule.ts`, `jobs.ts`, `history.ts`, `commands.ts`
- `scripts/` - the test suite (`npm test`): `check-keys`, `check-jail`, `check-config`, `check-chat`, `check-context`, `check-memory`, `check-models`, `check-schedule`, `selfcheck`, `check-plugins`
- `rust/` - the Rust workspace: `crates/oc-core` (engine + the ported `check-*` assertions), `crates/oc-cli`, `crates/oc-gui` (egui app: `theme.rs` colours, fonts and shared widgets; `session.rs` everything that belongs to one chat; `views.rs`, `sidebar.rs`, `composer.rs`, `review.rs`, `changes_panel.rs`, `diff_view.rs`, `onboarding.rs` screens; `transcript.rs` which messages to draw; `shortcuts.rs`; `forms.rs`/`settings.rs` settings layer), `installer/` (NSIS). `src-tauri/` was deleted in P5.
- `skills/` - bundled skills; `docs/` - plans and design notes; user settings/keys/chats live in the data dir (`OPENCLAUDE_DATA`, default `data/`), not in the repo

## Commands

| Command | What it does |
|---|---|
| `npm run dev` | Next dev server on 127.0.0.1 (turbopack) |
| `npm run build` / `npm start` | Production build / serve |
| `npm run lint` | `eslint .` |
| `npm run typecheck` | `tsc --noEmit` |
| `npm test` | Chain of `tsx scripts/check-*` + `selfcheck` |
| `npm run desktop` | `cargo run --manifest-path rust/Cargo.toml -p oc-gui` |
| `npm run dist` | Release exe + NSIS installer (`rust/installer/build.ps1`); `smoke.ps1` tests the result in CI |

CI (`.github/workflows/ci.yml`) runs typecheck, lint, test and build on `windows-latest` with Node 22 — the jail checks assert Windows path rules. `.github/workflows/rust.yml` runs the Rust gates (`cargo fmt --check`, `clippy --workspace --all-targets -- -D warnings`, `test --workspace`, `build --workspace`, then a trial install of the Setup) when `rust/**`, `skills/**` or `package.json` changes. `release.yml` repeats all of them before it publishes `OpenClaude-Setup.exe`, the release's only file.

## Invariants

- **Workspace jail.** Every file-tool path goes through `jail(p)` (`lib/tools.ts`): it must resolve inside the current workspace (realpath of nearest existing ancestor, so symlinks/junctions/8.3 names are caught) and never inside the app data dir, where `config.json` holds API keys. `unsafeWorkspace` additionally rejects a home dir or drive root as workspace. Tools must not reach the filesystem with raw `fs` calls that skip `jail`. The Rust engine has the same jail in `rust/crates/oc-core/src/jail.rs` (port of `check-jail`); path rules are asserted on both sides.
- **Protected writes always ask.** `touchesProtected` (writes under `.claude`, `.git`, `.husky`, `.vscode`, or bash touching those folders or the data dir) returns `user-approval` in every mode except Bypass - including Auto - and is checked in `approvalPolicy` **before** a skill's `allowed-tools` grant (`lib/agent.ts`). Never reorder those checks; the README table below is the spec. `oc-core::policy` mirrors the order.
- **Auto's safety check never fails open.** `approvalPolicy` returns `review` for bash and unnamed hosts in Auto; `lib/judge.ts` / `oc-core::judge` run them only on an exact ALLOW, and no clear answer asks the user. The reviewer sees only the user's messages and the call, never tool output. Its prompt is identical in both files (`scripts/check-judge.ts`). Headless runs never use it.
- **Bypass is turned on by a person.** Desktop: `shell::confirm_bypass`. Web: `mayBypass` in `lib/config.ts` (403 otherwise), and `loadConfig` reads it as Auto on a server not started for it. Deny/ask rules and commands naming the data dir still apply.
- **Approval table is the spec.** The "Approval policy" table in `README.md` defines what runs per tool and permission mode; `approvalPolicy` in `lib/agent.ts` implements it, asserted by `scripts/selfcheck.ts` and `scripts/check-plugins.ts`. The Rust engine implements the same table in `rust/crates/oc-core/src/policy.rs` (`readme_approval_table_rows`). Change the table, both implementations, and their tests together.
- **Admin token flow (web API).** `PROTECTED` fields (`hooks`, `allowBash`, `denyRules`, `askRules`, `trustedWorkspaces`, `mcpServers`, `custom`) can only change through `PUT /api/config` with an `x-oc-admin` header that timing-safe-matches `OC_ADMIN` (`isAdmin`, `lib/config.ts`). `bin/openclaude.js` moves `OC_ADMIN` off `process.env` onto `globalThis.__ocAdmin` before the agent starts, so the bash tool and hook child processes can't read it. Don't read the admin token from env in agent-facing code, and don't move a field out of `PROTECTED` without the same confirm (`app/page.tsx` mirrors the list). The Rust GUI never calls this route: it classifies the same 7 fields in-process (`forms::PROTECTED` / `protected_changed`) and asks through a native rfd dialog before writing `config.json` — keep both lists identical.
- **Dual-engine drift rule.** Every new TS feature in `lib/`/`app/` must land with a Rust counterpart issue in `oc-core`/`oc-gui`, or be labeled web-only in the ledger in `docs/rust-desktop-plan.md`. A behavior change to a ported assertion changes both `scripts/check-*` and the matching `cargo test` in the same PR.
- **Secrets never leave in plain text.** `GET /api/config` masks keys and MCP `env`/`headers` via `mask()`; `scripts/check-config.ts` asserts no plaintext in the response. `saveConfig` writes `config.json` with mode `0600`; API keys are `enc:` (OC_KEY/DPAPI) in the desktop app and `enc2:` (machine-bound scrypt key, see `lib/config.ts`) everywhere else — never plaintext at rest. `bin/openclaude.js` deletes `OC_TOKEN`/`OC_KEY` from the env the agent inherits. Never log or return raw keys.
- **Per-request workspace.** Chat and scheduled runs execute inside `runWithWorkspace` (`AsyncLocalStorage` in `lib/tools.ts`), so parallel chats in different folders don't clobber each other. Tool implementations must resolve paths through `ws()` (the store), not the process-global `WORKSPACE`; `setWorkspace` is only the fallback for tests and the single-user CLI. The Rust engine does the same with `jail::with_workspace` (a tokio task-local): `prepare` and `run_turn` scope themselves, tools read `jail::workspace()`, and anything handed to `spawn_blocking`, `tokio::spawn` or a thread must be given the folder explicitly because it does not inherit the scope (`jail::blocking` passes it on).
- **Never overwrite what can't be read.** `config::load`/`loadConfig` return an error for a damaged `config.json` without a backup; don't turn that into defaults and save. Change settings with `config::update` (Rust), which applies the change to the file as it is now. The desktop engine saves a chat from `LiveTurn` on every exit, including failure and Stop, as history + prompt + partial reply.
- **Window sizes.** A chat is sized by `chat_window` (`oc-core::context`) / `chatWindow` (`lib/context.ts`): Settings override, global default, the provider's report saved in `model-windows.json`, built-in table, 32k, and never more than the chat's own `windowCaps`. An overflow writes `windowCaps` in that chat; it never touches the user's settings.
- **Several chats at once (desktop).** `engine.rs` runs up to `MAX_RUNNING` chats, one turn each; events carry their chat id and turn, and anything from an older turn is dropped. State of one chat goes in `Session`, not `App`. Blocking work goes through `jail::blocking`, which keeps the chat's folder and doesn't stall the others.
- **An approval is for the file as shown.** `agent.rs` refuses a write when the file changed on disk while its approval was open.
- **The fixed prompt fits the window.** `prepareAgent` / `prepare` step down `PROMPT_SIZES` until the system prompt is about a quarter of the chat's window; compaction can't shrink it, so `fitContext` compacts on the room that is left. Anything new that is always in the prompt goes inside that loop.
- **Turns run in bounded rounds.** `roundsDone` (`lib/context.ts`) / `Rounds` (`oc-core::agent`): 20 steps a round, another only while tasks are open and the last round completed one, 5 rounds at most. The page must not resubmit a finished step unless the user answered something in it (`lastStepAsksUser`), or the limit is gone.
- **Shortened text stays reachable.** Whatever cuts a tool text the model sees goes through `stash` (`context.ts` / `context.rs`), which leaves an id for the `read_output` tool.
- **Tools never run twice.** Once a turn has run a tool it is not restarted; a mid-turn context overflow retries only the failed step with clipped tool output.

## Source of truth

- `README.md` → "Approval policy" table = spec for `lib/agent.ts:approvalPolicy` **and** `oc-core::policy`
- `docs/rust-desktop-plan.md` = phase status, the test-port mapping, and the web-only/cut ledger (the parity contract between the two engines)
- `docs/plan-priority-issues.md` = status and evidence for the security/correctness work (#12, #13, #28, #29, #35, #69–#74)
- `npm test` = the web gate and `cargo test --workspace` = the Rust gate; when behavior changes, the matching assertion changes with it
