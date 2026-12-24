# After 0.5.0: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Finish what 0.5.0 left out: speed with long chats, the known bugs, reviewing changes as diffs, several chats at once, and a signed Setup.

**Architecture:** Same native Rust app. Bugs and speed come first because the later work builds on the same code. Parallel chats come last because they move most of `App`'s fields.

**Tech stack:** Rust 2021, eframe/egui 0.38, tokio, NSIS. TypeScript only where a shared file format or behaviour changes.

**Spec:** Tasks 22-27 of `docs/desktop-overhaul-plan.md` hold the full steps, signatures and tests for Releases 0.7.0 and 0.8.0; this file orders them and lists what changed since they were written. New tasks are written out here and numbered from 30.

**Status:** Tasks 22-27 and 31-37 are implemented and ship together as 0.5.0 (owner's decision, 2026-12-24), as are the repository parts of Task 38 that need no approval: the README sections and the version details on the program and Setup. Still open: Task 30 (a person trying the app on Windows), and in Task 38 the SignPath application and the workflow change that follows it.

## Releases

| Release | Branch | Tasks | What people get |
|---|---|---|---|
| 0.5.0 check | none | 30 | Certainty that the published app works on a real PC |
| 0.6.0 Solid | `release/0.6.0` | 31-37 | Smooth long chats, no lost text, guided first start |
| 0.7.0 Review | `release/0.7.0` | 22-25 | Diffs before approving, a changes panel, a working Plan mode |
| 0.8.0 Parallel | `release/0.8.0` | 26-27 | Up to four chats working at once |
| Signing | `chore/signing` | 38 | No "unknown publisher" once approved; runs beside the others |

Each release is one branch and one pull request, checked by CI, then published with a tag.

## Global constraints

- The invariants in `CLAUDE.md` hold, above all: every path goes through `jail`, protected writes always ask, unreadable settings are never overwritten, tools never run twice.
- Test first: watch each test fail before writing the code.
- Gates: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`; and `npm run typecheck`, `npm run lint`, `npm test` when `lib/` or `app/` changes.
- Never put work on the UI thread that reads files or waits.
- Colours and shared widgets come from `theme.rs`. New UI is checked in light, dark and at 760x520.

## Review focus

- A chat with 1,000 messages, or one message of 1 MB.
- A file changed on disk between asking for approval and pressing Allow (Task 22).
- Quitting, deleting a chat, or losing the network in the middle of a reply.
- Two chats writing to the same file (Task 27).
- Data written by 0.4.2 and by the web version.

---

## Release 0.5.0 check

### Task 30: Try the published Setup on Windows

CI installs Setup with a stand-in window; the real app has not been seen on Windows. This takes a person about ten minutes.

- [ ] Leave the old version open with **Start OpenClaude when I sign in** on, then run Setup. It offers to close the app, then installs.
- [ ] Repeat with the app hidden to the tray. Setup must still close it.
- [ ] The app opens with old chats, keys and settings. `/init` appears when typing `/`.
- [ ] Text is Segoe UI, replies are Georgia, and nothing is cut off at 125% and 150% display scaling.
- [ ] Light and dark both look right, including the window's title bar.
- [ ] Send a message with a real provider, approve a command, then press Stop.
- [ ] Anything wrong becomes an issue, and is fixed in 0.5.1 before starting 0.6.0.

---

## Release 0.6.0: Solid

### Task 31: Long chats stay smooth (#132)

**Measured on 500 chats of 200 messages (77 MB), release build, on the cloud machine:** listing them takes 47 ms, down from 297 ms in 0.4.2. It still runs on the UI thread, after every reply. The transcript lays out every message on every frame.

**Files:** Modify `oc-gui/src/views.rs`, `app.rs`, `logic.rs`. Create `oc-gui/src/transcript.rs`.

**Produces:**
```rust
// transcript.rs
pub struct Heights { width: f32, by_id: HashMap<String, (u64, f32)> } // content hash, height
impl Heights {
    pub fn get(&mut self, id: &str, hash: u64, width: f32) -> Option<f32>; // clears itself when width changes
    pub fn set(&mut self, id: &str, hash: u64, height: f32);
}
pub fn visible(heights: &[Option<f32>], top: f32, bottom: f32) -> std::ops::Range<usize>; // unknown heights count as visible
```

- [ ] **Failing tests:** `heights_forget_on_resize`; `changed_text_is_measured_again`; `visible_range_matrix` (top, middle, bottom, empty chat, unknown heights are always drawn).
- [ ] **Implement.** Draw messages in range plus one screen either side; reserve the stored height for the rest. The last message is always drawn, so a streaming reply never uses an old height.
- [ ] **Load the chat list on a background thread** through the existing `Bg` channel. The newest result wins; a refresh asked for while one runs starts one more afterwards.
- [ ] **Failing test** `refresh_runs_once_more`: three requests during a load cause exactly one further load.
- [ ] **Measure** frame time for a 1,000-message chat before and after with `puffin` or a timer around `render`; put both numbers in the pull request. Target: under 16 ms while scrolling, on the user's PC.
- [ ] **Check** that selecting text, opening a tool card and sticking to the bottom still work across skipped messages.
- [ ] **Commit:** `perf(gui): draw only visible messages, list chats in the background`

### Task 32: Quitting keeps the text already received (#136)

**Files:** Modify `oc-gui/src/engine.rs`, `app.rs`, `views.rs`.

**Produces:** `Cmd::Shutdown { done: std::sync::mpsc::Sender<()> }`.

- [ ] **Failing test** `quit_during_reply_saves_partial_text`: stream two words, send `Shutdown`, and find both in the saved chat, once.
- [ ] **Implement** with the path Stop already uses (`LiveTurn`), then answer on `done`. `eframe::App::on_exit` waits at most 2 seconds. This also covers Setup closing the app.
- [ ] **Save streaming text every 5 seconds** too, so a crash or power cut loses little. Failing test: `long_reply_is_saved_while_streaming`.
- [ ] **Commit:** `fix(gui): keep a partial reply when the app closes`

### Task 33: Stop really stops (#137, #138)

**Files:** Modify `oc-gui/src/app.rs`, `logic.rs`, `composer.rs`, `oc-core/src/jobs.rs`, `tools.rs`.

- [ ] **Queue. Failing test** `stop_pauses_the_queue`: after Stop, queued messages stay listed and are not sent. The queue then shows **Send now**; sending a new message also resumes it.
- [ ] **Child processes. First reproduce it** on Windows with `start /b ping -n 60 127.0.0.1`. If it can't be reproduced, close #138 with the evidence and skip the rest of this step.
- [ ] **Failing test (Windows)** `stop_ends_grandchildren`; the Linux twin uses `sh -c 'sleep 60 &'`.
- [ ] **Implement** with a Windows job object that kills its processes on close (`windows-sys`: `CreateJobObjectW`, `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), and a process group elsewhere. Background jobs keep running, because outliving the reply is their purpose.
- [ ] **Commit:** `fix: Stop ends child processes and pauses queued messages`

