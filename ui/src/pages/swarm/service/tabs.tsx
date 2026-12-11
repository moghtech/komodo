import TabsView, { ViewTab } from "@/components/tabs-view";
import { usePermissions } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ColorIntention } from "mogh_ui";
import { Types } from "komodo_client";
import { useState } from "react";
import SwarmServiceTasksSection from "@/components/swarm/service-tasks-section";
import LogSection from "@/components/log-section";
import InspectSection from "@/components/inspect-section";

type SwarmServiceTabsView = "Tasks" | "Log" | "Inspect";

export interface SwarmServiceTabsProps {
  swarm: Types.SwarmListItem;
  service: string;
  serviceId: string | undefined;
  intent: ColorIntention;
}

export default function SwarmServiceTabs({
  swarm,
  service,
  serviceId,
  intent,
}: SwarmServiceTabsProps) {
  const { specificLogs, specificInspect } = usePermissions({
    type: "Swarm",
    id: swarm.id,
  });
  const _search = useState("");

  const tabs: ViewTab<SwarmServiceTabsView>[] = [
    {
      value: "Tasks",
      icon: ICONS.SwarmTask,
      render: (selector) => (
        <SwarmServiceTasksSection
          id={swarm.id}
          serviceId={serviceId}
          titleOther={selector}
          _search={_search}
        />
      ),
    },
    {
      value: "Log",
      icon: ICONS.Log,
      disabled: !specificLogs,
      render: (selector) => (
        <LogSection
          target={{ type: "SwarmService", swarmId: swarm.id, service }}
          titleOther={selector}
          disabled={!specificLogs}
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
            type: "InspectSwarmService",
            params: { swarm: swarm.id, service },
          }}
          titleOther={selector}
        />
      ),
    },
  ];

  return (
    <TabsView
      kind="swarm-service"
      tabs={tabs}
      fallback="Tasks"
      color={intent}
    />
  );
}
