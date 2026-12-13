import TabsView, { ViewTab } from "@/components/tabs-view";
import LogSection from "@/components/log-section";
import { usePermissions } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ColorIntention } from "mogh_ui";
import { Types } from "komodo_client";
import InspectSection from "@/components/inspect-section";

type SwarmTaskTabsView = "Log" | "Inspect";

export interface SwarmTaskTabsProps {
  swarm: Types.SwarmListItem;
  task: string;
  intent: ColorIntention;
}

export default function SwarmTaskTabs({
  swarm,
  task,
  intent,
}: SwarmTaskTabsProps) {
  const { specificLogs, specificInspect } = usePermissions({
    type: "Swarm",
    id: swarm.id,
  });

  const tabs: ViewTab<SwarmTaskTabsView>[] = [
    {
      value: "Log",
      icon: ICONS.Log,
      disabled: !specificLogs,
      render: (selector) => (
        <LogSection
          target={{ type: "SwarmService", swarmId: swarm.id, service: task }}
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
            type: "InspectSwarmTask",
            params: { swarm: swarm.id, task },
          }}
          titleOther={selector}
        />
      ),
    },
  ];

  return (
    <TabsView kind="swarm-task" tabs={tabs} fallback="Log" color={intent} />
  );
}
