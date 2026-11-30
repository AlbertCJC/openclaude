export type Provider = { id: string; name: string; baseURL: string; keyName: string; keysUrl?: string; example: string; local?: boolean };
export const EFFORTS = { low: 'Low', medium: 'Medium', high: 'High', xhigh: 'Extra high', max: 'Max' } as const;
export type Effort = keyof typeof EFFORTS;
export type Cfg = { keys: Record<string, string[]>; custom: Provider[]; model: string; workspace: string; mode: 'ask' | 'auto' | 'plan'; effort: Effort; mcpServers: Record<string, unknown>; hooks: Record<string, unknown[]>; trustedWorkspaces: string[]; allowBash: string[]; search: 'auto' | 'brave' | 'tavily' | 'duckduckgo'; catalog: Provider[]; searchCatalog: Provider[] };
