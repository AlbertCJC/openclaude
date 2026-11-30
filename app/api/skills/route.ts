import { loadConfig } from '@/lib/config';
import { listSkills, loadSkill } from '@/lib/skills';

export async function GET() {
  const c = await loadConfig();
  return Response.json((await listSkills(c)).filter(s => s.user).map(({ name, description, source, argHint }) => ({ name, description, source, argHint })));
}

/** The user typed /name args: expand the skill here (user-invoked skills may be disable-model-invocation). */
export async function POST(req: Request) {
  const { name, args } = (await req.json()) as { name: string; args?: string };
  try { return Response.json({ text: (await loadSkill(await loadConfig(), name, args ?? '', 'user')).text }); }
  catch (e) { return new Response((e as Error).message, { status: 400 }); }
}
