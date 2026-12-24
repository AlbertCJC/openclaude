'use client';
import { useEffect, useRef, useState } from 'react';
import { ChevronDown, ChevronUp, Cpu, KeyRound, Package, Plug, RefreshCw, Search, ShieldCheck, Trash, Webhook, X } from 'lucide-react';
import type { Cfg, Provider } from '@/lib/config';
import type { McpServer } from '@/lib/mcp';
import { MCP_PRESETS } from '@/lib/mcp-presets';
import { EFFORTS } from './Providers';
import type { ModelGroup } from './api/models/route';

const TABS = [
  { id: 'model', label: 'Model', icon: Cpu },
  { id: 'providers', label: 'Providers & keys', icon: KeyRound },
  { id: 'plugins', label: 'Plugins', icon: Package },
  { id: 'mcp', label: 'MCP servers', icon: Plug },
  { id: 'hooks', label: 'Hooks', icon: Webhook },
  { id: 'permissions', label: 'Permissions', icon: ShieldCheck },
] as const;
export type SettingsTab = typeof TABS[number]['id'];

type Props = { cfg: Cfg; onSave: (c: Partial<Cfg>) => Promise<boolean>; groups: ModelGroup[]; tab: SettingsTab; setTab: (t: SettingsTab) => void; onClose: () => void };

export function Settings({ cfg, onSave, groups, tab, setTab, onClose }: Props) {
  return (
    <div className="settings">
      <nav className="settabs" aria-label="Settings sections">
        <h2>Settings</h2>
        {TABS.map(t => (
          <button key={t.id} className={`navbtn ${tab === t.id ? 'active' : ''}`} onClick={() => setTab(t.id)}><t.icon size={16} /> {t.label}</button>
        ))}
      </nav>
      <div className="setbody">
        <button type="button" className="iconbtn ghost setclose" onClick={onClose} aria-label="Close settings" title="Close settings"><X size={18} /></button>
        {tab === 'model' && <ModelTab cfg={cfg} onSave={onSave} groups={groups} />}
        {tab === 'providers' && <ProvidersTab cfg={cfg} onSave={onSave} />}
        {tab === 'mcp' && <McpTab cfg={cfg} onSave={onSave} />}
        {tab === 'hooks' && <JsonTab key="hooks" title="Hooks" value={cfg.hooks}
          hint="Claude Code settings.json &quot;hooks&quot; format (PreToolUse, PostToolUse, UserPromptSubmit, Stop, SessionStart, PreCompact). Commands run on your computer; exit code 2 blocks."
          onSave={v => onSave({ hooks: v as Cfg['hooks'] })} />}
        {tab === 'permissions' && <PermissionsTab cfg={cfg} onSave={onSave} />}
        {tab === 'plugins' && <PluginsTab />}
      </div>
    </div>
  );
}

