// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  ALERT_TYPE_TARGETS,
  OPERATION_TARGETS,
  alertTypesOf,
  operationsOf,
} from "./targets.ts";

// The generated types, as `typeshare` wrote them.
const TYPES = readFileSync(
  new URL("../../../client/core/ts/src/types.ts", import.meta.url),
  "utf8",
);

function operationValues() {
  const body = TYPES.slice(TYPES.indexOf("export enum Operation {"));
  return [...body.slice(0, body.indexOf("\n}")).matchAll(/^\t(\w+) = "/gm)].map(
    (m) => m[1],
  );
}

function alertTypes() {
  const start = TYPES.indexOf("export type AlertData = ");
  // The variants end where the next top level declaration starts.
  const body = TYPES.slice(start, TYPES.indexOf("\n\n", start));
  return [...body.matchAll(/^\t\| \{ type: "(\w+)"/gm)].map((m) => m[1]);
}

test("every Operation of the generated types has its target type", () => {
  const generated = operationValues();
  assert.ok(generated.length > 100);
  assert.deepEqual(Object.keys(OPERATION_TARGETS).sort(), generated.sort());
});

test("every alert type of the generated types has its target types", () => {
  const generated = alertTypes();
  assert.equal(generated.length, 24);
  assert.deepEqual(Object.keys(ALERT_TYPE_TARGETS).sort(), generated.sort());
});

test("the filters offer what the hand kept lists missed", () => {
  // Actions had no operations at all.
  assert.deepEqual(operationsOf("Action"), [
    "CreateAction",
    "UpdateAction",
    "RenameAction",
    "DeleteAction",
    "RunAction",
    "CancelAction",
  ]);
  assert.ok(operationsOf("Stack").includes("PullStack"));
  assert.ok(operationsOf(undefined).includes("CreateVariable"));
  assert.ok(!operationsOf(undefined).includes("None"));
  assert.deepEqual(alertTypesOf("Procedure"), [
    "ScheduleRun",
    "ProcedureFailed",
  ]);
  assert.ok(alertTypesOf(undefined).includes("ActionFailed"));
  assert.ok(alertTypesOf(undefined).includes("Custom"));
  assert.deepEqual(alertTypesOf("Builder"), []);
});
