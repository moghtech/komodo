import { serviceContainerActions } from "@/lib/stack-actions";
import {
  useExecute,
  useInvalidateActionStateAfter,
  useIsCancelling,
  useRead,
} from "@/lib/hooks";
import { Types } from "komodo_client";
import { useStack } from ".";
import { ConfirmButton } from "mogh_ui";
import { ICONS } from "@/lib/icons";
import ConfirmModalWithDisable from "@/components/confirm-modal-with-disable";
import { stackIsUp } from "@/lib/utils";

export const DeployStack = ({
  id,
  service,
}: {
  id: string;
  service?: string;
}) => {
  const stack = useStack(id);
  const state = stack?.info.state;
  const { mutateAsync: deploy, isPending } = useExecute(
    "DeployStack",
    useInvalidateActionStateAfter("GetStackActionState"),
  );
  const { mutate: cancel, isPending: cancelPending } = useExecute(
    "CancelStackDeploy",
    useInvalidateActionStateAfter("GetStackActionState"),
  );
  const deploying = useRead(
    "GetStackActionState",
    { stack: id },
    { refetchInterval: 5_000 },
  ).data?.deploying;
  // The whole Stack, or some of its services, deploys.
  const cancelling = useIsCancelling(
    { type: "Stack", id },
    [Types.Operation.DeployStack, Types.Operation.DeployStackService],
    Types.Operation.CancelStackDeploy,
  );
  const services = useRead("ListStackServices", { stack: id }).data;
  const container_state =
    (service
      ? services?.find((s) => s.service === service)?.container?.state
      : undefined) ?? Types.ContainerStateStatusEnum.Empty;

  // Swarm mode only deploys the whole Stack.
  if (
    !stack ||
    state === Types.StackState.Unknown ||
    (service !== undefined && !!stack.info.swarm_id)
  ) {
    return null;
  }

  // The deploy in progress is the Stack's, also on a service's page.
  if (deploying) {
    return (
      <ConfirmButton
        variant="filled"
        color="red"
        icon={<ICONS.Cancel size="1rem" />}
        onClick={() => cancel({ stack: id })}
        loading={cancelPending || cancelling}
      >
        Cancel Deploy
      </ConfirmButton>
    );
  }
  const deployed =
    state !== undefined &&
    (service !== undefined
      ? container_state !== Types.ContainerStateStatusEnum.Empty
      : [
          Types.StackState.Running,
          Types.StackState.Paused,
          Types.StackState.Stopped,
          Types.StackState.Restarting,
          Types.StackState.Unhealthy,
        ].includes(state));

  if (deployed) {
    return (
      <ConfirmModalWithDisable
        confirmText={`${stack?.name}${service ? ` - ${service}` : ""}`}
        icon={<ICONS.Deploy size="1rem" />}
        onConfirm={() =>
          deploy({ stack: id, services: service ? [service] : [] })
        }
        disabled={isPending}
        loading={isPending}
      >
        Deploy
      </ConfirmModalWithDisable>
    );
  }

  return (
    <ConfirmButton
      icon={<ICONS.Deploy size="1rem" />}
      onClick={() => deploy({ stack: id, services: service ? [service] : [] })}
      disabled={isPending}
      loading={isPending}
    >
      Deploy
    </ConfirmButton>
  );
};

export const DestroyStack = ({
  id,
  service,
}: {
  id: string;
  service?: string;
}) => {
  const stack = useStack(id);
  const state = stack?.info.state;
  const { mutateAsync: destroy, isPending } = useExecute(
    "DestroyStack",
    useInvalidateActionStateAfter("GetStackActionState"),
  );
  const destroying = useRead(
    "GetStackActionState",
    { stack: id },
    { refetchInterval: 5_000 },
  ).data?.destroying;
  const services = useRead("ListStackServices", { stack: id }).data;
  const container_state =
    (service
      ? services?.find((s) => s.service === service)?.container?.state
      : undefined) ?? Types.ContainerStateStatusEnum.Empty;

  if (
    !stack ||
    (service !== undefined
      ? container_state === Types.ContainerStateStatusEnum.Empty
      : state === undefined ||
        [Types.StackState.Unknown, Types.StackState.Down].includes(state!))
  ) {
    return null;
  }

  return (
    <ConfirmModalWithDisable
      confirmText={`${stack?.name}${service ? ` - ${service}` : ""}`}
      icon={<ICONS.Destroy size="1rem" />}
      onConfirm={() =>
        destroy({ stack: id, services: service ? [service] : [] })
      }
      disabled={isPending}
      loading={isPending || destroying}
    >
      Destroy
    </ConfirmModalWithDisable>
  );
};

export const PullStack = ({
  id,
  service,
}: {
  id: string;
  service?: string;
}) => {
  const stack = useStack(id);
  const { mutate: pull, isPending: pullPending } = useExecute(
    "PullStack",
    useInvalidateActionStateAfter("GetStackActionState"),
  );
  const actionState = useRead(
    "GetStackActionState",
    { stack: id },
    { refetchInterval: 5_000 },
  ).data;

  if (
    !stack ||
    stack.info.swarm_id ||
    (stack?.info.missing_files.length ?? 0) > 0
  ) {
    return null;
  }

  return (
    <ConfirmButton
      icon={<ICONS.Pull size="1rem" />}
      onClick={() => pull({ stack: id, services: service ? [service] : [] })}
      disabled={pullPending}
      loading={pullPending || actionState?.pulling}
    >
      {`Pull Image${service ? "" : "s"}`}
    </ConfirmButton>
  );
};

