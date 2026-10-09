import ResourceDataTable from "@/resources/data-table";
import ResourceLink from "@/resources/link";
import { SortableHeader } from "mogh_ui";
import { Types } from "komodo_client";
import { useServerResourceCounts } from "./resource-counts";
import { ServerComponents } from "..";
import TableTags from "@/components/tags/table";
import { BoxProps } from "@mantine/core";

const SORT_KEYS = ["Name", "Region", "Version", "State"];

export default function StandardServerTable({
  resources,
  onServerSort,
  ...boxProps
}: {
  resources: Types.ServerListItem[];
  /** When provided, sorting is handled server side,
   * and sort updates are passed to this callback. */
  onServerSort?: (sort: { sort_by?: string; sort_desc?: boolean }) => void;
} & BoxProps) {
  const counts = useServerResourceCounts(
    resources.map((server) => server.id),
  ).data;

  return (
    <ResourceDataTable
      {...boxProps}
      type="Server"
      sortKeys={SORT_KEYS}
      onServerSort={onServerSort}
      tableKey="standard-server-table"
      resources={resources}
      columns={[
        {
          id: "Name",
          accessorKey: "name",
          header: ({ column }) => (
            <SortableHeader column={column} title="Name" />
          ),
          cell: ({ row }) => (
            <ResourceLink type="Server" id={row.original.id} />
          ),
        },
        {
          accessorKey: "id",
          // The resource count is computed on the client: the table
          // is sorted server side, which can't sort by it.
          enableSorting: false,
          header: ({ column }) => (
            <SortableHeader column={column} title="Resources" />
          ),
          cell: ({ row }) => (
            <>{counts ? (counts[row.original.id] ?? 0) : ""}</>
          ),
        },
        {
          id: "Region",
          accessorKey: "info.region",
          header: ({ column }) => (
            <SortableHeader column={column} title="Region" />
          ),
        },
        {
          id: "Version",
          accessorKey: "info.version",
          header: ({ column }) => (
            <SortableHeader column={column} title="Version" />
          ),
          // cell: ({ row }) => <ServerVersion id={row.original.id} />,
        },
        {
          id: "State",
          accessorKey: "info.state",
          header: ({ column }) => (
            <SortableHeader column={column} title="State" />
          ),
          cell: ({ row }) => <ServerComponents.State id={row.original.id} />,
        },
        {
          header: "Tags",
          cell: ({ row }) => <TableTags tagIds={row.original.tags} />,
        },
      ]}
    />
  );
}
