export type ActivityStatus = 'running' | 'pending' | 'completed' | 'failed';
export type ActivityGroupId = 'git' | 'terminal' | 'files' | 'web' | 'other';
export type FileOp = 'created' | 'modified' | 'deleted' | 'read';

export type ToolTiming = {
  startedAt: number;
  finishedAt?: number;
};

export type TurnTiming = {
  startedAt?: number;
  finishedAt?: number;
};

export type ActivityItem = {
  id: string;
  toolName: string;
  group: ActivityGroupId;
  status: ActivityStatus;
  label: string;
  detail?: string;
  fileOp?: FileOp;
  inputText?: string;
  outputText?: string;
  errorText?: string;
  startedAt?: number;
  finishedAt?: number;
};

export type ActivityGroup = {
  id: ActivityGroupId;
  title: string;
  items: ActivityItem[];
  status: ActivityStatus;
};

export type TurnActivity = {
  groups: ActivityGroup[];
  items: ActivityItem[];
  status: ActivityStatus;
  startedAt?: number;
  finishedAt?: number;
  counts: Record<ActivityStatus, number>;
};

type RawToolPart = {
  type?: string;
  toolCallId?: string;
  state?: string;
  input?: Record<string, unknown>;
  output?: unknown;
  errorText?: string;
  approval?: { id?: string; approved?: boolean; isAutomatic?: boolean };
};

const GROUP_META: { id: ActivityGroupId; title: string }[] = [
  { id: 'git', title: 'Git operations' },
  { id: 'terminal', title: 'Ran commands' },
  { id: 'files', title: 'File operations' },
  { id: 'web', title: 'Web & research' },
  { id: 'other', title: 'Agent & MCP tools' },
];

const IGNORED_TOOLS = new Set(['todo_write', 'ask_user', 'exit_plan_mode', 'create_artifact']);

export function mapToolState(state?: string, approval?: { isAutomatic?: boolean }, isLive = true): ActivityStatus {
  if (state === 'output-available') return 'completed';
  if (state === 'output-error' || state === 'output-denied') return 'failed';
  if (state === 'approval-requested' && !approval?.isAutomatic) return isLive ? 'pending' : 'failed';
  return isLive ? 'running' : 'failed';
}

function aggregateStatus(statuses: ActivityStatus[]): ActivityStatus {
  if (statuses.includes('running')) return 'running';
  if (statuses.includes('pending')) return 'pending';
  if (statuses.includes('failed')) return 'failed';
  return 'completed';
}

function shortPath(p: unknown): string {
  const s = typeof p === 'string' ? p.trim() : '';
  if (!s) return '';
  const norm = s.replace(/\\/g, '/');
  const parts = norm.split('/').filter(Boolean);
  return parts.length > 3 ? `…/${parts.slice(-3).join('/')}` : norm;
}

function formatText(v: unknown): string | undefined {
  if (v === undefined || v === null) return undefined;
  if (typeof v === 'string') return v;
  try {
    return JSON.stringify(v, null, 2);
  } catch {
    return String(v);
  }
}

function classifyGitCommand(cmd: string): { label: string; fileOp?: FileOp } {
  const sub = /^\s*git\s+(?:-C\s+\S+\s+)?([a-z-]+)/i.exec(cmd)?.[1]?.toLowerCase() ?? '';
  switch (sub) {
    case 'status': return { label: 'Checked git status' };
    case 'diff': return { label: 'Inspected git diff' };
    case 'log': return { label: 'Viewed git log' };
    case 'branch': return { label: 'Managed git branches' };
    case 'checkout':
    case 'switch':
      return { label: /\s-[bc]\s/.test(cmd) ? 'Created & switched git branch' : 'Switched git branch' };
    case 'add': return { label: 'Staged git changes' };
    case 'commit': return { label: 'Committed git changes' };
    case 'push': return { label: 'Pushed to remote' };
    case 'pull': return { label: 'Pulled from remote' };
    case 'fetch': return { label: 'Fetched from remote' };
    case 'rm': return { label: 'Removed files in git', fileOp: 'deleted' };
    default: return { label: sub ? `Ran git ${sub}` : 'Ran git command' };
  }
}

function classifyDeleteCommand(cmd: string): boolean {
  return /(?:^|\s|;|&)(?:rm|del|erase|rmdir|Remove-Item)\s+/i.test(cmd);
}

