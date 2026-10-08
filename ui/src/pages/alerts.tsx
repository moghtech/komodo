import { useAlertDetails } from "@/components/alerts/details";
import AlertLevel from "@/components/alerts/level";
import ResourceTypeSelector from "@/components/resource-type-selector";
import { alertLevelIntention } from "@/lib/color";
import { fmtUpperCamelcase } from "mogh_ui";
import { useRead } from "@/lib/hooks";
import { UsableResource } from "@/resources";
import ResourceLink from "@/resources/link";
import ResourceSelector from "@/resources/selector";
import { ICONS } from "@/lib/icons";
import { DataTable } from "mogh_ui";
import { LabelledSwitch } from "mogh_ui";
import { Page } from "mogh_ui";
import { StatusBadge } from "mogh_ui";
import { ActionIcon, Group, Pagination, Select, Stack } from "@mantine/core";
import { Types } from "komodo_client";
import { keepPreviousData } from "@tanstack/react-query";
import { useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router-dom";

const ALERT_TYPES_BY_RESOURCE: { [key: string]: Types.AlertData["type"][] } = {
  Server: ["ServerUnreachable", "ServerCpu", "ServerMem", "ServerDisk"],
  Swarm: ["SwarmUnhealthy"],
  Stack: [
    "StackStateChange",
    "StackUnhealthy",
    "StackImageUpdateAvailable",
    "StackAutoUpdated",
  ],
  Deployment: [
    "ContainerStateChange",
    "ContainerUnhealthy",
    "DeploymentImageUpdateAvailable",
    "DeploymentAutoUpdated",
  ],
  Build: ["BuildFailed"],
  Repo: ["RepoBuildFailed"],
  ResourceSync: ["ResourceSyncPendingUpdates"],
};

const FALLBACK_ALERT_TYPES = [
  ...Object.values(ALERT_TYPES_BY_RESOURCE).flat(),
  "AwsBuilderTerminationFailed",
];

export default function Alerts() {
  const [page, setPage] = useState(0);
  const [params, setParams] = useSearchParams();
  const { open: openDetails } = useAlertDetails();

  const { type, id, alertType, open } = useMemo(
    () => ({
      type: (params.get("type") as UsableResource) ?? undefined,
      id: params.get("id") ?? undefined,
      alertType:
        (params.get("alertType") as Types.AlertData["type"]) ?? undefined,
      open: params.get("open") === "true" || undefined,
    }),
    [params],
  );

  const { data: alerts } = useRead(
    "ListAlerts",
    {
      query: {
        "target.type": type,
        "target.id": id,
        "data.type": alertType,
        // Only open ones, or all of them.
        resolved: open ? false : undefined,
      },
      page,
    },
    // Keep the previous rows visible while fetching after a
    // query key change (page / filters) to prevent table flashing.
    { placeholderData: keepPreviousData },
  );

  // Back to the first page whenever a filter changes, otherwise
  // the query can point past the last page and come back empty.
  useEffect(() => {
    setPage(0);
  }, [type, id, alertType, open]);

  const alertTypes: string[] = type
    ? (ALERT_TYPES_BY_RESOURCE[type] ?? FALLBACK_ALERT_TYPES)
    : FALLBACK_ALERT_TYPES;

  return (
    <Page
      title="Alerts"
      icon={ICONS.Alert}
      description="View historical alerts"
    >
      <Stack>
        {/* QUERY */}
        <Group>
          {/* RESOURCE TYPE */}
          <ResourceTypeSelector
            value={type}
            onChange={(type) => {
              const p = new URLSearchParams(params.toString());
              if (type) {
                p.set("type", type);
              } else {
                p.delete("type");
              }
              p.delete("id");
              // The alert types depend on the resource type.
              p.delete("alertType");
              setParams(p);
            }}
          />

          {/* RESOURCE ID */}
          {type && (
            <ResourceSelector
              type={type}
              selected={id ?? undefined}
              onSelect={(id) => {
                const p = new URLSearchParams(params.toString());
                id === "" ? p.delete("id") : p.set("id", id);
                setParams(p);
              }}
              targetProps={{ w: { base: "100%", xs: 250 } }}
            />
          )}

          {/* ALERT TYPE */}
          <Select
            value={alertType ?? null}
            placeholder="Select alert type"
            onChange={(type) => {
              const p = new URLSearchParams(params.toString());
              if (type) {
                p.set("alertType", type);
              } else {
                p.delete("alertType");
              }
              setParams(p);
            }}
            data={alertTypes.map((value) => ({
              value,
              label: fmtUpperCamelcase(value),
            }))}
            w={{ base: "100%", xs: 250 }}
            searchable
            clearable
          />

          <LabelledSwitch
            label="Only Open"
            checked={!!open}
            onCheckedChange={() => {
              const p = new URLSearchParams(params.toString());
              open ? p.delete("open") : p.set("open", "true");
              setParams(p);
            }}
          />

          {/* RESET */}
          <ActionIcon
            onClick={() => setParams({})}
            variant="filled"
            color="red"
            disabled={!params.size}
          >
            <ICONS.Clear size="1rem" />
          </ActionIcon>

          {/* PAGINATION */}
          <Pagination.Root
            total={alerts?.next_page ? page + 2 : page + 1}
            value={page + 1}
            onChange={(page) => setPage(page - 1)}
          >
            <Group gap="0.2rem" justify="center">
              <Pagination.First />
              <Pagination.Previous />
              <Pagination.Items />
              <Pagination.Next />
            </Group>
          </Pagination.Root>
        </Group>

        <DataTable
          tableKey="alerts"
          data={alerts?.alerts ?? []}
          columns={[
            {
              header: "Details",
              cell: () => {
                return (
                  <ActionIcon>
                    <ICONS.Search size="1rem" />
                  </ActionIcon>
                );
              },
            },
            !params.get("id") && {
              header: "Resource",
              cell: ({ row }) => {
                const type = row.original.target.type as UsableResource;
                return <ResourceLink type={type} id={row.original.target.id} />;
              },
            },
            {
              header: "Status",
              cell: ({ row }) => {
                return (
                  <StatusBadge
                    text={row.original.resolved ? "RESOLVED" : "OPEN"}
                    intent={
                      row.original.resolved
                        ? "Good"
                        : alertLevelIntention(row.original.level)
                    }
                  />
                );
              },
            },
            {
              header: "Level",
              cell: ({ row }) => <AlertLevel level={row.original.level} />,
            },
            {
              header: "Alert Type",
              accessorKey: "data.type",
            },
          ]}
          onRowClick={(row) => {
            const alertId = row._id?.$oid;
            if (alertId) openDetails(alertId);
          }}
        />
      </Stack>
    </Page>
  );
}
