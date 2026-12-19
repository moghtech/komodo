// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  providerAccountOptions,
  providerDomainOptions,
  providersRead,
} from "./providers.ts";

// What Core's `ListGitProvidersFromConfig` answers: its config's
// providers, a Periphery's, and the stored accounts merged in by
// username (never a token), a stored one on a domain of its own.
const PROVIDERS = [
  { domain: "github.com", https: true, accounts: [{ username: "alice" }] },
  {
    domain: "github.com",
    https: true,
    accounts: [{ username: "dave" }, { username: "alice" }],
  },
  {
    domain: "git.example.com",
    https: false,
    accounts: [{ username: "carol" }],
  },
  { domain: "gitea.local", https: true, accounts: [] },
];

test("the selectors only read the providers every user may list", () => {
  assert.equal(providersRead("git"), "ListGitProvidersFromConfig");
  assert.equal(providersRead("docker"), "ListImageRegistriesFromConfig");
  // The admin only account lists (which a non admin is refused, and
  // which hold the tokens) stay on Settings > Providers.
  for (const file of ["provider-selector.tsx", "account-selector.tsx"]) {
    const source = readFileSync(
      new URL(`../components/config/${file}`, import.meta.url),
      "utf8",
    );
    assert.doesNotMatch(
      source,
      /ListGitProviderAccounts|ListImageRegistryAccounts|token/,
      file,
    );
    assert.match(source, /useRead\(providersRead\(accountType\)/, file);
  }
});

test("the domains are listed once, with the selected one kept", () => {
  assert.deepEqual(providerDomainOptions(PROVIDERS, undefined), [
    "None",
    "git.example.com",
    "gitea.local",
    "github.com",
  ]);
  // A domain no longer listed (eg. its account deleted) stays selected.
  assert.deepEqual(providerDomainOptions(PROVIDERS, "gitlab.com", true), [
    "None",
    "git.example.com",
    "gitea.local",
    "github.com",
    "gitlab.com",
    "Custom",
  ]);
  // Not loaded yet (or refused).
  assert.deepEqual(providerDomainOptions(undefined, "github.com"), [
    "None",
    "github.com",
  ]);
});

test("the accounts of the chosen domain are listed once by username", () => {
  assert.deepEqual(providerAccountOptions(PROVIDERS, "github.com"), [
    "None",
    "alice",
    "dave",
  ]);
  // A stored account on a domain only it names.
  assert.deepEqual(providerAccountOptions(PROVIDERS, "git.example.com"), [
    "None",
    "carol",
  ]);
  assert.deepEqual(providerAccountOptions(PROVIDERS, "gitea.local"), ["None"]);
  // No provider chosen yet matches no accounts.
  assert.deepEqual(providerAccountOptions(PROVIDERS, undefined), ["None"]);
  assert.deepEqual(
    providerAccountOptions(
      [{ domain: "docker.io", accounts: [{ username: "" }] }],
      "docker.io",
    ),
    ["None"],
  );
});
