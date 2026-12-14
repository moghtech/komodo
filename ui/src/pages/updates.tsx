import { useUpdateDetails } from "@/components/updates/details";
import UserAvatar from "@/components/user-avatar";
import { useRead, useSetTitle } from "@/lib/hooks";
import { NOT_NO_OP_QUERY } from "@/lib/utils";
import ResourceLink, { SystemTarget } from "@/resources/link";
import TargetFilterBar from "@/components/target-filter-bar";
import { operationsOf, resourceTypeParam } from "@/lib/targets";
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
import { useTranslation } from "react-i18next";

export default function Updates() {
  const { t } = useTranslation(["common", "updates"]);
  useSetTitle(t("updates:title"));
  const [page, setPage] = useState(0);
  const [params, setParams] = useSearchParams();
  const { open: openDetails } = useUpdateDetails();

  const { type, id, operation, hideNoOp } = {
    type: resourceTypeParam(params) ?? null,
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
      title={t("updates:title")}
      icon={ICONS.Update}
      description={t("updates:description")}
    >
      <Stack>
        {/* QUERY */}
        <TargetFilterBar
          params={params}
          setParams={setParams}
          valueKey="operation"
          valuePlaceholder={t("updates:selectOperation")}
          values={operationsOf(type ?? undefined)}
          page={page}
          setPage={setPage}
          hasNextPage={!!updates?.next_page}
        >
          <LabelledSwitch
            label={t("updates:hideNoOps")}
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
              header: t("common:details"),
              cell: () => {
                return (
                  <ActionIcon>
                    <ICONS.Search size="1rem" />
                  </ActionIcon>
                );
              },
            },
            !params.get("id") && {
              header: t("common:resource"),
              cell: ({ row }) =>
                row.original.target.type === "System" ? (
                  <SystemTarget />
                ) : (
                  <ResourceLink
                    type={row.original.target.type}
                    id={row.original.target.id}
                  />
                ),
            },
            {
              header: t("updates:operation"),
              accessorKey: "operation",
              cell: ({ row }) => {
                const more =
                  row.original.status === Types.UpdateStatus.InProgress
                    ? t("updates:inProgress")
                    : row.original.status === Types.UpdateStatus.Queued
                      ? t("updates:queued")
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
              header: t("updates:result"),
              cell: ({ row }) => {
                const { success, status, no_op } = row.original;
                if (status !== Types.UpdateStatus.Complete) {
                  return (
                    <StatusBadge intent="None" text={t("updates:processing")} />
                  );
                }
                // The run found nothing to do.
                if (no_op) {
                  return (
                    <StatusBadge intent="None" text={t("updates:noOpBadge")} />
                  );
                }
                return success ? (
                  <StatusBadge intent="Good" text={t("updates:success")} />
                ) : (
                  <StatusBadge
                    intent="Critical"
                    text={t("updates:failed")}
                  />
                );
              },
            },
            {
              header: t("updates:startTime"),
              accessorFn: ({ start_ts }) =>
                fmtDateWithMinutes(new Date(start_ts)),
            },
            {
              header: t("updates:operator"),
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
