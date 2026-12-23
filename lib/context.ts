// Keeps each request inside the model's context window. The client keeps the full transcript; this only shapes what the model sees:
// [rolling summary of older turns] + [older turns with big tool outputs clipped] + [last KEEP_TURNS turns verbatim].
import { convertToModelMessages, generateText, type LanguageModel, type ModelMessage, type UIMessage } from 'ai';
import { loadChat, saveChat, type Chat } from './history';
import { effectiveWindow, type Config } from './config';
import { PROMPTS } from './commands';
import { embedderFor, KINDS, reconcile, type Fact } from './memory';
import { loadHooks, runHooks } from './hooks';

export const COMPACT_AT = 0.75;
export const KEEP_TURNS = 4;
const OLD_TOOL_CHARS = 1500;

export type CtxParts = { system: number; toolDefs: number; memories: number; summary: number; messages: number; toolOutputs: number };
export type CtxStats = { window: number; used: number; parts: CtxParts; summarized: number; summaryAt?: number; compactedNow: number; real?: boolean };

type Part = { type: string; text?: string; input?: unknown; output?: unknown; toolName?: string; state?: string };
const str = (v: unknown) => (v == null ? '' : typeof v === 'string' ? v : JSON.stringify(v));
const isTool = (p: Part) => p.type.startsWith('tool-') || p.type === 'dynamic-tool';
const toolName = (p: Part) => (p.type === 'dynamic-tool' ? p.toolName ?? 'tool' : p.type.slice(5));
const clip = (s: string, n: number, why = '') => (s.length > n ? `${s.slice(0, n)}\n…[${s.length - n} chars trimmed${why}]` : s);
export const tokens = (chars: number) => Math.ceil(chars / 4); // ponytail: chars/4; the learned per-chat overhead absorbs the error

export function sizes(msgs: UIMessage[]) {
  let text = 0, tools = 0;
  for (const m of msgs) for (const p of m.parts as Part[]) {
    if (isTool(p)) tools += str(p.input).length + str(p.output).length;
    else if (p.type === 'text' || p.type === 'reasoning') text += p.text?.length ?? 0;
  }
  return { text, tools };
}

/** [older, last `keep` turns], cut just before a user message so a turn (and its tool calls) is never split. */
export function splitAtTurn(msgs: UIMessage[], keep: number): [UIMessage[], UIMessage[]] {
  let seen = 0;
  for (let i = msgs.length - 1; i >= 0; i--) if (msgs[i].role === 'user' && ++seen === keep) return [msgs.slice(0, i), msgs.slice(i)];
  return [[], msgs];
}

/** Older turns: artifact HTML becomes a placeholder and long tool outputs are clipped. The model saw them in full when they were fresh. */
export function shrink(msgs: UIMessage[]): UIMessage[] {
  return msgs.map(m => ({ ...m, parts: (m.parts as Part[]).map(p => {
    if (!isTool(p)) return p;
    const q = { ...p };
    const html = (p.input as { html?: string } | undefined)?.html;
    if (toolName(p) === 'create_artifact' && html) q.input = { ...(p.input as object), html: `[artifact HTML, ${html.length} chars, omitted]` };
    const out = str(p.output);
    if (out.length > OLD_TOOL_CHARS) q.output = clip(out, OLD_TOOL_CHARS, ' from an earlier turn');
    return q;
  }) as UIMessage['parts'] }));
}

const render = (msgs: UIMessage[]) => msgs.map(m => `${m.role.toUpperCase()}:\n${(m.parts as Part[]).map(p =>
  isTool(p) ? `[tool ${toolName(p)}] ${clip(str(p.input), 400)} -> ${clip(str(p.output ?? p.state), 800)}` : p.type === 'text' ? p.text : '').filter(Boolean).join('\n')}`).join('\n\n');

export const parseFacts = (t: string): Fact[] => [...t.matchAll(/^\s*[-*]\s*\[(\w+)\]\s*(.+)$/gm)]
  .map(m => ({ kind: (KINDS as readonly string[]).includes(m[1].toLowerCase()) ? m[1].toLowerCase() : 'fact', text: m[2].trim() }));

/** Fold `old` into the previous summary, in chunks that fit the summarizer. Also returns durable facts for long-term memory.
 * `hookCtx` (PreCompact stdout, #76) is extra context for the summarizer. */
export async function summarize(model: LanguageModel, prev: string | undefined, old: UIMessage[], budgetChars: number, hookCtx = '') {
  const chunks: string[] = [];
  let cur = '';
  for (const m of old) {
    const r = render([m]).slice(0, budgetChars);
    if (cur && cur.length + r.length > budgetChars) { chunks.push(cur); cur = ''; }
    cur += (cur ? '\n\n' : '') + r;
  }
  if (cur) chunks.push(cur);
  let summary = prev ?? '';
  const facts: Fact[] = [];
  for (const c of chunks) {
    const { text } = await generateText({ model, system: PROMPTS.compact,
      prompt: `${hookCtx ? `<hook_context>\n${hookCtx}\n</hook_context>\n\n` : ''}${summary ? `<previous_summary>\n${summary}\n</previous_summary>\n\n` : ''}<conversation>\n${c}\n</conversation>` });
    const [s, f = ''] = text.split(/^\s*FACTS:\s*$/m);
    if (!s.trim()) throw new Error('Summarizer returned nothing');
    summary = s.trim();
    for (const x of parseFacts(f)) if (!facts.some(y => y.text === x.text)) facts.push(x);
  }
  return { summary, facts };
}

