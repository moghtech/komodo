import { Fragment, ReactNode, useState } from "react";
import { useStack } from ".";
import { usePermissions, useRead } from "@/lib/hooks";
import { Types } from "komodo_client";
import { filterBySplit, SearchInput, Section } from "mogh_ui";
import { DataTable, SortableHeader } from "mogh_ui";
import StackServiceLink from "@/components/stack-service-link";
import { StatusBadge } from "mogh_ui";
import { containerStateIntention, swarmStateIntention } from "@/lib/color";
import { fmtContainerState } from "@/lib/formatting";
import DockerResourceLink from "@/components/docker/link";
import { Group } from "@mantine/core";
import ContainerPorts from "@/components/docker/container-ports";
import { RowSelectionState } from "@tanstack/react-table";
import StackServicesExecutions from "./services-executions";

export default function StackServices({
  id,
  titleOther,
}: {
  id: string;
  titleOther?: ReactNode;
}) {
  const info = useStack(id)?.info;
  const services =
    useRead("ListStackServices", { stack: id }, { refetchInterval: 10_000 })
      .data ?? [];
  const [search, setSearch] = useState("");

  return (
    <Section titleOther={titleOther} mb="md">
      {info?.swarm_id ? (
        <StackServicesSwarm
          stackId={id}
          services={services}
          search={search}
          setSearch={setSearch}
        />
      ) : info?.server_id ? (
        <StackServicesServer
          stackId={id}
          serverId={info.server_id}
          services={services}
          search={search}
          setSearch={setSearch}
        />
      ) : (
        <></>
      )}
    </Section>
  );
}

function StackServicesSwarm({
  stackId,
  services,
  search,
  setSearch,
}: {
  stackId: string;
  services: Types.ListStackServicesResponse;
  search: string;
  setSearch: (search: string) => void;
}) {
  const isUnknown = useStack(stackId)?.info.state === Types.StackState.Unknown;
  const filtered = filterBySplit(services, search, (s) => s.service);
  return (
    <>
      <SearchInput value={search} onSearch={setSearch} />
      <DataTable
        tableKey="StackServices"
        data={filtered}
        columns={[
          {
            accessorKey: "service",
            header: ({ column }) => (
              <SortableHeader column={column} title="Service" />
            ),
            cell: ({ row }) => (
              <StackServiceLink id={stackId} service={row.original.service} />
            ),
          },
          {
            accessorKey: "swarm_service.State",
            header: ({ column }) => (
              <SortableHeader column={column} title="State" />
            ),
            cell: ({ row }) => {
              const state = row.original.swarm_service?.State;
              return (
                <StatusBadge
                  text={state ?? (isUnknown ? "Unknown" : "Down")}
                  intent={
                    state
                      ? swarmStateIntention(state)
                      : isUnknown
                        ? "Unknown"
                        : "Neutral"
                  }
                />
              );
            },
          },
          {
            accessorKey: "swarm_service.Runtime",
            header: ({ column }) => (
              <SortableHeader column={column} title="Runtime" />
            ),
          },
          {
            accessorKey: "swarm_service.Image",
            header: ({ column }) => (
              <SortableHeader column={column} title="Image" />
            ),
            cell: ({ row }) => {
              // It usually returns the image hash after the @, its very long so removed here
              return row.original.swarm_service?.Image?.split("@")?.[0];
            },
          },
          {
            accessorKey: "swarm_service.Replicas",
            header: ({ column }) => (
              <SortableHeader column={column} title="Replicas" />
            ),
          },
        ]}
      />
    </>
  );
}

function StackServicesServer({
  stackId,
  serverId,
  services,
  search,
  setSearch,
}: {
  stackId: string;
  serverId: string;
  services: Types.ListStackServicesResponse;
  search: string;
  setSearch: (search: string) => void;
}) {
  const isUnknown = useStack(stackId)?.info.state === Types.StackState.Unknown;
  const { canExecute } = usePermissions({ type: "Stack", id: stackId });
  // Picked for the Execute menu, kept while a search hides them, as in
  // the docker tables. Taken from the listed services, so a service
  // gone from the compose file is never sent.
  const selectionState = useState<RowSelectionState>({});
  const selected = services
    .filter(({ service }) => selectionState[0][service])
    .map(({ service }) => service);
  const filtered = filterBySplit(services, search, (s) => s.service);
  return (
    <>
      <Group>
        {canExecute && (
          <StackServicesExecutions stackId={stackId} selected={selected} />
        )}
        <SearchInput value={search} onSearch={setSearch} />
      </Group>
      <DataTable
        tableKey="StackServices"
        data={filtered}
        selectOptions={
          canExecute
            ? { selectKey: ({ service }) => service, state: selectionState }
            : undefined
        }
        columns={[
          {
            accessorKey: "service",
            header: ({ column }) => (
              <SortableHeader column={column} title="Service" />
            ),
            cell: ({ row }) => (
              <StackServiceLink id={stackId} service={row.original.service} />
            ),
          },
          {
            accessorKey: "container.state",
            header: ({ column }) => (
              <SortableHeader column={column} title="State" />
            ),
            cell: ({ row }) => {
              const state = row.original.container?.state;
              const health = row.original.container?.health;
              return (
                <StatusBadge
                  text={
                    fmtContainerState(state, health) ??
                    (isUnknown ? "Unknown" : "Down")
                  }
                  intent={
                    state
                      ? containerStateIntention(state, health)
                      : isUnknown
                        ? "Unknown"
                        : "Neutral"
                  }
                />
              );
            },
          },
          {
            accessorKey: "container.image",
            header: ({ column }) => (
              <SortableHeader column={column} title="Image" />
            ),
            cell: ({ row }) =>
              serverId && (
                <DockerResourceLink
                  type="Image"
                  serverId={serverId}
                  name={row.original.container?.image}
                  id={row.original.container?.image_id}
                />
              ),
            // size: 200,
          },
          {
            accessorKey: "container.networks.0",
            header: ({ column }) => (
              <SortableHeader column={column} title="Networks" />
            ),
            cell: ({ row }) =>
              (row.original.container?.networks?.length ?? 0) > 0 ? (
                <Group>
                  {serverId &&
                    row.original.container?.networks?.map((network, i) => (
                      <Fragment key={network}>
                        <DockerResourceLink
                          type="Network"
                          serverId={serverId}
                          name={network}
                        />
                        {i !== row.original.container!.networks!.length - 1 && (
                          <div className="text-muted-foreground">|</div>
                        )}
                      </Fragment>
                    ))}
                </Group>
              ) : (
                serverId &&
                row.original.container?.network_mode && (
                  <DockerResourceLink
                    type="Network"
                    serverId={serverId}
                    name={row.original.container.network_mode}
                  />
                )
              ),
          },
          {
            accessorKey: "container.ports.0",
            header: ({ column }) => (
              <SortableHeader column={column} title="Ports" />
            ),
            cell: ({ row }) => (
              <ContainerPorts
                ports={row.original.container?.ports ?? []}
                serverId={serverId}
              />
            ),
          },
        ]}
      />
    </>
  );
}
