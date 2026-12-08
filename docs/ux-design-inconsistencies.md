# UX Design-Inconsistency Audit — OpenClaude (issue #59)

Planning-phase deliverable: a catalog of UI/UX design inconsistencies across the design engine (`app/globals.css`) and the five UI files (`app/page.tsx`, `app/Settings.tsx`, `app/ContextMeter.tsx`, `app/Menu.tsx`, `app/layout.tsx`), each with `file:line` references and a proposed fix.

**The original catalog (sections 1–7 below) makes no code changes.** Implementation landed separately in PRs #64–#66; section 8 verifies the checklist against the current tree and records the two small follow-up fixes made with it.

## Scope

| File | Role |
|---|---|
| `app/globals.css` | Design tokens + component CSS |
| `app/page.tsx` | Chat UI, composer, artifacts, sidebar |
| `app/Settings.tsx` | Settings tabs (incl. MCP tab) |
| `app/ContextMeter.tsx` | Context-meter chip + popover |
| `app/Menu.tsx` | Drop-down menu component |
| `app/layout.tsx` | Fonts, layout shell |

---

## 1. Design tokens that exist (globals.css)

Color and component tokens are defined and partly used:

| Token(s) | Line | Notes |
|---|---|---|
| `--bg, --panel, --raise, --text, --muted, --border, --border-strong, --accent, --ok, --warn, --err` | L1 (dark override L2) | Core palette |
| `.primary` (accent-filled button) | L11 | Primary actions |
| `.iconbtn`, `.iconbtn.send`, `.iconbtn.ghost`, `.iconbtn.live` | L89-91, L126-128 | Icon buttons |
| `.chip` | L130-132 | Pill chip; hardcodes `max-width:260px` |
| `--ctx-1`..`--ctx-6` | L186 (dark override L187) | Context-meter part colors |

## 2. Not tokenized: spacing, radius, type scale

No `--space-*`, `--radius-*`, or font-size tokens exist. Every spacing, border-radius, and font-size is hardcoded, so changing density requires dozens of edits:

- **padding/gap**: globals.css L4 (line-height 1.6), L5 (`6px 10px`), L15 (`12px`, gap `4px`), L18 (`7px 8px`), L44 (`24px 12px`), L47 (`calc(50% - 360px)`), L55-57 (`24px`/`20px`, gap `14px`), L60 (`8px 14px`, radius `14px`), L64 (`10px 12px`, radius `8px`), L85 (`8px … 18px`), L86 (`10px 12px`, radius `16px`), L130 (`3px 8px`), L135 (`4px`), L154-156 (`4px` padding), L167 (`5px` padding), L171 (`7px 10px`), L185-213 (context-meter block), etc.
- **border-radius**: `8px`, `10px`, `14px`, `16px`, `6px`, `4px`, `3px`, `12px` scattered through globals.css and repeated inline in Settings.tsx (L266, L353 `borderRadius: '6px'`).
- **font-size**: `11px`–`28px` scattered (globals.css L4 `14px`, L8 `12px`, L16 `19px`, L60 `14px`, L62 `15.5px`, L64 `13px`, L88 `12px`, L126 `13px`, L130 `13px`, L154 `12.5px`, L170 `12px`, L171 `14px`, L188-208 context block, etc.).

**Proposed fix:** Add `--space-1`..`--space-6`, `--radius-sm/md/lg`, and a type scale (`--text-sm/base/lg`) to the `:root` in globals.css, then replace hardcoded values with `var(...)`.

## 3. Inline styles mixed with CSS classes

Inline `style={{...}}` duplicates or contradicts the CSS class system:

### app/page.tsx
- **L414**: `style={{ gridTemplateColumns: ... }}` on `.shell` — dynamic column widths (driven by `artW` state). Justified by dynamic state, but still an inline layout override of `.shell`'s grid.
- **L541**: `style={{ padding: '4px 10px' }}` — slashmenu header row.
- **L553**: `style={{ padding: '6px 10px' }}` — empty-state row in slashmenu.
- **L595, L600, L610**: `style={{ flex: 1 }}` — layout spacers (×3).
- **L500**: `className={j === 0 ? 'primary' : ''}` — conditional class built inline instead of a stable variant class.

