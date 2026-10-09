import {
  useExecute,
  useInvalidate,
  useIsCancelling,
  useRead,
} from "@/lib/hooks";
import { useProcedure } from ".";
import { RunWithCancel } from "@/components/runnable";
import { Types } from "komodo_client";
import { EXECUTION_ACTION_STATE_REQUERY_MS } from "@/lib/utils";

export function RunProcedure({ id }: { id: string }) {
  const invalidate = useInvalidate();
  const running = useRead(
    "GetProcedureActionState",
    { procedure: id },
    { refetchInterval: 5_000 },
  ).data?.running;
  const { mutateAsync: run, isPending: runPending } = useExecute(
    "RunProcedure",
    {
      onSuccess: () =>
        setTimeout(
          () => invalidate(["GetProcedureActionState"]),
          EXECUTION_ACTION_STATE_REQUERY_MS,
        ),
    },
  );
  const { mutateAsync: cancel, isPending: cancelPending } = useExecute(
    "CancelProcedure",
    {
      onSuccess: () =>
        setTimeout(
          () => invalidate(["GetProcedureActionState"]),
          EXECUTION_ACTION_STATE_REQUERY_MS,
        ),
    },
  );
  const procedure = useProcedure(id);
  const cancelling = useIsCancelling(
    { type: "Procedure", id },
    Types.Operation.RunProcedure,
    Types.Operation.CancelProcedure,
  );

  if (!procedure) {
    return null;
  }

  return (
    <RunWithCancel
      name={procedure.name}
      label="Run Procedure"
      running={!!running}
      onRun={() => run({ procedure: id })}
      onCancel={() => cancel({ procedure: id })}
      runPending={runPending}
      cancelPending={cancelPending || cancelling}
    />
  );
}
