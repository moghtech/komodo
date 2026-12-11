import LogSection from "@/components/log-section";
import TerminalSection from "@/components/terminal/section";
import { usePermissions } from "@/lib/hooks";
import { useContainerTerminalsDisabled } from "@/resources/server/hooks";
import { ICONS } from "@/lib/icons";
import { ColorIntention } from "mogh_ui";
import TabsView, { ViewTab } from "@/components/tabs-view";
import { Types } from "komodo_client";
import { useMemo, useState } from "react";
import StackServiceInspect from "./inspect";
import SwarmServiceTasksSection, {
  useSwarmTasksTab,
} from "@/components/swarm/service-tasks-section";

export type StackServiceTabsView = "Tasks" | "Log" | "Inspect" | "Terminals";

export interface StackServiceTabsProps {
  stack: Types.StackListItem;
  service: string;
  container: Types.ContainerListItem | undefined;
  swarmService: Types.SwarmServiceListItem | undefined;
  intention: ColorIntention;
}

export default function StackServiceTabs({
  stack,
  service,
  container,
  swarmService,
  intention,
}: StackServiceTabsProps) {
  const { specificLogs, specificInspect, specificTerminal } = usePermissions({
    type: "Stack",
    id: stack.id,
  });

  const down = !swarmService && !container;

  // The tasks are Swarm reads: Read on the Stack isn't enough.
  const tasksTab = useSwarmTasksTab({
    swarmId: stack.info.swarm_id,
    onSwarm: !!swarmService,
  });

  const containerTerminalsDisabled = useContainerTerminalsDisabled(
    stack.info.server_id,
  );

  const logDisabled = !specificLogs || down;
  const inspectDisabled = !specificInspect || down;

  const terminalDisabled =
    !specificTerminal ||
    containerTerminalsDisabled ||
    container?.state !== Types.ContainerStateStatusEnum.Running;

  const target: Types.TerminalTarget = useMemo(
    () => ({
      type: "Stack",
      params: {
        stack: stack.id,
        service,
      },
    }),
    [stack.id, service],
  );

  const _search = useState("");

  const tabs: ViewTab<StackServiceTabsView>[] = [
    {
      value: "Tasks",
      ...tasksTab,
      icon: ICONS.SwarmTask,
      render: (selector) => (
        <SwarmServiceTasksSection
          id={stack.info.swarm_id}
          serviceId={swarmService?.ID}
          titleOther={selector}
          _search={_search}
        />
      ),
    },
    {
      value: "Log",
      disabled: logDisabled,
      icon: ICONS.Log,
      render: (selector) => (
        <LogSection
          target={{ type: "Stack", stackId: stack.id, services: [service] }}
          titleOther={selector}
          disabled={logDisabled}
        />
      ),
    },
    {
      value: "Inspect",
      disabled: inspectDisabled,
      icon: ICONS.Inspect,
      render: (selector) => (
        <StackServiceInspect
          stackId={stack.id}
          service={service}
          useSwarm={!!swarmService}
          titleOther={selector}
        />
      ),
    },
    {
      value: "Terminals",
      disabled: terminalDisabled,
      hidden: !container,
      icon: ICONS.Terminal,
      render: (selector) => (
        <TerminalSection target={target} titleOther={selector} />
      ),
    },
  ];

  return (
    <TabsView
      kind="stack-service"
      tabs={tabs}
      fallback="Log"
      color={intention}
    />
  );
}
