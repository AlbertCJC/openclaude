// API keys are encrypted at rest when safeStorage is available, and plaintext configs migrate. Run: npm test
import assert from 'assert';
import fs from 'fs';
import os from 'os';
import path from 'path';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-keys-'));
process.env.OPENCLAUDE_DATA = dir; // DATA is read at module load
const file = path.join(dir, 'config.json');
const KEY = 'sk-or-v1-plaintextkey123';
fs.writeFileSync(file, JSON.stringify({ keys: { open_router: [KEY] } }));
// Reversible stand-in for Electron safeStorage.
(globalThis as Record<string, unknown>).__ocCrypto = {
  enc: (s: string) => Buffer.from([...s].reverse().join('')).toString('base64'),
  dec: (b: string) => [...Buffer.from(b, 'base64').toString()].reverse().join(''),
};

async function main() {
  const { loadConfig, saveConfig } = await import('../lib/config');
  const c = await loadConfig();
  assert.deepEqual(c.keys.open_router, [KEY]);
  const onDisk = fs.readFileSync(file, 'utf8');
  assert.ok(!onDisk.includes(KEY), 'plaintext key not migrated');
  assert.match(JSON.parse(onDisk).keys.open_router[0], /^enc:/);

  await saveConfig({ ...c, keys: { ...c.keys, groq: ['gsk_new'] } });
  assert.ok(!fs.readFileSync(file, 'utf8').includes('gsk_new'));
  assert.deepEqual((await loadConfig()).keys, { open_router: [KEY], groq: ['gsk_new'] });
  console.log('check-keys ok');
}
main().catch(e => { console.error(e); process.exit(1); });
