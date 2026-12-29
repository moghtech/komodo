// System stats as shown in the stat cards.
//
// No `@/` imports: `node --test src/lib/stats.test.mjs` loads this
// file directly.

/**
 * `used` as a percentage of `total`, `undefined` when it isn't known:
 * no stats (the server unreachable or disabled) or a total of 0, which
 * made `0 / 0` a "NaN%".
 */
export function usagePercent(
  used: number | undefined,
  total: number | undefined,
) {
  if (!total) return undefined;
  const percent = ((used ?? 0) / total) * 100;
  return Number.isFinite(percent) ? percent : undefined;
}
