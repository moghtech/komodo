// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  ADMIN_ONLY_STAGE_EXECUTIONS,
  sendAlertAlertersRequired,
  stageExecutionTypes,
} from "./procedure.ts";

// Where Core refuses them for a non admin.
const CORE = readFileSync(
  new URL("../../../bin/core/src/resource/procedure.rs", import.meta.url),
  "utf8",
);

function coreList(label) {
  const start = CORE.indexOf(`${label}: [`, CORE.indexOf("check_execution_perms!("));
  assert.ok(start > 0, label);
  const body = CORE.slice(start, CORE.indexOf("],", start));
  return [...body.matchAll(/^\s+\(?(\w+)/gm)].map((m) => m[1]);
}

test("the admin only stage executions are Core's", () => {
  const core = [...coreList("batch_admin"), ...coreList("admin_only")];
  assert.equal(core.length, 18);
  assert.deepEqual([...ADMIN_ONLY_STAGE_EXECUTIONS].sort(), core.sort());
});

test("a non admin isn't offered what Core refuses them", () => {
  const types = ["None", "Deploy", "BatchDeploy", "SendAlert", "RotateCoreKeys"];
  assert.deepEqual(stageExecutionTypes(types, false), ["Deploy", "SendAlert"]);
  assert.deepEqual(stageExecutionTypes(types, true), [
    "Deploy",
    "BatchDeploy",
    "SendAlert",
    "RotateCoreKeys",
  ]);
});

test("a non admin's SendAlert stage must list its Alerters", () => {
  assert.equal(sendAlertAlertersRequired([], false), true);
  assert.equal(sendAlertAlertersRequired(undefined, false), true);
  assert.equal(sendAlertAlertersRequired(["slack"], false), false);
  assert.equal(sendAlertAlertersRequired([], true), false);
});
