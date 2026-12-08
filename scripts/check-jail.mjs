// Run: npm test
import assert from 'node:assert';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

// DATA is read at module load, so point it inside a temp workspace before importing.
const ws = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-jail-'));
const outside = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-out-'));
process.env.OPENCLAUDE_DATA = path.join(ws, 'data');
fs.mkdirSync(process.env.OPENCLAUDE_DATA);
fs.writeFileSync(path.join(ws, 'data', 'config.json'), '{}');
const { jail, setWorkspace, runWithWorkspace, bashAutoAllowed, touchesProtected, fetchPublic, resolvePublic, requestPinned, unsafeWorkspace } = await import('../lib/tools.ts');
for (const bad of [os.homedir(), os.homedir() + path.sep, path.parse(process.cwd()).root, '/']) assert.ok(unsafeWorkspace(bad), bad);
if (process.platform === 'win32') assert.ok(unsafeWorkspace(os.homedir().toUpperCase()));
assert.ok(!unsafeWorkspace(ws));
setWorkspace(ws);

// #13: the per-request scope wins over the process fallback — two parallel chats stay isolated.
const ws2 = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-ws2-'));
assert.ok(runWithWorkspace(ws2, () => jail('x.txt')).startsWith(ws2), 'store workspace wins');
assert.ok(jail('x.txt').startsWith(ws), 'fallback restored after the scope ends');
runWithWorkspace(ws2, () => {
  assert.ok(jail('x.txt').startsWith(ws2));
  runWithWorkspace(ws, () => assert.ok(jail('x.txt').startsWith(ws), 'nested scope'));
  assert.ok(jail('x.txt').startsWith(ws2), 'outer scope intact after nested');
});

assert.ok(jail('README.md').endsWith('README.md'));
assert.strictEqual(jail('.'), ws); // the workspace root itself is inside the jail
assert.ok(jail('..foo').endsWith('..foo')); // a name starting with dots is not a parent ref
for (const bad of ['../x', '..', '../../Windows/win.ini', 'C:/Windows/win.ini', '/etc/passwd'])
  assert.throws(() => jail(bad), /outside workspace/, bad);
if (process.platform === 'win32') {
  assert.throws(() => jail('..\\Windows\\win.ini'), /outside workspace/, 'backslash escape');
  // Trailing dots: where Win32 resolves "data." to "data" the jail must reject the resolved target;
  // where the name stays literal the path is a different file that must never reach the data dir.
  const probe = (() => { try { return jail('data./config.json'); } catch (e) { assert.match(String(e.message), /app data dir/, 'trailing-dot data dir'); return null; } })();
  if (probe) {
    fs.mkdirSync(path.dirname(probe), { recursive: true });
    fs.writeFileSync(probe, 'pwned');
    assert.notStrictEqual(fs.readFileSync(path.join(ws, 'data', 'config.json'), 'utf8'), 'pwned', 'trailing-dot write must not reach the data dir');
  }
}

// #26: app data dir is off-limits even inside the workspace, whatever the case or spelling.
for (const bad of ['data/config.json', 'data', './data/../data/config.json', process.platform === 'win32' ? 'DATA/Config.json' : 'data/x'])
  assert.throws(() => jail(bad), /app data dir/, bad);

// Symlink/junction escape.
try {
  fs.symlinkSync(outside, path.join(ws, 'link'), 'junction');
  assert.throws(() => jail('link/secret.txt'), /outside workspace/);
  const td = (() => { try { return jail('link./secret.txt'); } catch (e) { assert.match(String(e.message), /outside workspace/, 'trailing-dot junction escape'); return null; } })();
  if (td) assert.throws(() => fs.readFileSync(td), /ENOENT/, 'literal trailing-dot path must not read through the junction');
  fs.symlinkSync(path.join(ws, 'data'), path.join(ws, 'dlink'), 'junction');
  assert.throws(() => jail('dlink/config.json'), /outside workspace|app data dir/);
  const tdd = (() => { try { return jail('dlink./config.json'); } catch (e) { assert.match(String(e.message), /outside workspace|app data dir/, 'trailing-dot data junction'); return null; } })();
  if (tdd) assert.throws(() => fs.readFileSync(tdd), /ENOENT/, 'literal trailing-dot path must not read the data dir');
} catch (e) { if (e.code !== 'EPERM') throw e; console.log('symlink tests skipped (no permission)'); }

