// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const source = (path) => readFileSync(new URL(path, import.meta.url), "utf8");

test("the resource page starts over for the next resource", () => {
  // The route keeps the page mounted: without the key, the confirm
  // dialog opened for one Server saved its refused key on the next.
  assert.match(
    source("resource.tsx"),
    /<ResourceInner key=\{`\$\{type\}:\$\{id\}`\} type=\{type\} id=\{id\} \/>/,
  );
});

test("the pages of a user and a user group start over for the next one", () => {
  // The dialog for a new signing key, opened for one service user, made
  // the key for the next one.
  assert.match(
    source("user/index.tsx"),
    /<UserInner key=\{userId\} userId=\{userId\} \/>/,
  );
  assert.match(
    source("user-group/index.tsx"),
    /<UserGroupInner key=\{groupId\} groupId=\{groupId\} \/>/,
  );
});

test("a Server's public key field follows the saved key, also to none", () => {
  // Set under a condition, the field kept the key which was cleared
  // elsewhere, and offered to save it again.
  assert.match(
    source("../resources/server/config.tsx"),
    /useEffect\(\(\) => setPublicKey\(pinned\), \[pinned\]\);/,
  );
});
