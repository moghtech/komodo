// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  resourceMultiSelectOptions,
  resourceSelectorParams,
} from "./resource-options.ts";

const slack = { id: "6730c0ffee0000000000aaaa", name: "slack" };
const discord = { id: "6730c0ffee0000000000bbbb", name: "discord" };
const ntfy = { id: "6730c0ffee0000000000cccc", name: "ntfy" };

test("a saved stage's Alerters show by name", () => {
  // Core stores the picked Alerters by id.
  assert.deepEqual(
    resourceMultiSelectOptions([slack.id], [slack], [discord]),
    [
      { value: slack.id, label: "slack" },
      { value: discord.id, label: "discord" },
    ],
  );
  // Not resolved (yet, or deleted): the value itself.
  assert.deepEqual(resourceMultiSelectOptions([ntfy.id], undefined, []), [
    { value: ntfy.id, label: ntfy.id },
  ]);
});

test("an Alerter already picked isn't offered again", () => {
  // By id (saved) or by name (picked before the save).
  for (const value of [slack.id, slack.name]) {
    const options = resourceMultiSelectOptions([value], [slack], [slack, ntfy]);
    assert.deepEqual(options, [
      { value, label: "slack" },
      { value: ntfy.id, label: "ntfy" },
    ]);
  }
});

test("a new pick is valued by id", () => {
  assert.deepEqual(resourceMultiSelectOptions([], [], [discord, ntfy]), [
    { value: discord.id, label: "discord" },
    { value: ntfy.id, label: "ntfy" },
  ]);
});

test("a picker's state filter goes to Core where the query has it", () => {
  // New Terminal > Server: only Ok Servers, 10 of them, though the
  // first 10 by name were disabled.
  assert.deepEqual(
    resourceSelectorParams("Server", { terms: [] }, { state: "Ok" }),
    { query: { terms: [], specific: { states: ["Ok"] } }, limit: 10 },
  );
  for (const type of ["Stack", "Deployment"]) {
    assert.deepEqual(
      resourceSelectorParams(type, {}, { state: "running" }).query.specific,
      { states: ["running"] },
    );
  }
  // No `states` in the query: more rows, filtered in the browser.
  const sync = resourceSelectorParams("ResourceSync", {}, { state: "Ok" });
  assert.equal(sync.query.specific, undefined);
  assert.ok(sync.limit > 10);
});

test("a picker fetches a row more for each excluded id", () => {
  // A Server Builder with servers 1..10 picked: "Add Server" had none.
  const ids = Array.from({ length: 10 }, (_, i) => `s${i}`);
  assert.deepEqual(
    resourceSelectorParams("Server", { terms: [] }, { excludeIds: ids }),
    { query: { terms: [] }, limit: 20 },
  );
  assert.deepEqual(resourceSelectorParams("Stack", {}, {}), {
    query: {},
    limit: 10,
  });
});
