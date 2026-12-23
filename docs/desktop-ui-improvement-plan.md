# Desktop UI Improvement Plan — OpenClaude (oc-gui / egui)

**Status:** Draft — for user review  
**Scope:** Rust desktop GUI (`rust/crates/oc-gui/`)  
**Not in scope:** Web/npx Next.js frontend (`app/`, `lib/`) — left untouched per the desktop plan decision.

---

## 1. Current State Assessment

The desktop GUI is functionally complete (chat, settings, schedules, memory, MCP, plugins, tray, autostart) but feels utilitarian. Key observations from reading the code:

| Area | Current state | Gap |
|------|--------------|-----|
| **Layout** | Settings takes over the whole screen (`CentralPanel`); chat/schedules/memory are full-view swaps | No side-drawer or split-pane feel; context loss when opening settings |
| **Visual hierarchy** | egui defaults; flat frames, basic banners | No elevated cards, subtle separators, or visual weight for primary actions |
| **Interactions** | TextEdit fields, small buttons, checkboxes | No drag-to-reorder, inline edit, tooltips, hover states, or keyboard shortcuts |
| **Error/empty states** | Plain `Label::new("…").weak()` | No illustrated empty states, retry actions, or dismissible toasts |
| **Composer** | Single text input + send | No slash-menu discoverability preview, no file attachment indicator, no reply/quote |
| **Settings forms** | Raw JSON text input for MCP env/headers; masked password fields | No schema-guided editing, no "show/hide password" toggle, no inline validation |
| **Theming** | Follows egui default / system | No manual light/dark toggle, no accent color customization |
| **Polish** | Functional but spartan | No spinners for long actions beyond busy-repaint, no progress for installs, no "first run" onboarding |

---

## 2. Improvement Themes

### A. UI Feel (visual polish + interaction quality)
1. **Settings as a side drawer** instead of full-screen swap — keeps chat visible in background, reduces context loss.
2. **Visual hierarchy** — card-like frames for message groups, elevated primary buttons, subtle dividers between sections.
3. **Empty & error states** — illustrated empty states for schedules/memory/chat-history; retry buttons; dismissible toast banners.
4. **Interactions** — hover states on buttons, tooltips on icon buttons, keyboard shortcuts (Ctrl+N new chat, Ctrl+, settings, Ctrl+K search, Esc to close), drag-to-reorder provider keys.
5. **Theming** — manual light/dark/system toggle persisted in config; accent color from config.
6. **Loading/progress** — spinners for plugin installs, MCP reconnect, memory search; progress bars where applicable.

### B. Functionalities (new capabilities)
1. **Search in chat history** — fuzzy/full-text search across messages in the sidebar.
2. **Chat export** — export current chat to markdown/text.
3. **Recent workspaces / quick switcher** — dropdown in the top bar or workspace gate to switch `~/.openclaude` workspaces without restarting.
4. **Slash-command discoverability** — inline slash-menu preview in the composer as you type `/`.
5. **Schema-guided MCP env/headers** — key/value editor instead of raw JSON text, with show/hide for secret values.
6. **Message actions** — copy, regenerate, thumbs up/down (feedback stored locally).
7. **First-run onboarding** — workspace picker + provider key setup flow on launch when no config exists.

---

## 3. Proposed Phases

| Phase | Focus | Rough effort | Dependencies |
|-------|-------|-------------|--------------|
| **P1 — Polish the shell** | Settings drawer, theming toggle, empty/error states, keyboard shortcuts, toast banners | ~1 week | None |
| **P2 — Composer & chat UX** | Slash-menu preview, message actions (copy/regenerate/feedback), composer improvements | ~1 week | P1 |
| **P3 — Settings forms** | Key/value MCP env/headers editor, password reveal, inline validation, provider key reorder | ~1 week | P1 |
| **P4 — New capabilities** | Chat search, chat export, workspace switcher, first-run onboarding | ~1–2 weeks | P1–P3 |

Each phase ends with: `cargo test --workspace`, `cargo build --release`, and a quick manual smoke test of the GUI.

---

## 4. Success Criteria (per phase)

- **P1:** Settings opens as a drawer; light/dark toggle persists across restarts; empty schedules/memory show guided CTAs; keyboard shortcuts work; toasts dismiss.
- **P2:** Typing `/` in composer shows a command menu; every assistant message has copy/regenerate/feedback buttons; regenerated messages replace the previous turn.
- **P3:** MCP env/headers use a key/value grid (not raw JSON); secret fields have reveal toggle; invalid config shows inline error before save.
- **P4:** Search filters chat messages in the sidebar; export writes a `.md` file; workspace switcher changes data dir without restart; first-run shows onboarding when no `config.json` exists.

---

## 5. Next Step

Please review this plan and tell me:
1. **Which phase(s) to start with** (or reorder/prioritize differently).
2. **Any functionalities I missed** that you'd want in the desktop app.
3. **Whether you want the web frontend (`app/`) included** in this effort or kept strictly separate.
4. **Your preferred cadence** — implement one phase at a time with your review between phases, or batch multiple phases?

Once you give the go-ahead, I'll start with Phase P1 and iterate.