# Desktop Overhaul Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the Rust desktop app safe to rely on, ship it as one installer, and give it the layout and review workflow of Claude Code desktop.

**Architecture:** Keep the native Rust app (`oc-core` engine, `oc-gui` egui front end). Fix data-loss and wrong-folder bugs in the engine first, then packaging, then UI. Parallel sessions come last because they depend on the folder and cancel work in Phase 1.

**Tech stack:** Rust 2021, eframe/egui 0.38, tokio, NSIS. Next.js/TypeScript for the web counterpart changes.

**Spec:** The Decisions section below. This plan supersedes `docs/desktop-ui-improvement-plan.md`.

**Status:** Phase 1 (Tasks 1-8) is implemented on `fix/desktop-safety`, 2026-12-23; its bugs were reproduced by failing tests first. Phases 2 and 3 (Tasks 9-15) and most of Phase 4 are implemented together on `release/0.5.0`, 2026-12-24. From Phase 4 the look, sidebar, message box, context ring, settings layout and shortcuts are done. Chats are grouped by date rather than by folder. Still open: skipping off-screen messages and listing chats in the background (Task 17), step-by-step first-run setup (Task 20), and the Ctrl+/ list with the menu shortcuts (Task 21). Phases 5 and 6 are not started. What is left, in order, is in `docs/next-steps-plan.md`.

## Phases

Each phase is one branch and one PR, and leaves a releasable app.

| Phase | Branch | Tasks | Result |
|---|---|---|---|
| 1. Safety | `fix/desktop-safety` | 1-8 | No lost chats or keys, no wrong folder, no repeated commands |
| 2. Context window | `fix/context-window` | 9-11 | Correct model sizes, large files readable in sections |
| 3. One installer | `feat/single-installer` | 12-15 | One download, skills included, clean upgrades |
| 4. Layout | `feat/desktop-layout` | 16-21 | New look, grouped sidebar, controls under the prompt, first-run setup |
| 5. Review | `feat/desktop-review` | 22-25 | Diffs, changes panel, readable tool activity, working Plan mode |
| 6. Parallel sessions | `feat/parallel-sessions` | 26-27 | Several chats running at once |

Phases 1 and 2 are strictly ordered. Phase 3 can run beside Phase 2. Phases 4, 5 and 6 are ordered. **Release after Phase 1**, without waiting for the rest.

## Decisions

- **Restyle, don't wrap.** No webview and no Node.js in the desktop app. Web previews open in the default browser.
- **Match layout and behavior, not brand.** Keep OpenClaude's own name and icon. Do not copy Anthropic logos, icons or illustrations.
- **A chat belongs to one folder.** Reopening a chat uses its own folder. Picking another folder while a chat has messages starts a new chat there.
- **Compaction stays as it is:** summarize at 75%, keep the last 4 turns in full.
- **Window size order stays as it is:** per-model override, global default, provider-reported, built-in table, 32,000.
- **Changes panel covers `write_file` and `edit_file` only**, for the current app run. Changes made by shell commands are not shown, and the panel says so.
- **At most 4 sessions run at once.** Further sends wait in that chat's queue.

**Not included:** git worktrees, embedded browser or terminal, PR/CI monitoring, cloud sessions, silent auto-update, macOS/Linux support.

## Global constraints

- Gates for every Rust task, run in `rust/`: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- Gates for every task touching `lib/` or `app/`: `npm run typecheck`, `npm run lint`, `npm test`.
- Files in `~/.openclaude` stay readable by both engines. New fields are optional, and camelCase on disk.
- The approval table in `README.md` does not change. `touches_protected` is still checked before skill grants.
- API keys are never logged, shown or written in plain text.
- Tests that set `OPENCLAUDE_DATA` hold `env_lock()`.
- Tasks marked **Both engines** change Rust and TypeScript in the same PR, per the drift rule in `CLAUDE.md`.
- Rendering code stays in the UI files; anything with a rule in it goes in a pure function with a test.

## Review focus

Inputs most likely to hurt a real user. Each is pinned by a test in the task named.

1. The provider fails halfway through a reply, after tools have run (Task 1).
2. A chat's folder has been moved or deleted (Task 4).
3. The context is still too large after everything has been trimmed (Task 5).
4. The install path contains an apostrophe or spaces (Task 14).
5. A diff is requested for a huge, binary or CRLF file (Task 22).

---

## Phase 1: Safety

### Task 1: Never lose a transcript

**Bug:** `run_send`'s failure paths call `persist_user(&cfg, vec![user_json])`. `save_chat` replaces `messages`, so one failed request (a rate limit, for example) overwrites the chat's saved history with only the latest message. Stopping a reply saves nothing at all.

**Files:** Modify `oc-gui/src/logic.rs`, `oc-gui/src/engine.rs`, `oc-gui/src/app.rs`. Tests in `logic.rs`.

**Produces:**
```rust
// logic.rs
#[derive(Default)]
pub struct TurnRec {
    pub text: String,
    pub parts: Vec<Value>,                       // finished tool parts
    pub running: BTreeMap<String, (String, String)>, // call id -> (tool name, input)
}
pub const STOPPED_TOOL: &str = "Stopped before it finished; it may have partly run.";
pub fn transcript(base: &[Value], user: &Value, rec: &TurnRec) -> Vec<Value>;
// engine.rs
Ev::Saved   // turn 0; the app refreshes the chat list
```

- [ ] **Write the failing tests** in `logic.rs`:
  - `failed_turn_keeps_history`: 2 base messages, a user message and an empty `TurnRec` give 3 messages, the first two unchanged.
  - `partial_turn_keeps_tools_and_text`: text `"working"` plus one finished part gives an assistant message holding both.
  - `running_tool_is_marked_stopped`: one entry in `running` becomes a tool part with `ok = false` and output `STOPPED_TOOL`.
