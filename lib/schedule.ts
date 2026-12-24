import { promises as fs } from 'fs';
import path from 'path';
import { randomUUID } from 'crypto';
import { DATA, loadConfig } from './config';

export type Schedule = { id: string; cron: string; prompt: string; enabled: boolean; lastRun?: number; createdAt?: number; missed?: number[]; workspace?: string };
const FILE = path.join(DATA, 'schedules.json');

export const listSchedules = async (): Promise<Schedule[]> => JSON.parse(await fs.readFile(FILE, 'utf8').catch(() => '[]'));
const write = async (s: Schedule[]) => { await fs.mkdir(DATA, { recursive: true }); await fs.writeFile(FILE, JSON.stringify(s, null, 1)); };

function field(spec: string, v: number, min: number, max: number) {
  return spec.split(',').some(part => {
    const [range, stepS] = part.split('/');
    const step = stepS ? Number(stepS) : 1;
    const [a, b0] = range === '*' ? [min, max] : range.split('-').map(Number);
    const b = b0 ?? (stepS ? max : a);
    if ([a, b, step].some(Number.isNaN) || step < 1) throw new Error(`Bad cron field "${part}"`);
    return v >= a && v <= b && (v - a) % step === 0;
  });
}
export function cronMatches(cron: string, d: Date) {
  const f = cron.trim().split(/\s+/);
  if (f.length !== 5) throw new Error('Cron needs 5 fields: minute hour day-of-month month day-of-week');
  return field(f[0], d.getMinutes(), 0, 59) && field(f[1], d.getHours(), 0, 23) && field(f[2], d.getDate(), 1, 31)
    && field(f[3], d.getMonth() + 1, 1, 12) && field(f[4], d.getDay(), 0, 6);
}

export async function addSchedule(cron: string, prompt: string, workspace: string) {
  cronMatches(cron, new Date()); // validate
  const s: Schedule = { id: `sched-${randomUUID().slice(0, 8)}`, cron, prompt, enabled: true, createdAt: Date.now(), workspace };
  await write([...await listSchedules(), s]);
  ensureScheduler();
  return s;
}
export const deleteSchedule = async (id: string) => write((await listSchedules()).filter(s => s.id !== id));

/** Cron fire times in (from, to] that fell while the app was closed (#15). */
export function missedTimes(cron: string, from: number, to: number): number[] {
  const start = Math.max(from, to - 30 * 86_400_000); // shortcut: gaps longer than 30d report only the last 30 days
  const out: number[] = [];
  // Strictly after `from`: a fire time equal to lastRun/createdAt already happened.
  for (let t = Math.floor(start / 60_000) * 60_000 + 60_000; t <= to; t += 60_000)
    try { if (cronMatches(cron, new Date(t))) out.push(t); } catch { return []; }
  return out;
}

const CLAIMS = path.join(DATA, 'schedule-claims');
/** A claim file's name: the id with anything but letters, digits, `-` and `_` turned into `_`, then the minute. Rust names it the same way. */
const claimName = (id: string, minute: number) => `${id.replace(/[^A-Za-z0-9_-]/gu, '_')}-${minute}`;

/** Delete claims from more than a day before `minute`. */
async function expireClaims(minute: number) {
  for (const name of await fs.readdir(CLAIMS)) {
    if (Number(name.slice(name.lastIndexOf('-') + 1)) < minute - 1440) await fs.rm(path.join(CLAIMS, name), { force: true });
  }
}

/** Claim the run of `id` in the minute `at` falls in. The file is created "fail if it exists", so of two runners only one gets it (#139). Any filesystem error other than "exists" still runs the schedule. */
export async function claimRun(id: string, at: number): Promise<boolean> {
  const minute = Math.floor(at / 60_000);
  try {
    await fs.mkdir(CLAIMS, { recursive: true });
    await expireClaims(minute).catch(() => {});
    await fs.writeFile(path.join(CLAIMS, claimName(id, minute)), '', { flag: 'wx' });
    return true;
  } catch (e) { return (e as NodeJS.ErrnoException).code !== 'EEXIST'; }
}

/** Record runs missed while the app was closed — once per launch; the next successful run moves lastRun and drops them off. */
async function recordMissed() {
  const list = await listSchedules();
  const to = Date.now() - 60_000; // the current minute belongs to the 30s tick
  let changed = false;
  for (const s of list) {
    const from = s.lastRun ?? s.createdAt;
    if (!s.enabled || from === undefined || from > to) continue;
    const times = missedTimes(s.cron, from, to);
    if (JSON.stringify(times) !== JSON.stringify(s.missed ?? [])) {
      if (times.length) s.missed = times; else delete s.missed;
      changed = true;
    }
  }
  if (changed) await write(list);
}

/** One scheduled run in the schedule's own folder (older schedules have none and use the current one). Exported for its check script. */
export async function runHeadless(s: Schedule) {
  const { generateText, isStepCount } = await import('ai');
  const { prepareAgent } = await import('./agent');
  const { saveChat } = await import('./history');
  const { runWithWorkspace } = await import('./tools');
  const cfg = await loadConfig();
  const c = { ...cfg, workspace: s.workspace || cfg.workspace, mode: 'auto' as const };
  const id = `${s.id}-${Date.now()}`;
  const save = (text: string) => saveChat({ id, title: `⏰ ${s.prompt.slice(0, 50)}`, updated: Date.now(), workspace: c.workspace, messages: [
    { id: `${id}-u`, role: 'user', parts: [{ type: 'text', text: s.prompt }] },
    { id: `${id}-a`, role: 'assistant', parts: [{ type: 'text', text }] },
  ] });
  if (s.workspace && !await fs.stat(s.workspace).then(x => x.isDirectory(), () => false)) return save(`Scheduled run skipped: folder not found: ${s.workspace}`);
  // #13: run the whole headless turn inside its workspace scope, like the chat route does.
  await runWithWorkspace(c.workspace, async () => {
    const a = await prepareAgent(c, s.prompt, { headless: true });
    // Headless: no one can approve, so anything that would ask is denied.
    const tools = Object.fromEntries(Object.entries(a.tools).filter(([n]) => !['ask_user', 'exit_plan_mode'].includes(n) && !n.startsWith('schedule_')));
    let text: string;
    try {
      const r = await generateText({
        model: a.model, providerOptions: a.providerOptions, system: a.system, prompt: s.prompt, tools, stopWhen: isStepCount(20),
        toolApproval: async (o: Parameters<typeof a.toolApproval>[0]) => {
          const v = await a.toolApproval(o);
          return v === 'user-approval' ? { type: 'denied' as const, reason: 'Scheduled run: no one to approve' } : v;
        },
      });
      text = r.text;
    } catch (e) { text = `Scheduled run failed: ${(e as Error).message}`; }
    await save(text);
  });
}

const g = globalThis as { __ocScheduler?: NodeJS.Timeout };
export function ensureScheduler() {
  if (g.__ocScheduler) return;
  recordMissed().catch(() => {}); // #15: surface fire times missed while the app was closed
  g.__ocScheduler = setInterval(async () => {
    const now = new Date();
    const list = await listSchedules();
    let changed = false;
    for (const s of list) {
      if (!s.enabled || (s.lastRun && now.getTime() - s.lastRun < 55_000)) continue;
      try { if (!cronMatches(s.cron, now)) continue; } catch { continue; }
      if (!await claimRun(s.id, now.getTime())) continue; // the desktop app got this minute first
      s.lastRun = now.getTime(); changed = true;
      runHeadless(s).catch(() => {});
    }
    if (changed) await write(list);
  }, 30_000); // ponytail: 30s poll + 55s guard so each minute fires once
}
