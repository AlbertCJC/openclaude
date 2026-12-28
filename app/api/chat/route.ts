import { randomBytes } from 'crypto';
import { createUIMessageStream, createUIMessageStreamResponse, streamText, toUIMessageStream, type LanguageModelUsage, type UIMessage, type UIMessageChunk } from 'ai';
import { verifyToolApprovalSignature } from 'ai/internal';
import { loadConfig } from '@/lib/config';
import { prepareAgent } from '@/lib/agent';
import { runWithWorkspace } from '@/lib/tools';
import { addUsage, loadChat } from '@/lib/history';
import { normalizeMessages } from '@/lib/messages';
import { fitContext, latestTodos, learnOverhead, OVERFLOW, roundsDone, shrinkWindow, stoppedNote, trimStep, type CtxStats } from '@/lib/context';
import { runHooks, type Hooks } from '@/lib/hooks';

export const maxDuration = 300;

// The client replays the whole history, approvals included. Signing approval requests (bound to tool name and input)
// means a forged or edited "approved" part in that history is rejected instead of executed.
// ponytail: per-process secret, so approvals still pending when the app restarts must be asked again.
const APPROVAL_SECRET = randomBytes(32);
// A signature proves we issued the request, not that it is unused: stripping the output and resending would rerun the tool.
const USED_APPROVALS = new Set<string>(); // ponytail: grows for the process lifetime; ids are tiny

const AUTH_HINT: Record<number, string> = {
  401: 'API key rejected (401). Check the key for this model\'s provider in Settings → Providers.',
  402: 'Provider says payment is required (402). Check your credits for this provider.',
  403: 'Access denied (403). This key may not have access to the selected model.',
};
const errText = (e: unknown) => {
  const code = (e as { statusCode?: number })?.statusCode;
  return (code && AUTH_HINT[code]) || (e instanceof Error ? e.message : String(e));
};
// #48: after the retry an overflow still reaches the user; tell them what to do instead of the provider's raw error.
const OVERFLOW_MSG = 'This request exceeded the model\u2019s context window. Run /compact to summarize older messages, then resend.';

/** Stop (#76): the turn is over, so stdout has nowhere to add and exit 2 is a no-op; fire and forget. */
export const fireStop = (hooks: Hooks, cwd: string, chatId?: string) =>
  runHooks(hooks, 'Stop', { chat_id: chatId ?? null }, cwd).catch(() => {});

