// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  attemptedKeyNote,
  copyServerNote,
  pinnedPublicKey,
  removesPostQuantumKey,
  savedPostQuantumKey,
} from "./server-identity.ts";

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

test("the public key field shows the post-quantum key pinned with the key", () => {
  assert.equal(pinnedPublicKey(undefined), "");
  assert.equal(pinnedPublicKey({}), "");
  assert.equal(pinnedPublicKey({ public_key: "key" }), "key");
  assert.equal(
    pinnedPublicKey({ public_key: "key", public_key_post_quantum: "" }),
    "key",
  );
  assert.equal(
    pinnedPublicKey({ public_key: "key", public_key_post_quantum: "fp" }),
    "key.fp",
  );
  // No key, no pin: a fingerprint alone is nothing to save.
  assert.equal(
    pinnedPublicKey({ public_key: "", public_key_post_quantum: "fp" }),
    "",
  );
});

test("the badge under the field tells about the saved key only", () => {
  const enrolled = { public_key: "key", public_key_post_quantum: "fp" };
  // The saved key, also while its fingerprint is edited or taken out:
  // the badge tells what is saved until Save.
  for (const given of ["key.fp", "key", " key.fp\n", "key.other"]) {
    assert.equal(savedPostQuantumKey(enrolled, given), "fp", given);
  }
  // Saved without a post-quantum key: "Not post-quantum enrolled".
  for (const info of [
    { public_key: "key" },
    { public_key: "key", public_key_post_quantum: "" },
  ]) {
    assert.equal(savedPostQuantumKey(info, "key"), "");
    assert.equal(savedPostQuantumKey(info, "key.fp"), "");
  }
  // Another key, or none saved: no badge.
  for (const [info, given] of [
    [enrolled, "other.fp"],
    [enrolled, "other"],
    [enrolled, ""],
    [enrolled, undefined],
    [{ public_key: "" }, ""],
    [{ public_key: "", public_key_post_quantum: "fp" }, ".fp"],
    [{}, "key"],
    [undefined, "key"],
  ]) {
    assert.equal(
      savedPostQuantumKey(info, given),
      undefined,
      `${JSON.stringify(info)} ${given}`,
    );
  }
});

