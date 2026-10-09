import { useRead } from "@/lib/hooks";
import { filterBySplit } from "mogh_ui";
import { ReactNode } from "react";
import { useSwarmDockerSearch } from ".";
import { Section } from "mogh_ui";
import { Badge, Group } from "@mantine/core";
import { DataTable, SortableHeader } from "mogh_ui";
import SwarmResourceLink from "@/components/swarm/link";
import { SearchInput } from "mogh_ui";
import NewSwarmSecretOrConfig from "@/resources/swarm/new/secret-or-config";

/** What the secrets and configs tables show of a list item. */
interface SecretOrConfig {
  ID?: string;
  Name?: string;
  InUse?: boolean;
  CreatedAt?: string;
  UpdatedAt?: string;
  Driver?: string;
  Templating?: string;
}

interface SectionProps {
  id: string;
  titleOther: ReactNode;
}

export function SwarmSecrets(props: SectionProps) {
  const secrets = useRead(
    "ListSwarmSecrets",
    { swarm: props.id },
    { refetchInterval: 10_000 },
  ).data;
  return <SwarmSecretsOrConfigs kind="Secret" items={secrets} {...props} />;
}

export function SwarmConfigs(props: SectionProps) {
  const configs = useRead(
    "ListSwarmConfigs",
    { swarm: props.id },
    { refetchInterval: 10_000 },
  ).data;
  return <SwarmSecretsOrConfigs kind="Config" items={configs} {...props} />;
}

const fmtTime = (time: string | undefined) =>
  time ? new Date(time).toLocaleString() : "Unknown";

/**
 * The secrets or the configs of a Swarm, one table for both kinds (two
 * copies before, which had drifted: the configs printed their dates
 * raw). A secret also shows its driver and templating.
 */
function SwarmSecretsOrConfigs({
  kind,
  items,
  id,
  titleOther,
}: SectionProps & {
  kind: "Secret" | "Config";
  items: SecretOrConfig[] | undefined;
}) {
  const [search, setSearch] = useSwarmDockerSearch();
  const filtered = filterBySplit(
    items ?? [],
    search,
    (item) => item.Name ?? item.ID ?? "Unknown",
  );
  const none = <div className="text-muted-foreground">None</div>;

  return (
    <Section
      titleOther={titleOther}
      actions={
        <Group>
          <NewSwarmSecretOrConfig kind={kind} id={id} />
          <SearchInput value={search} onSearch={setSearch} />
        </Group>
      }
    >
      <DataTable
        tableKey={kind === "Secret" ? "swarm-secrets" : "swarm-configs"}
        data={filtered}
        columns={[
          {
            accessorKey: "Name",
            header: ({ column }) => (
              <SortableHeader column={column} title="Name" />
            ),
            cell: ({ row }) => (
              <SwarmResourceLink
                type={kind}
                swarmId={id}
                resourceId={row.original.Name}
                name={row.original.Name}
                extra={
                  !row.original.InUse && (
                    <Badge variant="filled" color="red">
                      Unused
                    </Badge>
                  )
                }
              />
            ),
          },
          {
            accessorKey: "ID",
            header: ({ column }) => (
              <SortableHeader column={column} title="ID" />
            ),
            cell: ({ row }) => row.original.ID ?? "Unknown",
          },
          kind === "Secret" && {
            accessorKey: "Driver",
            header: ({ column }) => (
              <SortableHeader column={column} title="Driver" />
            ),
            cell: ({ row }) => row.original.Driver ?? none,
          },
          kind === "Secret" && {
            accessorKey: "Templating",
            header: ({ column }) => (
              <SortableHeader column={column} title="Templating" />
            ),
            cell: ({ row }) => row.original.Templating ?? none,
          },
          {
            accessorKey: "UpdatedAt",
            header: ({ column }) => (
              <SortableHeader column={column} title="Updated" />
            ),
            cell: ({ row }) => fmtTime(row.original.UpdatedAt),
          },
          {
            accessorKey: "CreatedAt",
            header: ({ column }) => (
              <SortableHeader column={column} title="Created" />
            ),
            cell: ({ row }) => fmtTime(row.original.CreatedAt),
          },
        ]}
      />
    </Section>
  );
}
