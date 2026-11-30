'use client';
import { useEffect, useState } from 'react';
import type { CtxParts, CtxStats } from '@/lib/context';

const ROWS: { key: keyof CtxParts; label: string; color: string }[] = [
  { key: 'system', label: 'System prompt & skills', color: 'var(--ctx-1)' },
  { key: 'toolDefs', label: 'Tool definitions', color: 'var(--ctx-2)' },
  { key: 'memories', label: 'Memories recalled', color: 'var(--ctx-3)' },
  { key: 'summary', label: 'Earlier summary', color: 'var(--ctx-4)' },
  { key: 'messages', label: 'Messages', color: 'var(--ctx-5)' },
  { key: 'toolOutputs', label: 'Tool calls & results', color: 'var(--ctx-6)' },
];
const k = (n: number) => (n >= 1000 ? `${(n / 1000).toFixed(n >= 10000 ? 0 : 1)}k` : String(n));
const level = (pct: number) => (pct >= 85 ? 'bad' : pct >= 60 ? 'warn' : '');

export function ContextRing({ pct, size = 16 }: { pct: number; size?: number }) {
  const r = (size - 3) / 2, c = 2 * Math.PI * r;
  return (
    <svg className={`ctx-ring ${level(pct)}`} width={size} height={size} viewBox={`0 0 ${size} ${size}`} aria-hidden>
      <circle cx={size / 2} cy={size / 2} r={r} className="ctx-track" />
      <circle cx={size / 2} cy={size / 2} r={r} className="ctx-fill" strokeDasharray={c} strokeDashoffset={c * (1 - Math.min(pct, 100) / 100)} transform={`rotate(-90 ${size / 2} ${size / 2})`} />
    </svg>
  );
}

/** Composer chip + popover showing how full the context window is (like opencode / Claude Desktop). */
export function ContextMeter({ stats, model, chatId, open, onToggle, onCompact, onMemory }: {
  stats: CtxStats; model: string; chatId: string; open: boolean; onToggle: () => void; onCompact: () => void; onMemory: () => void;
}) {
  const pct = Math.round((stats.used / stats.window) * 100);
  const free = Math.max(0, stats.window - stats.used);
  const [summary, setSummary] = useState<string | null>(null);
  const [showSummary, setShowSummary] = useState(false);
  useEffect(() => { setSummary(null); setShowSummary(false); }, [chatId, stats.summaryAt]);
  const toggleSummary = async () => {
    if (!showSummary && summary === null) setSummary((await fetch(`/api/chat?id=${encodeURIComponent(chatId)}`).then(r => r.json())).summary ?? '');
    setShowSummary(s => !s);
  };
  // Real usage (end of reply) doesn't split by part, so scale the estimate's parts to it.
  const est = Object.values(stats.parts).reduce((a, b) => a + b, 0) || 1;
  const scale = stats.used / est;
  return (
    <>
      <button type="button" className={`chip ctx-chip ${level(pct)}`} aria-haspopup="dialog" aria-expanded={open} onClick={onToggle}
        title={`Context: ${stats.used.toLocaleString()} / ${stats.window.toLocaleString()} tokens`}>
        <span role="img" aria-label={`Context ${pct}% used`} className="ctx-icon"><ContextRing pct={pct} />{stats.summarized > 0 && <span className="ctx-dot" />}</span>
        <span>{pct}%</span>
      </button>
      {open && (
        <div className="menu left">
          <div className="menu-panel ctx-panel" role="dialog" aria-label="Context window">
            <div className="ctx-head">
              <b>Context</b><span className="muted ellipsis">{model.split('/').at(-1)}</span>
            </div>
            <div className="ctx-total"><b>{stats.used.toLocaleString()}</b> / {stats.window.toLocaleString()} tokens <span className="muted">({pct}%{stats.real ? '' : ', estimated'})</span></div>
            <div className="ctx-bar" aria-hidden>
              {ROWS.map(r => stats.parts[r.key] > 0 && <span key={r.key} style={{ width: `${(stats.parts[r.key] * scale / stats.window) * 100}%`, background: r.color }} />)}
            </div>
            {ROWS.map(r => (
              <div key={r.key} className="ctx-row"><span className="ctx-sw" style={{ background: r.color }} /><span className="ellipsis">{r.label}</span>
                <span className="muted">{k(Math.round(stats.parts[r.key] * scale))}</span><span className="muted ctx-pct">{Math.round(stats.parts[r.key] * scale / stats.window * 100)}%</span></div>
            ))}
            <div className="ctx-row"><span className="ctx-sw free" /><span>Free</span><span className="muted">{k(free)}</span><span className="muted ctx-pct">{Math.max(0, 100 - pct)}%</span></div>
            <div className="ctx-note muted">Older messages are summarized automatically at 75%. The full transcript stays in this chat.</div>
            {stats.summarized > 0 && (
              <div className="ctx-sum">
                <div className="row"><span className="muted">{stats.summarized} older messages summarized{stats.summaryAt ? ` at ${new Date(stats.summaryAt).toLocaleTimeString()}` : ''}</span><span style={{ flex: 1 }} />
                  <button type="button" className="linkbtn" aria-expanded={showSummary} onClick={toggleSummary}>{showSummary ? 'Hide summary' : 'View summary'}</button></div>
                {showSummary && <pre className="ctx-sumtext">{summary || 'Loading…'}</pre>}
              </div>
            )}
            <div className="ctx-actions">
              <button type="button" className="menu-row" onClick={onCompact}>Compact now</button>
              <button type="button" className="menu-row" onClick={onMemory}>Memory…</button>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
