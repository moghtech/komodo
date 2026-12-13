// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { swarmNodeKey, swarmNodeLabels } from "./swarm-nodes.ts";

const nodes = [
  { ID: "aaaaaaaaaaaaaaaaaaaa", Hostname: "worker-1" },
  // worker-1 rejoined after a reinstall: the old entry stays, Down.
  { ID: "bbbbbbbbbbbbbbbbbbbb", Hostname: "worker-1" },
  { ID: "cccccccccccccccccccc", Hostname: "manager-1" },
];

test("nodes are keyed by id, so two with one hostname are two rows", () => {
  assert.deepEqual(nodes.map(swarmNodeKey), [
    "aaaaaaaaaaaaaaaaaaaa",
    "bbbbbbbbbbbbbbbbbbbb",
    "cccccccccccccccccccc",
  ]);
  assert.equal(swarmNodeKey({ Hostname: "x" }), "x");
});

test("a shared hostname is told apart by a short id", () => {
  assert.deepEqual(
    swarmNodeLabels(nodes, ["aaaaaaaaaaaaaaaaaaaa", "cccccccccccccccccccc"]),
    ["worker-1 (aaaaaaaaaaaa)", "manager-1"],
  );
  assert.deepEqual(swarmNodeLabels(nodes, ["zzz"]), ["zzz"]);
});
