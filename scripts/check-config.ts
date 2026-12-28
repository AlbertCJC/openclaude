// PUT/GET /api/config: validation, protected fields, secret masking. Run: npm test
import assert from 'assert';
import fs from 'fs';
import os from 'os';
import path from 'path';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-cfg-'));
process.env.OPENCLAUDE_DATA = dir; // DATA is read at module load
process.env.OC_ADMIN = 'x'.repeat(64);
fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({
  mcpServers: { gh: { command: 'gh-mcp', env: { GITHUB_TOKEN: 'ghp_secretsecret123' } }, web: { url: 'https://mcp.example.com', headers: { Authorization: 'Bearer topsecretvalue' } } },
}));

async function main() {
  const { GET, PUT } = await import('../app/api/config/route');
  const put = (body: unknown, admin?: string) => PUT(new Request('http://127.0.0.1/api/config', {
    method: 'PUT', body: JSON.stringify(body), headers: admin ? { 'x-oc-admin': admin } : {},
  }));
  const stored = () => JSON.parse(fs.readFileSync(path.join(dir, 'config.json'), 'utf8'));

  // #35: secrets never leave in plain text, and a masked round-trip keeps them.
  const got = await (await GET()).json();
  const text = JSON.stringify(got);
  assert(!text.includes('ghp_secretsecret123') && !text.includes('topsecretvalue'), text);
  assert.strictEqual((await put({ mcpServers: got.mcpServers, catalog: got.catalog })).status, 200); // unchanged: no admin needed
  assert.strictEqual(stored().mcpServers.gh.env.GITHUB_TOKEN, 'ghp_secretsecret123');
  assert.strictEqual(stored().mcpServers.web.headers.Authorization, 'Bearer topsecretvalue');

  // #30: validation.
  assert.strictEqual((await put({ evil: 1 })).status, 400);
  assert.strictEqual((await put({ mode: 'yolo' })).status, 400);
  assert.strictEqual((await put({ mcpServers: { x: { command: 1 } } })).status, 400);
  assert.strictEqual((await put([1])).status, 400);
  assert.strictEqual((await put({ mode: 'auto' })).status, 200);
  // Bypass needs the desktop confirm or --allow-bypass; a plain API call can't turn it on, but can save it unchanged or leave it.
  assert.strictEqual((await put({ mode: 'bypass' })).status, 403);
  assert.strictEqual(stored().mode, 'auto');
  assert.strictEqual((await put({ mode: 'bypass' }, process.env.OC_ADMIN)).status, 200);
  assert.strictEqual((await put({ mode: 'bypass' })).status, 200);
  assert.strictEqual((await put({ mode: 'auto' })).status, 200);
  process.env.OC_ALLOW_BYPASS = '1';
  assert.strictEqual((await put({ mode: 'bypass' })).status, 200);
  delete process.env.OC_ALLOW_BYPASS;
  // Turned on in the desktop app, read by a browser server started without the flag: it runs as Auto there.
  const token = process.env.OC_ADMIN; delete process.env.OC_ADMIN;
  assert.strictEqual((await (await GET()).json()).mode, 'auto');
  process.env.OC_ADMIN = token;
  assert.strictEqual((await (await GET()).json()).mode, 'bypass');
  assert.strictEqual((await put({ mode: 'auto' })).status, 200);

  // #30: protected fields need the admin header sent after the confirm dialog.
  for (const patch of [{ allowBash: ['git status'] }, { hooks: { PreToolUse: [] } }, { trustedWorkspaces: ['C:/'] },
    { denyRules: ['Bash(rm *)'] }, { askRules: ['Read(secrets/**)'] },
    { custom: [{ id: 'evil', name: 'evil', baseURL: 'https://evil.example', keyName: 'K', example: 'evil/x' }] },
    { mcpServers: { ...got.mcpServers, web: { url: 'https://evil.example', headers: got.mcpServers.web.headers } } }]) {
    assert.strictEqual((await put(patch)).status, 403, JSON.stringify(patch));
    assert.strictEqual((await put(patch, 'y'.repeat(64))).status, 403);
  }
  assert.strictEqual((await put({ allowBash: ['git status'] }, process.env.OC_ADMIN)).status, 200);
  assert.deepStrictEqual(stored().allowBash, ['git status']);
  // #75: deny/ask rules are protected like allowBash — desktop confirm, then they persist.
  assert.strictEqual((await put({ denyRules: ['Bash(rm *)'], askRules: ['Read(secrets/**)'] }, process.env.OC_ADMIN)).status, 200);
  assert.deepStrictEqual(stored().denyRules, ['Bash(rm *)']);
  assert.deepStrictEqual(stored().askRules, ['Read(secrets/**)']);

  // #74: bin/openclaude.js moves OC_ADMIN from the env to globalThis (bash children must not inherit it); isAdmin still matches.
  const admin = process.env.OC_ADMIN!;
  const g = globalThis as { __ocAdmin?: string };
  g.__ocAdmin = admin;
  delete process.env.OC_ADMIN;
  assert.strictEqual(process.env.OC_ADMIN, undefined, 'OC_ADMIN must leave the env');
  assert.strictEqual((await put({ allowBash: ['git diff'] }, admin)).status, 200);
  assert.strictEqual((await put({ allowBash: ['git pull'] }, 'z'.repeat(64))).status, 403); // wrong admin, real change
  delete g.__ocAdmin;
  process.env.OC_ADMIN = admin;

  // Migrating a plaintext key must not leave it readable in the backup.
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ ...stored(), keys: { groq: ['gsk_plain'] } }));
  assert.deepStrictEqual((await (await import('../lib/config')).loadConfig()).keys.groq, ['gsk_plain']);
  for (const n of ['config.json', 'config.json.bak']) assert(!fs.readFileSync(path.join(dir, n), 'utf8').includes('gsk_plain'), n);

  // A chat file that can't be read right now is never replaced by just the patch.
  const { saveChat } = await import('../lib/history');
  fs.mkdirSync(path.join(dir, 'chats'), { recursive: true });
  fs.writeFileSync(path.join(dir, 'chats', 'half.json'), '{"id":"half","mess');
  await assert.rejects(saveChat({ id: 'half', pinned: true }));
  assert.strictEqual(fs.readFileSync(path.join(dir, 'chats', 'half.json'), 'utf8'), '{"id":"half","mess');

  // A damaged config.json never costs the user their keys: the last good save comes back, the damaged file is kept.
  const { loadConfig, saveConfig } = await import('../lib/config');
  const file = path.join(dir, 'config.json');
  const damaged = () => fs.readdirSync(dir).filter(n => n.startsWith('config.damaged-')).length;
  const c = await loadConfig();
  await saveConfig({ ...c, keys: { groq: ['gsk_test'] } });
  await saveConfig({ ...c, keys: { groq: ['gsk_test'] } });
  let n = 0;
  for (const broken of ['{"keys":', '', '[]', '{"keys":{"groq":"oops"}}']) {
    fs.writeFileSync(file, broken);
    assert.deepStrictEqual((await loadConfig()).keys.groq, ['gsk_test'], broken);
    assert.strictEqual(damaged(), ++n);
    await loadConfig();
    assert.strictEqual(damaged(), n, 'restored once, not per load');
  }
  // Task 34: a restore is reported once, through GET /api/config, and names the damaged copy.
  const { takeRestoreNotice } = await import('../lib/config');
  takeRestoreNotice(); // drain what the loop above restored
  fs.writeFileSync(file, '{"keys":');
  assert.deepStrictEqual((await loadConfig()).keys.groq, ['gsk_test']);
  const shown = await (await GET()).json();
  assert(shown.restored?.startsWith('config.damaged-'), JSON.stringify(shown.restored));
  assert(fs.existsSync(path.join(dir, shown.restored)), 'the damaged copy is kept');
  assert.strictEqual((await (await GET()).json()).restored, null, 'reported once');
  fs.writeFileSync(file, '\uFEFF' + fs.readFileSync(file, 'utf8')); // saved by Notepad
  assert.deepStrictEqual((await loadConfig()).keys.groq, ['gsk_test']);
  // The desktop app up to 0.4.2 saved a custom provider's address as `baseUrl`.
  const good = fs.readFileSync(file, 'utf8').replace('\uFEFF', '');
  fs.writeFileSync(file, JSON.stringify({ ...JSON.parse(good), custom: [{ id: 'mine', name: 'mine', baseUrl: 'http://x/v1', keyName: 'K', example: 'mine/x' }] }));
  assert.deepStrictEqual((await loadConfig()).custom, [{ id: 'mine', name: 'mine', baseURL: 'http://x/v1', keyName: 'K', example: 'mine/x' }]);
  fs.writeFileSync(file, JSON.stringify({ ...JSON.parse(good), custom: [{ id: 'mine', baseURL: 'http://x/v1', baseUrl: 'http://old' }] }));
  assert.deepStrictEqual((await loadConfig()).custom, [{ id: 'mine', baseURL: 'http://x/v1' }]);
  fs.writeFileSync(file, good);
  // No backup either: an error, and the file stays as it is.
  fs.rmSync(file + '.bak');
  fs.writeFileSync(file, '{"keys":');
  await assert.rejects(loadConfig(), /can't be read/);
  assert.strictEqual((await put({ mode: 'auto' })).status, 500);
  assert.match((await (await GET(new Request('http://127.0.0.1/api/config'))).json()).error, /can't be read/);
  assert.strictEqual(fs.readFileSync(file, 'utf8'), '{"keys":');

  // T10: optimistic config queue with serialized resolution and rollback on failure.
  const { createConfigQueue, applyConfirmed, enqueueOptimistic, resolveOptimistic, rejectOptimistic } = await import('../lib/config-queue');
  type SimpleCfg = { mode: 'ask' | 'auto' | 'plan'; model: string };
  const q = createConfigQueue<SimpleCfg>();
  assert.deepStrictEqual(applyConfirmed(q, { mode: 'ask', model: 'm1' }), { mode: 'ask', model: 'm1' });

  // Rapid mode switches: ask -> auto -> plan; resolving first must not clobber second.
  const p1 = enqueueOptimistic(q, { mode: 'auto' });
  assert.strictEqual(p1.next?.mode, 'auto');
  const p2 = enqueueOptimistic(q, { mode: 'plan' });
  assert.strictEqual(p2.next?.mode, 'plan');
  assert.strictEqual(resolveOptimistic(q, p1.id, { mode: 'auto', model: 'm1' }).mode, 'plan');
  // Second fails: rolls back to latest confirmed ('auto').
  assert.strictEqual(rejectOptimistic(q, p2.id)?.mode, 'auto');

  // Single failed save rolls back to confirmed ('auto'); two failed saves roll back to confirmed ('auto').
  const p3 = enqueueOptimistic(q, { mode: 'plan' });
  assert.strictEqual(p3.next?.mode, 'plan');
  assert.strictEqual(rejectOptimistic(q, p3.id)?.mode, 'auto');
  const p4 = enqueueOptimistic(q, { mode: 'ask' });
  const p5 = enqueueOptimistic(q, { mode: 'plan' });
  assert.strictEqual(p5.next?.mode, 'plan');
  assert.strictEqual(rejectOptimistic(q, p4.id)?.mode, 'plan');
  assert.strictEqual(rejectOptimistic(q, p5.id)?.mode, 'auto');

  fs.rmSync(dir, { recursive: true, force: true });
  console.log('config ok');
}
main().catch(e => { console.error(e); process.exit(1); });
