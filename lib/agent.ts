import { generateText, isStepCount, tool, type ToolSet } from 'ai';
import { createOpenAICompatible } from '@ai-sdk/openai-compatible';
import { z } from 'zod';
import { bashAutoAllowed, setWorkspace, unsafeWorkspace, tools as baseTools, touchesData, touchesProtected, WRITE_TOOLS } from './tools';
import { resolveModel, type Config } from './config';
import { buildSystem, DOC_CUT, PROMPT_SIZES } from './systemPrompt';
import { getMcp } from './mcp';
import { listSkills, loadSkill } from './skills';
import { listAgents, type AgentDef } from './agents';
import { CC_NAMES, loadHooks, runHooks } from './hooks';
import { pluginLayers } from './plugins';
import { addSchedule, deleteSchedule, listSchedules } from './schedule';
import { judge } from './judge';
import { chatWindow, firstNotice, readOutput } from './context';
import { loadChat } from './history';
import { addMemory, embedderFor, KINDS, recall, searchMemory } from './memory';

// Multi-key fallback like free-claude-code: try key 1, then key 2… on auth/rate-limit errors.
function keyFallbackFetch(keys: string[]): typeof fetch {
  return async (url, init) => {
    let res: Response | undefined;
    for (const key of keys.length ? keys : ['']) {
      const headers = new Headers(init?.headers);
      if (key) headers.set('Authorization', `Bearer ${key}`); else headers.delete('Authorization');
      res = await fetch(url, { ...init, headers });
      if (![401, 402, 403, 429].includes(res.status)) return res;
    }
    return res!;
  };
}

/** True when the URL's host literally appears in the user's own prompt. */
export function hostInPrompt(url: string, prompt: string) {
  try { const h = new URL(url).hostname.toLowerCase(); return !!h && prompt.toLowerCase().includes(h); } catch { return false; }
}

/** A skill's `allowed-tools` (Claude Code syntax: Bash, Bash(git add:*), Edit, write_file…) covers this call. */
export function skillAllows(name: string, input: unknown, rules: string[] = []) {
  return rules.some(r => {
    const m = /^([\w-]+)(?:\((.*)\))?$/.exec(r.trim());
    if (!m || (m[1] !== name && m[1] !== CC_NAMES[name] && !(name === 'edit_file' && m[1] === 'MultiEdit'))) return false;
    if (m[2] === undefined || m[2] === '*') return true;
    return name === 'bash' && bashAutoAllowed(String((input as { command?: string })?.command ?? ''), [m[2].replace(/:?\s*\*$/, '').trim()]);
  });
}

/** #75: a permission rule `Tool(pattern)` or bare `Tool`. Same parse style as skillAllows; the pattern is a glob
  (`*` = any characters) over the bash command or the file path, so `Read(secrets/**)`, `Bash(rm *)`, `Bash(git add:*)`.
  Other tools match by name only — a pattern rule never applies to them. */
