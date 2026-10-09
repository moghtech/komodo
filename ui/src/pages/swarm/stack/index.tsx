import RemoveSwarmResource from "@/components/swarm/remove";
import { swarmStateIntention } from "@/lib/color";
import { useRead, useSetTitle } from "@/lib/hooks";
import ResourceSubPage from "@/resources/sub-page";
import { useSwarm } from "@/resources/swarm";
import { ICONS } from "@/lib/icons";
import { PageGuard } from "mogh_ui";
import { useParams } from "react-router-dom";
import { Types } from "komodo_client";
import { useMemo } from "react";
import SwarmStackTabs from "./tabs";

export default function SwarmStack() {
  const { id: swarmId, stack: __stack } = useParams() as {
    id: string;
    stack: string;
  };
  // React Router decodes params: decoding again threw on a "%".
  const _stack = __stack;
  const swarm = useSwarm(swarmId);
  // Built from the lists, which only need Read on the Swarm,
  // Inspect is for the Inspect tab.
  const {
    data: stacks,
    isPending,
    isError,
  } = useRead("ListSwarmStacks", { swarm: swarmId });
  const services = useRead("ListSwarmServices", { swarm: swarmId }).data;
  const tasks = useRead(
    "ListSwarmTasks",
    { swarm: swarmId },
    { refetchInterval: 10_000 },
  ).data;
  const stack = useMemo((): Types.SwarmStack | undefined => {
    const item = stacks?.find((stack) => stack.Name === _stack);
    if (!item?.Name) return undefined;
    const stackServices = swarmStackServices(
      item.Name,
      stacks ?? [],
      services ?? [],
    );
    const ids = stackServices
      .map((service) => service.ID)
      .filter((id): id is string => !!id);
    return {
      Name: item.Name,
      State: item.State ?? Types.SwarmState.Unknown,
      Services: stackServices,
      Tasks:
        tasks?.filter(
          (task) => !!task.ServiceID && ids.includes(task.ServiceID),
        ) ?? [],
    };
  }, [_stack, stacks, services, tasks]);
  useSetTitle(`${swarm?.name} | Stack | ${stack?.Name ?? "Unknown"}`);

  const state = stack?.State;
  const intent = swarmStateIntention(state);

  return (
    <PageGuard
      isPending={isPending}
      error={
        isError
          ? "Failed to list swarm stacks."
          : !stack
            ? `No swarm stack found with given name: ${_stack}`
            : undefined
      }
    >
      <ResourceSubPage
        entityTypeName="Swarm Stack"
        parentType="Swarm"
        parentId={swarmId}
        name={stack?.Name}
        icon={ICONS.SwarmStack}
        intent={intent}
        state={state}
        status={`${stack?.Services.length} Service${stack?.Services.length === 1 ? "" : "s"}`}
        executions={
          stack?.Name && (
            <RemoveSwarmResource
              swarmId={swarmId}
              type="Stack"
              resourceId={stack?.Name}
            />
          )
        }
      >
        {swarm && stack && (
          <SwarmStackTabs
            swarm={swarm}
            stack={stack}
            intent={intent}
          />
        )}
      </ResourceSubPage>
    </PageGuard>
  );
}

/**
 * The services of a swarm stack: Docker names them `<stack>_<service>`.
 * A service matching several stacks (eg. `app` and `app_v2`) is the one
 * of the longest name.
 */
function swarmStackServices(
  stack: string,
  stacks: Types.SwarmStackListItem[],
  services: Types.SwarmServiceListItem[],
) {
  const prefix = `${stack}_`;
  const longer = stacks
    .map((stack) => stack.Name)
    .filter((name): name is string => !!name && name.startsWith(prefix));
  return services.filter(
    (service) =>
      service.Name?.startsWith(prefix) &&
      !longer.some((name) => service.Name?.startsWith(`${name}_`)),
  );
}
