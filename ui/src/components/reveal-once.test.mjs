// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";

const SRC = new URL("../", import.meta.url);

/** Every source file of the ui which renders a `RevealOnce`. */
function revealing(dir = SRC) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const url = new URL(entry.name + (entry.isDirectory() ? "/" : ""), dir);
    if (entry.isDirectory()) return revealing(url);
    if (!entry.name.endsWith(".tsx")) return [];
    const source = readFileSync(url, "utf8");
    return source.includes("<RevealOnce")
      ? [{ file: url.href.slice(SRC.href.length), source }]
      : [];
  });
}

const count = (source, pattern) => source.match(pattern)?.length ?? 0;

test("a dialog which shows a secret once closes only once it is saved", () => {
  // mogh_ui's RevealOnce with confirmSaved asks "Did you save it?"
  // before its Done closes the dialog, and holds the dialog open
  // (HoldOpen) while the secret shows. Without it a stray click outside
  // the dialog, Escape or its close button closed it, and the private
  // key, the API secret or the onboarding key was gone for good. A new
  // dialog which shows a secret once is checked here too.
  const dialogs = revealing();
  assert.deepEqual(
    [
      "components/api-keys/new.tsx",
      "components/signing-keys/new.tsx",
      "pages/settings/onboarding/new.tsx",
    ].filter((file) => !dialogs.some((dialog) => dialog.file === file)),
    [],
    "the dialogs known to show a secret once are found",
  );
  for (const { file, source } of dialogs) {
    const reveals = count(source, /<RevealOnce\b/g);
    assert.equal(
      count(source, /<RevealOnce\s+confirmSaved\s/g),
      reveals,
      `${file}: each RevealOnce has confirmSaved`,
    );
    assert.equal(
      count(source, /<HoldOpen\.Provider value=\{setHeld\}>/g),
      reveals,
      `${file}: each RevealOnce is inside the dialog's HoldOpen`,
    );
    assert.match(
      source,
      /const \{ held, setHeld \} = useHoldOpen\(\);/,
      `${file}: useHoldOpen`,
    );
    for (const prop of [
      "closeOnClickOutside",
      "closeOnEscape",
      "withCloseButton",
    ]) {
      assert.match(
        source,
        new RegExp(`\\s${prop}=\\{!held\\}\\s`),
        `${file}: ${prop}`,
      );
    }
  }
});
