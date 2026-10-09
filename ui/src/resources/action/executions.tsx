import {
  useExecute,
  useInvalidate,
  useIsCancelling,
  useRead,
} from "@/lib/hooks";
import { useAction } from ".";
import { RunWithCancel } from "@/components/runnable";
import { Types } from "komodo_client";
import { EXECUTION_ACTION_STATE_REQUERY_MS } from "@/lib/utils";

export function RunAction({ id }: { id: string }) {
  const invalidate = useInvalidate();
  const running =
    (useRead("GetActionActionState", { action: id }, { refetchInterval: 5_000 })
      .data?.running ?? 0) > 0;
  const { mutateAsync: run, isPending: runPending } = useExecute("RunAction", {
    onSuccess: () =>
      setTimeout(
        () => invalidate(["GetActionActionState"]),
        EXECUTION_ACTION_STATE_REQUERY_MS,
      ),
  });
  const { mutateAsync: cancel, isPending: cancelPending } = useExecute(
    "CancelAction",
    {
      onSuccess: () =>
        setTimeout(
          () => invalidate(["GetActionActionState"]),
          EXECUTION_ACTION_STATE_REQUERY_MS,
        ),
    },
  );
  const action = useAction(id);
  const cancelling = useIsCancelling(
    { type: "Action", id },
    Types.Operation.RunAction,
    Types.Operation.CancelAction,
  );

  if (!action) {
    return null;
  }

  return (
    <RunWithCancel
      name={action.name}
      label="Run Action"
      running={running}
      onRun={() => run({ action: id, args: {} })}
      onCancel={() => cancel({ action: id })}
      runPending={runPending}
      cancelPending={cancelPending || cancelling}
    />
  );
}
