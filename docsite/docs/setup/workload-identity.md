# Workload Identity

CI jobs and other automation can call the Komodo API **without a long lived api key**.
Platforms like GitHub Actions, GitLab CI and Kubernetes issue their workloads signed tokens (OIDC / JWT).
Komodo Core can be configured to trust such a **token issuer**, and workloads exchange their platform token
for a short lived Komodo token at `POST <KOMODO_HOST>/auth/token`
([RFC 8693 Token Exchange](https://www.rfc-editor.org/rfc/rfc8693)).

A **trusted issuer** names the platform and the audience Komodo accepts, and its **rules** decide
which tokens are accepted, and what they are allowed to do.

## Configure a trusted issuer

Issuers can be configured in the [Core config file](./advanced.mdx#mount-a-config-file), or by **super admins** in `Settings / Login`.
Issuers from the config file are read only in the UI.

This example lets the GitHub Actions workflows on the `main` branch of one repository deploy with Komodo:

```toml
## In TOML every key after a [[table]] header belongs to that table,
## so these blocks must go at the END of the config file.
[[trusted_issuer]]
id = "github-actions"
name = "Github Actions"
enabled = true
issuer = "https://token.actions.githubusercontent.com"
## An audience specific to this Komodo, which the workflow requests its token for.
audiences = ["https://komodo.example.com"]
## Only accept tokens issued at most this many seconds ago.
max_token_age_secs = 300

[[trusted_issuer.rules]]
## Identifies the rule's user, keep it stable.
id = "deploy"
## The user is named 'workload-<name>'
name = "deploy"
enabled = true
## All claims must match. '*' matches any run of characters.
claims = [
  { claim = "repository_id", pattern = "123456789" },
  { claim = "ref", pattern = "refs/heads/main" },
]
## Existing UserGroups (by name) the workload user is a member of.
groups = ["deployers"]
## Whether the workload user is an admin.
admin = false
## How long the Komodo token is valid for, in seconds.
## 0 (or anything longer) uses the 'jwt_ttl'.
token_ttl_secs = 900
```

- Every issuer needs an `id`, and every rule an `id` unique within its issuer (`a-z A-Z 0-9 - _`).
- The **first enabled rule** whose `claims` **all** match decides. Nested claims use a dotted path (`kubernetes.io.namespace`),
  and if a claim is a list, one of its values has to match.
- Prefer claims which can't be renamed or reused, like GitHub's `repository_id` / `repository_owner_id` over `repository`,
  and keep wildcards narrow: `repo:my-org/*` trusts every repository of the org, including ones created later.
- Use an audience specific to this Komodo, like its url. A platform's default audience is shared with every
  other service trusting that platform, which could replay the tokens they receive.
- `keys` sets where the keys to verify tokens come from:
  - `{ source = "Discovery", params = {} }` (default): OpenID discovery at `<issuer>/.well-known/openid-configuration`. Works for GitHub Actions, GitLab, and clusters which expose discovery publicly.
  - `{ source = "JwksUri", params = "https://..." }`: fetch the key set from this url.
  - `{ source = "Static", params = "<jwks json>" }`: a fixed key set, for issuers Core can't reach, like most Kubernetes clusters (`kubectl get --raw /openid/v1/jwks`). Has to be updated when the issuer rotates its keys.

## Workload users

Each rule acts as **its own Komodo user**, named `workload-<rule name>`, created on the rule's first use.

- The user's **admin status and UserGroup memberships are fully defined by the rule**, and applied again on every exchange.
  They can't be edited in Komodo, and ResourceSyncs leave them alone. Grant the workload access to resources through
  the [permissions](../configuration/permissioning.md) of its UserGroups. UserGroups are never created, only existing ones are used.
- An `admin = true` rule makes the user an admin (never a super admin). Note an admin can create service users and api keys
  which outlive the rule, so only use it where the workload needs admin access anyway.
- The user holds no credentials of its own (no password, 2FA, api keys, or linked logins), and doesn't count as the first user of a fresh Komodo.
- **Disable the user** to stop the rule's workloads immediately, including tokens already issued.
- Every exchange is recorded as a login in `Settings / Login`.

Changes to issuers configured in `Settings / Login` apply immediately: removing a rule (or issuer) deletes its users,
and disabling a rule (or issuer) leaves its users without any groups or admin.
Changes to issuers in the config file apply the same way on the next Core startup.

## GitHub Actions

The workflow requests an OIDC token from GitHub for the Komodo audience, exchanges it for a Komodo token,
and uses that as `Authorization` header on the [Komodo API](../ecosystem/api.md).

```yaml
name: Deploy
on:
  push:
    branches: [main]

permissions:
  ## Allows the job to request an OIDC token from GitHub
  id-token: write
  contents: read

jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - name: Deploy Stack
        env:
          KOMODO_HOST: https://komodo.example.com
        run: |
          ## Request an OIDC token from GitHub, for the audience configured on the trusted issuer.
          OIDC_TOKEN=$(curl -sS --fail-with-body \
            -H "Authorization: bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" \
            "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=$KOMODO_HOST" | jq -r .value)

          ## Exchange it for a Komodo token.
          KOMODO_TOKEN=$(curl -sS --fail-with-body -X POST "$KOMODO_HOST/auth/token" \
            --data-urlencode "grant_type=urn:ietf:params:oauth:grant-type:token-exchange" \
            --data-urlencode "subject_token_type=urn:ietf:params:oauth:token-type:jwt" \
            --data-urlencode "subject_token=$OIDC_TOKEN" | jq -r .access_token)
          echo "::add-mask::$KOMODO_TOKEN"

          ## Call the Komodo API as 'workload-deploy'.
          curl -sS --fail-with-body -X POST "$KOMODO_HOST/execute/DeployStack" \
            -H "Authorization: Bearer $KOMODO_TOKEN" \
            -H "Content-Type: application/json" \
            -d '{"stack": "my-stack"}'
```

A successful exchange returns the Komodo token as `access_token`:

```json
{
  "access_token": "eyJhbGciOi...",
  "issued_token_type": "urn:ietf:params:oauth:token-type:access_token",
  "token_type": "Bearer",
  "expires_in": 900
}
```

A rejected exchange returns an OAuth error, like `{ "error": "invalid_grant", "error_description": "..." }`.

The claims available on GitHub tokens (`repository_id`, `repository_owner_id`, `ref`, `environment`, `workflow`, ...)
are listed in the [GitHub docs](https://docs.github.com/en/actions/security-for-github-actions/security-hardening-your-deployments/about-security-hardening-with-openid-connect#understanding-the-oidc-token).

:::warning Rate limiting
Failed token exchanges count against the auth rate limit by client IP
(`auth_rate_limit_max_attempts` per `auth_rate_limit_window_seconds` in the Core config).
Hosted CI runners share IPs, so keep the limit generous if your workloads run on them.
:::
