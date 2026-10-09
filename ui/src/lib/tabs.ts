// The remembered view of a tabbed page (a container, a swarm task, a
// Stack, ...).
//
// No `@/` imports: `node --test src/lib/tabs.test.mjs` loads this file
// directly.

export interface TabState {
  value: string;
  hidden?: boolean;
  disabled?: boolean;
}

/**
 * The view to show: the remembered one while its tab is shown and
 * enabled, else the first tab which is, else `fallback`. A remembered
 * view can be gone (a permission lost, a container stopped, a service
 * without tasks): its section then failed (403) or showed nothing.
 */
export function availableView<V extends string>(
  stored: V,
  tabs: TabState[],
  fallback: V,
): V {
  const usable = (tab: TabState) => !tab.hidden && !tab.disabled;
  if (tabs.some((tab) => tab.value === stored && usable(tab))) return stored;
  return (tabs.find(usable)?.value as V | undefined) ?? fallback;
}

/**
 * The localStorage key of a page kind's view (eg. `container`): one
 * per kind. Earlier versions kept one per entity, a key per container,
 * swarm task (new ids on every deploy), Stack, ... ever opened.
 */
export function tabsViewKey(kind: string) {
  return `${kind}-tabs-v3`;
}

// The per entity keys of earlier versions (see [clearStaleViewKeys]).
const STALE_VIEW_KEYS = [
  // Swarm sub pages: `swarm-<id>-<kind>-<name>-tabs-v1|v2`.
  /^swarm-.+-(stack|service|config|task|node|secret)-.+-tabs-v[12]$/,
  // Containers (`server-<id>-<container>-tabs-v2`), Stack services
  // (`stack-<id>-<service>-tabs-v2`).
  /^(server|stack)-.+-.+-tabs-v2$/,
  // Resource pages: `<type>-<id>-tab-v1|v2`.
  /^(swarm|server|stack|deployment|build|repo|sync)-.+-tab-v[12]$/,
  // Terminal sections: `<target json>-selected-terminal-v1`.
  /-selected-terminal-v1$/,
];

export function isStaleViewKey(key: string) {
  return STALE_VIEW_KEYS.some((pattern) => pattern.test(key));
}

/** Drops the per entity view keys earlier versions left. */
export function clearStaleViewKeys(
  storage: Pick<Storage, "length" | "key" | "removeItem">,
) {
  const stale: string[] = [];
  for (let i = 0; i < storage.length; i++) {
    const key = storage.key(i);
    if (key && isStaleViewKey(key)) stale.push(key);
  }
  stale.forEach((key) => storage.removeItem(key));
  return stale.length;
}
