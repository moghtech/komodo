// How a client uses a new signing key, for the create dialog to
// show. What the UI otherwise knows about signing keys (telling
// public keys apart, checking a pasted public key) is mogh_ui's
// `signing-key.ts`.
//
// No `@/` or package imports: `node --test src/lib/signing-key.test.mjs`
// loads this file directly.

/** The environment the Rust client reads for a signing key
 * (`KomodoClient::new_from_env`). `km` has its own variables, which the
 * dialog names beside the snippet. `privateKey` is missing when the
 * user brought their own pair: the snippet then reads the key file. */
export function signingKeySnippet({
  address,
  privateKey,
}: {
  address: string;
  privateKey?: string;
}): string {
  return [
    `KOMODO_ADDRESS="${address}"`,
    privateKey
      ? `KOMODO_SIGNING_KEY="${privateKey}"`
      : `KOMODO_SIGNING_KEY="file:/path/to/komodo.key"`,
  ].join("\n");
}