- [ ] **Run** `cargo test -p oc-gui transcript turn_keeps running_tool` one filter at a time. Expect compile failure.
- [ ] **Implement** `transcript`, using the existing `assistant_value` and `tool_part`. Add the assistant message only when there is text or a part.
- [ ] **Use it for every save in `run_send`:** success, all five `persist_user` calls, and a new save after each `ToolEnd`. Save the user message before the first model call. Success keeps today's final text.
- [ ] **On `Cmd::Cancel`:** the supervisor holds `Arc<Mutex<TurnRec>>` with the task handle. Abort, await the handle, save `transcript(...)`, then emit `Ev::Saved`. Do the same when `Send` or `Compact` replaces a running turn.
- [ ] **Check by hand:** in a chat with history, use an invalid key, send, restart the app. All earlier messages are still there.
- [ ] **Run the gates and commit:** `fix(gui): keep chat history when a turn fails or is stopped`

### Task 2: Stop always stops the running turn

**Bug:** `Cmd::FetchModels` stores its task in `current`, which detaches the running turn. Stop then aborts the model fetch, and the agent keeps going.

**Also:** aborting a turn doesn't end a shell command it started. `bash` runs in `spawn_blocking`, which can't be aborted, so the command runs on until it exits or hits its 120-second limit.

**Files:** Modify `oc-gui/src/engine.rs`, `oc-core/src/tools.rs`. Tests in the same files.

**Produces:** `struct TurnSlot` with `start(&mut self, handle: JoinHandle<()>)`, `async fn cancel(&mut self)`. Only `Send` and `Compact` may call `start`.

- [ ] **Write the failing test** `fetching_models_does_not_detach_the_turn`: run `supervisor` with a local TCP listener that accepts a chat request and never answers. Send `Cmd::Send`, wait for the connection, send `Cmd::FetchModels`, then `Cmd::Cancel`. Assert the chat connection closes within 2 seconds. Set `OPENCLAUDE_DATA` to a temp dir with a local custom provider pointing at the listener.
- [ ] **Run** `cargo test -p oc-gui fetching_models`. Expect a timeout failure.
- [ ] **Implement** `TurnSlot`, and spawn `FetchModels` the way `Cmd::Mcp` already is: not stored.
- [ ] **Write the failing test** `dropped_bash_call_kills_the_command` in `tools.rs`: start a command that writes a marker file after 3 seconds, drop the future after 500 ms, wait 4 seconds, and assert there is no marker file.
- [ ] **Implement** a kill-on-drop guard held by the `bash` future. It ends the whole process tree, the way `jobs::kill_job` does. Background jobs are left alone.
- [ ] **Run the gates and commit:** `fix: Stop ends the running turn and its command`

### Task 3: Pin the folder to the turn, not the thread

**Bug:** `jail::WORKSPACE` is thread-local, but the GUI runs turns on a 2-worker runtime. After an `await`, a turn can resume on a thread holding another folder. The jail, protected-path checks and shell commands then all use that folder.

**Files:** Modify `oc-core/src/jail.rs`, `oc-core/src/agent.rs`, `oc-core/src/schedule.rs`. Tests in `jail.rs` and `agent.rs`.

**Produces:**
```rust
// jail.rs - a tokio::task_local; `workspace()` reads it first, then the thread-local
pub async fn with_workspace<F: Future>(ws: &str, fut: F) -> F::Output;
```

- [ ] **Write the failing tests:**
  - `jail.rs::scopes_do_not_leak`, on a multi-thread runtime with 2 workers: two spawned tasks with different folders each yield 200 times and assert `workspace()` is their own every time.
  - `agent.rs::turn_uses_prepared_workspace`: `prepare` for folder A, `set_workspace(B)`, then `run_turn` with an approved `write_file`. The file exists in A and not in B.
  - `agent.rs::protected_check_uses_prepared_workspace`: same setup in Auto mode, writing `.git/config`. Approval is still asked.
- [ ] **Run** `cargo test -p oc-core workspace scopes` one filter at a time. Expect failures.
- [ ] **Implement:** wrap the bodies of `prepare` (with `c.workspace`) and `run_turn` (with `prepared.workspace`) in `with_workspace`. This covers the GUI, CLI, subagents and schedules. Remove the `set_workspace` calls in `prepare` and `run_headless`; keep the function for tests and the fallback.
- [ ] **Check** every `spawn_blocking` and `thread::spawn` in `oc-core` receives its folder as an argument. `tools.rs`'s `bash` already does.
- [ ] **Update** the header comment in `jail.rs`, which says parallel scoping is not ported.
- [ ] **Run the gates and commit:** `fix(core): scope the workspace to the turn`

### Task 4: Reopened chats use their own folder

**Bug:** `open_chat` ignores the saved `workspace`, and the next message runs in, and is saved against, whichever folder is current.

**Files:** Modify `oc-gui/src/app.rs`, `engine.rs`, `logic.rs`, `views.rs`.

**Produces:**
```rust
// logic.rs
pub enum ChatFolder { Ready(String), Missing(String), Unsafe(String) }
pub fn chat_folder(saved: Option<&str>, current: &str, exists: impl Fn(&str) -> bool) -> ChatFolder;
// app.rs
pub chat_workspace: String;          // this chat's folder
fn chat_cfg(&self) -> Config;        // cfg with workspace = chat_workspace
// engine.rs: Cmd::Send and Cmd::Compact gain `workspace: String`
```

