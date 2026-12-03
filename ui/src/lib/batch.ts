// The batch executions of a resource table (its "Execute" menu): what
// Core asks of the user on each selected resource before a request
// runs on it, so the dialog can tell before the requests are sent.
//
// No `@/` imports: `node --test src/lib/batch.test.mjs` loads this
// file directly.

import type { Types } from "komodo_client";

type Level = `${Types.PermissionLevel}`;

const LEVELS: Level[] = ["None", "Read", "Execute", "Write"];

/**
 * The permission Core asks on a resource for a request of the batch
 * menu: Write for the ones which remove or rewrite it (`Delete<Type>`,
 * and `CommitSync`, which writes the sync's file), Execute for every
 * other: the executions, and the Refresh / Check requests, which go to
 * `/write` but change no config.
 */
export function batchPermissionNeeded(request: string): "Write" | "Execute" {
  return request.startsWith("Delete") || request === "CommitSync"
    ? "Write"
    : "Execute";
}

/**
 * Why Core would refuse a batch request needing `needed` to a user
 * with `level` on the resource (as `GetPermission` answers, an admin's
 * is Write), if so.
 */
export function batchPermissionRefusal(
  level: Level | undefined,
  needed: "Write" | "Execute",
) {
  return LEVELS.indexOf(level ?? "None") < LEVELS.indexOf(needed)
    ? `Needs ${needed} permission on it.`
    : undefined;
}

/** Why a selected resource which Core no longer lists is refused. */
export const BATCH_NOT_FOUND = "Not found: deleted or renamed.";

/**
 * The selected resources (by name) which Core's answer to a list of
 * exactly those (`listed`, its names) lacks: deleted or renamed since
 * they were selected. The selection is kept by name and outlives its
 * rows, which the table can no longer untick, so the dialog refuses
 * them for its Deselect button to drop them, rather than waiting for
 * their preview forever. None until the list answered.
 */
export function batchNotFound(
  selected: string[],
  listed: string[] | undefined,
) {
  if (!listed) return [];
  const found = new Set(listed);
  return selected.filter((name) => !found.has(name));
}

/**
 * The selected resources whose request failed, of
 * `Promise.allSettled` over them: they stay selected after a batch
 * Delete (the others are gone), and the failure toast names them (the
 * one of each request only has Core's error).
 */
export function batchFailed(
  selected: string[],
  results: { status: "fulfilled" | "rejected" }[],
) {
  return selected.filter((_, i) => results[i]?.status === "rejected");
}
