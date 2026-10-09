// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  changesServerResourceCounts,
  countByServer,
} from "./server-resource-counts.ts";

test("resources are counted per server", () => {
  const item = (server_id) => ({ info: { server_id } });
  assert.deepEqual(
    countByServer([
      [item("a"), item("b"), item("a")],
      [item("a"), item(""), item(undefined)],
      [],
    ]),
    { a: 3, b: 1 },
  );
});

test("only creates, deletes, moves and sync runs refetch the counts", () => {
  for (const op of [
    "CreateStack",
    "CopyDeployment",
    "DeleteRepo",
    "UpdateStack",
    "RunSync",
  ]) {
    assert.equal(changesServerResourceCounts(op), true, op);
  }
  for (const op of [
    "DeployStack",
    "Deploy",
    "RenameStack",
    "PullRepo",
    "UpdateServer",
    "CreateBuild",
  ]) {
    assert.equal(changesServerResourceCounts(op), false, op);
  }
});