export const RestartStack = ({
  id,
  service,
}: {
  id: string;
  service?: string;
}) => {
  const stack = useStack(id);
  const state = stack?.info.state;
  const { mutateAsync: restart, isPending: restartPending } = useExecute(
    "RestartStack",
    useInvalidateActionStateAfter("GetStackActionState"),
  );
  const actionState = useRead(
    "GetStackActionState",
    { stack: id },
    { refetchInterval: 5_000 },
  ).data;
  const services = useRead("ListStackServices", { stack: id }).data;
  const container_state =
    (service
      ? services?.find((s) => s.service === service)?.container?.state
      : undefined) ?? Types.ContainerStateStatusEnum.Empty;

  if (
    !stack ||
    stack.info.swarm_id ||
    stack?.info.project_missing ||
    (service && container_state !== Types.ContainerStateStatusEnum.Running) ||
    // Only show if running or unhealthy
    !stackIsUp(state)
  ) {
    return null;
  }

  return (
    <ConfirmModalWithDisable
      confirmText={`${stack?.name}${service ? ` - ${service}` : ""}`}
      icon={<ICONS.Restart size="1rem" />}
      onConfirm={() =>
        restart({ stack: id, services: service ? [service] : [] })
      }
      disabled={restartPending}
      loading={restartPending || actionState?.restarting}
    >
      Restart
    </ConfirmModalWithDisable>
  );
};

export const StartStopStack = ({
  id,
  service,
}: {
  id: string;
  service?: string;
}) => {
  const stack = useStack(id);
  const state = stack?.info.state ?? Types.StackState.Unknown;
  const { mutate: start, isPending: startPending } = useExecute(
    "StartStack",
    useInvalidateActionStateAfter("GetStackActionState"),
  );
  const { mutateAsync: stop, isPending: stopPending } = useExecute(
    "StopStack",
    useInvalidateActionStateAfter("GetStackActionState"),
  );
  const actionState = useRead(
    "GetStackActionState",
    { stack: id },
    { refetchInterval: 5_000 },
  ).data;
  const services = useRead("ListStackServices", { stack: id }).data;
  const container_state =
    (service
      ? services?.find((s) => s.service === service)?.container?.state
      : undefined) ?? Types.ContainerStateStatusEnum.Empty;

  if (
    !stack ||
    stack.info.swarm_id ||
    [Types.StackState.Down, Types.StackState.Unknown].includes(state)
  ) {
    return null;
  }

  const serviceActions = service && serviceContainerActions(container_state);
  const showStart = serviceActions
    ? serviceActions.start
    : state !== Types.StackState.Running;
  const showStop = serviceActions
    ? serviceActions.stop
    : state !== Types.StackState.Stopped;

  return (
    <>
      {showStart && (
        <ConfirmButton
          icon={<ICONS.Start size="1rem" />}
          onClick={() =>
            start({ stack: id, services: service ? [service] : [] })
          }
          disabled={startPending}
          loading={startPending || actionState?.starting}
        >
          Start
        </ConfirmButton>
      )}
      {showStop && (
        <ConfirmModalWithDisable
          confirmText={`${stack?.name}${service ? ` - ${service}` : ""}`}
          icon={<ICONS.Stop size="1rem" />}
          onConfirm={() =>
            stop({ stack: id, services: service ? [service] : [] })
          }
          disabled={stopPending}
          loading={stopPending || actionState?.stopping}
        >
          Stop
        </ConfirmModalWithDisable>
      )}
    </>
  );
};

export const PauseUnpauseStack = ({
  id,
  service,
}: {
  id: string;
  service?: string;
}) => {
  const stack = useStack(id);
  const state = stack?.info.state;
  const { mutate: unpause, isPending: unpausePending } = useExecute(
    "UnpauseStack",
    useInvalidateActionStateAfter("GetStackActionState"),
  );
  const { mutateAsync: pause, isPending: pausePending } = useExecute(
    "PauseStack",
    useInvalidateActionStateAfter("GetStackActionState"),
  );
  const actionState = useRead(
    "GetStackActionState",
    { stack: id },
    { refetchInterval: 5_000 },
  ).data;
  const services = useRead("ListStackServices", { stack: id }).data;
  const container_state =
    (service
      ? services?.find((s) => s.service === service)?.container?.state
      : undefined) ?? Types.ContainerStateStatusEnum.Empty;

  if (!stack || stack.info.swarm_id || stack?.info.project_missing) {
    return null;
  }

  // A service page by its container, the Stack page by the Stack.
  const serviceActions = service && serviceContainerActions(container_state);
  const showUnpause = serviceActions
    ? serviceActions.unpause
    : state === Types.StackState.Paused;
  const showPause = serviceActions ? serviceActions.pause : stackIsUp(state);

  if (showUnpause) {
    return (
      <ConfirmButton
        icon={<ICONS.Start size="1rem" />}
        onClick={() =>
          unpause({ stack: id, services: service ? [service] : [] })
        }
        disabled={unpausePending}
        loading={unpausePending || actionState?.unpausing}
      >
        Unpause
      </ConfirmButton>
    );
  }
  if (showPause) {
    return (
      <ConfirmModalWithDisable
        confirmText={`${stack?.name}${service ? ` - ${service}` : ""}`}
        icon={<ICONS.Pause size="1rem" />}
        onConfirm={() =>
          pause({ stack: id, services: service ? [service] : [] })
        }
        disabled={pausePending}
        loading={pausePending || actionState?.pausing}
      >
        Pause
      </ConfirmModalWithDisable>
    );
  }
};
