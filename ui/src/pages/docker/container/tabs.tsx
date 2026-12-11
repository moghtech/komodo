import { usePermissions } from "@/lib/hooks";
import { useContainerTerminalsDisabled } from "@/resources/server/hooks";
import { ColorIntention } from "mogh_ui";
import TabsView, { ViewTab } from "@/components/tabs-view";
import { Types } from "komodo_client";
import { useMemo } from "react";
import { ICONS } from "@/lib/icons";
import TerminalSection from "@/components/terminal/section";
import LogSection from "@/components/log-section";
import InspectSection from "@/components/inspect-section";

export type ContainerTabsView = "Log" | "Inspect" | "Terminals";

export interface ContainerTabsProps {
  server: string;
  container: string;
  state: Types.ContainerStateStatusEnum;
  intent: ColorIntention;
  inspect: Types.Container | undefined;
}

export default function ContainerTabs({
  server,
  container,
  state,
  intent,
  inspect,
}: ContainerTabsProps) {
  const { specificLogs, specificInspect, specificTerminal } = usePermissions({
    type: "Server",
    id: server,
  });
  const containerTerminalsDisabled = useContainerTerminalsDisabled(server);
  const logDisabled =
    !specificLogs || state === Types.ContainerStateStatusEnum.Empty;
  const inspectDisabled =
    !specificInspect || state === Types.ContainerStateStatusEnum.Empty;
  const terminalDisabled =
    !specificTerminal ||
    containerTerminalsDisabled ||
    state !== Types.ContainerStateStatusEnum.Running;

  const target: Types.TerminalTarget = useMemo(
    () => ({
      type: "Container",
      params: {
        server,
        container,
      },
    }),
    [server, container],
  );

  const tabs: ViewTab<ContainerTabsView>[] = [
    {
      value: "Log",
      hidden: !specificLogs,
      disabled: logDisabled,
      icon: ICONS.Log,
      render: (selector) => (
        <LogSection
          target={{ type: "Container", serverId: server, container }}
          titleOther={selector}
          disabled={logDisabled}
        />
      ),
    },
    {
      value: "Inspect",
      hidden: !specificInspect,
      disabled: inspectDisabled,
      icon: ICONS.Inspect,
      render: (selector) => (
        <InspectSection json={inspect} titleOther={selector} />
      ),
    },
    {
      value: "Terminals",
      hidden: !specificTerminal,
      disabled: terminalDisabled,
      icon: ICONS.Terminal,
      render: (selector) => (
        <TerminalSection target={target} titleOther={selector} />
      ),
    },
  ];

  return (
    <TabsView kind="container" tabs={tabs} fallback="Log" color={intent} />
  );
}
