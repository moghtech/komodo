import TabsView, { ViewTab } from "@/components/tabs-view";
import { usePermissions, useRead } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { useSwarm } from ".";
import SwarmConfig from "./config";
import { swarmStateIntention } from "@/lib/color";
import SwarmDockerResources from "./docker";
import InspectSection from "@/components/inspect-section";
import SwarmHostedResourcesSection from "./resources";

type SwarmTabsView = "Config" | "Docker" | "Resources" | "Inspect";

export default function SwarmTabs({ id }: { id: string }) {
  const { specificInspect } = usePermissions({ type: "Swarm", id });

  const swarmInfo = useSwarm(id)?.info;

  const stacks = useRead("ListStacks", {
    query: { specific: { swarm_ids: [id] } },
    limit: 1,
  }).data;
  const deployments = useRead("ListDeployments", {
    query: { specific: { swarm_ids: [id] } },
    limit: 1,
  }).data;
  // Known once each list is loaded: until then the tab stays usable,
  // so a remembered Resources view isn't swapped for Config meanwhile.
  const noResources =
    !!stacks && !!deployments && !stacks.length && !deployments.length;

  const tabs: ViewTab<SwarmTabsView>[] = [
    {
      value: "Config",
      icon: ICONS.Settings,
      render: (selector) => <SwarmConfig id={id} titleOther={selector} />,
    },
    {
      value: "Docker",
      icon: ICONS.Docker,
      render: (selector) => (
        <SwarmDockerResources id={id} titleOther={selector} />
      ),
    },
    {
      value: "Inspect",
      disabled: !specificInspect,
      icon: ICONS.Inspect,
      render: (selector) => (
        <InspectSection
          request={{
            type: "InspectSwarm",
            params: { swarm: id },
          }}
          titleOther={selector}
        />
      ),
    },
    {
      value: "Resources",
      icon: ICONS.Resources,
      disabled: noResources,
      render: (selector) => (
        <SwarmHostedResourcesSection swarmId={id} titleOther={selector} />
      ),
    },
  ];

  return (
    <TabsView
      kind="swarm"
      tabs={tabs}
      fallback="Config"
      color={swarmStateIntention(swarmInfo?.state)}
    />
  );
}
