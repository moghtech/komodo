# API and Clients

Komodo Core exposes an RPC-like HTTP API to read data, write configuration, and execute actions.
There are typesafe clients available in
[**Rust**](/docs/ecosystem/api#rust-client) and [**Typescript**](/docs/ecosystem/api#typescript-client).

The full API documentation is [**available here**](https://docs.rs/komodo_client/latest/komodo_client/api/index.html).

## Authentication

Every request must carry some kind of credential to authenticate.

| Credential      | Description                                                                                                                                                                                                                                                                                                          |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Session JWT** | A login session, sent as `Authorization: Bearer <jwt>`. Only a recently-issued session JWT is accepted for the account management requests under [`/auth/manage`](#auth-and-auth-manage).                                                                                                                            |
| **API key**     | Created on the profile page, with `km create api-key`, or with `CreateApiKeyForServiceUser` for service users, optionally with an expiry and cidr whitelist. Sent as the `X-API-KEY` and `X-API-SECRET` headers.                                                                                                     |
| **Signing key** | Created on the profile page, optionally with an expiry and cidr whitelist. Only the public key is stored. Requests are signed with an Ed25519 private key. The public key is transmitted through the signature for authentication, while the private key never leaves the client. See [Signing keys](#signing-keys). |

### `/auth` and `/auth/manage` {#auth-and-auth-manage}

Account self-service lives under **`/auth`**. That covers password changes, two-factor enrolment, linking login providers, and managing your own signing and API keys. Sensitive `/auth/manage` requests only accept **login sessions** (JWTs) with [recent logins](../setup/authentication.mdx#recent-login), with the exception of the **super admin only** login provider / trusted issuer management APIs. They will accept key authentication so login providers and trusted issuers can be managed by automation.

| Surface                                                                                                                                          | Credentials accepted                                                                                      | Used for                                                                                                                                          |
| ------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `/auth/manage` account requests: passwords, usernames, 2FA, `CreateApiKey`, `CreateSigningKey`, linked logins                                    | A session with a [recent login](../setup/authentication.mdx#recent-login) only                            | Changing how the caller can log in                                                                                                                |
| `/auth/manage/{Create,Update,Delete}ExternalLoginProvider` and `...TrustedIssuer`                                                                | **Super admin only**. Requires a session with a recent login, or an API key or signing key for automation | Managing [login providers](../setup/authentication.mdx#stored-on-the-database) and [trusted issuers](../setup/authentication.mdx#trusted-issuers) |
| `/auth/manage/GetUserId`, `DeleteApiKey`, `DeleteSigningKey`, and the `ListExternalLoginProviders` / `ListTrustedIssuers` listings (super admin) | A session, an API key, or a signing key, with no recent login needed                                      | The caller's id, deleting one of your own keys, reading the stored providers and issuers                                                          |

## Rust Client

The Rust client is published to crates.io at [komodo_client](https://crates.io/crates/komodo_client).

```rust
let komodo = KomodoClient::new("https://demo.komo.do", "your_key", "your_secret")
  .with_healthcheck()
  .await?;

let stacks = komodo.read(ListStacks::default()).await?;

let update = komodo
  .execute(DeployStack {
    stack: stacks[0].name.clone(),
    stop_time: None
  })
  .await?;
```

With a signing key (the `private_key` the profile page or `km create signing-key` returned, or `file:/path/to/key`),
every request is signed for the host of the address, which has to be Core's `host` or one of its `extra_hosts`:

```rust
let komodo = KomodoClient::new_with_signing_key("https://demo.komo.do", &private_key)?
  .with_healthcheck()
  .await?;
```

`KomodoClient::new_from_env` reads `KOMODO_ADDRESS` with `KOMODO_API_KEY` + `KOMODO_API_SECRET`, or `KOMODO_SIGNING_KEY`.

## Typescript Client

The Typescript client is published to NPM at [komodo_client](https://www.npmjs.com/package/komodo_client).

```ts
import { KomodoClient, Types } from "komodo_client";

const komodo = KomodoClient("https://demo.komo.do", {
  type: "api-key",
  params: {
    key: "your_key",
    secret: "your secret",
  },
});

// Inferred as Types.StackListItem[]
const stacks = await komodo.read("ListStacks", {});

// Inferred as Types.Update
const update = await komodo.execute("DeployStack", {
  stack: stacks[0].name,
});
```

With a signing key (the `private_key` the profile page or `km create signing-key` returned; a `file:` spec isn't read,
pass the file's contents), every request is signed like the Rust client's, `auth.manage` and the terminal executions
included. The key itself is never sent.

```ts
const komodo = KomodoClient("https://demo.komo.do", {
  type: "signing-key",
  params: { privateKey: process.env.KOMODO_SIGNING_KEY },
});
```

Signing uses WebCrypto, so it needs Node 22 or later, Deno, or Bun. `subscribe_to_update_websocket` logs its socket in
by signing the upgrade, which needs a `WebSocket` that sends the headers it is given, as Node's does. A browser can't,
and `get_update_websocket` and `connect_terminal` take an api key or a login token.

## Signing Keys

A **signing key** is an Ed25519 key pair used for signature based authentication. Komodo stores only the public key used to verify the key's signatures. The private key is never sent directly. It can be disabled, expire, and be restricted to source IPs. See [Managing keys](#managing-keys), and [Signed requests](../setup/advanced.mdx#signed-requests) in Advanced Setup.

Users create signing keys on their profile page, admins create them for service users (`CreateSigningKeyForServiceUser`), and `km create signing-key` writes one for any user through the database. Komodo generates the pair and shows the private key once, unless it is given the public key of a pair generated on the client, so the private key never crosses the network:

```bash
openssl genpkey -algorithm ed25519 -out komodo.key  # the private key, stays with the client
openssl pkey -in komodo.key -pubout                 # the public key, give to Komodo
```

### Signed requests

A request signed with a signing key carries these headers, each once. The first five are what the signature rests on.

| Header             | Value                                                                                                                                                                                                                                                                                                                    |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `X-API-PUBLIC-KEY` | The signing key's public key, base64 SPKI DER (60 characters, starting `MCowBQYDK2VwAyEA`), as `ListSigningKeys` returns it                                                                                                                                                                                              |
| `X-API-HOST`       | The host the request is signed for: the `host[:port]` of the Core address in lowercase, without the port when it is the scheme's default (`https://Komodo.Example.com/` signs as `komodo.example.com`, `http://10.0.0.5:9120` as `10.0.0.5:9120`). It has to be the host of Core's `host` or of one of its `extra_hosts` |
| `X-API-TIMESTAMP`  | The time of signing, in unix milliseconds, within `signed_request_timestamp_tolerance_ms` (a second by default) of Core's clock                                                                                                                                                                                          |
| `X-API-NONCE`      | A random value, new for every request: 16 to 64 characters of `A-Z`, `a-z`, `0-9`, `-` and `_`                                                                                                                                                                                                                           |
| `X-API-SIGNATURE`  | The Ed25519 signature of the message below, made with the private key: 64 bytes, in standard padded base64                                                                                                                                                                                                               |

The signed message binds the signature to one request at one Core: these seven lines joined by `\n`, with no trailing newline.
The body hash is the lowercase hex SHA-256 of the exact body bytes sent (of empty input for a request without a body,
like a websocket upgrade `GET`), and the path is the one Core receives, with its query.

```text
MOGH1-ED25519
{host}
{METHOD}
{path_and_query}
{timestamp}
{nonce}
{sha256(body)}
```

Core verifies the signature with the public key the request names, looks the key up (an unknown, disabled, expired or deleted
key, or a user who is disabled, is refused), checks the key's and then the user's source ip whitelist, and refuses a signature
it has already seen: every request, a retry included, is signed anew with a nonce of its own. A timestamp outside the
tolerance is answered `401 Signed at a time too far from the clock of this server`, a host Core isn't configured as
`401 Signed for a host this server is not configured as`. Core reads at most 2 MB of a signed body.

This example creates a signed request using `curl` and OpenSSL 3. The private key must be available at `key_path`:

```bash
address=https://komodo.example.com
host=komodo.example.com  # the host of the address, as it is signed
path=/read/GetVersion
body='{}'
key_path=komodo.key

public_key=$(openssl pkey -in $key_path -pubout -outform DER | openssl base64 -A)
body_sha256=$(printf '%s' "$body" | openssl dgst -sha256 -r | cut -d' ' -f1)
# Sign right before sending: Core only accepts the timestamp for about a second.
timestamp=$(date +%s%3N)  # unix milliseconds (GNU date)
nonce=$(openssl rand -hex 16)
printf 'MOGH1-ED25519\n%s\nPOST\n%s\n%s\n%s\n%s' \
  "$host" "$path" "$timestamp" "$nonce" "$body_sha256" > message
signature=$(openssl pkeyutl -sign -rawin -inkey $key_path -in message | openssl base64 -A)

curl "$address$path" \
  --header "Content-Type: application/json" \
  --header "X-API-PUBLIC-KEY: $public_key" \
  --header "X-API-HOST: $host" \
  --header "X-API-TIMESTAMP: $timestamp" \
  --header "X-API-NONCE: $nonce" \
  --header "X-API-SIGNATURE: $signature" \
  --data "$body"
```

Signing keys are managed like api keys: `ListSigningKeys` lists the caller's own, the auth api's `CreateSigningKey` and
`DeleteSigningKey` create and delete them (creating one needs a login session with a recent login), and admins manage
a service user's with `ListSigningKeysForServiceUser`, `CreateSigningKeyForServiceUser` and `DeleteSigningKeyForServiceUser`.

## Managing Keys

`UpdateApiKey` and `UpdateSigningKey` change a key in place: rename it (`name`), disable or enable it (`enabled`), or
change its source ip whitelist (`cidr_whitelist`). Only the fields given change, and the response is the updated key
(an api key without its secret). The profile page's inline edits are these requests.

```bash
# Disable a key without deleting it
curl https://komodo.example.com/write/UpdateApiKey \
  --header "Content-Type: application/json" \
  --header "X-API-KEY: your_api_key" \
  --header "X-API-SECRET: your_api_secret" \
  --data '{ "key": "K-...", "enabled": false }'
```

| Situation                                       | Result                                                                                                                                                                                                              |
| ----------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Whose keys                                      | A user updates their own keys, and an admin also a service user's. Any other key is refused with `403`, whether it exists or not                                                                                    |
| A disabled key                                  | Refused like an unknown one (`401`), and a terminal or update stream opened with it closes, until it is enabled again. It keeps its key and secret (its public key)                                                 |
| Enabling a key again, or widening its whitelist | From a login session, needs a login within `reauthentication_window_seconds` (`403 Reauthentication required`, as creating a key does). Api keys and signing keys pass. Disabling, narrowing and renaming never ask |
| The name                                        | Validated like the name at creation: at most 200 characters (`400`). A signing key's public key can't change: create another key                                                                                    |
| The whitelist                                   | Trimmed and deduplicated; an entry which isn't a CIDR range or ip is a `400`. Empty means all ips are allowed                                                                                                       |
