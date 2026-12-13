// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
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

test("promoting and enabling a user are handled like the credential writes", () => {
  // Core refuses both for a stale session (D-K6: `check_user_widening`
  // in UpdateUserAdmin and UpdateUserBasePermissions) with the refusal
  // above; the user page sends them through `useWrite`, so the admin
  // is sent to log in again, not shown a bare 403.
  const core = readFileSync(
    new URL("../../../bin/core/src/api/write/permissions.rs", import.meta.url),
    "utf8",
  );
  const handlers = core.split("impl Resolve<WriteArgs> for ");
  const page = readFileSync(
    new URL("../pages/user/index.tsx", import.meta.url),
    "utf8",
  );
  for (const write of ["UpdateUserAdmin", "UpdateUserBasePermissions"]) {
    const handler = handlers.find((h) => h.startsWith(`${write} {`));
    assert.match(handler ?? "", /check_user_widening\(/, write);
    assert.match(page, new RegExp(`= useWrite\\("${write}", \\{`), write);
  }
});

test("other failed writes are shown", () => {
  for (const e of [
    { status: 403, result: { error: "Permission denied", trace: [] } },
    // The text, but not Core's refusal.
    { status: 500, result: { error: "Reauthentication required" } },
    { status: 400, result: { error: "Invalid name" } },
    // UpdateServerPublicKey (the config's Save, the Confirm dialog of
    // an attempted key) with a key another Server has: Core's message.
    {
      status: 409,
      result: {
        error:
          "The Periphery public key MCow... is the key of the Server 'prod' already. A Periphery is the identity of one Server: give each Periphery a key of its own",
        trace: [],
      },
    },
    new Error("network"),
    undefined,
  ]) {
    const { handled, shown } = failWrite(e);
    assert.deepEqual(handled, []);
    assert.deepEqual(shown, [e]);
  }
});