### app/Settings.tsx
- **L133**: `style={{ position: 'relative' }}` — provider search row.
- **L134**: `style={{ position: 'absolute', left: 10 }}` — Search icon.
- **L135**: `style={{ flex: 1, paddingLeft: 32 }}` — search input.
- **L152**: `style={{ width: 44 }}` — "Key N" label.
- **L154, L157**: `style={{ flex: 1 }}` — password inputs (×2).
- **L266**: Import button fully inline (`padding: '4px 8px'`, `fontSize: '12px'`, `border: '1px solid var(--border)'`, `background: 'var(--raise)'`, `borderRadius: '6px'`, `cursor: 'pointer'`) — reinvents button styling instead of reusing `.primary`/`.iconbtn`.
- **L315-318**: "Start disabled" label inline (`display/gap/fontSize/color/whiteSpace`) + checkbox `style={{ accentColor: 'var(--accent)' }}`.
- **L353-358**: Reconnect button fully inline (`padding: '4px 8px'`, `fontSize: '12px'`, `border`, `background: 'var(--raise)'`, `borderRadius: '6px'`) + inline spinner `style={{ width: 12, height: 12, display: 'inline-block', verticalAlign: 'middle' }}` (L358).

### app/ContextMeter.tsx
- **L57**: `style={{ width: ..., background: r.color }}` — bar segment: inline color (token value) + computed width.
- **L60**: `style={{ background: r.color }}` — swatch dot: inline color.
- **L67**: `style={{ flex: 1 }}` — summary row spacer.

### app/Menu.tsx / app/layout.tsx
- Clean: class-based throughout, no inline styles. Reference implementation for how the rest should look.

**Proposed fix:** Move each inline style into a CSS class in globals.css (e.g. `.ctx-bar-seg`, `.ctx-sw` already exists, `.flex-1`, `.search-row`, `.provider-import`, `.reconnect-btn`) and remove the `style={{}}` props. Keep dynamic values (page.tsx L414 `gridTemplateColumns`) as CSS variables set inline only where truly state-driven.

## 4. Button styling is inconsistent

Three unrelated button "kinds" are used interchangeably with no clear hierarchy:

- `.primary` — accent fill: page.tsx L486 (Allow), L500 (conditional); Settings.tsx L194 (Save), L265 (Add server), L321 (Save).
- `.iconbtn` / `.iconbtn.ghost` / `.iconbtn.send` / `.iconbtn.live` — icon buttons: page.tsx L417, L421, L426, L445, L596, L601, L603-604, L648-655; Settings.tsx L32, L159-161, L267, L322, L358, L442, L457-458.
- `.chip` used as a button — page.tsx L609, L619, L625; Settings.tsx L336.

Classless (unstyled) buttons:
- **page.tsx L487**: Deny — no class at all, sits next to `.primary` Allow (L486).
- **page.tsx L555**: resume-list button — no class.
- **Settings.tsx L166**: Remove provider; **L177**: Add provider — no class. (L477 form "Add" button also classless.)

**Proposed fix:** Define one button scale in globals.css (`.btn` / `.btn-primary` / `.btn-danger` / `.btn-icon` / `.btn-ghost`), give Deny (page.tsx L487) a distinct class, and give the classless buttons (page.tsx L555, Settings.tsx L166/L177/L477) classes. Reserve `.chip` for non-interactive labels.

## 5. Split `:root` block

globals.css defines `--bg…--err` in `:root` at L1, then `--ctx-1…--ctx-6` in a second `:root` at L186. Functionally fine, but tokens are split across two blocks ~170 lines apart.

**Proposed fix:** Merge the `--ctx-*` declarations into the L1 `:root` block, or consolidate both into a single `/* design tokens */` section at the top of the file.

## 6. "UI/UX promax" — unresolved reference

Issue #59 mentions a "UI/UX promax" but nothing by that name exists in the repo (no matching file, token, or component). Likely an external design spec not yet checked in.

**Proposed fix:** Clarify whether "promax" refers to an external design file; if so, add it to the repo (or a pointer to it) and align the token catalog to it; otherwise drop the reference from the issue.

**Re-verified 2026-12-09:** `git grep -in promax` on the current tree matches only this document. No file, token, component, or comment by that name exists. Treat as unresolvable external jargon until the issue author confirms; not a repo defect.

## 7. What's consistent (intentional exceptions)

