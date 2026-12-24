import { createHash } from 'crypto';
import { allProviders, loadConfig, resolveWindow, saveReportedWindows, windowFor, type Provider } from '@/lib/config';

/** #48: the id the app selects on ("<provider>/<model>") plus the window it accepts, so the UI can show and override it. */
export type ModelInfo = { id: string; contextWindow: number };
export type ModelGroup = { id: string; name: string; models: ModelInfo[]; error?: string };
type ListedModel = { id: string; context_length?: number; context_window?: number; max_input_tokens?: number; top_provider?: { context_length?: number } };

// ponytail: per-process cache; a provider's entry is invalidated when its keys change.
const TTL = 5 * 60_000;
const cache = new Map<string, { at: number; group: ModelGroup | null }>();

async function fetchGroup(p: Provider, keys: string[], found: Record<string, number>): Promise<ModelGroup | null> {
  try {
    const r = await fetch(`${p.baseURL}/models`, { headers: keys[0] ? { Authorization: `Bearer ${keys[0]}` } : {}, signal: AbortSignal.timeout(8000) });
    if (!r.ok) throw new Error(`${r.status} ${r.statusText}`);
    const data = await r.json();
    // OpenRouter/Groq report context_length; a few others use a different field. Missing -> built-in table, then 32k.
    const models = ((data.data ?? []) as ListedModel[]).map(m => {
      const id = `${p.id}/${m.id.replace(/^models\//, '')}`;
      const reported = m.context_length ?? m.context_window ?? m.max_input_tokens ?? m.top_provider?.context_length;
      if (reported) found[id] = reported;
      return { id, contextWindow: resolveWindow(reported && reported >= 1000 ? reported : undefined, id) };
    }).sort((a, b) => (a.id > b.id ? 1 : a.id < b.id ? -1 : 0));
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
  const found: Record<string, number> = {};
  const groups = await Promise.all(usable.map(async p => {
    const keys = (c.keys[p.id] ?? []).filter(Boolean);
    const k = `${p.id}:${p.baseURL}:${createHash('sha256').update(keys.join('\n')).digest('hex')}`;
    const hit = cache.get(k);
    if (!refresh && hit && Date.now() - hit.at < TTL) return hit.group;
    const group = await fetchGroup(p, keys, found);
    if (!group?.error) cache.set(k, { at: Date.now(), group }); // failures retry on the next request
    return group;
  }));
  await saveReportedWindows(found).catch(() => {}); // the list is still useful when the sizes can't be saved
  // The cache holds the raw list only: config overrides are applied per request so a Settings save shows up without waiting for the TTL.
  return Response.json({ groups: groups.filter((g): g is ModelGroup => g !== null)
    .map(g => ({ ...g, models: g.models.map(m => ({ ...m, contextWindow: windowFor(c, m.id, m.contextWindow) })) })) });
}
