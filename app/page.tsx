'use client';
/* eslint-disable @typescript-eslint/no-explicit-any -- tool parts are a dynamic union across MCP/custom tools */
import { useChat } from '@ai-sdk/react';
import { type FileUIPart, DefaultChatTransport, lastAssistantMessageIsCompleteWithApprovalResponses, lastAssistantMessageIsCompleteWithToolCalls } from 'ai';
import { useEffect, useMemo, useRef, useState } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import {
  AppWindow, ArrowUp, Bot, Check, ChevronDown, ChevronRight, ChevronUp, Circle, CircleDot, Copy, Download, FileText, Folder, Globe, ListTodo, LoaderCircle,
  Mic, MoreHorizontal, PanelLeft, PanelRightClose, Plus, Search, Settings as Gear, Square, SquarePen, Terminal, Wrench, X,
  Paperclip, FolderOpen, SquareSlash, Plug,
} from 'lucide-react';
import { EFFORTS, type Effort } from './Providers';
import type { Cfg } from '@/lib/config';
import { applyConfirmed, createConfigQueue, enqueueOptimistic, rejectOptimistic, resolveOptimistic } from '@/lib/config-queue';
import { Settings, enablePlugin, type InstalledPlugin, type SettingsTab } from './Settings';
import { Menu, type MenuItem } from './Menu';
import { ContextMeter } from './ContextMeter';
import { ActivityPanel } from './ActivityPanel';
import { deriveTurnActivity, type ToolTiming, type TurnTiming } from '@/lib/activity';
import type { CtxStats } from '@/lib/context';
import type { ModelGroup } from './api/models/route';
import { COMMANDS, parseCommand, type Command } from '@/lib/commands';
import { lastStepAsksUser, normalizeMessages, stripApprovalResponses } from '@/lib/messages';

declare global { interface Window { desktop?: { pickFolder: () => Promise<string | null>; confirmConfig: (p: Partial<Cfg>) => Promise<Cfg | null>; enablePlugin?: (id: string) => Promise<boolean> } } }
// Changing these needs the desktop app's native confirm (see rust/crates/oc-gui/src/settings.rs); keep in sync with lib/config.ts PROTECTED.
const PROTECTED = ['hooks', 'allowBash', 'denyRules', 'askRules', 'trustedWorkspaces', 'mcpServers', 'custom'];

const TOOL_ICON: Record<string, typeof Wrench> = {
  list_files: FileText, read_file: FileText, grep: Search, write_file: FileText, edit_file: FileText,
  bash: Terminal, bash_output: Terminal, kill_job: Terminal, notebook_edit: FileText, diagnostics: Search, skill: Wrench, web_fetch: Globe, web_search: Search, create_artifact: AppWindow, todo_write: ListTodo, task: Bot,
};
const MODES = {
  auto: { label: 'Auto', desc: 'Works without asking; an AI safety check blocks risky commands' },
  ask: { label: 'Manual', desc: 'Always ask before making changes' },
  plan: { label: 'Plan', desc: 'Create a plan before making changes' },
  bypass: { label: 'Bypass permissions', desc: 'Runs everything with no safety check' },
} as const;
const RECENT_KEY = 'oc_recent_models';
const shortModel = (m: string) => m.split('/').slice(1).join('/');
const HISTORY_KEY = 'oc_history';
// Stored entries must survive corrupt/foreign values: non-array JSON parses fine but would crash callers.
const loadHistory = (): string[] => {
  try {
    const v = JSON.parse(localStorage.getItem(HISTORY_KEY) ?? '[]');
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
  } catch { return []; }
};
const NEXT_MODE = { ask: 'auto', auto: 'plan', plan: 'ask', bypass: 'ask' } as const; // Shift+Tab never turns Bypass on
const BYPASS_WARNING = 'Turn on Bypass permissions?\n\nOpenClaude will run every command, edit and web request without asking and without a safety check. A bad instruction hidden in a file or web page could delete files or send your data out.\n\nUse it only on a project you have backed up. Your deny and ask rules still apply.';

type Artifact = { id: string; title: string; html: string };
type ChatMeta = { id: string; title: string; updated: number; workspace?: string; pinned?: boolean };
const lastSeg = (p?: string) => p?.split(/[\\/]/).filter(Boolean).at(-1) ?? '';
const ls = { get: (k: string) => { try { return localStorage.getItem(k); } catch { return null; } }, set: (k: string, v: string) => { try { localStorage.setItem(k, v); } catch {} } };
const newId = () => crypto.randomUUID();

