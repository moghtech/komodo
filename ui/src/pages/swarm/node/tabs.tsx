import { usePermissions } from "@/lib/hooks";
import {
  ColorIntention,
  MobileFriendlyTabsSelector,
  TabNoContent,
} from "mogh_ui";
import { Tabs } from "@mantine/core";
import { useLocalStorage } from "@mantine/hooks";
import { Types } from "komodo_client";
import { useMemo, useState } from "react";
import SwarmNodeTasksSection from "./tasks";
import { ICONS } from "@/lib/icons";
import InspectSection from "@/components/inspect-section";

type SwarmNodeTabsView = "Tasks" | "Inspect";

export interface SwarmNodeTabsProps {
  swarm: Types.SwarmListItem;
  _node: string;
  nodeId: string;
  intent: ColorIntention;
}

export default function SwarmNodeTabs({
  swarm,
  _node,
  nodeId,
  intent,
}: SwarmNodeTabsProps) {
  const [_view, setView] = useLocalStorage<SwarmNodeTabsView>({
    key: `swarm-${swarm.id}-node-${_node}-tabs-v1`,
    defaultValue: "Tasks",
  });
  const { specificInspect } = usePermissions({
    type: "Swarm",
    id: swarm.id,
  });
  const _search = useState("");

  const view = !specificInspect && _view === "Inspect" ? "Tasks" : _view;

  const tabs = useMemo<TabNoContent[]>(
    () => [
      {
        value: "Tasks",
        icon: ICONS.SwarmTask,
      },
      {
        value: "Inspect",
        icon: ICONS.Inspect,
        disabled: !specificInspect,
      },
    ],
    [specificInspect],
  );

  const Selector = (
    <MobileFriendlyTabsSelector
      tabs={tabs}
      value={view}
      onValueChange={(value) => setView(value as SwarmNodeTabsView)}
    />
  );

  let View = Selector;
  switch (view) {
    case "Inspect":
      View = (
        <InspectSection
          request={{
            type: "InspectSwarmNode",
            params: { swarm: swarm.id, node: _node },
          }}
          titleOther={Selector}
        />
      );
      break;
    case "Tasks":
      View = (
        <SwarmNodeTasksSection
          id={swarm.id}
          nodeId={nodeId}
          titleOther={Selector}
          _search={_search}
        />
      );
      break;
  }

  return (
    <Tabs color={intent} value={view}>
      {View}
    </Tabs>
  );
}
