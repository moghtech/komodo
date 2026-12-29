/**
 * What the write hook ([useWrite] in `./hooks.ts`) does with a failed
 * write. Core refuses the writes which mint credentials (service
 * users, their api keys, local users, onboarding keys), enable a key
 * again or widen its whitelist, promote a user to admin or enable a
 * disabled user, for a session whose login is older than its
 * reauthentication window, with a 403 "Reauthentication required:
 * ...". That is no failure of the write to show: `reauthenticate`
 * (mogh_ui's `handleReauthenticationRequired`) tells the user, and
 * sends them to log in again and back, to make the change again. Any
 * other error is shown as the write's failure.
 */
export function handleWriteError<E>(
  e: E,
  {
    reauthenticate,
    showFailure,
  }: {
    /** Whether it handled `e`, a refusal for an old login. */
    reauthenticate: (e: E) => boolean;
    showFailure: (e: E) => void;
  },
): void {
  if (!reauthenticate(e)) {
    showFailure(e);
  }
}
