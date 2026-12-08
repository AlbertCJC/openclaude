import { isAdmin, loadConfig } from '@/lib/config';
import { addMarketplace, installLocal, installPlugin, readMarketplace, readPlugin, refreshMarketplace, setPluginEnabled, sourceSupported, uninstallPlugin } from '@/lib/plugins';

const fail = (e: unknown) => new Response((e as Error).message, { status: 400 });

/** Installed plugins (with what each will run) and every marketplace catalog. */
export async function GET() {
  const c = await loadConfig();
  const installed = await Promise.all(Object.entries(c.plugins ?? {}).map(async ([id, p]) => {
    const r = await readPlugin(p.path, p.entry, id).catch(e => ({ error: (e as Error).message }));
    if ('error' in r) return { id, enabled: p.enabled, error: r.error };
    return { id, enabled: p.enabled, name: r.name, version: r.version, description: r.description, compatible: r.compatible, ignored: r.ignored,
      skills: r.skillRoots.length, agents: r.agentDirs.length, hooks: r.hookCommands, mcp: Object.entries(r.mcpServers).map(([k, s]) => `${k}: ${'url' in s ? s.url : [s.command, ...(s.args ?? [])].join(' ')}`) };
  }));
  const marketplaces = await Promise.all(Object.keys(c.marketplaces ?? {}).map(async n => {
    const m = await readMarketplace(c, n).catch(e => ({ name: n, error: (e as Error).message }));
    if ('error' in m) return m;
    return { name: n, source: m.source, cached: m.cached, plugins: m.plugins.map(e => ({ name: e.name, description: e.description, category: e.category, supported: sourceSupported(e), installed: !!c.plugins?.[`${e.name}@${n}`] })) };
  }));
  return Response.json({ installed, marketplaces });
}

type Body = { action: 'install' | 'install-local' | 'enable' | 'disable' | 'uninstall' | 'add-marketplace' | 'refresh'; id?: string; name?: string; marketplace?: string; path?: string; source?: string; keepData?: boolean };
export async function POST(req: Request) {
  const b = (await req.json()) as Body;
  try {
    if (b.action === 'install') return Response.json({ id: await installPlugin(b.marketplace!, b.name!) });
    if (b.action === 'install-local') return Response.json({ id: await installLocal(b.path!) });
    // Enabling runs the plugin's hooks and MCP servers, so it needs the desktop app's native confirm (src-tauri/src/main.rs confirm-plugin).
    // Installs always land disabled (lib/plugins.ts), so they need no check.
    if (b.action === 'enable' && !isAdmin(req)) return new Response('Plugins can only be enabled from the desktop app, after confirming.', { status: 403 });
    if (b.action === 'enable' || b.action === 'disable') { await setPluginEnabled(b.id!, b.action === 'enable'); return Response.json({ ok: true }); }
    if (b.action === 'uninstall') { await uninstallPlugin(b.id!, b.keepData ?? true); return Response.json({ ok: true }); }
    if (b.action === 'add-marketplace') return Response.json({ name: await addMarketplace(b.source!) });
    if (b.action === 'refresh') { await refreshMarketplace(await loadConfig(), b.marketplace!); return Response.json({ ok: true }); }
    return fail(new Error('Unknown action'));
  } catch (e) { return fail(e); }
}
