//! Long-term memory across chats — port of `lib/memory.ts`.
//!
//! One SQLite file in the data dir (`memory.db`), FTS5 keyword search plus an
//! optional embedding vector search, fused with Reciprocal Rank Fusion. The
//! schema, queries and scoring are ported verbatim, so the Node engine and
//! this one read and write the same file.
//!
//! The embedder is injected (`&Embed`) so tests run offline; production code
//! passes [`embedder`]. P3b wires the call sites: `agent::prepare` calls
//! [`recall`] before each turn, the `memory_*` tools call
//! [`add_memory`]/[`search_memory`], and compaction extracts through
//! [`StoreSink`] — storage itself stays behind this module's API.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::Value;

use crate::config::{self, Config};

/// `KINDS` in lib/memory.ts. Stored as free-form text because the compaction
/// prompt may hand back any label (`parse_facts` falls back to `fact`).
pub const KINDS: [&str; 4] = ["fact", "decision", "preference", "todo"];

/// `memories` row, minus the columns the TS `Memory` type drops.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Memory {
    pub id: i64,
    pub text: String,
    pub kind: String,
    pub workspace: String,
    pub created_at: i64,
}

/// One durable fact extracted from a compaction summary (`Fact` in lib/memory.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub text: String,
    pub kind: String,
}

/// The embedding function for a text (`Embed` in lib/memory.ts). Sync and
/// injectable: tests stub it, [`embedder`] wraps the HTTP call. `Send + Sync`
/// so the agent's tool closures can hold one across `.await`.
pub type Embed = dyn Fn(&str) -> Vec<f32> + Send + Sync;

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Schema verbatim from lib/memory.ts `open()` — same tables, same FTS5
/// external-content table, same triggers.
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS memories(id INTEGER PRIMARY KEY, text TEXT NOT NULL, kind TEXT NOT NULL, workspace TEXT NOT NULL,
      chat_id TEXT, created_at INTEGER NOT NULL, superseded_by INTEGER, embedding BLOB, embed_model TEXT);
    CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(text, content='memories', content_rowid='id', tokenize='porter unicode61');
    CREATE TRIGGER IF NOT EXISTS mem_ai AFTER INSERT ON memories BEGIN INSERT INTO memories_fts(rowid, text) VALUES (new.id, new.text); END;
    CREATE TRIGGER IF NOT EXISTS mem_ad AFTER DELETE ON memories BEGIN INSERT INTO memories_fts(memories_fts, rowid, text) VALUES ('delete', old.id, old.text); END;";

/// `m.superseded_by IS NULL AND m.workspace IN (?, '*')` — the "live rows"
/// filter shared by both search branches.
const LIVE: &str = "m.superseded_by IS NULL AND m.workspace IN (?, '*')";

/// One connection per process, like the module-level `db` in lib/memory.ts.
static DB: Mutex<Option<Connection>> = Mutex::new(None);

fn db_path() -> PathBuf {
    config::data_dir().join("memory.db")
}

fn lock_db() -> Result<MutexGuard<'static, Option<Connection>>, MemoryError> {
    let mut guard = DB.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let path = db_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&path)?;
        conn.execute_batch(SCHEMA)?;
        *guard = Some(conn);
    }
    Ok(guard)
}

fn with_db<T>(f: impl FnOnce(&Connection) -> Result<T, MemoryError>) -> Result<T, MemoryError> {
    let guard = lock_db()?;
    let conn = guard.as_ref().expect("lock_db opens the connection");
    f(conn)
}

/// True when the store already exists — `recall` must not create `memory.db`
/// just to search an empty one (TS `!db && !existsSync(FILE)`).
fn store_exists() -> bool {
    let guard = DB.lock().unwrap_or_else(|e| e.into_inner());
    guard.is_some() || db_path().exists()
}

