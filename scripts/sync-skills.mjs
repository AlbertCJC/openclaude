// Re-vendor Anthropic's Apache-2.0 skills into skills/ at a pinned commit. Run: node scripts/sync-skills.mjs [sha]
import { execFileSync } from 'child_process';
import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'fs';
import os from 'os';
import path from 'path';

const SHA = process.argv[2] || 'e4bb5d960d87126ff3b3a8af1a104b7db67560ba';
const SKILLS = ['skill-creator', 'frontend-design', 'webapp-testing', 'mcp-builder', 'pdf', 'docx', 'xlsx', 'pptx'];
const ROOT = path.join(path.dirname(new URL(import.meta.url).pathname.replace(/^\/(\w:)/, '$1')), '..');
const tmp = mkdtempSync(path.join(os.tmpdir(), 'oc-skills-'));
const git = (...a) => execFileSync('git', a, { cwd: tmp, stdio: 'inherit' });
git('init', '-q'); git('fetch', '-q', '--depth', '1', 'https://github.com/anthropics/skills.git', SHA); git('checkout', '-q', 'FETCH_HEAD');
for (const s of SKILLS) {
  const src = path.join(tmp, 'skills', s);
  if (!readFileSync(path.join(src, 'LICENSE.txt'), 'utf8').includes('Apache License')) throw new Error(`${s} is not Apache-2.0; not vendoring it`);
  const dest = path.join(ROOT, 'skills', s);
  if (existsSync(dest)) rmSync(dest, { recursive: true, force: true });
  cpSync(src, dest, { recursive: true });
}
const NOTICES = path.join(ROOT, 'THIRD_PARTY_NOTICES.md');
const section = `## Bundled skills
\`skills/{${SKILLS.join(',')}}\` are copied unmodified from https://github.com/anthropics/skills at commit ${SHA}.
Each is licensed under the Apache License 2.0; the full text is in its own \`LICENSE.txt\`. Copyright Anthropic, PBC.
Re-sync with \`node scripts/sync-skills.mjs [sha]\`.
`;
const old = readFileSync(NOTICES, 'utf8');
const at = old.indexOf('## Bundled skills');
writeFileSync(NOTICES, at < 0 ? `${old.trimEnd()}

${section}` : old.slice(0, at) + section + old.slice(at).replace(/^## Bundled skills[\s\S]*?(?=^## |(?![\s\S]))/m, ''));
rmSync(tmp, { recursive: true, force: true });
console.log(`vendored ${SKILLS.length} skills @ ${SHA.slice(0, 7)}`);
