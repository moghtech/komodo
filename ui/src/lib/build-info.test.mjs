// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { builtDockerfileView } from "./build-info.ts";

test("the built dockerfile shows where it isn't the file above", () => {
  // A UI defined dockerfile: no file above.
  assert.equal(builtDockerfileView("FROM alpine", undefined), "shown");
  // The file changed since the build.
  assert.equal(builtDockerfileView("FROM alpine", "FROM debian"), "shown");
  // The file as built: said, not shown twice.
  assert.equal(builtDockerfileView("FROM alpine", "FROM alpine"), "same");
  // Not recorded (or withheld without Write / Inspect).
  assert.equal(builtDockerfileView(undefined, "FROM alpine"), "none");
  assert.equal(builtDockerfileView("", undefined), "none");
});
