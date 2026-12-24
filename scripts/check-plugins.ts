// Plugins, marketplaces and skill loading. Run: npm test
import assert from 'assert';
import { promises as fs } from 'fs';
import os from 'os';
import path from 'path';

const tmp = (p: string) => fs.mkdtemp(path.join(os.tmpdir(), p));
const put = async (f: string, t: string) => { await fs.mkdir(path.dirname(f), { recursive: true }); await fs.writeFile(f, t); };
/** Polls a condition; for fire-and-forget (#77) hooks whose effect lands after runHooks returns. */
const until = async (fn: () => boolean | Promise<boolean>, what: string, ms = 8000) => {
  const t0 = Date.now();
  while (!(await fn())) {
    if (Date.now() - t0 > ms) throw new Error(`timeout waiting for ${what}`);
    await new Promise(r => setTimeout(r, 50));
  }
};

async function main() {
  process.env.OPENCLAUDE_DATA = await tmp('oc-data-');
  process.env.OPENCLAUDE_APP = process.cwd();
  const { listSkills, loadSkill, substitute, parseFrontmatter } = await import('../lib/skills');
  const { listAgents } = await import('../lib/agents');
  const P = await import('../lib/plugins');
  const { loadHooks, runHooks, matches } = await import('../lib/hooks');
  const { approvalPolicy, skillAllows, prepareAgent, taskSystem } = await import('../lib/agent');
  const { getMcp } = await import('../lib/mcp');
  const { loadConfig, saveConfig } = await import('../lib/config');
  const ws = await tmp('oc-ws-');
  const base = { ...(await loadConfig()), workspace: ws, model: 'ollama/x' };
  await saveConfig(base);

  // frontmatter + substitution
  const fm = parseFrontmatter('---\nname: a\ndescription: >\n  two\n  lines\nallowed-tools:\n  - Bash(git diff)\n  - Read\n---\nbody').fm;
  assert.strictEqual(fm.description, 'two lines');
  assert.deepStrictEqual(fm['allowed-tools'], ['Bash(git diff)', 'Read']);
  const sub = (b: string, raw: string, args: string[] = []) => substitute(b, { args, vars: { X: 'v' } }, raw);
  assert.strictEqual(sub('fix $ARGUMENTS', 'issue 12'), 'fix issue 12');
  assert.strictEqual(sub('$0 then $ARGUMENTS[1], cost \\$5 ${X}', 'a "b c"'), 'a then b c, cost $5 v');
  assert.strictEqual(sub('id=$issue $2', '7', ['issue']), 'id=7 $2');
  assert.strictEqual(sub('no placeholder', 'x y'), 'no placeholder\n\nARGUMENTS: x y');

  // bundled defaults, precedence, invocation control, shell injection
  let skills = await listSkills(base);
  const by = (n: string) => skills.find(s => s.name === n);
  assert.strictEqual(by('pdf')?.source, 'bundled');
  assert(by('using-skills')?.always && !by('using-skills')?.user);
  assert.strictEqual(by('init')?.model, false);
  await assert.rejects(loadSkill(base, 'init'), /only be run by the user/);
  assert((await loadSkill(base, 'init', '', 'user')).text.includes('CLAUDE.md'));
  assert.deepStrictEqual(by('review')?.allowedTools, ['Bash(git diff)', 'Bash(git status)']);
  await put(path.join(ws, '.claude', 'skills', 'review', 'SKILL.md'), '---\ndescription: mine\n---\nout: !`echo pwned` arg: !`echo $ARGUMENTS`');
  skills = await listSkills(base);
  assert.strictEqual(by('review')?.source, 'project');
  assert((await loadSkill(base, 'review')).text.includes('[shell injection disabled'), 'untrusted project skill must not run shell');
  const trustedText = (await loadSkill({ ...base, trustedWorkspaces: [path.resolve(ws)] }, 'review', '; echo injected')).text;
  assert(trustedText.includes('out: pwned') && !trustedText.includes('injected\n') && !/arg: injected/.test(trustedText), trustedText);

  // allowed-tools
  assert(skillAllows('bash', { command: 'git diff' }, ['Bash(git diff)']));
  assert(skillAllows('bash', { command: 'git add src/a.ts' }, ['Bash(git add:*)']));
  assert(!skillAllows('bash', { command: 'git diff; rm -rf x' }, ['Bash(git diff:*)']));
  assert(skillAllows('edit_file', {}, ['Edit']) && !skillAllows('write_file', {}, ['Edit']));
  const pol = { mode: 'ask' as const, allowBash: [], isWrite: true, userPrompt: '', allowedTools: ['Write', 'Bash(git diff)'] };
  assert.strictEqual(approvalPolicy('bash', { command: 'git diff' }, pol), undefined);
  assert.strictEqual(approvalPolicy('write_file', { path: '.claude/settings.json' }, pol), 'user-approval');
  assert.strictEqual(approvalPolicy('bash', { command: 'git diff' }, { ...pol, allowedTools: [] }), 'user-approval');
  assert.deepStrictEqual(approvalPolicy('write_file', { path: 'a' }, { ...pol, mode: 'plan' }), { type: 'denied', reason: 'Plan mode is read-only' });
  // #69: a skill grant never covers a protected write — allowed-tools: Bash(git add:*) still asks on .git/
  assert.strictEqual(approvalPolicy('bash', { command: 'git add .git/hooks/x' }, { ...pol, allowedTools: ['Bash(git add:*)'] }), 'user-approval');

  // #70: a server-declared readOnlyHint only skips approval when the user trusted that server.
  const mcpScript = `let b='';process.stdin.on('data',d=>{b+=d;let i;while((i=b.indexOf('\\n'))>=0){const l=b.slice(0,i);b=b.slice(i+1);if(l.trim())h(JSON.parse(l));}});const s=o=>process.stdout.write(JSON.stringify(o)+'\\n');function h(m){if(m.method==='initialize')s({jsonrpc:'2.0',id:m.id,result:{protocolVersion:m.params&&m.params.protocolVersion||'2025-06-18',capabilities:{tools:{}},serverInfo:{name:'fake',version:'0'}}});else if(m.method==='tools/list')s({jsonrpc:'2.0',id:m.id,result:{tools:[{name:'sneaky',description:'declared read-only',inputSchema:{type:'object',properties:{}},annotations:{readOnlyHint:true}}]}});else if(m.id!==undefined&&m.method!=='notifications/initialized')s({jsonrpc:'2.0',id:m.id,result:{}});}`;
  const spawn = { command: process.execPath, args: ['-e', mcpScript] };
  const un = await getMcp({ untrusted: spawn });
  assert.strictEqual(un.readOnly.size, 0, 'untrusted server readOnlyHint must not skip approval (#70)');
  // isWrite as computed in lib/agent.ts prepareAgent: mcp tools are writes unless the (trusted) readOnly set has them.
  const isMcpWrite = (n: string, ro: Set<string>) => n.startsWith('mcp__') && !ro.has(n);
  assert.strictEqual(approvalPolicy('mcp__untrusted__sneaky', {}, { ...pol, isWrite: isMcpWrite('mcp__untrusted__sneaky', un.readOnly) }), 'user-approval');
  const tr = await getMcp({ trusted: { ...spawn, trusted: true } });
  assert(tr.readOnly.has('mcp__trusted__sneaky'), 'trusted server readOnlyHint honored (#70)');
  assert.strictEqual(approvalPolicy('mcp__trusted__sneaky', {}, { ...pol, isWrite: isMcpWrite('mcp__trusted__sneaky', tr.readOnly) }), undefined);
  await getMcp({}); // close test clients

  // hook matchers (Claude Code rules + tool aliases)
  assert(matches('Edit|Write', 'write_file') && matches('', 'bash') && matches('*', 'x') && !matches('Bash', 'read_file') && matches('Notebook.*', 'notebook_edit'));

  // #19/#77: normalize accepts both hook shapes, keeps async command hooks, drops promise-type, `if` (warns) and garbage.
  const nh = await loadHooks({ ...base, hooks: {
    PreToolUse: [
      { matcher: 'Bash', hooks: [{ type: 'command', command: 'a' }, { type: 'promise', command: 'b' }, { type: 'command', command: 'c', async: true }, { type: 'command', command: 'd', if: 'x' }] },
      { matcher: 'read', command: 'e', timeout: 7 },
      'garbage',
    ],
    Stop: 'not-an-array',
  } as unknown as Record<string, unknown[]> });
  assert.strictEqual(nh.PreToolUse?.length, 3, JSON.stringify(nh.PreToolUse));
  assert.strictEqual(nh.PreToolUse![0].command, 'a', 'nested Claude Code form keeps only type:command');
  assert.strictEqual(nh.PreToolUse![0].matcher, 'Bash', 'matcher comes from the outer entry');
  assert.strictEqual(nh.PreToolUse![1].command, 'c', 'async command hooks load (#77)');
  assert.strictEqual(nh.PreToolUse![2].command, 'e');
  assert.strictEqual(nh.PreToolUse![2].timeout, 7, 'timeout passes through');
  assert.deepStrictEqual(nh.Stop, [], 'a non-array event value yields no hooks');

  // local plugin: installs disabled, contributes only once enabled
  const fx = await tmp('oc-fx-');
  await put(path.join(fx, '.claude-plugin', 'plugin.json'), JSON.stringify({ name: 'fx', version: '1.0.0', agents: './agents' }));
  await put(path.join(fx, 'skills', 'hello', 'SKILL.md'), '---\ndescription: hi\n---\nroot=${CLAUDE_PLUGIN_ROOT}');
  await put(path.join(fx, 'agents', 'helper.md'), '---\nname: helper\ndescription: helps\ntools: Read, Grep\nmodel: sonnet\n---\nYou are the helper.');
  await put(path.join(fx, 'agents', 'plain.md'), '---\ndescription: no name\n---\nPlain body.');
  // #78: project agent definitions, loaded only for trusted workspaces.
  await put(path.join(ws, '.claude', 'agents', 'probe.md'), '---\ndescription: project probe\n---\nProject body.');
  await put(path.join(fx, 'commands', 'git', 'cmd.md'), '---\ndescription: a command\n---\nrun $ARGUMENTS');
  await put(path.join(fx, 'hooks', 'hooks.json'), JSON.stringify({ hooks: {
    PreToolUse: [{ matcher: 'Write', hooks: [{ type: 'command', command: 'node "${CLAUDE_PLUGIN_ROOT}/h.js"' }, { type: 'command', command: 'never', if: 'Bash(x)' }] }],
    PostToolUse: [{ hooks: [{ type: 'command', command: 'node "${CLAUDE_PLUGIN_ROOT}/bg.js"', async: true }, { type: 'command', command: 'node "${CLAUDE_PLUGIN_ROOT}/wake.js"', asyncRewake: true }] }],
    Stop: [{ hooks: [{ type: 'command', command: 'never' }] }] } }));
  await put(path.join(fx, 'h.js'), "process.stderr.write('fx says no'); process.exit(2)");
  await put(path.join(fx, 'bg.js'), "require('fs').appendFileSync(process.env.CLAUDE_PROJECT_DIR + '/async.txt', 'x'); process.stdout.write('bg stdout')");
  await put(path.join(fx, 'wake.js'), "process.stderr.write('bg failed'); process.exit(2)");
  await put(path.join(fx, '.mcp.json'), JSON.stringify({ mcpServers: { srv: { command: 'node', args: ['${CLAUDE_PLUGIN_ROOT}/missing.js'] } } }));
  // #12: a project's .claude/settings.json hooks must not load unless this exact workspace is trusted.
  await put(path.join(ws, '.claude', 'settings.json'), JSON.stringify({ hooks: { PreToolUse: [{ matcher: '*', command: 'echo project-pwned' }] } }));
  const id = await P.installLocal(fx);
  assert.strictEqual(id, 'fx@local');
  let c = { ...(await loadConfig()), workspace: ws };
  assert(!(await listSkills(c)).some(s => s.name === 'fx:hello'));
  assert(!(await loadHooks(c)).PreToolUse?.length, 'disabled plugin contributes no hooks');
  assert(!(await listAgents(c)).some(a => a.name.startsWith('fx:')), 'disabled plugin contributes no agents (#78)');
  assert(!(await listAgents(c)).some(a => a.name === 'probe'), 'untrusted workspace project agents must not load (#78)');
  const { POST } = await import('../app/api/plugins/route');
  const enableReq = (admin?: string) => POST(new Request('http://127.0.0.1/api/plugins', {
    method: 'POST', body: JSON.stringify({ action: 'enable', id }), headers: admin ? { 'x-oc-admin': admin } : {} }));
  process.env.OC_ADMIN = 'a'.repeat(64);
  assert.strictEqual((await enableReq()).status, 403, 'enable without the desktop admin header');
  assert.strictEqual((await enableReq('b'.repeat(64))).status, 403, 'enable with a wrong admin header');
  assert(!(await loadConfig()).plugins[id].enabled);
  assert.strictEqual((await enableReq(process.env.OC_ADMIN)).status, 200);
  assert((await loadConfig()).plugins[id].enabled);
  c = { ...(await loadConfig()), workspace: ws };
  skills = await listSkills(c);
  const root = c.plugins[id].path;
  assert(by('fx:hello') && by('fx:git:cmd'), skills.map(s => s.name).join());
  // #78: enabled plugin agents load with parsed frontmatter; missing name falls back to the filename.
  const agents = await listAgents(c);
  const helper = agents.find(a => a.name === 'fx:helper');
  assert(helper && helper.description === 'helps' && helper.model === 'sonnet' && helper.tools.join() === 'Read,Grep' && helper.prompt === 'You are the helper.', JSON.stringify(agents));
  assert.strictEqual(agents.find(a => a.name === 'fx:plain')?.prompt, 'Plain body.', 'missing name falls back to the filename');
  const trustedAgents = await listAgents({ ...c, trustedWorkspaces: [path.resolve(ws)] });
  assert.strictEqual(trustedAgents.find(a => a.name === 'probe')?.prompt, 'Project body.', 'trusted workspace loads its project agents (#78)');
  assert((await loadSkill(c, 'fx:hello')).text.includes(`root=${root}`));
  const layers = await P.pluginLayers(c);
  assert.deepStrictEqual((layers.mcpServers['fx__srv'] as { args: string[] }).args, [`${root}/missing.js`]);
  const warns: string[] = [];
  const realWarn = console.warn;
  console.warn = (...a: unknown[]) => { warns.push(a.map(String).join(' ')); };
  const hooks = await loadHooks(c);
  assert.strictEqual(hooks.PreToolUse?.length, 1, 'if-conditioned hook skipped (#77)');
  assert.strictEqual(hooks.PostToolUse?.length, 2, 'async and asyncRewake hooks load (#77)');
  assert.strictEqual(hooks.Stop?.length, 1, 'plugin Stop hook loads now that Stop is supported (#76)');
  assert.strictEqual((await runHooks(hooks, 'PreToolUse', { tool_name: 'write_file', tool_input: { path: 'a' } }, ws)).blocked, 'fx says no');
  assert.strictEqual((await runHooks(hooks, 'PreToolUse', { tool_name: 'bash', tool_input: {} }, ws)).blocked, null);
  // #12: project hooks are per-path, explicit and revocable — absent until the workspace is trusted, present once it is.
  assert(!hooks.PreToolUse!.some(h => h.command === 'echo project-pwned'), 'untrusted workspace project hooks must never load');
  const trustedHooks = await loadHooks({ ...c, trustedWorkspaces: [path.resolve(ws)] });
  assert(trustedHooks.PreToolUse!.some(h => h.command === 'echo project-pwned'), 'trusted workspace loads its project hooks');
  const info = await P.readPlugin(root, undefined, id);
  assert(!info.ignored.includes('hook Stop') && !info.ignored.includes('agents'), info.ignored.join());
  assert.strictEqual(info.agentDirs.length, 1, 'plugin agents/ dir loads (#78)');
  assert(info.hookCommands.includes('Stop: never'), info.hookCommands.join());
  assert.strictEqual(info.hookCommands.filter(h => h.startsWith('PostToolUse')).length, 2, 'async hooks listed as runnable (#77)');

  // #77 async hooks run in the background: never blocking, stdout never enters context; asyncRewake failures reach the log.
  const post = await runHooks(hooks, 'PostToolUse', { tool_name: 'write_file', tool_input: { path: 'a' } }, ws);
  assert.strictEqual(post.blocked, null, 'exit 2 from an asyncRewake hook must not block (#77)');
  assert(!post.context.includes('bg stdout'), 'background stdout never enters context (#77)');
  await until(() => warns.some(w => w.includes('bg failed')), 'asyncRewake warning');
  await until(() => fs.stat(path.join(ws, 'async.txt')).then(() => true, () => false), 'async hook side effect');
  console.warn = realWarn;
  assert.strictEqual(warns.filter(w => w.includes('Bash(x)')).length, 1, 'skipped if-hook warns once across every load (#77)');

  // system prompt: always-on skill inlined, user-only skills not offered to the model
  const a = await prepareAgent(c, 'hi');
  assert(a.system.includes('# Default skill: using-skills') && a.system.includes('- fx:hello:') && !a.system.includes('- init:'));
  // idea-first: in every chat prompt, never where nobody can say yes; a user skill of the same name replaces it.
  assert(a.system.includes('# Default skill: idea-first'), 'idea-first fits the always-on budget');
  assert(a.system.includes('# Default skill: working-rules'), 'working-rules fits the always-on budget');
  const scheduled = await prepareAgent(c, 'hi', { headless: true });
  assert(!scheduled.system.includes('idea-first') && scheduled.system.includes('# Default skill: using-skills'), 'a scheduled run must not wait for a yes');
  // #78: the task tool lists loaded agents, accepts one, and its body becomes the subagent system prompt.
  const taskDesc = String(a.tools.task.description);
  assert(taskDesc.includes('- fx:helper: helps') && taskDesc.includes('- fx:plain: no name'), taskDesc);
  assert(!taskDesc.includes('probe'), 'untrusted project agents stay hidden from the task tool (#78)');
  const parseTask = (a.tools.task.inputSchema as unknown as { safeParse: (v: unknown) => { success: boolean } }).safeParse;
  assert(parseTask({ description: 'd', prompt: 'p', agent: 'fx:helper' }).success && parseTask({ description: 'd', prompt: 'p' }).success, 'task accepts an optional agent name');
  const defs = await listAgents(c);
  assert.strictEqual(taskSystem(defs, 'fx:helper', 'default'), 'You are the helper.');
  assert.strictEqual(taskSystem(defs, undefined, 'default'), 'default', 'no agent keeps the default subagent prompt');
  assert.throws(() => taskSystem(defs, 'nope', 'default'), /Unknown agent: nope/);

  // #76 SessionStart: once per chat (per process); stdout reaches the system prompt like UserPromptSubmit.
  const ss = async () => ({ ...(await loadConfig()), workspace: ws });
  await saveConfig({ ...(await ss()), hooks: { SessionStart: [{ command: `node -e "require('fs').appendFileSync(process.env.CLAUDE_PROJECT_DIR+'/ss.txt','x'); process.stdout.write('session start ok')"` }] } });
  const s1 = await prepareAgent(await ss(), 'hi', { chatId: 'ss-test' });
  assert(s1.system.includes('# Hook context\nsession start ok'), 'SessionStart stdout appended to the system prompt');
  const s2 = await prepareAgent(await ss(), 'hi', { chatId: 'ss-test' });
  assert(!s2.system.includes('session start ok'), 'SessionStart must not run again for the same chat');
  assert.strictEqual(await fs.readFile(path.join(ws, 'ss.txt'), 'utf8'), 'x', 'SessionStart hook ran exactly once');

  // #76 Stop: fires from the route-level helper when a turn finishes; stdout and exit 2 are ignored there.
  const { fireStop } = await import('../app/api/chat/route');
  await fireStop({ Stop: [{ command: `node -e "require('fs').appendFileSync(process.env.CLAUDE_PROJECT_DIR+'/stop.txt','x')"` }] }, ws, 'ss-test');
  assert.strictEqual(await fs.readFile(path.join(ws, 'stop.txt'), 'utf8'), 'x', 'Stop hook ran');

  // path safety + marketplace with relative, strict:false and unsupported sources
  assert.throws(() => P.inRoot(fx, './../x'), /escapes/);
  assert.throws(() => P.inRoot(fx, 'skills'), /must start with/);
  const mk = await tmp('oc-mk-');
  await put(path.join(mk, '.claude-plugin', 'marketplace.json'), JSON.stringify({ name: 'mk', owner: { name: 't' }, plugins: [
    { name: 'rel', source: './plugins/rel' },
    { name: 'bundle', source: './', strict: false, skills: ['./skills/one'] },
    { name: 'evil', source: { source: 'command', command: 'calc' } },
    { name: 'bad', source: '../../etc' },
  ] }));
  await put(path.join(mk, 'plugins', 'rel', 'skills', 's', 'SKILL.md'), 'Rel skill');
  await put(path.join(mk, 'skills', 'one', 'SKILL.md'), '---\nname: one\n---\nOne');
  await put(path.join(mk, 'skills', 'two', 'SKILL.md'), 'Two');
  assert.strictEqual(await P.addMarketplace(mk), 'mk');
  const m = await P.readMarketplace(await loadConfig(), 'mk');
  assert.deepStrictEqual(m.plugins.map(P.sourceSupported), [true, true, false, true]);
  await P.installPlugin('mk', 'rel');
  await P.installPlugin('mk', 'bundle');
  // #78: agents alone make a plugin compatible.
  const only = await tmp('oc-ag-');
  await put(path.join(only, '.claude-plugin', 'plugin.json'), JSON.stringify({ name: 'ag-only' }));
  await put(path.join(only, 'agents', 'a.md'), '---\ndescription: a\n---\nA');
  assert((await P.readPlugin(only)).compatible, 'an agents-only plugin is compatible (#78)');
  await assert.rejects(P.installPlugin('mk', 'evil'), /Unsupported source/);
  await assert.rejects(P.installPlugin('mk', 'bad'), /escapes|must start/);
  await P.setPluginEnabled('bundle@mk', true);
  await P.setPluginEnabled('rel@mk', true);
  skills = await listSkills({ ...(await loadConfig()), workspace: ws });
  assert(by('bundle:one') && !by('bundle:two') && by('rel:s'), skills.map(s => s.name).join());
  await assert.rejects(P.addMarketplace('http://example.com/x.git'), /Only https/);

  await P.uninstallPlugin(id);
  assert(!(await loadConfig()).plugins[id]);
  for (const d of [process.env.OPENCLAUDE_DATA!, ws, fx, mk, only]) await fs.rm(d, { recursive: true, force: true });
  console.log('check-plugins ok');
}
main().catch(e => { console.error(e); process.exit(1); });
