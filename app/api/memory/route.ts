import { loadConfig } from '@/lib/config';
import { embedderFor, forgetMemory, listMemories, searchMemory } from '@/lib/memory';

// Backs /memory: GET ?q= searches (or lists the newest), DELETE ?id= forgets one.
export async function GET(req: Request) {
  const c = await loadConfig();
  const q = new URL(req.url).searchParams.get('q')?.trim();
  return Response.json(q ? await searchMemory(q, { workspace: c.workspace, embed: await embedderFor(c).catch(() => undefined), k: 20 }) : listMemories(c.workspace));
}
export async function DELETE(req: Request) {
  const id = Number(new URL(req.url).searchParams.get('id'));
  return Response.json({ ok: Number.isInteger(id) && forgetMemory(id) });
}
