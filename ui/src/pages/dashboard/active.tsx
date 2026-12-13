import {
  actionStateIntention,
  buildStateIntention,
  deploymentStateIntention,
  procedureStateIntention,
  repoStateIntention,
  stackStateIntention,
} from "@/lib/color";
import { useRead } from "@/lib/hooks";
import ResourceLink from "@/resources/link";
import { ICONS } from "@/lib/icons";
import { DataTable, hexColorByIntention, SortableHeader } from "mogh_ui";
import { Section } from "mogh_ui";
import { StatusBadge } from "mogh_ui";
import { Group } from "@mantine/core";
import { Types } from "komodo_client";
import { Circle } from "lucide-react";
import { ReactNode } from "react";
import { useTranslation } from "react-i18next";

export default function DashboardActiveResources() {
  const { t } = useTranslation(["dashboard", "common", "enums"]);
  const active = useRead(
    "ListActiveResources",
    {},
    { refetchInterval: 10_000 },
  ).data;
  const stacks = active?.stacks ?? [];
  const deployments = active?.deployments ?? [];
  const builds = active?.builds ?? [];
  const repos = active?.repos ?? [];
  const procedures = active?.procedures ?? [];
  const actions = active?.actions ?? [];
  const globalAutoUpdates = active?.global_auto_updates ?? [];

  const resources: {
    type: Types.ResourceTarget["type"];
    id: string;
    label?: string;
    state: ReactNode;
  }[] = [
    ...stacks.map((stack) => ({
      type: "Stack" as Types.ResourceTarget["type"],
      id: stack.id,
      state: (
        <StatusBadge
          text={stack.info.state}
          intent={stackStateIntention(
            stack.info.state,
            stack.info.services &&
              !stack.info.services.every(
                (service) => !service.update_available,
              ),
          )}
        />
      ),
    })),
    ...deployments.map((deployment) => ({
      type: "Deployment" as Types.ResourceTarget["type"],
      id: deployment.id,
      state: (
        <StatusBadge
          text={deployment.info.state}
          intent={deploymentStateIntention(
            deployment.info.state,
            deployment.info.update_available,
          )}
        />
      ),
    })),
    ...builds.map((build) => ({
      type: "Build" as Types.ResourceTarget["type"],
      id: build.id,
      state: (
        <StatusBadge
          text={build.info.state}
          intent={buildStateIntention(build.info.state)}
        />
      ),
    })),
    ...repos.map((repo) => ({
      type: "Repo" as Types.ResourceTarget["type"],
      id: repo.id,
      state: (
        <StatusBadge
          text={repo.info.state}
          intent={repoStateIntention(repo.info.state)}
        />
      ),
    })),
    ...procedures.map((procedure) => ({
      type: "Procedure" as Types.ResourceTarget["type"],
      id: procedure.id,
      state: (
        <StatusBadge
          text={procedure.info.state}
          intent={procedureStateIntention(procedure.info.state)}
        />
      ),
    })),
    ...actions.map((action) => ({
      type: "Action" as Types.ResourceTarget["type"],
      id: action.id,
      state: (
        <StatusBadge
          text={action.info.state}
          intent={actionStateIntention(action.info.state)}
        />
      ),
    })),
    ...globalAutoUpdates.map((update) => ({
      type: "System" as Types.ResourceTarget["type"],
      id: update.id,
      label: t("dashboard:globalAutoUpdate"),
      state: (
        <StatusBadge
          text={Types.ActionState.Running}
          intent={actionStateIntention(Types.ActionState.Running)}
        />
      ),
    })),
  ];

  if (resources.length === 0) return null;

  return (
    <Section
      title={t("dashboard:active")}
      mb="xl"
      icon={
        <Circle
          size="1rem"
          stroke={hexColorByIntention("Good")}
          fill={hexColorByIntention("Good")}
        />
      }
    >
      <DataTable
        tableKey="active-resources"
        data={resources}
        columns={[
          {
            accessorKey: "name",
            header: ({ column }) => (
              <SortableHeader column={column} title={t("common:name")} />
            ),
            cell: ({ row }) =>
              row.original.type === "System" ? (
                <Group gap="xs">
                  <ICONS.System size="1rem" />
                  {row.original.label ?? t("common:system")}
                </Group>
              ) : (
                <ResourceLink type={row.original.type} id={row.original.id} />
              ),
          },
          {
            accessorKey: "type",
            header: ({ column }) => (
              <SortableHeader column={column} title={t("common:resource")} />
            ),
            cell: ({ row }) => t(`enums:resources.${row.original.type}`),
          },
          {
            header: t("common:state"),
            cell: ({ row }) => row.original.state,
          },
        ]}
      />
    </Section>
  );
}
