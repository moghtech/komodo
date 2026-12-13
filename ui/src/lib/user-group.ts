// No `@/` imports: `node --test src/lib/user-group.test.mjs` loads this
// file directly.

/**
 * Who a User Group holds, for its page header: "Everyone", "No Users",
 * "1 User", "<n> Users". (The header computed `length ?? 0 > 0`, which
 * is `length ?? false`, and rendered the 0 of an empty group as text:
 * "0No Users".)
 */
export function userGroupMembers(
  group: { everyone?: boolean; users?: string[] } | undefined,
): string {
  if (group?.everyone) return "Everyone";
  const count = group?.users?.length ?? 0;
  if (count === 0) return "No Users";
  return count === 1 ? "1 User" : `${count} Users`;
}
