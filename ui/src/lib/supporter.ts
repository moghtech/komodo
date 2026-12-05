import type { RootKeys } from "mogh_supporter";

/** The app Komodo's supporter keys are for. */
export const SUPPORTER_APP = "komodo";

/**
 * The root public keys of mogh.tech which sign Komodo's supporter
 * keys: Komodo's own, hardcoded. The browser verifies the supporter
 * key under them, so a key shows a badge only if its root is here.
 * Core hardcodes the same keys (`SUPPORTER_ROOT_KEYS` in
 * `bin/core/src/supporter.rs`) and serves a key only when it
 * verifies under them: change both together, a test of Core compares
 * them.
 *
 * An entry is the Ed25519 public key as base64 SPKI DER, given by
 * Mogh. Its id is derived from it. Rotation adds an entry, and the
 * old one is removed a few releases later.
 *
 * An entry can also carry the root's ML-DSA-65 public key, behind a
 * `.`: only keys which carry both signatures then verify under it.
 * Without it, an Ed25519 signature is all a key needs, and a quantum
 * computer can make one. Keep an entry in one string literal: a test
 * of Core reads this list as text.
 */
export const SUPPORTER_ROOT_KEYS: RootKeys = Object.freeze([
  "MCowBQYDK2VwAyEACmDni0R+FXPhdd3G2tU6hFPLZRXYgaQRekvch/+4DxI=",
]);
