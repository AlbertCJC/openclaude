# Plan: highest-priority issues

**Status (2026-12-07): all tasks implemented and split across four PRs — `fix/mcp-trusted-readonly` (#70, #69), `fix/security-hardening` (#74, #71, #12, #9, #73), `fix/workspace-isolation` (#13), `fix/schedule-missed-runs` (#15, #14); gates green (`npm test`, `typecheck`, `lint`, `build`).** Deviations from the original plan: `setWorkspace` kept as process-wide fallback (ALS store takes precedence) instead of being removed; the `bin` capture is inlined (CJS can't import lib); the approval table's "bash not matching" row corrected to ask in Auto (matches README's Auto-edit semantics); plus a pre-existing fix the #71 work exposed — Node's BlockList matched IPv4 addresses against IPv6 rules, so `::ffff:0:0/96` refused every public IPv4 host (web_fetch was broken on main).

Scope: open issues in AlbertCJC/openclaude, ranked by label (`priority:high` → `phase:1-security` → `phase:2-correctness`).
Excluded per user: icon/asset issues **#80, #81, #82, #83**. Deferred: **#72** (OS keychain — separate plan), **#73** code extension (document the gap only).

## Recon findings (2026-12-07, main @ c6c6d29)

Several issues are already fixed in source; their issue text predates the fix. Plan verifies them instead of re-building:

| Issue | Status in code | Evidence |
|---|---|---|
| #69 skill allowed-tools bypass | **Already fixed** | `lib/agent.ts:55` checks `touchesProtected` before `skillAllows` (:56); test `scripts/check-plugins.ts:55` |
| #12 trustedWorkspaces gate | **Already fixed, test missing** | `lib/hooks.ts:27` per-path check; trust button `app/page.tsx:247`; revoke `app/Settings.tsx:388`; `PROTECTED` requires admin |
| #14 chat history persistence | **Appears fixed** | save after every turn `app/page.tsx:179-185`; sidebar list `:557`; resume `:187`; API `app/api/chats/route.ts` |
| #74 OC_ADMIN leak | **Confirmed real** | `bin/openclaude.js:27` deletes `OC_TOKEN`/`OC_KEY` only; issue comment confirms |

Note: the docs quoted by #69/#74 (`lib-agent.md`, `bin-openclaude.md`) are not in this tree — they belong to a docs-only audit branch. Doc edits land there; code + tests land here.

## PR 1 — approval integrity (#70, #69) — `priority:high`

### T1 · #70 readOnlyHint trusted-server gate
- `lib/config.ts` `McpSchema`: add `trusted: z.boolean().optional()` (both stdio and url variants).
- `lib/mcp.ts` `connect()`: add tool to `readOnly` set only when `s.trusted === true`. Server-declared `readOnlyHint` no longer skips approval by default.
- `app/Settings.tsx` McpTab: per-server checkbox "Trust read-only annotations" (label explains: only tick for servers you operate yourself). Save goes through existing `onSave({ mcpServers })` — already admin-gated via `PROTECTED`.
- `lib/agent.ts:150` `isWrite` unchanged — the `readOnly` set itself now only holds trusted entries.
- Test (`scripts/check-plugins.ts`): MCP tool with `readOnlyHint` on an untrusted server → `approvalPolicy` returns `'user-approval'`; same server with `trusted: true` → `undefined`.
- Done when: a malicious MCP server cannot self-declare write tools as read-only. Close #70 with test citation.

### T2 · #69 verify + regression asserts
- Code already enforces the fix. Add missing asserts to `scripts/check-plugins.ts`:
  - `approvalPolicy('bash', { command: 'echo x >> .git/hooks/pre-commit' }, polWithSkillGrant)` → `'user-approval'` (protected bash beats skill grant).
  - `approvalPolicy('write_file', { path: '.claude/settings.json' }, pol)` already covered at :55.
- Comment on #69 with evidence (`lib/agent.ts:55-56`, new asserts), close. Reopen only if the audit docs land with conflicting wording.

## PR 2 — security hardening (#74, #71, #12, #9, #73-doc) — `phase:1-security`

### T3 · #74 OC_ADMIN env leak
- `lib/config.ts`: add `captureAdmin()` — moves `process.env.OC_ADMIN` into `globalThis.__ocAdmin`, then `delete process.env.OC_ADMIN`.
- `bin/openclaude.js:27`: call `captureAdmin()` next to the existing deletes (bin is CJS; requires the compiled lib the same way it requires `../desktop/auth` — or inline the two lines in bin and have `isAdmin` read `globalThis.__ocAdmin` first).
- `isAdmin()`: read `globalThis.__ocAdmin ?? process.env.OC_ADMIN ?? ''` — keeps `scripts/check-config.ts` / `check-plugins.ts` working (they set the env var in-process).
- Effect: bash tool, hooks spawn (`lib/hooks.ts:45` spreads `process.env`) and all children no longer see the admin token; admin confirm dialog still works.
- Test (`scripts/check-config.ts`): set env → capture → env gone → `isAdmin` true with `x-oc-admin` header, false without.

### T4 · #71 DNS-rebind TOCTOU in fetchPublic
- Rewrite `lib/tools.ts` `fetchPublic` (~line 89) on `node:http`/`node:https` `request` with a custom `lookup` that returns the already-validated IP (pin at connect time; TLS `servername` stays the hostname, so certificates still verify).
- Keep: protocol check, `BLOCKED` subnet check, 6-hop manual-redirect loop, error strings (`Refusing private or loopback address`, `Only http(s) URLs`) — `scripts/check-jail.mjs:57` depends on them.
- Export the resolve+validate step (e.g. `resolvePublic(url)`) so the pin is unit-testable without network.
- Tests: existing rejection tests stay green; new assert — `resolvePublic` output fed to a stub `lookup` yields the validated address, and a blocked address throws before any socket opens.

### T5 · #12 trustedWorkspaces — test + close
- `scripts/check-plugins.ts`: `loadHooks` on a workspace **not** in `trustedWorkspaces` → project `.claude/settings.json` hooks absent; with trust → present. (Trust UI + revocation + admin gate already exist.)
- Close #12 citing the test; done-when checkboxes all met.

### T6 · #9 approval policy table
- Write the per-mode table into README (new "Approval policy" section) from actual `approvalPolicy` behavior (`lib/agent.ts:45-58` + `WRITE_TOOLS` `lib/tools.ts:295`):

  | Tool / case | plan | ask | auto |
  |---|---|---|---|
  | reads (`read_file`, `grep`, `list_files`, `web_search`) | run | run | run |
  | `web_fetch` host named in prompt | run | run | run |
  | `web_fetch` other host / headless | ask | ask | ask |
  | `schedule_create`/`schedule_delete` | deny | ask | ask |
  | writes, unprotected | deny | ask | run |
  | protected writes (`.git`/`.claude`/`.husky`/`.vscode`, data dir) | deny | ask | ask |
  | `bash` matching `allowBash` | deny | run | run |
  | `bash` other | deny | ask | run |
  | `bash_output` | run | run | run |
  | `kill_job` | run | run | run |

- Fix mismatches found while writing it (expected small): `kill_job` is in `WRITE_TOOLS` today → denied in plan mode, asked in ask mode, though it only stops a runaway process → remove from `WRITE_TOOLS` so it always runs. Any other drift: table is the spec, adjust code to match.
- Test: one `selfcheck.ts` assert per table row (pattern already at `scripts/selfcheck.ts:27-34`).
- Close #9 with table link.

### T7 · #73 hostInPrompt gap — document only
- README security note: the host-in-prompt exfiltration guard covers `web_fetch` (and subagent fetch) only; `bash` (curl/wget) and MCP HTTP tools rely on the approval mode. Issue explicitly allows "document the gap".
- Comment on #73; leave open if you want the code extension later, else close as documented.

## PR 3 — workspace isolation (#13) — `phase:2-correctness`

### T8 · #13 module-global WORKSPACE → AsyncLocalStorage
- `lib/tools.ts`: replace `export let WORKSPACE` + `setWorkspace` with `AsyncLocalStorage<string>`; `jail`, `touchesProtected`, `walk`, `exec`, `startJob` read `als.getStore()` (fallback: current cwd default).
- `lib/agent.ts` `prepareAgent`: stop calling `setWorkspace`; instead export `runWithWorkspace(w, fn)` from `lib/tools.ts`.
- `app/api/chat/route.ts`: wrap the whole request (prepare + stream + toolApproval) in `runWithWorkspace(cfg.workspace, …)` so every sync helper inside the async chain sees the right workspace. Scheduled runs (`lib/schedule.ts` `runHeadless`) wrap the same way.
- Tests: two nested `runWithWorkspace` contexts resolve `jail()` to different roots; full `npm test` (`check-jail`, `check-chat`, `check-plugins`) green.
- Done when: two parallel chats in different workspaces stay isolated (assert in test; manual two-tab check optional).

## PR 4 — schedules + history (#15, #14) — `phase:2-correctness`

### T9 · #14 chat history — verify, likely close
- Manual: send message → confirm `data/chats/<id>.json` written → restart server → `/resume` shows chat → sidebar lists it.
- If it all passes: close #14 with evidence (implementation at `app/page.tsx:179-191`, `app/api/chats/route.ts`). Fix only the gap if one shows.

### T10 · #15 surface missed scheduled runs
- `lib/schedule.ts`: on `ensureScheduler()` start, for each enabled schedule scan minutes between `lastRun` (or file creation) and now with `cronMatches`, capped at 30 days, and record missed fire times as `missed?: number[]` on the schedule (persisted in `schedules.json`).
- Clear `missed` after the next successful run.
- Surface: `/schedule` command output appends "N runs missed while OpenClaude was closed (last: <time>)"; `/api/status?what=schedules` already returns the list, field rides along.
- Cut: catch-up run on launch (issue marks it optional).
- Test (`selfcheck.ts`): synthetic gap produces the expected missed times; cap respected.

## Order and slicing

1. PR 1 (#70, #69) — labeled `priority:high`.
2. PR 2 (#74, #71, #12, #9, #73) — rest of `phase:1-security`.
3. PR 3 (#13) — correctness, isolation bug affects every concurrent use.
4. PR 4 (#15, #14) — remainder.

## Gates (every PR)

- `npm test` (check-* + selfcheck), `npm run typecheck`, `npm run lint` — all green.
- Each merged PR comments on its issues citing the done-when checkbox it satisfies.
- Excluded: #80, #81, #82, #83 (icons/assets). Deferred: #72 (OS keychain — needs macOS Keychain / libsecret design, own plan), #73 code extension (documented instead).
