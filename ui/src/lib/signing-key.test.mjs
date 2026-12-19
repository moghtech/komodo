// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { generateSigningKey, signingKeys } from "mogh_auth_client";
import {
  BROWSER_KEY_PAIR_ERROR,
  ENROLLED_LABEL,
  newSigningKeyRequest,
  postQuantumLabel,
  signingKeySnippet,
} from "./signing-key.ts";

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

test("a badge without a header says what the key is enrolled for", () => {
  // The words of the create dialog's switch.
  assert.equal(postQuantumLabel("fp"), ENROLLED_LABEL);
  assert.equal(ENROLLED_LABEL, "Post-quantum enrolled");
  for (const fingerprint of ["", null, undefined]) {
    assert.equal(postQuantumLabel(fingerprint), "Not post-quantum enrolled");
  }
});

/** A `generate` the request must not call. */
const NOT_CALLED = async () => {
  throw new Error("No key pair is made when Core makes it or one is given");
};

test("a given public key is sent as it is, whether enrolled or not", async () => {
  const pair = await generateSigningKey();
  const fingerprint = "A".repeat(43) + "=";
  for (const enrolled of [true, false]) {
    for (const publicKey of [
      pair.publicKey,
      `${pair.publicKey}.${fingerprint}`,
    ]) {
      assert.deepEqual(
        await newSigningKeyRequest({
          publicKey,
          enrolled,
          generate: NOT_CALLED,
        }),
        { public_key: publicKey },
      );
    }
  }
});

test("enrolled, Core makes the pair: the public key is left empty", async () => {
  assert.deepEqual(
    await newSigningKeyRequest({
      publicKey: "",
      enrolled: true,
      generate: NOT_CALLED,
    }),
    { public_key: "" },
  );
});

test("not enrolled, the browser makes the pair and Core gets its public key alone", async () => {
  const request = await newSigningKeyRequest({
    publicKey: "",
    enrolled: false,
    generate: generateSigningKey,
  });
  // Base64 spki der of an Ed25519 key, without `.<fingerprint>`.
  assert.match(request.public_key, /^MCowBQYDK2VwAyEA[A-Za-z0-9+/]{43}=$/);
  // The private key shown once is the one of that public key.
  assert.equal(
    (await signingKeys(request.private_key)).publicKey,
    request.public_key,
  );
  // Also where the runtime has ML-DSA-65 (the fingerprint is then
  // known): the public key goes alone.
  const withFingerprint = await newSigningKeyRequest({
    publicKey: "",
    enrolled: false,
    generate: async () => ({
      privateKey: "private",
      publicKey: "public",
      postQuantumFingerprint: "fingerprint",
      hybridPublicKey: "public.fingerprint",
    }),
  });
  assert.deepEqual(withFingerprint, {
    public_key: "public",
    private_key: "private",
  });
  // A new pair each time.
  const again = await newSigningKeyRequest({
    publicKey: "",
    enrolled: false,
    generate: generateSigningKey,
  });
  assert.notEqual(again.private_key, request.private_key);
});

test("a browser which can't make the pair gets the error which says what to do", async () => {
  // No Ed25519 in WebCrypto: what an older browser's generateKey does.
  const unsupported = new DOMException(
    "Unrecognized algorithm name",
    "NotSupportedError",
  );
  await assert.rejects(
    newSigningKeyRequest({
      publicKey: "",
      enrolled: false,
      generate: async () => {
        throw unsupported;
      },
    }),
    (e) => e.message === BROWSER_KEY_PAIR_ERROR && e.cause === unsupported,
  );
  // No WebCrypto at all: Komodo over plain http on another host than
  // localhost, where the browser has no `crypto.subtle`.
  const crypto = Object.getOwnPropertyDescriptor(globalThis, "crypto");
  Object.defineProperty(globalThis, "crypto", {
    value: {},
    configurable: true,
  });
  try {
    await assert.rejects(
      newSigningKeyRequest({
        publicKey: "",
        enrolled: false,
        generate: generateSigningKey,
      }),
      (e) => e.message === BROWSER_KEY_PAIR_ERROR,
    );
  } finally {
    Object.defineProperty(globalThis, "crypto", crypto);
  }
  assert.match(BROWSER_KEY_PAIR_ERROR, /https/);
  assert.match(BROWSER_KEY_PAIR_ERROR, /openssl genpkey -algorithm ed25519/);
});