function ModelTab({ cfg, onSave, groups }: { cfg: Cfg; onSave: Props['onSave']; groups: ModelGroup[] }) {
  const providerId = cfg.model.split('/')[0];
  const [model, setModel] = useState(cfg.model);
  const group = groups.find(g => g.id === providerId);
  const modelRef = useRef<HTMLInputElement>(null);
  // #48: effective window = per-model override, then the global default, then what the provider reported for this model.
  const win = cfg.contextWindows?.[model] ?? cfg.contextWindow ?? group?.models.find(m => m.id === model)?.contextWindow;
  const [winDraft, setWinDraft] = useState('');
  const [winDirty, setWinDirty] = useState(false); // only a real edit may write; focus+blur must not freeze the reported value as an override
  return (
    <section className="setsec">
      <h3>Model</h3>
      <label className="field">Provider
        <select value={providerId} onChange={e => {
          const first = groups.find(g => g.id === e.target.value)?.models[0]?.id;
          if (first) { setModel(first); onSave({ model: first }); } else { setModel(`${e.target.value}/`); modelRef.current?.focus(); }
        }}>
          {!group && <option value={providerId}>{providerId} (no key)</option>}
          {groups.map(g => <option key={g.id} value={g.id}>{g.name}</option>)}
        </select>
      </label>
      <label className="field">Model
        {group?.models.length ? (
          <select className="mono" value={model} onChange={e => { setModel(e.target.value); onSave({ model: e.target.value }); }}>
            {!group.models.some(m => m.id === model) && <option value={model}>{model}</option>}
            {group.models.map(m => <option key={m.id} value={m.id}>{m.id}</option>)}
          </select>
        ) : (
          <input ref={modelRef} className="mono" value={model} onChange={e => setModel(e.target.value)} onBlur={() => /^[^/]+\/.+/.test(model) && model !== cfg.model && onSave({ model })} />
        )}
      </label>
      <span className="muted">{!groups.length ? 'Add an API key in Providers & keys to list models.' : group?.error ? `Model list unavailable: ${group.error}` : `${group?.models.length ?? 0} models available`}</span>
      <label className="field">Context window (tokens)
        <input key={model} type="number" min={1000} inputMode="numeric" className="mono" value={winDraft || (win ? String(win) : '')}
          onChange={e => { setWinDraft(e.target.value); setWinDirty(true); }}
          onBlur={() => {
            if (winDirty) {
              const v = winDraft.trim(), n = Math.round(Number(v));
              const rest = Object.fromEntries(Object.entries(cfg.contextWindows ?? {}).filter(([k]) => k !== model));
              const next = v && Number.isFinite(n) && n >= 1000 ? { ...rest, [model]: n } : rest;
              if (JSON.stringify(next) !== JSON.stringify(cfg.contextWindows ?? {})) onSave({ contextWindows: next });
            }
            setWinDraft(''); setWinDirty(false);
          }} />
      </label>
      <span className="muted">Max input tokens for this model: {win ? win.toLocaleString() : 'unknown'}. Blank resets to the provider&apos;s reported size (or the built-in default); a number overrides it for this model. Run /compact when the context fills.</span>
      {/* Earlier versions saved an override whenever a model ran out of room, so show the ones for models not in use too. */}
      {Object.entries(cfg.contextWindows ?? {}).filter(([m]) => m !== model).map(([m, n]) => (
        <span key={m} className="muted">Override for {m}: {n.toLocaleString()} <button onClick={() => onSave({ contextWindows: Object.fromEntries(Object.entries(cfg.contextWindows ?? {}).filter(([k]) => k !== m)) })}>Clear</button></span>
      ))}
      <label className="field">Reasoning effort
        <select value={cfg.effort} onChange={e => onSave({ effort: e.target.value as Cfg['effort'] })}>
          {Object.entries(EFFORTS).map(([v, l]) => <option key={v} value={v}>{l}</option>)}
        </select>
      </label>
      <label className="field">Web search
        <select value={cfg.search ?? 'auto'} onChange={e => onSave({ search: e.target.value as Cfg['search'] })}>
          <option value="auto">Auto (first provider with a key, then DuckDuckGo)</option>
          <option value="brave">Brave Search</option>
          <option value="tavily">Tavily</option>
          <option value="duckduckgo">DuckDuckGo (no key)</option>
        </select>
      </label>
      <span className="muted">Add Brave or Tavily keys under Providers &amp; keys. DuckDuckGo is always the fallback.</span>
    </section>
  );
}

