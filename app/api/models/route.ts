import { createHash } from 'crypto';
import { allProviders, loadConfig, type Provider } from '@/lib/config';

export type ModelGroup = { id: string; name: string; models: string[]; error?: string };

// ponytail: per-process cache; a provider's entry is invalidated when its keys change.
const TTL = 5 * 60_000;
const cache = new Map<string, { at: number; group: ModelGroup | null }>();

async function fetchGroup(p: Provider, keys: string[]): Promise<ModelGroup | null> {
  try {
    const r = await fetch(`${p.baseURL}/models`, { headers: keys[0] ? { Authorization: `Bearer ${keys[0]}` } : {}, signal: AbortSignal.timeout(8000) });
    if (!r.ok) throw new Error(`${r.status} ${r.statusText}`);
    const data = await r.json();
    const models = ((data.data ?? []) as { id: string }[]).map(m => `${p.id}/${m.id.replace(/^models\//, '')}`).sort();
    return { id: p.id, name: p.name, models };
  } catch (e) {
    // A local server that isn't running is simply not offered; a keyed provider shows why its list is missing.
    return keys.length ? { id: p.id, name: p.name, models: [], error: e instanceof Error ? e.message : String(e) } : null;
  }
}

/** Models from every provider the user can use: those with an API key, plus local servers that answer. */
export async function GET(req: Request) {
  const q = new URL(req.url).searchParams;
  const refresh = q.has('refresh');
  const c = await loadConfig();
  const only = q.get('provider');
  const usable = allProviders(c).filter(p => (!only || p.id === only) && ((c.keys[p.id] ?? []).some(Boolean) || p.local));
  const groups = await Promise.all(usable.map(async p => {
    const keys = (c.keys[p.id] ?? []).filter(Boolean);
    const k = `${p.id}:${p.baseURL}:${createHash('sha256').update(keys.join('\n')).digest('hex')}`;
    const hit = cache.get(k);
    if (!refresh && hit && Date.now() - hit.at < TTL) return hit.group;
    const group = await fetchGroup(p, keys);
    if (!group?.error) cache.set(k, { at: Date.now(), group }); // failures retry on the next request
    return group;
  }));
  return Response.json({ groups: groups.filter(Boolean) });
}
