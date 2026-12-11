import TabsView, { ViewTab } from "@/components/tabs-view";
import { usePermissions, useRead } from "@/lib/hooks";
import { useContainerTerminalsDisabled } from "../server/hooks";
import { useDeployment } from ".";
import { Types } from "komodo_client";
import { ReactNode, useMemo } from "react";
import { ICONS } from "@/lib/icons";
import { deploymentStateIntention } from "@/lib/color";
import { deploymentIsUp } from "@/lib/utils";
import DeploymentConfig from "./config";
import LogSection from "@/components/log-section";
import TerminalSection from "@/components/terminal/section";
import { MonacoEditor } from "@/components/monaco-editor";
import { Section } from "mogh_ui";
import DeploymentTasksSection from "./tasks";
import { useSwarmTasksTab } from "@/components/swarm/service-tasks-section";

type DeploymentTabsView = "Config" | "Tasks" | "Log" | "Inspect" | "Terminals";

export default function DeploymentTabs({ id }: { id: string }) {
  const info = useDeployment(id)?.info;
  const { specificLogs, specificInspect, specificTerminal } = usePermissions({
    type: "Deployment",
    id,
  });
  const containerTerminalsDisabled = useContainerTerminalsDisabled(
    info?.server_id,
  );
  const state = info?.state;

  const downOrUnknown =
    state === undefined ||
    state === Types.DeploymentState.Unknown ||
    state === Types.DeploymentState.NotDeployed;

  // The tasks are Swarm reads: Read on the Deployment isn't enough.
  const tasksTab = useSwarmTasksTab({
    swarmId: info?.swarm_id,
    onSwarm: !!info?.swarm_id,
    down: downOrUnknown,
  });

  const logsDisabled = !specificLogs || downOrUnknown;
  const inspectDisabled = !specificInspect || downOrUnknown;

  const terminalDisabled =
    !specificTerminal ||
    containerTerminalsDisabled ||
    !deploymentIsUp(state) ||
    !!info?.swarm_id;

  const target: Types.TerminalTarget = useMemo(
    () => ({
      type: "Deployment",
      params: {
        deployment: id,
      },
    }),
    [id],
  );

  const tabs: ViewTab<DeploymentTabsView>[] = [
    {
      value: "Config",
      icon: ICONS.Config,
      render: (selector) => <DeploymentConfig id={id} titleOther={selector} />,
    },
    {
      value: "Tasks",
      icon: ICONS.SwarmTask,
      ...tasksTab,
      render: (selector) => (
        <DeploymentTasksSection deploymentId={id} titleOther={selector} />
      ),
    },
    {
      value: "Log",
      icon: ICONS.Log,
      disabled: logsDisabled,
      render: (selector) => (
        <LogSection
          target={{ type: "Deployment", deploymentId: id }}
          titleOther={selector}
        />
      ),
    },
    {
      value: "Inspect",
      icon: ICONS.Inspect,
      disabled: inspectDisabled,
      render: (selector) => (
        <InspectDeploymentContainer id={id} titleOther={selector} />
      ),
    },
    {
      value: "Terminals",
      icon: ICONS.Terminal,
      disabled: terminalDisabled,
      render: (selector) => (
        <TerminalSection target={target} titleOther={selector} />
      ),
    },
  ];

  return (
    <TabsView
      kind="deployment"
      tabs={tabs}
      fallback="Config"
      color={deploymentStateIntention(state, info?.update_available)}
    />
  );
}

function InspectDeploymentContainer({
  id,
  titleOther,
}: {
  id: string;
  titleOther: ReactNode;
}) {
  const deployment = useDeployment(id);
  const useSwarm = !!deployment?.info.swarm_id;
  const inspect = useRead(
    useSwarm ? "InspectDeploymentSwarmService" : "InspectDeploymentContainer",
    {
      deployment: id,
    },
    { enabled: !!deployment },
  ).data;
  return (
    <Section titleOther={titleOther}>
      <MonacoEditor
        value={inspect ? JSON.stringify(inspect, null, 2) : "NO DATA"}
        language="json"
        readOnly
      />
    </Section>
  );
}
