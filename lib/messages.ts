// Legacy saved chats can contain duplicated assistant messages and stale approval parts from the
// pre-originalMessages stream bug. Both the route and the chat loader normalize through here.

type Part = { type?: string; state?: string; toolCallId?: string; input?: unknown; [k: string]: unknown };
type Msg = { role?: string; parts?: Part[]; [k: string]: unknown };

const isToolPart = (p: Part) => typeof p.type === 'string' && p.type.startsWith('tool-');
const isApprovalResponded = (p: Part) => p.state === 'approval-responded';

/** The last step asked the user something, so their answer resumes the turn. A finished step without a question ended at the
 *  server's step limit; sending that back would run it on without one. */
export const lastStepAsksUser = ({ messages }: { messages: { parts: { type: string }[] }[] }) => {
  const parts = messages.at(-1)?.parts ?? [];
  return parts.slice(parts.findLastIndex(p => p.type === 'step-start') + 1).some(p => p.type === 'tool-ask_user' || p.type === 'tool-exit_plan_mode');
};

/** Tool parts compare by call identity/input; state and output are ignored so an old approval part
 *  still counts as a prefix of the resumed part that replaced it. */
const partKey = (p: Part) => isToolPart(p)
  ? `${p.type}:${p.toolCallId ?? ''}:${JSON.stringify(p.input ?? null)}`
  : JSON.stringify(p);

const isPrefix = (older: Part[], newer: Part[]) =>
  older.length <= newer.length && older.every((p, i) => partKey(p) === partKey(newer[i]));

export function normalizeMessages(messages: unknown): Msg[] {
  const list = (Array.isArray(messages) ? messages : []) as Msg[];
  const resolved = new Set<string>();
  for (const m of list) for (const p of m?.parts ?? []) {
    if (typeof p?.state === 'string' && p.state.startsWith('output-') && p.toolCallId) resolved.add(p.toolCallId);
  }
  // Only the last message can carry a live approval response. Drop resolved approvals everywhere and
  // any stale approval response left in older messages.
  let out = list.map((m, i) => ({
    ...m,
    parts: (m?.parts ?? []).filter(p => !(isApprovalResponded(p) && (i < list.length - 1 || (p.toolCallId && resolved.has(p.toolCallId))))),
  }));
  out = out.filter(m => m.parts.length > 0);
  for (let i = 0; i < out.length - 1; i++) {
    if (out[i].role === 'assistant' && out[i + 1].role === 'assistant' && isPrefix(out[i].parts, out[i + 1].parts)) {
      out.splice(i, 1);
      i--;
    }
  }
  return out;
}

/** Remove every approval response; used when a turn fails before the approved tool ran. */
export function stripApprovalResponses(messages: unknown): Msg[] {
  return normalizeMessages((Array.isArray(messages) ? messages : []).map((m: Msg) => ({
    ...m,
    parts: (m?.parts ?? []).filter(p => !isApprovalResponded(p)),
  })));
}
