// No `@/` imports: `node --test src/lib/server-version.test.mjs` loads
// this file directly.

/**
 * Whether a Server's Periphery runs another version than Core: both
 * known, and different. (The test was written out at each place
 * showing a Server's state.)
 */
export function serverVersionMismatch(
  coreVersion: string | undefined,
  serverVersion: string | undefined,
): boolean {
  return !!coreVersion && !!serverVersion && coreVersion !== serverVersion;
}
