'use client';

import { useEffect, useState } from 'react';
import {
  Check, ChevronDown, ChevronRight, Clock, FileMinus, FilePen, FilePlus2,
  FileText, GitBranch, Globe, LoaderCircle, Terminal, Wrench, X,
} from 'lucide-react';
import {
  type ActivityGroup, type ActivityItem, type ActivityStatus, type TurnActivity,
  formatDuration,
} from '@/lib/activity';

function StatusIcon({ status }: { status: ActivityStatus }) {
  if (status === 'running') return <LoaderCircle size={14} className="spin act-running" aria-label="Running" />;
  if (status === 'pending') return <Clock size={14} className="act-pending" aria-label="Pending" />;
  if (status === 'failed') return <X size={14} className="err" aria-label="Failed" />;
  return <Check size={14} className="ok" aria-label="Completed" />;
}

function GroupIcon({ id }: { id: ActivityGroup['id'] }) {
  if (id === 'git') return <GitBranch size={14} />;
  if (id === 'terminal') return <Terminal size={14} />;
  if (id === 'files') return <FileText size={14} />;
  if (id === 'web') return <Globe size={14} />;
  return <Wrench size={14} />;
}

function ItemIcon({ item }: { item: ActivityItem }) {
  if (item.group === 'git') return <GitBranch size={13} />;
  if (item.group === 'terminal') return <Terminal size={13} />;
  if (item.group === 'web') return <Globe size={13} />;
  if (item.fileOp === 'created') return <FilePlus2 size={13} className="ok" />;
  if (item.fileOp === 'modified') return <FilePen size={13} className="act-pending" />;
  if (item.fileOp === 'deleted') return <FileMinus size={13} className="err" />;
  if (item.group === 'files') return <FileText size={13} />;
  return <Wrench size={13} />;
}

function statusLabel(status: ActivityStatus): string {
  if (status === 'running') return 'Running';
  if (status === 'pending') return 'Pending';
  if (status === 'failed') return 'Failed';
  return 'Completed';
}

export function ActivityPanel({ activity, isLive }: { activity: TurnActivity; isLive: boolean }) {
  const [open, setOpen] = useState(() => isLive || activity.status === 'failed' || activity.status === 'pending');
  const [closedGroups, setClosedGroups] = useState<Record<string, boolean>>({});
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (!isLive) return;
    setOpen(true);
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [isLive]);

  const elapsedMs = activity.startedAt
    ? Math.max(0, (activity.finishedAt ?? (isLive ? now : activity.startedAt)) - activity.startedAt)
    : undefined;
  const durationText = elapsedMs !== undefined ? formatDuration(elapsedMs) : undefined;

  const summaryParts = activity.groups.map(g => `${g.items.length} ${g.id === 'git' ? 'git' : g.id === 'terminal' ? 'cmd' : g.id === 'files' ? 'file' : g.id}`);
  const headerText = isLive
    ? `Working${durationText ? ` · ${durationText}` : ''}`
    : `Worked${durationText ? ` for ${durationText}` : ''}`;

  const toggleGroup = (id: string) => setClosedGroups(prev => ({ ...prev, [id]: !prev[id] }));

  return (
    <section className={`activity-panel ${activity.status}`} aria-label="Agent activity">
      <button type="button" className="activity-head" onClick={() => setOpen(o => !o)} aria-expanded={open}>
        {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
        <StatusIcon status={activity.status} />
        <span className="activity-title">{headerText}</span>
        <span className="muted activity-summary">{summaryParts.join(' · ')}</span>
        {activity.counts.failed > 0 && <span className="activity-badge err">{activity.counts.failed} failed</span>}
        {activity.counts.pending > 0 && <span className="activity-badge warn">{activity.counts.pending} pending</span>}
      </button>

      {open && (
        <div className="activity-body">
          {activity.groups.map(group => {
            const groupOpen = !closedGroups[group.id];
            return (
              <div key={group.id} className="activity-group">
                <button type="button" className="activity-group-head" onClick={() => toggleGroup(group.id)} aria-expanded={groupOpen}>
                  {groupOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                  <GroupIcon id={group.id} />
                  <span>{group.title}</span>
                  <span className="muted">({group.items.length})</span>
                  <span className="activity-spacer" />
                  <StatusIcon status={group.status} />
                </button>

                {groupOpen && (
                  <div className="activity-items">
                    {group.items.map(item => {
                      const itemMs = item.startedAt
                        ? Math.max(0, (item.finishedAt ?? (item.status === 'running' ? now : item.startedAt)) - item.startedAt)
                        : undefined;
                      const hasDetails = Boolean(item.inputText || item.outputText || item.errorText);
                      return (
                        <details key={item.id} className={`activity-item ${item.status}`}>
                          <summary className="activity-item-row">
                            <StatusIcon status={item.status} />
                            <ItemIcon item={item} />
                            <span className="activity-item-label">{item.label}</span>
                            {item.detail && item.detail !== item.label && (
                              <code className="ellipsis activity-item-detail">{item.detail}</code>
                            )}
                            <span className="activity-spacer" />
                            {itemMs !== undefined && <span className="muted activity-item-time">{formatDuration(itemMs)}</span>}
                            <span className={`activity-state ${item.status}`}>{statusLabel(item.status)}</span>
                          </summary>
                          {hasDetails && (
                            <div className="activity-item-details">
                              {item.inputText && (
                                <div className="activity-io">
                                  <div className="muted">Input</div>
                                  <pre>{item.inputText}</pre>
                                </div>
                              )}
                              {item.errorText && (
                                <div className="activity-io err">
                                  <div className="muted">Error</div>
                                  <pre>{item.errorText}</pre>
                                </div>
                              )}
                              {item.outputText && (
                                <div className="activity-io">
                                  <div className="muted">Output</div>
                                  <pre>{item.outputText}</pre>
                                </div>
                              )}
                            </div>
                          )}
                        </details>
                      );
                    })}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}
