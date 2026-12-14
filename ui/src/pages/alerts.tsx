import { useAlertDetails } from "@/components/alerts/details";
import AlertLevel from "@/components/alerts/level";
import { alertLevelIntention } from "@/lib/color";
import { useRead } from "@/lib/hooks";
import ResourceLink, { SystemTarget } from "@/resources/link";
import TargetFilterBar from "@/components/target-filter-bar";
import { alertTypesOf, resourceTypeParam } from "@/lib/targets";
import { ICONS } from "@/lib/icons";
import { DataTable, fmtDateWithMinutes } from "mogh_ui";
import { LabelledSwitch } from "mogh_ui";
import { Page } from "mogh_ui";
import { StatusBadge } from "mogh_ui";
import { ActionIcon, Stack } from "@mantine/core";
import { Types } from "komodo_client";
import { keepPreviousData } from "@tanstack/react-query";
import { useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { useTranslation } from "react-i18next";

export default function Alerts() {
  const { t } = useTranslation(["common", "alerts"]);
  const [page, setPage] = useState(0);
  const [params, setParams] = useSearchParams();
  const { open: openDetails } = useAlertDetails();

  const { type, id, alertType, open } = useMemo(
    () => ({
      type: resourceTypeParam(params),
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

  return (
    <Page
      title={t("alerts:title")}
      icon={ICONS.Alert}
      description={t("alerts:description")}
    >
      <Stack>
        {/* QUERY */}
        <TargetFilterBar
          params={params}
          setParams={setParams}
          valueKey="alertType"
          valuePlaceholder={t("alerts:selectAlertType")}
          values={alertTypesOf(type)}
          page={page}
          setPage={setPage}
          hasNextPage={!!alerts?.next_page}
        >
          <LabelledSwitch
            label={t("alerts:onlyOpen")}
            checked={!!open}
            onCheckedChange={() => {
              const p = new URLSearchParams(params.toString());
              open ? p.delete("open") : p.set("open", "true");
              setParams(p);
            }}
          />
        </TargetFilterBar>

        <DataTable
          tableKey="alerts"
          data={alerts?.alerts ?? []}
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
              // A System alert (eg. AwsBuilderTerminationFailed, open
              // until an admin closes it) targets no resource.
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
              header: t("alerts:status"),
              cell: ({ row }) => {
                return (
                  <StatusBadge
                    text={row.original.resolved ? t("alerts:resolved") : t("alerts:open")}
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
              header: t("alerts:level"),
              cell: ({ row }) => <AlertLevel level={row.original.level} />,
            },
            {
              header: t("alerts:alertType"),
              accessorKey: "data.type",
            },
            {
              header: t("alerts:time"),
              accessorFn: ({ ts }) => fmtDateWithMinutes(new Date(ts)),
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
