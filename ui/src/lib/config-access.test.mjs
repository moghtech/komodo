// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  NO_GRANT,
  askedAgain,
  configEditable,
  mustAskAgain,
  resourceGetKey,
  seeLevel,
} from "./config-access.ts";
import { RESOURCE_TARGETS } from "./targets.ts";

const see = (...levels) => levels.reduce(seeLevel, NO_GRANT);

test("the key is the Get each resource's pages read", () => {
  for (const type of RESOURCE_TARGETS) {
    const [request, params] = resourceGetKey(type, "66f");
    const [param] = Object.keys(params);
    assert.deepEqual(params, { [param]: "66f" });
    // The `useFull<Type>` hook beside the resource's components.
    const dir = type === "ResourceSync" ? "sync" : type.toLowerCase();
    const source = readFileSync(
      new URL(`../resources/${dir}/index.tsx`, import.meta.url),
      "utf8",
    );
    assert.match(
      source,
      new RegExp(`useRead\\(\\s*"${request}",\\s*\\{ ${param}: id!? \\}`),
      type,
    );
  }
});

test("a page loaded with Write is editable at once", () => {
  // The permission and the Get are read together when it loads.
  const loaded = see(undefined, "Write");
  assert.deepEqual(loaded, { level: "Write", granted: false });
  assert.equal(mustAskAgain(loaded), false);
  assert.equal(configEditable(true, loaded, 1), true);
  // `ui_write_disabled`, or no Write: never.
  assert.equal(configEditable(false, loaded, 1), false);
  assert.equal(configEditable(false, see("Read"), 1), false);
});

test("Write granted while open waits for the Get asked again", () => {
  // Opened with Read (the config masked), then granted Write.
  const granted = see(undefined, "Read", "Write");
  assert.deepEqual(granted, { level: "Write", granted: true });
  assert.equal(mustAskAgain(granted), true);
  // The masked answer it has: read only.
  assert.equal(configEditable(true, granted, 4), false);
  const asked = askedAgain(granted, 4);
  assert.equal(mustAskAgain(asked), false);
  assert.equal(configEditable(true, asked, 4), false);
  // The answer asked after the grant.
  assert.equal(configEditable(true, asked, 5), true);
  // Asking again once is enough, the level seen again changes nothing.
  assert.equal(askedAgain(asked, 9), asked);
  assert.equal(seeLevel(asked, "Write"), asked);
  // An answer which arrived before asking (asked before the grant)
  // doesn't count: the count is taken when asking.
  const late = askedAgain(granted, 5);
  assert.equal(configEditable(true, late, 5), false);
  assert.equal(configEditable(true, late, 6), true);
});

test("each grant is one, other changes are none", () => {
  for (const levels of [
    ["None", "Write"],
    ["Execute", "Write"],
    // Revoked, then granted again.
    ["Write", "Read", "Write"],
  ]) {
    assert.equal(see(...levels).granted, true, levels.join(" > "));
  }
  for (const levels of [
    ["Read", "Execute"],
    ["Write", "Read"],
    // The permission not known for a moment (eg. evicted): kept.
    ["Write", undefined],
  ]) {
    assert.equal(see(...levels).granted, false, levels.join(" > "));
  }
  assert.equal(see("Read", "Write", undefined).granted, true);
});
