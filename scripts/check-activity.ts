// Activity panel model: grouping (git, terminal, files, web, other), status mapping, error extraction, duration formatting. Run: npm test
import assert from 'assert';
import { deriveTurnActivity, formatDuration, mapToolState } from '../lib/activity';

assert.strictEqual(formatDuration(400), '<1s');
assert.strictEqual(formatDuration(12_000), '12s');
assert.strictEqual(formatDuration(660_000), '11m');
assert.strictEqual(formatDuration(65_000), '1m 5s');
assert.strictEqual(formatDuration(3_660_000), '1h 1m');

assert.strictEqual(mapToolState('input-streaming', undefined, true), 'running');
assert.strictEqual(mapToolState('approval-requested', { isAutomatic: false }, true), 'pending');
// The stream ends while an approval is open, so the chat isn't live but the tool is still waiting.
assert.strictEqual(mapToolState('approval-requested', undefined, false), 'pending');
assert.strictEqual(mapToolState('output-available', undefined, false), 'completed');
assert.strictEqual(mapToolState('output-error', undefined, false), 'failed');
assert.strictEqual(mapToolState('output-denied', undefined, false), 'failed');
assert.strictEqual(mapToolState('input-available', undefined, false), 'failed');

const empty = deriveTurnActivity([{ type: 'text', text: 'hello' }, { type: 'tool-todo_write', toolCallId: 't0', state: 'output-available', input: { todos: [] } }]);
assert.strictEqual(empty, null);

const parts = [
  { type: 'tool-bash', toolCallId: 'c1', state: 'output-available', input: { command: 'git status' }, output: 'On branch main' },
  { type: 'tool-bash', toolCallId: 'c2', state: 'output-available', input: { command: 'git commit -m "init"' }, output: '[main 123] init' },
  { type: 'tool-bash', toolCallId: 'c3', state: 'output-error', input: { command: 'npm test' }, errorText: 'Exit code 1' },
  { type: 'tool-write_file', toolCallId: 'c4', state: 'output-available', input: { path: 'src/a.ts' }, output: 'ok' },
  { type: 'tool-edit_file', toolCallId: 'c5', state: 'approval-requested', input: { path: 'src/b.ts' }, approval: { id: 'a1', isAutomatic: false } },
  { type: 'tool-web_search', toolCallId: 'c6', state: 'input-available', input: { query: 'openclaude' } },
];

const act = deriveTurnActivity(parts, { startedAt: 1000, finishedAt: 13_000 }, { c1: { startedAt: 1000, finishedAt: 2000 } }, true);
assert(act);
assert.strictEqual(act.items.length, 6);
assert.strictEqual(act.status, 'running');
assert.deepStrictEqual(act.counts, { running: 1, pending: 1, completed: 3, failed: 1 });
assert.deepStrictEqual(act.groups.map(g => g.id), ['git', 'terminal', 'files', 'web']);

const gitGroup = act.groups.find(g => g.id === 'git')!;
assert.strictEqual(gitGroup.items[0].label, 'Checked git status');
assert.strictEqual(gitGroup.items[1].label, 'Committed git changes');
assert.strictEqual(gitGroup.items[0].finishedAt, 2000);

const termGroup = act.groups.find(g => g.id === 'terminal')!;
assert.strictEqual(termGroup.status, 'failed');
assert.strictEqual(termGroup.items[0].errorText, 'Exit code 1');

const fileGroup = act.groups.find(g => g.id === 'files')!;
assert.strictEqual(fileGroup.items[0].fileOp, 'created');
assert.strictEqual(fileGroup.items[1].fileOp, 'modified');
assert.strictEqual(fileGroup.items[1].status, 'pending');

console.log('activity ok');
