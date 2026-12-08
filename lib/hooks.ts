import { spawn } from 'child_process';
import { promises as fs } from 'fs';
import path from 'path';
import type { Config } from './config';
import { pluginLayers } from './plugins';

export type HookEvent = 'PreToolUse' | 'PostToolUse' | 'UserPromptSubmit' | 'Stop' | 'SessionStart' | 'PreCompact';
type Hook = { matcher?: string; command: string; timeout?: number; async?: boolean; asyncRewake?: boolean };
export type Hooks = Partial<Record<HookEvent, Hook[]>>;
type Raw = { matcher?: string; command?: string; type?: string; if?: string; async?: boolean; asyncRewake?: boolean; timeout?: number; hooks?: Raw[] };

// `if` is Claude Code permission-rule syntax (Bash subcommands, file globs) evaluated per tool call;
// half-matching it would run hooks Claude Code wouldn't, so those stay skipped — but loudly (#77).
const skipped = new Set<string>();
function warnSkipped(ev: string, cmd: string, value: string) {
  const key = `${ev} ${cmd}`;
  if (skipped.has(key)) return;
  skipped.add(key);
  console.warn(`OpenClaude: skipping ${ev} hook "${cmd}" — unsupported "if" condition (${value})`);
}

// Accepts our flat form and Claude Code's: [{matcher, hooks:[{type:'command',command}]}].
// async/asyncRewake hooks load and run in the background; `if` hooks are skipped with a warning (#77).
function normalize(h: unknown): Hooks {
  const out: Hooks = {};
  for (const [ev, list] of Object.entries((h ?? {}) as Record<string, Raw[]>))
    out[ev as HookEvent] = (Array.isArray(list) ? list : []).flatMap(x => (x.command ? [x] : x.hooks ?? [])
      .filter(y => {
        if (!y.command || (y.type ?? 'command') !== 'command') return false;
        if (y.if) { warnSkipped(ev, y.command, y.if); return false; }
        return true;
      })
      .map(y => ({ matcher: x.matcher, command: y.command!, timeout: y.timeout, async: !!(y.async || y.asyncRewake), asyncRewake: !!y.asyncRewake })));
  return out;
}

export async function loadHooks(c: Config): Promise<Hooks> {
  const hooks = normalize(c.hooks);
  const add = (more: Hooks) => { for (const [ev, list] of Object.entries(more)) hooks[ev as HookEvent] = [...(hooks[ev as HookEvent] ?? []), ...list!]; };
  add(normalize((await pluginLayers(c)).hooks));
  if (c.trustedWorkspaces?.includes(path.resolve(c.workspace))) {
    const proj = await fs.readFile(path.join(c.workspace, '.claude', 'settings.json'), 'utf8').then(JSON.parse).catch(() => ({}));
    add(normalize(proj.hooks));
  }
  return hooks;
}

// Claude Code tool names, so plugin matchers like "Edit|Write" hit our tools.
export const CC_NAMES: Record<string, string> = { bash: 'Bash', read_file: 'Read', write_file: 'Write', edit_file: 'Edit', list_files: 'Glob', grep: 'Grep', web_fetch: 'WebFetch', web_search: 'WebSearch', notebook_edit: 'NotebookEdit', task: 'Task', skill: 'Skill', todo_write: 'TodoWrite' };
/** Claude Code matcher rules: empty or * = all; plain names/lists = exact; anything else = unanchored regex. */
export function matches(matcher: string | undefined, tool: string) {
  if (!matcher || matcher === '*') return true;
  const names = [tool, CC_NAMES[tool]].filter(Boolean);
  if (/^[\w\s,|-]+$/.test(matcher)) return matcher.split(/[|,]/).map(s => s.trim()).some(m => names.includes(m));
  try { const re = new RegExp(matcher); return names.some(n => re.test(n)); } catch { return false; }
}

const run = (command: string, input: string, cwd: string, timeout = 30) => new Promise<{ code: number; stdout: string; stderr: string }>(res => {
  const p = spawn(command, { cwd, shell: true, windowsHide: true, timeout: timeout * 1000, env: { ...process.env, CLAUDE_PROJECT_DIR: cwd } });
  let stdout = '', stderr = '';
  // Windows: the spawn timeout kills the shell, but grandchildren keep the stdio pipes, so 'close'
  // may never fire — resolve at the deadline ourselves or a hung hook hangs the chat forever.
  const done = (code: number) => { clearTimeout(timer); res({ code, stdout, stderr }); };
  const timer = setTimeout(() => done(1), timeout * 1000);
  p.stdout.on('data', b => (stdout += b));
  p.stderr.on('data', b => (stderr += b));
  p.on('close', code => done(code ?? 1));
  p.on('error', e => { clearTimeout(timer); res({ code: 1, stdout, stderr: String(e) }); });
  p.stdin.on('error', () => {}); // hook may exit before reading stdin
  p.stdin.end(input);
});

/** Runs matching hooks. Returns block reason (exit 2) and any stdout to add to context. */
export async function runHooks(hooks: Hooks, event: HookEvent, payload: Record<string, unknown>, cwd: string) {
  let context = '';
  const tool = payload.tool_name ? String(payload.tool_name) : '';
  const input = payload.tool_input as { path?: unknown } | undefined;
  // Claude Code hooks read tool_input.file_path; ours is `path`.
  const body = { hook_event_name: event, cwd, ...payload, ...(input?.path ? { tool_input: { ...input, file_path: path.resolve(cwd, String(input.path)) } } : {}) };
  for (const h of hooks[event] ?? []) {
    if (tool && !matches(h.matcher, tool)) continue;
    const str = JSON.stringify(body);
    if (h.async) {
      // Background hooks never block the turn or feed context; a rewake can only reach the log here (#77).
      void run(h.command, str, cwd, h.timeout).then(r => {
        if (h.asyncRewake && r.code === 2) console.warn(`OpenClaude: asyncRewake hook ${h.command} exited 2: ${r.stderr.trim() || r.stdout.trim()}`);
      });
      continue;
    }
    const r = await run(h.command, str, cwd, h.timeout);
    if (r.code === 2) return { blocked: r.stderr.trim() || 'Blocked by hook', context };
    context += r.stdout;
  }
  return { blocked: null as string | null, context: context.trim() };
}
