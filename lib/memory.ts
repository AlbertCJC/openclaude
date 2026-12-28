// Long-term memory across chats: one SQLite file, FTS5 keyword search + optional embeddings, fused with RRF.
import { existsSync, mkdirSync } from 'fs';
import path from 'path';
import type { DatabaseSync } from 'node:sqlite';
import { embed, generateText, type LanguageModel } from 'ai';
import { DATA, type Config } from './config';

export type Memory = { id: number; text: string; kind: string; workspace: string; created_at: number };
export type Embed = (text: string) => Promise<number[]>;
export const KINDS = ['fact', 'decision', 'preference', 'todo'] as const;

const FILE = path.join(DATA, 'memory.db');
let db: DatabaseSync | undefined;
// Node 22 warns that node:sqlite is experimental the first time it loads. A static import would load it before any code here
// runs, so load it on first use and drop that one warning; emitWarning is only replaced for this synchronous call.
function loadSqlite() {
  const emit = process.emitWarning;
  process.emitWarning = ((w: string | Error, ...rest: unknown[]) => {
    if (rest[0] === 'ExperimentalWarning' && String(w).startsWith('SQLite ')) return;
    Reflect.apply(emit, process, [w, ...rest]);
  }) as typeof process.emitWarning;
  try { return process.getBuiltinModule('node:sqlite'); } finally { process.emitWarning = emit; }
}
function open() {
  if (db) return db;
  mkdirSync(DATA, { recursive: true });
  db = new (loadSqlite().DatabaseSync)(FILE);
  db.exec(`
    CREATE TABLE IF NOT EXISTS memories(id INTEGER PRIMARY KEY, text TEXT NOT NULL, kind TEXT NOT NULL, workspace TEXT NOT NULL,
      chat_id TEXT, created_at INTEGER NOT NULL, superseded_by INTEGER, embedding BLOB, embed_model TEXT);
    CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(text, content='memories', content_rowid='id', tokenize='porter unicode61');
    CREATE TRIGGER IF NOT EXISTS mem_ai AFTER INSERT ON memories BEGIN INSERT INTO memories_fts(rowid, text) VALUES (new.id, new.text); END;
    CREATE TRIGGER IF NOT EXISTS mem_ad AFTER DELETE ON memories BEGIN INSERT INTO memories_fts(memories_fts, rowid, text) VALUES ('delete', old.id, old.text); END;`);
  return db;
}

/** The embedding function for cfg.embeddingModel, or undefined when vector search is off. */
export async function embedderFor(c: Config): Promise<Embed | undefined> {
  if (!c.embeddingModel) return undefined;
  const { makeModel } = await import('./agent');
  const model = makeModel(c, c.embeddingModel).embedding();
  return async text => (await embed({ model, value: text })).embedding;
}

const blob = (v: number[]) => new Uint8Array(new Float32Array(v).buffer);
const vec = (b: Uint8Array) => new Float32Array(b.buffer, b.byteOffset, b.byteLength / 4);
function cosine(a: ArrayLike<number>, b: ArrayLike<number>) {
  if (a.length !== b.length) return -1; // stored with a different embedding model
  let d = 0, x = 0, y = 0;
  for (let i = 0; i < a.length; i++) { d += a[i] * b[i]; x += a[i] * a[i]; y += b[i] * b[i]; }
  return d / (Math.sqrt(x * y) || 1);
}

export async function addMemory(text: string, o: { kind?: string; workspace: string; chatId?: string; embed?: Embed; embedModel?: string }) {
  const e = o.embed ? await o.embed(text).catch(() => null) : null;
  const r = open().prepare('INSERT INTO memories(text, kind, workspace, chat_id, created_at, embedding, embed_model) VALUES (?,?,?,?,?,?,?)')
    .run(text.trim(), o.kind ?? 'fact', o.workspace, o.chatId ?? null, Date.now(), e ? blob(e) : null, e ? o.embedModel ?? 'default' : null);
  return Number(r.lastInsertRowid);
}
/** Replace a memory: the old row is kept but superseded, so it drops out of search. */
export async function updateMemory(id: number, text: string, o: Parameters<typeof addMemory>[1]) {
  const nid = await addMemory(text, o);
  open().prepare('UPDATE memories SET superseded_by = ? WHERE id = ?').run(nid, id);
  return nid;
}
export const forgetMemory = (id: number) => open().prepare('DELETE FROM memories WHERE id = ?').run(id).changes > 0;
export const listMemories = (workspace: string, limit = 50) => open().prepare(
  "SELECT id, text, kind, workspace, created_at FROM memories WHERE superseded_by IS NULL AND workspace IN (?, '*') ORDER BY id DESC LIMIT ?").all(workspace, limit) as Memory[];

