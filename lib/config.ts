import { promises as fs, cpSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'fs';
import os from 'os';
import path from 'path';
import { createCipheriv, createDecipheriv, randomBytes, scryptSync, timingSafeEqual } from 'crypto';
import { z } from 'zod';
import type { McpServer } from './mcp';
import type { Installed } from './plugins';

export type Provider = { id: string; name: string; baseURL: string; keyName: string; keysUrl?: string; example: string; local?: boolean };

// Same idea as free-claude-code's provider catalog: one *_API_KEY setting per provider, model = "<provider-id>/<model-id>".
export const PROVIDERS: Provider[] = [
  { id: 'open_router', name: 'OpenRouter', baseURL: 'https://openrouter.ai/api/v1', keyName: 'OPENROUTER_API_KEY', keysUrl: 'https://openrouter.ai/keys', example: 'open_router/openrouter/free' },
  { id: 'groq', name: 'Groq', baseURL: 'https://api.groq.com/openai/v1', keyName: 'GROQ_API_KEY', keysUrl: 'https://console.groq.com/keys', example: 'groq/llama-3.3-70b-versatile' },
  { id: 'gemini', name: 'Google AI Studio (Gemini)', baseURL: 'https://generativelanguage.googleapis.com/v1beta/openai', keyName: 'GEMINI_API_KEY', keysUrl: 'https://aistudio.google.com/apikey', example: 'gemini/gemini-2.5-flash' },
  { id: 'nvidia_nim', name: 'NVIDIA NIM', baseURL: 'https://integrate.api.nvidia.com/v1', keyName: 'NVIDIA_NIM_API_KEY', keysUrl: 'https://build.nvidia.com/settings/api-keys', example: 'nvidia_nim/meta/llama-3.3-70b-instruct' },
  { id: 'cerebras', name: 'Cerebras', baseURL: 'https://api.cerebras.ai/v1', keyName: 'CEREBRAS_API_KEY', keysUrl: 'https://cloud.cerebras.ai', example: 'cerebras/llama-3.3-70b' },
  { id: 'mistral', name: 'Mistral', baseURL: 'https://api.mistral.ai/v1', keyName: 'MISTRAL_API_KEY', keysUrl: 'https://console.mistral.ai/api-keys', example: 'mistral/mistral-small-latest' },
  { id: 'deepseek', name: 'DeepSeek', baseURL: 'https://api.deepseek.com/v1', keyName: 'DEEPSEEK_API_KEY', keysUrl: 'https://platform.deepseek.com/api_keys', example: 'deepseek/deepseek-chat' },
  { id: 'together', name: 'Together AI', baseURL: 'https://api.together.xyz/v1', keyName: 'TOGETHER_API_KEY', keysUrl: 'https://api.together.ai/settings/api-keys', example: 'together/meta-llama/Llama-3.3-70B-Instruct-Turbo-Free' },
  { id: 'openai_api', name: 'OpenAI API', baseURL: 'https://api.openai.com/v1', keyName: 'OPENAI_API_KEY', keysUrl: 'https://platform.openai.com/api-keys', example: 'openai_api/gpt-4o-mini' },
  { id: 'ollama', name: 'Ollama (local)', baseURL: 'http://localhost:11434/v1', keyName: 'OLLAMA_API_KEY', example: 'ollama/qwen2.5', local: true },
  { id: 'lmstudio', name: 'LM Studio (local)', baseURL: 'http://localhost:1234/v1', keyName: 'LMSTUDIO_API_KEY', example: 'lmstudio/local-model', local: true },
];

// web_search providers; keys live in Config.keys under the same id. DuckDuckGo needs no key and is the fallback.
export const SEARCH_PROVIDERS: Provider[] = [
  { id: 'brave', name: 'Brave Search (web_search)', baseURL: 'https://api.search.brave.com/res/v1', keyName: 'BRAVE_API_KEY', keysUrl: 'https://api-dashboard.search.brave.com/app/keys', example: 'web_search' },
  { id: 'tavily', name: 'Tavily (web_search)', baseURL: 'https://api.tavily.com', keyName: 'TAVILY_API_KEY', keysUrl: 'https://app.tavily.com/home', example: 'web_search' },
];
export type SearchProvider = 'auto' | 'brave' | 'tavily' | 'duckduckgo';

export type Config = {
  keys: Record<string, string[]>;      // provider id -> numbered keys; key 1 is used first
  custom: Provider[];                  // Custom providers (base URL + keys)
  model: string;                       // "<provider-id>/<model-id>"
  workspace: string;
  mode: 'ask' | 'auto' | 'plan' | 'bypass';
  effort: 'low' | 'medium' | 'high' | 'xhigh' | 'max';
  mcpServers: Record<string, McpServer>;
  hooks: Record<string, unknown[]>;    // Claude Code settings.json hook format also accepted
  trustedWorkspaces: string[];         // project .claude/settings.json hooks only run here
  allowBash: string[];                 // command prefixes that skip approval
  denyRules?: string[];                // "Tool(pattern)" rules: matching calls are denied (#75)
  askRules?: string[];                 // "Tool(pattern)" rules: matching calls always ask (#75)
  search: SearchProvider;              // auto = first keyed provider, then DuckDuckGo
  plugins: Record<string, Installed>;  // "name@marketplace" -> install dir; enabled = trusted to run its hooks/MCP
  marketplaces: Record<string, { source: string }>; // owner/repo, https git URL or local folder
  contextWindow?: number;              // tokens; default for models not in contextWindows
  contextWindows?: Record<string, number>; // per model, set by the user in Settings
  embeddingModel?: string;             // "<provider-id>/<model-id>"; enables vector memory search
  memory?: boolean;                    // long-term memory recall/extraction (default on)
};

// What GET /api/config sends the client: the config plus the provider catalogs.
export type Cfg = Config & { catalog: Provider[]; searchCatalog: Provider[] };

const str = z.record(z.string(), z.string());
const ProviderSchema = z.object({
  id: z.string().regex(/^[a-z0-9_]+$/), name: z.string(), baseURL: z.string().regex(/^https?:\/\//), keyName: z.string(),
  keysUrl: z.string().optional(), example: z.string(), local: z.boolean().optional(),
}).strict();
// `trusted`: honor the server's readOnlyHint annotations for approval skipping (#70) — only for servers the user operates.
const McpSchema = z.union([
  z.object({ command: z.string().min(1), args: z.array(z.string()).optional(), env: str.optional(), disabled: z.boolean().optional(), trusted: z.boolean().optional() }).strict(),
  z.object({ url: z.string().regex(/^https?:\/\//), headers: str.optional(), disabled: z.boolean().optional(), trusted: z.boolean().optional() }).strict(),
]);
/** What PUT /api/config accepts: any subset of Config, nothing else. */
export const ConfigPatch = z.object({
  keys: z.record(z.string(), z.array(z.string())), custom: z.array(ProviderSchema), model: z.string(), workspace: z.string(),
  mode: z.enum(['ask', 'auto', 'plan', 'bypass']), effort: z.enum(['low', 'medium', 'high', 'xhigh', 'max']), mcpServers: z.record(z.string(), McpSchema),
  hooks: z.record(z.string(), z.array(z.unknown())), trustedWorkspaces: z.array(z.string()), allowBash: z.array(z.string()),
  denyRules: z.array(z.string()), askRules: z.array(z.string()),
  search: z.enum(['auto', 'brave', 'tavily', 'duckduckgo']),
  contextWindow: z.number().int().min(1000), contextWindows: z.record(z.string(), z.number().int().min(1000)), embeddingModel: z.string(), memory: z.boolean(),
}).partial().strict();
/** Fields that let the agent run commands or send keys elsewhere: only the desktop confirm dialog may change them. */
export const PROTECTED = ['hooks', 'allowBash', 'denyRules', 'askRules', 'trustedWorkspaces', 'mcpServers', 'custom'] as const;

// The x-oc-admin header is sent only after the user approves the confirm dialog (the web UI through its desktop shim; tests directly).
// bin/openclaude.js moves it out of process.env (see globalThis.__ocAdmin) so the agent's bash tool can't read it; env stays a fallback for tests.
export function isAdmin(req: Request) {
  const want = Buffer.from((globalThis as { __ocAdmin?: string }).__ocAdmin ?? process.env.OC_ADMIN ?? '');
  const got = Buffer.from(req.headers.get('x-oc-admin') ?? '');
  return want.length > 0 && got.length === want.length && timingSafeEqual(got, want);
}

/** Bypass mode is switched on by a person at the keyboard: the desktop confirm, or starting the server with --allow-bypass.
 *  The page's own confirm doesn't count, since a command the agent runs could call the API without it. */
export const mayBypass = (req: Request) => process.env.OC_ALLOW_BYPASS === '1' || isAdmin(req);
/** The desktop app shares this config file: a Bypass turned on there must not reach a server that wasn't started for it. */
const bypassHere = () => process.env.OC_ALLOW_BYPASS === '1' || !!((globalThis as { __ocAdmin?: string }).__ocAdmin ?? process.env.OC_ADMIN);

/** Canonical data dir, identical to Rust oc-core::config::data_dir and bin/openclaude.js. */
export function resolveDataDir(env: Record<string, string | undefined> = process.env, home = os.homedir()): string {
  return env.OPENCLAUDE_DATA || path.join(home, '.openclaude');
}
/** Old Tauri 0.3.0 data dir (%APPDATA%\OpenClaude). */
export function legacyDataDir(env: Record<string, string | undefined> = process.env, home = os.homedir()): string {
  return path.join(env.APPDATA || path.join(home, 'AppData', 'Roaming'), 'OpenClaude');
}
export const LEGACY_DATA_ENTRIES = ['config.json', '.key', 'key.bin', 'chats', 'memory.db', 'memory.db-wal', 'memory.db-shm', 'schedules.json', 'plugins', 'marketplaces', 'skills'];
/** Copy relevant legacy Tauri files into a fresh target dir. Never overwrites existing data. */
export function migrateLegacyData(target: string, legacy: string): boolean {
  if (existsSync(target) || !existsSync(legacy)) return false;
  const entries = LEGACY_DATA_ENTRIES.filter(name => existsSync(path.join(legacy, name)));
  if (!entries.length) return false;
  mkdirSync(target, { recursive: true });
  for (const name of entries) {
    const dest = path.join(target, name);
    if (existsSync(dest)) continue;
    cpSync(path.join(legacy, name), dest, { recursive: true, errorOnExist: true, force: false });
  }
  return true;
}
const samePath = (a: string, b: string) => {
  const na = path.resolve(a), nb = path.resolve(b);
  return process.platform === 'win32' ? na.toLowerCase() === nb.toLowerCase() : na === nb;
};
export const DATA = (() => {
  const dir = resolveDataDir();
  if (samePath(dir, path.join(os.homedir(), '.openclaude'))) {
    try { migrateLegacyData(dir, legacyDataDir()); } catch { /* best-effort migration; keep canonical dir */ }
  }
  return dir;
})();
const FILE = path.join(DATA, 'config.json');
const DEFAULTS: Config = { keys: {}, custom: [], model: 'open_router/openrouter/free', workspace: '', mode: 'ask', effort: 'medium', mcpServers: {}, hooks: {}, trustedWorkspaces: [], allowBash: [], search: 'auto', plugins: {},
  marketplaces: { 'anthropic-agent-skills': { source: 'anthropics/skills' }, 'claude-plugins-official': { source: 'anthropics/claude-plugins-official' } } };

// API keys are stored as "enc:<base64>" when a host provides OC_KEY (AES-256-GCM key, DPAPI-protected on
// disk; bin/openclaude.js exposes it as globalThis.__ocCrypto when the env sets it).
// Without OC_KEY (next dev, npx, macOS/Linux) they are stored as "enc2:<base64>": AES-256-GCM under a machine-bound
// key, scrypt(username@hostname@arch, per-install salt in data/.key) — node:crypto only, no native deps (#72).
// Threat model: enc2 is obfuscation, not protection against an attacker with your user account — they can read the
// salt file and run the same derivation. Real at-rest protection is the desktop app's OC_KEY/DPAPI flow.
// An enc:/enc2: key that fails to decrypt (wrong machine/user) is kept as-is, unusable but never dropped or garbled.
type KeyCrypto = { enc(s: string): string; dec(b64: string): string };
const keyCrypto = () => (globalThis as { __ocCrypto?: KeyCrypto }).__ocCrypto;
const ENC = 'enc:';
const ENC2 = 'enc2:';
const SALT = path.join(DATA, '.key');
const mapKeys = (keys: Config['keys'], f: (k: string) => string) => Object.fromEntries(Object.entries(keys ?? {}).map(([p, ks]) => [p, ks.map(f)]));

// Per-install salt (random, stored next to the config) + stable machine identity -> derived key, cached per salt.
let derived: { salt: string; key: Buffer } | null = null;
function enc2key(): Buffer {
  let salt: string;
  try { salt = readFileSync(SALT, 'utf8'); } catch {
    salt = randomBytes(16).toString('hex');
    mkdirSync(DATA, { recursive: true });
    writeFileSync(SALT, salt, { mode: 0o600 });
  }
  if (derived?.salt !== salt) {
    let user: string;
    try { user = os.userInfo().username; } catch { user = process.env.USER ?? process.env.USERNAME ?? ''; }
    derived = { salt, key: scryptSync(`${user}@${os.hostname()}:${os.arch()}`, salt, 32) };
  }
  return derived.key;
}
// Same iv||tag||ct layout as bin/openclaude.js's OC_KEY crypto.
const enc2 = (s: string) => { const iv = randomBytes(12), c = createCipheriv('aes-256-gcm', enc2key(), iv); const d = Buffer.concat([c.update(s, 'utf8'), c.final()]); return Buffer.concat([iv, c.getAuthTag(), d]).toString('base64'); };
const dec2 = (b64: string) => { const r = Buffer.from(b64, 'base64'), c = createDecipheriv('aes-256-gcm', enc2key(), r.subarray(0, 12)); c.setAuthTag(r.subarray(12, 28)); return Buffer.concat([c.update(r.subarray(28)), c.final()]).toString('utf8'); };
const decrypt = (k: string) => {
  const kc = keyCrypto();
  if (k.startsWith(ENC)) { if (!kc) return k; try { return kc.dec(k.slice(ENC.length)); } catch { return k; } }
  if (k.startsWith(ENC2)) { try { return dec2(k.slice(ENC2.length)); } catch { return k; } }
  return k;
};

const BACKUP = FILE + '.bak';
/** Settings text -> object; throws when damaged (not JSON, or keys that can't be carried over). */
function parseConfig(text: string): Partial<Config> {
  const raw = JSON.parse(text.replace(/^\uFEFF/, '')); // Notepad's BOM
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) throw new Error('not a JSON object');
  const keys = raw.keys ?? {};
  if (typeof keys !== 'object' || Array.isArray(keys) || !Object.values(keys).every(ks => Array.isArray(ks) && ks.every(k => typeof k === 'string'))) throw new Error('keys are not lists of text');
  // The desktop app up to 0.4.2 wrote `baseUrl` here.
  if (Array.isArray(raw.custom)) raw.custom = raw.custom.map(({ baseUrl, ...p }: Partial<Provider> & { baseUrl?: string }) => (baseUrl === undefined ? p : { ...p, baseURL: p.baseURL ?? baseUrl }));
  return raw;
}
/** Write so that a crash or a full disk leaves either the old content or the new, never half of it. */
let writes = 0;
export async function writeAtomic(file: string, text: string) {
  const tmp = `${file}.${process.pid}-${++writes}.tmp`;
  await fs.writeFile(tmp, text, { mode: 0o600 });
  for (let i = 0; ; i++) {
    try { return await fs.rename(tmp, file); } catch (e) {
      // Windows refuses while another program has the file open; that lasts milliseconds.
      if (i < 10 && ['EPERM', 'EACCES', 'EBUSY'].includes((e as NodeJS.ErrnoException).code ?? '')) { await new Promise(r => setTimeout(r, 20)); continue; }
      await fs.rm(tmp, { force: true });
      throw e;
    }
  }
}
// The damaged copy's file name after a restore, until GET /api/config has reported it once.
let restoredFrom: string | null = null;
/** Returns the damaged copy's name once after a restore, then null. */
export function takeRestoreNotice() {
  const name = restoredFrom;
  restoredFrom = null;
  return name;
}

/** The settings on disk. A missing file yields {}; a damaged one is put aside and replaced by the last good save, or is an error without one: saving defaults over it would drop the user's keys. */
async function readConfig(): Promise<Partial<Config>> {
  let text: string;
  try { text = await fs.readFile(FILE, 'utf8'); } catch (e) {
    if ((e as NodeJS.ErrnoException).code === 'ENOENT') return {};
    throw new Error(`The settings file can't be read: ${(e as Error).message}`);
  }
  try { return parseConfig(text); } catch (e) {
    let good: string, raw: Partial<Config>;
    try { good = await fs.readFile(BACKUP, 'utf8'); raw = parseConfig(good); } catch { throw new Error(`The settings file can't be read: ${(e as Error).message} (${FILE})`); }
    // `wx`: never over an earlier copy, even one from the same millisecond.
    for (let at = Date.now(); ; at++) {
      const name = `config.damaged-${at}.json`;
      try { await fs.writeFile(path.join(DATA, name), text, { mode: 0o600, flag: 'wx' }); restoredFrom = name; break; } catch (e) { if ((e as NodeJS.ErrnoException).code !== 'EEXIST') throw e; }
    }
    await writeAtomic(FILE, good);
    return raw;
  }
}

export async function loadConfig(): Promise<Config> {
  const raw = await readConfig();
  const rawKeys = raw.keys ?? {};
  const c: Config = { ...DEFAULTS, ...raw, keys: mapKeys(rawKeys, decrypt) };
  if (c.mode === 'bypass' && !bypassHere()) c.mode = 'auto';
  // migrate: plaintext -> current format (enc: with OC_KEY, enc2: without); enc2 -> enc: once OC_KEY appears.
  const kc = keyCrypto();
  const stale = (k: string) => (!k.startsWith(ENC) && !k.startsWith(ENC2)) || (!!kc && k.startsWith(ENC2) && decrypt(k) !== k);
  if (Object.values(rawKeys).flat().some(stale)) await saveConfig(c); // an enc2: that fails to decrypt is not stale, so a foreign machine's config is left untouched
  return c;
}

export async function saveConfig(c: Config) {
  const kc = keyCrypto();
  const stored = (k: string) => (k.startsWith(ENC) || k.startsWith(ENC2)) ? k : kc ? ENC + kc.enc(k) : ENC2 + enc2(k);
  const keys = mapKeys(c.keys, stored);
  await fs.mkdir(DATA, { recursive: true });
  // The version being replaced becomes the backup, if it is a good one.
  const old = await fs.readFile(FILE, 'utf8').catch(() => null);
  let prev: Partial<Config> | null = null;
  try { prev = old === null ? null : parseConfig(old); } catch { /* damaged: keep the older backup */ }
  const plain = Object.values(prev?.keys ?? {}).flat().some(k => !k.startsWith(ENC) && !k.startsWith(ENC2)); // never back up a key in plain text
  if (prev) await writeAtomic(BACKUP, plain ? JSON.stringify({ ...prev, keys: mapKeys(prev.keys!, stored) }, null, 2) : old!);
  await writeAtomic(FILE, JSON.stringify({ ...c, keys }, null, 2));
}

export const allProviders = (c: Config) => [...PROVIDERS, ...c.custom];

export function resolveModel(c: Config, model: string) {
  const i = model.indexOf('/');
  const p = allProviders(c).find(x => x.id === model.slice(0, i));
  if (!p) throw new Error(`Unknown provider in model "${model}". Use <provider-id>/<model-id>.`);
  return { provider: p, modelId: model.slice(i + 1), keys: (c.keys[p.id] ?? []).filter(Boolean) };
}

// #48: what a model accepts (max input tokens): the provider's reported context_length, then a table for models that
// don't report one (OpenAI, local servers), then a conservative floor so unknown models compact early instead of overflowing.
export const FALLBACK_WINDOW = 32000;
const KNOWN_WINDOWS: Record<string, number> = {
  'gpt-4o': 128_000, 'gpt-4.1': 1_047_576, 'gpt-4-turbo': 128_000, 'gpt-5': 400_000, 'o3': 200_000, 'o4-mini': 200_000,
  claude: 200_000, 'gemini-2.5': 1_048_576, 'llama-3.3': 128_000, deepseek: 65_536, 'qwen2.5': 32_768,
};
/** Match on the last id segment so "open_router/meta/llama-3.3-70b" and dated snapshots like "gpt-4o-2024-11-20" still hit the table; longest key wins. */
const knownWindow = (model: string) => {
  const id = model.split('/').pop()!.toLowerCase();
  const hit = Object.keys(KNOWN_WINDOWS).filter(k => id === k || id.startsWith(`${k}-`)).sort((a, b) => b.length - a.length)[0];
  return hit ? KNOWN_WINDOWS[hit] : undefined;
};
/** What the provider reported (context_length), else the built-in table, else the floor. */
export const resolveWindow = (reported: number | undefined, model: string) => reported ?? knownWindow(model) ?? FALLBACK_WINDOW;
/** Tokens a model accepts: per-model override, then the global default, then what's built in. */
export const windowFor = (c: Config, model = c.model, reported?: number) => c.contextWindows?.[model] ?? c.contextWindow ?? resolveWindow(reported, model);

// Sizes the providers reported, {"<provider>/<model>": tokens}, shared with the desktop app. Chats never list models, so they read them from here.
const WINDOWS = path.join(DATA, 'model-windows.json');
let reportedWindows: Record<string, number> | undefined;
const readWindows = (): Record<string, number> => {
  try { const w = JSON.parse(readFileSync(WINDOWS, 'utf8')); return w && typeof w === 'object' && !Array.isArray(w) ? w : {}; } catch { return {}; }
};
/** Remember what a model list reported, next to the sizes already known. Implausibly small ones are placeholders, not sizes. */
let windowSaves: Promise<void> = Promise.resolve(); // one at a time, so none is lost
export const saveReportedWindows = (found: Record<string, number>) => {
  const saved = windowSaves.then(() => writeWindows(found));
  windowSaves = saved.catch(() => {});
  return saved;
};
async function writeWindows(found: Record<string, number>) {
  const old = readWindows();
  reportedWindows = { ...old, ...Object.fromEntries(Object.entries(found).filter(([, n]) => Number.isInteger(n) && n >= 1000)) };
  if (JSON.stringify(old) === JSON.stringify(reportedWindows)) return;
  await fs.mkdir(DATA, { recursive: true });
  await writeAtomic(WINDOWS, JSON.stringify(reportedWindows, null, 2));
}
/** windowFor with the saved report for this model: what chats are sized by. */
export const effectiveWindow = (c: Config, model = c.model) => {
  const n = (reportedWindows ??= readWindows())[model];
  return windowFor(c, model, Number.isInteger(n) ? n : undefined);
};

export const mask = (k: string) => (k.length > 8 ? `${k.slice(0, 4)}…${k.slice(-4)}` : '••••');
