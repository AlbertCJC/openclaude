'use client';
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { Check, ChevronRight } from 'lucide-react';

export type MenuItem =
  | { sep: true }
  | { sep?: false; label: ReactNode; desc?: string; icon?: ReactNode; hint?: string; right?: ReactNode; checked?: boolean; num?: number; disabled?: boolean; onSelect?: () => void; sub?: MenuItem[] | ReactNode };

/** Drop-up menu with optional title, number shortcuts and one level of side panels. Escape/outside click are handled by the caller. */
export function Menu({ title, items, side = 'left', label }: { title?: string; items: MenuItem[]; side?: 'left' | 'right'; label?: string }) {
  const [open, setOpen] = useState<number | null>(null);
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => { panel.current?.querySelector<HTMLButtonElement>('button:not(:disabled)')?.focus(); }, []);
  const pick = (i: number) => {
    const it = items[i];
    if (it.sep || it.disabled) return;
    if (it.sub) setOpen(open === i ? null : i); else it.onSelect?.();
  };
  const onKey = (e: KeyboardEvent) => {
    const btns = [...(panel.current?.querySelectorAll<HTMLButtonElement>(':scope > button:not(:disabled)') ?? [])];
    const at = btns.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); btns[(at + (e.key === 'ArrowDown' ? 1 : btns.length - 1)) % btns.length]?.focus(); return; }
    const i = Number((document.activeElement as HTMLElement)?.dataset.i);
    if (e.key === 'ArrowRight' && !Number.isNaN(i) && !items[i].sep && items[i].sub) { e.preventDefault(); setOpen(i); setTimeout(() => panel.current?.parentElement?.querySelector<HTMLElement>('.menu-sub button, .menu-sub input')?.focus()); return; }
    if (e.key === 'ArrowLeft') { setOpen(null); return; }
    const n = items.findIndex(x => !x.sep && x.num === +e.key);
    if (/^[1-9]$/.test(e.key) && n >= 0) { e.preventDefault(); pick(n); }
  };
  const sub = open === null || items[open].sep ? null : items[open].sub;
  return (
    <div className={`menu ${side}`} onKeyDown={e => {
      if (e.key !== 'ArrowLeft' || open === null || (e.target as HTMLElement).tagName === 'INPUT') return;
      panel.current?.querySelector<HTMLElement>(`[data-i="${open}"]`)?.focus(); setOpen(null);
    }}>
      <div className="menu-panel" role="menu" aria-label={title ?? label} ref={panel} onKeyDown={onKey}>
        {title && <div className="menu-title">{title}</div>}
        <Rows items={items} open={open} onPick={pick} onHover={i => setOpen(i !== null && !items[i].sep && items[i].sub ? i : null)} />
      </div>
      {sub && <div className="menu-panel menu-sub">{Array.isArray(sub) ? <Rows items={sub} /> : sub}</div>}
    </div>
  );
}

function Rows({ items, open, onPick, onHover }: { items: MenuItem[]; open?: number | null; onPick?: (i: number) => void; onHover?: (i: number | null) => void }) {
  return <>{items.map((it, i) => it.sep ? <div key={i} className="menu-sep" role="separator" /> : (
    <button key={i} type="button" data-i={i} role={it.checked !== undefined ? 'menuitemradio' : 'menuitem'} aria-checked={it.checked} aria-haspopup={it.sub ? 'menu' : undefined} aria-expanded={it.sub ? open === i : undefined}
      disabled={it.disabled} className={`menu-row${open === i ? ' on' : ''}`} onMouseEnter={() => onHover?.(i)} onClick={() => (onPick ? onPick(i) : it.onSelect?.())}>
      {it.icon && <span className="menu-icon">{it.icon}</span>}
      <span className="menu-text"><span className="ellipsis">{it.label}</span>{it.desc && <span className="menu-desc">{it.desc}</span>}</span>
      {it.right != null && <span className="menu-hint">{it.right}</span>}
      {it.hint && <span className="menu-hint">{it.hint}</span>}
      {it.checked && <Check size={15} className="menu-check" />}
      {it.num != null && <span className="menu-hint num">{it.num}</span>}
      {it.sub && <ChevronRight size={15} className="menu-hint" />}
    </button>
  ))}</>;
}