### Task 34: Clear messages about restored settings (#134, #135)

**Files:** Modify `oc-core/src/config.rs`, `oc-gui/src/app.rs`, `lib/config.ts`, `app/api/config/route.ts`, `app/page.tsx`, `scripts/check-config.ts`.

**Produces:** `pub fn load_noting() -> Result<(Config, Option<PathBuf>), ConfigError>`; the path is the damaged copy when the backup was used.

- [ ] **Failing tests:** `restored_settings_are_reported` (both engines); `reset_rechecks_the_file`: a file that reads fine by the time the button is pressed is loaded, not put aside.
- [ ] **Implement** the notice `Your settings file was damaged, so the last good copy was restored. The damaged file is kept as <name>.` It shows once per damaged file.
- [ ] **Never write over an earlier damaged copy** in Rust, as the web version already does since 0.5.0.
- [ ] **Commit:** `fix: say when settings were restored, and re-check before starting over`

### Task 35: A schedule runs once (#139)

**Files:** Modify `oc-core/src/schedule.rs`, `lib/schedule.ts`, `scripts/check-schedule.ts`; the ledger in `docs/rust-desktop-plan.md`.

- [ ] **Failing tests:** `two_runners_claim_once` (two claims for the same schedule and minute: one wins), in both engines; `stale_claim_expires`.
- [ ] **Implement** by creating `<data dir>/schedule-claims/<schedule id>-<minute>` with "fail if it exists" before running. Claims older than a day are deleted. Both engines must use the same file name, so assert it in both tests.
- [ ] **Commit:** `fix: web and desktop never run the same schedule twice`

### Task 36: Guided first start

**Files:** Create `oc-gui/src/onboarding.rs`. Modify `views.rs`, `settings.rs`, `logic.rs`.

Task 20 of the overhaul plan has the steps, `SetupStep` and the `setup_step_order` test. The settings layout from that task is done; what remains is folder, then key, then model, one screen at a time.

- [ ] **Added since:** a local provider needs no key and is offered first when its server answers.
- [ ] **MCP variables and headers** become name and value rows with Show/Hide, as planned there.
- [ ] **Commit:** `feat(gui): guided first start`

### Task 37: Remaining shortcuts

Task 21 of the overhaul plan has the table and tests. `Ctrl+N`, `Ctrl+K`, `Ctrl+B`, `Ctrl+,` and `Esc` work since 0.5.0, handled in `App::shortcuts`.

