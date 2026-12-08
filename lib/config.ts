import { promises as fs } from 'fs';
import path from 'path';
import { timingSafeEqual } from 'crypto';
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
  mode: 'ask' | 'auto' | 'plan';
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
  contextWindows?: Record<string, number>; // per model; halved automatically when a model rejects a prompt as too long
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
  mode: z.enum(['ask', 'auto', 'plan']), effort: z.enum(['low', 'medium', 'high', 'xhigh', 'max']), mcpServers: z.record(z.string(), McpSchema),
  hooks: z.record(z.string(), z.array(z.unknown())), trustedWorkspaces: z.array(z.string()), allowBash: z.array(z.string()),
  denyRules: z.array(z.string()), askRules: z.array(z.string()),
  search: z.enum(['auto', 'brave', 'tavily', 'duckduckgo']),
  contextWindow: z.number().int().min(1000), contextWindows: z.record(z.string(), z.number().int().min(1000)), embeddingModel: z.string(), memory: z.boolean(),
}).partial().strict();
/** Fields that let the agent run commands or send keys elsewhere: only the desktop confirm dialog may change them. */
export const PROTECTED = ['hooks', 'allowBash', 'denyRules', 'askRules', 'trustedWorkspaces', 'mcpServers', 'custom'] as const;

// Electron main sets OC_ADMIN per launch and sends it only after the user approves a native confirm dialog.
// bin/openclaude.js moves it out of process.env (see globalThis.__ocAdmin) so the agent's bash tool can't read it; env stays a fallback for tests.
export function isAdmin(req: Request) {
  const want = Buffer.from((globalThis as { __ocAdmin?: string }).__ocAdmin ?? process.env.OC_ADMIN ?? '');
  const got = Buffer.from(req.headers.get('x-oc-admin') ?? '');
  return want.length > 0 && got.length === want.length && timingSafeEqual(got, want);
}

export const DATA = process.env.OPENCLAUDE_DATA || path.join(process.cwd(), 'data');
const FILE = path.join(DATA, 'config.json');
const DEFAULTS: Config = { keys: {}, custom: [], model: 'open_router/openrouter/free', workspace: '', mode: 'ask', effort: 'medium', mcpServers: {}, hooks: {}, trustedWorkspaces: [], allowBash: [], search: 'auto', plugins: {},
  marketplaces: { 'anthropic-agent-skills': { source: 'anthropics/skills' }, 'claude-plugins-official': { source: 'anthropics/claude-plugins-official' } } };

// API keys are stored as "enc:<base64>" when the Electron main process provides safeStorage (src-tauri/src/main.rs).
// ponytail: outside Electron (next dev, tests) keys stay plaintext; an enc: key there is kept as-is, unusable but not lost.
type KeyCrypto = { enc(s: string): string; dec(b64: string): string };
const keyCrypto = () => (globalThis as { __ocCrypto?: KeyCrypto }).__ocCrypto;
const ENC = 'enc:';
const mapKeys = (keys: Config['keys'], f: (k: string) => string) => Object.fromEntries(Object.entries(keys ?? {}).map(([p, ks]) => [p, ks.map(f)]));
const decrypt = (k: string) => {
  const kc = keyCrypto();
  if (!k.startsWith(ENC) || !kc) return k;
  try { return kc.dec(k.slice(ENC.length)); } catch { return k; }
};

export async function loadConfig(): Promise<Config> {
  let raw: Partial<Config>;
  try { raw = JSON.parse(await fs.readFile(FILE, 'utf8')); } catch { return { ...DEFAULTS }; }
  const c: Config = { ...DEFAULTS, ...raw, keys: mapKeys(raw.keys ?? {}, decrypt) };
  if (keyCrypto() && Object.values(raw.keys ?? {}).flat().some(k => !k.startsWith(ENC))) await saveConfig(c); // migrate plaintext keys
  return c;
}

export async function saveConfig(c: Config) {
  const kc = keyCrypto();
  const keys = kc ? mapKeys(c.keys, k => (k.startsWith(ENC) ? k : ENC + kc.enc(k))) : c.keys;
  await fs.mkdir(DATA, { recursive: true });
  await fs.writeFile(FILE, JSON.stringify({ ...c, keys }, null, 2), { mode: 0o600 });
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
export const FALLBACK_WINDOW = 8000;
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

export const mask = (k: string) => (k.length > 8 ? `${k.slice(0, 4)}…${k.slice(-4)}` : '••••');
