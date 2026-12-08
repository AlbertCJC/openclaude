import { exec } from 'child_process';
import { promises as fs } from 'fs';
import path from 'path';
import os from 'os';
import type { Config } from './config';
import { pluginLayers } from './plugins';

export type Source = 'bundled' | 'plugin' | 'user' | 'project';
export type Skill = {
  name: string; description: string; dir: string; file: string; source: Source;
  always: boolean;        // OpenClaude extension: body goes into every system prompt
  model: boolean;         // false = disable-model-invocation (user / only)
  user: boolean;          // false = user-invocable: false (hidden from / menu)
  argHint?: string; args: string[]; allowedTools: string[];
  vars: Record<string, string>; // ${CLAUDE_PLUGIN_ROOT} etc.
};
/** A folder to scan. kind: skills = <dir>/<name>/SKILL.md, commands = <dir>/**.md (subdirs become a:b), single = <dir>/SKILL.md */
export type Root = { dir: string; source: Source; kind: 'skills' | 'commands' | 'single'; prefix?: string; vars?: Record<string, string> };

export const APP = () => process.env.OPENCLAUDE_APP || process.cwd();
const RESERVED = /^(synced|anthropic-skills)(:|$)/;

/** Enough YAML for skill frontmatter: scalars, quoted strings, `>`/`|` blocks, `[a, b]` and `- item` lists. */
export function parseFrontmatter(text: string): { fm: Record<string, string | string[]>; body: string } {
  const m = /^---\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)/.exec(text);
  if (!m) return { fm: {}, body: text };
  const fm: Record<string, string | string[]> = {};
  const lines = m[1].split(/\r?\n/);
  const unq = (s: string) => s.trim().replace(/^(["'])([\s\S]*)\1$/, (_m, q, v: string) => (q === '"' ? v.replace(/\\(["\\])/g, '$1') : v.replace(/''/g, "'")));
  for (let i = 0; i < lines.length; i++) {
    const kv = /^([\w-]+):\s*(.*)$/.exec(lines[i]);
    if (!kv) continue;
    const [, k, v] = kv;
    const block: string[] = [];
    while (i + 1 < lines.length && /^(\s+\S|\s*$)/.test(lines[i + 1]) && !/^[\w-]+:/.test(lines[i + 1])) block.push(lines[++i]);
    if (/^[>|][-+]?$/.test(v)) fm[k] = block.map(l => l.trim()).join(v[0] === '>' ? ' ' : '\n').trim();
    else if (!v && block.some(l => /^\s*-\s/.test(l))) fm[k] = block.filter(l => /^\s*-\s/.test(l)).map(l => unq(l.replace(/^\s*-\s/, '')));
    else if (/^\[.*\]$/.test(v)) fm[k] = v.slice(1, -1).split(',').map(unq).filter(Boolean);
    else fm[k] = unq([v, ...block.map(l => l.trim())].join(' ').trim());
  }
  return { fm, body: text.slice(m[0].length) };
}

export const str = (v: unknown) => (Array.isArray(v) ? v.join(' ') : typeof v === 'string' ? v : undefined);
export const list = (v: unknown) => (Array.isArray(v) ? v : typeof v === 'string' ? v.match(/[^\s,()]+(?:\([^)]*\))?/g) ?? [] : []).filter(Boolean);
const bool = (v: unknown, def: boolean) => (typeof v === 'string' ? /^(true|yes|on|1)$/i.test(v) || (!/^(false|no|off|0)$/i.test(v) && def) : def);

async function mdFiles(dir: string, rel = ''): Promise<string[]> {
  const out: string[] = [];
  for (const e of await fs.readdir(path.join(dir, rel), { withFileTypes: true }).catch(() => [])) {
    const r = path.join(rel, e.name);
    if (e.isDirectory() && !e.isSymbolicLink()) out.push(...await mdFiles(dir, r));
    else if (e.isFile() && e.name.endsWith('.md')) out.push(r);
  }
  return out;
}

async function scan(r: Root): Promise<Skill[]> {
  const found: { file: string; dirName: string }[] = [];
  if (r.kind === 'single') found.push({ file: path.join(r.dir, 'SKILL.md'), dirName: path.basename(r.dir) });
  else if (r.kind === 'skills') for (const d of await fs.readdir(r.dir, { withFileTypes: true }).catch(() => []))
    if (d.isDirectory()) found.push({ file: path.join(r.dir, d.name, 'SKILL.md'), dirName: d.name });
  if (r.kind === 'commands') for (const f of await mdFiles(r.dir))
    found.push({ file: path.join(r.dir, f), dirName: f.replace(/\.md$/, '').split(path.sep).join(':') });
  const out: Skill[] = [];
  for (const { file, dirName } of found) {
    const text = await fs.readFile(file, 'utf8').catch(() => '');
    if (!text) continue;
    const { fm, body } = parseFrontmatter(text);
    const base = (r.kind !== 'commands' && str(fm.name)) || dirName;
    const name = r.prefix ? `${r.prefix}:${base}` : base;
    if (RESERVED.test(name) || /[<>\p{Cc}​-‏]/u.test(name)) continue;
    const desc = [str(fm.description) ?? body.split(/\r?\n/).find(l => l.trim())?.replace(/^#+\s*/, '') ?? '', str(fm.when_to_use)].filter(Boolean).join(' ');
    out.push({
      name, description: desc.slice(0, 1536), dir: path.dirname(file), file, source: r.source,
      always: bool(fm.always, false), model: !bool(fm['disable-model-invocation'], false), user: bool(fm['user-invocable'], true),
      argHint: str(fm['argument-hint']), args: list(fm.arguments), allowedTools: list(fm['allowed-tools']), vars: r.vars ?? {},
    });
  }
  return out;
}

export async function skillRoots(c: Pick<Config, 'workspace' | 'plugins'>): Promise<Root[]> {
  const ws = c.workspace;
  return [
    { dir: path.join(APP(), 'skills'), source: 'bundled', kind: 'skills' },
    ...(await pluginLayers(c)).skillRoots,
    { dir: path.join(ws, '.claude', 'commands'), source: 'project', kind: 'commands' },
    { dir: path.join(ws, '.claude', 'skills'), source: 'project', kind: 'skills' },
    { dir: path.join(os.homedir(), '.claude', 'commands'), source: 'user', kind: 'commands' },
    { dir: path.join(os.homedir(), '.claude', 'skills'), source: 'user', kind: 'skills' },
  ];
}

/** Later roots win on name clashes: user > project > bundled (plugin names are namespaced so never clash). */
export async function listSkills(c: Pick<Config, 'workspace' | 'plugins'>): Promise<Skill[]> {
  const out = new Map<string, Skill>();
  for (const r of await skillRoots(c)) for (const s of await scan(r)) out.set(s.name, s);
  return [...out.values()];
}

/** $ARGUMENTS, $ARGUMENTS[N], $N, $name, \$, ${VAR}; appends ARGUMENTS: when no placeholder took the input. */
export function substitute(body: string, s: Pick<Skill, 'args' | 'vars'>, raw = '') {
  const argv = raw.match(/"[^"]*"|'[^']*'|\S+/g)?.map(a => a.replace(/^(["'])(.*)\1$/, '$2')) ?? [];
  let used = false;
  const at = (i: number, lit: string) => (i < argv.length ? ((used = true), argv[i]) : lit);
  const names = [...s.args].sort((a, b) => b.length - a.length).map(n => n.replace(/\W/g, '')).filter(Boolean);
  const re = new RegExp(String.raw`\\\$|\$\{(\w+)\}|\$ARGUMENTS\[(\d+)\]|\$ARGUMENTS|\$(\d+)` + (names.length ? `|\\$(${names.join('|')})\\b` : ''), 'g');
  const out = body.replace(re, (m, v, ai, n, nm) => {
    if (m === '\\$') return '$';
    if (v) return s.vars[v] ?? m;
    if (ai) return at(+ai, m);
    if (n) return at(+n, m);
    if (typeof nm === 'string') { const i = s.args.indexOf(nm); return i < argv.length ? ((used = true), argv[i]) : ''; }
    used = true; return raw;
  });
  return raw && !used ? `${out}\n\nARGUMENTS: ${raw}` : out;
}

const INJECT = /(^|[ \t])!`([^`\n]+)`|^```!.*\r?\n([\s\S]*?)^```/gm;
const sh = (cmd: string, cwd: string) => new Promise<string>(res =>
  exec(cmd, { cwd, timeout: 30000, windowsHide: true, maxBuffer: 1 << 20 }, (e, out, err) => res(`${out}${err}`.trim() || (e ? `(failed: ${e.message.split('\n')[0]})` : ''))));
/** !`cmd` / ```! blocks: replaced by the command's output, as in Claude Code. Untrusted skills get a placeholder instead. */
export async function inject(text: string, cwd: string, run: boolean) {
  const outs = await Promise.all([...text.matchAll(INJECT)].map(m => (run ? sh((m[2] ?? m[3]).trim(), cwd) : Promise.resolve('[shell injection disabled for untrusted workspace skills]'))));
  let i = 0;
  return text.replace(INJECT, (_m, lead = '') => `${lead}${outs[i++]}`);
}

type Ctx = Pick<Config, 'workspace' | 'plugins' | 'trustedWorkspaces'>;
export async function loadSkill(c: Ctx, name: string, args = '', by: 'model' | 'user' = 'model') {
  const s = (await listSkills(c)).find(x => x.name === name);
  if (!s) throw new Error(`Unknown skill: ${name}`);
  if (by === 'model' && !s.model) throw new Error(`Skill "${name}" can only be run by the user (/${name}).`);
  const { body } = parseFrontmatter(await fs.readFile(s.file, 'utf8'));
  const vars = { ...s.vars, CLAUDE_SKILL_DIR: s.dir, CLAUDE_PROJECT_DIR: c.workspace };
  const trusted = s.source !== 'project' || !!c.trustedWorkspaces?.includes(path.resolve(c.workspace));
  // Inject before substituting so arguments (possibly model-chosen) never reach the shell.
  const withVars = body.replace(/\$\{(\w+)\}/g, (m, k: string) => vars[k as keyof typeof vars] ?? m);
  const text = substitute(await inject(withVars, c.workspace, trusted), { ...s, vars: {} }, args);
  return { skill: s, text: `Skill "${s.name}" (folder: ${s.dir}). Follow these instructions:\n\n${text}` };
}
