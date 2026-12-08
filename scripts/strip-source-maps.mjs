// Tauri bundles .next/server/ wholesale; its .js.map files embed raw TS
// (sourcesContent), shipping app/ and lib/ sources in the installer.
// Run after `next build`, inside beforeBuildCommand.
import { readdirSync, rmSync } from 'node:fs';
import { join } from 'node:path';

let removed = 0;
function walk(dir) {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return; // dir not built yet (e.g. next dev)
  }
  for (const entry of entries) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) walk(path);
    else if (entry.name.endsWith('.map')) {
      rmSync(path);
      removed++;
    }
  }
}

walk(join('.next', 'server'));
walk(join('.next', 'static'));
console.log(`strip-source-maps: removed ${removed} .map file(s)`);