// #7: allowBash only auto-approves a plain single command.
const allow = ['git status', 'npm test'];
assert.ok(bashAutoAllowed('git status', allow));
assert.ok(bashAutoAllowed('git status --short', allow));
assert.ok(!bashAutoAllowed('git status', []), 'no allow list, no auto-approval');
assert.ok(!bashAutoAllowed('git status', ['']), 'an empty allow entry never matches');
assert.ok(!bashAutoAllowed('git státus', ['git státus']), 'non-ASCII commands are never auto-approved');
for (const bad of ['git status\nrm -rf x', 'git status\r\nrm x', 'git status\trm', 'git status & del x', 'git status && x', 'git status | x',
  'git status; x', 'git status `x`', 'git status $(x)', 'git status %COMSPEC%', 'git status ^& x', 'git status (x)', 'git status > f',
  'git status "x"', 'git statusx', ' git status'])
  assert.ok(!bashAutoAllowed(bad, allow), JSON.stringify(bad));

// #27: anything that can plant .claude hooks/skills, or touch app data, always asks.
for (const [name, input] of [['write_file', { path: '.claude/settings.json' }], ['edit_file', { path: '.Claude\\settings.json' }],
  ['notebook_edit', { path: 'sub/.claude./x' }], ['bash', { command: 'echo x > .claude/settings.json' }],
  ['bash', { command: 'node x.js .claude' }], ['write_file', { path: '.git/hooks/pre-commit' }], ['edit_file', { path: '.git/config' }],
  ['write_file', { path: '.husky/pre-commit' }], ['write_file', { path: '.vscode/tasks.json' }], ['bash', { command: 'node x.js .git/hooks/post-checkout' }], ['bash', { command: `type ${path.join(ws, 'data', 'config.json')}` }],
  ['bash', { command: 'cp src .CLAUDE/settings.json' }]]) // case-insensitive on every platform
  assert.ok(touchesProtected(name, input), `${name} ${JSON.stringify(input)}`);
if (process.platform === 'win32') // the data-dir check folds case on Windows
  assert.ok(touchesProtected('bash', { command: `type ${path.join(ws, 'data', 'config.json').toUpperCase()}` }), 'uppercase data path in command');
for (const [name, input] of [['write_file', { path: 'src/claude.ts' }], ['write_file', { path: '.github/workflows/ci.yml' }], ['write_file', { path: 'docs/git.md' }], ['bash', { command: 'git status' }], ['read_file', { path: '.claude/x' }]])
  assert.ok(!touchesProtected(name, input), `${name} ${JSON.stringify(input)}`);

// #8: web_fetch refuses loopback/private targets (rejected before any request is sent).
for (const u of ['http://127.0.0.1:3000/api/config', 'http://localhost/', 'http://[::1]/', 'http://[::ffff:7f00:1]/',
  'http://169.254.169.254/latest', 'http://10.0.0.1/', 'http://[64:ff9b::7f00:1]/', 'http://[2002:7f00:1::]/', 'http://198.18.0.1/', 'http://224.0.0.1/', 'http://2130706433/', 'file:///etc/passwd'])
  await assert.rejects(fetchPublic(u), /private or loopback|Only http/, u);

// #71: the checked address is pinned for the connection — a hostname that doesn't resolve still reaches the pinned IP.
const { addrs } = await resolvePublic('http://8.8.8.8/'); // IP literal: no DNS needed
assert.deepStrictEqual(addrs, [{ address: '8.8.8.8', family: 4 }]);
const { createServer } = await import('node:http');
let seenHost = '';
const srv = createServer((q, s) => { seenHost = q.headers.host ?? ''; s.end('pinned'); });
await new Promise(r => srv.listen(0, '127.0.0.1', r));
const port = srv.address().port;
const res = await requestPinned(new URL(`http://oc-pin-test.invalid:${port}/`), [{ address: '127.0.0.1', family: 4 }], {});
assert.strictEqual(await res.text(), 'pinned');
assert.strictEqual(seenHost, `oc-pin-test.invalid:${port}`); // hostname survives as Host header
srv.close();

fs.rmSync(ws, { recursive: true, force: true });
fs.rmSync(outside, { recursive: true, force: true });
console.log('jail ok');
