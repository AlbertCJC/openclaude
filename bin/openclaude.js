#!/usr/bin/env node
// `npx @albertcjc/openclaude`: token-gated Next server opened in the default browser.
// On Windows it runs in the background with a tray icon (Open / Quit); `--foreground` keeps it in the terminal.
const http = require('http');
const fs = require('fs');
const path = require('path');
const os = require('os');
const crypto = require('crypto');
const readline = require('readline');
const { spawn } = require('child_process');
const { authorized } = require('../desktop/auth');

process.env.OPENCLAUDE_DATA ||= path.join(os.homedir(), '.openclaude'); // never inside the npx cache
process.env.OPENCLAUDE_APP ||= path.join(__dirname, '..'); // bundled skills/ live next to the app
process.env.NODE_ENV = 'production';
process.env.WORKSPACE ||= process.cwd(); // lib/tools.ts defaults the workspace to cwd; keep the user's folder
process.chdir(path.join(__dirname, '..')); // Next resolves .next against cwd and breaks when cwd is on another drive
const TOKEN = process.env.OC_TOKEN || crypto.randomBytes(32).toString('hex');
if (process.env.OC_KEY) { // AES-256-GCM key from the desktop shell (DPAPI-protected on disk); lib/config.ts encrypts API keys with it
  const key = Buffer.from(process.env.OC_KEY, 'hex');
  globalThis.__ocCrypto = {
    enc: s => { const iv = crypto.randomBytes(12), c = crypto.createCipheriv('aes-256-gcm', key, iv); const d = Buffer.concat([c.update(s, 'utf8'), c.final()]); return Buffer.concat([iv, c.getAuthTag(), d]).toString('base64'); },
    dec: b => { const r = Buffer.from(b, 'base64'), c = crypto.createDecipheriv('aes-256-gcm', key, r.subarray(0, 12)); c.setAuthTag(r.subarray(12, 28)); return Buffer.concat([c.update(r.subarray(28)), c.final()]).toString('utf8'); },
  };
}
delete process.env.OC_TOKEN; delete process.env.OC_KEY; // the agent's bash tool inherits this env
// OC_ADMIN must also leave the env (it gates PROTECTED config), but isAdmin still needs it: stash it on globalThis (#74).
if (process.env.OC_ADMIN) { globalThis.__ocAdmin = process.env.OC_ADMIN; delete process.env.OC_ADMIN; }
const PORT = Number(process.env.PORT) || 0;
const STATE = path.join(process.env.OPENCLAUDE_DATA, 'server.json'); // {pid, url} of the running background server
const deny = res => { res.writeHead(403, { 'Content-Type': 'text/plain' }); res.end('forbidden'); };
const args = process.argv.slice(2);
if (args.includes('--allow-bypass')) process.env.OC_ALLOW_BYPASS = '1'; else delete process.env.OC_ALLOW_BYPASS; // see mayBypass in lib/config.ts
const background = process.platform === 'win32' && !args.includes('--foreground');

function open(url) {
  const [cmd, a] = process.platform === 'win32' ? ['cmd', ['/c', 'start', '""', url]]
    : process.platform === 'darwin' ? ['open', [url]] : ['xdg-open', [url]];
  spawn(cmd, a, { detached: true, stdio: 'ignore', windowsHide: true }).on('error', () => {}).unref();
}

function running() {
  try {
    const s = JSON.parse(fs.readFileSync(STATE, 'utf8'));
    process.kill(s.pid, 0); // throws if the process is gone
    return s;
  } catch { return null; }
}