export async function POST(req: Request) {
  const { messages: raw, chatId: id }: { messages: UIMessage[]; chatId?: string } = await req.json();
  const isApproved = (p: unknown) => {
    const x = p as { state?: string; approval?: { approved?: boolean } };
    return x.state === 'approval-responded' && x.approval?.approved === true;
  };
  // The client replays history, and older messages can keep stale approval parts or duplicate assistant
  // messages from old saves. Normalize before validation and model input.
  const messages = normalizeMessages(raw) as unknown as UIMessage[];
  type ApprovalPart = { type?: string; toolName?: string; state?: string; toolCallId?: string; input?: unknown; approval?: { id?: string; approved?: boolean; signature?: string } };
  const parts = messages.flatMap(m => m.parts) as ApprovalPart[];
  const resolved = new Set(parts.filter(p => p.state?.startsWith('output-')).map(p => p.toolCallId));
  for (const p of parts) {
    if (!isApproved(p) || !p.approval?.id || resolved.has(p.toolCallId)) continue;
    // Validate before consuming the id: a forged or edited request must not burn a genuine pending approval.
    const valid = await verifyToolApprovalSignature({
      secret: APPROVAL_SECRET,
      signature: p.approval.signature ?? '',
      approvalId: p.approval.id,
      toolCallId: p.toolCallId ?? '',
      toolName: p.toolName ?? (p.type ?? '').replace(/^tool-/, ''),
      input: p.input,
    });
    if (!valid) continue; // streamText rejects the signature without the id entering USED_APPROVALS
    if (USED_APPROVALS.has(p.approval.id)) return new Response('This tool approval was already used.', { status: 400 });
    USED_APPROVALS.add(p.approval.id);
  }
  const c = await loadConfig();
  const last = messages.at(-1);
  const prompt = last?.role === 'user' ? last.parts.map(p => (p.type === 'text' ? p.text : '')).join('') : '';
  let a;
  const meta = last?.role === 'user' ? (last.metadata as { skill?: string; skillText?: string } | undefined) : undefined;
  const skill = meta?.skill; // grants that skill's allowed-tools this turn
  const skillText = meta?.skillText; // skill body, delivered to the model via the system prompt (kept out of the visible chat)
  try { a = await prepareAgent(c, prompt, { skill, chatId: id }); } catch (e) { return new Response((e as Error).message, { status: 400 }); }
  if (a.blocked) return new Response(`Blocked by UserPromptSubmit hook: ${a.blocked}`, { status: 400 });

  let stoppedAt = 0; // steps taken when the step limit, not the model, ended the turn
  const outOfRounds = roundsDone(latestTodos(messages));
  const run = async (force: boolean) => {
    const startedAt = Date.now();
    const systemWithSkill = skillText ? `${a.system}\n\n# Skill: ${skill ?? 'skill'}\n${skillText}` : a.system;
    const ctx = await fitContext({ chatId: id, messages, cfg: c, model: a.model, system: systemWithSkill, memories: a.memories, toolCount: Object.keys(a.tools).length, force });
    ctx.stats.notice = [a.notice, ctx.stats.notice].filter(Boolean).join('\n') || undefined;
    const overhead = ctx.stats.parts.toolDefs;
    let lastStep: LanguageModelUsage | undefined;
    const result = streamText({
      model: a.model, providerOptions: a.providerOptions,
      system: ctx.summary ? `${systemWithSkill}\n\n# Earlier conversation (summary; older messages were compacted)\n${ctx.summary}` : systemWithSkill,
      messages: ctx.messages,
      tools: a.tools,
      stopWhen: o => { const stop = outOfRounds(o); if (stop) stoppedAt = o.steps.length; return stop; },
      abortSignal: req.signal, // Stop in the browser must end the steps still to come
      prepareStep: trimStep(ctx.stats.window, overhead + ctx.stats.parts.system + ctx.stats.parts.summary),
      toolApproval: a.toolApproval,
      experimental_toolApprovalSecret: APPROVAL_SECRET,
      onError: ({ error }) => { if (!OVERFLOW.test(errText(error))) console.error(error); }, // overflow is retried below
      onStepFinish: s => { lastStep = s.usage; },
      onFinish: ({ totalUsage, steps, finishReason }) => {
        if (finishReason !== 'error') fireStop(a.hooks, c.workspace, id); // a failed/overflow stream is retried, not a finished turn
        if (!id) return;
        addUsage(id, totalUsage.inputTokens ?? 0, totalUsage.outputTokens ?? 0)
          .then(() => learnOverhead(id, steps[0]?.usage.inputTokens, ctx.estimateNoOverhead)).catch(() => {});
      },
    });
    // The context meter: an estimate when the reply starts, the provider's real count for the last step when it ends.
    const meta = (s: CtxStats, timing?: { startedAt: number; finishedAt?: number }) => ({ context: s, ...(timing ? { timing } : {}) });
    // #121: errText is for failed requests. A failed tool call keeps the text the model read, or the history sent back
    // no longer matches the reasoning in it and providers that check (Anthropic preserved thinking) reject the chat.
    return toUIMessageStream({ stream: result.stream, originalMessages: messages, onError: errText, redactToolErrors: false, messageMetadata: ({ part }) => {
      if (part.type === 'start') return meta(ctx.stats, { startedAt });
      if (part.type === 'finish') {
        const timing = { startedAt, finishedAt: Date.now() };
        if (lastStep?.inputTokens) {
          const out = lastStep.outputTokens ?? 0; // the reply itself is context for the next turn
          return meta({ ...ctx.stats, parts: { ...ctx.stats.parts, messages: ctx.stats.parts.messages + out }, used: lastStep.inputTokens + out, real: true }, timing);
        }
        return { timing };
      }
    } });
  };

  // An overflow error arrives as the first chunk after start/start-step, before anything reaches the user: shrink, compact, retry once.
  // #13: every path lookup during this stream (jail, touchesProtected, exec, jobs) resolves against this
  // chat's workspace via AsyncLocalStorage, so parallel chats in different folders can't clobber each other.
  const stream = createUIMessageStream({ onError: errText, execute: ({ writer }) => runWithWorkspace(c.workspace, async () => {
    // The retry check above needs the raw provider text; the user-facing copy is rewritten only as it leaves.
    const emit = (v: UIMessageChunk) => {
      if (v.type === 'finish' && stoppedAt) {
        writer.write({ type: 'text-start', id: 'step-limit' });
        writer.write({ type: 'text-delta', id: 'step-limit', delta: stoppedNote(stoppedAt) });
        writer.write({ type: 'text-end', id: 'step-limit' });
      }
      writer.write(v.type === 'error' && OVERFLOW.test(v.errorText) ? { ...v, errorText: OVERFLOW_MSG } : v);
    };
    for (let attempt = 0; attempt < 2; attempt++) {
      const reader = (await run(attempt > 0)).getReader();
      const held: UIMessageChunk[] = [];
      let live = false, retry = false;
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        if (live) { emit(value); continue; }
        if (value.type === 'error' && attempt === 0 && OVERFLOW.test(value.errorText)) { retry = true; await reader.cancel(); break; }
        held.push(value);
        if (value.type !== 'start' && value.type !== 'start-step') { live = true; held.forEach(emit); held.length = 0; }
      }
      if (!retry) { held.forEach(emit); return; }
      if (id) await shrinkWindow(c, id);
    }
  }) });
  return createUIMessageStreamResponse({ stream });
}

/** GET /api/chat?id= → the rolling summary, for the context meter's "View summary". */
export async function GET(req: Request) {
  const id = new URL(req.url).searchParams.get('id');
  const chat = id ? await loadChat(id).catch(() => null) : null;
  return Response.json({ summary: chat?.summary ?? null, summaryAt: chat?.summaryAt ?? null });
}
