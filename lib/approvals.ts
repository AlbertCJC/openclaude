import { createHash, randomBytes } from 'crypto';
import { mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'fs';
import path from 'path';
import { DATA } from './config';

// The key that signs approval requests, and one empty file per approval already used. Both are on disk so a card that is
// still open survives a restart, and so does the record that stops a used one from running again. They share a folder:
// deleting it drops both, never just the record.
// Not encrypted: the enc2: key can be derived by anything able to read this folder (see config.ts), so it would add nothing.
const DIR = path.join(DATA, 'approvals');
const SECRET = path.join(DIR, 'secret');
/** Used approvals kept before the secret is replaced. Replacing it voids every older signature, so only then can they go. */
export const MAX_USED = 1000;

const code = (e: unknown) => (e as NodeJS.ErrnoException).code;

function rotate(): string {
  mkdirSync(DIR, { recursive: true, mode: 0o700 });
  // Listed before the new secret is in place: a file added after that belongs to the new secret and must stay.
  const old = readdirSync(DIR).filter(f => f !== 'secret');
  const secret = randomBytes(32).toString('hex');
  const tmp = `${SECRET}.${randomBytes(8).toString('hex')}.tmp`;
  writeFileSync(tmp, secret, { mode: 0o600, flag: 'wx', flush: true });
  renameSync(tmp, SECRET);
  for (const f of old) rmSync(path.join(DIR, f), { force: true });
  return secret;
}

/** The signing secret. A missing or damaged one, or a full record, gets a new one: cards still open must then be asked again. */
export function approvalSecret(): string {
  let secret = '';
  try { secret = readFileSync(SECRET, 'utf8'); } catch (e) { if (code(e) !== 'ENOENT') throw e; }
  return /^[0-9a-f]{64}$/.test(secret) && readdirSync(DIR).length <= MAX_USED ? secret : rotate();
}

/** Mark approvals whose signature was verified with `secret` as used; false if one already was or the secret has been replaced.
 *  Throws when it can't be recorded, so the tool doesn't run. */
export function claimApprovals(secret: string, ids: string[]): boolean {
  for (const id of ids) {
    // `wx` lets only one request, or one server on this data dir, create the file.
    try { writeFileSync(path.join(DIR, createHash('sha256').update(id).digest('hex')), '', { mode: 0o600, flag: 'wx', flush: true }); } catch (e) {
      if (code(e) === 'EEXIST') return false;
      throw e;
    }
  }
  // Checked after creating the files: rotate() replaces the secret before it deletes any, so an unchanged secret means none were missing.
  return !ids.length || readFileSync(SECRET, 'utf8') === secret;
}
