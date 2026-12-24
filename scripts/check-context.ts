// Context window: turn splitting, pruning, auto-compaction through POST /api/chat, overflow retry, meter metadata. Run: npm test
import assert from 'assert';
import fs from 'fs';
import http from 'http';
import os from 'os';
import path from 'path';
import type { AddressInfo } from 'net';
import type { ModelMessage, UIMessage } from 'ai';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-ctx-'));
const ws = path.join(dir, 'ws');
fs.mkdirSync(ws);
process.env.OPENCLAUDE_DATA = path.join(dir, 'data'); // DATA is read at module load
fs.mkdirSync(process.env.OPENCLAUDE_DATA);

// Fake OpenAI-compatible model. Non-streaming calls are the summarizer; streaming calls are the chat turn.
const sse = (chunks: object[]) => chunks.map(c => `data: ${JSON.stringify({ id: '1', object: 'chat.completion.chunk', created: 0, model: 'x', ...c })}\n\n`).join('') + 'data: [DONE]\n\n';
const turns: { messages: { role: string; content: unknown }[] }[] = [];
const sumBodies: string[] = []; // non-streaming requests: the summarizer, memory reconcile
let summaries = 0, overflowLeft = 0; // streaming calls left that the model rejects as too long
let play: ((n: number) => [string, object] | null) | null = null, played = 0; // tool call for the n-th streaming request; null = plain text
const model = http.createServer((req, res) => {
  let body = '';
  req.on('data', d => (body += d));
  req.on('end', () => {
    const b = JSON.parse(body);
    if (!b.stream) sumBodies.push(JSON.stringify(b));
    if (!b.stream && b.max_tokens === 20) { // memory reconcile's ADD/UPDATE/NOOP decision
      res.writeHead(200, { 'Content-Type': 'application/json' });
      return res.end(JSON.stringify({ id: 'd', object: 'chat.completion', created: 0, model: 'x', choices: [{ index: 0, finish_reason: 'stop', message: { role: 'assistant', content: 'NOOP' } }] }));
    }
    if (!b.stream) {
      summaries++;
      res.writeHead(200, { 'Content-Type': 'application/json' });
      return res.end(JSON.stringify({ id: 's', object: 'chat.completion', created: 0, model: 'x', choices: [{ index: 0, finish_reason: 'stop',
        message: { role: 'assistant', content: `## Goal\n- SUMMARY-MARK ${summaries}\nFACTS:\n- [decision] The project uses a quokka mascot` } }] }));
    }
    if (overflowLeft > 0) {
      overflowLeft--;
      res.writeHead(400, { 'Content-Type': 'application/json' });
      return res.end(JSON.stringify({ error: { message: "This model's maximum context length is 20000 tokens. Please reduce the length of the messages." } }));
    }
    turns.push(b);
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    const call = play?.(++played);
    if (call) return res.end(sse([{ choices: [{ index: 0, delta: { role: 'assistant', tool_calls: [{ index: 0, id: `call_${played}`, type: 'function', function: { name: call[0], arguments: JSON.stringify(call[1]) } }] }, finish_reason: null }] },
      { choices: [{ index: 0, delta: {}, finish_reason: 'tool_calls' }] }]));
    res.end(sse([{ choices: [{ index: 0, delta: { role: 'assistant', content: 'done' }, finish_reason: null }] },
      { choices: [{ index: 0, delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 9000, completion_tokens: 5, total_tokens: 9005 } }]));
  });
});

const text = (id: string, role: 'user' | 'assistant', t: string): UIMessage => ({ id, role, parts: [{ type: 'text', text: t }] });
const history = (n: number, size: number) => Array.from({ length: n }, (_, i) => [text(`u${i}`, 'user', `question ${i} ${'q'.repeat(size)}`), text(`a${i}`, 'assistant', `answer ${i} ${'a'.repeat(size)}`)]).flat();

async function units() {
  const c = await import('../lib/context');
  const tool = { type: 'tool-bash', toolCallId: 't1', state: 'output-available', input: { command: 'ls' }, output: 'o'.repeat(5000) };
  const msgs: UIMessage[] = [text('u1', 'user', 'a'), { id: 'a1', role: 'assistant', parts: [tool as never] }, text('u2', 'user', 'b'), text('a2', 'assistant', 'c'), text('u3', 'user', 'd')];
  const [old, recent] = c.splitAtTurn(msgs, 2);
  assert.deepStrictEqual(old.map(m => m.id), ['u1', 'a1']);
  assert.deepStrictEqual(recent.map(m => m.id), ['u2', 'a2', 'u3']);
  assert.deepStrictEqual(c.splitAtTurn(msgs, 9)[0], []);

  const art = { id: 'x', role: 'assistant', parts: [{ type: 'tool-create_artifact', toolCallId: 't2', state: 'output-available', input: { title: 'T', html: '<p>'.repeat(3000) }, output: 'shown' }] } as never as UIMessage;
  const [s1, s2] = c.shrink([msgs[1], art]).map(m => m.parts[0] as unknown as { input: { html?: string }; output: string });
  assert(s1.output.length < 1700 && s1.output.includes('trimmed'), 'old tool output not clipped');
  assert(/^\[artifact HTML, 9000 chars/.test(s2.input.html!), s2.input.html);
  assert.strictEqual((msgs[1].parts[0] as unknown as { output: string }).output.length, 5000, 'shrink mutated the transcript');

  assert.deepStrictEqual(c.parseFacts('x\n- [preference] Uses pnpm\n* [weird] Kind falls back'), [{ kind: 'preference', text: 'Uses pnpm' }, { kind: 'fact', text: 'Kind falls back' }]);

  const big: ModelMessage[] = [
    { role: 'tool', content: [{ type: 'tool-result', toolCallId: 'a', toolName: 'bash', output: { type: 'text', value: 'z'.repeat(40000) } }] },
    { role: 'user', content: 'hi' }, { role: 'assistant', content: 'ok' }];
  assert.strictEqual(c.trimStep(100000)({ messages: big }), undefined);
  const trimmed = c.trimStep(5000)({ messages: big })!.messages[0].content[0] as { output: { value: string } };
  assert(trimmed.output.value.length < 1700, 'prepareStep did not clip');
  // read_output: the trim note's id gives back the original, in sections, and trimming a trimmed text again keeps that id.
  const idOf = (s: string) => /read_output id=([0-9a-f]{16})\]$/.exec(s)![1];
  const orig = Array.from({ length: 9000 }, (_, i) => i % 10).join('');
  const long = (t: string): ModelMessage[] => [{ role: 'tool', content: [{ type: 'tool-result', toolCallId: 'a', toolName: 'bash', output: { type: 'text', value: t } }] }, ...big.slice(1)];
  const once = (c.trimStep(100)({ messages: long(orig) })!.messages[0].content[0] as typeof trimmed).output.value;
  const twice = (c.trimStep(100)({ messages: long(once) })!.messages[0].content[0] as typeof trimmed).output.value;
  assert.strictEqual(twice, once, 'a trimmed text was trimmed again');
  assert(c.readOutput(idOf(once)).startsWith(`${orig.slice(0, 6000)}\n…[chars 0-6000 of 9000; use offset 6000`));
  assert.strictEqual(c.readOutput(idOf(once), 6000), orig.slice(6000));
  assert(/Nothing at offset/.test(c.readOutput(idOf(once), 9000)) && /No saved output/.test(c.readOutput('nope')));
  assert.strictEqual(c.readOutput(idOf(s1.output)), 'o'.repeat(5000), 'an earlier turn is readable too');

  // Long tool inputs go only when shortening outputs was not enough.
  const wrote: ModelMessage[] = [{ role: 'assistant', content: [{ type: 'tool-call', toolCallId: 'w', toolName: 'write_file', input: { path: 'a.txt', content: orig } }] }, ...big.slice(1)];
  const slim = (c.trimStep(100)({ messages: wrote })!.messages[0].content[0] as unknown as { input: { path: string; content: string } }).input;
  assert(slim.path === 'a.txt' && slim.content.length < 1700 && c.readOutput(idOf(slim.content), 6000) === orig.slice(6000));

  // Rounds: 20 steps, more only while tasks are open and the last round completed one, 100 at most.
  const todo = (...done: boolean[]) => done.map((d, i) => ({ content: `t${i}`, status: d ? 'completed' : 'pending' }));
  const steps = (n: number, at: Record<number, unknown>) => ({ steps: Array.from({ length: n }, (_, i) => ({ toolCalls: [at[i + 1] ? { toolName: 'todo_write', input: { todos: at[i + 1] } } : { toolName: 'grep' }] })) });
  const stop = c.roundsDone();
  assert.strictEqual(stop(steps(19, {})), false);
  assert.strictEqual(stop(steps(20, {})), true, 'no task list');
  assert.strictEqual(stop(steps(20, { 5: todo(false, false) })), true, 'nothing completed');
  assert.strictEqual(stop(steps(20, { 5: todo(true, false) })), false);
  assert.strictEqual(stop(steps(20, { 5: todo(true, true) })), true, 'nothing left to do');
  assert.strictEqual(stop(steps(20, { 5: 'junk' })), true);
  assert.strictEqual(stop(steps(40, { 5: todo(true, false), 30: todo(true, false) })), true, 'repeating the list is not progress');
  assert.strictEqual(stop(steps(100, { 5: todo(true, false, false), 90: todo(true, true, false) })), true, 'the hard limit');
  assert.strictEqual(c.roundsDone(todo(true, false))(steps(20, { 5: todo(true, false) })), true, 'completed before this request');

  // The page resumes a finished step only when the user answered something in it.
  const { lastStepAsksUser } = await import('../lib/messages');
  const parts = (...types: string[]) => ({ messages: [{ parts: types.map(type => ({ type })) }] });
  assert(lastStepAsksUser(parts('step-start', 'tool-grep', 'step-start', 'tool-ask_user')) && lastStepAsksUser(parts('tool-exit_plan_mode')));
  assert(!lastStepAsksUser(parts('step-start', 'tool-ask_user', 'step-start', 'tool-grep')) && !lastStepAsksUser({ messages: [] }));
  console.log('context units ok');
}

async function main() {
  await units();
  await new Promise<void>(r => model.listen(0, '127.0.0.1', r));
  const port = (model.address() as AddressInfo).port;
  const cfgFile = path.join(process.env.OPENCLAUDE_DATA!, 'config.json');
  fs.writeFileSync(cfgFile, JSON.stringify({
    workspace: ws, model: 'oc_test/x', mode: 'ask', contextWindow: 20000,
    custom: [{ id: 'oc_test', name: 'test', baseURL: `http://127.0.0.1:${port}/v1`, keyName: 'K', example: 'oc_test/x', local: true }],
    // #19 PreCompact: stdout reaches the summarizer; the second hook blocks (exit 2) but must not
    // stop compaction — fitContext only reads context, never blocked.
    hooks: { PreCompact: [
      { command: `node -e "process.stdout.write('PRECOMPACT-OK')"` },
      { command: `node -e "process.stderr.write('refused'); process.exit(2)"` },
    ] },
  }));
  const { POST } = await import('../app/api/chat/route');
  const { saveChat, loadChat } = await import('../lib/history');

  // #14: /api/chats writes data/chats to disk (the original complaint), lists it for the sidebar and reloads it.
  const { PUT: putChat, GET: getChats } = await import('../app/api/chats/route');
  await putChat(new Request('http://127.0.0.1/api/chats', { method: 'PUT', body: JSON.stringify({ id: 'persist1', title: 'Persisted', updated: 123, messages: [{ id: 'm1', role: 'user', parts: [{ type: 'text', text: 'hi' }] }] }) }));
  assert(fs.existsSync(path.join(process.env.OPENCLAUDE_DATA!, 'chats', 'persist1.json')), 'chat file must exist on disk');
  const listed = await (await getChats(new Request('http://127.0.0.1/api/chats'))).json();
  assert(listed.some((c: { id: string }) => c.id === 'persist1'), 'sidebar list includes the saved chat');
  // The server can write to a chat (learned window, summary) before the page ever saved it.
  await saveChat({ id: 'unsaved1', overhead: 5 });
  assert(!(await (await getChats(new Request('http://127.0.0.1/api/chats'))).json()).some((c: { id: string }) => c.id === 'unsaved1'), 'a chat without messages would crash the sidebar');
  const back = await (await getChats(new Request('http://127.0.0.1/api/chats?id=persist1'))).json();
  assert.strictEqual(back.title, 'Persisted', 'reload after restart reads the same file');
  const chat = async (chatId: string, messages: UIMessage[], signal?: AbortSignal) => {
    const r = await POST(new Request('http://127.0.0.1/api/chat', { method: 'POST', signal, body: JSON.stringify({ chatId, messages }) }));
    return (await r.text()).split('\n').filter(l => l.startsWith('data: {')).map(l => JSON.parse(l.slice(6)));
  };

  // 1. A 30-turn chat (~45k tokens) in a 20k window: older turns are summarized, the last 4 go verbatim, the transcript is untouched.
  const long = [...history(30, 3000), text('u30', 'user', 'what next?')];
  await saveChat({ id: 'ctx1', title: 't', updated: 1, messages: long });
  const ev = await chat('ctx1', long);
  assert(ev.some(e => e.type === 'text-delta' && e.delta === 'done'), JSON.stringify(ev).slice(0, 400));
  const sent = turns.at(-1)!.messages;
  assert(String(sent[0].content).includes('SUMMARY-MARK'), 'summary missing from system prompt');
  assert.strictEqual(sent.filter(m => m.role === 'user').length, 4, `sent ${sent.filter(m => m.role === 'user').length} user turns`);
  const saved = await loadChat('ctx1');
  assert(saved.summary?.includes('SUMMARY-MARK') && saved.summaryUpTo === 'a26', `${saved.summaryUpTo}`);
  assert.deepStrictEqual(saved.messages, long, 'stored transcript changed');
  const start = ev.find(e => e.type === 'start')?.messageMetadata?.context;
  const finish = ev.find(e => e.type === 'finish')?.messageMetadata?.context;
  assert(start && start.window === 20000 && start.compactedNow === 54 && start.summarized === 54 && !start.real, JSON.stringify(start));
  assert(finish?.real && finish.used === 9005, JSON.stringify(finish));
  // #19: PreCompact hook stdout lands in the summarizer prompt; the exit-2 hook after it must not stop compaction.
  assert(sumBodies.some(s => s.includes('<hook_context>') && s.includes('PRECOMPACT-OK')), 'PreCompact hook stdout must reach the summarizer');

  // 2. Next turn reuses the summary without summarizing again (still under 75%).
  const n = summaries;
  await chat('ctx1', [...long, text('a30', 'assistant', 'done'), text('u31', 'user', 'ok')]);
  assert.strictEqual(summaries, n, 'summarized again although the rolling summary covered it');

  // 3. The model rejects the prompt as too long: the window is halved, the chat is force-compacted and the turn retried once.
  const settings = fs.readFileSync(cfgFile, 'utf8');
  const short = history(3, 100).concat(text('u3', 'user', 'go'));
  overflowLeft = 1;
  const ev2 = await chat('ctx2', short);
  assert(ev2.some(e => e.type === 'text-delta' && e.delta === 'done') && !ev2.some(e => e.type === 'error'), JSON.stringify(ev2).slice(0, 400));
  assert.strictEqual(ev2.filter(e => e.type === 'start').length, 1, 'start chunk from the failed attempt leaked');
  assert.deepStrictEqual((await loadChat('ctx2')).windowCaps, { 'oc_test/x': 10000 }, 'the smaller window belongs to this chat');
  assert.strictEqual(fs.readFileSync(cfgFile, 'utf8'), settings, 'an overflow must not change the settings');
  const windowOf = (e: { type: string; messageMetadata?: { context?: { window: number } } }[]) => e.find(x => x.type === 'start')?.messageMetadata?.context?.window;
  assert.strictEqual(windowOf(await chat('ctx2', short)), 10000);
  assert.strictEqual(windowOf(await chat('ctx3', history(1, 10).concat(text('u1', 'user', 'go')))), 20000);
  assert((await loadChat('ctx2')).summary?.includes('SUMMARY-MARK'));

  // 4. Facts from the summary reach long-term memory (written in the background).
  const { searchMemory } = await import('../lib/memory');
  let hits: unknown[] = [];
  for (let i = 0; i < 20 && !hits.length; i++) { await new Promise(r => setTimeout(r, 100)); hits = await searchMemory('quokka mascot', { workspace: ws }); }
  assert(hits.length, 'summary facts were not saved to memory');

  // 5. Both attempts overflow: the user gets a /compact hint instead of the provider's raw error (#48).
  overflowLeft = 2;
  const ev3 = await chat('ctx3', short);
  const bad = ev3.find(e => e.type === 'error');
  assert(bad && /\/compact/.test(bad.errorText) && !/maximum context length/i.test(bad.errorText), JSON.stringify(ev3).slice(0, 400));

  // 6. Open tasks from the summarized part reach the model word for word.
  const planned = history(30, 3000);
  (planned[1].parts as unknown[]).push({ type: 'tool-todo_write', toolCallId: 'td', state: 'output-available', output: 'ok',
    input: { todos: [{ content: 'Ship the quokka page', status: 'in_progress' }, { content: 'Old step', status: 'completed' }] } });
  await chat('ctx4', [...planned, text('u30', 'user', 'go on')]);
  const pinned = String(turns.at(-1)!.messages[0].content);
  assert(pinned.includes('- [in_progress] Ship the quokka page') && !pinned.includes('Old step'), 'open tasks lost in the summary');

  // 7. A turn runs on past 20 steps while it completes tasks, and says so when a limit ends it.
  const turn = async (id: string, script: typeof play, signal?: AbortSignal) => {
    play = script; played = 0;
    const out = await chat(id, [text('u0', 'user', 'go')], signal);
    play = null;
    return { calls: played, said: out.filter(e => e.type === 'text-delta').map(e => e.delta).join(''), errors: out.filter(e => e.type === 'error') };
  };
  const list = (done: number) => ['todo_write', { todos: Array.from({ length: 9 }, (_, i) => ({ content: `t${i}`, status: i < done ? 'completed' : 'pending' })) }] as [string, object];
  const look = ['list_files', {}] as [string, object];
  const finished = await turn('r1', n => (n > 45 ? null : n % 20 === 10 ? list(Math.ceil(n / 20)) : look));
  assert(finished.calls === 46 && finished.said === 'done' && !finished.errors.length, `${JSON.stringify(finished)}`);
  const stuck = await turn('r2', n => (n === 1 ? list(0) : look));
  assert(stuck.calls === 20 && /Stopped after 20 steps/.test(stuck.said), JSON.stringify(stuck));
  const endless = await turn('r3', n => (n % 20 === 10 ? list(Math.ceil(n / 20)) : look));
  assert(endless.calls === 100 && /Stopped after 100 steps/.test(endless.said), JSON.stringify(endless));

  // 8. Stop in the browser ends the steps still to come.
  const ac = new AbortController();
  await turn('r4', n => { if (n === 3) ac.abort(); return n % 20 === 10 ? list(Math.ceil(n / 20)) : look; }, ac.signal).catch(() => {});
  const after = played;
  await new Promise(r => setTimeout(r, 500));
  assert(after <= 4 && played === after, `${played} model calls after Stop`);

  // 9. The fixed prompt is sized to the window: a small one gets short files and bare skill names, and the chat is told once.
  const { prepareAgent } = await import('../lib/agent');
  const { loadConfig } = await import('../lib/config');
  const { fitContext } = await import('../lib/context');
  fs.writeFileSync(path.join(ws, 'CLAUDE.md'), 'R'.repeat(15000));
  const cfg = await loadConfig();
  const wide = await prepareAgent({ ...cfg, contextWindow: 400000 }, 'hi', { chatId: 'cap' });
  assert(wide.system.includes('R'.repeat(15000)) && /^- pdf: .{130}/m.test(wide.system) && !wide.notice, 'a large window gets everything');
  const tiny = await prepareAgent({ ...cfg, contextWindow: 4000 }, 'hi', { chatId: 'cap' });
  assert(!tiny.system.includes('R'.repeat(1001)) && tiny.system.includes('read_file CLAUDE.md has the rest') && /^- pdf$/m.test(tiny.system), 'a small window gets the short prompt');
  assert(tiny.system.includes('# Default skill: working-rules') && tiny.system.includes('# Instruction boundary'), 'rules are never cut');
  assert(/4,000 tokens/.test(tiny.notice ?? '') && !(await prepareAgent({ ...cfg, contextWindow: 4000 }, 'hi', { chatId: 'cap' })).notice, 'told once');

  // 10. Compaction runs on the room messages have, not on what it can't shrink.
  const fit = (systemTokens: number, size: number) => fitContext({ chatId: `fit${systemTokens}`, messages: history(6, size), cfg: { ...cfg, contextWindow: 8000, memory: false }, model: tiny.model, system: 's'.repeat(systemTokens * 4) });
  const before = summaries;
  assert(/7,000 of this model's 8,000/.test((await fit(7000, 10)).stats.notice ?? ''), 'little room is reported');
  assert.strictEqual((await fit(8000, 1000)).stats.compactedNow, 0, 'no room: summarizing cannot help');
  assert.strictEqual(summaries, before);
  const roomy = await fit(1000, 2500);
  assert(roomy.stats.compactedNow > 0 && !roomy.stats.notice, 'the 75% rule still holds');
  assert((await fit(6500, 400)).stats.compactedNow > 0, 'more than half of a small room used');

  model.close();
  console.log('context ok');
  process.exit(0); // the route starts the scheduler interval
}
main().catch(e => { console.error(e); process.exit(1); });
