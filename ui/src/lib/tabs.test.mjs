// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  availableView,
  clearStaleViewKeys,
  isStaleViewKey,
  tabsViewKey,
} from "./tabs.ts";

test("a remembered view which is gone falls back to the first usable tab", () => {
  const tabs = [
    { value: "Config" },
    { value: "Inspect", disabled: true },
    { value: "Terminals", hidden: true },
  ];
  assert.equal(availableView("Config", tabs, "Config"), "Config");
  // eg. the Terminal permission lost: its section failed with 403.
  assert.equal(availableView("Terminals", tabs, "Config"), "Config");
  assert.equal(availableView("Inspect", tabs, "Config"), "Config");
  assert.equal(
    availableView(
      "Log",
      [{ value: "Log", hidden: true }, { value: "Inspect" }],
      "Log",
    ),
    "Inspect",
  );
  // Nothing usable: the fallback.
  assert.equal(
    availableView("Log", [{ value: "Log", disabled: true }], "Log"),
    "Log",
  );
});

test("the per entity keys of earlier versions are found, nothing else", () => {
  for (const key of [
    "swarm-66f-task-abcdef-tabs-v2",
    "swarm-66f-node-worker-1-tabs-v1",
    "server-66f-postgres-tabs-v2",
    "stack-66f-web-tabs-v2",
    "deployment-66f-tab-v2",
    "sync-66f-tab-v1",
    '{"type":"Server","params":{"server":"66f"}}-selected-terminal-v1',
  ]) {
    assert.equal(isStaleViewKey(key), true, key);
  }
  for (const key of [
    tabsViewKey("container"),
    tabsViewKey("deployment"),
    "user-66f/stack-66f-update-v1",
    "stack-66f-show",
    "stack-66f-log-services-v1",
    "server-info-view-v1",
    "log-timestamps-v1",
  ]) {
    assert.equal(isStaleViewKey(key), false, key);
  }
});

test("clearing removes only the stale keys", () => {
  const store = new Map([
    ["swarm-1-task-2-tabs-v2", "1"],
    ["deployment-1-tab-v2", "1"],
    ["container-tabs-v3", "1"],
    ["user-1/stack-1-update-v1", "1"],
  ]);
  const storage = {
    get length() {
      return store.size;
    },
    key: (i) => [...store.keys()][i] ?? null,
    removeItem: (key) => store.delete(key),
  };
  assert.equal(clearStaleViewKeys(storage), 2);
  assert.deepEqual(
    [...store.keys()],
    ["container-tabs-v3", "user-1/stack-1-update-v1"],
  );
});
