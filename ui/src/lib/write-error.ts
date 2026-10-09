/**
 * What the write hook ([useWrite] in `./hooks.ts`) does with a failed
 * write. Core refuses the writes which mint credentials (service
 * users, their api keys, local users, onboarding keys) for a session
 * whose login is older than its reauthentication window, with a 403
 * "Reauthentication required: ...". That is no failure of the write
 * to show: `reauthenticate` (mogh_ui's `handleReauthenticationRequired`)
 * tells the user, and sends them to log in again and back. Any other
 * error is shown as the write's failure.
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
