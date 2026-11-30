// Long-term memory: FTS search, supersede on update, RRF fusion, reconcile, recall cap. Run: npm test
import assert from 'assert';
import fs from 'fs';
import os from 'os';
import path from 'path';
import type { Embed } from '../lib/memory';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-mem-'));
process.env.OPENCLAUDE_DATA = dir; // DATA is read at module load

async function main() {
  const m = await import('../lib/memory');
  const ws = 'W';
  const port = await m.addMemory('The dev server runs on port 3000', { workspace: ws });
  await m.addMemory('User prefers pnpm over npm', { kind: 'preference', workspace: ws });
  await m.addMemory('Deploy target is Vercel', { kind: 'decision', workspace: 'other' });

  let r = await m.searchMemory('which port does it use?', { workspace: ws });
  assert.strictEqual(r[0]?.id, port, JSON.stringify(r));
  assert.deepStrictEqual(await m.searchMemory('Vercel deploy', { workspace: ws }), [], 'other workspace leaked');
  assert.deepStrictEqual(await m.searchMemory('a" OR x:(', { workspace: ws }), [], 'FTS syntax in the query must not throw');

  const port2 = await m.updateMemory(port, 'The dev server runs on port 4000', { workspace: ws });
  r = await m.searchMemory('port', { workspace: ws });
  assert.deepStrictEqual(r.map(x => x.id), [port2], 'superseded memory still returned');

  // RRF: a row that ranks in both the keyword and the vector list beats rows found by only one.
  const embed: Embed = async t => [/pnpm/i.test(t) ? 1 : 0, /server/i.test(t) ? 1 : 0, /zebra|stripe/i.test(t) ? 1 : 0, 0.01];
  const both = await m.addMemory('zebra server cluster', { workspace: ws, embed });
  await m.addMemory('server room checklist', { workspace: ws, embed });
  await m.addMemory('stripes pattern notes', { workspace: ws, embed });
  r = await m.searchMemory('server zebra', { workspace: ws, embed });
  assert.strictEqual(r[0].id, both, JSON.stringify(r));

  // reconcile: NOOP adds nothing, UPDATE supersedes, no neighbours = ADD.
  const before = m.listMemories(ws).length;
  await m.reconcile([{ text: 'Dev server port is 4000', kind: 'fact' }], { workspace: ws, decide: async () => 'NOOP' });
  assert.strictEqual(m.listMemories(ws).length, before);
  await m.reconcile([{ text: 'Dev server port is 5000', kind: 'fact' }], { workspace: ws, decide: async () => `UPDATE ${port2}` });
  r = await m.searchMemory('port', { workspace: ws });
  assert(r.some(x => x.text.includes('5000')) && !r.some(x => x.id === port2), JSON.stringify(r));
  await m.reconcile([{ text: 'dev server port is 5000 ', kind: 'fact' }], { workspace: ws, decide: async () => 'ADD' });
  assert.strictEqual((await m.searchMemory('5000', { workspace: ws })).length, 1, 'exact duplicate was added');
  await m.reconcile([{ text: 'Quokka mascot chosen', kind: 'decision' }], { workspace: ws, decide: async () => { throw new Error('must not be asked'); } });
  assert((await m.searchMemory('quokka', { workspace: ws }))[0]?.kind === 'decision');

  for (let i = 0; i < 40; i++) await m.addMemory(`capybara note ${i} ${'x'.repeat(150)}`, { workspace: ws });
  const text = await m.recall('capybara', { workspace: ws, max: 2000 });
  assert(text.length > 0 && text.length <= 2000, String(text.length));

  assert(m.forgetMemory(both) && !m.forgetMemory(both));
  console.log('memory ok');
}
main().then(() => process.exit(0), e => { console.error(e); process.exit(1); });
