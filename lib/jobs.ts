import { spawn, spawnSync, type ChildProcess } from 'child_process';

type Job = { id: string; command: string; proc: ChildProcess; out: string; read: number; exit: number | null };
// ponytail: in-memory; killAllJobs stops them when the app exits.
// On globalThis because instrumentation.ts is bundled apart from the routes and needs the same Map.
const g = globalThis as { __ocJobs?: Map<string, Job> };
export const jobs = (g.__ocJobs ??= new Map<string, Job>());

export function startJob(command: string, cwd: string) {
  const id = `job${jobs.size + 1}`; // entries are never removed, so size is a unique counter
  const proc = spawn(command, { cwd, shell: true, windowsHide: true });
  const job: Job = { id, command, proc, out: '', read: 0, exit: null };
  const add = (b: Buffer) => { job.out = (job.out + b).slice(-1_000_000); job.read = Math.min(job.read, job.out.length); };
  proc.stdout?.on('data', add);
  proc.stderr?.on('data', add);
  proc.on('exit', code => { job.exit = code ?? -1; });
  jobs.set(id, job);
  return id;
}

export function readJob(id: string, filter?: string) {
  const j = jobs.get(id);
  if (!j) throw new Error(`No job ${id}`);
  let text = j.out.slice(j.read);
  j.read = j.out.length;
  if (filter) { const re = new RegExp(filter, 'i'); text = text.split('\n').filter(l => re.test(l)).join('\n'); }
  return `[${j.exit === null ? 'running' : `exited ${j.exit}`}]\n${text.slice(-20000)}`;
}

export function killJob(id: string) {
  const j = jobs.get(id);
  if (!j) throw new Error(`No job ${id}`);
  if (j.exit === null) {
    if (process.platform === 'win32' && j.proc.pid) spawn('taskkill', ['/pid', String(j.proc.pid), '/T', '/F']);
    else j.proc.kill();
  }
  return `Killed ${id}`;
}

// Sync: an 'exit' handler can't wait for an async taskkill.
export function killAllJobs() {
  for (const j of jobs.values()) {
    if (j.exit !== null || !j.proc.pid) continue;
    if (process.platform === 'win32') spawnSync('taskkill', ['/pid', String(j.proc.pid), '/T', '/F'], { windowsHide: true });
    else j.proc.kill();
  }
}

export const listJobs = () => [...jobs.values()].map(j => ({ id: j.id, command: j.command, status: j.exit === null ? 'running' : `exited ${j.exit}` }));
