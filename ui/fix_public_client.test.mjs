// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import path from "path";
import {
  moghAuthClientRange,
  pinMoghAuthClient,
} from "./fix_public_client.mjs";

test("every mogh_auth_client specifier is pinned, type imports too", () => {
  const range = "^8.0.0";
  assert.equal(
    pinMoghAuthClient(
      'import { credentialHeaders } from "mogh_auth_client";\n' +
        'export * as MoghAuth from "mogh_auth_client";\n' +
        'login: <T extends import("mogh_auth_client/dist/types.js").LoginRequest["type"]>() => Promise<import("mogh_auth_client").LoginResponses>;\n' +
        "// see mogh_auth_client::api::manage, 'mogh_auth_client_other'\n",
      range,
    ),
    'import { credentialHeaders } from "npm:mogh_auth_client@^8.0.0";\n' +
      'export * as MoghAuth from "npm:mogh_auth_client@^8.0.0";\n' +
      'login: <T extends import("npm:mogh_auth_client@^8.0.0/dist/types.js").LoginRequest["type"]>() => Promise<import("npm:mogh_auth_client@^8.0.0").LoginResponses>;\n' +
      "// see mogh_auth_client::api::manage, 'mogh_auth_client_other'\n",
  );
  // A copy the old script rewrote (unpinned), or pinned to another range.
  assert.equal(
    pinMoghAuthClient('from "npm:mogh_auth_client"', range),
    'from "npm:mogh_auth_client@^8.0.0"',
  );
  assert.equal(
    pinMoghAuthClient("from 'npm:mogh_auth_client@^7.0.1'", range),
    "from 'npm:mogh_auth_client@^8.0.0'",
  );
});

test("the served client keeps no unpinned specifier", () => {
  for (const file of ["lib.js", "lib.d.ts", "terminal.js", "terminal.d.ts"]) {
    const pinned = pinMoghAuthClient(
      readFileSync(path.join("public/client", file), "utf8"),
      "^8.0.0",
    );
    assert.doesNotMatch(pinned, /["'](npm:)?mogh_auth_client(["'/])/, file);
  }
});

test("the range is the client's dependency, or the linked version", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "komodo-client-"));
  const manifest = (spec) =>
    writeFileSync(
      path.join(dir, "package.json"),
      JSON.stringify({ dependencies: { mogh_auth_client: spec } }),
    );
  manifest("^7.0.1");
  assert.equal(moghAuthClientRange(dir), "^7.0.1");
  manifest("file:/somewhere/auth/client/ts");
  assert.throws(() => moghAuthClientRange(dir), /run npm install/);
  mkdirSync(path.join(dir, "node_modules/mogh_auth_client"), {
    recursive: true,
  });
  writeFileSync(
    path.join(dir, "node_modules/mogh_auth_client/package.json"),
    JSON.stringify({ name: "mogh_auth_client", version: "8.0.0" }),
  );
  assert.equal(moghAuthClientRange(dir), "^8.0.0");
  manifest("latest");
  assert.throws(() => moghAuthClientRange(dir), /Can't pin/);
  // This repo's client, linked to the lib while 8.0.0 is unpublished.
  assert.match(moghAuthClientRange(), /^\^?\d+\.\d+\.\d+$/);
});