- [ ] **Move them into** one `SHORTCUTS` list, and add the missing ones: `Ctrl+Tab`, `Ctrl+Shift+M/I/E` and `Ctrl+/`, whose list is built from the same table.
- [ ] **Failing test** `esc_closes_menus_before_stopping`, to pin what 0.5.0 does.
- [ ] **Commit:** `feat(gui): shortcut list`

---

## Release 0.7.0: Review

Follow Tasks 22-25 of the overhaul plan, in order, with these changes:

- **Task 22, diffs in approvals.** The card is `App::approval_card` in `views.rs`, and colours come from `theme::pal`. Add test `changed_since_approval`: if the file changed after the diff was shown, the write is refused and the model is told to read it again, so nobody approves one thing and gets another.
- **Task 23, changes panel.** The `+12 -1` chip goes at the right of the title row. At widths under 1,000 px the panel covers the chat instead of squeezing it.
- **Task 24, readable activity.** `logic::tool_title` already gives `Read x`, `Ran x`, `Edited x`, and Copy exists on the last reply. What remains is grouping reads, opening failures by default, the full-detail switch and Retry. Refused, failed and stopped tools all say `Not completed` today, because `ToolUi` has only `Running`, `Done` and `Denied`: tell them apart, in the saved chat too, without breaking chats already saved.
- **Task 25, plan approval (#133).** Unchanged, and the most valuable part: until it lands, Plan mode on desktop can only look, not hand over a plan.

## Release 0.8.0: Parallel chats

Follow Tasks 26-27 of the overhaul plan, with these changes:

- **More per-chat fields exist now:** `window_caps`, `folder_problem`, `chat_workspace`, `md_caches`, `live_used`, `renaming`'s target and Task 31's `Heights` move into `Session` as well. The compiler finds them once `App` no longer has them.
- **Events are already tagged** with a turn number (`Tagged`), and `0` means global. Add the chat id beside it.
- **`Cmd::Shutdown`** from Task 32 must save every running chat, still within its 2 seconds.
- **The status** sits in the sidebar row where the time used to be: a spinner for working, an accent dot for needs you, a plain dot for finished.
- **Risk:** this is the largest change left. Land "move the fields, no behaviour change" as its own commit with every test green before any chat runs beside another.

---

## Task 38: Signed Setup (#24)

**The current route won't work for a new certificate.** `release.yml` expects an exportable `.pfx` file in a repository secret. Publicly trusted certificates issued today keep the private key on hardware or in a signing service, so there is no such file to upload.

| Option | Cost | Fits? |
|---|---|---|
| **SignPath Foundation** (recommended) | Free for open source | Yes: MIT project with public CI builds. Windows shows "SignPath Foundation" as the publisher. Approval isn't guaranteed. |
| Microsoft Artifact Signing | Monthly fee | Not for an individual here: individuals must be in the US or Canada. |
| Certificate from a certificate authority | Yearly fee, plus identity checks | Yes, with a cloud-held key |

Sources: https://signpath.org/terms and https://learn.microsoft.com/azure/artifact-signing/quickstart, read 2026-12-24. Check both again before applying.

**Only the owner can do:**
- [ ] Turn on two-factor sign-in for GitHub and SignPath.
- [ ] Apply at https://signpath.org after 0.5.0 is published; they want the app already released in the form to be signed.
- [ ] Approve each release in SignPath once accepted. Every release needs a manual approval.

**In the repository:**
- [ ] Add **Code signing policy** and **Privacy** sections to `README.md`: who can approve releases, that messages go to the provider the user chose, and that the app asks GitHub for the latest version once a day unless turned off.
- [ ] Set product name and version on `OpenClaude.exe` and Setup from `package.json`. Test in `smoke.ps1`: `(Get-Item $exe).VersionInfo.ProductVersion` equals the released version.
- [ ] Replace the `.pfx` steps in `release.yml` with SignPath's GitHub action: upload, wait for approval, download, then run `smoke.ps1` on the signed file.
- [ ] Assert in `smoke.ps1` that `Get-AuthenticodeSignature` is `Valid` when signing is on.
- [ ] Until approval, releases stay unsigned and the README keeps its note.

A signature names the publisher. SmartScreen may still warn until the downloads have built up a reputation.

---

## Before each release

- [ ] All gates and `smoke.ps1` pass.
- [ ] One independent review of the whole branch; important findings fixed with a test each.
- [ ] Install over the previous version, open an old chat, and send a message with a real provider.
- [ ] Open the same data folder in the web version.
- [ ] Update `README.md`, `CLAUDE.md`, the ledger and the status line above.

## Decisions for the owner

1. **Order.** Plan mode (0.7.0) can move ahead of 0.6.0 if handing over plans matters more than speed and the bug fixes.
2. **Stop and the queue (Task 33).** Planned: Stop pauses queued messages. The alternative is to keep sending the next one.
3. **Signing.** Whether "SignPath Foundation" as the publisher name is acceptable.
