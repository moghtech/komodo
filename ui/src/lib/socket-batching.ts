// How Update socket messages turn into refetches. An execution sends a
// message per stage and log line batch, often several per second:
// refetching every matching query on each one (and restarting the
// refetches still in flight, which Core answers anyway) multiplied the
// requests of every open tab by the message count.
//
// No `@/` imports: `node --test src/lib/socket-batching.test.mjs` loads
// this file directly.

import type { QueryClient, QueryKey } from "@tanstack/react-query";

/** The shortest time between two refetches of a query by messages. */
export const SOCKET_INVALIDATE_INTERVAL_MS = 500;

/**
 * Collects the query keys to invalidate (each once) and invalidates
 * them together: the first message of a burst right after it is
 * handled, the rest of the burst in one flush at most every
 * [SOCKET_INVALIDATE_INTERVAL_MS], so the last message is always
 * followed by a refetch. A flush restarts a refetch in flight: that
 * one may have started before the change the message announces.
 * A hidden tab refetches once it is shown again.
 */
export function coalescedInvalidator(
  qc: Pick<QueryClient, "invalidateQueries">,
  intervalMs = SOCKET_INVALIDATE_INTERVAL_MS,
) {
  const pending = new Map<string, QueryKey>();
  let lastFlush = -Infinity;
  let timeout: ReturnType<typeof setTimeout> | undefined;
  const flush = () => {
    timeout = undefined;
    lastFlush = Date.now();
    const keys = [...pending.values()];
    pending.clear();
    // A hidden tab only marks its queries stale: React Query refetches
    // the ones on screen once, when the tab is shown again.
    const hidden = globalThis.document?.visibilityState === "hidden";
    for (const queryKey of keys) {
      qc.invalidateQueries(
        hidden ? { queryKey, refetchType: "none" } : { queryKey },
      );
    }
  };
  return (...keys: QueryKey[]) => {
    for (const key of keys) pending.set(JSON.stringify(key), key);
    if (timeout !== undefined) return;
    // At least a task later: the message's other invalidations join.
    timeout = setTimeout(
      flush,
      Math.max(0, lastFlush + intervalMs - Date.now()),
    );
  };
}

/**
 * Whether a message changes what its Update's list item shows (status,
 * success, version, other data), or is the first one for it. The ones
 * in between bring log lines only, which no list shows. `seen` keeps
 * the Updates in progress.
 */
export function updateListItemChanged(
  seen: Map<string, string>,
  update: {
    id: string;
    status: string;
    success: boolean;
    version?: unknown;
    other_data?: string;
  },
) {
  const shown = JSON.stringify([
    update.status,
    update.success,
    update.version,
    update.other_data,
  ]);
  const changed = seen.get(update.id) !== shown;
  if (update.status === "Complete") {
    seen.delete(update.id);
  } else {
    seen.set(update.id, shown);
  }
  return changed;
}
