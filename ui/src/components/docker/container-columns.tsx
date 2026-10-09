import ContainerPorts from "@/components/docker/container-ports";
import DockerResourceLink from "@/components/docker/link";
import { containerStateIntention } from "@/lib/color";
import { fmtContainerState } from "@/lib/formatting";
import ResourceLink from "@/resources/link";
import { ColumnDef } from "@tanstack/react-table";
import { Types } from "komodo_client";
import {
  DataTableFeatures,
  DividedChildren,
  SortableHeader,
  StatusBadge,
} from "mogh_ui";

type ContainerColumn = ColumnDef<
  DataTableFeatures,
  Types.ContainerListItem,
  unknown
>;

/** The lowest host port a container publishes, for sorting by ports. */
function minHostPort(container: Types.ContainerListItem) {
  const ports = (container.ports ?? [])
    .map((port) => port.PublicPort)
    .filter((port): port is number => typeof port === "number");
  return ports.length ? Math.min(...ports) : Number.POSITIVE_INFINITY;
}

/**
 * The columns of a containers table: the Containers page (every
 * server, sorted by Core) and a Server's containers (sorted here). The
 * ids are Core's `ContainerSortBy` values.
 */
export function containerColumns({
  serverId,
  withServer,
  clientSorted,
}: {
  /** The Server of every row, else each row's own `server_id`. */
  serverId?: string;
  /** A Server column, for the rows of several servers. */
  withServer?: boolean;
  /**
   * The table sorts its rows itself: the Ports column then sorts by
   * the lowest host port (Core sorts the Containers page's).
   */
  clientSorted?: boolean;
}): ContainerColumn[] {
  const server = (container: Types.ContainerListItem) =>
    serverId ?? container.server_id ?? "";
  const columns: (ContainerColumn | false | undefined)[] = [
    {
      id: "Name",
      accessorKey: "name",
      header: ({ column }) => <SortableHeader column={column} title="Name" />,
      cell: ({ row }) => (
        <DockerResourceLink
          type="Container"
          serverId={server(row.original)}
          name={row.original.name}
        />
      ),
    },
    withServer && {
      id: "Server",
      accessorKey: "server_id",
      header: ({ column }) => <SortableHeader column={column} title="Server" />,
      cell: ({ row }) => (
        <ResourceLink type="Server" id={server(row.original)} />
      ),
    },
    {
      id: "State",
      accessorKey: "state",
      header: ({ column }) => <SortableHeader column={column} title="State" />,
      cell: ({ row }) => {
        const { state, health } = row.original;
        return (
          <StatusBadge
            text={fmtContainerState(state, health)}
            intent={containerStateIntention(state, health)}
          />
        );
      },
    },
    {
      id: "Image",
      accessorKey: "image",
      header: ({ column }) => <SortableHeader column={column} title="Image" />,
      cell: ({ row }) => (
        <DockerResourceLink
          type="Image"
          serverId={server(row.original)}
          name={row.original.image}
          id={row.original.image_id}
        />
      ),
    },
    {
      id: "Networks",
      accessorKey: "networks.0",
      header: ({ column }) => (
        <SortableHeader column={column} title="Networks" />
      ),
      cell: ({ row }) =>
        (row.original.networks?.length ?? 0) > 0 ? (
          <DividedChildren wrap="nowrap" gap="xs">
            {row.original.networks?.map((network) => (
              <DockerResourceLink
                key={network}
                type="Network"
                serverId={server(row.original)}
                name={network}
              />
            ))}
          </DividedChildren>
        ) : (
          row.original.network_mode && (
            <DockerResourceLink
              type="Network"
              serverId={server(row.original)}
              name={row.original.network_mode}
            />
          )
        ),
    },
    {
      id: "Ports",
      accessorKey: "ports.0",
      sortFn: clientSorted
        ? (a, b) => {
            const pa = minHostPort(a.original);
            const pb = minHostPort(b.original);
            return pa === pb ? 0 : pa > pb ? 1 : -1;
          }
        : undefined,
      header: ({ column }) => <SortableHeader column={column} title="Ports" />,
      cell: ({ row }) => (
        <ContainerPorts
          ports={row.original.ports ?? []}
          serverId={server(row.original)}
        />
      ),
    },
    {
      id: "Volumes",
      accessorKey: "volumes.0",
      header: ({ column }) => (
        <SortableHeader column={column} title="Volumes" />
      ),
      cell: ({ row }) => (
        <DividedChildren wrap="nowrap" gap="xs">
          {row.original.volumes?.map((volume) => (
            <DockerResourceLink
              key={volume}
              type="Volume"
              serverId={server(row.original)}
              name={volume}
            />
          ))}
        </DividedChildren>
      ),
    },
  ];
  return columns.filter((column): column is ContainerColumn => !!column);
}