function classifyTool(name: string, input: Record<string, unknown> = {}): {
  group: ActivityGroupId;
  label: string;
  detail?: string;
  fileOp?: FileOp;
} {
  if (name === 'bash') {
    const cmd = typeof input.command === 'string' ? input.command.trim() : '';
    if (/^\s*git(?:\s|$)/i.test(cmd)) {
      const git = classifyGitCommand(cmd);
      return { group: 'git', label: git.label, detail: cmd, fileOp: git.fileOp };
    }
    if (cmd && classifyDeleteCommand(cmd)) {
      return { group: 'terminal', label: 'Deleted via command', detail: cmd, fileOp: 'deleted' };
    }
    return { group: 'terminal', label: cmd ? `Ran ${cmd.split(/\s+/)[0]}` : 'Ran shell command', detail: cmd || undefined };
  }
  if (name === 'bash_output') {
    return { group: 'terminal', label: 'Read background job output', detail: typeof input.id === 'string' ? `job ${input.id}` : undefined };
  }
  if (name === 'kill_job') {
    return { group: 'terminal', label: 'Stopped background job', detail: typeof input.id === 'string' ? `job ${input.id}` : undefined };
  }
  if (name === 'diagnostics') {
    return { group: 'terminal', label: 'Ran project diagnostics' };
  }
  if (name === 'write_file') {
    const p = shortPath(input.path ?? input.filePath ?? input.file);
    return { group: 'files', label: p ? `Created ${p}` : 'Created file', detail: p || undefined, fileOp: 'created' };
  }
  if (name === 'edit_file' || name === 'notebook_edit') {
    const p = shortPath(input.path ?? input.filePath ?? input.file);
    return { group: 'files', label: p ? `Modified ${p}` : 'Modified file', detail: p || undefined, fileOp: 'modified' };
  }
  if (name === 'read_file') {
    const p = shortPath(input.path ?? input.filePath ?? input.file);
    return { group: 'files', label: p ? `Read ${p}` : 'Read file', detail: p || undefined, fileOp: 'read' };
  }
  if (name === 'list_files') {
    const p = shortPath(input.path ?? input.dir);
    return { group: 'files', label: p ? `Listed ${p}` : 'Listed workspace files', detail: p || undefined, fileOp: 'read' };
  }
  if (name === 'grep') {
    const pat = typeof input.pattern === 'string' ? input.pattern : '';
    const p = shortPath(input.path);
    return { group: 'files', label: pat ? `Searched "${pat}"` : 'Searched files', detail: p || undefined, fileOp: 'read' };
  }
  if (name === 'web_search') {
    const q = typeof input.query === 'string' ? input.query : '';
    return { group: 'web', label: q ? `Searched web: ${q}` : 'Searched web', detail: q || undefined };
  }
  if (name === 'web_fetch') {
    const u = typeof input.url === 'string' ? input.url : '';
    return { group: 'web', label: 'Fetched web page', detail: u || undefined };
  }
  if (name === 'task') {
    return { group: 'other', label: 'Ran research subagent', detail: typeof input.description === 'string' ? input.description : undefined };
  }
  if (name === 'skill') {
    return { group: 'other', label: `Loaded skill ${typeof input.name === 'string' ? input.name : ''}`.trim() };
  }
  if (name === 'read_output') {
    return { group: 'other', label: 'Read stashed tool output' };
  }
  if (name.startsWith('memory_')) {
    return { group: 'other', label: name === 'memory_save' ? 'Saved to memory' : 'Searched memory' };
  }
  if (name.startsWith('schedule_')) {
    return { group: 'other', label: name.replace('schedule_', 'Schedule: ') };
  }
  return { group: 'other', label: name.replace(/^mcp__/, 'MCP: ') };
}

export function deriveTurnActivity(
  parts: unknown[],
  timing?: TurnTiming,
  toolTimings?: Record<string, ToolTiming>,
  isLive = false,
): TurnActivity | null {
  const items: ActivityItem[] = [];
  for (let i = 0; i < parts.length; i++) {
    const p = parts[i] as RawToolPart;
    if (!p || typeof p.type !== 'string' || !p.type.startsWith('tool-')) continue;
    const toolName = p.type.slice(5);
    if (IGNORED_TOOLS.has(toolName)) continue;
    const id = p.toolCallId ?? `${toolName}-${i}`;
    const info = classifyTool(toolName, p.input ?? {});
    const status = mapToolState(p.state, p.approval, isLive);
    const errorText = p.errorText ?? (p.state === 'output-denied' ? 'Denied by user or policy' : status === 'failed' && !p.state?.startsWith('output-') ? 'Stopped before completion' : undefined);
    const t = toolTimings?.[id];
    items.push({
      id,
      toolName,
      group: info.group,
      status,
      label: info.label,
      detail: info.detail,
      fileOp: info.fileOp,
      inputText: toolName === 'bash' && typeof p.input?.command === 'string' ? p.input.command : formatText(p.input),
      outputText: formatText(p.output),
      errorText,
      startedAt: t?.startedAt,
      finishedAt: t?.finishedAt,
    });
  }
  if (items.length === 0) return null;

  const byGroup = new Map<ActivityGroupId, ActivityItem[]>();
  for (const item of items) {
    const list = byGroup.get(item.group) ?? [];
    list.push(item);
    byGroup.set(item.group, list);
  }

  const groups: ActivityGroup[] = [];
  for (const meta of GROUP_META) {
    const groupItems = byGroup.get(meta.id);
    if (!groupItems?.length) continue;
    groups.push({
      id: meta.id,
      title: meta.title,
      items: groupItems,
      status: aggregateStatus(groupItems.map(x => x.status)),
    });
  }

  const counts: Record<ActivityStatus, number> = { running: 0, pending: 0, completed: 0, failed: 0 };
  for (const item of items) counts[item.status]++;

  return {
    groups,
    items,
    status: aggregateStatus(items.map(x => x.status)),
    startedAt: timing?.startedAt,
    finishedAt: timing?.finishedAt,
    counts,
  };
}

export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return '0s';
  if (ms < 1000) return '<1s';
  const totalSec = Math.round(ms / 1000);
  if (totalSec < 60) return `${totalSec}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  if (mins < 60) return secs > 0 ? `${mins}m ${secs}s` : `${mins}m`;
  const hrs = Math.floor(mins / 60);
  const remMins = mins % 60;
  return remMins > 0 ? `${hrs}h ${remMins}m` : `${hrs}h`;
}
