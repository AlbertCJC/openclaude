# Approval Follow-up Implementation Plan

Status: v0.4.1 (released with T8 data-dir unification/migration). Implemented T1-T6, T8, T9, T10, T11, T12, T13. Remaining work tracked in #117 (T7), #120 (T15), #121 (T16), #122 (L9/L17), #123 (L10), #124 (L14). Gates run: `npm test`, `npm run typecheck`, `npm run lint` (warnings only), `npm run build`, `cargo +stable-x86_64-pc-windows-gnu test --workspace`, `cargo +stable-x86_64-pc-windows-gnu clippy --workspace --all-targets -- -D warnings`, `cargo +stable-x86_64-pc-windows-gnu fmt --check`.

Implemented:
- T1: `scripts/check-models.ts` expects `32000`.
- T2: `app/api/chat/route.ts` validates approval signatures before adding ids to `USED_APPROVALS`; forged pending-id test added.
- T3: `app/page.tsx` strips approval responses when saving after `status === "error"`.
- T4: `lib/messages.ts` adds `normalizeMessages`/`stripApprovalResponses`; used by route, chat load, and save; legacy fixture test added.
- T5: `scripts/check-chat.ts` asserts resumed stream keeps message id and stale unresolved history does not block a new approval.
- T6: `rust/.../provider.rs` synthesizes missing tool-call ids; `agent.rs` remaps ids reused across steps while preserving same-response duplicate refusal; tests added.
- T9: web + Rust run local builtin slash commands before the busy queue.
- T10: web `save()` uses an optimistic config queue (`lib/config-queue.ts`) with serialized `PUT /api/config` saves, rollback on failure, and sends awaiting the pending save; busy-state mode switches are allowed in both web and Rust (`setMode`/`set_mode`), persist immediately, show a "applies to the next turn" note when busy, and take effect on the next turn/request (in-flight turns keep their snapshotted config).
- T11: `exit_plan_mode` answers only after `save({mode:'auto'})` succeeds.
- T12: Rust prompt lists only ported tools; Plan mode asks for a final markdown plan instead of `exit_plan_mode`.
- T13: web Auto description states bash and protected paths still ask.
- T8 (v0.4.1): canonical default data dir `%USERPROFILE%\.openclaude` with `OPENCLAUDE_DATA` override in both TS (`lib/config.ts`) and Rust (`oc-core::config`); one-time copy migration from legacy Tauri `%APPDATA%\OpenClaude` when target is absent (never overwrites existing data; config/keys, chats, memory, schedules, plugins, skills); NSIS shortcut sets explicit `%USERPROFILE%` working directory; tests isolated via temp `OPENCLAUDE_DATA`; focused TS + Rust resolution/migration tests added.

Current working-tree fix (before this batch):
- `app/api/chat/route.ts`: drops stale historical approval responses, ignores resolved calls, passes `originalMessages` to `toUIMessageStream`.
- `scripts/check-chat.ts`: regression test for stale history + consecutive approvals.

## Findings

| ID | Severity | Issue | Evidence |
|---|---|---|---|
| F1 | P0 | Full `npm test` gate fails on uncommitted `FALLBACK_WINDOW = 32000`; test still expects `8000`. | `scripts/check-models.ts:39`, `lib/config.ts:163`, `rust/crates/oc-core/src/config.rs:251` |
| F2 | P1 | Approval ID is added to `USED_APPROVALS` before signature validation or tool execution. Forged/edited request or server-restart signature failure burns the ID; later valid Allow gets "already used". | `app/api/chat/route.ts` loop adds ID before `streamText` validates signature; `scripts/check-chat.ts` step 4 burns id `other` on invalid signature |
| F3 | P1 | Existing saved chats still contain duplicated assistant messages and stale `approval-responded` parts from the pre-`originalMessages` bug. UI renders duplicates and model input can hit `AI_MissingToolResultsError`. | `~/.openclaude/chats/feb255a1-...json` messages 1/2 duplicate parts; `main.log` `AI_MissingToolResultsError` |
| F4 | P1 | Page persists chat whenever `busy` is false, including `status === "error"` after a failed approval POST. This saves `approval-responded` parts that never executed and recreates stale history. | `app/page.tsx:185-192` |
| F5 | P1 | Test coverage misses: (a) resumed stream keeps assistant message id, (b) invalid signature does not consume approval id, (c) stale unresolved approval in older message, (d) normalized legacy chat history. | `scripts/check-chat.ts` |
| F6 | P2 | Rust provider parser leaves `ToolCall.id` empty when provider omits `id`, and does not dedupe reused IDs. `agent.rs` keys `used` on `call.id`, so two approvals in one turn can fail with the same error on local/OpenAI-compatible servers. | `rust/crates/oc-core/src/provider.rs:294-308`, `rust/crates/oc-core/src/agent.rs:720,854` |

## Tasks

### T1 - Restore green gate (P0)
1. Update `scripts/check-models.ts` expected fallback to `32000` and comment.
2. Run `npm test`, `npm run typecheck`, `npm run lint`.

Acceptance: all pass.