- ContextMeter.tsx L5-12: `ROWS` correctly uses `var(--ctx-N)` tokens for part colors.
- Context meter ring/track/fill (globals.css L188-195) use token colors consistently.
- `.ctx-chip.warn`/`.ctx-chip.bad` (globals.css L189) and `.chip.warn`/`.chip.mode-plan`/`.chip.mode-auto` (L41, L132) show the intended token-driven variant pattern.
- Menu.tsx is fully class-based (`.menu-panel`, `.menu-row`, `.menu-sep`, `.menu-title`, `.menu-text`, `.menu-desc`, `.menu-icon`, `.menu-hint`, `.menu-check`, `.menu-sub`) — the cleanest reference implementation in scope.

---

## 8. Current-state verification (2026-12-09, after PRs #64–#67 and later UI work)

Sections 1–7 record the audit as of commit 55fd64c (PR #64). This section re-checks every issue-#59 checklist item against the current tree. References here are current; earlier sections' line numbers reflect the tree at 55fd64c.

| #59 checklist item | Status | Evidence |
|---|---|---|
| Clarify "UI/UX promax" | Resolved as unresolvable jargon | Re-grep matches only this doc (`docs/ux-design-inconsistencies.md` §6). No file/token/component by that name. Needs author confirmation to drop from the issue. |
| Audit design tokens in `app/globals.css` | Done — PR #64 | §1–§2 above. Tokens consolidated into one `:root` pair by PR #65 (f4b77f4); spacing scale `--space-1..4` added by PR #66 (`app/globals.css:1`). |
| Audit token usage across page/Settings/Menu/ContextMeter/layout | Done — PR #64 | §1/§3/§7 above. ContextMeter inline colors replaced with `.ctx-sw-N` classes by PR #66 (`app/globals.css:189-194`); only the dynamic segment width stays inline (`app/ContextMeter.tsx:63`). |
| Inline styles vs CSS classes | Mostly resolved; remainder cataloged as acceptable | PR #66 removed the fully-inline Import/Reconnect buttons from Settings (old §3, Settings.tsx L266/L353-358). Remaining inline styles are dynamic or one-off: `app/page.tsx:466` (grid columns driven by `artW` state), `app/page.tsx:604-606` (slashmenu paddings), `style={{ flex: 1 }}` spacers (`app/page.tsx:659,669`; `app/ContextMeter.tsx:73`; `app/Settings.tsx:172,175,194,408,412,423,439,443,528`), `app/Settings.tsx:151-153` (positioned search icon). None duplicates an existing class; converting them was judged churn, not a fix. |
| Spacing and button inconsistencies | Mostly resolved; button hierarchy deferred | PR #66: gaps in `.row`/`.setsec`/`.field`/`.menu-row`/`.dropup button` now use `var(--space-*)` (`app/globals.css:10,51,53,163,174`); `--space-4` was defined but unused — now applied at its exact `16px` sites (`app/globals.css:39,49`). Checkbox accent color: three inline `accentColor` props removed from `app/Settings.tsx` in favor of one `input[type=checkbox]` rule (`app/globals.css:7`), which also fixes the previously unstyled plugin "Enabled" checkbox (`app/Settings.tsx:493`). The proposed `.btn` scale (§4) is a visual redesign → new issue. |
| Catalog with file:line references | Done — PR #64 | This document (`docs/ux-design-inconsistencies.md`). Sections 1–7 keep original refs; §8 carries current refs. |

Post-audit UI work (message queue #68, up-arrow recall #50, context banner #49, permission rules #75, plugin agents #78) checked: it follows the class/token patterns (e.g. `.ctx-banner` at `app/globals.css:225`); no new fully-inline styles beyond the spacer pattern above.

### Small fixes included with this verification

1. **`--space-4` defined but unused** → applied at the three exact `16px` sites (`.rowmenu button` gap, `.setclose` top/right). Zero visual change.
2. **Checkbox accent color inconsistent** → one `input[type=checkbox] { accent-color:var(--accent) }` rule (`app/globals.css:7`), three inline `style={{ accentColor }}` props deleted from `app/Settings.tsx`. Only visible change: the plugin "Enabled" checkbox (`app/Settings.tsx:493`) now matches the others.

### What remains (candidates for follow-up issues; not blockers for #59)

- Button hierarchy: a `.btn`/`.btn-danger` scale and classes for classless buttons (§4) — visual redesign.
- Radius and type scale: `--radius-*` and font-size tokens still don't exist (§2); most spacing values are hardcoded beyond `--space-1..4`.
- `#5b8def` hardcoded in `.status .spin` (`app/globals.css:137`) — no palette token fits; needs a design decision.
- "UI/UX promax": confirm with the issue author whether an external spec exists (§6).
