// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { knownTagIds } from "./tags.ts";

const tag = (id) => ({ _id: { $oid: id }, name: id });

test("a deleted tag's id leaves the filter once the tags load", () => {
  const filter = ["a", "deleted", "b"];
  assert.deepEqual(knownTagIds(filter, [tag("a"), tag("b")]), ["a", "b"]);
  // Every one deleted: no tag filter at all (not a 404 for each list).
  assert.deepEqual(knownTagIds(["deleted"], [tag("a")]), []);
  assert.deepEqual(knownTagIds(["deleted"], []), []);
});

test("the filter is kept as it is until the tags load", () => {
  const filter = ["a", "deleted"];
  assert.equal(knownTagIds(filter, undefined), filter);
});

test("the same filter comes back when every tag is known", () => {
  const filter = ["b", "a"];
  assert.equal(knownTagIds(filter, [tag("a"), tag("b"), tag("c")]), filter);
  const empty = [];
  assert.equal(knownTagIds(empty, [tag("a")]), empty);
});
