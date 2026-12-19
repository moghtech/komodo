// The options of the git provider / image registry selectors of the
// resource config pages (and their accounts).
//
// No `@/` imports: `node --test src/lib/providers.test.mjs` loads this
// file directly.

export type ProviderAccountType = "git" | "docker";

/** A provider of a `*FromConfig` answer, as far as the selectors read it. */
export interface ProviderOption {
  domain: string;
  accounts?: { username: string }[];
}

/**
 * The one read behind both selectors. Core merges the stored accounts
 * (Settings > Providers) into it by domain and username, never with a
 * token, for every user. The admin only account lists
 * (`ListGitProviderAccounts`, `ListImageRegistryAccounts`) failed for
 * every other user and loaded each stored token into an admin's config
 * page: Settings > Providers alone reads them.
 */
export function providersRead(accountType: ProviderAccountType) {
  return accountType === "git"
    ? ("ListGitProvidersFromConfig" as const)
    : ("ListImageRegistriesFromConfig" as const);
}

/**
 * The provider domains to pick from: "None", the domains listed and
 * the selected one (kept when no longer listed), sorted, then "Custom"
 * when asked.
 */
export function providerDomainOptions(
  providers: ProviderOption[] | undefined,
  selected: string | undefined,
  custom = false,
) {
  const domains = new Set<string>();
  if (selected) domains.add(selected);
  for (const provider of providers ?? []) domains.add(provider.domain);
  const options = ["None", ...domains];
  options.sort();
  if (custom) options.push("Custom");
  return options;
}

/**
 * The accounts of one provider domain to pick from: "None", then their
 * usernames, sorted, each once (a domain can be listed more than once,
 * eg. by Core's config and a Periphery's).
 */
export function providerAccountOptions(
  providers: ProviderOption[] | undefined,
  domain: string | undefined,
) {
  const usernames = new Set<string>();
  for (const provider of providers ?? []) {
    if (provider.domain !== domain) continue;
    for (const account of provider.accounts ?? []) {
      if (account.username) usernames.add(account.username);
    }
  }
  return ["None", ...[...usernames].sort()];
}
