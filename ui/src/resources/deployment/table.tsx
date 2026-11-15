import ResourceDataTable from "@/resources/data-table";
import { fmtDeploymentImage } from "@/lib/docker-image";
import { Types } from "komodo_client";
import { ICONS } from "@/lib/icons";
import { Group, BoxProps } from "@mantine/core";
import TableTags from "@/components/tags/table";
import { SortableHeader } from "mogh_ui";
import { DeploymentComponents } from ".";
import ResourceLink from "@/resources/link";
import { DeploymentUpdateAvailableBadge } from "./update-available";

const SORT_KEYS = ["Name", "Image", "Host", "State"];

export default function DeploymentTable({
  resources,
  onServerSort,
  ...boxProps
}: {
  resources: Types.DeploymentListItem[];
  /** When provided, sorting is handled server side,
   * and sort updates are passed to this callback. */
  onServerSort?: (sort: { sort_by?: string; sort_desc?: boolean }) => void;
} & BoxProps) {
  return (
    <ResourceDataTable
      {...boxProps}
      type="Deployment"
      sortKeys={SORT_KEYS}
      onServerSort={onServerSort}
      tableKey="deployments"
      resources={resources}
      columns={[
        {
          id: "Name",
          accessorKey: "name",
          header: ({ column }) => (
            <SortableHeader column={column} title="Name" />
          ),
          cell: ({ row }) => (
            <Group wrap="nowrap">
              <ResourceLink type="Deployment" id={row.original.id} />
              <DeploymentUpdateAvailableBadge id={row.original.id} />
            </Group>
          ),
        },
        {
          id: "Image",
          accessorKey: "info.image",
          header: ({ column }) => (
            <SortableHeader column={column} title="Image" />
          ),
          cell: ({
            row: {
              original: {
                info: { build_id, image },
              },
            },
          }) => <Image buildId={build_id} image={image} />,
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
          cell: ({ row }) => (
            <DeploymentComponents.State id={row.original.id} />
          ),
        },
        {
          header: "Tags",
          cell: ({ row }) => <TableTags tagIds={row.original.tags} />,
        },
      ]}
    />
  );
}

const Image = ({
  buildId,
  image,
}: {
  buildId: string | undefined;
  image: string;
}) => {
  if (buildId) {
    return <ResourceLink type="Build" id={buildId} />;
  } else {
    const img = fmtDeploymentImage(image, undefined, false);
    if (img) {
      return (
        <Group wrap="nowrap">
          <ICONS.Image size="1rem" />
          {img}
        </Group>
      );
    }
  }
};
