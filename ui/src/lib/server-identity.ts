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
  "Periphery's public key: left empty, the key of its first accepted connection is saved. The part behind the '.' is the fingerprint of its post-quantum key, which it has to prove too.";

/**
 * The key pinned on a Server as its "Periphery Public Key" field shows
 * and saves it: the X25519 key, followed by `.` and the fingerprint of
 * the post-quantum key pinned with it when there is one (the form
 * Periphery logs its key in, and `UpdateServerPublicKey` takes).
 */
export function pinnedPublicKey(
  info: { public_key?: string; public_key_post_quantum?: string } | undefined,
) {
  const publicKey = info?.public_key ?? "";
  const postQuantum = info?.public_key_post_quantum ?? "";
  return publicKey && postQuantum ? `${publicKey}.${postQuantum}` : publicKey;
}

/**
 * What the "Periphery Public Key" field shows under the input (the
 * enrollment badge, as Cicada shows it under a device's saved key):
 * the fingerprint of the post-quantum key pinned with the saved key,
 * "" when none is pinned. Only while the field holds the saved key,
 * with or without a fingerprint, as the badge tells about the saved
 * key: `undefined` (nothing shown) for another key, or none saved.
 */
export function savedPostQuantumKey(
  info: { public_key?: string; public_key_post_quantum?: string } | undefined,
  given: string | undefined,
) {
  const publicKey = info?.public_key ?? "";
  if (!publicKey || splitPublicKey(given)[0] !== publicKey) return undefined;
  return info?.public_key_post_quantum ?? "";
}

/** `<public key>` or `<public key>.<fingerprint>`, as the Server list gives a key. */
function splitPublicKey(key: string | undefined) {
  const [publicKey, postQuantum] = (key ?? "").trim().split(".", 2);
  return [publicKey, postQuantum ?? ""];
}

/**
 * Whether saving `given` on a Server which has the key `saved` (both
 * `<public key>` or `<public key>.<fingerprint>`) removes its
 * post-quantum key: the saved public key, given without the
 * fingerprint the saved one has. Core keeps the post-quantum key then,
 * unless `UpdateServerPublicKey` is sent with `remove_post_quantum`,
 * which is this: the user confirmed a login without it, or took the
 * fingerprint out of the field.
 */
export function removesPostQuantumKey(
  saved: string | undefined,
  given: string | undefined,
) {
  const [savedKey, savedPostQuantum] = splitPublicKey(saved);
  const [givenKey, givenPostQuantum] = splitPublicKey(given);
  return (
    !!savedKey &&
    savedKey === givenKey &&
    !!savedPostQuantum &&
    !givenPostQuantum
  );
}

/**
 * What the confirm dialog of a refused login says about the key which
 * was tried (`attempted_public_key`) beside the key the Server has,
 * both as the Server list gives them. The saved public key with
 * another post-quantum key, or with none, is also all that somebody
 * has who computed the private key from the public key, so the dialog
 * says when to confirm it. Nothing for another public key (the dialog
 * shows the key), or when the Server has no post-quantum key.
 */
export function attemptedKeyNote(
  saved: string | undefined,
  attempted: string | undefined,
) {
  // Confirming it removes the post-quantum key ([removesPostQuantumKey]).
  if (removesPostQuantumKey(saved, attempted)) {
    return "The saved public key, without its post-quantum key. Confirm it only if this Periphery was downgraded, or its private key was replaced by one from before v2.4. The Server then stops requiring the post-quantum key.";
  }
  const [savedKey, savedPostQuantum] = splitPublicKey(saved);
  const [attemptedKey, attemptedPostQuantum] = splitPublicKey(attempted);
  if (
    !savedKey ||
    savedKey !== attemptedKey ||
    !savedPostQuantum ||
    savedPostQuantum === attemptedPostQuantum
  ) {
    return undefined;
  }
  return "The saved public key, with another post-quantum key. Confirm it only if this Periphery's private key file was restored or converted: otherwise it is not the Server's Periphery.";
}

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