test("the field shows the badge of the saved key under the input", () => {
  const config = readFileSync(
    new URL("../resources/server/config.tsx", import.meta.url),
    "utf8",
  );
  assert.match(
    config,
    /const postQuantum = savedPostQuantumKey\(server\?\.info, publicKey\);/,
  );
  assert.match(
    config,
    /description: postQuantum !== undefined && \(\s*<PostQuantumEnrollment fingerprint=\{postQuantum\} \/>/,
  );
});

test("the field's form is the one Core stores a Server's key in", () => {
  const resource = readFileSync(
    new URL("../../../bin/core/src/resource/server.rs", import.meta.url),
    "utf8",
  );
  // `PeripheryKey::shown`: the key, mogh_pki's separator (`.`), the
  // fingerprint. `PeripheryKey::split` reads it back.
  assert.match(
    resource,
    /pub fn shown\(self\) -> String \{[\s\S]*?self\.public_key,\s+mogh_pki::pq::HYBRID_SEPARATOR,\s+self\.post_quantum/,
  );
  const entity = readFileSync(
    new URL("../../../client/core/rs/src/entities/server.rs", import.meta.url),
    "utf8",
  );
  assert.match(entity, /pub public_key_post_quantum: String,/);
});

test("the confirm dialog says when the saved key came back with another post-quantum key", () => {
  // Another post-quantum key, or none, for the saved public key: all
  // that somebody has who computed the private key.
  assert.match(
    attemptedKeyNote("key.fp", "key.other"),
    /^The saved public key, with another post-quantum key\. Confirm it only if/,
  );
  // None is proved by a Periphery before v2.4, and by one whose private
  // key is from before it and can't be written (read-only, or inline).
  assert.match(
    attemptedKeyNote("key.fp", "key"),
    /^The saved public key, without its post-quantum key\. Confirm it only if this Periphery was downgraded, or its private key was replaced/,
  );
  // Another public key is what the dialog shows, a reinstall as before.
  assert.equal(attemptedKeyNote("key.fp", "other.fp"), undefined);
  assert.equal(attemptedKeyNote("key.fp", "other"), undefined);
  assert.equal(attemptedKeyNote("key", "other.fp"), undefined);
  // A Server without a post-quantum key refuses no login for one.
  assert.equal(attemptedKeyNote("key", "key.fp"), undefined);
  assert.equal(attemptedKeyNote("key", "key"), undefined);
  // Nothing saved, nothing tried.
  assert.equal(attemptedKeyNote("", "key.fp"), undefined);
  assert.equal(attemptedKeyNote(undefined, "key.fp"), undefined);
  assert.equal(attemptedKeyNote("key.fp", undefined), undefined);
  assert.equal(attemptedKeyNote("key.fp", "key.fp"), undefined);
});

test("only the saved key given without its fingerprint removes the post-quantum key", () => {
  // The confirm of a login which proved none, and the field saved with
  // the fingerprint taken out.
  assert.equal(removesPostQuantumKey("key.fp", "key"), true);
  assert.equal(removesPostQuantumKey("key.fp", " key\n"), true);
  for (const [saved, given] of [
    // With a fingerprint: Core saves that pair.
    ["key.fp", "key.fp"],
    ["key.fp", "key.other"],
    // Another key replaces the pair without the flag.
    ["key.fp", "other"],
    ["key.fp", "other.fp"],
    // No post-quantum key to remove.
    ["key", "key"],
    ["key", "key.fp"],
    ["", "key"],
    [undefined, "key"],
    // Clearing the key needs no flag either.
    ["key.fp", ""],
    ["key.fp", undefined],
  ]) {
    assert.equal(
      removesPostQuantumKey(saved, given),
      false,
      `${saved} ${given}`,
    );
  }
});

test("the confirm dialog sends the flag exactly when its note says so", () => {
  for (const [saved, attempted] of [
    ["key.fp", "key"],
    ["key.fp", "key.other"],
    ["key.fp", "other"],
    ["key", "key.fp"],
    ["key", "key"],
    ["key.fp", "key.fp"],
    [undefined, "key"],
  ]) {
    const note = attemptedKeyNote(saved, attempted) ?? "";
    assert.equal(
      removesPostQuantumKey(saved, attempted),
      note.includes("without its post-quantum key"),
      `${saved} ${attempted}`,
    );
  }
});

test("both callers of UpdateServerPublicKey send the flag Core takes", () => {
  const source = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
  // The confirm dialog: the saved key against the one it shows, which
  // is the one tried when it opened.
  const dialog = source("../resources/server/confirm-pubkey.tsx");
  assert.match(
    dialog,
    /remove_post_quantum: removesPostQuantumKey\(\s*server\.info\.public_key,\s*key,\s*\)/,
  );
  assert.match(dialog, /const key = shown \?\? attempted;/);
  assert.match(dialog, /public_key: key,/);
  // The field: the pinned key it shows against what is saved.
  assert.match(
    source("../resources/server/config.tsx"),
    /remove_post_quantum: removesPostQuantumKey\(\s*pinned,\s*publicKey,\s*\)/,
  );
  // Optional in the request, off by default.
  assert.match(
    source("../../../client/core/rs/src/api/write/server.rs"),
    /#\[serde\(default\)\]\s+pub remove_post_quantum: bool,/,
  );
  // Core: the Server's key given alone keeps the post-quantum key
  // unless the flag is set.
  assert.match(
    source("../../../bin/core/src/api/write/server.rs"),
    /let not_removed = given\.post_quantum\.is_empty\(\)\s+&& !pinned\.is_empty\(\)\s+&& !remove_post_quantum;/,
  );
});
