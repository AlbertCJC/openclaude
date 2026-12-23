// Claude Code-compatible plugins and marketplaces (code.claude.com/docs/en/plugins-reference, /plugin-marketplaces).
import { spawn } from 'child_process';
import { promises as fs } from 'fs';
import os from 'os';
import path from 'path';
import { DATA, loadConfig, saveConfig, type Config } from './config';
import type { McpServer } from './mcp';
import type { Root } from './skills';

export const HOOK_EVENTS = ['PreToolUse', 'PostToolUse', 'UserPromptSubmit', 'Stop', 'SessionStart', 'PreCompact'];
const NAME = /^[a-z0-9][a-z0-9._-]{0,63}$/i;
const PDIR = () => path.join(DATA, 'plugins');
const MDIR = () => path.join(DATA, 'marketplaces');

type Paths = string | string[] | undefined;
type H = { type?: string; command?: string; if?: string; async?: boolean; asyncRewake?: boolean; hooks?: H[] };
export type Entry = {
  name: string; description?: string; version?: string; category?: string; strict?: boolean;
  source: string | { source: string; repo?: string; url?: string; path?: string; ref?: string; sha?: string };
  skills?: Paths; commands?: Paths; agents?: Paths; hooks?: unknown; mcpServers?: unknown;
};
export type Installed = { enabled: boolean; path: string; marketplace: string; entry?: Entry };

const exists = (p: string) => fs.stat(p).then(() => true, () => false);
const readJson = (p: string) => fs.readFile(p, 'utf8').then(JSON.parse).catch(() => undefined);
const arr = (p: Paths) => (p === undefined ? [] : Array.isArray(p) ? p : [p]);
/** Component paths must be ./relative and stay inside the plugin root. */
export function inRoot(root: string, rel: string) {
  if (typeof rel !== 'string' || !rel.startsWith('./')) throw new Error(`Plugin path must start with ./: ${rel}`);
  const full = path.resolve(root, rel);
  if (full !== root && !full.startsWith(root + path.sep)) throw new Error(`Plugin path escapes the plugin: ${rel}`);
  return full;
}
const subst = <T>(v: T, vars: Record<string, string>): T => JSON.parse(JSON.stringify(v).replace(/\$\{(\w+)\}/g, (m, k) => (k in vars ? JSON.stringify(vars[k]).slice(1, -1) : m)));

/** Everything one plugin folder contributes, plus what OpenClaude ignores. */
export async function readPlugin(dir: string, entry?: Entry, id = '') {
  const root = path.resolve(dir);
  const man = { ...(entry?.strict === false ? {} : await readJson(path.join(root, '.claude-plugin', 'plugin.json'))), ...(entry?.strict === false ? entry : {}) };
  const name: string = man.name || entry?.name || path.basename(root);
  const vars = { CLAUDE_PLUGIN_ROOT: root, CLAUDE_PLUGIN_DATA: path.join(PDIR(), 'data', id || name) };
  const skillRoots: Root[] = [];
  const addSkills = async (p: string) => skillRoots.push({ dir: p, source: 'plugin', kind: (await exists(path.join(p, 'SKILL.md'))) ? 'single' : 'skills', prefix: name, vars });
  // strict:false marketplace entries (e.g. anthropics/skills bundles) list exactly the skills they ship.
  if (entry?.strict === false && man.skills) { /* only the listed ones */ }
  else if (await exists(path.join(root, 'skills'))) await addSkills(path.join(root, 'skills'));
  else if (!man.skills && await exists(path.join(root, 'SKILL.md'))) await addSkills(root);
  for (const p of arr(man.skills)) if (p !== './skills') await addSkills(inRoot(root, p));
  for (const p of man.commands && typeof man.commands === 'object' && !Array.isArray(man.commands) ? [] : man.commands ? arr(man.commands) : ['./commands'])
    if (await exists(inRoot(root, p))) skillRoots.push({ dir: inRoot(root, p), source: 'plugin', kind: 'commands', prefix: name, vars });
  const agentDirs: string[] = [];
  for (const p of arr((man.agents ?? './agents') as Paths)) { const full = inRoot(root, p); if (await exists(full)) agentDirs.push(full); }

  const hookSets = [await readJson(path.join(root, 'hooks', 'hooks.json'))];
  for (const h of arr(man.hooks as Paths) as unknown[]) hookSets.push(typeof h === 'string' ? await readJson(inRoot(root, h)) : h);
  const hooks: Record<string, unknown[]> = {};
  for (const set of hookSets) for (const [ev, list] of Object.entries((set?.hooks ?? set ?? {}) as Record<string, unknown[]>))
    if (Array.isArray(list)) hooks[ev] = [...(hooks[ev] ?? []), ...subst(list, vars)];

  const mcpSets = [await readJson(path.join(root, '.mcp.json'))];
  for (const m of arr(man.mcpServers as Paths) as unknown[]) mcpSets.push(typeof m === 'string' ? await readJson(inRoot(root, m)) : m);
  const mcpServers: Record<string, McpServer> = {};
  for (const set of mcpSets) for (const [k, s] of Object.entries((set?.mcpServers ?? set ?? {}) as Record<string, McpServer>))
    if (s && typeof s === 'object') mcpServers[`${name}__${k}`] = subst(s, vars);

  const ignored = [
    ...Object.keys(hooks).filter(e => !HOOK_EVENTS.includes(e)).map(e => `hook ${e}`),
    ...(await Promise.all(['output-styles', 'monitors', 'bin', 'themes', 'workflows', '.lsp.json'].map(async p => ((await exists(path.join(root, p))) ? p : '')))),
    ...['lspServers', 'channels', 'outputStyles', 'workflows', 'userConfig'].filter(k => man[k]),
  ].filter(Boolean);
  const hookCommands = Object.entries(hooks).filter(([e]) => HOOK_EVENTS.includes(e)).flatMap(([e, l]) =>
    (l as H[]).flatMap(x => (x.hooks ?? [x]).filter(y => y.command && (y.type ?? 'command') === 'command' && !y.if).map(y => `${e}: ${y.command}`)));
  return { name, version: man.version as string | undefined, description: (man.description ?? entry?.description) as string | undefined, skillRoots, hooks, mcpServers, agentDirs, ignored, hookCommands, compatible: skillRoots.length > 0 || hookCommands.length > 0 || Object.keys(mcpServers).length > 0 || agentDirs.length > 0 };
}

