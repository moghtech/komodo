import { clampPage, sortRows } from "@/lib/paged-rows";
import { Group, Pagination, Stack, Text } from "@mantine/core";
import { DataTable, DataTableProps } from "mogh_ui";
import { useEffect, useMemo, useState } from "react";

const PAGE_SIZE = 50;

/**
 * A `DataTable` whose rows are all loaded already, but drawn a page at
 * a time: thousands of rows with inputs freeze the browser. Sorts all the
 * rows, not only those of the page.
 */
export default function PagedDataTable<T extends { name: string }>({
  data,
  resetKey,
  ...props
}: DataTableProps<T> & {
  /** Back to the first page when this changes (eg. the search). */
  resetKey?: string;
}) {
  const [_page, setPage] = useState(0);
  const [sorting, setSorting] = useState<{ id: string; desc: boolean }[]>([]);
  useEffect(() => setPage(0), [resetKey]);

  const { columns } = props;
  const sorted = useMemo(
    () => sortRows(data, sorting, columns as Parameters<typeof sortRows>[2]),
    [data, sorting, columns],
  );
  const page = clampPage(_page, sorted.length, PAGE_SIZE);
  const start = page * PAGE_SIZE;
  const rows = sorted.slice(start, start + PAGE_SIZE);

  return (
    <Stack gap="sm">
      {sorted.length > PAGE_SIZE && (
        <Group>
          <Pagination
            total={Math.ceil(sorted.length / PAGE_SIZE)}
            value={page + 1}
            onChange={(page) => setPage(page - 1)}
          />
          <Text c="dimmed" fz="sm">
            {start + 1}-{start + rows.length} of {sorted.length}
          </Text>
        </Group>
      )}
      <DataTable
        {...props}
        data={rows}
        manualSorting
        onSortingStateChange={setSorting}
      />
    </Stack>
  );
}
