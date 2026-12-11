// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";

const SRC = new URL("../", import.meta.url);

/** Every source file of the ui (its tests aside). */
function sources(dir = SRC) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const url = new URL(entry.name + (entry.isDirectory() ? "/" : ""), dir);
    if (entry.isDirectory()) return sources(url);
    return /\.(ts|tsx)$/.test(entry.name) ? [url] : [];
  });
}

test("Komodo's ui offers no token review issuer, as Core refuses them", () => {
  // Core's refusal (D-K5): an issuer with the TokenReview key source
  // can't be created or updated, a stored one is disabled.
  const core = readFileSync(
    new URL("../../../bin/core/src/auth/trusted_issuer.rs", import.meta.url),
    "utf8",
  );
  assert.match(core, /Komodo does not offer token review issuers\./);

  const page = readFileSync(new URL("trusted-issuer.tsx", import.meta.url), {
    encoding: "utf8",
  });
  assert.match(page, /^\s*tokenReview=\{false\}$/m);

  // Nothing else names the source (mogh_ui's page shows a stored one
  // as stored, with its notice).
  const named = sources()
    .flatMap((url) =>
      readFileSync(url, "utf8")
        .split("\n")
        .filter((line) => /token ?review/i.test(line))
        .map((line) => `${url.pathname.split("/src/").pop()}: ${line.trim()}`),
    )
    .filter((line) => !line.startsWith("pages/trusted-issuer.tsx: //"));
  assert.deepEqual(named, ["pages/trusted-issuer.tsx: tokenReview={false}"]);
});
