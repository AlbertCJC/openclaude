# OpenClaude

A Claude-style assistant that works with any OpenAI-compatible model, including free ones. It can read and edit files in your workspace, run commands, search the web and build live HTML artifacts, asking before it changes anything.

![OpenClaude](docs/screenshot.png)

## 1. Install

**[Download OpenClaude for Windows](https://github.com/AlbertCJC/openclaude/releases/latest/download/OpenClaude-Setup.exe)** and run it. That one file is everything: the app, its built-in skills, a Start menu shortcut and an uninstaller. It needs no administrator rights and no Node.js.

To update, run the newest Setup over the old one; your chats, keys and settings stay. If OpenClaude is open, Setup asks it to close first. Windows may warn that the publisher is unknown, because Setup isn't signed yet: choose **More info → Run anyway**.

Rather use PowerShell? This downloads and installs the same file:

```powershell
irm https://raw.githubusercontent.com/AlbertCJC/openclaude/main/install.ps1 | iex
```

## 2. Add an API key

1. Open **Settings** in the sidebar → **Providers & keys**.
2. Open a provider, click **Add key**, paste the key and save. Free keys: [OpenRouter](https://openrouter.ai/keys), [Groq](https://console.groq.com/keys), [Google AI Studio](https://aistudio.google.com/apikey), [NVIDIA NIM](https://build.nvidia.com/settings/api-keys).
3. Pick a model in the message box, for example `groq/llama-3.3-70b-versatile`.

## 3. Pick a workspace

Click the folder name in the message box and choose a folder. The assistant can only touch files inside it. In the desktop app each chat keeps the folder it was started in: reopening a chat returns to its folder, and choosing another folder starts a new chat there.
Optional: type `/init` to have it write a `CLAUDE.md` describing the project.

## 4. Chat

- Describe a task and press Enter. It will read files, run commands and edit code step by step.
- **Mode** (next to the model): *Auto* works without asking while an AI check blocks risky commands, *Manual* asks before every change, *Plan* stays read-only until it proposes a plan you approve, *Bypass permissions* runs everything unchecked (see the approval table).
- Type `/` to see all commands, such as `/model`, `/clear`, `/resume`, `/compact`, `/schedule`, `/trust` and `/help`.
- Send while it's working: messages queue (up to 5) and go out one at a time as replies finish. Press `↑` on the first line of the box (or `↓` on the last) to walk back through what you sent.
- The counter next to the send button shows how full the context window is; click it for a breakdown by part. Older messages are summarized automatically at 75%, and `/compact` summarizes them on demand. The size comes from the provider's model list; when it reports none, set it in Settings → Model. If a model still says a chat is too long, only that chat gets a smaller window.
- Instructions the model always gets (its rules, your `CLAUDE.md` files, memory file and skill list) are kept to about a quarter of the window. On small models skill descriptions are shortened first, then those files, and the chat tells you when files were cut.
- Long jobs keep going on their own: a reply gets 20 steps, then 20 more as long as its task list has open items and it completed at least one in the last round, up to 100. Approvals and questions still wait for you, and Stop ends it. When a limit ends a reply it says so; send "continue" to go on. Scheduled and command-line runs stop at 20.
- HTML pages it builds open in the **Artifacts** panel with Preview, Code, Copy and Download.

Your settings, keys and chats are stored in `%USERPROFILE%\.openclaude` (override with `OPENCLAUDE_DATA`). The web, `npx`, dev and native desktop apps all use this folder. If `%USERPROFILE%\.openclaude` does not exist yet, legacy Tauri 0.3.0 data in `%APPDATA%\OpenClaude` is copied there once (config/keys, chats, memory, schedules, plugins and skills); existing data is never overwritten.

Every save keeps the previous settings as `config.json.bak`. If `config.json` is ever damaged, the backup is restored and the damaged file is kept as `config.damaged-<time>.json`; without a usable backup the app says so and changes nothing.

## Run in the browser instead

The same assistant also runs as a local web page, on any system with [Node.js 22.13+](https://nodejs.org): `npm install -g @albertcjc/openclaude`, then in **cmd**:

```cmd
openclaude
```

It opens in your browser and keeps running in the background, so you can close the terminal. An OpenClaude icon in the system tray (you may need to click ^ to see it) has **Open OpenClaude** and **Quit**. Running `openclaude` again reopens the same server. Add `--foreground` to keep it in the terminal instead (`Ctrl+C` stops it), `--no-open` to only print the link, or run `set PORT=4000` first to pick the port. `npx @albertcjc/openclaude` runs it without installing.

## Desktop app (Rust)

The Windows app installed above is written in Rust - a native UI (`rust/` workspace: `oc-core` engine, `oc-cli` headless runner, `oc-gui` egui app) with a tray icon, single-instance behaviour and native file/confirm dialogs. It needs no Node.js and no webview. Every GitHub release has one download, `OpenClaude-Setup.exe`, which CI installs, upgrades and uninstalls before publishing. It shares the same data folder as the web server and `npx` (`%USERPROFILE%\.openclaude`, or `OPENCLAUDE_DATA`) and performs the same one-time legacy Tauri migration when that folder is absent. It follows Windows' light or dark mode, or pick one in Settings → General. Up to four chats can work at once: the sidebar shows which are working and which need you. File edits are shown as a diff before you allow them, and the `+12 -1` button lists everything a chat changed. `Ctrl+/` lists the shortcuts, such as `Ctrl+N` new chat, `Ctrl+K` search chats, `Ctrl+B` sidebar, `Ctrl+,` settings, `Ctrl+Shift+D` changed files, `Ctrl+O` tool activity in full, `Esc` stop or go back, `Ctrl+/` the rest. Once a day it asks GitHub whether a newer version is out and shows a link in the sidebar; turn that off in Settings → General. To work on it from source: `npm run desktop` runs the app via cargo, `npm run dist` builds the release exe + installer.

## Tools

The model has 24 built-in tools, plus whatever the MCP servers add:

- **Files**: `list_files`, `read_file`, `grep`, `write_file`, `edit_file`, `notebook_edit` (Jupyter cells).
- **Shell**: `bash` (foreground or background job), `bash_output`, `kill_job`, `diagnostics` (runs the project's type checker or linter).
- **Web**: `web_fetch`, `web_search`.
- **Agent**: `task` (read-only research subagent), `skill` (load a skill), `todo_write`, `ask_user`, `exit_plan_mode`, `read_output` (reopen a text that was shortened to save context).
- **Long-term memory**: `memory_save`, `memory_search`.
- **Schedules**: `schedule_create`, `schedule_list`, `schedule_delete`.
- **Output**: `create_artifact` (an HTML/SVG page in the Artifacts panel).

The writes are `write_file`, `edit_file`, `bash` and `notebook_edit`; everything else runs read-only. The table below says what asks first.

## Approval policy

What runs unattended depends on the tool and the permission mode. This table is the spec; `approvalPolicy` in `lib/agent.ts` implements it:

| Tool / case | Plan | Ask | Auto | Bypass |
|---|---|---|---|---|
| Reads and other non-writes (`read_file`, `grep`, `web_search`, `bash_output`, `memory_save`, skills) | run | run | run | run |
| `web_fetch` of a host named in your prompt | run | run | run | run |
| `web_fetch` of any other host | ask | ask | AI check | run |
| Any `web_fetch` in a headless/scheduled run | ask | ask | ask | n/a |
| `schedule_create` / `schedule_delete` | deny | ask | ask | run |
| Write covered by a loaded skill's `allowed-tools` | deny | run | run | run |
| Writes outside protected folders | deny | ask | run | run |
| Writes to protected folders (`.claude`, `.git`, `.husky`, `.vscode`) | deny | ask | ask | run |
| `bash` matching a pattern in **Allow commands** | deny | run | run | run |
| `bash` not matching | deny | ask | AI check (ask when headless) | run |
| `bash` naming the app data folder (API keys, settings) | deny | ask | ask | ask |
| `kill_job` (stops a job the agent started) | run | run | run | run |

- **AI check** (Auto): a separate call to the chat's own model reads the command or address, together with your latest messages, and answers allow or block. Allowed calls run. Blocked ones don't, and the agent is told why so it can find another way; you are not asked. If the check gives no clear answer, fails or takes over 45 seconds, you are asked as before. Each check is one extra model request, and it can be wrong: it lowers the risk, it is not a sandbox. Files the agent writes and MCP tools run in Auto without a check. Put commands you trust in **Allow commands** to skip it, and what must never run in deny rules.
- **Bypass** runs everything without asking and without a check. Only your deny and ask rules and the app data folder still apply. Commands are not confined to the project folder, so use it only on a project you have backed up. The desktop app asks you to confirm it; the browser version offers it only when started with `openclaude --allow-bypass` (under `npm run dev` or `npm start`, set `OC_ALLOW_BYPASS=1`) and otherwise treats it as Auto. Scheduled prompts never run in Bypass.
- Outside Bypass, protected writes always ask, whatever a skill's `allowed-tools` grants.
- **Deny/ask rules** (#75): `denyRules` / `askRules` in Settings → Permissions take `Tool(pattern)` entries — a bare tool name (`Bash`) matches every call, a glob pattern matches the bash command or the file path (`Read(secrets/**)`, `Bash(rm *)`, `Bash(git add:*)`); other tools match by name only. Deny beats everything else (plan mode, allow commands, skill grants, auto); ask rules force the approval prompt even in Auto and Bypass. Both are protected settings: changing them needs the desktop confirm, like Allow commands.
- MCP tools count as writes unless their server is marked *trust read-only hints* (Settings → MCP).
- In a headless run anything that would ask is denied instead.
- Known gap (#73): the "host must appear in your prompt" exfiltration guard applies to `web_fetch` only. `bash` (curl/wget) and MCP HTTP tools are not checked against your prompt — they rely on this approval table (`bash` asks outside Allow commands, or goes through the AI check in Auto; MCP tools ask as writes).

## Settings

**Settings** in the sidebar has six tabs:

- **Model** — provider, model, context-window override per model, reasoning effort, and web-search provider (Auto, Brave, Tavily, DuckDuckGo).
- **Providers & keys** — numbered API keys per provider; key 1 is used first and later ones on auth or rate-limit errors. Add a custom OpenAI-compatible provider with an id and a base URL.
- **Plugins** — browse marketplaces and install, enable or disable plugins (below).
- **MCP servers** — add, import and trust MCP servers (below).
- **Hooks** — hook commands in JSON (below).
- **Permissions** — **Allow commands** (bash prefixes that skip approval), **Deny rules** and **Ask rules** (`Tool(pattern)` syntax, see the approval table above), and **Trusted workspaces** (whose `.claude/settings.json` hooks may run). Deny and ask rules are protected settings: changing them asks for confirmation, like Allow commands.

## MCP

**Settings → MCP servers** connects Model Context Protocol servers:

- **Add** a server by command (`npx …`) or URL. Presets prefill **Filesystem**, **GitHub**, **Fetch** and **Memory** (secrets left blank for you to fill in). **Import** pulls servers from `~/.claude.json` and `./.mcp.json`; **Refresh** re-checks status, and `/mcp` prints it in chat.
- A server's tools count as writes and ask for approval — unless you tick **trust read-only hints** on that server, which lets it skip write approval for tools it declares read-only. Only for servers you trust.

## Hooks

**Settings → Hooks** holds JSON in Claude Code's `settings.json` "hooks" format. Events: `PreToolUse`, `PostToolUse`, `UserPromptSubmit`, `Stop`, `SessionStart`, `PreCompact`. A hook's stdout is added to the context and exit code 2 blocks the action; set `async: true` to run it in the background, where it never blocks the turn or feeds context.

Hooks from a workspace's `.claude/settings.json` run only in **trusted workspaces** — type `/trust` in a chat to trust the current folder (they're listed under Settings → Permissions). Plugin hooks load with the plugin. Claude Code `if` conditions aren't supported yet and are skipped with a warning.

## Schedules

`schedule_create` registers a cron prompt — just ask in chat, e.g. "every weekday at 9, summarize the git log"; `/schedule` lists them, including runs missed while the app was closed. When a cron fires, OpenClaude runs it headless in the folder it was created in (if that folder is gone, the run is skipped and says so) and saves the result as a chat titled ⏰; anything that would ask for approval is denied, since no one is there to approve. Missed fire times are recorded on the next launch (up to 30 days back) and cleared after the next successful run.

## Skills and plugins

- **Idea first:** in a chat, OpenClaude looks at your files, weighs a few approaches, presents its idea and waits for your yes before it builds or changes anything, even in Auto. Questions, small changes you spell out, and "just do it" skip this, and so do scheduled and command-line runs, where no one can answer. It is an instruction to the model (`skills/idea-first`), not a lock; use Plan mode to block edits. To turn it off, create `~/.claude/skills/idea-first/SKILL.md` with `disable-model-invocation: true` in its frontmatter, or put your own version there.
- **Working rules:** every prompt also includes `skills/working-rules`, short rules on judgment, safety and honest reporting. Like idea first, they are instructions to the model, not a lock, and you can turn them off or replace them the same way.
- **Skills** are folders with a `SKILL.md` (same format as Claude Code). OpenClaude ships a few default ones (PDF, Word, Excel, PowerPoint, frontend design, web-app testing, MCP builder, skill creator from [anthropics/skills](https://github.com/anthropics/skills), plus `/init` and `/review`). It loads skills from four places: bundled with the app, installed plugins, `<workspace>/.claude/skills/` and `~/.claude/skills/`, plus `.claude/commands/*.md` markdown commands in both the project and your home folder — same name overrides the earlier one. Type `/` to run one. Shell injections (`!cmd`) inside a project skill run only in trusted workspaces (see `/trust` under Hooks).
- **Plugins** bundle skills, commands, hooks and MCP servers. Open **Settings → Plugins** to browse Anthropic's marketplaces (`anthropic-agent-skills`, `claude-plugins-official`), add another marketplace (`owner/repo`), or install a local plugin folder. Plugins install disabled; enabling one shows the commands its hooks and MCP servers will run. Subagents, LSP servers and channels aren't supported yet and are listed as ignored.

## Code signing policy

Releases are not signed yet: the Windows files (`OpenClaude.exe` and `OpenClaude-Setup.exe`) carry no signature, so Windows may warn about an unknown publisher. The project plans to sign them through [SignPath Foundation](https://signpath.org) once it is accepted; that application has not been approved yet. When signing is on, only the project owner approves a release, and each release is approved by hand before it is signed. This note will change when signing starts.

## Privacy

- **Your chats go to the provider you chose** in Settings. Keys are stored on your computer, encrypted with a key tied to your user account and machine.
- **Web tools** (`web_search`, `web_fetch`) contact the sites and search services you use. Nothing else is sent to them.
- **What you add yourself** (MCP servers, plugins, hooks and your own skills) can contact other services. Installing or updating a plugin downloads it from its marketplace.
- **Update check:** once a day the app asks GitHub for the latest version. Turn this off in Settings, and the app makes no such request.
- **Nothing is sent to the project.** There is no telemetry, analytics or crash reporting.

## License

MIT, see [LICENSE](LICENSE). OpenClaude is an independent project and is not affiliated with Anthropic.
