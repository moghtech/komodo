import TabsView, { ViewTab } from "@/components/tabs-view";
import { usePermissions } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ColorIntention } from "mogh_ui";
import { Types } from "komodo_client";
import { useState } from "react";
import SwarmConfigTasksSection from "./tasks";
import SwarmConfigServicesSection from "./services";
import SwarmConfigEditSection from "./edit";
import InspectSection from "@/components/inspect-section";

type SwarmConfigTabsView = "Edit" | "Services" | "Tasks" | "Inspect";

export interface SwarmConfigTabsProps {
  swarm: Types.SwarmListItem;
  config: string;
  intent: ColorIntention;
}

export default function SwarmConfigTabs({
  swarm,
  config,
  intent,
}: SwarmConfigTabsProps) {
  const { specificInspect } = usePermissions({
    type: "Swarm",
    id: swarm.id,
  });
  const _search = useState("");

  const tabs: ViewTab<SwarmConfigTabsView>[] = [
    {
      value: "Edit",
      icon: ICONS.Edit,
      // It shows the config's data, which needs Inspect too.
      disabled: !specificInspect,
      render: (selector) => (
        <SwarmConfigEditSection
          swarm={swarm.id}
          config={config}
          titleOther={selector}
        />
      ),
    },
    {
      value: "Services",
      icon: ICONS.SwarmService,
      render: (selector) => (
        <SwarmConfigServicesSection
          id={swarm.id}
          config={config}
          titleOther={selector}
          _search={_search}
        />
      ),
    },
    {
      value: "Tasks",
      icon: ICONS.SwarmTask,
      render: (selector) => (
        <SwarmConfigTasksSection
          id={swarm.id}
          config={config}
          titleOther={selector}
          _search={_search}
        />
      ),
    },
    {
      value: "Inspect",
      icon: ICONS.Inspect,
      disabled: !specificInspect,
      render: (selector) => (
        <InspectSection
          request={{
            type: "InspectSwarmConfig",
            params: { swarm: swarm.id, config },
          }}
          titleOther={selector}
        />
      ),
    },
  ];

  return (
    <TabsView kind="swarm-config" tabs={tabs} fallback="Edit" color={intent} />
  );
}
