// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  ALERT_TYPE_TARGETS,
  OPERATION_TARGETS,
  RESOURCE_TARGETS,
  alertTypesOf,
  isResourceType,
  operationsOf,
  resourceTypeOfPath,
  resourceTypeParam,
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
  assert.equal(generated.length, 25);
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
  // K-B-6: Docker unavailable, among the Server alerts.
  assert.ok(alertTypesOf("Server").includes("ServerDockerUnavailable"));
});

function targetTypes() {
  const start = TYPES.indexOf("export type ResourceTarget = ");
  const body = TYPES.slice(start, TYPES.indexOf("\n\n", start));
  return [...body.matchAll(/^\t\| \{ type: "(\w+)"/gm)].map((m) => m[1]);
}

test("the resource types are every target type but System", () => {
  const generated = targetTypes();
  assert.ok(generated.includes("System"));
  assert.deepEqual(
    [...RESOURCE_TARGETS].sort(),
    generated.filter((type) => type !== "System").sort(),
  );
});

test("only a resource type is a resource type", () => {
  for (const type of RESOURCE_TARGETS) assert.equal(isResourceType(type), true);
  // A System alert / update target, and what the resource page derived
  // from urls like /settings/login-providers or a typo.
  for (const type of [
    "System",
    "Setting",
    "Fo",
    "stack",
    "toString",
    "",
    null,
    undefined,
  ]) {
    assert.equal(isResourceType(type), false, String(type));
  }
});

test("a url names a resource type by its path, or none", () => {
  // The paths the links are built with (lib/utils.ts usableResourcePath).
  for (const type of RESOURCE_TARGETS) {
    const path =
      type === "ResourceSync" ? "resource-syncs" : `${type.toLowerCase()}s`;
    assert.equal(resourceTypeOfPath(path), type);
  }
  // These became "Setting", "Fo", "Resource-sync" and "Alert", and the
  // resource page crashed on them.
  for (const path of ["settings", "foo", "resource-sync", "alerts", "s", ""]) {
    assert.equal(resourceTypeOfPath(path), undefined, path);
  }
  assert.equal(resourceTypeOfPath(undefined), undefined);
});

test("a type filter naming no resource type is none", () => {
  const param = (query) => resourceTypeParam(new URLSearchParams(query));
  assert.equal(param("type=Stack&id=x"), "Stack");
  assert.equal(param("type=ResourceSync"), "ResourceSync");
  assert.equal(param("type=System"), undefined);
  assert.equal(param("type=stack"), undefined);
  assert.equal(param("id=x"), undefined);
});
