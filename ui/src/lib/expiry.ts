// How long a new credential (api key, onboarding key) stays valid.
// The options are days, and their labels are made from the days, so
// a label can't say something else than what is sent.
//
// No `@/` imports: `node --test src/lib/expiry.test.mjs` loads this
// file directly.

/** Days from creation, `null` never expires. */
export type ExpiryDays = number | null;

export const API_KEY_EXPIRY_DAYS: ExpiryDays[] = [90, 180, 365, null];

export const ONBOARDING_KEY_EXPIRY_DAYS: ExpiryDays[] = [1, 7, 30, null];

const ONE_DAY_MS = 24 * 60 * 60 * 1000;

export function expiryLabel(days: ExpiryDays) {
  if (days === null) return "Never";
  if (days % 365 === 0) {
    const years = days / 365;
    return years === 1 ? "1 year" : `${years} years`;
  }
  return days === 1 ? "1 day" : `${days} days`;
}

/** The `expires` of a create request: unix ms, 0 for never. */
export function expiresAt(days: ExpiryDays, now = Date.now()) {
  return days === null ? 0 : now + days * ONE_DAY_MS;
}
