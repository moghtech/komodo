// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { clearLocalDrafts, shownDraft, userDraftKey } from "./drafts.ts";

/** A localStorage holding `keys`, in place of the browser's. */
function withStorage(keys, run) {
  const items = new Map(keys.map((key) => [key, "x"]));
  const storage = {
    get length() {
      return items.size;
    },
    key: (i) => [...items.keys()][i] ?? null,
    removeItem: (key) => items.delete(key),
  };
  const before = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    value: storage,
    configurable: true,
  });
  try {
    run();
  } finally {
    if (before) Object.defineProperty(globalThis, "localStorage", before);
    else delete globalThis.localStorage;
  }
  return [...items.keys()].sort();
}

const A = (key) => userDraftKey("a", key);
const B = (key) => userDraftKey("b", key);

test("the custom terminal commands are cleared with their user's drafts", () => {
  const left = withStorage(
    [
      A("server-commands-v2"),
      A("container-commands-v2"),
      A("stack-1-update-v2"),
      B("server-commands-v2"),
      B("container-commands-v2"),
      "tags-v0",
    ],
    () => clearLocalDrafts({ userIds: ["a"] }),
  );
  assert.deepEqual(
    left,
    [B("container-commands-v2"), B("server-commands-v2"), "tags-v0"].sort(),
  );
});

test("the custom commands an earlier version kept for every user go", () => {
  // Stored under no user, shown to whoever opened a terminal picker.
  const left = withStorage(
    [
      "server-commands-v2",
      "container-commands-v2",
      "stack-1-update-v2",
      A("server-commands-v2"),
      "log-timestamps-v1",
      "server-info-view-v1",
    ],
    () => clearLocalDrafts({ unscopedOnly: true }),
  );
  assert.deepEqual(
    left,
    [A("server-commands-v2"), "log-timestamps-v1", "server-info-view-v1"].sort(),
  );
});

test("a read only page shows no draft, which stays stored", () => {
  // A config draft kept from a session with Write: shown while the
  // page can be saved, else the config as Core sends it (masked
  // without Write), not the draft under "Unsaved changes".
  const draft = { environment: "DB_PASSWORD=hunter2" };
  assert.equal(shownDraft(draft, false, {}), draft);
  assert.deepEqual(shownDraft(draft, true, {}), {});
  // A file edit of an Info tab.
  assert.equal(shownDraft("FROM alpine", false, undefined), "FROM alpine");
  assert.equal(shownDraft("FROM alpine", true, undefined), undefined);
});
