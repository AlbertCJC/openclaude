// GET /api/config never leaks MCP env/header secrets; PUT of the masked body keeps them. Run: npm test
import assert from 'assert';
import fs from 'fs';
import os from 'os';
import path from 'path';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-config-'));
process.env.OPENCLAUDE_DATA = dir; // DATA is read at module load
const file = path.join(dir, 'config.json');
const TOKEN = 'ghp_supersecrettoken123', AUTH = 'Bearer sk-live-abcdef123456';
fs.writeFileSync(file, JSON.stringify({ mcpServers: {
  gh: { command: 'npx', env: { GITHUB_TOKEN: TOKEN } },
  web: { url: 'https://mcp.example', headers: { Authorization: AUTH } },
} }));

async function main() {
  const { GET, PUT } = await import('../app/api/config/route');
  const body = await (await GET()).text();
  for (const s of [TOKEN, AUTH]) assert.ok(!body.includes(s), `GET leaked ${s}`);

  const res = await PUT(new Request('http://x/api/config', { method: 'PUT', body }));
  assert.ok(!(await res.text()).includes(TOKEN), 'PUT response leaked token');
  const saved = JSON.parse(fs.readFileSync(file, 'utf8'));
  assert.equal(saved.mcpServers.gh.env.GITHUB_TOKEN, TOKEN);
  assert.equal(saved.mcpServers.web.headers.Authorization, AUTH);

  // An edited value is stored as typed.
  const edited = JSON.parse(body);
  edited.mcpServers.gh.env.GITHUB_TOKEN = 'ghp_new';
  await PUT(new Request('http://x/api/config', { method: 'PUT', body: JSON.stringify(edited) }));
  assert.equal(JSON.parse(fs.readFileSync(file, 'utf8')).mcpServers.gh.env.GITHUB_TOKEN, 'ghp_new');
  console.log('check-config ok');
}
main().catch(e => { console.error(e); process.exit(1); });
