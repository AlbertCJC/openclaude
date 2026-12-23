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
  const back = await (await getChats(new Request('http://127.0.0.1/api/chats?id=persist1'))).json();
  assert.strictEqual(back.title, 'Persisted', 'reload after restart reads the same file');
  const chat = async (chatId: string, messages: UIMessage[]) => {
    const r = await POST(new Request('http://127.0.0.1/api/chat', { method: 'POST', body: JSON.stringify({ chatId, messages }) }));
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

  model.close();
  console.log('context ok');
  process.exit(0); // the route starts the scheduler interval
}
main().catch(e => { console.error(e); process.exit(1); });
