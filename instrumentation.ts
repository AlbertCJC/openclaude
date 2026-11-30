// Next runs register() once when the server boots (dev, `next start`, and the Electron in-process server).
export async function register() {
  // Imports stay inside this check so the edge build drops them (they need fs/child_process).
  if (process.env.NEXT_RUNTIME === 'nodejs') {
    const { ensureScheduler } = await import('./lib/schedule');
    const { killAllJobs } = await import('./lib/jobs');
    ensureScheduler(); // #31: schedules fire after launch without waiting for a chat
    // #32: don't orphan bash run_in_background processes (process trees on Windows).
    process.once('exit', killAllJobs);
    for (const sig of ['SIGINT', 'SIGTERM'] as const) process.once(sig, () => { killAllJobs(); process.exit(0); });
  }
}