/** The window to fit this chat into: the model's, or less if this chat has overflowed it before. */
const chatWindow = (c: Config, chat: Chat | null) => Math.min(effectiveWindow(c), chat?.windowCaps?.[c.model] ?? Infinity);
/** The model rejected the prompt as too long: use a smaller window for it in this chat, so the next estimate compacts earlier. */
export async function shrinkWindow(c: Config, chatId: string) {
  const chat = await loadChat(chatId).catch(() => null);
  const half = Math.max(2000, Math.floor(chatWindow(c, chat) / 2));
  await saveChat({ id: chatId, windowCaps: { ...chat?.windowCaps, [c.model]: half } });
}

type FitOpts = { chatId?: string; messages: UIMessage[]; cfg: Config; model: LanguageModel; system: string; memories?: string; toolCount?: number; force?: boolean };
export async function fitContext(o: FitOpts) {
  const chat = o.chatId ? await loadChat(o.chatId).catch(() => null) : null;
  const window = chatWindow(o.cfg, chat);
  const overhead = chat?.overhead ?? (o.toolCount ?? 0) * 120; // tool schemas etc., learned from real usage after the first reply
  const memories = o.memories ?? '';
  let { summary, summaryUpTo: upTo, summaryAt: at } = chat ?? {};
  let start = upTo ? o.messages.findIndex(m => m.id === upTo) + 1 : 0;
  if (upTo && start === 0) { summary = upTo = at = undefined; } // history was edited before the summary point, so it no longer applies

  const measure = (rest: UIMessage[]) => {
    const [old, recent] = splitAtTurn(rest, KEEP_TURNS);
    const view = [...shrink(old), ...recent];
    const s = sizes(view);
    const parts: CtxParts = { system: tokens(o.system.length), toolDefs: overhead, memories: tokens(memories.length), summary: tokens(summary?.length ?? 0), messages: tokens(s.text), toolOutputs: tokens(s.tools) };
    return { view, parts, used: Object.values(parts).reduce((a, b) => a + b, 0) };
  };
  let rest = o.messages.slice(start), m = measure(rest), compactedNow = 0;
  if (o.force || m.used > COMPACT_AT * window) {
    // PreCompact (#76): stdout goes to the summarizer as extra context; hook failures never block compaction.
    const hookCtx = await loadHooks(o.cfg)
      .then(h => runHooks(h, 'PreCompact', { trigger: o.force ? 'manual' : 'auto' }, o.cfg.workspace))
      .catch(() => ({ context: '' })).then(r => r.context);
    for (const keep of o.force ? [1] : [KEEP_TURNS, 1]) {
      const [old] = splitAtTurn(rest, keep);
      if (!old.length) continue;
      try {
        const r = await summarize(o.model, summary, old, window * 2, hookCtx);
        summary = r.summary; upTo = old.at(-1)!.id; at = Date.now();
        compactedNow += old.length; start += old.length;
        rest = rest.slice(old.length); m = measure(rest);
        if (o.chatId) await saveChat({ id: o.chatId, summary, summaryUpTo: upTo, summaryAt: at });
        if (o.cfg.memory !== false && r.facts.length) {
          const embed = await embedderFor(o.cfg).catch(() => undefined);
          reconcile(r.facts, { workspace: o.cfg.workspace, chatId: o.chatId, embed, model: o.model }).catch(() => {});
        }
      } catch { break; } // ponytail: a failed summary sends the turn uncompacted; if that overflows, the route forces a retry
      if (m.used <= COMPACT_AT * window) break;
    }
  }
  const stats: CtxStats = { window, used: m.used, parts: m.parts, summarized: start, summaryAt: at, compactedNow };
  return { messages: await convertToModelMessages(m.view), summary, stats, estimateNoOverhead: m.used - overhead };
}

/** Learn this chat's fixed overhead (tool schemas, tokenizer error) from the provider's real input count for step 1. */
export async function learnOverhead(chatId: string | undefined, realInput: number | undefined, estimateNoOverhead: number) {
  if (!chatId || !realInput) return;
  await saveChat({ id: chatId, overhead: Math.max(0, Math.round(realInput - estimateNoOverhead)) });
}

/** prepareStep: if one turn's own tool calls push the payload past 90%, clip tool results older than the last two messages. */
export const trimStep = (window: number, overhead = 0) => ({ messages }: { messages: ModelMessage[] }) => {
  if (tokens(JSON.stringify(messages).length) + overhead < 0.9 * window) return undefined;
  return { messages: messages.map((msg, i) => i >= messages.length - 2 || msg.role !== 'tool' ? msg : { ...msg, content: msg.content.map(c => {
    if (c.type !== 'tool-result' || (c.output.type !== 'text' && c.output.type !== 'json')) return c;
    const s = str(c.output.value);
    return s.length > OLD_TOOL_CHARS ? { ...c, output: { type: 'text' as const, value: clip(s, OLD_TOOL_CHARS, ' to fit the context window') } } : c;
  }) }) as ModelMessage[] };
};

export const OVERFLOW = /context.{0,20}(length|window|limit)|maximum.{0,30}tokens|too (long|many tokens)|prompt is too long|reduce the length/i;
