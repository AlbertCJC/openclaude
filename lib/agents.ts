// Claude Code agent definitions (#78): markdown + YAML frontmatter (name, description, tools, model); the body is the subagent's system prompt.
import { promises as fs } from 'fs';
import path from 'path';
import type { Config } from './config';
import { pluginLayers } from './plugins';
import { list, parseFrontmatter, str } from './skills';

export type AgentDef = { name: string; description?: string; tools: string[]; model?: string; prompt: string; source: 'plugin' | 'project' };

async function scan(dir: string, source: AgentDef['source'], prefix?: string): Promise<AgentDef[]> {
  const out: AgentDef[] = [];
  for (const f of await fs.readdir(dir).catch(() => [])) {
    if (!f.endsWith('.md')) continue;
    const text = await fs.readFile(path.join(dir, f), 'utf8').catch(() => '');
    if (!text) continue;
    const { fm, body } = parseFrontmatter(text);
    const base = str(fm.name) || f.replace(/\.md$/, '');
    out.push({ name: prefix ? `${prefix}:${base}` : base, description: str(fm.description), tools: list(fm.tools), model: str(fm.model), prompt: body.trim(), source });
  }
  return out;
}

/** Agent definitions from enabled plugins plus the project's .claude/agents — trusted workspaces only (#78). */
export async function listAgents(c: Pick<Config, 'workspace' | 'plugins' | 'trustedWorkspaces'>): Promise<AgentDef[]> {
  const out = new Map<string, AgentDef>();
  for (const { dir, prefix } of (await pluginLayers(c)).agents) for (const a of await scan(dir, 'plugin', prefix)) out.set(a.name, a);
  if (c.workspace && c.trustedWorkspaces?.includes(path.resolve(c.workspace)))
    for (const a of await scan(path.join(c.workspace, '.claude', 'agents'), 'project')) out.set(a.name, a);
  return [...out.values()];
}
