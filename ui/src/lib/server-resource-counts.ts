// How many Stacks, Deployments and Repos each Server has (the Servers
// table's "Resources" column).
//
// No `@/` imports: `node --test src/lib/server-resource-counts.test.mjs`
// loads this file directly.

/** The query key of the counts (not a read: no message prefix hits it). */
export const SERVER_RESOURCE_COUNTS_KEY = ["ServerResourceCounts"];

/** Counts the resources of each server in lists of resource list items. */
export function countByServer(
  lists: { info: { server_id?: string } }[][],
): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const list of lists) {
    for (const { info } of list) {
      if (info.server_id) {
        counts[info.server_id] = (counts[info.server_id] ?? 0) + 1;
      }
    }
  }
  return counts;
}

const COUNT_CHANGING = /^(Create|Copy|Delete|Update)(Stack|Deployment|Repo)$/;

/**
 * Whether an operation can change the counts: a Stack / Deployment /
 * Repo created, copied, deleted or moved (an update of its config), or
 * a Sync run (which does all of these). Deploys and the like don't.
 */
export function changesServerResourceCounts(operation: string) {
  return COUNT_CHANGING.test(operation) || operation === "RunSync";
}
