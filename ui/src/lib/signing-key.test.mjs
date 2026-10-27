// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { signingKeySnippet } from "./signing-key.ts";

// A pkcs8 Ed25519 private key (base64 der), what CreateSigningKey returns.
const PRIVATE_DER =
  "MC4CAQAwBQYDK2VwBCIEIHv+2sRufwLq0xJwfKqDxg5jq4Z0dM6K2dG0pdh0PLhj";

test("the snippet reads the key, or the key file when none is shown", () => {
  assert.equal(
    signingKeySnippet({
      address: "https://komodo.example.com",
      privateKey: PRIVATE_DER,
    }),
    `KOMODO_ADDRESS="https://komodo.example.com"\nKOMODO_SIGNING_KEY="${PRIVATE_DER}"`,
  );
  assert.equal(
    signingKeySnippet({ address: "https://komodo.example.com" }),
    `KOMODO_ADDRESS="https://komodo.example.com"\nKOMODO_SIGNING_KEY="file:/path/to/komodo.key"`,
  );
});
