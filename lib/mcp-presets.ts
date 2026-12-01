import type { McpServer } from './mcp';

export type McpPreset = { id: string; label: string; server: McpServer };

// Static presets that prefill the MCP add/edit form. Secrets (tokens, keys) are
// left blank so the user fills them in; nothing is stored until Save.
export const MCP_PRESETS: McpPreset[] = [
  { id: 'filesystem', label: 'Filesystem', server: { command: 'npx', args: ['-y', '@modelcontextprotocol/server-filesystem', '<folder>'] } },
  { id: 'github', label: 'GitHub', server: { url: 'https://api.github.com/mcp', headers: {} } },
  { id: 'fetch', label: 'Fetch', server: { command: 'npx', args: ['-y', '@modelcontextprotocol/server-fetch'] } },
  { id: 'memory', label: 'Memory', server: { command: 'npx', args: ['-y', '@modelcontextprotocol/server-memory'] } },
];
