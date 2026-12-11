// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  BATCH_NOT_FOUND,
  batchFailed,
  batchNotFound,
  batchPermissionNeeded,
  batchPermissionRefusal,
} from "./batch.ts";

// As Core checks them: `resource::delete` and CommitSync ask Write,
// `check_execution_target` asks Execute for every execution, and so
// do the Refresh / Check writes.
test("deleting and committing need Write, the rest Execute", () => {
  for (const request of [
    "DeleteResourceSync",
    "DeleteStack",
    "DeleteServer",
    "CommitSync",
  ]) {
    assert.equal(batchPermissionNeeded(request), "Write", request);
  }
  for (const request of [
    "RunSync",
    "RefreshResourceSyncPending",
    "CheckStackForUpdate",
    "CheckDeploymentForUpdate",
    "DeployStack",
    "DestroyDeployment",
    "PruneImages",
    "RunBuild",
    "TestAlerter",
  ]) {
    assert.equal(batchPermissionNeeded(request), "Execute", request);
  }
});

test("a request is refused below the permission it needs", () => {
  assert.equal(batchPermissionRefusal("Write", "Write"), undefined);
  assert.match(batchPermissionRefusal("Execute", "Write"), /Needs Write/);
  assert.match(batchPermissionRefusal("Read", "Write"), /Needs Write/);
  assert.equal(batchPermissionRefusal("Write", "Execute"), undefined);
  assert.equal(batchPermissionRefusal("Execute", "Execute"), undefined);
  assert.match(batchPermissionRefusal("Read", "Execute"), /Needs Execute/);
  assert.match(batchPermissionRefusal("None", "Execute"), /Needs Execute/);
  assert.match(batchPermissionRefusal(undefined, "Execute"), /Needs Execute/);
});

test("the failed requests of a batch, by resource", () => {
  const ok = { status: "fulfilled" };
  const failed = { status: "rejected" };
  assert.deepEqual(batchFailed(["a", "b", "c"], [ok, failed, ok]), ["b"]);
  assert.deepEqual(batchFailed(["a", "b"], [ok, ok]), []);
  assert.deepEqual(batchFailed(["a", "b"], [failed, failed]), ["a", "b"]);
  assert.deepEqual(batchFailed([], []), []);
});

// The selection is kept by name and outlives its rows: a resource
// deleted or renamed since it was selected is missing from Core's list
// of the selected names, and only the Deselect button can drop it.
test("the selected resources Core no longer lists are not found", () => {
  // Not answered yet: nothing is known to be missing.
  assert.deepEqual(batchNotFound(["a", "b"], undefined), []);
  assert.deepEqual(batchNotFound(["a", "b", "c"], ["c", "a"]), ["b"]);
  assert.deepEqual(batchNotFound(["a"], []), ["a"]);
  assert.deepEqual(batchNotFound(["a", "b"], ["a", "b"]), []);
  assert.deepEqual(batchNotFound([], ["a"]), []);
  assert.match(BATCH_NOT_FOUND, /deleted or renamed/);
});
