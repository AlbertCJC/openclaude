import { mkdir, writeFile } from 'fs/promises';
import path from 'path';
import { loadConfig } from '@/lib/config';

const MAX = 25 * 1024 * 1024;

/** POST multipart `file` → saved under <workspace>/.openclaude/uploads, returns its workspace-relative path for an @-reference. */
export async function POST(req: Request) {
  const { workspace } = await loadConfig();
  if (!workspace) return new Response('Pick a workspace folder first.', { status: 400 });
  const f = (await req.formData()).get('file');
  if (!(f instanceof File)) return new Response('No file.', { status: 400 });
  if (f.size > MAX) return new Response(`${f.name} is over 25 MB.`, { status: 413 });
  const safe = path.basename(f.name).replace(/[^\w.\- ]/g, '_').replace(/^\.+/, '') || 'file';
  const rel = path.posix.join('.openclaude/uploads', `${Date.now()}-${safe}`);
  await mkdir(path.join(workspace, '.openclaude/uploads'), { recursive: true });
  await writeFile(path.join(workspace, rel), Buffer.from(await f.arrayBuffer()));
  return Response.json({ path: rel });
}
