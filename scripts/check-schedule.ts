// Schedules keep the folder they were created in, whatever folder is open when they fire. Run: npm test
import assert from 'assert';
import fs from 'fs';
import http from 'http';
import os from 'os';
import path from 'path';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-sched-'));
process.env.OPENCLAUDE_DATA = dir; // DATA is read at module load

async function main() {
  // Not inside the data dir: tools can't see anything there.
  const own = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-own-')), open = fs.mkdtempSync(path.join(os.tmpdir(), 'oc-open-'));
  fs.writeFileSync(path.join(own, 'mine.txt'), '');
  const bodies: string[] = [];
  const server = http.createServer((req, res) => {
    let b = ''; req.on('data', d => { b += d; }); req.on('end', () => {
      bodies.push(b);
      const message = bodies.length === 1
        ? { role: 'assistant', content: null, tool_calls: [{ id: 'l', type: 'function', function: { name: 'list_files', arguments: '{"dir":"."}' } }] }
        : { role: 'assistant', content: 'done' };
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ id: '1', object: 'chat.completion', created: 0, model: 'x', choices: [{ index: 0, message, finish_reason: bodies.length === 1 ? 'tool_calls' : 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 } }));
    });
  });
  await new Promise<void>(r => server.listen(0, '127.0.0.1', r));
  const { port } = server.address() as { port: number };
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ workspace: open, model: 'mock/x', memory: false,
    custom: [{ id: 'mock', name: 'Mock', baseURL: `http://127.0.0.1:${port}/v1`, keyName: 'Mock', example: 'mock/x', local: true }] }));

  const { addSchedule, listSchedules, runHeadless } = await import('../lib/schedule');
  const { listChats, loadChat } = await import('../lib/history');
  const s = await addSchedule('0 9 * * *', 'list the files', own);
  assert.strictEqual((await listSchedules())[0].workspace, own);

  await runHeadless(s);
  assert(bodies[1]?.includes('mine.txt'), 'the run did not see its own folder');
  assert.strictEqual((await loadChat((await listChats())[0]!.id)).workspace, own);

  const asked = bodies.length;
  await runHeadless({ ...s, id: 'gone', workspace: path.join(dir, 'gone') });
  assert.strictEqual(bodies.length, asked, 'nothing may run in another folder instead');
  const skipped = await loadChat((await listChats()).find(c => c!.id.startsWith('gone-'))!.id);
  assert(JSON.stringify(skipped.messages).includes('Scheduled run skipped: folder not found: '));

  // Task 35: one claim per schedule and minute, whichever runner asks first; the same file names as Rust.
  const { claimRun } = await import('../lib/schedule');
  const claims = path.join(dir, 'schedule-claims');
  const at = 30_000_000 * 60_000 + 5_000; // minute 30000000
  assert.strictEqual(await claimRun('sched-beef0001', at), true);
  assert.strictEqual(await claimRun('sched-beef0001', at + 1_000), false, 'the second runner skips');
  assert.strictEqual(await claimRun('sched-beef0001', at + 60_000), true, 'the next minute is a new run');
  assert(fs.existsSync(path.join(claims, 'sched-beef0001-30000000')));
  assert.strictEqual(await claimRun('a b/c', at), true); // ids are sanitized into file names
  assert(fs.existsSync(path.join(claims, 'a_b_c-30000000')));
  // A claim from over a day ago is deleted.
  const old = path.join(claims, `sched-beef0001-${30_000_000 - 1441}`);
  fs.writeFileSync(old, '');
  assert.strictEqual(await claimRun('sched-beef0002', at), true);
  assert(!fs.existsSync(old), 'a stale claim expires');

  server.close();
  for (const d of [dir, own, open]) fs.rmSync(d, { recursive: true, force: true });
  console.log('schedule ok');
  process.exit(0); // addSchedule started the 30s ticker
}
main().catch(e => { console.error(e); process.exit(1); });
