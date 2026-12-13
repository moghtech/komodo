// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { userGroupMembers } from "./user-group.ts";

test("a User Group's header says who it holds", () => {
  // Core always serializes the list: an empty group read "0No Users".
  assert.equal(userGroupMembers({ users: [] }), "No Users");
  assert.equal(userGroupMembers({}), "No Users");
  assert.equal(userGroupMembers(undefined), "No Users");
  assert.equal(userGroupMembers({ users: ["a"] }), "1 User");
  assert.equal(userGroupMembers({ users: ["a", "b"] }), "2 Users");
  assert.equal(userGroupMembers({ everyone: true, users: ["a"] }), "Everyone");
});
