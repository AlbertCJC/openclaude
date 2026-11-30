// Client-side constants (lib/config pulls in fs, so the UI can only import its types).
export const EFFORTS = { low: 'Low', medium: 'Medium', high: 'High', xhigh: 'Extra high', max: 'Max' } as const;
export type Effort = keyof typeof EFFORTS;
