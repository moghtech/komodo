// The license id the ui's package and image name is the workspace's
// (Cargo.toml): `GPL-3.0-or-later`, not the deprecated `GPL-3.0`,
// which license scanners read as "GPL 3.0 only".
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");

test("the ui names the workspace's license", () => {
  const license = read("../Cargo.toml").match(/^license = "(.+)"$/m)?.[1];
  assert.equal(license, "GPL-3.0-or-later");

  assert.equal(JSON.parse(read("package.json")).license, license);
  const lock = JSON.parse(read("package-lock.json"));
  assert.equal(lock.packages[""].license, license);
  // The TS client, linked from the workspace (`file:../client/core/ts`).
  assert.equal(lock.packages["../client/core/ts"].license, license);
  assert.equal(
    JSON.parse(read("../client/core/ts/package.json")).license,
    license,
  );

  const labels = [
    ...read("Dockerfile").matchAll(
      /^LABEL org\.opencontainers\.image\.licenses="(.+)"$/gm,
    ),
  ].map((m) => m[1]);
  assert.deepEqual(labels, [license]);
});
