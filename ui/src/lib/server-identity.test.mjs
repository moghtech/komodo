// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { copyServerNote } from "./server-identity.ts";

test("the copy dialog says the address needs Write on the source", () => {
  for (const level of ["None", "Read", "Execute"]) {
    assert.equal(
      copyServerNote(level),
      "Without Write on the source, the copy gets no address.",
    );
  }
  assert.equal(copyServerNote("Write"), undefined);
  // Not known yet: nothing, rather than the note flashing for a writer.
  assert.equal(copyServerNote(undefined), undefined);
});

test("the note is Core's copy rule", () => {
  const write = readFileSync(
    new URL("../../../bin/core/src/api/write/server.rs", import.meta.url),
    "utf8",
  );
  // `copied_config(source, can_write)`, `can_write` the level >= Write.
  assert.match(write, /if !can_write \{\s+config\.address = None;/);
  assert.match(write, /\.level\s+>= PermissionLevel::Write;/);
});
