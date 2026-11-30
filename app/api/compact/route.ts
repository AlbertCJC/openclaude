import type { UIMessage } from 'ai';
import { loadConfig } from '@/lib/config';
import { prepareAgent } from '@/lib/agent';
import { fitContext } from '@/lib/context';

// /compact and the context meter's "Compact now": summarize everything but the last turn. The stored transcript is not touched.
export async function POST(req: Request) {
  const { messages, chatId }: { messages: UIMessage[]; chatId: string } = await req.json();
  const c = await loadConfig();
  try {
    const a = await prepareAgent(c);
    const { stats } = await fitContext({ chatId, messages, cfg: c, model: a.model, system: a.system, memories: a.memories, toolCount: Object.keys(a.tools).length, force: true });
    return Response.json(stats);
  } catch (e) { return new Response((e as Error).message, { status: 400 }); }
}
