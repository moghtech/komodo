import { availableView, tabsViewKey } from "@/lib/tabs";
import { Tabs, Text } from "@mantine/core";
import { useLocalStorage } from "@mantine/hooks";
import { MobileFriendlyTabsSelector, TabNoContent } from "mogh_ui";
import { ReactNode } from "react";

/** A tab of [TabsView]: its section gets the tab selector as title. */
export interface ViewTab<V extends string> extends TabNoContent {
  value: V;
  render: (selector: ReactNode) => ReactNode;
  /**
   * Why the tab is disabled (one short sentence), shown beside the
   * tabs while it is: a disabled tab can't be opened to say so.
   */
  hint?: string;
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
  const hints = tabs
    .filter((tab) => !tab.hidden && tab.disabled && tab.hint)
    .map((tab) => tab.hint);
  const selector = (
    <MobileFriendlyTabsSelector
      tabs={tabs}
      value={view}
      onValueChange={(value) => setView(value as V)}
      actions={
        hints.length > 0 && (
          <Text c="dimmed" fz="sm">
            {hints.join(" ")}
          </Text>
        )
      }
    />
  );
  const tab = tabs.find((tab) => tab.value === view);
  return (
    <Tabs color={color} value={view}>
      {tab ? tab.render(selector) : selector}
    </Tabs>
  );
}