/// Test-only: drop the connection so the next call reopens at the new
/// `OPENCLAUDE_DATA`.
#[cfg(test)]
pub(crate) fn close() {
    let mut guard = DB.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn row_to_memory(row: &rusqlite::Row<'_>) -> rusqlite::Result<Memory> {
    Ok(Memory {
        id: row.get(0)?,
        text: row.get(1)?,
        kind: row.get(2)?,
        workspace: row.get(3)?,
        created_at: row.get(4)?,
    })
}

/// Store a memory. `kind` defaults to `"fact"` at the call sites that omit it
/// (TS `o.kind ?? 'fact'`); an embedding failure stores a NULL vector, exactly
/// like the TS `.catch(() => null)`.
pub fn add_memory(
    text: &str,
    kind: &str,
    workspace: &str,
    chat_id: Option<&str>,
    embed: Option<&Embed>,
    embed_model: Option<&str>,
) -> Result<i64, MemoryError> {
    let embedding = embed.map(|f| f(text)).filter(|v| !v.is_empty());
    with_db(|conn| {
        conn.execute(
            "INSERT INTO memories(text, kind, workspace, chat_id, created_at, embedding, embed_model) VALUES (?,?,?,?,?,?,?)",
            params![
                text.trim(),
                kind,
                workspace,
                chat_id,
                now_ms(),
                embedding.as_deref().map(blob),
                embedding
                    .as_ref()
                    .map(|_| embed_model.unwrap_or("default").to_string()),
            ],
        )?;
        Ok(conn.last_insert_rowid())
    })
}

/// Replace a memory: the old row is kept but superseded, so it drops out of
/// search (`updateMemory` in lib/memory.ts).
pub fn update_memory(
    id: i64,
    text: &str,
    kind: &str,
    workspace: &str,
    chat_id: Option<&str>,
    embed: Option<&Embed>,
    embed_model: Option<&str>,
) -> Result<i64, MemoryError> {
    let new_id = add_memory(text, kind, workspace, chat_id, embed, embed_model)?;
    with_db(|conn| {
        conn.execute(
            "UPDATE memories SET superseded_by = ? WHERE id = ?",
            params![new_id, id],
        )?;
        Ok(new_id)
    })
}

/// Delete a row; `false` when the id was already gone.
pub fn forget_memory(id: i64) -> Result<bool, MemoryError> {
    with_db(|conn| Ok(conn.execute("DELETE FROM memories WHERE id = ?", [id])? > 0))
}

/// Live memories of one workspace (plus the shared `'*'` workspace), newest
/// first.
pub fn list_memories(workspace: &str, limit: i64) -> Result<Vec<Memory>, MemoryError> {
    with_db(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, text, kind, workspace, created_at FROM memories \
             WHERE superseded_by IS NULL AND workspace IN (?, '*') \
             ORDER BY id DESC LIMIT ?",
        )?;
        let rows = stmt
            .query_map(params![workspace, limit], row_to_memory)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// Words -> an OR query, so "which port" matches "runs on port 3000". Quoting
/// keeps FTS syntax out of user text; at most 24 distinct words of 3+ chars.
fn fts_query(q: &str) -> String {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let re = WORD.get_or_init(|| Regex::new(r"[\p{L}\p{N}_]{3,}").expect("valid regex"));
    let lower = q.to_lowercase();
    let mut words: Vec<&str> = Vec::new();
    for m in re.find_iter(&lower) {
        let word = m.as_str();
        if !words.contains(&word) {
            words.push(word);
        }
        if words.len() == 24 {
            break;
        }
    }
    words
        .iter()
        .map(|w| format!("\"{w}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Hybrid search: BM25 top 20 and (when `embed` is given) cosine top 20,
/// merged with Reciprocal Rank Fusion, best first. `k` defaults to 6.
///
/// Without an embedder this is pure keyword search — the fallback the TS
/// code takes whenever `embeddingModel` is unset.
pub fn search_memory(
    query: &str,
    workspace: &str,
    embed: Option<&Embed>,
    k: Option<usize>,
) -> Result<Vec<Memory>, MemoryError> {
    let k = k.unwrap_or(6);
    // Before the store is locked: this can be a slow request.
    let qv = embed
        .filter(|_| !query.trim().is_empty())
        .map(|f| f(query))
        .filter(|v| !v.is_empty());
    with_db(|conn| {
        let mut rrf: BTreeMap<i64, f64> = BTreeMap::new();

        let fq = fts_query(query);
        if !fq.is_empty() {
            let mut stmt = conn.prepare(&format!(
                "SELECT m.id FROM memories_fts f JOIN memories m ON m.id = f.rowid \
                 WHERE memories_fts MATCH ? AND {LIVE} ORDER BY bm25(memories_fts) LIMIT 20"
            ))?;
            let ids = stmt
                .query_map(params![fq, workspace], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rrf_add(&mut rrf, ids);
        }

        if let Some(qv) = qv {
            // ponytail: brute-force cosine over every stored vector; fine to
            // ~50k memories, use sqlite-vec beyond that.
            let mut stmt = conn.prepare(&format!(
                "SELECT m.id, m.embedding FROM memories m WHERE m.embedding IS NOT NULL AND {LIVE}"
            ))?;
            let rows = stmt
                .query_map([workspace], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut scored: Vec<(i64, f64)> = rows
                .into_iter()
                .map(|(id, bytes)| (id, cosine(&qv, &vec_from_blob(&bytes))))
                .collect();
            scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            rrf_add(&mut rrf, scored.into_iter().take(20).map(|(id, _)| id));
        }

        let mut ranked: Vec<(i64, f64)> = rrf.into_iter().collect();
        ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        ranked.truncate(k);
        if ranked.is_empty() {
            return Ok(Vec::new());
        }

        let placeholders = vec!["?"; ranked.len()].join(",");
        let mut stmt = conn.prepare(&format!(
            "SELECT id, text, kind, workspace, created_at FROM memories WHERE id IN ({placeholders})"
        ))?;
        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(ranked.iter().map(|(id, _)| *id)),
                row_to_memory,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let by_id: HashMap<i64, Memory> = rows.into_iter().map(|m| (m.id, m)).collect();
        // TS keeps the RRF order, not the row order.
        Ok(ranked
            .into_iter()
            .filter_map(|(id, _)| by_id.get(&id).cloned())
            .collect())
    })
}

fn rrf_add(rrf: &mut BTreeMap<i64, f64>, ids: impl IntoIterator<Item = i64>) {
    for (rank, id) in ids.into_iter().enumerate() {
        *rrf.entry(id).or_insert(0.0) += 1.0 / (60.0 + rank as f64);
    }
}

/// System-prompt block of memories relevant to this prompt, capped at `max`
/// chars (default 2000). Empty when nothing was ever saved: searching must
/// not create the file.
pub fn recall(
    prompt: &str,
    workspace: &str,
    embed: Option<&Embed>,
    max: Option<usize>,
) -> Result<String, MemoryError> {
    if prompt.trim().is_empty() || !store_exists() {
        return Ok(String::new());
    }
    let max = max.unwrap_or(2000);
    let mut out = String::new();
    for m in search_memory(prompt, workspace, embed, None)? {
        let line = format!("- [{}] {}\n", m.kind, m.text);
        if out.len() + line.len() > max {
            break;
        }
        out.push_str(&line);
    }
    Ok(out.trim().to_string())
}

/// Mem0-style write path: for each new fact, ADD, UPDATE <id> (supersede) or
/// NOOP against its nearest memories (`reconcile` in lib/memory.ts).
///
/// `decide` returns the verdict for facts that have neighbours — the TS
/// default asks a chat model for a 20-token reply, which lands in the
/// integration phase (this module owns no model).
pub fn reconcile(
    facts: &[Fact],
    workspace: &str,
    chat_id: Option<&str>,
    embed: Option<&Embed>,
    decide: &dyn Fn(&str, &[Memory]) -> String,
) -> Result<(), MemoryError> {
    static UPDATE: OnceLock<Regex> = OnceLock::new();
    let update = UPDATE.get_or_init(|| Regex::new(r"^UPDATE\s+(\d+)").expect("valid regex"));

    for fact in facts.iter().take(10) {
        let near = search_memory(&fact.text, workspace, embed, Some(3))?;
        let same = near
            .iter()
            .any(|m| m.text.to_lowercase() == fact.text.trim().to_lowercase());
        let verdict = if same {
            "NOOP".to_string()
        } else if !near.is_empty() {
            decide(&fact.text, &near).trim().to_uppercase()
        } else {
            "ADD".to_string()
        };
        let target = update
            .captures(&verdict)
            .and_then(|c| c[1].parse::<i64>().ok())
            .filter(|id| near.iter().any(|m| m.id == *id));
        if let Some(id) = target {
            update_memory(id, &fact.text, &fact.kind, workspace, chat_id, embed, None)?;
        } else if !verdict.starts_with("NOOP") {
            add_memory(&fact.text, &fact.kind, workspace, chat_id, embed, None)?;
        }
    }
    Ok(())
}

/// `parseFacts` in lib/context.ts: the `- [kind] text` lines of a compaction
/// summary's `FACTS:` block, with unknown labels falling back to `fact`.
pub fn parse_facts(text: &str) -> Vec<Fact> {
    static LINE: OnceLock<Regex> = OnceLock::new();
    let re =
        LINE.get_or_init(|| Regex::new(r"(?m)^\s*[-*]\s*\[(\w+)\]\s*(.+)$").expect("valid regex"));
    re.captures_iter(text)
        .map(|caps| {
            let kind = caps[1].to_lowercase();
            Fact {
                kind: if KINDS.contains(&kind.as_str()) {
                    kind
                } else {
                    "fact".to_string()
                },
                text: caps[2].trim().to_string(),
            }
        })
        .collect()
}

/// Port of the compaction-extraction call site (`parseFacts` + `reconcile`
/// from lib/context.ts): turn the `FACTS:` block of a compaction summary into
/// long-term memories, deduping against what is already stored.
///
/// Integration phase wires this after `summarize()`; `decide` is the
/// ADD/UPDATE <id>/NOOP vote, see [`reconcile`]. Returns how many facts were
/// parsed.
pub fn extract_from_summary(
    facts_text: &str,
    workspace: &str,
    chat_id: Option<&str>,
    embed: Option<&Embed>,
    decide: &dyn Fn(&str, &[Memory]) -> String,
) -> Result<usize, MemoryError> {
    let facts = parse_facts(facts_text);
    let count = facts.len();
    reconcile(&facts, workspace, chat_id, embed, decide)?;
    Ok(count)
}

/// The ADD/UPDATE <id>/NOOP vote: a chat model answers with one token-ish
/// verdict (the default `decide` in lib/memory.ts's `reconcile`).
pub type Decide = Box<dyn Fn(&str, &[Memory]) -> String + Send + Sync>;

/// The compaction memory sink: `context::MemorySink` backed by this module's
/// [`reconcile`]. Every error is swallowed — extraction never breaks a
/// compaction (the TS `.catch(() => {})` around `reconcile`).
pub struct StoreSink {
    embed: Option<Box<Embed>>,
    decide: Decide,
}

impl StoreSink {
    /// Production sink: config embedder + the model vote
    /// ([`model_decide`]); a missing provider just votes `ADD`.
    pub fn new(cfg: &Config) -> Self {
        StoreSink {
            embed: embedder(cfg),
            decide: model_decide(cfg),
        }
    }

    /// Injectable sink for tests (stub embedder, scripted vote).
    pub fn with(embed: Option<Box<Embed>>, decide: Decide) -> Self {
        StoreSink { embed, decide }
    }
}

impl crate::context::MemorySink for StoreSink {
    fn reconcile(
        &mut self,
        facts: &[crate::context::Fact],
        workspace: &str,
        chat_id: Option<&str>,
    ) {
        let facts: Vec<Fact> = facts
            .iter()
            .map(|f| Fact {
                text: f.text.clone(),
                kind: f.kind.clone(),
            })
            .collect();
        let _ = reconcile(
            &facts,
            workspace,
            chat_id,
            self.embed.as_deref(),
            &*self.decide,
        );
    }
}

/// The default vote: one small completion through the configured chat model
/// (verbatim prompt from lib/memory.ts). Any failure — no keys, no provider,
/// network — votes `ADD`, exactly like the TS `.catch(() => 'ADD')`.
pub fn model_decide(cfg: &Config) -> Decide {
    let client = config::resolve_model(cfg, &cfg.model)
        .ok()
        .map(|(provider, model_id, keys)| {
            crate::provider::ChatClient::new(
                provider.base_url,
                keys,
                provider.local.unwrap_or(false),
                model_id,
            )
        });
    Box::new(move |fact: &str, near: &[Memory]| {
        let Some(client) = client.clone() else {
            return "ADD".to_string();
        };
        let prompt = vote_prompt(fact, near);
        // The caller is inside the agent's async runtime: run the completion
        // on a short-lived thread with its own runtime (the `embedder` pattern).
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .map(|rt| {
                    rt.block_on(async {
                        client
                            .chat(
                                "",
                                &[crate::provider::Msg::User { content: prompt }],
                                &[],
                                crate::config::Effort::Medium,
                                &mut |_| {},
                            )
                            .await
                    })
                })
        })
        .join()
        .ok()
        .flatten()
        .and_then(Result::ok)
        .map(|c| c.content)
        .unwrap_or_else(|| "ADD".to_string())
    })
}

/// The reconcile vote prompt, verbatim from lib/memory.ts.
fn vote_prompt(fact: &str, near: &[Memory]) -> String {
    format!(
        "Existing memories:\n{}\n\nNew fact: {fact}\n\nReply with exactly one of: ADD (new information), UPDATE <id> (replaces or corrects that memory), NOOP (already known).",
        near.iter()
            .map(|m| format!("[{}] {}", m.id, m.text))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

/// `embedderFor` in lib/memory.ts: the embedding function for
/// `cfg.embedding_model`, or `None` when vector search is off.///
/// The HTTP call runs on a short-lived OS thread with its own runtime:
/// callers sit inside the agent's async runtime, where building (or dropping)
/// a second runtime panics. Endpoint and key resolution reuse
/// `config::resolve_model`; the `/embeddings` request lives here because
/// `provider.rs` is chat-only and owned by another module.
pub fn embedder(cfg: &Config) -> Option<Box<Embed>> {
    let spec = cfg.embedding_model.clone()?;
    let (provider, model, keys) = config::resolve_model(cfg, &spec).ok()?;
    let base = provider.base_url;
    let local = provider.local.unwrap_or(false);
    Some(Box::new(move |text: &str| {
        let job = (base.clone(), model.clone(), keys.clone(), text.to_string());
        std::thread::spawn(move || {
            let (base, model, keys, text) = job;
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| rt.block_on(embed_http(&base, &keys, local, &model, &text)))
                .unwrap_or_default()
        })
        .join()
        .unwrap_or_default()
    }))
}

/// `POST {base}/embeddings` with OpenAI's shape; keys rotate on the same
/// auth/rate-limit statuses as `provider.rs` (`keyFallbackFetch`). Local
/// providers (ollama/lmstudio) never send an Authorization header.
async fn embed_http(
    base: &str,
    keys: &[String],
    local: bool,
    model: &str,
    text: &str,
) -> Option<Vec<f32>> {
    let url = format!("{}/embeddings", base.trim_end_matches('/'));
    let attempts: Vec<Option<&str>> = if keys.is_empty() {
        vec![None]
    } else {
        keys.iter().map(|k| Some(k.as_str())).collect()
    };
    let http = reqwest::Client::new();
    for key in attempts {
        let mut req = http
            .post(&url)
            .json(&serde_json::json!({ "model": model, "input": text }));
        if let (Some(k), false) = (key, local) {
            if !k.is_empty() {
                req = req.header("Authorization", format!("Bearer {k}"));
            }
        }
        let res = req.send().await.ok()?;
        let status = res.status().as_u16();
        if (200..300).contains(&status) {
            let body: Value = res.json().await.ok()?;
            return body
                .pointer("/data/0/embedding")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_f64())
                        .map(|v| v as f32)
                        .collect()
                });
        }
        if !matches!(status, 401 | 402 | 403 | 429) {
            return None;
        }
    }
    None
}

fn blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn vec_from_blob(bytes: &[u8]) -> Vec<f32> {
    // A truncated vector (not a multiple of 4) is ignored rather than fatal:
    // TS `Float32Array` would throw, but a stray byte never reached storage.
    let (chunks, _tail) = bytes.as_chunks::<4>();
    chunks.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// Port of the TS `cosine`: f64 math over the stored f32 values, -1 when the
/// lengths differ (stored with a different embedding model).
fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() {
        return -1.0;
    }
    let (mut d, mut x, mut y) = (0.0f64, 0.0f64, 0.0f64);
    for i in 0..a.len() {
        let (ai, bi) = (a[i] as f64, b[i] as f64);
        d += ai * bi;
        x += ai * ai;
        y += bi * bi;
    }
    let denom = (x * y).sqrt();
    d / if denom == 0.0 { 1.0 } else { denom }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;
    use tempfile::TempDir;

    /// `scripts/check-memory.ts` runs as one script; the store is a
    /// process-global connection, so the port is one test under the env lock.
    /// The embedder is a stub (`fn(&str) -> Vec<f32>`), so it runs offline.
    /// Chats run side by side: one waiting on an embedding server must not
    /// hold the store against the others.
    #[test]
    fn slow_embedding_does_not_hold_the_store() {
        let _guard = env_lock();
        let dir = TempDir::new().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        close();
        add_memory("runs on port 3000", "fact", "W", None, None, None).expect("add");

        let (inside, entered) = std::sync::mpsc::channel();
        let search = std::thread::spawn(move || {
            let slow = move |_: &str| {
                inside.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_secs(1));
                vec![1.0]
            };
            search_memory("port", "W", Some(&slow), None).expect("search")
        });
        entered.recv().unwrap();
        let started = std::time::Instant::now();
        list_memories("W", 10).expect("list");
        let waited = started.elapsed();
        assert_eq!(search.join().unwrap().len(), 1);
        assert!(waited.as_millis() < 500, "waited {waited:?}");
        close();
    }

    #[test]
    fn memory_parity_port_of_check_memory() {
        let _guard = env_lock();
        let dir = TempDir::new().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        close();
        let ws = "W";

        let port = add_memory(
            "The dev server runs on port 3000",
            "fact",
            ws,
            None,
            None,
            None,
        )
        .expect("add");
        add_memory(
            "User prefers pnpm over npm",
            "preference",
            ws,
            None,
            None,
            None,
        )
        .expect("add");
        add_memory(
            "Deploy target is Vercel",
            "decision",
            "other",
            None,
            None,
            None,
        )
        .expect("add");

        // No embedder: keyword search is the fallback, and it finds the row.
        let r = search_memory("which port does it use?", ws, None, None).expect("search");
        assert_eq!(r.first().map(|m| m.id), Some(port), "{r:?}");
        assert!(
            search_memory("Vercel deploy", ws, None, None)
                .expect("search")
                .is_empty(),
            "other workspace leaked"
        );
        assert!(
            search_memory("a\" OR x:(", ws, None, None)
                .expect("search")
                .is_empty(),
            "FTS syntax in the query must not throw"
        );

        let port2 = update_memory(
            port,
            "The dev server runs on port 4000",
            "fact",
            ws,
            None,
            None,
            None,
        )
        .expect("update");
        let r = search_memory("port", ws, None, None).expect("search");
        assert_eq!(
            r.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![port2],
            "superseded memory still returned"
        );

        // RRF: a row that ranks in both the keyword and the vector list beats
        // rows found by only one.
        let embed: &Embed = &|t: &str| {
            let lower = t.to_lowercase();
            vec![
                if lower.contains("pnpm") { 1.0 } else { 0.0 },
                if lower.contains("server") { 1.0 } else { 0.0 },
                if lower.contains("zebra") || lower.contains("stripe") {
                    1.0
                } else {
                    0.0
                },
                0.01,
            ]
        };
        let both =
            add_memory("zebra server cluster", "fact", ws, None, Some(embed), None).expect("add");
        add_memory("server room checklist", "fact", ws, None, Some(embed), None).expect("add");
        add_memory("stripes pattern notes", "fact", ws, None, Some(embed), None).expect("add");
        let r = search_memory("server zebra", ws, Some(embed), None).expect("search");
        assert_eq!(r[0].id, both, "{r:?}");

        // reconcile: NOOP adds nothing, UPDATE supersedes, no neighbours = ADD,
        // an exact duplicate stays a NOOP, and an unknown fact never asks.
        let before = list_memories(ws, 50).expect("list").len();
        reconcile(
            &[Fact {
                text: "Dev server port is 4000".into(),
                kind: "fact".into(),
            }],
            ws,
            None,
            None,
            &|_, _| "NOOP".to_string(),
        )
        .expect("reconcile");
        assert_eq!(
            list_memories(ws, 50).expect("list").len(),
            before,
            "NOOP adds nothing"
        );

        let update_to = port2;
        reconcile(
            &[Fact {
                text: "Dev server port is 5000".into(),
                kind: "fact".into(),
            }],
            ws,
            None,
            None,
            &|_, _| format!("UPDATE {update_to}"),
        )
        .expect("reconcile");
        let r = search_memory("port", ws, None, None).expect("search");
        assert!(
            r.iter().any(|m| m.text.contains("5000")) && !r.iter().any(|m| m.id == port2),
            "{r:?}"
        );

        reconcile(
            &[Fact {
                text: "dev server port is 5000 ".into(),
                kind: "fact".into(),
            }],
            ws,
            None,
            None,
            &|_, _| "ADD".to_string(),
        )
        .expect("reconcile");
        assert_eq!(
            search_memory("5000", ws, None, None).expect("search").len(),
            1,
            "exact duplicate was added"
        );
        reconcile(
            &[Fact {
                text: "Quokka mascot chosen".into(),
                kind: "decision".into(),
            }],
            ws,
            None,
            None,
            &|_, _| panic!("must not be asked"),
        )
        .expect("reconcile");
        assert_eq!(
            search_memory("quokka", ws, None, None).expect("search")[0].kind,
            "decision"
        );

        // Kinds survive the round trip, and listing stays inside the workspace.
        let all = list_memories(ws, 50).expect("list");
        assert!(
            all.iter()
                .any(|m| m.kind == "preference" && m.text.contains("pnpm")),
            "{all:?}"
        );
        assert!(all.iter().any(|m| m.kind == "decision"), "{all:?}");
        let other = list_memories("other", 50).expect("list");
        assert_eq!(other.len(), 1, "{other:?}");

        for i in 0..40 {
            add_memory(
                &format!("capybara note {i} {}", "x".repeat(150)),
                "fact",
                ws,
                None,
                None,
                None,
            )
            .expect("add");
        }
        let text = recall("capybara", ws, None, Some(2000)).expect("recall");
        assert!(!text.is_empty() && text.len() <= 2000, "{}", text.len());

        assert!(forget_memory(both).expect("forget"));
        assert!(!forget_memory(both).expect("forget twice"));

        // Nothing saved yet: recall must not create the file.
        close();
        let empty = TempDir::new().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", empty.path());
        assert_eq!(recall("anything", ws, None, None).expect("recall"), "");
        assert!(
            !db_path().exists(),
            "an empty recall must not create memory.db"
        );
        close();
    }

    #[test]
    fn parse_facts_ports_context_parsefacts() {
        let facts = parse_facts(
            "- [preference] likes tabs\n* [nope] falls back to fact\n  - [DECISION] upper is lowercased\n",
        );
        assert_eq!(
            facts,
            vec![
                Fact {
                    text: "likes tabs".into(),
                    kind: "preference".into()
                },
                Fact {
                    text: "falls back to fact".into(),
                    kind: "fact".into()
                },
                Fact {
                    text: "upper is lowercased".into(),
                    kind: "decision".into()
                },
            ]
        );
        assert!(parse_facts("no facts here").is_empty());
    }

    #[test]
    fn extract_from_summary_stores_parsed_facts() {
        let _guard = env_lock();
        let dir = TempDir::new().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        close();

        let seen = extract_from_summary(
            "- [todo] ship the rust port\nnot a fact line\n",
            "W",
            Some("chat-1"),
            None,
            &|_, _| panic!("no neighbours, no vote"),
        )
        .expect("extract");
        assert_eq!(seen, 1);
        let rows = list_memories("W", 50).expect("list");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].kind, "todo");
        assert_eq!(rows[0].text, "ship the rust port");
        close();
    }

    /// `embedderFor`: no `embeddingModel` configured = no vector search.
    #[test]
    fn embedder_is_off_without_an_embedding_model() {
        assert!(embedder(&Config::default()).is_none());
    }

    /// The compaction sink (P3b): `StoreSink` turns `context::Fact`s into
    /// stored memories, running the model vote only for facts that have
    /// neighbours — and swallowing every error (fail-silent).
    #[test]
    fn store_sink_persists_compaction_facts() {
        use crate::context::MemorySink;
        use std::sync::Arc;

        let _guard = env_lock();
        let dir = TempDir::new().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        close();
        let ws = "W";
        add_memory(
            "The dev server rust port is live",
            "fact",
            ws,
            None,
            None,
            None,
        )
        .expect("seed");

        let votes = Arc::new(Mutex::new(0usize));
        let v2 = Arc::clone(&votes);
        let mut sink = StoreSink::with(
            None,
            Box::new(move |_fact: &str, near: &[Memory]| {
                *v2.lock().unwrap() += 1;
                assert!(
                    near.iter().any(|m| m.text.contains("rust port")),
                    "neighbours: {near:?}"
                );
                "ADD".to_string()
            }),
        );
        sink.reconcile(
            &[crate::context::Fact {
                kind: "decision".into(),
                text: "Ship the rust port".into(),
            }],
            ws,
            Some("chat-1"),
        );
        assert_eq!(
            *votes.lock().unwrap(),
            1,
            "the vote ran for a fact with neighbours"
        );
        let rows = list_memories(ws, 10).expect("list");
        assert!(
            rows.iter()
                .any(|m| m.kind == "decision" && m.text == "Ship the rust port"),
            "{rows:?}"
        );
        close();
    }

    /// The default vote: verbatim prompt, and `ADD` when there is no provider
    /// to ask (the TS `.catch(() => 'ADD')` path).
    #[test]
    fn model_decide_votes_add_without_a_provider() {
        let c = Config {
            model: "nope/nope".into(),
            ..Config::default()
        };
        let decide = model_decide(&c);
        assert_eq!(decide("anything", &[]), "ADD");

        let near = vec![Memory {
            id: 7,
            text: "known".into(),
            kind: "fact".into(),
            workspace: "W".into(),
            created_at: 0,
        }];
        let prompt = vote_prompt("a new fact", &near);
        assert!(
            prompt.starts_with("Existing memories:\n[7] known\n\nNew fact: a new fact\n\nReply with exactly one of: ADD"),
            "{prompt}"
        );
        assert!(prompt.contains("NOOP (already known)"), "{prompt}");
    }
}
