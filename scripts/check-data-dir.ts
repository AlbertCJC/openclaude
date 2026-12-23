// Canonical data directory resolution and legacy Tauri migration. Run: npm test
import assert from 'assert';
import fs from 'fs';
import os from 'os';
import path from 'path';

const data = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-datadir-'));
process.env.OPENCLAUDE_DATA = data; // DATA is read at module load; keep tests off the real home
const tmp = (p: string) => fs.mkdtempSync(path.join(os.tmpdir(), p));

async function main() {
  const { resolveDataDir, legacyDataDir, migrateLegacyData, DATA } = await import('../lib/config');
  const home = path.join(data, 'home');
  assert.strictEqual(resolveDataDir({}, home), path.join(home, '.openclaude'));
  assert.strictEqual(resolveDataDir({ OPENCLAUDE_DATA: path.join(data, 'custom') }, home), path.join(data, 'custom'));
  assert.strictEqual(resolveDataDir({ OPENCLAUDE_DATA: '' }, home), path.join(home, '.openclaude'));
  assert.strictEqual(legacyDataDir({ APPDATA: path.join(data, 'roaming') }, home), path.join(data, 'roaming', 'OpenClaude'));
  assert.strictEqual(legacyDataDir({}, home), path.join(home, 'AppData', 'Roaming', 'OpenClaude'));
  assert.strictEqual(DATA, data, 'OPENCLAUDE_DATA overrides the default');

  const legacy = tmp('oc-legacy-');
  const target = path.join(tmp('oc-target-'), '.openclaude');
  const put = (rel: string, text: string) => {
    const f = path.join(legacy, rel);
    fs.mkdirSync(path.dirname(f), { recursive: true });
    fs.writeFileSync(f, text);
  };
  put('config.json', '{"keys":{}}');
  put('.key', 'salt');
  put('key.bin', 'legacy');
  put('chats/a.json', '{"id":"a"}');
  put('memory.db', 'db');
  put('memory.db-wal', 'wal');
  put('schedules.json', '[]');
  put('plugins/p/x.txt', 'p');
  put('marketplaces/m/x.txt', 'm');
  put('skills/s/SKILL.md', 's');
  put('Cache/junk.bin', 'junk');
  assert.strictEqual(migrateLegacyData(target, legacy), true);
  for (const rel of ['config.json', '.key', 'key.bin', 'chats/a.json', 'memory.db', 'memory.db-wal', 'schedules.json', 'plugins/p/x.txt', 'marketplaces/m/x.txt', 'skills/s/SKILL.md']) {
    assert.ok(fs.existsSync(path.join(target, rel)), rel);
  }
  assert.ok(!fs.existsSync(path.join(target, 'Cache')), 'browser cache junk not migrated');

  // Existing target data is never overwritten.
  fs.writeFileSync(path.join(legacy, 'config.json'), '{"changed":true}');
  fs.writeFileSync(path.join(target, 'config.json'), '{"keep":true}');
  assert.strictEqual(migrateLegacyData(target, legacy), false);
  assert.strictEqual(fs.readFileSync(path.join(target, 'config.json'), 'utf8'), '{"keep":true}');
  assert.strictEqual(fs.readFileSync(path.join(legacy, 'config.json'), 'utf8'), '{"changed":true}');

  // Missing legacy or only browser junk: no-op, target not created.
  assert.strictEqual(migrateLegacyData(path.join(tmp('oc-missing-'), '.openclaude'), path.join(data, 'nope')), false);
  const junk = tmp('oc-junk-');
  fs.mkdirSync(path.join(junk, 'Cache'));
  const noTarget = path.join(tmp('oc-empty-'), '.openclaude');
  assert.strictEqual(migrateLegacyData(noTarget, junk), false);
  assert.ok(!fs.existsSync(noTarget), 'no target created without relevant legacy files');

  for (const d of [data, legacy, junk]) fs.rmSync(d, { recursive: true, force: true });
  console.log('data-dir ok');
}
main().catch(e => { console.error(e); process.exit(1); });
