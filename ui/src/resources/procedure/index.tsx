import { NextScheduledRun, runnableSummaryData } from "@/components/runnable";
import { procedureStateIntention } from "@/lib/color";
import { useListItem, useRead } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { RequiredResourceComponents } from "..";
import { Types } from "komodo_client";
import { StatusBadge } from "mogh_ui";
import ProcedureTable from "./table";
import NewResource from "@/resources/new";
import ProcedureConfig from "./config";
import { RunProcedure } from "./executions";
import ResourceHeader from "../header";
import BatchExecutions from "@/resources/batch-executions";
import ScheduleErrorBadge from "@/components/schedule-error-badge";
import { hexColorByIntention } from "mogh_ui";

export function useProcedure(
  id: string | undefined,
  useName?: boolean,
  refetchInterval?: number | false,
) {
  return useListItem("Procedure", id, useName, refetchInterval);
}

export function useFullProcedure(id: string) {
  return useRead("GetProcedure", { procedure: id }, { refetchInterval: 30_000 })
    .data;
}

export const ProcedureComponents: RequiredResourceComponents<
  Types.ProcedureConfig,
  undefined,
  Types.ProcedureListItemInfo,
  Types.ProcedureQuerySpecifics
> = {
  useList: (query, limit, page) =>
    useRead("ListProcedures", { query, limit, page }).data,
  useListItem: useProcedure,
  useFull: useFullProcedure,

  useResourceLinks: () => undefined,

  useDashboardSummaryData: () =>
    runnableSummaryData(
      useRead("GetProceduresSummary", {}, { refetchInterval: 10_000 }).data,
    ),

  Description: () => <>Orchestrate multiple Komodo executions.</>,

  New: () => <NewResource type="Procedure" />,

  BatchExecutions: () => (
    <BatchExecutions
      type="Procedure"
      executions={[["RunProcedure", ICONS.Run]]}
    />
  ),

  Table: ProcedureTable,

  Icon: ({ id, size = "1rem", noColor }) => {
    const state = useProcedure(id)?.info.state;
    const color = noColor
      ? undefined
      : state && hexColorByIntention(procedureStateIntention(state));
    return <ICONS.Procedure size={size} color={color} />;
  },

  ResourcePageHeader: ({ id }) => {
    const procedure = useProcedure(id);
    return (
      <ResourceHeader
        type="Procedure"
        id={id}
        resource={procedure}
        intent={procedureStateIntention(procedure?.info.state)}
        icon={ICONS.Procedure}
        name={procedure?.name}
        state={procedure?.info.state}
        status={`${procedure?.info.stages} Stage${procedure?.info.stages === 1 ? "" : "s"}`}
      />
    );
  },

  State: ({ id }) => {
    const state = useProcedure(id)?.info.state;
    return <StatusBadge text={state} intent={procedureStateIntention(state)} />;
  },
  Info: {
    Schedule: ({ id }) => (
      <NextScheduledRun nextRun={useProcedure(id)?.info.next_scheduled_run} />
    ),
    ScheduleErrors: ({ id }) => (
      <ScheduleErrorBadge error={useProcedure(id)?.info.schedule_error} />
    ),
  },

  Executions: {
    RunProcedure,
  },

  Config: ProcedureConfig,

  Page: {},
};
