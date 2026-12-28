export type Command = { name: string; args?: string; desc: string; skill?: boolean; source?: string };

export const COMMANDS: Command[] = [
  { name: 'plan', desc: 'Plan mode: read-only, then propose a plan' },
  { name: 'auto', desc: 'Auto mode: works without asking; an AI safety check blocks risky commands' },
  { name: 'ask', desc: 'Ask before every edit' },
  { name: 'bypass', desc: 'Bypass permissions: runs everything, no safety check' },
  { name: 'model', args: '<provider/model>', desc: 'Switch model' },
  { name: 'effort', args: 'low|medium|high|xhigh|max', desc: 'Set reasoning effort' },
  { name: 'clear', desc: 'Start a new conversation' },
  { name: 'resume', desc: 'Open a previous conversation' },
  { name: 'rename', args: '<title>', desc: 'Rename this conversation' },
  { name: 'compact', desc: 'Summarize older messages now to free context' },
  { name: 'context', desc: 'Show how full the context window is' },
  { name: 'memory', args: '[query | forget <id>]', desc: 'List or search long-term memory' },
  { name: 'cost', desc: 'Tokens used in this conversation' },
  { name: 'mcp', desc: 'MCP server status' },
  { name: 'plugin', desc: 'Installed plugins (manage in Settings → Plugins)' },
  { name: 'tasks', desc: 'Background jobs' },
  { name: 'schedule', desc: 'Scheduled prompts' },
  { name: 'permissions', args: '[add|remove <bash prefix>]', desc: 'Bash commands that skip approval' },
  { name: 'trust', desc: "Run this workspace's .claude/settings.json hooks" },
  { name: 'help', desc: 'List commands' },
];

// Server-side prompts. (/init and /review are bundled skills in skills/.)
export const PROMPTS: Record<string, string> = {
  // Rolling summary prompt used by lib/context.ts (auto-compaction and /compact).
  compact: `You maintain the running summary of a long coding-agent conversation so work can continue after older messages are dropped.
Merge <previous_summary> (if any) with the new <conversation> into ONE updated summary. Keep every still-relevant item from the previous summary; drop only what was superseded.
Use exactly these markdown sections, terse bullets, no preamble:
## Goal
## Decisions
## Files changed
## Current state
## Open TODOs
## Key facts (paths, ids, commands, URLs, versions)
## User preferences
Then a line containing only FACTS: followed by up to 8 durable facts worth remembering in future chats, one per line as "- [fact|decision|preference|todo] text". Write "FACTS:" with nothing after it if there are none.`,
};

export function parseCommand(text: string, all: Command[] = COMMANDS) {
  const m = /^\/(\S+)\s*([\s\S]*)$/.exec(text.trim());
  const cmd = m && all.find(c => c.name === m[1]);
  return cmd ? { name: cmd.name, arg: m[2].trim(), skill: !!cmd.skill } : null;
}