export default function Page() {
  const [cfg, setCfg] = useState<Cfg | null>(null);
  const [view, setView] = useState<'chat' | 'settings' | 'artifacts'>('chat');
  const [settingsTab, setSettingsTab] = useState<SettingsTab>('model');
  const openSettings = (t: SettingsTab) => { setSettingsTab(t); setView('settings'); };
  const [collapsed, setCollapsed] = useState(false);
  const [closedGroups, setClosedGroups] = useState<string[]>([]);
  useEffect(() => { setCollapsed(ls.get('side.collapsed') === '1'); try { setClosedGroups(JSON.parse(ls.get('side.closed') ?? '[]')); } catch {} }, []);
  const toggleSide = () => setCollapsed(c => { ls.set('side.collapsed', c ? '0' : '1'); return !c; });
  const toggleGroup = (g: string) => setClosedGroups(l => { const n = l.includes(g) ? l.filter(x => x !== g) : [...l, g]; ls.set('side.closed', JSON.stringify(n)); return n; });
  const [q, setQ] = useState('');
  const [rowMenu, setRowMenu] = useState<string | null>(null);
  const [pop, setPop] = useState<'mode' | 'model' | 'plus' | 'context' | null>(null);
  const [recent, setRecent] = useState<string[]>([]);
  useEffect(() => { try { setRecent(JSON.parse(ls.get(RECENT_KEY) ?? '[]')); } catch { /* bad value: start empty */ } }, []);
  const [plugins, setPlugins] = useState<InstalledPlugin[] | null>(null);
  const [pluginsRev, setPluginsRev] = useState(0);
  const loadPlugins = () => fetch('/api/plugins').then(r => r.json()).then(d => setPlugins(d.installed)).catch(() => setPlugins([]));
  useEffect(() => { if (pop === 'plus') loadPlugins(); }, [pop]);
  const [modelQ, setModelQ] = useState('');
  const popRef = useRef<HTMLDivElement>(null);
  const hist = useRef({ i: -1, draft: '' });
  useEffect(() => {
    if (!pop) return;
    const close = (e: MouseEvent | KeyboardEvent) => {
      if (e instanceof KeyboardEvent ? e.key === 'Escape' : !popRef.current?.contains(e.target as Node)) setPop(null);
    };
    document.addEventListener('mousedown', close); document.addEventListener('keydown', close);
    return () => { document.removeEventListener('mousedown', close); document.removeEventListener('keydown', close); };
  }, [pop]);
  useEffect(() => {
    if (!rowMenu) return;
    const close = (e: MouseEvent | KeyboardEvent) => {
      if (e instanceof KeyboardEvent ? e.key === 'Escape' : !(e.target as Element).closest?.('.chatrow')) setRowMenu(null);
    };
    document.addEventListener('mousedown', close); document.addEventListener('keydown', close);
    return () => { document.removeEventListener('mousedown', close); document.removeEventListener('keydown', close); };
  }, [rowMenu]);
  const searchRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const k = (e: KeyboardEvent) => { if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') { e.preventDefault(); setCollapsed(false); setTimeout(() => searchRef.current?.focus()); } };
    window.addEventListener('keydown', k); return () => window.removeEventListener('keydown', k);
  }, []);
  const [modelGroups, setModelGroups] = useState<ModelGroup[] | null>(null); // models from providers with a key (or a running local server)
  const cfgQueue = useRef(createConfigQueue<Cfg>());
  useEffect(() => { fetch('/api/config').then(async r => { const j = await r.json(); if (r.ok) { setCfg(applyConfirmed(cfgQueue.current, j)); if (j.restored) setNote(`Your settings file was damaged, so the last good copy was restored. The damaged file is kept as ${j.restored}.`); } else setNote(j.error); }); }, []);
  /** Saves a config patch via a serialized queue; non-protected patches update UI optimistically and roll back on failure. */
  const saveChain = useRef<Promise<boolean>>(Promise.resolve(true));
  const save = (p: Partial<Cfg>): Promise<boolean> => {
    const isProtected = Object.keys(p).some(k => PROTECTED.includes(k));
    const opt = isProtected ? null : enqueueOptimistic(cfgQueue.current, p);
    if (opt?.next) setCfg(opt.next);
    const run = async (): Promise<boolean> => {
      try {
        if (isProtected) {
          if (!window.desktop?.confirmConfig) throw new Error('This setting can only be changed in the OpenClaude desktop app.');
          const c = await window.desktop.confirmConfig(p);
          if (c) setCfg(applyConfirmed(cfgQueue.current, c));
          return !!c;
        }
        const r = await fetch('/api/config', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(p) });
        const body = await r.json();
        if (!r.ok) throw new Error(body.error || `HTTP ${r.status}`);
        setCfg(resolveOptimistic(cfgQueue.current, opt!.id, body));
        return true;
      } catch (e) {
        if (opt) setCfg(rejectOptimistic(cfgQueue.current, opt.id));
        alert(`Settings not saved: ${(e as Error).message}`);
        return false;
      }
    };
    const next = saveChain.current.then(run, run);
    saveChain.current = next;
    return next;
  };
  const pickModel = (m: string) => {
    const next = [m, ...recent.filter(x => x !== m)].slice(0, 4);
    setRecent(next); ls.set(RECENT_KEY, JSON.stringify(next));
    save({ model: m });
  };
  const togglePlugin = async (p: InstalledPlugin) => {
    if (p.enabled) await fetch('/api/plugins', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ action: 'disable', id: p.id }) });
    else if (!(await enablePlugin(p.id).catch(e => { alert(`Plugin not enabled: ${(e as Error).message}`); return false; }))) return;
    await loadPlugins(); setPluginsRev(n => n + 1);
  };
  const providerId = cfg?.model.split('/')[0] ?? '';
  const keyCount = cfg?.keys[providerId]?.length ?? 0;
  // Refetch when a key or custom provider is added or removed.
  const keySig = cfg ? [...Object.entries(cfg.keys).filter(([, ks]) => ks.length).map(([p, ks]) => `${p}:${ks.length}`), ...cfg.custom.map(p => `${p.id}@${p.baseURL}`)].sort().join() : null;
  useEffect(() => {
    if (keySig === null) return;
    fetch('/api/models').then(r => r.json()).then(d => setModelGroups(d.groups ?? [])).catch(() => setModelGroups([]));
  }, [keySig]);
  const usable = new Set(modelGroups?.map(g => g.id));

  const [chatId, setChatId] = useState(newId);
  const chatIdRef = useRef(chatId);
  chatIdRef.current = chatId;
  const [title, setTitle] = useState('');
  const [chats, setChats] = useState<ChatMeta[]>([]);
  const [skills, setSkills] = useState<Command[]>([]);
  const refreshChats = () => fetch('/api/chats').then(r => r.json()).then(setChats).catch(() => {});
  useEffect(() => { refreshChats(); }, []);
  useEffect(() => {
    fetch('/api/skills').then(r => r.json()).then((l: { name: string; description: string; source: string; argHint?: string }[]) =>
      setSkills(l.filter(x => !COMMANDS.some(c => c.name === x.name)).map(x => ({ name: x.name, args: x.argHint, desc: x.description || 'Skill', skill: true, source: x.source })))).catch(() => {});
  }, [cfg?.workspace, pluginsRev]);
  const allCommands = useMemo(() => [...COMMANDS, ...skills], [skills]);
  const transport = useMemo(() => new DefaultChatTransport({ api: '/api/chat', body: () => ({ chatId: chatIdRef.current }) }), []);
  const { messages, setMessages, sendMessage, addToolApprovalResponse, addToolOutput, status, stop, error } = useChat({
    transport,
    sendAutomaticallyWhen: o => lastAssistantMessageIsCompleteWithApprovalResponses(o) || (lastStepAsksUser(o) && lastAssistantMessageIsCompleteWithToolCalls(o)),
  });
  const [input, setInput] = useState('');
  const [note, setNote] = useState('');
  const [menuIdx, setMenuIdx] = useState(0);
  const [listening, setListening] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);
  const [files, setFiles] = useState<FileUIPart[]>([]);
  const [queue, setQueue] = useState<{ text: string; files: FileUIPart[] }[]>([]); // #68: messages submitted while busy
  const [drag, setDrag] = useState(false);
  const taRef = useRef<HTMLTextAreaElement>(null);
  const toolTimingsRef = useRef<Record<string, ToolTiming>>({});
  useEffect(() => {
    const now = Date.now();
    for (const m of messages) {
      for (const p of m.parts as any[]) {
        if (typeof p?.type !== 'string' || !p.type.startsWith('tool-') || !p.toolCallId) continue;
        const cur = toolTimingsRef.current[p.toolCallId];
        if (!cur) {
          toolTimingsRef.current[p.toolCallId] = { startedAt: now, ...(typeof p.state === 'string' && p.state.startsWith('output-') ? { finishedAt: now } : {}) };
        } else if (!cur.finishedAt && typeof p.state === 'string' && p.state.startsWith('output-')) {
          cur.finishedAt = now;
        }
      }
    }
  }, [messages]);
  const answer = (toolCallId: string, tool: string, output: string) => addToolOutput({ tool: tool as any, toolCallId, output: output as any });

  const artifacts = useMemo(() => {
    const out: Artifact[] = [];
    for (const m of messages) for (const p of m.parts as any[])
      if (p.type === 'tool-create_artifact' && p.input?.html) out.push({ id: p.toolCallId, title: p.input.title ?? 'Artifact', html: p.input.html });
    return out;
  }, [messages]);
  const latestId = artifacts.at(-1)?.id;
  const [shownId, setShownId] = useState<string | null>(null);
  useEffect(() => { if (latestId) setShownId(latestId); }, [latestId]);
  const shown = artifacts.find(a => a.id === shownId);
  const [tab, setTab] = useState<'preview' | 'code'>('preview');

  const [artW, setArtW] = useState(560);
  const dragging = useRef(false);
  useEffect(() => {
    const move = (e: MouseEvent) => { if (dragging.current) setArtW(Math.min(Math.max(window.innerWidth - e.clientX, 320), window.innerWidth - 520)); };
    const up = () => { dragging.current = false; document.body.style.userSelect = ''; };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
    return () => { window.removeEventListener('mousemove', move); window.removeEventListener('mouseup', up); };
  }, []);

  const busy = status === 'submitted' || status === 'streaming';
  useEffect(() => {
    // Persist after every finished turn; a failed approval must not leave a stale approval-responded part on disk.
    if (busy || !messages.length) return;
    const t = title || ((messages.find(m => m.role === 'user')?.parts.find(p => p.type === 'text') as any)?.text ?? 'Chat').slice(0, 60);
    const saved = status === 'error' ? stripApprovalResponses(messages) : normalizeMessages(messages);
    fetch('/api/chats', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id: chatId, title: t, updated: Date.now(), messages: saved, workspace: cfg?.workspace }) })
      .then(refreshChats);
  }, [busy, status, messages, chatId, title]); // eslint-disable-line react-hooks/exhaustive-deps -- workspace captured at save time
  const newChat = () => { stop(); toolTimingsRef.current = {}; setMessages([]); setQueue([]); setShownId(null); setTitle(''); setChatId(newId()); setView('chat'); hist.current = { i: -1, draft: '' }; };
  const openChat = async (id: string) => {
    const c = await fetch(`/api/chats?id=${encodeURIComponent(id)}`).then(r => (r.ok ? r.json() : null));
    if (!c) return setNote('Conversation not found.');
    stop(); toolTimingsRef.current = {}; setQueue([]); setChatId(c.id); setTitle(c.title); setMessages(normalizeMessages(c.messages) as any); setShownId(null); setNote(''); setView('chat');
    hist.current = { i: -1, draft: '' }; // recall index points into the previous chat's message list
  };
  const [resumeOpen, setResumeOpen] = useState(false);
  const status_ = (what: string) => fetch(`/api/status?what=${what}&id=${encodeURIComponent(chatId)}`).then(r => r.json());
  // Context meter: latest stats the server attached to an assistant message, or a fresh /compact result until the next reply.
  const ctxFromChat = useMemo(() => {
    for (let i = messages.length - 1; i >= 0; i--) { const s = (messages[i].metadata as { context?: CtxStats } | undefined)?.context; if (s) return s; }
    return null;
  }, [messages]);
  const [ctxOverride, setCtxOverride] = useState<CtxStats | null>(null);
  useEffect(() => { setCtxOverride(null); }, [ctxFromChat, chatId]);
  useEffect(() => {
    if (!busy || !ctxFromChat || ctxFromChat.real) return;
    const said = [ctxFromChat.compactedNow ? `Context compacted: ${ctxFromChat.compactedNow} older messages summarized.` : '', ctxFromChat.notice].filter(Boolean).join('\n');
    if (said) setNote(said);
  }, [busy, ctxFromChat]);
  const ctx = ctxOverride ?? ctxFromChat;
  const compactNow = async () => {
    setPop(null);
    if (busy) return setNote('Wait for the reply to finish, then compact.');
    if (messages.filter(m => m.role === 'user').length < 2) return setNote('Nothing to compact yet.');
    setNote('Compacting…');
    const r = await fetch('/api/compact', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ chatId, messages }) });
    if (!r.ok) return setNote(`Compact failed: ${await r.text()}`);
    const s: CtxStats = await r.json();
    setCtxOverride(s);
    setNote(s.compactedNow ? `Context compacted: ${s.compactedNow} older messages summarized. The full transcript is still here.` : 'Nothing to compact yet.');
  };
  const showMemory = (arg = '') => {
    const forget = /^forget\s+(\d+)$/.exec(arg);
    if (forget) return fetch(`/api/memory?id=${forget[1]}`, { method: 'DELETE' }).then(r => r.json()).then(r => setNote(r.ok ? `Forgot memory #${forget[1]}.` : `No memory #${forget[1]}.`));
    return fetch(`/api/memory${arg ? `?q=${encodeURIComponent(arg)}` : ''}`).then(r => r.json()).then((l: { id: number; kind: string; text: string }[]) =>
      setNote(l.length ? `${l.map(m => `#${m.id} [${m.kind}] ${m.text}`).join('\n')}\n\n/memory <query> · /memory forget <id>` : arg ? 'No matching memories.' : 'No memories yet. They are saved from compacted chats, or when you ask me to remember something.'));
  };

  const slashQuery = /^\/\S*$/.test(input) ? input.slice(1) : null;
  const menu = slashQuery === null ? [] : allCommands.filter(c => c.name.startsWith(slashQuery) || !!c.name.split(':')[1]?.startsWith(slashQuery));

  // Mode switches are allowed while busy (e.g. during a pending approval): they persist immediately
  // and apply to the next turn/POST request, since in-flight turns snapshot config in prepareAgent.
  const setMode = (m: keyof typeof MODES) => {
    if (m === 'bypass' && cfg?.mode !== 'bypass' && !confirm(BYPASS_WARNING)) return Promise.resolve(false);
    const wasBusy = busy;
    if (wasBusy) setNote(`Mode set to ${MODES[m].label} — applies to the next turn.`);
    return save({ mode: m }).then(ok => {
      if (!ok && wasBusy) setNote('');
      return ok;
    });
  };

  const runCommand = (name: string, arg: string) => {
    setNote('');
    if (name === 'plan' || name === 'auto' || name === 'ask' || name === 'bypass') return setMode(name);
    if (name === 'model') return arg ? save({ model: arg }) : setNote(`Model: ${cfg?.model}. Usage: /model <provider/model>`);
    if (name === 'effort') return arg in EFFORTS ? save({ effort: arg as Effort }) : setNote(`Usage: /effort ${Object.keys(EFFORTS).join('|')}`);
    if (name === 'clear') return newChat();
    if (name === 'help') return setNote(allCommands.map(c => `/${c.name}${c.args ? ' ' + c.args : ''} — ${c.desc}`).join('\n'));
    if (name === 'resume') { refreshChats(); return setResumeOpen(true); }
    if (name === 'rename') { if (!arg) return setNote('Usage: /rename <title>'); setTitle(arg); if (messages.length) fetch('/api/chats', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id: chatId, title: arg, updated: Date.now(), messages }) }).then(refreshChats); return; }
    if (name === 'cost') return status_('cost').then(u => setNote(`This conversation: ${u.input.toLocaleString()} input + ${u.output.toLocaleString()} output tokens.`));
    if (name === 'mcp') return status_('mcp').then(st => setNote(Object.keys(st).length ? Object.entries(st).map(([n, v]: [string, any]) => `${n}: ${v.state}${v.error ? ` — ${v.error}` : ''} (${v.tools.length} tools)`).join('\n') : 'No MCP servers. Add them in Settings → MCP servers.'));
    if (name === 'plugin') return fetch('/api/plugins').then(r => r.json()).then(({ installed }: { installed: { id: string; enabled: boolean; skills?: number; error?: string }[] }) =>
      setNote(installed.length ? installed.map(p => `${p.enabled ? '●' : '○'} ${p.id}${p.error ? ` — error: ${p.error}` : ` — ${p.skills} skill folder(s)`}`).join('\n') + '\n\nManage in Settings → Plugins.' : 'No plugins. Browse and install them in Settings → Plugins.'));
    if (name === 'tasks') return status_('jobs').then((l: any[]) => setNote(l.length ? l.map(j => `${j.id} [${j.status}] ${j.command}`).join('\n') : 'No background jobs.'));
    if (name === 'schedule') return status_('schedules').then((l: any[]) => setNote(l.length ? l.map(x => `${x.id}  ${x.cron}  ${x.prompt}${x.missed?.length ? `  [missed ${x.missed.length}× while closed, last ${new Date(x.missed[x.missed.length - 1]).toLocaleString()}]` : ''}`).join('\n') + '\n\nAsk me to create or delete schedules.' : 'No schedules. Ask me e.g. "every weekday at 9, summarize git log".'));
    if (name === 'permissions') {
      const [op, ...rest] = arg.split(' '); const pre = rest.join(' ').trim(); const cur = cfg?.allowBash ?? [];
      if (op === 'add' && pre) return save({ allowBash: [...new Set([...cur, pre])] }).then(ok => ok && setNote(`Allowed: ${pre}`));
      if (op === 'remove' && pre) return save({ allowBash: cur.filter(x => x !== pre) }).then(ok => ok && setNote(`Removed: ${pre}`));
      return setNote(`Bash prefixes that run without asking:\n${cur.join('\n') || '(none)'}\n\n/permissions add <prefix> · /permissions remove <prefix>`);
    }
    if (name === 'trust') {
      if (!cfg || !confirm(`Run hooks from ${cfg.workspace}\\.claude\\settings.json? They execute shell commands on your computer.`)) return;
      return save({ trustedWorkspaces: [...new Set([...(cfg.trustedWorkspaces ?? []), cfg.workspace])] }).then(ok => ok && setNote('Workspace trusted: its hooks will run.'));
    }
    if (name === 'compact') return compactNow();
    if (name === 'context') return ctx ? setPop('context') : setNote('No context usage yet: send a message first.');
    if (name === 'memory') return showMemory(arg);
    setNote(`Unknown command /${name}`);
  };

  // The server expands the skill (arguments, !`cmd` output); the turn then gets that skill's allowed-tools.
  const runSkill = (name: string, arg: string) => fetch('/api/skills', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ name, args: arg }) })
    .then(async r => {
      if (!r.ok) return setNote(await r.text());
      const { text: skillText } = await r.json();
      await saveChain.current;
      return sendMessage({ text: `/${name}${arg ? ' ' + arg : ''}`, metadata: { skill: name, skillText } });
    });

  // Shared dispatch: run a composed message through slash-command handling or send it.
  // Returns true when the item starts a turn (busy will follow), false for local commands.
  const deliver = (text: string, sent: FileUIPart[]): boolean => {
    const cmd = parseCommand(text, allCommands);
    if (cmd?.skill) { runSkill(cmd.name, cmd.arg); return true; }
    if (cmd) { runCommand(cmd.name, cmd.arg); return false; }
    const refs = sent.filter(f => !f.url.startsWith('data:')).map(f => `@${f.url}`).join(' ');
    const payload = { text: refs ? `${text}${text && !text.endsWith(' ') ? ' ' : ''}${refs}` : text, files: sent.filter(f => f.url.startsWith('data:')) };
    // Wait for any queued mode/config save so the turn sees the mode the user just picked.
    void saveChain.current.then(() => sendMessage(payload));
    return true;
  };
  const QUEUE_CAP = 5;
  const submit = (e?: React.FormEvent) => {
    e?.preventDefault();
    if (!input.trim() && !files.length) return;
    const text = input;
    const sent = files;
    const cmd = parseCommand(text, allCommands);
    if (cmd && !cmd.skill) {
      // Local commands run even while busy (e.g. /plan during a pending approval).
      deliver(text, sent);
    } else if (busy) {
      // #68: buffer instead of dropping; drop the oldest when full.
      const full = queue.length >= QUEUE_CAP;
      setQueue(full ? [...queue.slice(1), { text, files: sent }] : [...queue, { text, files: sent }]);
      if (full) setNote(`Queue full (${QUEUE_CAP}): dropped the oldest queued message.`);
      setFiles([]); // consume attachments now so they aren't sent twice later
    } else {
      if (!cmd) setFiles([]); // text send consumes attachments; commands leave them for the next message
      deliver(text, sent);
    }
    if (text.trim()) { // files-only sends have no text to recall
      const h = loadHistory().filter(x => x !== text);
      try { localStorage.setItem(HISTORY_KEY, JSON.stringify([...h, text].slice(-50))); } catch { /* private mode: history just won't persist */ }
    }
    hist.current = { i: -1, draft: '' };
    setInput('');
  };
  // #68: on each busy→idle transition, send exactly one queued message (it may make the turn busy again).
  // Local slash commands don't flip `busy`, so keep draining while `drain` says the last item was one.
  const wasBusy = useRef(busy);
  const drain = useRef(false);
  useEffect(() => {
    const becameIdle = wasBusy.current && !busy;
    wasBusy.current = busy;
    if (busy || !queue.length || (!becameIdle && !drain.current)) return;
    const [next, ...rest] = queue;
    setQueue(rest);
    drain.current = !deliver(next.text, next.files);
  }, [busy, queue]); // eslint-disable-line react-hooks/exhaustive-deps -- deliver reads fresh sendMessage/command handlers each run
  // Shell-style recall (#50): ↑ on the first line / ↓ on the last line walk sent messages; past the newest restores the draft.
  // Source: this chat's user messages (covers chats loaded from the server) plus the last 50 sent across chats.
  const recall = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    const t = e.currentTarget, { i, draft } = hist.current;
    const chat = messages.filter(m => m.role === 'user').map(m => (m.parts.find(p => p.type === 'text') as any)?.text).filter((x): x is string => typeof x === 'string');
    const h = [...new Set([...loadHistory(), ...chat])];
    const up = e.key === 'ArrowUp';
    if (up ? t.selectionStart > (t.value.indexOf('\n') + 1 || Infinity) - 1 : t.selectionEnd < t.value.lastIndexOf('\n') + 1) return;
    const next = up ? (i === -1 ? h.length - 1 : i - 1) : (i === -1 ? -1 : i + 1);
    if (up ? next < 0 || !h.length : i === -1) return;
    e.preventDefault();
    if (next >= h.length) { hist.current = { i: -1, draft: '' }; setInput(draft); return; }
    hist.current = { i: next, draft: i === -1 ? t.value : draft };
    setInput(h[next]);
  };
  // Like Claude Code: images/PDFs go to the model as file parts; anything else is saved into the workspace and @-referenced for read_file.
  const attach = async (list?: FileList | File[] | null) => {
    for (const f of Array.from(list ?? [])) {
      if ((f.type.startsWith('image/') || f.type === 'application/pdf') && f.size <= 10 * 1024 * 1024) {
        const url = await new Promise<string>((ok, no) => { const r = new FileReader(); r.onload = () => ok(r.result as string); r.onerror = no; r.readAsDataURL(f); });
        setFiles(x => [...x, { type: 'file', mediaType: f.type, url, filename: f.name || 'pasted.png' }]);
        continue;
      }
      const body = new FormData(); body.append('file', f);
      const r = await fetch('/api/upload', { method: 'POST', body });
      if (!r.ok) { setNote(await r.text()); continue; }
      const { path } = await r.json();
      setFiles(x => [...x, { type: 'file', mediaType: f.type, url: path, filename: f.name }]);
    }
  };
  const [SR, setSR] = useState<any>(null);
  useEffect(() => { const w = window as any; setSR(() => w.SpeechRecognition ?? w.webkitSpeechRecognition ?? null); }, []);
  const dictate = () => {
    const r = new SR();
    r.interimResults = false;
    r.onresult = (ev: any) => setInput(i => `${i}${i ? ' ' : ''}${ev.results[0][0].transcript}`);
    r.onend = () => setListening(false);
    setListening(true);
    r.start();
  };
  const pickFolder = async () => {
    const dir = window.desktop ? await window.desktop.pickFolder()
      : await fetch('/api/pick-folder', { method: 'POST' }).then(r => r.ok ? r.json().then(j => j.dir) : prompt('Workspace folder path', cfg?.workspace));
    if (dir) save({ workspace: dir });
  };
  const all = cfg ? [...cfg.catalog, ...cfg.custom] : [];
  const folderName = lastSeg(cfg?.workspace);
  const needsKey = !!cfg && keyCount === 0 && !all.find(p => p.id === providerId)?.local;
  // #48: window per model from /api/models (provider-reported, else built-in). cfg is live while groups only refetch
  // when keys change, so the config's overrides are applied here too instead of waiting for a refetch.
  const winMap = new Map(modelGroups?.flatMap(g => g.models.map(m => [m.id, m.contextWindow] as const)) ?? []);
  const winOf = (m: string) => cfg?.contextWindows?.[m] ?? cfg?.contextWindow ?? winMap.get(m);
  const tok = (n?: number) => (n == null ? undefined : n >= 1_000_000 ? `${(n / 1_000_000).toFixed(1)}M` : n >= 1_000 ? `${Math.round(n / 1_000)}k` : `${n}`);
  const modelItems: MenuItem[] = !cfg ? [] : [
    ...[cfg.model, ...recent.filter(m => m !== cfg.model && (!modelGroups || usable.has(m.split('/')[0])))].slice(0, 4).map((m, i) => ({ label: shortModel(m), right: tok(winOf(m)), checked: m === cfg.model, num: i + 1, onSelect: () => { setPop(null); pickModel(m); } })),
    { sep: true },
    { label: 'Effort', right: EFFORTS[cfg.effort] ?? cfg.effort, sub: (Object.keys(EFFORTS) as Effort[]).map(x => ({ label: EFFORTS[x], checked: x === cfg.effort, onSelect: () => { setPop(null); save({ effort: x }); } })) },
    { label: 'More models', sub: <>
      <input placeholder="Filter models" aria-label="Filter models" value={modelQ} onChange={e => setModelQ(e.target.value)} />
      <div className="dropup-list">
        {modelGroups === null && <span className="muted pad">Loading models…</span>}
        {modelGroups?.length === 0 && <button type="button" className="menu-row" onClick={() => { setPop(null); openSettings('providers'); }}><span className="menu-text">Add an API key in Providers to list models</span></button>}
        {modelGroups?.map(g => {
          const ms = g.models.filter(m => m.id.toLowerCase().includes(modelQ.toLowerCase()));
          if (modelQ && !ms.length) return null;
          return <div key={g.id} role="group" aria-label={g.name}>
            <div className="menu-title">{g.name}{!g.error && ` · ${g.models.length}`}</div>
            {g.error && <span className="muted pad">Model list unavailable: {g.error}</span>}
            {ms.map(m => {
              const w = tok(winOf(m.id));
              return <button key={m.id} type="button" role="menuitemradio" aria-checked={m.id === cfg.model} className="menu-row" onClick={() => { setPop(null); pickModel(m.id); }}>
                <span className="menu-text"><span className="ellipsis">{shortModel(m.id)}</span></span>
                {w && <span className="menu-hint">{w}</span>}
                {m.id === cfg.model && <Check size={15} className="menu-check" />}
              </button>;
            })}
          </div>;
        })}
      </div>
      <div className="menu-sep" />
      <button type="button" className="menu-row" onClick={() => { setPop(null); openSettings('model'); }}><span className="menu-icon"><Gear size={15} /></span><span className="menu-text">Provider and model settings</span></button>
    </> },
  ];
  const attention = plugins?.filter(p => !p.enabled && p.compatible !== false && !p.error).length ?? 0;
  const plusItems: MenuItem[] = [
    { icon: <Paperclip size={16} />, label: 'Add files', hint: 'Ctrl+U', onSelect: () => { setPop(null); fileRef.current?.click(); } },
    { icon: <FolderOpen size={16} />, label: 'Open folder', onSelect: () => { setPop(null); pickFolder(); } },
    { icon: <SquareSlash size={16} />, label: 'Slash commands', onSelect: () => { setPop(null); setInput('/'); taRef.current?.focus(); } },
    { icon: <Plug size={16} />, label: 'Plugins', right: attention ? `${attention} need attention` : undefined, sub: <>
      {plugins === null && <span className="muted pad">Loading…</span>}
      {plugins?.length === 0 && <span className="muted pad">No plugins installed</span>}
      {plugins?.map(p => (
        <label key={p.id} className="menu-row" title={p.description}>
          <span className="menu-text"><span className="ellipsis">{p.id}</span>{(p.compatible === false || p.error) && <span className="menu-desc">{p.error ? 'Failed to load' : 'Not compatible'}</span>}</span>
          <input type="checkbox" className="menu-switch" aria-label={`Enable ${p.id}`} checked={p.enabled} disabled={p.compatible === false || !!p.error} onChange={() => togglePlugin(p)} />
        </label>
      ))}
      <div className="menu-sep" />
      <button type="button" className="menu-row" onClick={() => { setPop(null); openSettings('plugins'); }}><span className="menu-icon"><Gear size={15} /></span><span className="menu-text">Manage plugins</span></button>
    </> },
  ];

  const todos = (messages.flatMap(m => m.parts).findLast((p: any) => p.type === 'tool-todo_write' && p.input?.todos) as any)
    ?.input.todos as { content: string; status: string }[] | undefined;
  const visible = chats.filter(c => c.title.toLowerCase().includes(q.toLowerCase()));
  const groups = new Map<string, ChatMeta[]>();
  if (folderName) groups.set(folderName, []);
  for (const c of visible) if (!c.pinned) { const g = lastSeg(c.workspace) || 'Other'; groups.set(g, [...(groups.get(g) ?? []), c]); }
  const pinned = visible.filter(c => c.pinned);
  const patchChat = (id: string, p: Partial<ChatMeta>) =>
    fetch('/api/chats', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id, ...p }) }).then(refreshChats);
  const delChat = async (c: ChatMeta) => {
    if (!confirm(`Delete "${c.title}"?`)) return;
    await fetch(`/api/chats?id=${encodeURIComponent(c.id)}`, { method: 'DELETE' });
    if (c.id === chatId) newChat();
    refreshChats();
  };
  const chatRow = (c: ChatMeta) => (
    <div key={c.id} className={`navbtn chatrow ${c.id === chatId && view === 'chat' ? 'active' : ''}`}>
      <button className="chatopen" onClick={() => openChat(c.id)} title={c.title}><span className="ellipsis">{c.title}</span></button>
      <button className="iconbtn ghost del" aria-label={`Options for ${c.title}`} aria-expanded={rowMenu === c.id} onClick={() => setRowMenu(rowMenu === c.id ? null : c.id)}><MoreHorizontal size={15} /></button>
      {rowMenu === c.id && (() => {
        const acts: Record<string, () => void> = {
          p: () => patchChat(c.id, { pinned: !c.pinned }),
          r: () => { const t = prompt('Rename chat', c.title)?.trim(); if (t) { patchChat(c.id, { title: t }); if (c.id === chatId) setTitle(t); } },
          d: () => delChat(c),
        };
        const run = (k: string) => { setRowMenu(null); acts[k](); };
        return (
          <div className="rowmenu" role="menu" aria-label={`Options for ${c.title}`} ref={el => { el?.querySelector('button')?.focus(); }}
            onKeyDown={e => {
              const k = e.key.toLowerCase();
              if (acts[k]) { e.preventDefault(); run(k); return; }
              if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                e.preventDefault();
                const b = [...e.currentTarget.querySelectorAll('button')], i = b.indexOf(document.activeElement as HTMLButtonElement);
                b[(i + (e.key === 'ArrowDown' ? 1 : b.length - 1)) % b.length].focus();
              }
            }}>
            <button role="menuitem" onClick={() => run('p')}>{c.pinned ? 'Unpin' : 'Pin'}<kbd>P</kbd></button>
            <button role="menuitem" onClick={() => run('r')}>Rename<kbd>R</kbd></button>
            <div className="menu-sep" role="separator" />
            <button role="menuitem" className="err" onClick={() => run('d')}>Delete<kbd>D</kbd></button>
          </div>
        );
      })()}
    </div>
  );

  return (
    <div className="shell" style={{ gridTemplateColumns: `${collapsed ? 56 : 260}px minmax(0,1fr)${shown ? ` ${artW}px` : ''}` }}>
      <aside className={`side ${collapsed ? 'collapsed' : ''}`}>
        <div className="sideicons">
          <button className="iconbtn ghost" onClick={toggleSide} aria-label={collapsed ? 'Expand sidebar' : 'Collapse sidebar'} title="Toggle sidebar"><PanelLeft size={18} /></button>
          {!collapsed && <span className="brand">OpenClaude</span>}
        </div>
        <button className="navbtn" onClick={newChat} title="New chat"><SquarePen size={16} /><span>New chat</span></button>
        {collapsed
          ? <button className="navbtn" onClick={() => { setCollapsed(false); setTimeout(() => searchRef.current?.focus()); }} title="Search (Ctrl+K)"><Search size={16} /></button>
          : <label className="navbtn searchbox"><Search size={16} />
              <input ref={searchRef} aria-label="Search chats" placeholder="Search" value={q} onChange={e => setQ(e.target.value)} onKeyDown={e => e.key === 'Escape' && setQ('')} />
              <kbd className="muted">Ctrl+K</kbd></label>}
        <button className={`navbtn ${view === 'artifacts' ? 'active' : ''}`} onClick={() => setView(view === 'artifacts' ? 'chat' : 'artifacts')} title="Artifacts">
          <AppWindow size={16} /><span>Artifacts</span>{artifacts.length > 0 && <span className="muted count">{artifacts.length}</span>}</button>

        {!collapsed && <div className="sidelist">
          {pinned.length > 0 && <>
            <button className="sidelabel grouphead" onClick={() => toggleGroup('\0pinned')}>Pinned {closedGroups.includes('\0pinned') ? <ChevronRight size={13} /> : <ChevronDown size={13} />}</button>
            {!closedGroups.includes('\0pinned') && pinned.map(chatRow)}
          </>}
          {[...groups].filter(([, l]) => l.length).map(([g, l]) => (
            <div key={g}>
              <button className="sidelabel grouphead" onClick={() => toggleGroup(g)} title={g}>
                <span className="ellipsis">{g}</span> {closedGroups.includes(g) ? <ChevronRight size={13} /> : <ChevronDown size={13} />}</button>
              {!closedGroups.includes(g) && l.slice(0, 50).map(chatRow)}
            </div>
          ))}
          {q && visible.length === 0 && <span className="muted" style={{ padding: '8px' }}>No chats match.</span>}
        </div>}

        <div className="sidefoot">
          <button className={`navbtn ${view === 'settings' ? 'active' : ''}`} onClick={() => view === 'settings' ? setView('chat') : openSettings(settingsTab)} title="Settings"><Gear size={16} /><span>Settings</span></button>
        </div>
      </aside>

      <main className="chat">
        {view === 'settings' && cfg ? <Settings cfg={cfg} onSave={save} groups={modelGroups ?? []} tab={settingsTab} setTab={setSettingsTab} onClose={() => setView('chat')} />
        : view === 'artifacts' ? (
          <div className="msgs">
            <h2>Artifacts in this chat</h2>
            {artifacts.length === 0 && <p className="muted">No artifacts yet. Ask me to build a page, diagram or app.</p>}
            {artifacts.map(a => (
              <button key={a.id} className="artchip" onClick={() => { setShownId(a.id); setView('chat'); }}>
                <AppWindow size={16} /> {a.title}<span className="muted">Open</span></button>
            ))}
          </div>
        ) : <>
        <div className="msgs">
          {messages.length === 0 && (
            <div className="empty">
              <h1>What should we build?</h1>
              <p className="muted">I can read and edit files in your workspace, run commands, search the web, and build artifacts.</p>
            </div>
          )}
          {messages.map((m, mIdx) => {
            const isLiveMsg = busy && mIdx === messages.length - 1 && m.role === 'assistant';
            const timing = (m.metadata as { timing?: TurnTiming } | undefined)?.timing;
            const activity = m.role === 'assistant' ? deriveTurnActivity(m.parts, timing, toolTimingsRef.current, isLiveMsg) : null;
            return (
            <div key={m.id} className={m.role === 'user' ? 'user' : 'bot'}>
              {activity && <ActivityPanel activity={activity} isLive={isLiveMsg} />}
              {m.parts.map((p: any, i) => {
                if (p.type === 'text') return m.role === 'user'
                  ? <div key={i} className="usertext">{p.text}</div>
                  : <div key={i} className="md"><ReactMarkdown remarkPlugins={[remarkGfm]}>{p.text}</ReactMarkdown></div>;
                if (p.type === 'file') return p.mediaType?.startsWith('image/')
                  ? <img key={i} className="attimg" src={p.url} alt={p.filename ?? 'image'} />
                  : <span key={i} className="att">{p.filename ?? p.mediaType}</span>;
                if (p.type === 'reasoning') return <details key={i} className="tool"><summary>Thinking</summary><pre>{p.text}</pre></details>;
                if (!p.type.startsWith('tool-')) return null;
                const name = p.type.slice(5);
                const Icon = TOOL_ICON[name] ?? Wrench;
                if (p.state === 'approval-requested' && !p.approval?.isAutomatic) return (
                  <div key={i} className="tool approve">
                    <div className="toolrow"><Icon size={15} /><b>{name}</b><span className="muted">needs your approval</span></div>
                    <pre>{name === 'bash' ? p.input?.command : JSON.stringify(p.input, null, 2)}</pre>
                    <div className="row">
                      <button className="primary" onClick={() => addToolApprovalResponse({ id: p.approval.id, approved: true })}>Allow</button>
                      <button onClick={() => addToolApprovalResponse({ id: p.approval.id, approved: false })}>Deny</button>
                    </div>
                  </div>
                );
                if (name === 'todo_write' && p.input?.todos) return <div key={i} className="tool toolrow"><ListTodo size={15} />Updated tasks</div>;
                if ((name === 'ask_user' || name === 'exit_plan_mode') && p.state === 'input-available') {
                  const opts: string[] = name === 'ask_user' ? p.input?.options ?? [] : ['Approve and start', 'Keep planning'];
                  return (
                    <div key={i} className="tool approve">
                      {name === 'ask_user'
                        ? <div className="toolrow"><b>{p.input?.question}</b></div>
                        : <div className="md"><ReactMarkdown remarkPlugins={[remarkGfm]}>{p.input?.plan ?? ''}</ReactMarkdown></div>}
                      <div className="row">
                        {opts.map((o, j) => <button key={o} className={j === 0 ? 'primary' : ''} onClick={async () => {
                          if (name === 'exit_plan_mode' && j === 0 && !(await save({ mode: 'auto' }))) return;
                          answer(p.toolCallId, name, name === 'ask_user' ? o
                            : j === 0 ? 'User approved the plan. Mode is now Auto-edit: implement it.' : 'User wants to keep planning. Ask what to change.');
                        }}>{o}</button>)}
                      </div>
                    </div>
                  );
                }
                if (name === 'exit_plan_mode' && p.input?.plan) return (
                  <details key={i} className="tool"><summary className="toolrow"><ListTodo size={15} />Plan · {String(p.output ?? '').startsWith('User approved') ? 'approved' : 'answered'}</summary>
                    <div className="md"><ReactMarkdown remarkPlugins={[remarkGfm]}>{p.input.plan}</ReactMarkdown></div></details>
                );
                if (name === 'create_artifact' && p.input?.title) return (
                  <button key={i} className="artchip" onClick={() => setShownId(p.toolCallId)}>
                    <AppWindow size={16} /> {p.input.title}<span className="muted">Open</span>
                  </button>
                );
                return null;
              })}
            </div>
            );
          })}
          {error && <div className="tool bad">{error.message}</div>}
        </div>

        <form onSubmit={submit} className="composer">
          {todos && (
            <details className="todos dock" open>
              <summary>Tasks · {todos.filter(t => t.status === 'completed').length} of {todos.length} done</summary>
              {todos.map((t, j) => (
                <div key={j} className={`todo ${t.status}`}>
                  {t.status === 'completed' ? <Check size={14} className="ok" /> : t.status === 'in_progress' ? <CircleDot size={14} /> : <Circle size={14} />}
                  <span>{t.content}</span>
                </div>
              ))}
            </details>
          )}
          {note && <pre className="note">{note}<button type="button" className="iconbtn" aria-label="Dismiss" onClick={() => setNote('')}><X size={14} /></button></pre>}
          {queue.length > 0 && <pre className="note">Queued {queue.length} message{queue.length > 1 ? 's' : ''} · sends when the reply finishes</pre>}
          {resumeOpen && (
            <div className="slashmenu" role="listbox" aria-label="Resume conversation">
              <div className="row" style={{ padding: '4px 10px' }}><b>Resume a conversation</b><span style={{ flex: 1 }} />
                <button type="button" className="iconbtn ghost" aria-label="Close" onClick={() => setResumeOpen(false)}><X size={14} /></button></div>
              {chats.length === 0 && <span className="muted" style={{ padding: '6px 10px' }}>No saved conversations yet.</span>}
              {chats.map(c => (
                <button type="button" key={c.id} onClick={() => { setResumeOpen(false); openChat(c.id); }}>
                  <span className="ellipsis">{c.title}</span><span className="muted desc">{new Date(c.updated).toLocaleString()}</span>
                </button>
              ))}
            </div>
          )}
          {menu.length > 0 && (
            <div className="slashmenu" role="listbox">
              {menu.map((c, j) => (
                <button type="button" role="option" aria-selected={j === menuIdx % menu.length} key={c.name}
                  className={j === menuIdx % menu.length ? 'on' : ''} onMouseDown={e => { e.preventDefault(); setInput(`/${c.name}${c.args ? ' ' : ''}`); }}>
                  <b>/{c.name}</b>{c.args && <span className="muted"> {c.args}</span>}<span className="muted desc">{c.source && c.source !== 'user' && `${c.source} · `}{c.desc.length > 140 ? c.desc.slice(0, 140) + '…' : c.desc}</span>
                </button>
              ))}
            </div>
          )}
          {ctx && Math.round((ctx.used / ctx.window) * 100) >= 90 && (
            <div className="ctx-banner" role="status">
              Context almost full. Compact now?
              <button type="button" className="chip warn" onClick={compactNow}>Compact</button>
            </div>
          )}
          <div className={`box${drag ? ' dragover' : ''}`} onDragEnter={e => { e.preventDefault(); setDrag(true); }} onDragOver={e => e.preventDefault()} onDragLeave={e => { e.preventDefault(); setDrag(false); }} onDragEnd={e => { e.preventDefault(); setDrag(false); }} onDrop={e => { e.preventDefault(); setDrag(false); attach(e.dataTransfer.files); }}>
            {files.length > 0 && <>
              {files.filter(f => f.mediaType.startsWith('image/')).map((f, j) => (
                <span key={j} className="attPrev"><img src={f.url} alt={f.filename ?? ''} /><span className="ellipsis">{f.filename}</span><button type="button" className="remove" aria-label={`Remove ${f.filename}`} onClick={() => setFiles(x => x.filter((_, k) => k !== j))}>×</button></span>
              ))}
              {files.filter(f => !f.mediaType.startsWith('image/')).length > 0 && <div className="atts">{files.filter(f => !f.mediaType.startsWith('image/')).map((f, j) => (
                <span key={j} className="att">{f.filename}
                  <button type="button" aria-label={`Remove ${f.filename}`} onClick={() => setFiles(x => x.filter((_, k) => k !== j))}>×</button></span>
              ))}</div>}
            </>}
            <textarea ref={taRef} onPaste={e => { if (e.clipboardData.files.length) { e.preventDefault(); attach(e.clipboardData.files); } }} aria-label="Message" value={input} onChange={e => { setInput(e.target.value); setMenuIdx(0); hist.current.i = -1; }} placeholder="Describe a task or ask a question" rows={1}
              onKeyDown={e => {
                if (menu.length) {
                  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); setMenuIdx(n => (n + (e.key === 'ArrowDown' ? 1 : menu.length - 1)) % menu.length); return; }
                  const c = menu[menuIdx % menu.length];
                  if (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey && input !== `/${c.name}`)) { e.preventDefault(); setInput(`/${c.name}${c.args ? ' ' : ''}`); return; }
                  if (e.key === 'Escape') { setInput(''); return; }
                }
                if (e.ctrlKey && e.key.toLowerCase() === 'u') { e.preventDefault(); fileRef.current?.click(); return; }
                if (e.shiftKey && e.key === 'Tab' && cfg) { e.preventDefault(); setMode(NEXT_MODE[cfg.mode]); return; }
                if (e.key === 'ArrowUp' || e.key === 'ArrowDown') return recall(e);
                if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); submit(); }
              }} />
            <div className="row">
              <div className="popwrap" ref={pop === 'plus' ? popRef : undefined}>
                <button type="button" className="iconbtn ghost" aria-label="Add" aria-haspopup="menu" aria-expanded={pop === 'plus'} onClick={() => setPop(pop === 'plus' ? null : 'plus')}><Plus size={18} /></button>
                {pop === 'plus' && <Menu side="right" label="Add" items={plusItems} />}
              </div>
              <input ref={fileRef} type="file" multiple hidden onChange={e => { const t = e.target; attach(t.files).finally(() => { t.value = ''; }); }} />
              <span style={{ flex: 1 }} />
              {SR && <button type="button" className={`iconbtn ghost ${listening ? 'live' : ''}`} aria-label="Dictate" onClick={dictate} disabled={listening}><Mic size={17} /></button>}
              {busy
                ? <button type="button" className="iconbtn" onClick={stop} aria-label="Stop"><Square size={16} /></button>
                : input.trim() && <button type="submit" className="iconbtn send" aria-label="Send"><ArrowUp size={18} /></button>}
            </div>
          </div>
          {cfg && (
            <div className="under">
              <button type="button" className="chip" onClick={pickFolder} title={cfg.workspace}><Folder size={14} /><span className="ellipsis">{folderName || 'Open folder'}</span></button>
              <span style={{ flex: 1 }} />
              {needsKey && <button type="button" className="chip warn" onClick={() => openSettings('providers')}>Add API key</button>}
              {ctx && (
                <div className="popwrap" ref={pop === 'context' ? popRef : undefined}>
                  <ContextMeter stats={ctx} model={cfg.model} chatId={chatId} open={pop === 'context'} onToggle={() => setPop(pop === 'context' ? null : 'context')}
                    onCompact={compactNow} onMemory={() => { setPop(null); showMemory(); }} />
                </div>
              )}
              <div className="popwrap" ref={pop === 'model' ? popRef : undefined}>
                <button type="button" className="chip" title="Model and effort" aria-haspopup="menu" aria-expanded={pop === 'model'} onClick={() => { setModelQ(''); setPop(pop === 'model' ? null : 'model'); }}>
                  <span className="ellipsis">{cfg.model.split('/').at(-1)}</span><span className="muted">{EFFORTS[cfg.effort] ?? cfg.effort}</span><ChevronUp size={13} />
                </button>
                {pop === 'model' && <Menu label="Model" items={modelItems} />}
              </div>
              <div className="popwrap" ref={pop === 'mode' ? popRef : undefined}>
                <button type="button" className={`chip mode-${cfg.mode}`} title="Permission mode (Shift+Tab to cycle)" aria-haspopup="menu" aria-expanded={pop === 'mode'} onClick={() => setPop(pop === 'mode' ? null : 'mode')}>
                  {MODES[cfg.mode].label}<ChevronUp size={13} />
                </button>
                {pop === 'mode' && <Menu title="Mode" items={(Object.keys(MODES) as (keyof typeof MODES)[]).map((m, i) => ({
                  label: MODES[m].label, desc: MODES[m].desc, checked: m === cfg.mode, num: i + 1, onSelect: () => { setPop(null); setMode(m); },
                }))} />}
              </div>
              <span className="status" aria-label={busy ? 'Working' : 'Idle'}>{busy ? <LoaderCircle size={16} className="spin" /> : <Circle size={14} />}</span>
            </div>
          )}
        </form>
        </>}
      </main>

      {shown && (
        <section className="art">
          <div className="splitter" onMouseDown={() => { dragging.current = true; document.body.style.userSelect = 'none'; }} aria-hidden />
          <div className="arthead">
            <b className="ellipsis">{shown.title}</b>
            <div className="seg">
              <button className={tab === 'preview' ? 'on' : ''} onClick={() => setTab('preview')}>Preview</button>
              <button className={tab === 'code' ? 'on' : ''} onClick={() => setTab('code')}>Code</button>
            </div>
            <button className="iconbtn" aria-label="Copy code" onClick={() => navigator.clipboard.writeText(shown.html)}><Copy size={15} /></button>
            <button className="iconbtn" aria-label="Download" onClick={() => {
              const a = document.createElement('a');
              a.href = URL.createObjectURL(new Blob([shown.html], { type: 'text/html' }));
              a.download = `${shown.title.replace(/[^\w-]+/g, '_')}.html`;
              a.click();
            }}><Download size={15} /></button>
            <button className="iconbtn" aria-label="Close panel" onClick={() => setShownId(null)}><PanelRightClose size={15} /></button>
          </div>
          {tab === 'preview'
            ? <iframe sandbox="allow-scripts" srcDoc={shown.html} title={shown.title} />
            : <pre className="code">{shown.html}</pre>}
        </section>
      )}
    </div>
  );
}