// Words -> an OR query, so "which port" matches "runs on port 3000". Quoting keeps FTS syntax out of user text.
const ftsQuery = (q: string) => [...new Set(q.toLowerCase().match(/[\p{L}\p{N}_]{3,}/gu) ?? [])].slice(0, 24).map(w => `"${w}"`).join(' OR ');

/** Hybrid search: BM25 top 20 and (if embed is given) cosine top 20, merged with Reciprocal Rank Fusion. */
export async function searchMemory(q: string, o: { workspace: string; k?: number; embed?: Embed }) {
  const d = open(), k = o.k ?? 6, rrf = new Map<number, number>();
  const add = (ids: number[]) => ids.forEach((id, rank) => rrf.set(id, (rrf.get(id) ?? 0) + 1 / (60 + rank)));
  const live = "m.superseded_by IS NULL AND m.workspace IN (?, '*')";
  const fq = ftsQuery(q);
  if (fq) add((d.prepare(`SELECT m.id FROM memories_fts f JOIN memories m ON m.id = f.rowid WHERE memories_fts MATCH ? AND ${live} ORDER BY bm25(memories_fts) LIMIT 20`)
    .all(fq, o.workspace) as { id: number }[]).map(r => r.id));
  const qv = o.embed && q.trim() ? await o.embed(q).catch(() => null) : null;
  if (qv) {
    // ponytail: brute-force cosine over every stored vector; fine to ~50k memories, use sqlite-vec beyond that.
    const rows = d.prepare(`SELECT m.id, m.embedding FROM memories m WHERE m.embedding IS NOT NULL AND ${live}`).all(o.workspace) as { id: number; embedding: Uint8Array }[];
    add(rows.map(r => ({ id: r.id, s: cosine(qv, vec(r.embedding)) })).sort((a, b) => b.s - a.s).slice(0, 20).map(r => r.id));
  }
  const ids = [...rrf].sort((a, b) => b[1] - a[1]).slice(0, k).map(([id]) => id);
  if (!ids.length) return [];
  const rows = d.prepare(`SELECT id, text, kind, workspace, created_at FROM memories WHERE id IN (${ids.map(() => '?').join(',')})`).all(...ids) as Memory[];
  return ids.map(id => rows.find(r => r.id === id)!).filter(Boolean);
}

/** System-prompt block of memories relevant to this prompt, capped at `max` chars. */
export async function recall(prompt: string, o: { workspace: string; embed?: Embed; max?: number }) {
  if (!prompt.trim() || (!db && !existsSync(FILE))) return ''; // nothing saved yet: don't create the file just to search it
  let out = '';
  for (const m of await searchMemory(prompt, o)) {
    const line = `- [${m.kind}] ${m.text}\n`;
    if (out.length + line.length > (o.max ?? 2000)) break;
    out += line;
  }
  return out.trim();
}

export type Fact = { text: string; kind: string };
export type Decide = (fact: string, near: Memory[]) => Promise<string>;
/** Mem0-style write path: for each new fact, ADD, UPDATE <id> (supersede) or NOOP against its nearest memories. */
export async function reconcile(facts: Fact[], o: { workspace: string; chatId?: string; embed?: Embed; model?: LanguageModel; decide?: Decide }) {
  const decide: Decide = o.decide ?? (async (fact, near) => (await generateText({
    model: o.model!, maxOutputTokens: 20,
    prompt: `Existing memories:\n${near.map(m => `[${m.id}] ${m.text}`).join('\n')}\n\nNew fact: ${fact}\n\nReply with exactly one of: ADD (new information), UPDATE <id> (replaces or corrects that memory), NOOP (already known).`,
  })).text);
  for (const f of facts.slice(0, 10)) {
    const near = await searchMemory(f.text, { workspace: o.workspace, embed: o.embed, k: 3 });
    const same = near.some(m => m.text.toLowerCase() === f.text.trim().toLowerCase());
    const v = same ? 'NOOP' : near.length ? (await decide(f.text, near).catch(() => 'ADD')).trim().toUpperCase() : 'ADD';
    const up = /^UPDATE\s+(\d+)/.exec(v);
    if (up && near.some(m => m.id === +up[1])) await updateMemory(+up[1], f.text, { ...o, kind: f.kind });
    else if (!v.startsWith('NOOP')) await addMemory(f.text, { ...o, kind: f.kind });
  }
}
