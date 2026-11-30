#!/usr/bin/env node
// `npx @albertcjc/openclaude`: the same token-gated server as electron/main.js, opened in the default browser.
const http = require('http');
const path = require('path');
const os = require('os');
const crypto = require('crypto');
const { spawn } = require('child_process');
const { authorized } = require('../electron/auth');

process.env.OPENCLAUDE_DATA ||= path.join(os.homedir(), '.openclaude'); // never inside the npx cache
process.env.OPENCLAUDE_APP ||= path.join(__dirname, '..'); // bundled skills/ live next to the app
process.env.NODE_ENV = 'production';
const TOKEN = crypto.randomBytes(32).toString('hex');
const PORT = Number(process.env.PORT) || 0;
const deny = res => { res.writeHead(403, { 'Content-Type': 'text/plain' }); res.end('forbidden'); };

function open(url) {
  const [cmd, args] = process.platform === 'win32' ? ['cmd', ['/c', 'start', '""', url]]
    : process.platform === 'darwin' ? ['open', [url]] : ['xdg-open', [url]];
  spawn(cmd, args, { detached: true, stdio: 'ignore', windowsHide: true }).on('error', () => {}).unref();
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
  console.log(`OpenClaude running at ${url}\nData: ${process.env.OPENCLAUDE_DATA}\nCtrl+C to stop.`);
  if (!process.argv.includes('--no-open')) open(url);
})().catch(e => { console.error(e); process.exit(1); });
