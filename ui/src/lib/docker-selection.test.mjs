// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { dockerSelectKey, keepRowSelection } from "./docker-selection.ts";

const rows = (server, names) =>
  names.map((name) => dockerSelectKey(server, name));

test("rows picked on another Server leave the selection", () => {
  // Three volumes picked on Server A, then one on Server B: B's
  // "Delete" deleted all four.
  const selected = [...rows("a", ["v1", "v2", "v3"]), ...rows("b", ["v9"])];
  assert.deepEqual(
    keepRowSelection(selected, rows("b", ["v8", "v9"])),
    rows("b", ["v9"]),
  );
  // Before B's rows load, nothing of A's is kept either.
  assert.deepEqual(keepRowSelection(rows("a", ["v1"]), []), []);
});

test("rows of another page of /containers leave the selection", () => {
  const page1 = [...rows("a", ["c1"]), ...rows("b", ["c2"])];
  const page2 = [...rows("a", ["c3"]), ...rows("c", ["c4"])];
  assert.deepEqual(keepRowSelection(page1, page2), []);
});

test("the selection stays as it is while every key is a row", () => {
  const selected = rows("a", ["c1", "c2"]);
  assert.equal(
    keepRowSelection(selected, rows("a", ["c0", "c1", "c2"])),
    selected,
  );
  const none = [];
  assert.equal(keepRowSelection(none, rows("a", ["c1"])), none);
});

test("a key is the server id and the name", () => {
  assert.equal(dockerSelectKey("66f0", "my app"), "66f0 my app");
});
