// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { webhookPath } from "./webhook.ts";

const byId = { idOrName: "Id", id: "66f0c0ffee", name: "my app" };
const byName = { ...byId, idOrName: "Name" };

test("a branch with a slash stays one path segment", () => {
  // Core routes `/procedure/{id}/{branch}`: `release/2.4` unencoded
  // made it `/procedure/<id>/release/2.4`, which matched nothing.
  assert.equal(
    webhookPath("procedure", byId, "release/2.4"),
    "/procedure/66f0c0ffee/release%2F2.4",
  );
  assert.equal(
    webhookPath("action", byName, "feat#1?x"),
    "/action/my%20app/feat%231%3Fx",
  );
  // The 'any branch' sentinel is unchanged.
  assert.equal(
    webhookPath("action", byId, "__ANY__"),
    "/action/66f0c0ffee/__ANY__",
  );
});

test("the other webhook paths", () => {
  assert.equal(webhookPath("build", byName), "/build/my%20app");
  assert.equal(webhookPath("repo", byId, "pull"), "/repo/66f0c0ffee/pull");
  assert.equal(
    webhookPath("sync", { ...byName, name: undefined }, "refresh"),
    "/sync/.../refresh",
  );
});
