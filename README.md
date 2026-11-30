# OpenClaude

A Claude-style assistant that works with any OpenAI-compatible model, including free ones. It can read and edit files in your workspace, run commands, search the web and build live HTML artifacts, asking before it changes anything.

![OpenClaude](docs/screenshot.png)

## 1. Install

Run this in **PowerShell** (downloads and installs the Windows app from the latest release; no Node.js needed):

```powershell
irm https://raw.githubusercontent.com/AlbertCJC/openclaude/main/install.ps1 | iex
```

Prefer npm? With [Node.js 20+](https://nodejs.org): `npm install -g @albertcjc/openclaude`, or `npx @albertcjc/openclaude` to run without installing.

## 2. Run the web server

In **cmd**:

```cmd
openclaude
```

It opens in your browser and keeps running in the background, so you can close the terminal. An OpenClaude icon in the system tray (you may need to click ^ to see it) has **Open OpenClaude** and **Quit**. Running `openclaude` again reopens the same server. Add `--foreground` to keep it in the terminal instead (`Ctrl+C` stops it).
Add `--no-open` to only print the link, or run `set PORT=4000` first to pick the port.

## 3. Add an API key

1. Click **Add API key** in the top bar (or **Providers and API keys** in the sidebar).
2. Open a provider, click **Add key**, paste the key and save. Free keys: [OpenRouter](https://openrouter.ai/keys), [Groq](https://console.groq.com/keys), [Google AI Studio](https://aistudio.google.com/apikey), [NVIDIA NIM](https://build.nvidia.com/settings/api-keys).
3. Pick a model at the bottom of the chat, for example `groq/llama-3.3-70b-versatile`.

## 4. Pick a workspace

Click the folder name under the message box and choose a folder. The assistant can only touch files inside it.
Optional: type `/init` to have it write a `CLAUDE.md` describing the project.

## 5. Chat

- Describe a task and press Enter. It will read files, run commands and edit code step by step.
- **Permission mode** (next to the model): *Ask* approves every edit, *Auto-edit* only asks before shell commands, *Plan* is read-only.
- Type `/` to see all commands, such as `/model`, `/clear`, `/resume`, `/compact` and `/help`.
- HTML pages it builds open in the **Artifacts** panel with Preview, Code, Copy and Download.

Your settings, keys and chats are stored in `%USERPROFILE%\.openclaude`.

## Skills and plugins

- **Skills** are folders with a `SKILL.md` (same format as Claude Code). OpenClaude ships a few default ones (PDF, Word, Excel, PowerPoint, frontend design, web-app testing, MCP builder, skill creator from [anthropics/skills](https://github.com/anthropics/skills), plus `/init` and `/review`). Add your own in `~/.claude/skills/` or `<workspace>/.claude/skills/`; same name overrides the default. Type `/` to run one.
- **Plugins** bundle skills, commands, hooks and MCP servers. Open **Settings → Plugins** to browse Anthropic's marketplaces (`anthropic-agent-skills`, `claude-plugins-official`), add another marketplace (`owner/repo`), or install a local plugin folder. Plugins install disabled; enabling one shows the commands its hooks and MCP servers will run. Subagents, LSP servers and channels aren't supported yet and are listed as ignored.

## License

MIT, see [LICENSE](LICENSE). OpenClaude is an independent project and is not affiliated with Anthropic.
