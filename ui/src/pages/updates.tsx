import { useUpdateDetails } from "@/components/updates/details";
import UserAvatar from "@/components/user-avatar";
import { useRead, useSetTitle } from "@/lib/hooks";
import { NOT_NO_OP_QUERY } from "@/lib/utils";
import { UsableResource } from "@/resources";
import ResourceLink from "@/resources/link";
import TargetFilterBar from "@/components/target-filter-bar";
import { operationsOf } from "@/lib/targets";
import { ICONS } from "@/lib/icons";
import {
  StatusBadge,
  fmtDateWithMinutes,
  DataTable,
  LabelledSwitch,
  Page,
  fmtUpperCamelcase,
} from "mogh_ui";
import { ActionIcon, Group, Stack, Text } from "@mantine/core";
import { Types } from "komodo_client";
import { keepPreviousData } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { useSearchParams } from "react-router-dom";

export default function Updates() {
  useSetTitle("Updates");
  const [page, setPage] = useState(0);
  const [params, setParams] = useSearchParams();
  const { open: openDetails } = useUpdateDetails();

  const { type, id, operation, hideNoOp } = {
    type: params.get("type") as UsableResource | null,
    id: params.get("id"),
    operation: params.get("operation") as Types.Operation | null,
    hideNoOp: params.get("hide_no_op") === "true",
  };

  const { data: updates } = useRead(
    "ListUpdates",
    {
      query: {
        "target.type": type ?? undefined,
        "target.id": id ?? undefined,
        operation: operation ?? undefined,
        // Without the runs which found nothing to do, or all of them.
        no_op: hideNoOp ? NOT_NO_OP_QUERY.no_op : undefined,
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
  }, [type, id, operation, hideNoOp]);

  return (
    <Page
      title="Updates"
      icon={ICONS.Update}
      description="View historical updates"
    >
      <Stack>
        {/* QUERY */}
        <TargetFilterBar
          params={params}
          setParams={setParams}
          valueKey="operation"
          valuePlaceholder="Select operation"
          values={operationsOf(type ?? undefined)}
          page={page}
          setPage={setPage}
          hasNextPage={!!updates?.next_page}
        >
          <LabelledSwitch
            label="Hide No-ops"
            checked={hideNoOp}
            onCheckedChange={() => {
              const p = new URLSearchParams(params.toString());
              hideNoOp ? p.delete("hide_no_op") : p.set("hide_no_op", "true");
              setParams(p);
            }}
          />
        </TargetFilterBar>

        <DataTable
          tableKey="updates"
          data={updates?.updates ?? []}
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
              cell: ({ row }) =>
                row.original.target.type === "System" ? (
                  <Group gap="xs" wrap="nowrap">
                    <ICONS.System size="1rem" />
                    <Text>System</Text>
                  </Group>
                ) : (
                  <ResourceLink
                    type={row.original.target.type}
                    id={row.original.target.id}
                  />
                ),
            },
            {
              header: "Operation",
              accessorKey: "operation",
              cell: ({ row }) => {
                const more =
                  row.original.status === Types.UpdateStatus.InProgress
                    ? "in progress"
                    : row.original.status === Types.UpdateStatus.Queued
                      ? "queued"
                      : undefined;
                return (
                  <Group gap="xs" wrap="nowrap">
                    <Text>{fmtUpperCamelcase(row.original.operation)}</Text>
                    {more && <Text c="dimmed">{more}</Text>}
                  </Group>
                );
              },
            },
            {
              header: "Result",
              cell: ({ row }) => {
                const { success, status, no_op } = row.original;
                const [intent, text] =
                  status !== Types.UpdateStatus.Complete
                    ? (["None", "Processing"] as const)
                    : no_op
                      ? // The run found nothing to do.
                        (["None", "No-op"] as const)
                      : success
                        ? (["Good", "Success"] as const)
                        : (["Critical", "Failed"] as const);
                return <StatusBadge intent={intent} text={text} />;
              },
            },
            {
              header: "Start Time",
              accessorFn: ({ start_ts }) =>
                fmtDateWithMinutes(new Date(start_ts)),
            },
            {
              header: "Operator",
              accessorKey: "operator",
              cell: ({ row }) => (
                <UserAvatar userId={row.original.operator} fz="md" />
              ),
            },
          ]}
          onRowClick={(row) => openDetails(row.id)}
        />
      </Stack>
    </Page>
  );
}
