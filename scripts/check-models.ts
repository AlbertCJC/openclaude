// GET /api/models lists models only from providers that have a key (or a local server that answers). Run: npm test
import assert from 'assert';
import fs from 'fs';
import http from 'http';
import os from 'os';
import path from 'path';
import type { AddressInfo } from 'net';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-models-'));
process.env.OPENCLAUDE_DATA = dir; // DATA is read at module load

const hits: string[] = [];
const server = http.createServer((req, res) => {
  hits.push(req.url!);
  if (req.url!.startsWith('/bad/')) { res.writeHead(500); return res.end('nope'); }
  if (req.url!.startsWith('/good/') && req.headers.authorization !== 'Bearer k1') { res.writeHead(401); return res.end(); }
  res.writeHead(200, { 'Content-Type': 'application/json' });
  // zeta/beta report context_length (OpenRouter/Groq style); alpha and gpt-4o do not.
  res.end(JSON.stringify({ data: [{ id: 'zeta', context_length: 200000 }, { id: 'models/alpha' }, { id: 'gpt-4o' }, { id: 'beta', context_length: 64000 }] }));
});

async function main() {
  await new Promise<void>(r => server.listen(0, '127.0.0.1', r));
  const base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  const prov = (id: string, local = false) => ({ id, name: id.toUpperCase(), baseURL: `${base}/${id}`, keyName: 'K', example: `${id}/x`, ...(local ? { local } : {}) });
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({
    workspace: dir, model: 'good/zeta', contextWindows: { 'good/zeta': 50000 }, // #48: per-model override beats the reported value
    custom: [prov('good'), prov('bad'), prov('nokey'), prov('lan', true)],
    keys: { good: ['k1'], bad: ['k2'], nokey: [''] },
  }));
  const { GET } = await import('../app/api/models/route');
  // Ignore the built-in Ollama / LM Studio entries: they appear only if one happens to be running on this machine.
  const get = async (q = '') => ((await (await GET(new Request(`http://x/api/models${q}`))).json()).groups as { id: string; models: { id: string; contextWindow: number }[]; error?: string }[])
    .filter(x => !['ollama', 'lmstudio'].includes(x.id));

  let g = await get();
  assert.deepStrictEqual(g.map(x => x.id), ['good', 'bad', 'lan'], JSON.stringify(g));
  assert.deepStrictEqual(g[0].models, [
    { id: 'good/alpha', contextWindow: 32000 },    // not reported, not in the table -> conservative default (#48)
    { id: 'good/beta', contextWindow: 64000 },     // the provider's context_length
    { id: 'good/gpt-4o', contextWindow: 128000 },  // built-in table when the provider doesn't report one
    { id: 'good/zeta', contextWindow: 50000 },     // per-model override in config
  ], JSON.stringify(g[0]));
  assert(g[1].error?.startsWith('500') && !g[1].models.length, JSON.stringify(g[1]));
  assert(!hits.some(h => h.startsWith('/nokey/')), 'provider without a key was queried');

  const n = hits.filter(h => h.startsWith('/good/')).length;
  await get();
  assert.strictEqual(hits.filter(h => h.startsWith('/good/')).length, n, 'not cached');
  assert.strictEqual(hits.filter(h => h.startsWith('/bad/')).length, 2, 'failures should not be cached');
  await get('?refresh=1');
  assert.strictEqual(hits.filter(h => h.startsWith('/good/')).length, n + 1, 'refresh did not refetch');

  g = await get('?provider=good');
  assert.deepStrictEqual(g.map(x => x.id), ['good']);

  // Reported sizes are saved, so a chat (which never lists models) is sized by them; the user's own settings win.
  const { effectiveWindow, loadConfig } = await import('../lib/config');
  const c = await loadConfig();
  assert.strictEqual(effectiveWindow(c, 'good/beta'), 64000);
  assert.strictEqual(effectiveWindow(c, 'good/zeta'), 50000, 'override lost to the reported size');
  assert.strictEqual(effectiveWindow({ ...c, contextWindow: 9000 }, 'good/beta'), 9000);
  const saved = JSON.parse(fs.readFileSync(path.join(dir, 'model-windows.json'), 'utf8'));
  assert.deepStrictEqual(saved, { 'good/beta': 64000, 'good/zeta': 200000, 'lan/beta': 64000, 'lan/zeta': 200000 });

  // Two saves at once keep both.
  const { saveReportedWindows } = await import('../lib/config');
  await Promise.all([saveReportedWindows({ 'a/m': 10000 }), saveReportedWindows({ 'b/m': 20000 })]);
  const both = JSON.parse(fs.readFileSync(path.join(dir, 'model-windows.json'), 'utf8'));
  assert(both['a/m'] === 10000 && both['b/m'] === 20000 && both['good/beta'] === 64000, JSON.stringify(both));

  server.close();

  // #120: effort reaches the body as reasoning_effort for any provider id, without the SDK's deprecated-key warning.
  const { generateText } = await import('ai');
  const { prepareAgent } = await import('../lib/agent');
  const ids = ['nvidia_nim', 'groq', 'my_lan_box', 'my-lan-box'];
  const cfg = { ...c, custom: ids.slice(2).map(id => prov(id)), keys: Object.fromEntries(ids.map(id => [id, ['k']])), memory: false };
  const realFetch = globalThis.fetch;
  let sent: Record<string, unknown> = {};
  let reply = () => Response.json({ choices: [{ finish_reason: 'stop', message: { role: 'assistant', content: 'ok' } }] });
  globalThis.fetch = (async (_u: RequestInfo | URL, init?: RequestInit) => { sent = JSON.parse(String(init?.body)); return reply(); }) as typeof fetch;
  const ask = async (id: string, effort: typeof c.effort) => {
    const { model, providerOptions } = await prepareAgent({ ...cfg, model: `${id}/m`, effort });
    return generateText({ model, providerOptions, prompt: 'hi', maxRetries: 0 });
  };
  try {
    for (const id of ids) for (const [effort, want] of [['low', 'low'], ['high', 'high'], ['max', 'xhigh'], ['medium', undefined]] as const) {
      const { warnings } = await ask(id, effort);
      assert.strictEqual(sent.reasoning_effort, want, `${id} ${effort}`);
      assert.strictEqual('reasoning_effort' in sent, effort !== 'medium', `${id} ${effort}`);
      assert.deepStrictEqual(warnings ?? [], [], `${id} ${effort}`);
    }
    // A model that rejects the field: the provider's own words reach the user, and medium works.
    const ok = reply;
    reply = () => (sent.reasoning_effort ? Response.json({ error: { message: 'reasoning_effort is not supported' } }, { status: 400 }) : ok());
    await assert.rejects(ask('nvidia_nim', 'high'), /reasoning_effort is not supported/);
    assert.strictEqual((await ask('nvidia_nim', 'medium')).text, 'ok');
    // DNS failure: the message names the host, and is marked retryable (the SDK retries it by default).
    reply = () => { throw new TypeError('fetch failed', { cause: new Error('getaddrinfo ENOTFOUND integrate.api.nvidia.com') }); };
    await assert.rejects(ask('nvidia_nim', 'medium'), (e: Error & { isRetryable?: boolean }) =>
      e.message === 'Cannot connect to API: getaddrinfo ENOTFOUND integrate.api.nvidia.com' && e.isRetryable === true);
  } finally {
    globalThis.fetch = realFetch;
  }
  console.log('models ok');
}
main().then(() => process.exit(0), e => { console.error(e); process.exit(1); });
