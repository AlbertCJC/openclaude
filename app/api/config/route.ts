import { loadConfig, saveConfig, mask, PROVIDERS, SEARCH_PROVIDERS, type Config } from '@/lib/config';
import type { McpServer } from '@/lib/mcp';

type Secrets = Record<string, string> | undefined;
const secrets = (s: McpServer): Secrets => ('url' in s ? s.headers : s.env);
const withSecrets = (s: McpServer, v: Secrets): McpServer => ('url' in s ? { ...s, headers: v } : { ...s, env: v });
const mapVals = (o: Secrets, f: (k: string, v: string) => string) => o && Object.fromEntries(Object.entries(o).map(([k, v]) => [k, f(k, v)]));

const masked = (c: Config) => ({
  ...c,
  keys: Object.fromEntries(Object.entries(c.keys).map(([p, ks]) => [p, ks.map(mask)])),
  mcpServers: Object.fromEntries(Object.entries(c.mcpServers).map(([n, s]) => [n, withSecrets(s, mapVals(secrets(s), (_, v) => mask(v)))])),
  catalog: PROVIDERS,
  searchCatalog: SEARCH_PROVIDERS,
});

export async function GET() {
  return Response.json(masked(await loadConfig()));
}

export async function PUT(req: Request) {
  const old = await loadConfig();
  const next = (await req.json()) as Config;
  // Masked values sent back mean "unchanged": map them to the stored key.
  for (const [p, ks] of Object.entries(next.keys ?? {}))
    next.keys[p] = ks.map(k => old.keys[p]?.find(o => mask(o) === k) ?? k).map(k => k.trim()).filter(Boolean);
  for (const [n, s] of Object.entries(next.mcpServers ?? {})) {
    const prev = old.mcpServers[n] && secrets(old.mcpServers[n]);
    next.mcpServers[n] = withSecrets(s, mapVals(secrets(s), (k, v) => (prev?.[k] !== undefined && mask(prev[k]) === v ? prev[k] : v)));
  }
  const c: Config = { ...old, ...next };
  await saveConfig(c);
  return Response.json(masked(c));
}
