// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { MoghAuth } from "komodo_client";
import { handleWriteError } from "./write-error.ts";

/**
 * mogh_ui's `handleReauthenticationRequired` (which the browser bundle
 * links, and node can't load), by the auth client's check it makes:
 * the errors it handled, for which it sent the user to log in again.
 */
function reauthenticator() {
  const handled = [];
  const reauthenticate = (e) => {
    if (!MoghAuth.isReauthenticationRequired(e)) return false;
    handled.push(e);
    return true;
  };
  return { handled, reauthenticate };
}

function failWrite(e) {
  const { handled, reauthenticate } = reauthenticator();
  const shown = [];
  handleWriteError(e, {
    reauthenticate,
    showFailure: (e) => shown.push(e),
  });
  return { handled, shown };
}

test("a write refused for an old login sends the user to log in again", () => {
  // Core's answer to CreateServiceUser & co. for a stale session.
  const refused = {
    status: 403,
    result: {
      error:
        "Reauthentication required: log in again to continue, this needs a login within the last 15 minutes",
      trace: [],
    },
  };
  const { handled, shown } = failWrite(refused);
  assert.deepEqual(handled, [refused]);
  assert.deepEqual(shown, []);
});

test("other failed writes are shown", () => {
  for (const e of [
    { status: 403, result: { error: "Permission denied", trace: [] } },
    // The text, but not Core's refusal.
    { status: 500, result: { error: "Reauthentication required" } },
    { status: 400, result: { error: "Invalid name" } },
    new Error("network"),
    undefined,
  ]) {
    const { handled, shown } = failWrite(e);
    assert.deepEqual(handled, []);
    assert.deepEqual(shown, [e]);
  }
});
