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
  "MCowBQYDK2VwAyEACmDni0R+FXPhdd3G2tU6hFPLZRXYgaQRekvch/+4DxI=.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",
]);
