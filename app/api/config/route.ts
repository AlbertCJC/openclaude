import { unsafeWorkspace } from '@/lib/tools';
import { loadConfig, saveConfig, takeRestoreNotice, mask, ConfigPatch, PROTECTED, isAdmin, mayBypass, PROVIDERS, SEARCH_PROVIDERS, type Config } from '@/lib/config';
import type { McpServer } from '@/lib/mcp';
import { readFile } from 'fs/promises';
import * as path from 'path';
import * as os from 'os';

type Vals = Record<string, string> | undefined;

const readJson = async (file: string): Promise<Record<string, unknown> | null> => {
  try { return JSON.parse(await readFile(file, 'utf8')) as Record<string, unknown>; } catch { return null; };
};
const mcpServersFrom = (v: unknown): Record<string, McpServer> | null => {
  if (!v || typeof v !== 'object') return null;
  const ms = (v as Record<string, unknown>).mcpServers;
  if (!ms || typeof ms !== 'object') return null;
  return ms as Record<string, McpServer>;
};
const maskVals = (r: Vals) => r && Object.fromEntries(Object.entries(r).map(([k, v]) => [k, mask(v)]));
// A masked value sent back means "unchanged": restore the stored one for the same server and key only.
const unmaskVals = (r: Vals, old: Vals) => r && Object.fromEntries(Object.entries(r).map(([k, v]) => [k, old?.[k] !== undefined && v === mask(old[k]) ? old[k] : v]));

const masked = (c: Config) => ({
  ...c,
  keys: Object.fromEntries(Object.entries(c.keys).map(([p, ks]) => [p, ks.map(mask)])),
  mcpServers: Object.fromEntries(Object.entries(c.mcpServers ?? {}).map(([n, s]) =>
    [n, 'url' in s ? { ...s, headers: maskVals(s.headers) } : { ...s, env: maskVals(s.env) }])),
  catalog: PROVIDERS,
  searchCatalog: SEARCH_PROVIDERS,
});

export async function GET(req?: Request) {
  const { searchParams } = new URL(req?.url ?? 'http://localhost/api/config');
  if (searchParams.get('import') === 'claude') {
    const found: Record<string, McpServer> = {};
    const home = path.join(os.homedir(), '.claude.json');
    const homeServers = mcpServersFrom(await readJson(home));
    if (homeServers) for (const [k, s] of Object.entries(homeServers)) found[k] = s;
    const cfg = await loadConfig();
    if (cfg.workspace) {
      const wsServers = mcpServersFrom(await readJson(path.join(cfg.workspace, '.mcp.json')));
      if (wsServers) for (const [k, s] of Object.entries(wsServers)) found[k] = s;
    }
    for (const k of Object.keys(cfg.mcpServers ?? {})) delete found[k];
    return Response.json(found);
  }
  // `restored`: the damaged copy's name, once, when the last good save was put back (Settings shows it).
  try { const c = await loadConfig(); return Response.json({ ...masked(c), restored: takeRestoreNotice() }); } catch (e) { return Response.json({ error: (e as Error).message }, { status: 500 }); }
}

export async function PUT(req: Request) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body !== 'object' || Array.isArray(body)) return Response.json({ error: 'Expected a JSON object' }, { status: 400 });
  delete body.catalog; delete body.searchCatalog; // echoed back by the client, not stored
  delete body.plugins; delete body.marketplaces; // change only through /api/plugins (a stale Settings form must not revert them)
  const parsed = ConfigPatch.safeParse(body);
  if (!parsed.success) return Response.json({ error: 'Invalid config', issues: parsed.error.issues }, { status: 400 });
  const next = parsed.data as Partial<Config>;
  let old: Config;
  try { old = await loadConfig(); } catch (e) { return Response.json({ error: (e as Error).message }, { status: 500 }); }
  if (next.workspace !== undefined && next.workspace !== old.workspace && (!next.workspace || unsafeWorkspace(next.workspace)))
    return Response.json({ error: 'Pick a project folder, not your home folder or a drive root.' }, { status: 400 });

  for (const [p, ks] of Object.entries(next.keys ?? {}))
    next.keys![p] = ks.map(k => old.keys[p]?.find(o => mask(o) === k) ?? k).map(k => k.trim()).filter(Boolean);
  for (const [n, s] of Object.entries(next.mcpServers ?? {})) {
    const o = old.mcpServers?.[n] as (McpServer & { env?: Vals; headers?: Vals }) | undefined;
    if ('url' in s) s.headers = unmaskVals(s.headers, o?.headers); else s.env = unmaskVals(s.env, o?.env);
  }

  const changed = PROTECTED.filter(k => k in next && JSON.stringify(next[k]) !== JSON.stringify(old[k]));
  if (changed.length && !isAdmin(req))
    return Response.json({ error: `${changed.join(', ')} can only be changed from the desktop app, after confirming.` }, { status: 403 });
  if (next.mode === 'bypass' && old.mode !== 'bypass' && !mayBypass(req))
    return Response.json({ error: 'Bypass mode is off here. Quit OpenClaude and start it with --allow-bypass, or turn it on in the desktop app.' }, { status: 403 });

  const c: Config = { ...old, ...next };
  await saveConfig(c);
  return Response.json(masked(c));
}
