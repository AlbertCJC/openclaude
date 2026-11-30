// Background dev server: `node scripts/dev-bg.mjs [start|stop|status]`. Runs from postinstall.
// Windows-only, like the app. Always exits 0 so `npm install` never fails because of it.
import { spawn, execFileSync } from 'child_process';
import { existsSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from 'fs';
import net from 'net';
import path from 'path';
import { fileURLToPath } from 'url';

const ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
const DATA = path.join(ROOT, 'data');
const PID = path.join(DATA, 'dev.pid');
const LOG = path.join(DATA, 'dev.log');
const PORT = 3000;
const URL = `http://127.0.0.1:${PORT}`;

const listening = () => new Promise(r => {
  const s = net.connect(PORT, '127.0.0.1', () => { s.destroy(); r(true); });
  s.on('error', () => r(false));
});
const savedPid = () => (existsSync(PID) ? Number(readFileSync(PID, 'utf8')) || 0 : 0);

// PID listening on PORT and its parent chain: `next dev` listens from a child of the PID we started.
function ownsPort(pid) {
  const line = execFileSync('netstat', ['-ano', '-p', 'TCP'], { encoding: 'utf8' })
    .split('\n').find(l => /LISTENING/.test(l) && l.trim().split(/\s+/)[1]?.endsWith(`:${PORT}`));
  let cur = line ? Number(line.trim().split(/\s+/).pop()) : 0;
  for (let i = 0; cur && i < 5; i++) {
    if (cur === pid) return true;
    cur = Number(execFileSync('powershell', ['-NoProfile', '-Command', `(Get-CimInstance Win32_Process -Filter "ProcessId=${cur}").ParentProcessId`], { encoding: 'utf8' }).trim()) || 0;
  }
  return false;
}

async function start() {
  if (!existsSync(path.join(ROOT, '.git'))) return; // installed as a package, not a dev checkout
  if (process.env.CI || process.env.OPENCLAUDE_NO_DEV) return console.log('dev server: skipped (CI or OPENCLAUDE_NO_DEV set)');
  if (await listening()) {
    const pid = savedPid();
    return console.log(pid && ownsPort(pid) ? `dev server: already running at ${URL}` : `dev server: port ${PORT} in use by another program, not started`);
  }
  mkdirSync(DATA, { recursive: true });
  const out = openSync(LOG, 'w');
  const child = spawn(process.execPath, [path.join(ROOT, 'node_modules', 'next', 'dist', 'bin', 'next'), 'dev', '--turbopack', '-H', '127.0.0.1', '-p', String(PORT)], {
    cwd: ROOT, detached: true, windowsHide: true, stdio: ['ignore', out, out],
  });
  child.unref();
  writeFileSync(PID, String(child.pid));
  console.log(`dev server: starting at ${URL} (log: data/dev.log, stop: npm run dev:stop, opt out: OPENCLAUDE_NO_DEV=1)`);
}

async function stop() {
  const pid = savedPid();
  if (pid && (await listening()) && ownsPort(pid)) {
    execFileSync('taskkill', ['/PID', String(pid), '/T', '/F'], { stdio: 'ignore' });
    console.log('dev server: stopped');
  } else console.log('dev server: not running');
  rmSync(PID, { force: true });
}

async function status() {
  const pid = savedPid();
  console.log(pid && (await listening()) && ownsPort(pid) ? `dev server: running at ${URL} (pid ${pid}, log: data/dev.log)` : 'dev server: stopped');
}

const cmd = { start, stop, status }[process.argv[2] ?? 'start'];
if (!cmd) { console.error('usage: dev-bg.mjs [start|stop|status]'); process.exit(0); }
await cmd().catch(e => console.error('dev server:', e.message));