/** Skills, hooks, MCP servers and agent definitions from enabled plugins. */
export async function pluginLayers(c: Pick<Config, 'plugins'>) {
  const out = { skillRoots: [] as Root[], hooks: {} as Record<string, unknown[]>, mcpServers: {} as Record<string, McpServer>, agents: [] as { dir: string; prefix: string }[] };
  for (const [id, p] of Object.entries(c.plugins ?? {})) {
    if (!p.enabled) continue;
    const r = await readPlugin(p.path, p.entry, id).catch(() => null);
    if (!r) continue;
    out.skillRoots.push(...r.skillRoots);
    out.agents.push(...r.agentDirs.map(dir => ({ dir, prefix: r.name })));
    Object.assign(out.mcpServers, r.mcpServers);
    for (const [ev, l] of Object.entries(r.hooks)) out.hooks[ev] = [...(out.hooks[ev] ?? []), ...l];
  }
  return out;
}

// ---- git, never through a shell; https only (ext::/file:: transports could run code)
const git = (args: string[], cwd?: string) => new Promise<void>((res, rej) => {
  const p = spawn('git', ['-c', 'protocol.allow=never', '-c', 'protocol.https.allow=always', ...args], { cwd, windowsHide: true, env: { ...process.env, GIT_TERMINAL_PROMPT: '0' } });
  let err = '';
  p.stderr.on('data', b => (err += b));
  p.on('error', rej);
  p.on('close', code => (code ? rej(new Error(`git ${args[0]} failed: ${err.trim().slice(-400)}`)) : res()));
});
const gitUrl = (s: string) => (/^[\w.-]+\/[\w.-]+$/.test(s) ? `https://github.com/${s}.git` : s);
async function clone(url: string, dest: string, ref?: string, sha?: string) {
  if (!/^https:\/\//.test(url)) throw new Error(`Only https git sources are supported: ${url}`);
  await fs.rm(dest, { recursive: true, force: true });
  await fs.mkdir(path.dirname(dest), { recursive: true });
  await git(['clone', '--depth', '1', ...(ref ? ['--branch', ref] : []), '--', url, dest]);
  if (sha) { await git(['fetch', '--depth', '1', 'origin', sha], dest); await git(['checkout', '--detach', 'FETCH_HEAD'], dest); }
}
const copy = async (from: string, to: string) => {
  await fs.rm(to, { recursive: true, force: true });
  await fs.cp(from, to, { recursive: true, filter: s => path.basename(s) !== '.git' });
};

// ---- marketplaces
export async function readMarketplace(c: Config, name: string) {
  const src = c.marketplaces?.[name]?.source;
  if (!src) throw new Error(`Unknown marketplace: ${name}`);
  const dir = (await exists(src)) ? path.resolve(src) : path.join(MDIR(), name);
  const m = await readJson(path.join(dir, '.claude-plugin', 'marketplace.json'));
  return { name, source: src, dir, cached: !!m, plugins: ((m?.plugins ?? []) as Entry[]).filter(e => e && NAME.test(e.name)) };
}

export async function refreshMarketplace(c: Config, name: string) {
  const src = c.marketplaces?.[name]?.source;
  if (!src || (await exists(src))) return; // local folders are read in place
  await clone(gitUrl(src), path.join(MDIR(), name));
}

export async function addMarketplace(source: string) {
  const local = await exists(source);
  const tmp = local ? path.resolve(source) : path.join(MDIR(), `.tmp-${Date.now()}`);
  if (!local) await clone(gitUrl(source), tmp);
  const m = await readJson(path.join(tmp, '.claude-plugin', 'marketplace.json'));
  if (!m || !NAME.test(m.name ?? '')) { if (!local) await fs.rm(tmp, { recursive: true, force: true }); throw new Error('No valid .claude-plugin/marketplace.json found'); }
  if (!local) { await fs.rm(path.join(MDIR(), m.name), { recursive: true, force: true }); await fs.rename(tmp, path.join(MDIR(), m.name)); }
  const c = await loadConfig(); // now, not before the clone: other settings may have changed meanwhile
  c.marketplaces = { ...c.marketplaces, [m.name]: { source } };
  await saveConfig(c);
  return m.name as string;
}

export const sourceSupported = (e: Entry) => typeof e.source === 'string' || ['github', 'url', 'git-subdir'].includes(e.source?.source);

// ---- install / enable / uninstall (UI and API only; never exposed to the model)
export async function installPlugin(mkt: string, name: string) {
  const m = await readMarketplace(await loadConfig(), mkt);
  const e = m.plugins.find(p => p.name === name);
  if (!e) throw new Error(`No plugin ${name} in ${mkt}`);
  if (!sourceSupported(e)) throw new Error(`Unsupported source type for ${name}`);
  const dest = path.join(PDIR(), mkt, name);
  const s = e.source;
  if (typeof s === 'string') await copy(inRoot(m.dir, s.startsWith('./') ? s : `./${s}`), dest);
  else if (s.source === 'git-subdir') {
    const tmp = path.join(os.tmpdir(), `oc-plugin-${Date.now()}`);
    await clone(s.url ?? '', tmp, s.ref, s.sha);
    await copy(inRoot(tmp, `./${(s.path ?? '').replace(/^\.?\//, '')}`), dest);
    await fs.rm(tmp, { recursive: true, force: true });
  } else await clone(gitUrl(s.repo ?? s.url ?? ''), dest, s.ref, s.sha);
  const id = `${name}@${mkt}`;
  await readPlugin(dest, e, id); // validates component paths before it is recorded
  const c = await loadConfig(); // now, not before the clone
  c.plugins = { ...c.plugins, [id]: { enabled: false, path: dest, marketplace: mkt, entry: e } };
  await saveConfig(c);
  return id;
}

export async function installLocal(dir: string) {
  const info = await readPlugin(dir);
  if (!NAME.test(info.name)) throw new Error(`Invalid plugin name: ${info.name}`);
  const dest = path.join(PDIR(), 'local', info.name);
  await copy(path.resolve(dir), dest);
  const c = await loadConfig();
  const id = `${info.name}@local`;
  c.plugins = { ...c.plugins, [id]: { enabled: false, path: dest, marketplace: 'local' } };
  await saveConfig(c);
  return id;
}

export async function setPluginEnabled(id: string, enabled: boolean) {
  const c = await loadConfig();
  const p = c.plugins?.[id];
  if (!p) throw new Error(`Not installed: ${id}`);
  if (enabled && !(await readPlugin(p.path, p.entry, id)).compatible) throw new Error(`${id} has nothing OpenClaude can run`);
  p.enabled = enabled;
  await saveConfig(c);
}

export async function uninstallPlugin(id: string, keepData = true) {
  const c = await loadConfig();
  const p = c.plugins?.[id];
  if (!p) return;
  if (path.resolve(p.path).startsWith(PDIR() + path.sep)) await fs.rm(p.path, { recursive: true, force: true });
  if (!keepData) await fs.rm(path.join(PDIR(), 'data', id), { recursive: true, force: true });
  delete c.plugins[id];
  await saveConfig(c);
}
