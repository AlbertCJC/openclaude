import { loadConfig } from '@/lib/config';
import { getMcp, reconnect } from '@/lib/mcp';
import { listJobs } from '@/lib/jobs';
import { listSchedules } from '@/lib/schedule';
import { loadChat } from '@/lib/history';

// Backs /mcp, /tasks, /schedule and /cost.
export async function GET(req: Request) {
  const what = new URL(req.url).searchParams.get('what');
  const id = new URL(req.url).searchParams.get('id');
  if (what === 'mcp') return Response.json((await getMcp((await loadConfig()).mcpServers ?? {})).status);
  if (what === 'jobs') return Response.json(listJobs());
  if (what === 'schedules') return Response.json(await listSchedules());
  if (what === 'cost' && id) return Response.json((await loadChat(id).catch(() => null))?.usage ?? { input: 0, output: 0 });
  return new Response('Unknown', { status: 400 });
}

export async function POST(req: Request) {
  const what = new URL(req.url).searchParams.get('what');
  const name = new URL(req.url).searchParams.get('reconnect');
  if (what === 'mcp' && name) {
    const cfg = await loadConfig();
    const s = cfg.mcpServers?.[name];
    if (!s) return Response.json({ error: `No MCP server ${name}` }, { status: 404 });
    const e = await reconnect(name, s);
    return Response.json({ [name]: e.error ? { state: 'error', error: e.error, tools: [] } : { state: 'connected', tools: Object.keys(e.tools).map(t => ({ name: t, readOnly: e.readOnly.has(t) })) } });
  }
  return new Response('Unknown', { status: 400 });
}