export function ruleMatches(name: string, input: unknown, rule: string) {
  const m = /^([\w-]+)(?:\((.*)\))?$/.exec(rule.trim());
  if (!m || (m[1] !== name && m[1] !== CC_NAMES[name] && !(name === 'edit_file' && m[1] === 'MultiEdit'))) return false;
  if (m[2] === undefined || m[2] === '*') return true;
  const i = (input ?? {}) as { command?: unknown; path?: unknown };
  const target = name === 'bash' ? String(i.command ?? '')
    : ['read_file', 'write_file', 'edit_file', 'notebook_edit'].includes(name) ? String(i.path ?? '')
    : '';
  if (!target) return false;
  const glob = (s: string) => s.replace(/^\.\//, '').replace(/\\/g, '/');
  const re = glob(m[2].replace(/:\s*\*$/, ' *')).split('*').map(s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('.*');
  return new RegExp(`^${re}$`).test(glob(target));
}

type PolicyCtx = Pick<Config, 'mode' | 'allowBash' | 'denyRules' | 'askRules'> & { isWrite: boolean; userPrompt: string; headless?: boolean; allowedTools?: string[] };

// SessionStart (#76): chats already started this process, like the route's approval bookkeeping.
const SESSION_STARTED = new Set<string>();

/** Approval decision after PreToolUse hooks: undefined = run, 'user-approval' = ask, 'review' = the safety check decides (Auto), or denied. */
export function approvalPolicy(name: string, input: unknown, c: PolicyCtx) {
  // #75: deny rules beat everything — plan mode, protected folders, skill grants, allowBash, auto.
  const denied = (c.denyRules ?? []).find(r => ruleMatches(name, input, r));
  if (denied) return { type: 'denied' as const, reason: `Denied by permission rule: ${denied}` };
  // Bypass: the user confirmed that nothing asks, except their own ask rules and commands that name the folder with the API keys.
  if (c.mode === 'bypass') return touchesData(name, input) || (c.askRules ?? []).some(r => ruleMatches(name, input, r)) ? 'user-approval' as const : undefined;
  // In Auto a separate model call decides instead of the user. Nobody could answer when it is unsure in a headless run, so those keep the plain rules.
  const ask = c.mode === 'auto' && !c.headless ? 'review' as const : 'user-approval' as const;
  // Schedules create unattended persistence: always ask, in every other mode (#28).
  if (name === 'schedule_create' || name === 'schedule_delete') return c.mode === 'plan' ? { type: 'denied' as const, reason: 'Plan mode is read-only' } : 'user-approval' as const;
  // #75: ask rules force the prompt even in auto (or under allowBash/skill grants); plan mode still denies its writes.
  if ((c.askRules ?? []).some(r => ruleMatches(name, input, r)))
    return c.mode === 'plan' && c.isWrite ? { type: 'denied' as const, reason: 'Plan mode is read-only' } : 'user-approval' as const;
  // web_fetch can exfiltrate via the URL (#29): ask in headless runs, and for hosts the user didn't name.
  if (name === 'web_fetch') {
    const url = String((input as { url?: string })?.url ?? '');
    return c.headless || !hostInPrompt(url, c.userPrompt) ? ask : undefined;
  }
  if (!c.isWrite) return undefined;
  if (c.mode === 'plan') return { type: 'denied' as const, reason: 'Plan mode is read-only' };
  if (touchesProtected(name, input)) return 'user-approval' as const;
  if (skillAllows(name, input, c.allowedTools)) return undefined; // turn-scoped; never past plan mode or protected paths
  if (name === 'bash') return bashAutoAllowed(String((input as { command?: string })?.command ?? ''), c.allowBash) ? undefined : ask;
  return c.mode === 'auto' ? undefined : 'user-approval' as const;
}

/** The configured chat model (or embedding model) with multi-key fallback. Throws a user-facing Error when keys are missing. */
export function makeModel(c: Config, spec = c.model) {
  const { provider, modelId, keys } = resolveModel(c, spec);
  if (!keys.length && !provider.local) throw new Error(`Add a key for ${provider.name} (${provider.keyName}) in Providers.`);
  const p = createOpenAICompatible({ name: provider.id, baseURL: provider.baseURL, fetch: keyFallbackFetch(keys) });
  return { model: p(modelId), provider, embedding: () => p.embeddingModel(modelId) };
}

/** #78: the task subagent's system prompt — a chosen agent definition's body, else the default read-only prompt. */
export function taskSystem(agents: AgentDef[], agent: string | undefined, fallback: string) {
  if (!agent) return fallback;
  const def = agents.find(a => a.name === agent);
  if (!def) throw new Error(`Unknown agent: ${agent}`);
  return def.prompt;
}

/** Everything a chat turn (interactive or scheduled) needs. Throws a user-facing Error on bad config. */
export async function prepareAgent(c: Config, userPrompt = '', opts: { headless?: boolean; skill?: string; chatId?: string; said?: string[] } = {}) {
  if (!c.workspace || unsafeWorkspace(c.workspace)) throw new Error('Open a project folder first. Your home folder or a drive root is too broad to work in.');
  setWorkspace(c.workspace);
  const { model } = makeModel(c);
  // ponytail: medium = provider default; some providers reject reasoning_effort on non-reasoning models.
  // OpenAI-compatible APIs top out at 'xhigh' (and many only at 'high'), so max sends xhigh too; per-provider caps if users hit rejections.
  // The key is `openaiCompatible`, not provider.id: the SDK reads it for every provider name, and warns on ids with _ or - (#120).
  const providerOptions: Record<string, { reasoningEffort: string }> = c.effort === 'medium' ? {} : { openaiCompatible: { reasoningEffort: c.effort === 'max' ? 'xhigh' : c.effort } };

  let embedder: ReturnType<typeof embedderFor> | undefined;
  const embed = () => (embedder ??= embedderFor(c).catch(() => undefined));
  const { list_files, read_file, grep, web_fetch, web_search } = baseTools;
  // Subagent can't ask the user, so it may only fetch hosts the user named (blocks injected exfil URLs).
  const subagentFetch = { ...web_fetch, execute: async (i: { url: string }, o: Parameters<NonNullable<typeof web_fetch.execute>>[1]) => {
    if (!hostInPrompt(i.url, userPrompt)) throw new Error('Subagent may only fetch hosts named in the user prompt; fetch it from the main agent instead.');
    return web_fetch.execute!(i, o);
  } } as typeof web_fetch;
  // #78: loaded agent definitions, offered on the task tool so the model can pick one.
  const agents = await listAgents(c);
  const agentList = agents.map(a => `- ${a.name}: ${a.description ?? 'subagent'}`).join('\n');
  const extra = {
    task: tool({
      description: 'Delegate a broad read-only research task to a subagent (list/read/grep/web). Returns only its final answer.'
        + (agentList ? `\nAgents (the optional "agent" input makes its definition the subagent's system prompt):\n${agentList}` : ''),
      inputSchema: z.object({ description: z.string(), prompt: z.string(), agent: z.string().optional().describe('Name of a loaded agent definition whose body becomes the subagent system prompt') }),
      execute: async ({ prompt, agent }, { abortSignal }) => (await generateText({
        model, providerOptions, abortSignal, stopWhen: isStepCount(15),
        system: taskSystem(agents, agent, `You are a read-only research subagent in workspace ${c.workspace}. Investigate, then reply with a concise conclusion citing path:line.`),
        prompt, tools: { list_files, read_file, grep, web_search, ...(opts.headless ? {} : { web_fetch: subagentFetch }) },
      })).text,
    }),
    skill: tool({
      description: 'Load a skill (packaged instructions) by name and follow it. Available skills are listed in the system prompt.',
      inputSchema: z.object({ name: z.string(), args: z.string().optional().describe('Arguments for the skill, if any') }),
      execute: async ({ name, args }) => {
        const { skill, text } = await loadSkill(c, name, args);
        allowedTools.push(...skill.allowedTools);
        return text;
      },
    }),
    memory_save: tool({
      description: 'Save a durable fact, decision, preference or todo to long-term memory so future chats can recall it. Keep it one self-contained sentence.',
      inputSchema: z.object({ text: z.string(), kind: z.enum(KINDS).default('fact') }),
      execute: async ({ text, kind }) => `Saved memory #${await addMemory(text, { kind, workspace: c.workspace, embed: await embed(), embedModel: c.embeddingModel })}`,
    }),
    memory_search: tool({
      description: 'Search long-term memory (facts from earlier chats in this workspace).',
      inputSchema: z.object({ query: z.string() }),
      execute: async ({ query }) => (await searchMemory(query, { workspace: c.workspace, embed: await embed(), k: 10 })).map(m => `#${m.id} [${m.kind}] ${m.text}`).join('\n') || 'No matching memories.',
    }),
    read_output: tool({
      description: 'Read the full version of a text that was trimmed to save context. The id is in the trim note; long texts come in sections, so use offset to read on.',
      inputSchema: z.object({ id: z.string(), offset: z.number().int().min(0).optional() }),
      execute: async ({ id, offset }) => readOutput(id, offset),
    }),
    schedule_create: tool({
      description: 'Schedule a prompt to run automatically on a 5-field cron (local time). Runs only while OpenClaude is open; each run saves a new chat.',
      inputSchema: z.object({ cron: z.string(), prompt: z.string() }),
      execute: async ({ cron, prompt }) => `Scheduled ${(await addSchedule(cron, prompt, c.workspace)).id}`,
    }),
    schedule_list: tool({
      description: 'List scheduled prompts.',
      inputSchema: z.object({}),
      execute: async () => JSON.stringify(await listSchedules(), null, 1),
    }),
    schedule_delete: tool({
      description: 'Delete a scheduled prompt by id.',
      inputSchema: z.object({ id: z.string() }),
      execute: async ({ id }) => { await deleteSchedule(id); return `Deleted ${id}`; },
    }),
  };

  // Turn-scoped grants from skills' allowed-tools: a user-invoked skill (opts.skill) up front, model-loaded ones as they load.
  const skills = await listSkills(c);
  const allowedTools: string[] = [...(skills.find(s => s.name === opts.skill)?.allowedTools ?? [])];
  const mcp = await getMcp({ ...(await pluginLayers(c)).mcpServers, ...c.mcpServers });
  const hooks = await loadHooks(c);
  // SessionStart (#76): once per chat. No chatId (scheduled prompt) = a fresh session; no prompt (manual compact) = not one.
  const firstTurn = opts.chatId ? !SESSION_STARTED.has(opts.chatId) : !!userPrompt;
  if (opts.chatId) SESSION_STARTED.add(opts.chatId);
  const sessionCtx = firstTurn ? (await runHooks(hooks, 'SessionStart', {}, c.workspace)).context : '';
  const all: ToolSet = { ...baseTools, ...extra, ...mcp.tools };

  // PostToolUse: hook stdout is appended to the tool result.
  if (hooks.PostToolUse?.length) for (const [name, t] of Object.entries(all)) {
    const exec = t.execute;
    if (!exec) continue;
    all[name] = { ...t, execute: async (input: unknown, opts: Parameters<typeof exec>[1]) => {
      const out = await exec(input, opts);
      const { context } = await runHooks(hooks, 'PostToolUse', { tool_name: name, tool_input: input, tool_response: out }, c.workspace);
      return context ? `${typeof out === 'string' ? out : JSON.stringify(out)}\n[hook] ${context}` : out;
    } } as typeof t;
  }

  const isWrite = (name: string) => WRITE_TOOLS.includes(name) || (name.startsWith('mcp__') && !mcp.readOnly.has(name));
  const toolApproval = async ({ toolCall }: { toolCall: { toolName: string; input: unknown } }) => {
    const pre = await runHooks(hooks, 'PreToolUse', { tool_name: toolCall.toolName, tool_input: toolCall.input }, c.workspace);
    if (pre.blocked) return { type: 'denied' as const, reason: pre.blocked };
    const decision = approvalPolicy(toolCall.toolName, toolCall.input, { ...c, isWrite: isWrite(toolCall.toolName), userPrompt, headless: opts.headless, allowedTools });
    if (decision !== 'review') return decision;
    const verdict = await judge(model, opts.said ?? [userPrompt], c.workspace, toolCall.toolName, toolCall.input);
    if (!verdict) return 'user-approval' as const;
    return verdict.allow ? undefined : { type: 'denied' as const, reason: `Auto mode's safety check blocked this: ${verdict.reason}. Find a safer way, or tell the user what you need; they can run it in Manual mode.` };
  };

  const promptHook = userPrompt ? await runHooks(hooks, 'UserPromptSubmit', { prompt: userPrompt }, c.workspace) : { blocked: null, context: '' };
  let always = '';
  // ponytail: always-on skills capped at 4 KB total so small free models keep room; make one lazy if it grows.
  let budget = 4000;
  // idea-first waits for the user's yes, which a scheduled run never gets.
  for (const s of skills.filter(x => x.always && x.model && !(opts.headless && x.name === 'idea-first'))) {
    const { text } = await loadSkill(c, s.name).catch(() => ({ text: '' }));
    if (text && text.length <= budget) { always += `\n\n# Default skill: ${s.name}\n${text}`; budget -= text.length; }
  }
  const listed = skills.filter(s => s.model && !s.always);
  const skillList = (n: number) => (listed.length ? `\n\n# Skills\nWhen a task matches one of these, call the skill tool with its name (and args) before acting:\n${listed
    .map(s => `- ${s.name}${n ? `: ${s.description.length > n ? `${s.description.slice(0, n)}…` : s.description}` : ''}`).join('\n')}` : '');
  // Compaction can't shrink any of this, so it gets a quarter of the window: window / 4 tokens is about `window` chars.
  const window = chatWindow(c, opts.chatId ? await loadChat(opts.chatId).catch(() => null) : null);
  let system = '';
  for (const [desc, docs] of PROMPT_SIZES) {
    system = await buildSystem(c, docs) + always + skillList(desc);
    if (system.length <= window) break;
  }
  const notice = userPrompt && system.includes(DOC_CUT)
    ? firstNotice(opts.chatId, `This model's context window is small (${window.toLocaleString('en-US')} tokens), so your CLAUDE.md or memory files were shortened to fit. A model with a larger window gets them in full.`) : undefined;
  const hookCtx = [sessionCtx, promptHook.context].filter(Boolean).join('\n');
  if (hookCtx) system += `\n\n# Hook context\n${hookCtx}`;

  const memories = c.memory === false ? '' : await recall(userPrompt, { workspace: c.workspace, embed: await embed() }).catch(() => '');
  if (memories) system += `\n\n# Relevant memories (from earlier chats; may be outdated)\n${memories}`;

  return { model, providerOptions, tools: all, toolApproval, system, notice, memories, blocked: promptHook.blocked, mcpStatus: mcp.status, hooks };
}
