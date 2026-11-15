// What the ui tells about a Server's Periphery identity: its public key
// and the address a copy of the Server gets.
//
// No `@/` imports: `node --test src/lib/server-identity.test.mjs` loads
// this file directly.

/**
 * The "Periphery Public Key" field. Core pins the key of a Server's
 * first accepted login when the field is empty (outbound: the
 * Periphery answering at the address; inbound: a key of the Core
 * config's `periphery_public_keys`, or one confirmed by hand), and
 * refuses (409) a key another Server has.
 */
export const PERIPHERY_PUBLIC_KEY_DESCRIPTION =
  "Periphery's public key: left empty, the key of its first accepted connection is saved.";

/**
 * The note of the copy dialog of a Server (`CopyServer`, also from a
 * template): Core copies the address only for a user with Write on the
 * source, otherwise the copy is an inbound Server (a copy is no second
 * handle on the source's Periphery). Nothing while the level loads
 * (`undefined`), nor with Write.
 */
export function copyServerNote(sourceLevel: string | undefined) {
  if (sourceLevel === undefined || sourceLevel === "Write") return undefined;
  return "Without Write on the source, the copy gets no address.";
}