### T2 - Validate approval before consuming ID (P1)
Files: `app/api/chat/route.ts`, `scripts/check-chat.ts`.

1. Before `USED_APPROVALS.add`, verify each candidate approval part with `verifyToolApprovalSignature` from `ai/internal` using `APPROVAL_SECRET`, `approvalId`, `toolCallId`, tool name, and input.
2. Invalid/missing signature: return/let AI SDK reject without adding ID to `USED_APPROVALS`.
3. Keep replay check for valid signatures; do not regress check-chat replay test.
4. Add test: forged approval with same `approvalId` as a genuine pending request is rejected, then genuine Allow with that ID still runs.

Acceptance: replay still returns 400; forged attempt does not burn pending ID.

### T3 - Stop persisting failed approval states (P1)
Files: `app/page.tsx`.

1. Do not persist `approval-responded` parts unless request succeeds (or strip them from save payload when `status === "error"`).
2. Keep pending `approval-requested` state persistable so reload can still show Allow/Deny.
3. Verify manual flow: approve -> error -> reload/retry still works.

Acceptance: failed POST never writes stale `approval-responded` to chat file.

### T4 - Normalize legacy saved chats (P1)
Files: `lib/history.ts` or new `lib/messages.ts`, `app/api/chat/route.ts`, `app/page.tsx`, `scripts/check-chat.ts`.

1. Add pure `normalizeMessages(messages)` helper:
   - drop `approval-responded` parts whose `toolCallId` already has an `output-available`/`output-error`/`output-denied` part;
   - drop duplicate adjacent assistant messages produced by old approval continuation (older parts are prefix of newer parts, ignoring stale approval state);
   - drop empty messages.
2. Apply on chat load (`openChat`) and optionally one-time cleanup for existing files.
3. Route uses same helper before validation/model input instead of ad-hoc filter.
4. Add test with saved duplicate history fixture: no 400, no duplicate assistant output, valid model messages.

Acceptance: opening old affected chat shows no duplicate messages and next approval works.

### T5 - Regression tests for current fix (P1)
Files: `scripts/check-chat.ts`.

1. Assert resumed stream `start` chunk has existing assistant message id (proves no new duplicate assistant message).
2. Add stale-unresolved historical approval test: older `approval-responded` part with used ID is dropped; last-message new approval runs.
3. Run `npm test`.

Acceptance: new assertions fail against old route and pass on fixed route.

### T6 - Rust provider ID safety (P2, parity)
Files: `rust/crates/oc-core/src/provider.rs`, `rust/crates/oc-core/src/agent.rs`.

1. In provider parser, synthesize unique `ToolCall.id` per response when provider omits ID or repeats one within a turn.
2. Preserve `repeat_approve_same_id_is_refused` behavior for explicit duplicate IDs in one response; add test for blank/reused IDs across consecutive steps.
3. Run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.

Acceptance: local provider without tool call IDs can ask two approvals in one turn; replay/duplicate explicit ID protection still holds.

## Verification Order
1. T1
2. T2 + T5
3. T3
4. T4
5. T6
6. `npm test && npm run typecheck && npm run lint`; `cargo test --workspace` if Rust touched.

## Additional Latent Issues (mode, runtime, environment)

Encountered during the mode investigation. Each can cause a later error, dead end, or misleading behavior.

