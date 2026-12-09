# CLAUDE.md

Agent-facing doc for working on OpenClaude itself. `buildSystem` (`lib/systemPrompt.ts`) also injects this file into the assistant's system prompt whenever this repo is opened as a workspace, so keep every claim here true to the code.

OpenClaude is a Claude-style assistant that works with any OpenAI-compatible model: it reads/edits files in a chosen workspace, runs commands, searches the web and builds HTML artifacts, asking before it changes anything.

## Stack

- Next.js 15.5 (App Router) + React 19 + TypeScript, served on `127.0.0.1` (`npm run dev`, turbopack)
- Agent core in `lib/` (TypeScript, runs inside the Next server)
- Native Rust desktop in `rust/` (`oc-gui` egui app with tray, single-instance and autostart; `oc-core` engine runs in-process, no sidecar); `desktop/auth.js` gates the packaged server
- CLI entry `bin/openclaude.js` → npm package `@albertcjc/openclaude` (Node >= 22.13)
- No test framework: `npm test` runs plain assert-based check scripts in `scripts/` via `tsx`
- `middleware.ts` blocks non-local hosts and mismatched origins on `/api/*` (CSRF / DNS-rebind)

## Layout

- `app/` — one chat page (`page.tsx`, plus `Menu`/`Settings`/`Providers`/`ContextMeter`) and route handlers under `app/api/`: `chat`, `chats`, `compact`, `config`, `memory`, `models`, `pick-folder`, `plugins`, `skills`, `status`, `upload`
- `lib/` — agent core: `agent.ts` (agent loop, `approvalPolicy`), `tools.ts` (tool definitions, path jail, workspace storage), `config.ts` (zod config, `PROTECTED`, `isAdmin`, `mask`), `systemPrompt.ts`, `context.ts`, `skills.ts`, `plugins.ts`, `hooks.ts`, `mcp.ts`, `memory.ts`, `schedule.ts`, `jobs.ts`, `history.ts`, `commands.ts`
- `scripts/` — the test suite (`npm test`): `check-keys`, `check-jail`, `check-config`, `check-chat`, `check-context`, `check-memory`, `check-models`, `selfcheck`, `check-plugins`
- `skills/` — bundled skills; `docs/` — plans and design notes; user settings/keys/chats live in the data dir (`OPENCLAUDE_DATA`, default `data/`), not in the repo

## Commands

| Command | What it does |
|---|---|
| `npm run dev` | Next dev server on 127.0.0.1 (turbopack) |
| `npm run build` / `npm start` | Production build / serve |
| `npm run lint` | `eslint .` |
| `npm run typecheck` | `tsc --noEmit` |
| `npm test` | Chain of `tsx scripts/check-*` + `selfcheck` |
| `npm run desktop` | `cargo run --manifest-path rust/Cargo.toml -p oc-gui` |
| `npm run dist` | Release exe + NSIS installer (`rust/installer/build.ps1`) |

CI (`.github/workflows/ci.yml`) runs typecheck, lint, test and build on `windows-latest` with Node 22 — the jail checks assert Windows path rules.

## Invariants

- **Workspace jail.** Every file-tool path goes through `jail(p)` (`lib/tools.ts`): it must resolve inside the current workspace (realpath of nearest existing ancestor, so symlinks/junctions/8.3 names are caught) and never inside the app data dir, where `config.json` holds API keys. `unsafeWorkspace` additionally rejects a home dir or drive root as workspace. Tools must not reach the filesystem with raw `fs` calls that skip `jail`.
- **Protected writes always ask.** `touchesProtected` (writes under `.claude`, `.git`, `.husky`, `.vscode`, or bash touching those folders or the data dir) returns `user-approval` in every mode — including Auto — and is checked in `approvalPolicy` **before** a skill's `allowed-tools` grant (`lib/agent.ts`). Never reorder those checks; the README table below is the spec.
- **Approval table is the spec.** The "Approval policy" table in `README.md` defines what runs per tool and permission mode; `approvalPolicy` in `lib/agent.ts` implements it, asserted by `scripts/selfcheck.ts` and `scripts/check-plugins.ts`. Change both together.
- **Admin token flow.** `PROTECTED` fields (`hooks`, `allowBash`, `denyRules`, `askRules`, `trustedWorkspaces`, `mcpServers`, `custom`) can only change through `PUT /api/config` with an `x-oc-admin` header that timing-safe-matches `OC_ADMIN` (`isAdmin`, `lib/config.ts`). `bin/openclaude.js` moves `OC_ADMIN` off `process.env` onto `globalThis.__ocAdmin` before the agent starts, so the bash tool and hook child processes can't read it. Don't read the admin token from env in agent-facing code, and don't move a field out of `PROTECTED` without the same desktop confirm (`app/page.tsx` mirrors the list).
- **Secrets never leave in plain text.** `GET /api/config` masks keys and MCP `env`/`headers` via `mask()`; `scripts/check-config.ts` asserts no plaintext in the response. `saveConfig` writes `config.json` with mode `0600`; API keys are `enc:` (OC_KEY/DPAPI) in the desktop app and `enc2:` (machine-bound scrypt key, see `lib/config.ts`) everywhere else — never plaintext at rest. `bin/openclaude.js` deletes `OC_TOKEN`/`OC_KEY` from the env the agent inherits. Never log or return raw keys.
- **Per-request workspace.** Chat and scheduled runs execute inside `runWithWorkspace` (`AsyncLocalStorage` in `lib/tools.ts`), so parallel chats in different folders don't clobber each other. Tool implementations must resolve paths through `ws()` (the store), not the process-global `WORKSPACE`; `setWorkspace` is only the fallback for tests and the single-user CLI.

## Source of truth

- `README.md` → "Approval policy" table = spec for `lib/agent.ts:approvalPolicy`
- `docs/plan-priority-issues.md` = status and evidence for the security/correctness work (#12, #13, #28, #29, #35, #69–#74)
- `npm test` = the gate; when behavior changes, the matching `scripts/check-*` assertion changes with it