- [ ] **Write the failing test** `chat_folder_matrix`: a saved existing folder wins over current; no saved folder uses current; a missing one gives `Missing(path)`; a home folder gives `Unsafe`.
- [ ] **Run** `cargo test -p oc-gui chat_folder`. Expect compile failure.
- [ ] **Implement** `chat_folder`, and set `chat_workspace` in `new_chat` and `open_chat`. The engine overrides `cfg.workspace` with the command's value after every `config::load`.
- [ ] **Use `chat_cfg()`** for slash commands, skills, `/memory`, `/trust` and the folder label.
- [ ] **Handle `Missing`:** the transcript opens read-only with the banner `This chat's folder no longer exists: <path>` and a **Choose folder** button that repoints this chat. Nothing can be sent before that.
- [ ] **Handle picking a folder in a chat with messages:** start a new chat in that folder.
- [ ] **Run the gates and commit:** `fix(gui): chats keep their own folder`

### Task 5: Never repeat work when the context overflows

**Bugs:** `context::trim_step` is never called in Rust. On an overflow error the GUI restarts the whole turn even after tools ran, so commands and edits can run twice. The retry also passes `force: false`, although the web version forces compaction.

**Files:** Modify `oc-core/src/context.rs`, `oc-core/src/agent.rs`, `oc-gui/src/engine.rs`, `oc-gui/src/logic.rs`; `app/api/chat/route.ts` (**Both engines**, overhead value only).

**Produces:**
```rust
// context.rs
pub fn trim_all_tools(messages: &[Msg]) -> Option<Vec<Msg>>; // clips every tool result over 1500 chars; None if nothing changed
// agent.rs: Prepared gains
pub window: u64,    // set by prepare() from window_for
pub overhead: u64,  // system + tool schemas, in tokens; the GUI sets it from CtxStats
// logic.rs
pub fn overflow_action(err: &str, attempt: u8, tools_ran: bool) -> OverflowAction;
```

- [ ] **Write the failing tests:**
  - `agent.rs::long_turn_trims_old_tool_output`: small `window`, mock returns several `read_file` calls on a large file. Assert an earlier tool result in the last request contains `to fit the context window`.
  - `agent.rs::overflow_mid_turn_resumes_the_step`: step 1 writes a file, the mock answers the second request with a 400 `maximum context length`, then succeeds. Assert the turn finishes, the write was asked for exactly once, and there were 3 requests.
  - `agent.rs::overflow_with_nothing_to_trim_fails_once`: always 400. Assert one error and no endless retry.
  - `logic.rs::no_restart_after_tools`: `overflow_action(msg, 0, true)` is `Fail`; with `false` it is `Retry`.
- [ ] **Run** `cargo test -p oc-core overflow` and `cargo test -p oc-gui no_restart`. Expect failures.
- [ ] **Implement in `run_turn`:** before each request, send `trim_step(window, overhead, &messages)` when it returns `Some`. If a request overflows, retry that same step once with `trim_all_tools`; if that returns `None` or overflows again, return the error. Stored `messages` are never altered.
- [ ] **In `run_send`:** pass whether `TurnRec` holds any parts to `overflow_action`, and use `force: attempt > 0`.
- [ ] **In `route.ts`:** pass system plus tool-definition tokens to `trimStep`, so both engines trim at the same point.
- [ ] **Run both sets of gates and commit:** `fix: trim long turns and never re-run tools after overflow`

### Task 6: A damaged settings file never wipes keys

**Bug:** `config::load` returns defaults when `config.json` can't be parsed, and the next save overwrites it, keys included. The web engine does the same. **Both engines.**

**Files:** Modify `oc-core/src/config.rs`, `oc-gui/src/app.rs`, `oc-gui/src/panels.rs`, `oc-gui/src/views.rs`, `lib/config.ts`. Tests in `config.rs` and `scripts/check-config.ts`.

**Behavior:**
1. A missing file gives defaults, as today.
2. Every save writes `config.json.tmp`, copies the current valid file to `config.json.bak`, then renames the temp file into place.
3. An unreadable file is copied to `config.damaged-<ms>.json`, then `config.json.bak` is loaded.
4. If the backup fails too, `load` returns `ConfigError::Unreadable(String)` and nothing is written.

- [ ] **Write the failing tests** in both suites:
  - `damaged_config_restores_backup`: save with a key, save again, truncate `config.json` to `{"keys":`. `load` returns the key, and a `config.damaged-*` file exists.
  - `damaged_without_backup_errors_and_keeps_file`: `load` is an error and the bytes on disk are unchanged.
  - `failed_save_keeps_old_config`: make the temp path a directory. `save` errors and the old file still loads.
- [ ] **Run** `cargo test -p oc-core damaged` and `npx tsx scripts/check-config.ts`. Expect failures.
- [ ] **Implement** in both engines. Keep mode `0600` for all three files on Unix.
- [ ] **Remove** `config::load().unwrap_or_default()` in `app.rs` and `panels.rs`. On `Unreadable`, the GUI shows one screen: `Your settings file can't be read. Nothing has been changed.` with **Open folder**, **Try again** and **Start with new settings**. The last one renames the damaged file first.
- [ ] **Run both sets of gates and commit:** `fix: recover damaged settings instead of overwriting them`

### Task 7: Save only the setting that changed

**Bug:** the GUI writes its whole in-memory config, undoing changes made by the web version or the engine since launch.

**Files:** Modify `oc-core/src/config.rs`, `oc-gui/src/app.rs`, `oc-gui/src/settings.rs`, `oc-gui/src/views.rs`.

**Produces:** `pub fn update(f: impl FnOnce(&mut Config)) -> Result<Config, ConfigError>`, which loads, applies, saves and returns the result.