| ID | Severity | Issue | Evidence |
|---|---|---|---|
| L1 | P0 | Desktop shortcut launches stale Tauri 0.3.0 build (`E:\App\OpenClaude`, 12/1/2026). Bundled `.next` predates repo HEAD and approval fix; old server has no #75 deny/ask rules, no stale-approval filter, no `originalMessages`. | `C:\Users\jac23\Desktop\OpenClaude.lnk`, `E:\App\OpenClaude\app\.next`, `main.log` `start 0.3.0` |
| L2 | P1 | Data directory differs by entrypoint: packaged Tauri uses `AppData\Roaming\OpenClaude`; npx bin sets `~/.openclaude`; direct repo dev and Rust GUI default to `cwd/data`; Rust honors `OPENCLAUDE_DATA`. Config/chats/keys can silently diverge. | `bin/openclaude.js`, `lib/config.ts:88`, `rust/crates/oc-core/src/config.rs:411`, `main.log` `Data:` line |
| L3 | P1 | Rust GUI Plan prompt tells model to call `ask_user` and `exit_plan_mode`, but neither tool is ported; `tools::execute` returns `Unknown tool`. Prompt also names unported `todo_write`, `diagnostics`, `create_artifact`, `notebook_edit`. No plan approval card or auto mode switch in `oc-gui`. | `rust/crates/oc-core/src/prompt.rs:78,86`, `tools.rs:6-7,810`, `views.rs:586` |
| L4 | P1 | Slash mode commands (`/plan`, `/auto`, `/ask`) are queued while `busy` in both UIs. A pending approval keeps `busy` true, so the command never runs until the blocked turn ends. Mode chip and Shift+Tab work. | `app/page.tsx:287-292`, `rust/crates/oc-gui/src/app.rs:391` |
| L5 | P1 | Web mode `save({mode})` is fire-and-forget async `PUT /api/config`; UI state updates only after response. Switching mode then sending immediately can run the turn with old mode. | `app/page.tsx:99-113,234,649,688` |
| L6 | P1 | `exit_plan_mode` approval ignores the return value of `await save({mode:'auto'})`. If save fails, UI still answers "Mode is now Auto-edit" while config remains Plan; next writes are denied. | `app/page.tsx:552-556` |
| L7 | P1 | Mode change does not affect current in-flight turn: web snapshots config in `prepareAgent` per POST; Rust loads config once per `run_send`. Only next turn/request uses new mode. | `lib/agent.ts:198`, `rust/crates/oc-gui/src/engine.rs:275` |
| L8 | P1 | Auto still asks for bash unless `allowBash` matches (`allowBash` is empty). Auto also asks for protected paths, schedules, off-prompt `web_fetch`. UI label says "Claude handles permission decisions". | `lib/agent.ts:72-86`, `app/page.tsx:31`, `AppData\Roaming\openclaude\config.json` |
| L9 | P1 | `APPROVAL_SECRET` is per-process random. Pending approval cards surviving a server restart fail signature validation; with F2, invalid attempts can also burn approval IDs. | `app/api/chat/route.ts:15-17,54-55` |
| L10 | P2 | Protected settings (`allowBash`, hooks, deny/ask rules, MCP, custom) cannot be changed from plain web UI; `save` throws unless `window.desktop.confirmConfig` exists. `/permissions add` fails in browser with alert. | `app/page.tsx:101-105`, `CLAUDE.md` admin token invariant |
| L11 | P2 | AI SDK warning: UI error text differs from model error text and reasoning from later step is sent to UI. Converting back to model messages changes tool result; reasoning-bound models (e.g. Anthropic preserved thinking) can reject history. Repeated in logs. | `main.log` lines with `The error text sent to the UI ... differs` |
| L12 | P2 | Provider `nvidia_nim` uses deprecated `providerOptions` key; AI SDK says use `nvidiaNim`. Future SDK upgrade can break it. | `main.log` `DeprecationWarning ... nvidia_nim` |
| L13 | P2 | NVIDIA NIM endpoint DNS failure observed: `getaddrinfo ENOTFOUND integrate.api.nvidia.com` (retryable). Turns using that provider fail until network/DNS/base URL fixed. | `main.log` tail |
| L14 | P2 | `node:sqlite` emits `ExperimentalWarning: SQLite is an experimental feature`; behavior/API can change across Node versions. | `main.log`, `tsx` script output |
| L15 | P1 | Working tree dirty: approval fix uncommitted; `FALLBACK_WINDOW` change uncommitted. Packaged builds/deploys do not contain fixes; `npm test` fails on `check-models.ts` expecting 8000 vs actual 32000. | `git status`, `scripts/check-models.ts:38-42`, `lib/config.ts:163`, `rust/crates/oc-core/src/config.rs:251` |
| L16 | P1 | Existing saved chats still contain duplicated assistant messages and stale approval states; old build logs `AI_MissingToolResultsError`. Route strips stale approval responses only for messages before the last; duplicates remain until normalized. | `docs/approval-followup-plan.md` F3, `main.log` |
| L17 | P2 | `USED_APPROVALS` is an unbounded in-memory `Set` for process lifetime; no persistence, so replay protection resets on restart (mitigated by per-process signature secret). | `app/api/chat/route.ts:17` |

### Suggested tasks for latent issues

- **T7 (P0):** Repoint desktop shortcut or rebuild/install current Rust desktop app; delete/retire stale `E:\App\OpenClaude` Tauri build. Verify approval replay + #75 rules on the installed app.
- **T8 (P1, done in v0.4.1):** Unified data dir `%USERPROFILE%\.openclaude` in TS and Rust (override `OPENCLAUDE_DATA`), one-time legacy `%APPDATA%\OpenClaude` copy migration without overwriting, explicit shortcut working directory.
- **T9 (P1):** Run local mode slash commands before the busy-queue check in web and Rust; allow `/plan`, `/auto`, `/ask` during approval wait.
- **T10 (P1):** Make mode saves optimistic/serialized and await pending save before sending chat; mirror in Rust if any async save path exists.
- **T11 (P1):** In `exit_plan_mode` approval handler, check `save()` result; only answer with "Mode is now Auto-edit" after save succeeds.
- **T12 (P1):** Rust Plan mode: either port `ask_user` + `exit_plan_mode` + plan card/auto switch, or remove unported tool instructions from Rust prompt. Also fix prompt references to other unported tools.
- **T13 (P2):** Update Auto label/desc to state bash and protected paths still ask; consider showing why an approval was requested.
- **T14 (P2):** Normalize legacy chats (T4) and avoid persisting failed approval states (T3).
- **T15 (P2):** Update deprecated `nvidia_nim` providerOptions key; verify DNS/base URL for NVIDIA NIM.
- **T16 (P3):** Address AI SDK UI/model error-text mismatch warning; test with reasoning-bound model if supported.
