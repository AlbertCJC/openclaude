// API keys are encrypted at rest (enc: via OC_KEY, enc2: machine-bound fallback), and plaintext configs migrate. Run: npm test
import assert from 'assert';
import fs from 'fs';
import os from 'os';
import path from 'path';
import { generateText } from 'ai';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-keys-'));
process.env.OPENCLAUDE_DATA = dir; // DATA is read at module load
const file = path.join(dir, 'config.json');
const KEY = 'sk-or-v1-plaintextkey123';
fs.writeFileSync(file, JSON.stringify({ keys: { open_router: [KEY] } }));
// Reversible stand-in for the desktop's `enc:` crypto (safeStorage/DPAPI).
(globalThis as Record<string, unknown>).__ocCrypto = {
  enc: (s: string) => Buffer.from([...s].reverse().join('')).toString('base64'),
  dec: (b: string) => [...Buffer.from(b, 'base64').toString()].reverse().join(''),
};

async function main() {
  const { loadConfig, saveConfig, resolveModel } = await import('../lib/config');
  const { makeModel } = await import('../lib/agent');
  const c = await loadConfig();
  assert.deepEqual(c.keys.open_router, [KEY]);
  const onDisk = fs.readFileSync(file, 'utf8');
  assert.ok(!onDisk.includes(KEY), 'plaintext key not migrated');
  assert.match(JSON.parse(onDisk).keys.open_router[0], /^enc:/);

  await saveConfig({ ...c, keys: { ...c.keys, groq: ['gsk_new'] } });
  assert.ok(!fs.readFileSync(file, 'utf8').includes('gsk_new'));
  assert.deepEqual((await loadConfig()).keys, { open_router: [KEY], groq: ['gsk_new'] });

  // Re-saving never double-encrypts an already-encrypted key.
  await saveConfig(await loadConfig());
  assert.ok(!fs.readFileSync(file, 'utf8').includes('enc:enc:'), 'keys must not be double-encoded');
  assert.deepEqual((await loadConfig()).keys, { open_router: [KEY], groq: ['gsk_new'] });

  // A key that fails to decrypt is kept as-is: unusable but never dropped or corrupted.
  const kc = (globalThis as Record<string, unknown>).__ocCrypto as { enc(s: string): string; dec(b: string): string };
  const goodDec = kc.dec;
  kc.dec = () => { throw new Error('bad key'); };
  fs.writeFileSync(file, JSON.stringify({ keys: { open_router: ['enc:AAAA'] } }));
  assert.deepEqual((await loadConfig()).keys.open_router, ['enc:AAAA']);
  kc.dec = goodDec;

  // #72: outside the desktop app there is no OC_KEY — plaintext migrates to the machine-bound enc2: format, never left on disk.
  delete (globalThis as Record<string, unknown>).__ocCrypto;
  fs.writeFileSync(file, JSON.stringify({ keys: { open_router: [KEY] } }));
  const disk = () => fs.readFileSync(file, 'utf8');
  assert.deepEqual((await loadConfig()).keys.open_router, [KEY]); // decrypts on load
  assert.match(JSON.parse(disk()).keys.open_router[0], /^enc2:/, 'plaintext must migrate to enc2:');
  assert.ok(!disk().includes(KEY), 'no plaintext key material in config.json after save');
  await saveConfig(await loadConfig());
  assert.ok(!disk().includes('enc2:enc2:'), 'enc2 keys must not be double-encoded');
  assert.ok(!disk().includes(KEY));
  assert.deepEqual((await loadConfig()).keys.open_router, [KEY]); // round-trips
  const enc2Val = JSON.parse(disk()).keys.open_router[0];

  // #72 wrong machine/user: an enc2: key that does not decrypt is kept as-is — unusable but present, disk untouched.
  const salt = fs.readFileSync(path.join(dir, '.key'), 'utf8');
  fs.writeFileSync(path.join(dir, '.key'), 'f'.repeat(32)); // different install -> different derived key
  const foreign = JSON.parse(disk()).keys.open_router[0];
  assert.strictEqual((await loadConfig()).keys.open_router[0], foreign, 'mismatched machine keeps the enc2 value');
  assert.strictEqual(JSON.parse(disk()).keys.open_router[0], foreign, 'a failed decrypt must never rewrite the config');
  fs.writeFileSync(path.join(dir, '.key'), salt); // salt restored -> derived key works again
  assert.deepEqual((await loadConfig()).keys.open_router, [KEY]);

  // enc: keys (OC_KEY/DPAPI flow) are kept untouched without crypto.
  fs.writeFileSync(file, JSON.stringify({ keys: { open_router: ['enc:ZZZ'] } }));
  assert.deepEqual((await loadConfig()).keys.open_router, ['enc:ZZZ'], 'enc: key kept without crypto');

  // Back to the desktop app: an enc2: key re-encrypts to enc: on save (prefer OC_KEY when present).
  (globalThis as Record<string, unknown>).__ocCrypto = kc;
  fs.writeFileSync(file, JSON.stringify({ keys: { open_router: [enc2Val] } }));
  assert.deepEqual((await loadConfig()).keys.open_router, [KEY]);
  assert.match(JSON.parse(disk()).keys.open_router[0], /^enc:/, 'OC_KEY present upgrades enc2 -> enc:');
  assert.ok(!disk().includes(KEY));

  // #19 rotation: resolveModel hands the provider's key list to the fetch wrapper, empty entries dropped.
  assert.deepEqual(resolveModel({ ...c, keys: { open_router: ['k1', '', 'k2'] } }, 'open_router/openrouter/free').keys, ['k1', 'k2']);
  assert.throws(() => resolveModel(c, 'nope/x'), /Unknown provider/);

  // #19 rotation: try key 1, then key 2… on auth/rate-limit errors — never on other failures (lib/agent.ts).
  const completion = JSON.stringify({ id: 'c', object: 'chat.completion', created: 0, model: 'm',
    choices: [{ index: 0, finish_reason: 'stop', message: { role: 'assistant', content: 'ok' } }],
    usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 } });
  const realFetch = globalThis.fetch;
  const auths: (string | null)[] = [];
  let statuses: number[] = [200];
  globalThis.fetch = (async (_u: RequestInfo | URL, init?: RequestInit) => {
    auths.push(new Headers(init?.headers).get('authorization'));
    const status = statuses.length > 1 ? statuses.shift()! : statuses[0];
    return status === 200
      ? new Response(completion, { status, headers: { 'content-type': 'application/json' } })
      : new Response('{}', { status });
  }) as typeof fetch;
  const chat = async (keys: string[], st: number[], spec = 'open_router/openrouter/free') => {
    auths.length = 0; statuses = st;
    const { model } = makeModel({ ...c, keys: { ...c.keys, open_router: keys } }, spec);
    return generateText({ model, prompt: 'hi', maxRetries: 0 });
  };
  try {
    assert.strictEqual((await chat(['k1', 'k2'], [401, 200])).text, 'ok');
    assert.deepEqual(auths, ['Bearer k1', 'Bearer k2'], 'a 401 must rotate to the next key');
    assert.strictEqual((await chat(['k1', 'k2'], [429, 200])).text, 'ok');
    assert.deepEqual(auths, ['Bearer k1', 'Bearer k2'], 'a 429 must rotate to the next key');
    await assert.rejects(chat(['k1', 'k2'], [401, 401]));
    assert.deepEqual(auths, ['Bearer k1', 'Bearer k2'], 'every key tried before giving up');
    await assert.rejects(chat(['k1'], [500]));
    assert.deepEqual(auths, ['Bearer k1'], 'a server error must not rotate keys');
    await chat([], [200], 'ollama/qwen2.5'); // local provider: no keys, no Authorization header
    assert.deepEqual(auths, [null], 'local providers send no Authorization header');
  } finally {
    globalThis.fetch = realFetch;
  }
  console.log('check-keys ok');
}
main().catch(e => { console.error(e); process.exit(1); });
