import ResourceDataTable from "@/resources/data-table";
import { SortableHeader } from "mogh_ui";
import { Group, BoxProps } from "@mantine/core";
import { Types } from "komodo_client";
import ResourceLink from "@/resources/link";
import { StackComponents } from ".";
import TableTags from "@/components/tags/table";
import FileSource from "@/components/file-source";
import { StackUpdateAvailableBadge } from "./update-available";

const SORT_KEYS = ["Name", "Source", "Host", "State"];

export default function StackTable({
  resources,
  onServerSort,
  ...boxProps
}: {
  resources: Types.StackListItem[];
  /** When provided, sorting is handled server side,
   * and sort updates are passed to this callback. */
  onServerSort?: (sort: { sort_by?: string; sort_desc?: boolean }) => void;
} & BoxProps) {
  return (
    <ResourceDataTable
      {...boxProps}
      type="Stack"
      sortKeys={SORT_KEYS}
      onServerSort={onServerSort}
      tableKey="stack-table"
      resources={resources}
      columns={[
        {
          header: ({ column }) => (
            <SortableHeader column={column} title="Name" />
          ),
          id: "Name",
          accessorKey: "name",
          cell: ({ row }) => {
            return (
              <Group wrap="nowrap">
                <ResourceLink type="Stack" id={row.original.id} />
                <StackUpdateAvailableBadge id={row.original.id} />
              </Group>
            );
          },
        },
        {
          header: ({ column }) => (
            <SortableHeader column={column} title="Source" />
          ),
          id: "Source",
          accessorKey: "info.repo",
          cell: ({ row }) => <FileSource info={row.original.info} />,
        },
        {
          header: ({ column }) => (
            <SortableHeader column={column} title="Host" />
          ),
          id: "Host",
          accessorKey: "info.server_id",
          cell: ({ row }) =>
            row.original.info.swarm_id ? (
              <ResourceLink type="Swarm" id={row.original.info.swarm_id} />
            ) : (
              <ResourceLink type="Server" id={row.original.info.server_id} />
            ),
        },
        {
          id: "State",
          accessorKey: "info.state",
          header: ({ column }) => (
            <SortableHeader column={column} title="State" />
          ),
          cell: ({ row }) => <StackComponents.State id={row.original.id} />,
        },
        {
          header: "Tags",
          cell: ({ row }) => <TableTags tagIds={row.original.tags} />,
        },
      ]}
    />
  );
}