- [ ] **Write the failing test** `update_keeps_other_writers_changes`: hold an old `Config`, change `model` on disk, call `update(|c| c.mode = Mode::Plan)`. Disk has both.
- [ ] **Run** `cargo test -p oc-core update_keeps`. Expect compile failure.
- [ ] **Implement** `update`. Replace every `save_cfg()` with `update` on just the changed field. `save_patch` applies its patch to a fresh `load()`, and the protected-setting confirmation compares against that fresh copy.
- [ ] **Verify** `git grep -n "config::save" rust/crates/oc-gui` returns nothing.
- [ ] **Run the gates and commit:** `fix(gui): merge settings changes with what is on disk`

### Task 8: Schedules run in the folder they were made for

**Both engines.**

**Files:** Modify `oc-core/src/schedule.rs`, `oc-core/src/agent.rs`, `oc-gui/src/panels.rs`, `lib/schedule.ts`, and the TypeScript callers of `addSchedule`.

**Produces:** `Schedule.workspace: Option<String>`; `add_schedule(cron: &str, prompt: &str, workspace: &str)`; `schedule_tools(workspace: &str)`.

- [ ] **Write the failing tests** `schedule_remembers_folder` (roundtrip) and `scheduled_run_uses_its_folder` (current folder B, schedule for A, a read-only tool call lists A's files). Mirror the roundtrip in `scripts/selfcheck.ts`.
- [ ] **Run** `cargo test -p oc-core schedule`. Expect failures.
- [ ] **Implement.** Old schedules without a folder use the current one, as today. A missing folder saves a chat reading `Scheduled run skipped: folder not found: <path>`. Save the folder on the resulting chat, and show it in the Schedules panel.
- [ ] **Run both sets of gates and commit:** `fix: schedules keep their folder`

**Phase 1 done when:** all gates pass; `README.md` and `CLAUDE.md` describe the new folder and settings behavior; and by hand, stop a reply, reopen it and continue, with the files and history as expected.

---

## Phase 2: Context window

### Task 9: Use the size the provider reports

**Bug:** reported sizes only reach the model list. Chats call `window_for(..., None)`. **Both engines.**

**Files:** Modify `oc-core/src/config.rs`, `context.rs`, `oc-gui/src/engine.rs`, `app.rs`, `settings.rs`; `lib/config.ts`, `lib/context.ts`, `app/api/models/route.ts`.

**Produces:** the file `<data dir>/model-windows.json`, shaped `{"<provider>/<model>": 131072}`, and:
```rust
pub fn save_reported_windows(found: &BTreeMap<String, u64>) -> std::io::Result<()>; // merges
pub fn effective_window(c: &Config, model: &str) -> u64; // window_for with the saved report
```

- [ ] **Write the failing tests** `effective_window_uses_saved_report` (saved 200000, unknown model gives 200000), `override_still_wins`, and `bad_window_file_is_ignored` (gives 32000). Add the first two to `scripts/check-models.ts`.
- [ ] **Run** `cargo test -p oc-core window`. Expect failures.
- [ ] **Implement.** Skip reported values below 1000. Replace `window_for(_, _, None)` in `fit_context`, `App::window`, `shrink_window` and the Settings text. Cache the file in memory so drawing a frame never reads the disk.
- [ ] **Fetch the model list once in the background at launch** when a key exists, and after a key is added.
- [ ] **Show the source** in Settings: `override`, `global default`, `reported by provider` or `built-in default`.
- [ ] **Fix** the comments that say the fallback is 8k; it is 32,000.
- [ ] **Run both sets of gates and commit:** `fix: size chats by the provider's reported window`

### Task 10: Automatic shrinking lasts for one chat

**Both engines.**

**Files:** Modify `oc-core/src/history.rs`, `context.rs`, `oc-gui/src/engine.rs`; `lib/history.ts`, `lib/context.ts`, `app/api/chat/route.ts`.

**Produces:** `Chat.window_caps: Option<IndexMap<String, u64>>` (`windowCaps` on disk, keyed by model); `shrink_window(c: &Config, chat_id: &str) -> Result<u64, String>`, which returns the new cap.

- [ ] **Write the failing test** `shrink_is_per_chat`: shrink in chat 1. Chat 1 is capped at half, chat 2 is not, and `config.json` is byte-identical. Keep the 2000 floor.
- [ ] **Run** `cargo test -p oc-core shrink`. Expect failure.
- [ ] **Implement.** `fit_context` uses the smaller of `effective_window` and the chat's cap for that model.
- [ ] **Old saved sizes:** ones shrunk automatically can't be told apart from ones the user typed, so don't delete any. List every override in Settings → Model with a **Clear** button, and mention it in the release notes.
- [ ] **Run both sets of gates and commit:** `fix: overflow no longer shrinks a model permanently`

### Task 11: Read large files in sections

**Both engines.**

**Files:** Modify `oc-core/src/tools.rs`, `lib/tools.ts`, `scripts/selfcheck.ts`.

**Produces:** `read_file` accepts optional `offset` (1-based first line) and `limit` (number of lines). Its 20,000-character cap stays. Shortened output ends with exactly:
`…[lines 1-412 of 3000; call read_file with offset=413 to continue]`

- [ ] **Write the failing tests** `read_file_sections`: `offset=3, limit=2` returns lines 3 and 4; a long file ends with the notice; following the offsets reaches the last line; an offset past the end returns `File has N lines.`; a small file with no arguments is unchanged; one line over 20,000 characters is clipped and marked, without looping.
- [ ] **Run** `cargo test -p oc-core read_file`. Expect failures.
- [ ] **Implement**, cutting at line ends. Tool description: `Read a text file from the workspace. Large files are returned in sections; use offset and limit to read more.`
- [ ] **Run both sets of gates and commit:** `feat: read files in sections`

---

## Phase 3: One installer

### Task 12: Installed app finds its built-in skills

**Bug:** Setup ships only the exe, and `app_dir()` falls back to the working directory, which the shortcut sets to the user's home folder. Built-in skills such as `/init` are missing.

**Files:** Modify `oc-core/src/skills.rs`.

**Produces:** `fn pick_app_dir(env: Option<PathBuf>, exe_dir: Option<PathBuf>, cwd: PathBuf) -> PathBuf`. Order: the environment variable, the exe's folder if it contains `skills/`, then the working directory.

- [ ] **Write the failing test** `app_dir_order` covering all three cases, plus an exe folder without `skills/`.
- [ ] **Run** `cargo test -p oc-core app_dir`. Expect compile failure.
- [ ] **Implement**, with `app_dir()` as the thin wrapper.
- [ ] **Run the gates and commit:** `fix(core): find bundled skills beside the exe`

### Task 13: One Setup that installs, upgrades and launches

**Files:** Modify `rust/installer/openclaude.nsi`, `rust/installer/build.ps1`.

- [ ] **Install** the exe as `OpenClaude.exe`, plus `skills\`, `LICENSE` and `THIRD_PARTY_NOTICES.md`. `build.ps1` passes the repo root as a define.
- [ ] **Before copying,** if `oc-gui.exe` or `OpenClaude.exe` is running, ask it to close (`taskkill` without `/F`) and wait up to 10 seconds. If it is still open, interactive installs show Retry/Cancel; silent installs exit with code 2. Never force-close, since a reply may be editing files.
- [ ] **On upgrade,** delete the old `oc-gui.exe` and replace the `skills\` folder.
- [ ] **Keep "Start when I sign in":** if the `OpenClaude` value under `HKCU\...\CurrentVersion\Run` exists, rewrite it to `"$INSTDIR\OpenClaude.exe"`. If it doesn't, don't add it.
- [ ] **Create the shortcut natively:** `SetOutPath $PROFILE`, then `CreateShortcut`. Remove the PowerShell version, which breaks when a path contains an apostrophe.
- [ ] **Finish page** with a ticked **Launch OpenClaude** box. Silent installs launch nothing.
- [ ] **Uninstall** removes the program, skills, shortcut, and startup entry. It leaves `~/.openclaude` and says so: `Your chats and settings were kept in <path>.`
- [ ] **Verify** with `npm run dist`, then install over the current release with the startup option on.
- [ ] **Commit:** `feat(installer): one complete Setup`

### Task 14: Release only Setup, and test it

**Files:** Modify `.github/workflows/release.yml`, `README.md`. Create `rust/installer/smoke.ps1`.

- [ ] **Write `smoke.ps1 -Setup <path>`.** It installs silently to a folder named `Open Claude's Test`, then asserts: exit code 0; `OpenClaude.exe` and `skills\init\SKILL.md` exist; the shortcut points at that exe with the profile as its working folder; an existing startup entry was updated; the uninstaller removes the program; and a marker file in a temporary `OPENCLAUDE_DATA` survives.
- [ ] **Run it in CI** after signing and before the release step, so a broken Setup can't be published.
- [ ] **Publish only** `rust/installer/OpenClaude-Setup.exe`. `install.ps1` already picks the `*Setup*.exe` asset, so it needs no change.
- [ ] **Update `README.md`:** one download link first, with the npm version in its own "Run in the browser instead" section.
- [ ] **Commit:** `ci: publish and smoke-test a single Setup`

### Task 15: Tell people about updates

**Files:** Create `oc-core/src/update.rs`. Modify `oc-core/src/lib.rs`, `config.rs`, `oc-gui/src/engine.rs`, `settings.rs`, `views.rs`, `build.rs`.

**Produces:** `pub fn is_newer(current: &str, tag: &str) -> bool`; `pub async fn latest() -> Option<String>`; `Config.check_updates: Option<bool>` (on by default).

- [ ] **Write the failing test** `is_newer_matrix`: 0.4.1 to `v0.5.0` true; `v0.4.1` false; `v0.4.10` true; `v0.4.0` false; `junk` false.
- [ ] **Run** `cargo test -p oc-core is_newer`. Expect compile failure.
- [ ] **Implement.** `build.rs` reads the version from `package.json`, since the Cargo version is still 0.1.0. Check GitHub's latest release at most once a day, and stay silent on failure.
- [ ] **UI:** a quiet sidebar line, `Update available: 0.5.0`, opens the release page. Add **Check for updates** to Settings → General. Nothing downloads by itself.
- [ ] **Run the gates and commit:** `feat(gui): show when an update is available`

---

## Phase 4: Layout

Target:

```
+ New chat        |          What should we build?
Search   Ctrl+K   |
v my-project      |
  Fix login    *  |   [ Describe a task or ask a question        ]
  Add tests       |   [ +                                   Send ]
v website         |   my-project | Manual      12k/128k | model | medium
Schedules  Memory |
Settings          |
```

### Task 16: Theme

**Files:** Create `oc-gui/src/theme.rs`. Modify `main.rs`, `app.rs`, `views.rs`, `panels.rs`, `settings.rs`, `config.rs`.

**Produces:** `struct Palette { bg, panel, raise, text, muted, border, border_strong, accent, ok, warn, err }`; `Palette::light()`, `Palette::dark()`; `apply(ctx: &egui::Context, choice: ThemeChoice)`; `Config.theme: Option<String>` (`system`, `light`, `dark`).

- [ ] **Write the tests** `palette_matches_web`: both palettes equal the two `:root` blocks in `app/globals.css`, read with `include_str!`. `text_contrast`: body text on every background is at least 4.5:1.
- [ ] **Implement.** Radius 8, or 14 for the composer and message bubbles. Spacing 4/8/12/16. Body 14 px, small 12 px. Headings and replies use Georgia when installed; otherwise the default font.
- [ ] **Remove** the separate `WARN`, `ERR` and `OK` constants in the three UI files.
- [ ] **Add** a System/Light/Dark choice to Settings → General. System follows Windows while running.
- [ ] **Check by hand** at 100% and 150% scaling, in both themes, with a Chinese, a Filipino and an emoji message.
- [ ] **Run the gates and commit:** `feat(gui): shared theme`

### Task 17: Sidebar, and the redraw slowdown

**Problem:** `list_chats` loads every message of every chat, and `sidebar()` clones all of it on every redraw.

**Files:** Create `oc-gui/src/sidebar.rs` (moved out of `views.rs`). Modify `oc-core/src/history.rs`, `logic.rs`, `app.rs`, `views.rs`.

**Produces:**
```rust
// history.rs
pub struct ChatSummary { pub id: String, pub title: Option<String>, pub updated: Option<i64>, pub workspace: Option<String>, pub pinned: bool }
pub fn list_summaries() -> Vec<ChatSummary>;
// logic.rs
pub struct ChatGroup { pub key: String, pub label: String, pub rows: Vec<usize> }
pub fn group_chats(chats: &[ChatSummary], query: &str) -> Vec<ChatGroup>;
```

- [ ] **Write the failing tests:** `summaries_match_list_chats` (same ids and order; a damaged file is skipped). `group_chats_matrix`: pinned first; then folders by most recent chat; two folders with the same name are told apart by their parent; search ignores case and matches titles; chats without a folder go under `No folder`.
- [ ] **Run** `cargo test -p oc-core summaries` and `cargo test -p oc-gui group_chats`. Expect failures.
- [ ] **Implement.** Refresh the list on a background thread. Regroup only when the list or the search changes. Render from borrowed data, with no per-frame clone.
- [ ] **Skip off-screen messages** in the transcript by caching each message's height, cleared when the width or text changes.
- [ ] **Row menu** (`⋯` on hover, or right-click): Pin, Rename, Delete with confirmation. Pin and Rename no longer change `updated`, so rows don't jump.
- [ ] **Measure** with 500 generated chats of 200 messages: scrolling and typing stay smooth in a release build. Record before and after frame times in the PR.
- [ ] **Run the gates and commit:** `feat(gui): grouped, searchable sidebar`

### Task 18: Composer and centered chat

**Files:** Create `oc-gui/src/composer.rs` (moved out of `views.rs`). Modify `views.rs`.

- [ ] **Center** messages and composer in a column at most 760 px wide. User messages sit on the right in a bubble at most 80% wide.
- [ ] **Composer box:** the input grows from 2 to 10 lines, then scrolls. **+** (attach files, slash commands) on the left. Send becomes Stop while a reply runs. With text typed during a reply, Enter queues it.
- [ ] **Row under the box:** folder, mode; then on the right context, model, effort. The top bar keeps only the chat title.
- [ ] **Mode menu** with one line each: Manual `Asks before every change`, Auto `Runs what the approval rules allow`, Plan `Read-only until you approve a plan`.
- [ ] **Model menu:** a search box, grouped by provider, showing window sizes and a check on the current one.
- [ ] **Queued messages** are listed above the box, each with a remove button.
- [ ] **Check by hand** at the 760x520 minimum window: nothing overlaps, and labels shorten before controls disappear.
- [ ] **Run the gates and commit:** `feat(gui): controls under the prompt`

### Task 19: Context meter

**Files:** Create `oc-gui/src/meter.rs`. Modify `views.rs`, `app.rs`, `logic.rs`.

**Produces:** `pub enum MeterLevel { Normal, High, Full }`; `pub fn meter_level(used: u64, window: u64) -> MeterLevel`. High from 75%, Full from 90%. A zero window is Normal.

- [ ] **Write the failing test** `meter_level_edges`: 74%, 75%, 89%, 90%, over 100%, and a zero window.
- [ ] **Run** `cargo test -p oc-gui meter_level`. Expect compile failure.
- [ ] **Implement** a small ring with used and total. Clicking shows the breakdown, window size and its source, a **Compact** button, and the current summary with its date.
- [ ] **Show an estimate as soon as a saved chat opens,** labelled `estimate`, instead of nothing until the first reply.
- [ ] **Run the gates and commit:** `feat(gui): context meter`

### Task 20: First-run setup and settings layout

**Files:** Create `oc-gui/src/onboarding.rs`. Modify `views.rs`, `settings.rs`, `logic.rs`.

**Produces:** `pub enum SetupStep { Folder, Key, Model, Done }`; `pub fn setup_step(has_folder: bool, has_key: bool, has_model: bool) -> SetupStep`.

- [ ] **Write the failing test** `setup_step_order`. A local provider counts as having a key, and an existing complete setup goes straight to `Done`.
- [ ] **Run** `cargo test -p oc-gui setup_step`. Expect compile failure.
- [ ] **Implement** one screen at a time: choose a folder; choose a provider with a **Get a key** link and paste field; choose a model. The key is tested by loading that provider's models. A failure shows the reason and offers **Save anyway**.
- [ ] **Skip** is always available, and the missing item then shows as a small prompt above the composer.
- [ ] **Settings:** tabs down the left, content in a 720 px column, and Esc returns to the same chat with the typed draft intact. MCP variables and headers become name/value rows with Show/Hide.
- [ ] **Run the gates and commit:** `feat(gui): first-run setup and settings layout`

### Task 21: Keyboard shortcuts

**Files:** Create `oc-gui/src/shortcuts.rs`. Modify `views.rs`.

**Produces:** `pub enum Action`; `pub const SHORTCUTS: &[(&str, Action, &str)]`; `pub enum EscTarget { Menu, SlashMenu, Settings, StopReply, None }`; `pub fn esc_target(menu: bool, slash: bool, settings: bool, busy: bool) -> EscTarget`.

| Keys | Action |
|---|---|
| Ctrl+N | New chat |
| Ctrl+K | Search chats |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous chat |
| Ctrl+Shift+M / I / E | Mode / model / effort menu |
| Ctrl+Shift+D | Changes panel (Task 23) |
| Ctrl+O | Summary / full tool activity (Task 24) |
| Ctrl+, | Settings |
| Ctrl+/ | Show shortcuts |
| Esc | Close the open menu, else leave Settings, else stop the reply |

- [ ] **Write the failing tests** `shortcuts_are_unique` and `esc_closes_menus_before_stopping`.
- [ ] **Run** `cargo test -p oc-gui shortcuts esc_` one filter at a time. Expect compile failure.
- [ ] **Implement.** Build the Ctrl+/ list from `SHORTCUTS`, so it can't go out of date. Leave out the two not-yet-built rows until their tasks land. Show shortcuts in tooltips.
- [ ] **Check by hand** that Tab reaches every control, with visible focus.
- [ ] **Run the gates and commit:** `feat(gui): keyboard shortcuts`

---

## Phase 5: Review

### Task 22: Diffs in approvals

**Files:** Create `oc-core/src/diff.rs`, `oc-gui/src/diff_view.rs`. Modify `oc-core/Cargo.toml` (add `similar`), `lib.rs`, `oc-gui/src/engine.rs`, `views.rs`.

**Produces:**
```rust
pub enum LineKind { Same, Added, Removed }
pub struct DiffLine { pub kind: LineKind, pub old_no: Option<u32>, pub new_no: Option<u32>, pub text: String }
pub enum DiffBody { Hunks(Vec<Vec<DiffLine>>), Binary, TooLarge }
pub struct FileChange { pub path: String, pub added: u32, pub removed: u32, pub body: DiffBody }
pub fn diff_text(path: &str, old: &[u8], new: &[u8]) -> FileChange;
pub fn preview_change(tool: &str, input: &Value) -> Option<FileChange>; // None: not a file write, or it would fail
```

- [ ] **Write the failing tests:** `new_file_is_all_added`; `edit_counts` (+2 -1 with 3 lines of context); `crlf_only_change_is_reported`; `binary_is_not_diffed`; `over_1_mb_is_too_large`; `preview_respects_the_jail` (a path outside the folder gives `None`); `preview_never_writes`.
- [ ] **Run** `cargo test -p oc-core diff`. Expect compile failure.
- [ ] **Implement.** `Ev::Approval` gains `change: Option<FileChange>`, computed in the approval callback so it runs in the turn's folder.
- [ ] **Approval card:** the title is `Edit src/app.rs  +12 -1` or `Run a command`, then the diff or command, then **Allow** and **Deny**. Deny has an optional `Tell it what to do instead` field, sent as the denial reason. Raw JSON is shown only for other tools. Use `+` and `-` marks as well as color.
- [ ] **Run the gates and commit:** `feat(gui): review edits as diffs`

### Task 23: Changes panel

**Files:** Create `oc-gui/src/changes.rs`. Modify `oc-core/src/agent.rs`, `oc-gui/src/engine.rs`, `app.rs`, `views.rs`.

**Produces:** `Event::FileChanged { path: String, before: Option<Vec<u8>>, after: Vec<u8> }`; `ChangeSet::record(...)`; `ChangeSet::files(&self) -> Vec<FileChange>`; `ChangeSet::totals(&self) -> (u32, u32)`.

- [ ] **Write the failing tests:** `two_edits_collapse_to_one_file` (first "before" against last "after"); `edit_then_undo_disappears`; and, in `agent.rs`, `denied_write_reports_no_change`.
- [ ] **Run** `cargo test -p oc-gui change` and `cargo test -p oc-core denied_write`. Expect failures.
- [ ] **Implement.** Emit the event only after a successful write. For files over 1 MB, record the path without contents.
- [ ] **UI:** a `+12 -1` chip in the title row opens a resizable right panel with a file list and diffs, **Open file** and **Copy path**. Footer: `Changes made by shell commands aren't listed.`
- [ ] **Run the gates and commit:** `feat(gui): changes panel`

### Task 24: Readable tool activity

**Files:** Modify `oc-gui/src/logic.rs`, `views.rs`, `config.rs`.

**Produces:** `pub fn tool_summary(name: &str, input: &str, state: &ToolUi) -> String`; `pub fn group_tools(blocks: &[Block]) -> Vec<BlockGroup>`; `Config.show_tool_details: Option<bool>`.

- [ ] **Write the failing tests** `tool_summary_matrix`: `Read src/app.rs`, `Edited src/app.rs`, `Ran npm test`, `Searched for "foo"`, `Fetched example.com`; running tools use `Reading…` forms; denied ones end with `(denied)`; unknown and MCP tools show their name; bad JSON doesn't panic. `consecutive_reads_group`: three reads become `Read 3 files`; writes and commands are never grouped.
- [ ] **Run** `cargo test -p oc-gui tool_ consecutive` one filter at a time. Expect failures.
- [ ] **Implement.** Each line expands to its full input and output. Failures start expanded. Ctrl+O shows everything in full.
- [ ] **Message actions:** Copy on every reply and code block; Retry on the last reply only, and only when it ran no tools, so nothing repeats.
- [ ] **Run the gates and commit:** `feat(gui): summarize tool activity`

### Task 25: Questions, task lists and plan approval

**Gap:** `ask_user`, `todo_write` and `exit_plan_mode` exist only in the web engine, so desktop Plan mode can't hand over a plan.

**Files:** Modify `oc-core/src/tools.rs`, `agent.rs`, `oc-gui/src/engine.rs`, `logic.rs`, `views.rs`; the ledger in `docs/rust-desktop-plan.md`.

**Produces:**
```rust
pub enum Question { Choice { question: String, options: Vec<String> }, Plan { markdown: String } }
pub type AskCb = Arc<dyn Fn(Question) -> BoxFuture<Option<String>> + Send + Sync>; // None = dismissed
// Prepared gains `ask: Option<AskCb>`; the three tools are offered only when it is Some
```

- [ ] **Write the failing tests:** `ask_user_returns_the_answer`; `dismissed_question_continues`; `headless_offers_no_question_tools`; `approved_plan_allows_writes_in_the_same_turn`; `rejected_plan_stays_read_only`; `todo_counts` returns `Task list updated (1/3 done).`
- [ ] **Run** `cargo test -p oc-core ask_user question plan todo` one filter at a time. Expect failures.
- [ ] **Implement** with the tool descriptions, schemas and answer texts in `lib/tools.ts` and `app/page.tsx`. Approving a plan switches the mode to Auto for the rest of the turn and saves it, as on the web. Protected writes still ask.
- [ ] **UI:** question card with option buttons and a free-text field; plan card with **Approve and start** and **Keep planning**; a collapsible task list above the composer.
- [ ] **Run the gates and commit:** `feat: questions, tasks and plans on desktop`

---

## Phase 6: Parallel sessions

### Task 26: Engine runs several chats

**Files:** Modify `oc-gui/src/engine.rs`, `logic.rs`.

**Consumes:** `with_workspace` (Task 3), `TurnRec` (Task 1), `TurnSlot` (Task 2).

**Produces:** `Cmd::Cancel { chat_id: String }`; `Marked { chat_id: Option<String>, turn: u64, ev: Ev }`; the supervisor holds `HashMap<String, TurnSlot>`; `pub const MAX_RUNNING: usize = 4`.

- [ ] **Write the failing tests:** `two_chats_run_together` (both requests open at once); `cancel_stops_only_one`; `parallel_chats_write_to_their_own_folders`; `fifth_chat_waits` (starts when one finishes); `same_chat_never_runs_twice`.
- [ ] **Run** `cargo test -p oc-gui chats chat_` one filter at a time. Expect failures.
- [ ] **Implement.** Raise the worker count to 4. Tool and hook calls that block must use `spawn_blocking`, or one long command would stall the others; pass the folder in explicitly.
- [ ] **Check shared state:** MCP connections, background jobs, memory and once-per-chat hooks all tolerate overlapping turns. Add a test for any that needed a lock.
- [ ] **Run the gates and commit:** `feat(gui): run chats in parallel`

### Task 27: Sessions in the UI

**Files:** Create `oc-gui/src/session.rs`. Modify `app.rs`, `sidebar.rs`, `views.rs`, `shell.rs`.

**Produces:** `pub struct Session` holding what is per chat today: id, title, messages, composer draft, attachments, queue, recall, pending approval, meter, changes, error and note. `App` holds `sessions: HashMap<String, Session>` and `active: String`. `pub enum SessionStatus { Idle, Working, NeedsYou, Finished }`; `Session::status(&self, active: bool) -> SessionStatus`.

- [ ] **Write the failing tests:** `event_goes_to_its_own_session`; `switching_keeps_draft_and_queue`; `status_matrix` (a pending approval or question beats Working; Finished clears when opened).
- [ ] **Run** `cargo test -p oc-gui session`. Expect compile failure.
- [ ] **Move the fields first** with no behavior change, as its own commit. Then stop `new_chat` and `open_chat` from calling `stop()`.
- [ ] **Sidebar:** a status icon with a text label per row. A row that needs an answer is never hidden by a collapsed group.
- [ ] **Same folder twice:** show `Another chat is working in this folder.` above the composer. Sending is still allowed.
- [ ] **Closing the window with replies running** asks: `2 chats are still working. Stop them and quit?`
- [ ] **Deleting a running chat** stops it first, and a late save must not bring it back. Add test `deleted_chat_stays_deleted`.
- [ ] **Drop idle sessions** without a draft from memory after they have been saved.
- [ ] **Run the gates and commit:** `feat(gui): parallel sessions`

---

## Before each release

- [ ] All gates pass, and `smoke.ps1` passes (from Phase 3 on).
- [ ] Install over the previous version, open an old chat, and send a message with a real provider.
- [ ] Open the same data folder in the web version: chats, settings and schedules still load.
- [ ] Update `README.md`, `CLAUDE.md` and the ledger in `docs/rust-desktop-plan.md`.

## Decisions only you can make

1. **Code signing.** Without a certificate, Windows may warn people about Setup. It needs a purchased certificate added as the two repository secrets named in `release.yml`. It doesn't block any task.
2. **The name.** "Claude" is Anthropic's brand, so check whether you can keep "OpenClaude" before promoting it widely. A rename is cheapest before Phase 3, which sets the program name, shortcut and startup entry.
3. **Update check.** Task 15 contacts GitHub once a day by default, with a setting to turn it off. Say so if you'd rather have it off by default.
