// The release date the supporter badge compares supporter keys with is
// package.json's `releaseDate`, set with the version, never the day of
// the build: a rebuild of a release keeps the badge its key covers.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  copyFileSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { loadConfigFromFile } from "vite";

const dir = import.meta.dirname;
const packageJson = JSON.parse(
  readFileSync(path.join(dir, "package.json"), "utf8"),
);

/** vite.config.ts of `root` as `vite build --mode <mode>` loads it. */
const load = (mode, root = dir) =>
  loadConfigFromFile(
    { command: "build", mode },
    path.join(root, "vite.config.ts"),
    root,
    "silent",
  );

test("the build's release date is package.json's releaseDate", async () => {
  assert.match(packageJson.releaseDate, /^\d{4}-\d{2}-\d{2}$/);
  for (const mode of ["production", "development"]) {
    const { config } = await load(mode);
    assert.equal(
      config.define.__RELEASE_DATE__,
      JSON.stringify(packageJson.releaseDate),
    );
  }
});

test("a production build without a releaseDate fails", async () => {
  // Beside the real config, so its imports resolve from ui/node_modules.
  const scratch = mkdtempSync(path.join(dir, ".release-date-test-"));
  try {
    copyFileSync(
      path.join(dir, "vite.config.ts"),
      path.join(scratch, "vite.config.ts"),
    );
    const { releaseDate: _, ...withoutDate } = packageJson;
    // An earlier release, built today: its own date.
    writeFileSync(
      path.join(scratch, "package.json"),
      JSON.stringify({ ...withoutDate, releaseDate: "2025-01-31" }),
    );
    const { config: earlier } = await load("production", scratch);
    assert.equal(earlier.define.__RELEASE_DATE__, JSON.stringify("2025-01-31"));
    writeFileSync(
      path.join(scratch, "package.json"),
      JSON.stringify(withoutDate),
    );
    await assert.rejects(load("production", scratch), /No "releaseDate"/);
    // The dev server falls back to today.
    const { config } = await load("development", scratch);
    assert.equal(
      config.define.__RELEASE_DATE__,
      JSON.stringify(new Date().toISOString().slice(0, 10)),
    );
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
});
