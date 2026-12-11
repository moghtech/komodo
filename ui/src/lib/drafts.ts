// Unsaved drafts kept in localStorage, under the user they belong to.
//
// No `@/` imports: `node --test src/lib/drafts.test.mjs` loads this
// file directly.

/**
 * The localStorage keys of unsaved config drafts / file edits, and of
 * the custom terminal commands (`server-commands-v2`,
 * `container-commands-v2`): a command line is where credentials get
 * pasted (`mysql -uroot -p...`), so they are kept and cleared like the
 * drafts.
 */
const DRAFT_KEY = /-(update-v\d+|edits?(-v\d+)?|commands-v\d+)$/;

/** The prefix of the keys of the drafts of a user ([userDraftKey]). */
const USER_DRAFT_PREFIX = "user-";

/**
 * The localStorage key of an unsaved draft (`useLocalDraft`), under the
 * user it belongs to: drafts must never show for another user of the
 * same browser, however the user changed (a session which expired and
 * someone else signing in, another account added, ...).
 */
export function userDraftKey(userId: string | undefined, key: string) {
  return `${USER_DRAFT_PREFIX}${userId ?? ""}/${key}`;
}

/**
 * The draft a page shows: none while it is read only (no Write, or
 * `ui_write_disabled`), `empty` then. Core masks a resource's config
 * contents and secrets for a user without Write, and a draft kept from
 * a session with Write would show in their place, under "Unsaved
 * changes", as if it were the config. It stays stored, for when the
 * page can be saved again.
 */
export function shownDraft<T>(stored: T, readOnly: boolean, empty: T): T {
  return readOnly ? empty : stored;
}

/**
 * Unsaved config drafts / file edits (and the custom terminal
 * commands) are kept in localStorage under resource keyed names. Clear
 * them on logout so they never carry over to another user of the same
 * browser.
 *
 * `userIds` clears only the drafts of these users (stored under them,
 * [userDraftKey]), and those stored while signed out: eg. the users
 * signed out in the account menu. The other signed in users keep
 * theirs. `unscopedOnly` clears only the drafts stored by earlier
 * versions, under keys which don't tell whose they are. Without
 * either, every draft is cleared.
 */
export function clearLocalDrafts({
  unscopedOnly = false,
  userIds,
}: { unscopedOnly?: boolean; userIds?: string[] } = {}) {
  const prefixes = userIds?.map((id) => userDraftKey(id, ""));
  prefixes?.push(userDraftKey(undefined, ""));
  try {
    const keys: string[] = [];
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (
        key &&
        DRAFT_KEY.test(key) &&
        !(unscopedOnly && key.startsWith(USER_DRAFT_PREFIX)) &&
        (!prefixes || prefixes.some((prefix) => key.startsWith(prefix)))
      ) {
        keys.push(key);
      }
    }
    keys.forEach((key) => localStorage.removeItem(key));
  } catch {
    // storage unavailable
  }
}
