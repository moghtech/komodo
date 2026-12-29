// No `@/` imports: `node --test src/lib/paged-rows.test.mjs` loads
// this file directly.

interface SortableColumn {
  id?: string;
  accessorKey?: unknown;
  sortFn?: unknown;
}

function valueAt(row: unknown, path: string): unknown {
  return path
    .split(".")
    .reduce<unknown>(
      (value, key) => (value as Record<string, unknown> | undefined)?.[key],
      row,
    );
}

/**
 * All rows in the order of the table's sort, for a table which draws one
 * page of them: by the column's own `sortFn`, else by its value, or by the
 * row's name when the value is an object (eg. a resource target).
 */
export function sortRows<T extends { name: string }>(
  rows: T[],
  sorting: { id: string; desc: boolean }[],
  columns: (SortableColumn | false | undefined)[],
): T[] {
  const sort = sorting[0];
  if (!sort) return rows;
  const column = columns.find((c) => {
    if (!c) return false;
    const key = typeof c.accessorKey === "string" ? c.accessorKey : undefined;
    // The id the table gives a column without one.
    return (c.id ?? key?.replaceAll(".", "_")) === sort.id;
  });
  if (!column) return rows;
  const { sortFn, accessorKey } = column;
  const text = (row: T) => {
    const value = valueAt(row, String(accessorKey));
    return typeof value === "object" ? row.name : String(value);
  };
  const compare =
    typeof sortFn === "function"
      ? (a: T, b: T) =>
          sortFn({ original: a }, { original: b }, sort.id) as number
      : (a: T, b: T) =>
          text(a).localeCompare(text(b), undefined, { numeric: true });
  const direction = sort.desc ? -1 : 1;
  return [...rows].sort((a, b) => direction * compare(a, b));
}

/** The page to show: the last one when the rows became fewer. */
export function clampPage(page: number, rows: number, pageSize: number) {
  return Math.min(page, Math.max(0, Math.ceil(rows / pageSize) - 1));
}
