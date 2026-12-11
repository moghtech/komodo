// The row selection of the docker tables (containers / images /
// volumes / networks), which their batch executions run on. It is one
// selection per docker type, keyed `${server_id} ${name}`, shared by a
// table and its batch menu: rows picked on one Server (or on one page
// of /containers) stayed picked, unseen, in the next table, whose
// Delete / Destroy / Stop then ran on them too.
//
// No `@/` imports: `node --test src/lib/docker-selection.test.mjs`
// loads this file directly.

/** A docker table row's selection key. */
export function dockerSelectKey(
  serverId: string | undefined,
  name: string | undefined,
) {
  return `${serverId} ${name}`;
}

/**
 * The selected keys which are rows of the table shown (its Server's
 * rows, or the page's): the same array when every selected key is.
 */
export function keepRowSelection(
  selected: string[],
  rowKeys: string[],
): string[] {
  const rows = new Set(rowKeys);
  const kept = selected.filter((key) => rows.has(key));
  return kept.length === selected.length ? selected : kept;
}
