// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  deletedResourceName,
  rememberDeletedResource,
} from "./deleted-resources.ts";

test("a deleted resource keeps its name, by id", () => {
  assert.equal(deletedResourceName("a1"), undefined);
  rememberDeletedResource({ _id: { $oid: "a1" }, name: "sync-a" });
  assert.equal(deletedResourceName("a1"), "sync-a");
  // Not a resource (a failed or unexpected answer): nothing kept.
  for (const answer of [undefined, null, "", {}, { name: "x" }, { _id: {} }]) {
    rememberDeletedResource(answer);
  }
  assert.equal(deletedResourceName("undefined"), undefined);
});

test("only the last deletes are kept", () => {
  for (let i = 0; i < 150; i++) {
    rememberDeletedResource({ _id: { $oid: `id-${i}` }, name: `name-${i}` });
  }
  assert.equal(deletedResourceName("id-0"), undefined);
  assert.equal(deletedResourceName("id-49"), undefined);
  assert.equal(deletedResourceName("id-50"), "name-50");
  assert.equal(deletedResourceName("id-149"), "name-149");
});