// Launcher: start the server detached and give the prompt back.
if (background && !args.includes('--serve')) {
  const s = running();
  if (s) {
    console.log('OpenClaude is already running (see the tray icon).');
    if (args.includes('--allow-bypass')) console.log('To use --allow-bypass, quit it from the tray icon first, then start it again.');
    if (!args.includes('--no-open')) open(s.url);
    process.exit(0);
  }
  fs.mkdirSync(process.env.OPENCLAUDE_DATA, { recursive: true });
  const log = fs.openSync(path.join(process.env.OPENCLAUDE_DATA, 'server.log'), 'w');
  spawn(process.execPath, [__filename, '--serve', ...args], { detached: true, windowsHide: true, stdio: ['ignore', log, log] }).unref();
  console.log('OpenClaude started in the background. Use the tray icon to open or quit it.');
  process.exit(0);
}

const TRAY_PS = `
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$icon = New-Object System.Windows.Forms.NotifyIcon
$icon.Icon = [System.Drawing.SystemIcons]::Application
$icon.Text = 'OpenClaude'
$menu = New-Object System.Windows.Forms.ContextMenuStrip
$menu.Items.Add('Open OpenClaude', $null, { [Console]::Out.WriteLine('open'); [Console]::Out.Flush() }) | Out-Null
$menu.Items.Add('Quit', $null, { [Console]::Out.WriteLine('quit'); [Console]::Out.Flush(); $icon.Visible = $false; [System.Windows.Forms.Application]::Exit() }) | Out-Null
$icon.ContextMenuStrip = $menu
$icon.add_DoubleClick({ [Console]::Out.WriteLine('open'); [Console]::Out.Flush() })
$icon.Visible = $true
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 2000
$timer.add_Tick({ if (-not (Get-Process -Id ${process.pid} -ErrorAction SilentlyContinue)) { $icon.Visible = $false; [System.Windows.Forms.Application]::Exit() } })
$timer.Start()
[System.Windows.Forms.Application]::Run()
`;

function tray(url, quit) {
  const ps = spawn('powershell', ['-NoProfile', '-STA', '-WindowStyle', 'Hidden', '-EncodedCommand', Buffer.from(TRAY_PS, 'utf16le').toString('base64')],
    { windowsHide: true, stdio: ['ignore', 'pipe', 'inherit'] });
  ps.on('error', e => console.error('tray:', e.message));
  readline.createInterface({ input: ps.stdout }).on('line', l => {
    if (l.trim() === 'open') open(url);
    if (l.trim() === 'quit') quit();
  });
  return ps;
}

(async () => {
  const app = require('next')({ dev: false, dir: path.join(__dirname, '..') });
  await app.prepare();
  const handle = app.getRequestHandler();
  const server = http.createServer((req, res) => {
    const port = server.address().port;
    const u = new URL(req.url, 'http://x');
    const t = u.searchParams.get('t');
    if (t !== null) { // one-time link: trade the URL token for the httpOnly cookie, then drop it from the URL
      req.headers.cookie = `oc_token=${t}`;
      if (!authorized(req, TOKEN, port)) return deny(res);
      u.searchParams.delete('t');
      res.writeHead(302, { 'Set-Cookie': `oc_token=${TOKEN}; HttpOnly; SameSite=Strict; Path=/`, Location: u.pathname + u.search });
      return res.end();
    }
    if (!authorized(req, TOKEN, port)) return deny(res);
    handle(req, res);
  });
  await new Promise(r => server.listen(PORT, '127.0.0.1', r));
  const url = `http://127.0.0.1:${server.address().port}/?t=${TOKEN}`;
  if (background) {
    fs.writeFileSync(STATE, JSON.stringify({ pid: process.pid, url }), { mode: 0o600 });
    const ps = tray(url, () => process.exit(0));
    process.on('exit', () => { ps.kill(); try { fs.rmSync(STATE); } catch { /* already gone */ } });
    for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, () => process.exit(0));
    console.log(`OpenClaude running at ${url}`);
  } else console.log(`OpenClaude running at ${url}\nData: ${process.env.OPENCLAUDE_DATA}\nCtrl+C to stop.`);
  if (!args.includes('--no-open')) open(url);
})().catch(e => { console.error(e); process.exit(1); });
