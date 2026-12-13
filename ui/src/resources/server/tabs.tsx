import { serverVersionMismatch } from "@/lib/server-version";
import TabsView, { ViewTab } from "@/components/tabs-view";
import { usePermissions, useRead } from "@/lib/hooks";
import { useServer } from ".";
import { useMemo } from "react";
import { Types } from "komodo_client";
import TerminalSection from "@/components/terminal/section";
import { serverStateIntention } from "@/lib/color";
import ServerConfig from "./config";
import { ICONS } from "@/lib/icons";
import ServerDockerResources from "./docker";
import ServerStats from "./stats";
import ServerHostedResourcesSection from "./resources";

type ServerTabsView = "Config" | "Stats" | "Docker" | "Resources" | "Terminals";

export default function ServerTabs({ id }: { id: string }) {
  const { specificTerminal } = usePermissions({ type: "Server", id });

  const coreVersion = useRead("GetVersion", {}).data?.version;
  const serverInfo = useServer(id)?.info;
  const notReachable = serverInfo?.state !== Types.ServerState.Ok;
  const terminalDisabled =
    !specificTerminal || (serverInfo?.terminals_disabled ?? true);

  const stacks = useRead("ListStacks", {
    query: { specific: { server_ids: [id] } },
    limit: 1,
  }).data;
  const deployments = useRead("ListDeployments", {
    query: { specific: { server_ids: [id] } },
    limit: 1,
  }).data;
  const repos = useRead("ListRepos", {
    query: { specific: { server_ids: [id] } },
    limit: 1,
  }).data;
  // Known once each list is loaded: until then the tab stays usable,
  // so a remembered Resources view isn't swapped for Config meanwhile.
  const noResources =
    !!stacks &&
    !!deployments &&
    !!repos &&
    !stacks.length &&
    !deployments.length &&
    !repos.length;

  const target: Types.TerminalTarget = useMemo(
    () => ({
      type: "Server",
      params: {
        server: id,
      },
    }),
    [id],
  );

  const tabs: ViewTab<ServerTabsView>[] = [
    {
      value: "Config",
      icon: ICONS.Settings,
      render: (selector) => <ServerConfig id={id} titleOther={selector} />,
    },
    {
      value: "Stats",
      icon: ICONS.Stats,
      render: (selector) => <ServerStats id={id} titleOther={selector} />,
    },
    {
      value: "Docker",
      icon: ICONS.Docker,
      disabled: notReachable,
      render: (selector) => (
        <ServerDockerResources id={id} titleOther={selector} />
      ),
    },
    {
      value: "Resources",
      icon: ICONS.Resources,
      disabled: noResources,
      render: (selector) => (
        <ServerHostedResourcesSection serverId={id} titleOther={selector} />
      ),
    },
    {
      value: "Terminals",
      disabled: terminalDisabled,
      icon: ICONS.Terminal,
      render: (selector) => (
        <TerminalSection target={target} titleOther={selector} />
      ),
    },
  ];

  return (
    <TabsView
      kind="server"
      tabs={tabs}
      fallback="Config"
      color={serverStateIntention(
        serverInfo?.state,
        serverVersionMismatch(coreVersion, serverInfo?.version),
      )}
    />
  );
}
