import { useResourceSelectionState } from "@/lib/hooks";
import { UsableResource } from "@/resources";
import { DataTable, DataTableProps } from "mogh_ui";

/** A sort of a resource list, sent to Core (`<Type>SortBy`). */
export interface ServerSort {
  sort_by?: string;
  sort_desc?: boolean;
}

export interface ResourceDataTableProps<
  T extends { name: string },
> extends Omit<
  DataTableProps<T>,
  | "data"
  | "manualSorting"
  | "onSortingStateChange"
  | "selectOptions"
  | "getRowId"
> {
  type: UsableResource;
  resources: T[];
  /** Core's sort keys of the type: the columns with these ids. */
  sortKeys: string[];
  /** Sorted by Core: the table passes the sort here, and never sorts its
   * rows itself (a column's sortFn is not called). */
  onServerSort?: (sort: ServerSort) => void;
}

/**
 * A resource list table (Stacks, Servers, ...): its rows selectable
 * for the batch executions (by name) and sorted by Core. The one copy
 * of the sort / select plumbing of the twelve tables.
 */
export default function ResourceDataTable<T extends { name: string }>({
  type,
  resources,
  sortKeys,
  onServerSort,
  ...tableProps
}: ResourceDataTableProps<T>) {
  const selectionState = useResourceSelectionState(type);
  return (
    <DataTable
      {...tableProps}
      data={resources}
      manualSorting={!!onServerSort}
      onSortingStateChange={
        onServerSort &&
        ((sorting) => {
          const sort = sorting.find((s) => sortKeys.includes(s.id));
          onServerSort(sort ? { sort_by: sort.id, sort_desc: sort.desc } : {});
        })
      }
      selectOptions={{
        selectKey: ({ name }) => name,
        state: selectionState,
      }}
    />
  );
}
