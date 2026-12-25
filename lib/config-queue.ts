/**
 * Optimistic config state with rollback-on-failure for serialized saves.
 * Keeps `confirmed` (last server-acknowledged config) separate from `pending`
 * patches so an earlier save's response never clobbers a newer queued patch,
 * and a failed save rolls back cleanly to `confirmed` (plus any other still-pending patches).
 */
export interface PendingPatch<T> {
  id: number;
  patch: Partial<T>;
}

export interface OptimisticConfigState<T> {
  confirmed: T | null;
  pending: PendingPatch<T>[];
  nextId: number;
}

export function createConfigQueue<T>(): OptimisticConfigState<T> {
  return { confirmed: null, pending: [], nextId: 1 };
}

export function effectiveConfig<T>(state: OptimisticConfigState<T>): T | null {
  if (!state.confirmed) return null;
  let out = state.confirmed;
  for (const item of state.pending) out = { ...out, ...item.patch };
  return out;
}

export function applyConfirmed<T>(state: OptimisticConfigState<T>, cfg: T): T {
  state.confirmed = cfg;
  return effectiveConfig(state)!;
}

export function enqueueOptimistic<T>(state: OptimisticConfigState<T>, patch: Partial<T>): { id: number; next: T | null } {
  const id = state.nextId++;
  state.pending.push({ id, patch });
  return { id, next: effectiveConfig(state) };
}

export function resolveOptimistic<T>(state: OptimisticConfigState<T>, id: number, cfg: T): T {
  state.pending = state.pending.filter(item => item.id !== id);
  state.confirmed = cfg;
  return effectiveConfig(state)!;
}

export function rejectOptimistic<T>(state: OptimisticConfigState<T>, id: number): T | null {
  state.pending = state.pending.filter(item => item.id !== id);
  return effectiveConfig(state);
}
