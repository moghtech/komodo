import { serviceContainerActions } from "@/lib/stack-actions";
import { useExecute, useInvalidate, useRead } from "@/lib/hooks";
import { Types } from "komodo_client";
import { useStack } from ".";
import { ConfirmButton } from "mogh_ui";
import { ICONS } from "@/lib/icons";
import ConfirmModalWithDisable from "@/components/confirm-modal-with-disable";
import { EXECUTION_ACTION_STATE_REQUERY_MS, stackIsUp } from "@/lib/utils";

const useInvalidateActionState = () => {
  const invalidate = useInvalidate();
  return {
    onSuccess: () =>
      setTimeout(
        () => invalidate(["GetStackActionState"]),
        EXECUTION_ACTION_STATE_REQUERY_MS,
      ),
  };
};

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
    useInvalidateActionState(),
  );
  const deploying = useRead(
    "GetStackActionState",
    { stack: id },
    { refetchInterval: 5_000 },
  ).data?.deploying;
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
        loading={isPending || deploying}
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
      loading={isPending || deploying}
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
    useInvalidateActionState(),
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
    useInvalidateActionState(),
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
    useInvalidateActionState(),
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
    useInvalidateActionState(),
  );
  const { mutateAsync: stop, isPending: stopPending } = useExecute(
    "StopStack",
    useInvalidateActionState(),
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
    useInvalidateActionState(),
  );
  const { mutateAsync: pause, isPending: pausePending } = useExecute(
    "PauseStack",
    useInvalidateActionState(),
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
