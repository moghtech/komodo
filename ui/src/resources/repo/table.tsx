import ResourceDataTable from "@/resources/data-table";
import { Types } from "komodo_client";
import { SortableHeader } from "mogh_ui";
import ResourceLink from "@/resources/link";
import { RepoComponents } from ".";
import TableTags from "@/components/tags/table";
import { BoxProps } from "@mantine/core";
import RepoLink from "@/components/repo-link";

const SORT_KEYS = ["Name", "Repo", "Branch", "State"];

export default function RepoTable({
  resources,
  onServerSort,
  ...boxProps
}: {
  resources: Types.RepoListItem[];
  /** When provided, sorting is handled server side,
   * and sort updates are passed to this callback. */
  onServerSort?: (sort: { sort_by?: string; sort_desc?: boolean }) => void;
} & BoxProps) {
  return (
    <ResourceDataTable
      {...boxProps}
      type="Repo"
      sortKeys={SORT_KEYS}
      onServerSort={onServerSort}
      tableKey="repo-table"
      resources={resources}
      columns={[
        {
          header: ({ column }) => (
            <SortableHeader column={column} title="Name" />
          ),
          id: "Name",
          accessorKey: "name",
          cell: ({ row }) => <ResourceLink type="Repo" id={row.original.id} />,
        },
        {
          header: ({ column }) => (
            <SortableHeader column={column} title="Repo" />
          ),
          id: "Repo",
          accessorKey: "info.repo",
          cell: ({ row }) => (
            <RepoLink
              repo={row.original.info.repo}
              link={row.original.info.repo_link}
            />
          ),
        },
        {
          header: ({ column }) => (
            <SortableHeader column={column} title="Branch" />
          ),
          id: "Branch",
          accessorKey: "info.branch",
        },
        {
          header: ({ column }) => (
            <SortableHeader column={column} title="State" />
          ),
          id: "State",
          accessorKey: "info.state",
          cell: ({ row }) => <RepoComponents.State id={row.original.id} />,
        },
        {
          header: "Tags",
          cell: ({ row }) => <TableTags tagIds={row.original.tags} />,
        },
      ]}
    />
  );
}