// Numbered keys (add / remove / reorder); key 1 is used first, the next on auth or rate-limit errors.
function ProvidersTab({ cfg, onSave }: { cfg: Cfg; onSave: Props['onSave'] }) {
  const [keys, setKeys] = useState<Record<string, string[]>>(structuredClone(cfg.keys));
  const [open, setOpen] = useState<string | null>(cfg.model.split('/')[0]);
  const [draft, setDraft] = useState({ id: '', baseURL: '' });
  const [err, setErr] = useState('');
  const [q, setQ] = useState('');
  const [saved, setSaved] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const list = [...cfg.catalog, ...cfg.custom, ...(cfg.searchCatalog ?? [])];

  const setRow = (p: string, rows: string[]) => {
    const next = { ...keys, [p]: rows };
    setKeys(next);
    clearTimeout(timer.current);
    timer.current = setTimeout(async () => {
      await onSave({ keys: Object.fromEntries(Object.entries(next).map(([id, r]) => [id, r.map(x => x.trim()).filter(Boolean)])) });
      setSaved(p);
      setTimeout(() => setSaved(s => (s === p ? null : s)), 1500);
    }, 600);
  };
  const move = (p: string, i: number, d: number) => {
    const r = [...(keys[p] ?? [])];
    if (i + d < 0 || i + d >= r.length) return;
    [r[i], r[i + d]] = [r[i + d], r[i]];
    setRow(p, r);
  };
  const addCustom = () => {
    const id = draft.id.trim().toLowerCase().replace(/[^a-z0-9_]/g, '_');
    if (!id || !/^https?:\/\//.test(draft.baseURL)) return setErr('Enter an ID and an http(s) base URL.');
    if (list.some(p => p.id === id)) return setErr('That ID is already used.');
    const p: Provider = { id, name: id, baseURL: draft.baseURL.replace(/\/$/, ''), keyName: `${id.toUpperCase()}_API_KEY`, example: `${id}/<model-id>` };
    onSave({ custom: [...cfg.custom, p] });
    setDraft({ id: '', baseURL: '' });
    setErr('');
  };

  return (
    <section className="setsec">
      <h3>Providers &amp; API keys</h3>
      <p className="muted">Keys are stored on this computer only and save automatically. Key 1 is used first; if it fails with an auth or rate-limit error, the next key is tried.</p>
      <div className="row" style={{ position: 'relative' }}>
        <Search size={15} style={{ position: 'absolute', left: 10 }} aria-hidden />
        <input aria-label="Search providers" placeholder="Search providers" value={q} onChange={e => setQ(e.target.value)} style={{ flex: 1, paddingLeft: 32 }} />
      </div>
      {list.filter(p => (p.name + p.id).toLowerCase().includes(q.toLowerCase())).map(p => {
        const rows = keys[p.id] ?? [];
        const n = rows.filter(Boolean).length;
        return (
          <div key={p.id} className="prov">
            <button className="provhead" onClick={() => setOpen(open === p.id ? null : p.id)}>
              <span style={{ flex: 1, textAlign: 'left' }}>{p.name}</span>
              <span className="muted">{n ? `${n} key(s)` : p.local ? 'local' : 'not set'}</span>
            </button>
            {open === p.id && (
              <div className="provbody">
                <div className="muted"><code>{p.keyName}</code> · {p.baseURL} · e.g. <code>{p.example}</code>
                  {p.keysUrl && <> · <a href={p.keysUrl} target="_blank" rel="noreferrer">Get a key</a></>}</div>
                {[...rows, ''].map((k, i) => (
                  <div key={i} className="row">
                    <span className="muted" style={{ width: 44 }}>Key {i + 1}</span>
                    {i === rows.length
                      ? <input type="password" aria-label={`${p.name} key ${i + 1}`} value="" style={{ flex: 1 }} autoComplete="off"
                          onChange={e => e.target.value && setRow(p.id, [...rows, e.target.value])} />
                      : <>
                        <input type="password" aria-label={`${p.name} key ${i + 1}`} value={k} style={{ flex: 1 }} autoComplete="off"
                          onChange={e => setRow(p.id, rows.map((x, j) => (j === i ? e.target.value : x)))} />
                        <button onClick={() => move(p.id, i, -1)} aria-label="Move up" className="iconbtn"><ChevronUp size={15} /></button>
                        <button onClick={() => move(p.id, i, 1)} aria-label="Move down" className="iconbtn"><ChevronDown size={15} /></button>
                        <button onClick={() => setRow(p.id, rows.filter((_, j) => j !== i))} aria-label="Remove key" className="iconbtn"><Trash size={15} /></button>
                      </>}
                  </div>
                ))}
                {saved === p.id && <span className="muted ok">Saved</span>}
                {cfg.custom.some(c => c.id === p.id) && <div className="row"><button onClick={() => onSave({ custom: cfg.custom.filter(c => c.id !== p.id) })}>Remove provider</button></div>}
              </div>
            )}
          </div>
        );
      })}
      <div className="prov provbody">
        <b>Custom provider</b>
        <div className="row">
          <input placeholder="my_provider" value={draft.id} onChange={e => setDraft({ ...draft, id: e.target.value })} />
          <input placeholder="https://api.example.com/v1" style={{ flex: 1 }} value={draft.baseURL} onChange={e => setDraft({ ...draft, baseURL: e.target.value })} />
          <button onClick={addCustom}>Add provider</button>
        </div>
        {err && <div className="errtext">{err}</div>}
      </div>
    </section>
  );
}

function JsonTab({ title, hint, value, onSave }: { title: string; hint: React.ReactNode; value: unknown; onSave: (v: Record<string, never>) => Promise<boolean> }) {
  const [text, setText] = useState(JSON.stringify(value ?? {}, null, 2));
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  return (
    <section className="setsec">
      <h3>{title}</h3>
      <span className="muted">{hint}</span>
      <textarea aria-label={`${title} JSON`} rows={14} className="mono" spellCheck={false} autoComplete="off" value={text} onChange={e => { setText(e.target.value); setMsg(null); }} />
      <div className="row">
        <button className="primary" onClick={async () => {
          let v;
          try { v = JSON.parse(text || '{}'); } catch (e) { return setMsg({ ok: false, text: `Invalid JSON: ${(e as Error).message}` }); }
          setMsg(await onSave(v) ? { ok: true, text: 'Saved' } : { ok: false, text: 'Not saved' });
        }}>Save</button>
        {msg && <span className={msg.ok ? 'muted ok' : 'errtext'}>{msg.text}</span>}
      </div>
    </section>
  );
}

function McpTab({ cfg, onSave }: { cfg: Cfg; onSave: Props['onSave'] }) {
  const [status, setStatus] = useState({} as Record<string, { state: string; error?: string; tools: { name: string; readOnly: boolean }[] }>);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [addOpen, setAddOpen] = useState(false);
  const [form, setForm] = useState({ name: '', transport: 'stdio' as 'stdio' | 'http', preset: '', command: '', args: '', env: '', url: '', headers: '', disabled: false });

  useEffect(() => { refresh(); }, []);

  const refresh = async () => {
    try { setStatus(await (await fetch('/api/status?what=mcp')).json()); } catch {}
  };

  const setDisabled = async (name: string, disabled: boolean) => {
    const s = cfg.mcpServers?.[name];
    if (!s) return;
    const next = { ...cfg.mcpServers, [name]: { ...s, disabled } } as Cfg['mcpServers'];
    const ok = await onSave({ mcpServers: next });
    if (ok) { setMsg({ ok: true, text: 'Saved' }); refresh(); }
    else setMsg({ ok: false, text: 'Not saved' });
  };

  // readOnlyHint is server-declared: trusting it lets the server skip write approval (#70).
  const setTrusted = async (name: string, trusted: boolean) => {
    const s = cfg.mcpServers?.[name];
    if (!s) return;
    const next = { ...cfg.mcpServers, [name]: { ...s, trusted } } as Cfg['mcpServers'];
    const ok = await onSave({ mcpServers: next });
    if (ok) { setMsg({ ok: true, text: 'Saved' }); refresh(); }
    else setMsg({ ok: false, text: 'Not saved' });
  };

  const reconnectOne = async (name: string) => {
    setBusy(prev => new Set([...prev, name]));
    try { await fetch(`/api/status?what=mcp&reconnect=${encodeURIComponent(name)}`, { method: 'POST' }); } catch {}
    setBusy(prev => { const c = new Set(prev); c.delete(name); return c; });
    refresh();
  };

  const saveForm = async () => {
    if (!form.name.trim()) return setMsg({ ok: false, text: 'Name is required' });
    let server: McpServer;
    try {
      if (form.transport === 'stdio') server = { command: form.command, args: JSON.parse(form.args || '[]'), env: JSON.parse(form.env || '{}'), disabled: form.disabled };
      else server = { url: form.url, headers: JSON.parse(form.headers || '{}'), disabled: form.disabled };
    } catch { return setMsg({ ok: false, text: 'Invalid JSON in args/env/headers' }); }
    const next = { ...cfg.mcpServers, [form.name]: server } as Cfg['mcpServers'];
    const ok = await onSave({ mcpServers: next });
    if (ok) { setAddOpen(false); setMsg({ ok: true, text: 'Saved' }); refresh(); }
    else setMsg({ ok: false, text: 'Not saved' });
  };

  const importClaude = async () => {
    const found = await (await fetch('/api/config?import=claude')).json();
    const entries = Object.entries(found ?? {});
    if (!entries.length) return setMsg({ ok: false, text: 'Nothing to import' });
    const next = { ...cfg.mcpServers, ...Object.fromEntries(entries) } as Cfg['mcpServers'];
    const ok = await onSave({ mcpServers: next });
    if (ok) { setMsg({ ok: true, text: `Imported ${entries.length}` }); refresh(); }
    else setMsg({ ok: false, text: 'Not saved' });
  };

  const servers = Object.entries(cfg.mcpServers ?? {});
  const st = status;

  return (
    <section className="setsec">
      <h3>MCP servers</h3>
      <span className="muted">Toggle to enable/disable a server; Reconnect to retry an errored one. Secret values are masked and never echoed back verbatim.</span>
      <div className="row">
        <button className="primary" onClick={() => { setAddOpen(true); setForm({ name: '', transport: 'stdio', preset: '', command: '', args: '', env: '', url: '', headers: '', disabled: false }); }}>Add server</button>
        <button className="chip" onClick={importClaude} title="Import servers from ~/.claude.json and ./ .mcp.json">Import</button>
        <button className="iconbtn ghost" onClick={refresh} title="Refresh status"><RefreshCw size={14} /></button>
      </div>
      {addOpen && (
        <div className="listrow row col">
          <label className="field">Name
            <input className="mono" value={form.name} onChange={e => setForm({ ...form, name: e.target.value })} />
          </label>
          <label className="field">Transport
            <select value={form.transport} onChange={e => setForm({ ...form, transport: e.target.value as 'stdio' | 'http' })}>
              <option value="stdio">stdio (command)</option>
              <option value="http">http (URL)</option>
            </select>
          </label>
          <label className="field">Preset
            <select value={form.preset} onChange={e => {
              const p = MCP_PRESETS.find(x => x.id === e.target.value);
              if (!p) return;
              const s = p.server;
              if ('url' in s) setForm({ ...form, name: p.id, transport: 'http', preset: p.id, url: s.url, headers: JSON.stringify(s.headers ?? {}) });
              else setForm({ ...form, name: p.id, transport: 'stdio', preset: p.id, command: s.command, args: JSON.stringify(s.args ?? []), env: JSON.stringify(s.env ?? {}) });
            }}>
              <option value="">—</option>
              {MCP_PRESETS.map(p => <option key={p.id} value={p.id}>{p.label}</option>)}
            </select>
          </label>
          {form.transport === 'stdio' ? (
            <>
              <label className="field">Command
                <input className="mono" value={form.command} onChange={e => setForm({ ...form, command: e.target.value })} />
              </label>
              <label className="field">Args (JSON array)
                <textarea className="mono" rows={2} value={form.args} onChange={e => setForm({ ...form, args: e.target.value })} />
              </label>
              <label className="field">Env (JSON object)
                <textarea className="mono" rows={2} value={form.env} onChange={e => setForm({ ...form, env: e.target.value })} />
              </label>
            </>
          ) : (
            <>
              <label className="field">URL
                <input className="mono" value={form.url} onChange={e => setForm({ ...form, url: e.target.value })} />
              </label>
              <label className="field">Headers (JSON object)
                <textarea className="mono" rows={2} value={form.headers} onChange={e => setForm({ ...form, headers: e.target.value })} />
              </label>
            </>
          )}
          <div className="row">
            <label className="row muted">
              <input type="checkbox" checked={form.disabled} onChange={e => setForm({ ...form, disabled: e.target.checked })} />
              Start disabled
            </label>
          </div>
          <div className="row">
            <button className="primary" onClick={saveForm}>Save</button>
            <button className="iconbtn ghost" onClick={() => setAddOpen(false)}>Cancel</button>
          </div>
        </div>
      )}
      {servers.length === 0 && !addOpen && <p className="muted">No MCP servers configured.</p>}
      {servers.map(([name, s]) => {
        const sts = st[name];
        const http = 'url' in s;
        const disabled = !!s.disabled;
        const state = sts ? (sts.state === 'disabled' ? 'disabled' : sts.state === 'error' ? 'error' : `connected (${sts.tools.length} tools)`) : '—';
        return (
          <div key={name} className="listrow row">
            <div className="row" style={{ flex: 1, minWidth: 0 }}>
              <span style={{ fontWeight: 600 }}>{name}</span>
              <span className="chip">{http ? 'http' : 'stdio'}</span>
              <span className={`status ${sts?.state === 'error' ? 'err' : sts?.state === 'disabled' ? 'muted' : 'ok'}`}>{state}</span>
              {sts?.error && <span className="muted">{sts.error}</span>}
            </div>
            {sts?.tools.length && (
              <details className="ml-3">
                <summary className="muted">Tools ({sts.tools.length})</summary>
                <ul className="muted" style={{ margin: '4px 0 0 18px' }}>
                  {sts.tools.map((t: { name: string; readOnly: boolean }) => <li key={t.name}>{t.name}{t.readOnly ? ' (read-only)' : ''}</li>)}
                </ul>
              </details>
            )}
            <div className="row">
              <label className="row muted" title="Honor this server's read-only hints to skip write approval. Only for servers you trust.">
                <input type="checkbox" checked={!!s.trusted} onChange={() => setTrusted(name, !s.trusted)} />
                trust read-only hints
              </label>
              <label className="row muted">
                <input type="checkbox" checked={disabled} onChange={() => setDisabled(name, !disabled)} />
                {disabled ? 'disabled' : 'enabled'}
              </label>
              <button className="chip" disabled={busy.has(name)} onClick={() => reconnectOne(name)}>
                {busy.has(name) ? <span className="spin" style={{ width: 12, height: 12, display: 'inline-block', verticalAlign: 'middle' }} /> : 'Reconnect'}
              </button>
            </div>
          </div>
        );
      })}
      {msg && <span className={msg.ok ? 'ok' : 'errtext'}>{msg.text}</span>}
    </section>
  );
}

function PermissionsTab({ cfg, onSave }: { cfg: Cfg; onSave: Props['onSave'] }) {
  const [pre, setPre] = useState('');
  const allow = cfg.allowBash ?? [];
  const trusted = cfg.trustedWorkspaces ?? [];
  return (
    <section className="setsec">
      <h3>Permissions</h3>
      <b>Bash commands that run without asking</b>
      <span className="muted">Commands starting with one of these prefixes skip the approval prompt (single plain commands only; anything touching .claude, .git, .husky or .vscode always asks). A prefix that runs workspace code, like <code>npm run</code>, <code>node</code> or <code>python</code>, is as powerful as allowing all of bash, because the agent can write that code.</span>
      {allow.length === 0 && <span className="muted">(none)</span>}
      {allow.map(x => (
        <div key={x} className="row listrow"><code style={{ flex: 1 }}>{x}</code>
          <button className="iconbtn" aria-label={`Remove ${x}`} onClick={() => onSave({ allowBash: allow.filter(y => y !== x) })}><Trash size={15} /></button></div>
      ))}
      <form className="row" onSubmit={e => { e.preventDefault(); const v = pre.trim(); if (v) onSave({ allowBash: [...new Set([...allow, v])] }); setPre(''); }}>
        <input aria-label="Command prefix" placeholder="npm test" className="mono" style={{ flex: 1 }} value={pre} onChange={e => setPre(e.target.value)} />
        <button type="submit">Add</button>
      </form>
      <RuleList field="denyRules" label="Deny rules" hint="Matching calls are refused before anything else — deny beats allow commands, skill grants and auto mode. Syntax: Tool(pattern), e.g. Write(secrets/**), Bash(rm *), or a bare tool name (Bash) for every call."
        rules={cfg.denyRules ?? []} onSave={onSave} />
      <RuleList field="askRules" label="Ask rules" hint="Matching calls always show the approval prompt, even in Auto. Same syntax, e.g. Read(./secrets/**), Bash(git push *)."
        rules={cfg.askRules ?? []} onSave={onSave} />
      <b style={{ marginTop: 16 }}>Trusted workspaces</b>
      <span className="muted">Hooks in these folders&apos; .claude/settings.json are allowed to run. Use /trust in a chat to add the current folder.</span>
      {trusted.length === 0 && <span className="muted">(none)</span>}
      {trusted.map(x => (
        <div key={x} className="row listrow"><code style={{ flex: 1 }} className="ellipsis">{x}</code>
          <button className="iconbtn" aria-label={`Untrust ${x}`} onClick={() => onSave({ trustedWorkspaces: trusted.filter(y => y !== x) })}><Trash size={15} /></button></div>
      ))}
    </section>
  );
}

/** One add/remove row list for denyRules / askRules (#75). */
function RuleList({ field, label, hint, rules, onSave }: { field: 'denyRules' | 'askRules'; label: string; hint: string; rules: string[]; onSave: Props['onSave'] }) {
  const [pre, setPre] = useState('');
  return (
    <>
      <b style={{ marginTop: 16 }}>{label}</b>
      <span className="muted">{hint}</span>
      {rules.length === 0 && <span className="muted">(none)</span>}
      {rules.map(x => (
        <div key={x} className="row listrow"><code style={{ flex: 1 }} className="ellipsis">{x}</code>
          <button className="iconbtn" aria-label={`Remove ${x}`} onClick={() => onSave({ [field]: rules.filter(y => y !== x) })}><Trash size={15} /></button></div>
      ))}
      <form className="row" onSubmit={e => { e.preventDefault(); const v = pre.trim(); if (v) onSave({ [field]: [...new Set([...rules, v])] }); setPre(''); }}>
        <input aria-label={label} placeholder="Write(secrets/**)" className="mono" style={{ flex: 1 }} value={pre} onChange={e => setPre(e.target.value)} />
        <button type="submit">Add</button>
      </form>
    </>
  );
}

export type InstalledPlugin = { id: string; enabled: boolean; name?: string; version?: string; description?: string; compatible?: boolean; ignored?: string[]; skills?: number; agents?: number; hooks?: string[]; mcp?: string[]; error?: string };
type Market = { name: string; source?: string; cached?: boolean; error?: string; plugins?: { name: string; description?: string; category?: string; supported: boolean; installed: boolean }[] };

/** Enabling a plugin runs its hooks and MCP servers, so show exactly what will run first. */
/** Enables a plugin through the desktop app's native confirm; false when cancelled. */
export async function enablePlugin(id: string): Promise<boolean> {
  if (!window.desktop?.enablePlugin) throw new Error('Plugins can only be enabled in the OpenClaude desktop app.');
  return window.desktop.enablePlugin(id);
}

function PluginsTab() {
  const [data, setData] = useState<{ installed: InstalledPlugin[]; marketplaces: Market[] } | null>(null);
  const [busy, setBusy] = useState('');
  const [err, setErr] = useState('');
  const [open, setOpen] = useState<string | null>(null);
  const [q, setQ] = useState('');
  const [src, setSrc] = useState('');
  const load = () => fetch('/api/plugins').then(r => r.json()).then(setData).catch(e => setErr(String(e)));
  useEffect(() => { load(); }, []);
  const act = async (label: string, body: Record<string, unknown>) => {
    setBusy(label); setErr('');
    const r = await fetch('/api/plugins', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }).catch(e => new Response(String(e), { status: 500 }));
    if (!r.ok) setErr(await r.text());
    await load(); setBusy('');
  };
  const enable = async (p: InstalledPlugin) => {
    setBusy(p.id); setErr('');
    await enablePlugin(p.id).catch(e => setErr((e as Error).message));
    await load(); setBusy('');
  };
  if (!data) return <section className="setsec"><h3>Plugins</h3><span className="muted">{err || 'Loading…'}</span></section>;
  return (
    <section className="setsec">
      <h3>Plugins</h3>
      <span className="muted">Claude Code plugins: skills, commands, hooks, agents and MCP servers in one package. New plugins install disabled; enabling one lets its hooks and MCP servers run commands on your computer.</span>
      {err && <div className="errtext">{err}</div>}
      <b>Installed</b>
      {data.installed.length === 0 && <span className="muted">(none)</span>}
      {data.installed.map(p => (
        <div key={p.id} className="prov provbody">
          <div className="row">
            <b style={{ flex: 1 }}>{p.id}{p.version && <span className="muted"> v{p.version}</span>}</b>
            {p.compatible === false ? <span className="muted">Not compatible</span>
              : <label className="row"><input type="checkbox" checked={p.enabled} disabled={!!busy} onChange={() => (p.enabled ? act(p.id, { action: 'disable', id: p.id }) : enable(p))} /> Enabled</label>}
            <button className="iconbtn" aria-label={`Uninstall ${p.id}`} disabled={!!busy} onClick={() => confirm(`Uninstall ${p.id}?`) && act(p.id, { action: 'uninstall', id: p.id })}><Trash size={15} /></button>
          </div>
          {p.error ? <span className="errtext">{p.error}</span> : <span className="muted">{p.description} · {p.skills} skill folder(s) · {p.agents ?? 0} agent(s) · {p.hooks?.length ?? 0} hook(s) · {p.mcp?.length ?? 0} MCP server(s)</span>}
          {!!p.ignored?.length && <span className="muted">Not supported in OpenClaude (ignored): {p.ignored.join(', ')}</span>}
        </div>
      ))}
      <b style={{ marginTop: 16 }}>Marketplaces</b>
      <input aria-label="Search plugins" placeholder="Search plugins" value={q} onChange={e => setQ(e.target.value)} />
      {data.marketplaces.map(m => {
        const list = (m.plugins ?? []).filter(x => !q || `${x.name} ${x.description} ${x.category}`.toLowerCase().includes(q.toLowerCase()));
        return (
          <div key={m.name} className="prov">
            <button className="provhead" onClick={() => setOpen(open === m.name ? null : m.name)}>
              {open === m.name ? <ChevronUp size={15} /> : <ChevronDown size={15} />}<b>{m.name}</b>
              <span className="muted">{m.error ? 'error' : m.cached ? `${m.plugins?.length} plugins` : 'not downloaded'}</span>
            </button>
            {open === m.name && (
              <div className="provbody">
                <div className="row"><code style={{ flex: 1 }} className="ellipsis">{m.source}</code>
                  <button disabled={!!busy} onClick={() => act(m.name, { action: 'refresh', marketplace: m.name })}>{busy === m.name ? 'Downloading…' : m.cached ? 'Refresh' : 'Download catalog'}</button></div>
                {m.error && <span className="errtext">{m.error}</span>}
                {list.map(x => (
                  <div key={x.name} className="row listrow">
                    <span style={{ flex: 1 }}><b>{x.name}</b>{x.category && <span className="muted"> · {x.category}</span>}<br /><span className="muted">{x.description}</span></span>
                    {x.installed ? <span className="muted">Installed</span> : !x.supported ? <span className="muted">Unsupported source</span>
                      : <button disabled={!!busy} onClick={() => act(`${m.name}/${x.name}`, { action: 'install', marketplace: m.name, name: x.name })}>{busy === `${m.name}/${x.name}` ? 'Installing…' : 'Install'}</button>}
                  </div>
                ))}
              </div>
            )}
          </div>
        );
      })}
      <form className="row" onSubmit={e => { e.preventDefault(); const v = src.trim(); if (!v) return; act('add', /^[a-z]:\|^\/|^\./i.test(v) && !v.endsWith('.git') ? { action: 'install-local', path: v } : { action: 'add-marketplace', source: v }); setSrc(''); }}>
        <input aria-label="Marketplace or plugin folder" placeholder="owner/repo, https git URL, or a local plugin folder" className="mono" style={{ flex: 1 }} value={src} onChange={e => setSrc(e.target.value)} />
        <button type="submit" disabled={!!busy}>{busy === 'add' ? 'Adding…' : 'Add'}</button>
      </form>
    </section>
  );
}
