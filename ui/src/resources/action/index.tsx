import { NextScheduledRun, runnableSummaryData } from "@/components/runnable";
import { actionStateIntention } from "@/lib/color";
import { useListItem, useRead } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { RequiredResourceComponents } from "..";
import { Types } from "komodo_client";
import { hexColorByIntention, StatusBadge } from "mogh_ui";
import ScheduleErrorBadge from "@/components/schedule-error-badge";
import NewResource from "@/resources/new";
import ActionConfig from "./config";
import ActionTable from "./table";
import ResourceHeader from "../header";
import BatchExecutions from "@/resources/batch-executions";
import { RunAction } from "./executions";

export function useAction(
  id: string | undefined,
  useName?: boolean,
  refetchInterval?: number | false,
) {
  return useListItem("Action", id, useName, refetchInterval);
}

export function useFullAction(id: string) {
  return useRead("GetAction", { action: id }, { refetchInterval: 30_000 }).data;
}

export const ActionComponents: RequiredResourceComponents<
  Types.ActionConfig,
  Types.NoData,
  Types.ActionListItemInfo,
  Types.ActionQuerySpecifics
> = {
  useList: (query, limit, page) =>
    useRead("ListActions", { query, limit, page }).data,
  useListItem: useAction,
  useFull: useFullAction,

  useResourceLinks: () => undefined,

  useDashboardSummaryData: () =>
    runnableSummaryData(
      useRead("GetActionsSummary", {}, { refetchInterval: 10_000 }).data,
    ),

  Description: () => <>Custom scripts using the Komodo client.</>,

  New: () => <NewResource type="Action" />,

  BatchExecutions: () => (
    <BatchExecutions type="Action" executions={[["RunAction", ICONS.Run]]} />
  ),

  Table: ActionTable,

  Icon: ({ id, size = "1rem", noColor }) => {
    const state = useAction(id)?.info.state;
    const color = noColor
      ? undefined
      : state && hexColorByIntention(actionStateIntention(state));
    return <ICONS.Action size={size} color={color} />;
  },

  ResourcePageHeader: ({ id }) => {
    const action = useAction(id) as
      Types.ResourceListItem<Types.ActionListItemInfo> | undefined;
    return (
      <ResourceHeader
        type="Action"
        id={id}
        resource={action}
        intent={actionStateIntention(action?.info.state)}
        icon={({ size }) => <ActionComponents.Icon id={id} size={size} />}
        name={action?.name}
        state={action?.info.state}
      />
    );
  },

  State: ({ id }) => {
    const state = useAction(id)?.info.state;
    return <StatusBadge text={state} intent={actionStateIntention(state)} />;
  },
  Info: {
    Schedule: ({ id }) => (
      <NextScheduledRun nextRun={useAction(id)?.info.next_scheduled_run} />
    ),
    ScheduleErrors: ({ id }) => (
      <ScheduleErrorBadge error={useAction(id)?.info.schedule_error} />
    ),
  },

  Executions: {
    RunAction,
  },

  Config: ActionConfig,

  Page: {},
};
