import { availableView, tabsViewKey } from "@/lib/tabs";
import { Tabs } from "@mantine/core";
import { useLocalStorage } from "@mantine/hooks";
import { MobileFriendlyTabsSelector, TabNoContent } from "mogh_ui";
import { ReactNode } from "react";

/** A tab of [TabsView]: its section gets the tab selector as title. */
export interface ViewTab<V extends string> extends TabNoContent {
  value: V;
  render: (selector: ReactNode) => ReactNode;
}

/**
 * The view of a tabbed page, remembered per page kind (`kind`), and
 * the first usable tab when the remembered one is hidden or disabled
 * ([availableView]).
 */
export function useTabsView<V extends string>(
  kind: string,
  tabs: TabNoContent[],
  fallback: V,
): [V, (view: V) => void] {
  const [stored, setStored] = useLocalStorage<V>({
    key: tabsViewKey(kind),
    defaultValue: fallback,
  });
  return [availableView(stored, tabs, fallback), setStored];
}

/**
 * The tabs of an entity page (a container, a swarm task, a Stack, ...):
 * the view's section with the selector as its title. The one skeleton
 * of the pages' tab containers.
 */
export default function TabsView<V extends string>({
  kind,
  tabs,
  fallback,
  color,
}: {
  /** The page kind, the view is remembered under it. */
  kind: string;
  tabs: ViewTab<V>[];
  /** The view without a usable tab. */
  fallback: V;
  color?: string;
}) {
  const [view, setView] = useTabsView(kind, tabs, fallback);
  const selector = (
    <MobileFriendlyTabsSelector
      tabs={tabs}
      value={view}
      onValueChange={(value) => setView(value as V)}
    />
  );
  const tab = tabs.find((tab) => tab.value === view);
  return (
    <Tabs color={color} value={view}>
      {tab ? tab.render(selector) : selector}
    </Tabs>
  );
}
