import TabsView, { ViewTab } from "@/components/tabs-view";
import { useStack } from ".";
import { usePermissions, useRead } from "@/lib/hooks";
import { Types } from "komodo_client";
import { useMemo } from "react";
import { ICONS } from "@/lib/icons";
import { stackStateIntention } from "@/lib/color";
import { useContainerTerminalsDisabled } from "@/resources/server/hooks";
import StackConfig from "./config";
import StackInfo from "./info";
import StackServices from "./services";
import StackLog from "./log";
import TerminalSection from "@/components/terminal/section";

type StackTabsView = "Config" | "Info" | "Services" | "Log" | "Terminals";

export default function StackTabs({ id }: { id: string }) {
  const info = useStack(id)?.info;
  const { level, specificInspect, specificLogs, specificTerminal } =
    usePermissions({
      type: "Stack",
      id,
    });

  const services = useRead("ListStackServices", { stack: id }).data;

  const containerTerminalsDisabled = useContainerTerminalsDisabled(
    info?.server_id,
  );

  const state = info?.state;
  const hideInfo = !info?.files_on_host && !info?.repo && !info?.linked_repo;
  // Core only returns the file contents with Write or Inspect on the Stack
  // (`ui_write_disabled` doesn't change that, so not `canWrite`).
  const infoDisabled =
    level !== Types.PermissionLevel.Write && !specificInspect;
  const hideLogs =
    state === undefined ||
    state === Types.StackState.Unknown ||
    state === Types.StackState.Down ||
    !specificLogs;
  const terminalDisabled =
    !specificTerminal ||
    containerTerminalsDisabled ||
    // Not attached to swarm
    !!info?.swarm_id ||
    // All services are not running
    services?.every(
      (service) =>
        !service.container ||
        service.container.state !== Types.ContainerStateStatusEnum.Running,
    );

  const target: Types.TerminalTarget = useMemo(
    () => ({
      type: "Stack",
      params: {
        stack: id,
      },
    }),
    [id],
  );

  const tabs: ViewTab<StackTabsView>[] = [
    {
      value: "Config",
      icon: ICONS.Settings,
      render: (selector) => <StackConfig id={id} titleOther={selector} />,
    },
    {
      value: "Info",
      hidden: hideInfo,
      disabled: infoDisabled,
      icon: ICONS.Search,
      render: (selector) => <StackInfo id={id} titleOther={selector} />,
    },
    {
      value: "Services",
      icon: ICONS.Service,
      render: (selector) => <StackServices id={id} titleOther={selector} />,
    },
    {
      value: "Log",
      disabled: hideLogs,
      icon: ICONS.Log,
      render: (selector) => <StackLog id={id} titleOther={selector} />,
    },
    {
      value: "Terminals",
      disabled: terminalDisabled,
      hidden: !specificTerminal,
      icon: ICONS.Terminal,
      render: (selector) => (
        <TerminalSection
          target={target}
          services={services?.map((s) => s.service)}
          titleOther={selector}
        />
      ),
    },
  ];

  return (
    <TabsView
      kind="stack"
      tabs={tabs}
      fallback="Config"
      color={stackStateIntention(
        state,
        info?.services &&
          !info.services.every((service) => !service.update_available),
      )}
    />
  );
}
