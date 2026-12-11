import ResourceDataTable from "@/resources/data-table";
import ResourceLink from "@/resources/link";
import { SortableHeader } from "mogh_ui";
import { Types } from "komodo_client";
import { SwarmComponents } from ".";
import TableTags from "@/components/tags/table";
import { BoxProps } from "@mantine/core";

const SORT_KEYS = ["Name", "State"];

export default function SwarmTable({
  resources,
  onServerSort,
  ...boxProps
}: {
  resources: Types.SwarmListItem[];
  /** When provided, sorting is handled server side,
   * and sort updates are passed to this callback. */
  onServerSort?: (sort: { sort_by?: string; sort_desc?: boolean }) => void;
} & BoxProps) {
  return (
    <ResourceDataTable
      {...boxProps}
      type="Swarm"
      sortKeys={SORT_KEYS}
      onServerSort={onServerSort}
      tableKey="swarm-table"
      resources={resources}
      columns={[
        {
          header: ({ column }) => (
            <SortableHeader column={column} title="Name" />
          ),
          id: "Name",
          accessorKey: "name",
          cell: ({ row }) => <ResourceLink type="Swarm" id={row.original.id} />,
        },
        {
          header: ({ column }) => (
            <SortableHeader column={column} title="State" />
          ),
          id: "State",
          accessorKey: "info.state",
          cell: ({ row }) => <SwarmComponents.State id={row.original.id} />,
        },
        {
          header: "Tags",
          cell: ({ row }) => <TableTags tagIds={row.original.tags} />,
        },
      ]}
    />
  );
}
