import ResourceDataTable from "@/resources/data-table";
import { SortableHeader } from "mogh_ui";
import { Types } from "komodo_client";
import ResourceLink from "@/resources/link";
import { ProcedureComponents } from ".";
import TableTags from "@/components/tags/table";
import { BoxProps } from "@mantine/core";

const SORT_KEYS = ["Name", "State", "NextRun"];

export default function ProcedureTable({
  resources,
  onServerSort,
  ...boxProps
}: {
  resources: Types.ProcedureListItem[];
  /** When provided, sorting is handled server side,
   * and sort updates are passed to this callback. */
  onServerSort?: (sort: { sort_by?: string; sort_desc?: boolean }) => void;
} & BoxProps) {
  return (
    <ResourceDataTable
      {...boxProps}
      type="Procedure"
      sortKeys={SORT_KEYS}
      onServerSort={onServerSort}
      tableKey="procedures"
      resources={resources}
      columns={[
        {
          id: "Name",
          accessorKey: "name",
          header: ({ column }) => (
            <SortableHeader column={column} title="Name" />
          ),
          cell: ({ row }) => (
            <ResourceLink type="Procedure" id={row.original.id} />
          ),
        },
        {
          id: "State",
          accessorKey: "info.state",
          header: ({ column }) => (
            <SortableHeader column={column} title="State" />
          ),
          cell: ({ row }) => <ProcedureComponents.State id={row.original.id} />,
        },
        {
          id: "NextRun",
          accessorKey: "info.next_scheduled_run",
          header: ({ column }) => (
            <SortableHeader column={column} title="Next Run" />
          ),
          cell: ({ row }) =>
            row.original.info.next_scheduled_run
              ? new Date(row.original.info.next_scheduled_run).toLocaleString()
              : "Not Scheduled",
        },
        {
          header: "Tags",
          cell: ({ row }) => <TableTags tagIds={row.original.tags} />,
        },
      ]}
    />
  );
}
