import TabsView, { ViewTab } from "@/components/tabs-view";
import { usePermissions } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ColorIntention } from "mogh_ui";
import { Types } from "komodo_client";
import { useState } from "react";
import SwarmSecretServicesSection from "./services";
import SwarmSecretTasksSection from "./tasks";
import SwarmSecretEditSection from "./edit";
import InspectSection from "@/components/inspect-section";

type SwarmSecretTabsView = "Edit" | "Services" | "Tasks" | "Inspect";

export interface SwarmSecretTabsProps {
  swarm: Types.SwarmListItem;
  secret: string;
  intent: ColorIntention;
}

export default function SwarmSecretTabs({
  swarm,
  secret,
  intent,
}: SwarmSecretTabsProps) {
  const { specificInspect } = usePermissions({
    type: "Swarm",
    id: swarm.id,
  });
  const _search = useState("");

  const tabs: ViewTab<SwarmSecretTabsView>[] = [
    {
      value: "Edit",
      icon: ICONS.Edit,
      render: (selector) => (
        <SwarmSecretEditSection
          swarm={swarm.id}
          secret={secret}
          titleOther={selector}
        />
      ),
    },
    {
      value: "Services",
      icon: ICONS.SwarmService,
      render: (selector) => (
        <SwarmSecretServicesSection
          id={swarm.id}
          secret={secret}
          titleOther={selector}
          _search={_search}
        />
      ),
    },
    {
      value: "Tasks",
      icon: ICONS.SwarmTask,
      render: (selector) => (
        <SwarmSecretTasksSection
          id={swarm.id}
          secret={secret}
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
            type: "InspectSwarmSecret",
            params: { swarm: swarm.id, secret },
          }}
          titleOther={selector}
        />
      ),
    },
  ];

  return (
    <TabsView kind="swarm-secret" tabs={tabs} fallback="Edit" color={intent} />
  );
}
