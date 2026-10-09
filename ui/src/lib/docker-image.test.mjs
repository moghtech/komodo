// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { fmtDeploymentImage } from "./docker-image.ts";

test("only a trailing tag or digest is cut", () => {
  assert.equal(
    fmtDeploymentImage("registry.local:5000/app:1.2", undefined, false),
    "registry.local:5000/app",
  );
  assert.equal(
    fmtDeploymentImage("registry.local:5000/app", undefined, false),
    "registry.local:5000/app",
  );
  assert.equal(fmtDeploymentImage("nginx:1.27", undefined, false), "nginx");
  assert.equal(
    fmtDeploymentImage("ghcr.io/org/app:1@sha256:abcdef", undefined),
    "ghcr.io/org/app:1",
  );
  assert.equal(
    fmtDeploymentImage("ghcr.io/org/app@sha256:abcdef", undefined, false),
    "ghcr.io/org/app",
  );
});

test("an image id shows the configured image, else its short id", () => {
  const id = "sha256:0123456789abcdef0123456789";
  assert.equal(fmtDeploymentImage(id, "app:latest"), "app:latest");
  assert.equal(fmtDeploymentImage(id, undefined), "sha256:0123456789ab");
  assert.equal(fmtDeploymentImage(undefined, undefined), undefined);
});
