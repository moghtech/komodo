# API and Clients

Komodo Core exposes an RPC-like HTTP API to read data, write configuration, and execute actions.
There are typesafe clients available in
[**Rust**](/docs/ecosystem/api#rust-client) and [**Typescript**](/docs/ecosystem/api#typescript-client).

The full API documentation is [**available here**](https://docs.rs/komodo_client/latest/komodo_client/api/index.html).

## Authentication

Every request must carry some kind of credential to authenticate.

| Credential      | Description                                                                                                                                                                                                                                                                                                                                                                                        |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Session JWT** | A login session, sent as `Authorization: Bearer <jwt>`. Only a recently-issued session JWT is accepted for the account management requests under [`/auth/manage`](#auth-and-auth-manage).                                                                                                                                                                                                          |
| **API key**     | Created on the profile page, with `km create api-key`, or with `CreateApiKeyForServiceUser` for service users, optionally with an expiry and cidr whitelist. Sent as the `X-API-KEY` and `X-API-SECRET` headers.                                                                                                                                                                                   |
| **Signing key** | Created on the profile page, optionally with an expiry and cidr whitelist. Only the public key is stored. Requests are signed with an Ed25519 private key, plus a post-quantum key derived from the private key for additional security. The public key is transmitted through the signature for authentication, while the private key never leaves the client. See [Signing keys](#signing-keys). |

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
    services: Vec::new(),
    stop_time: None,
    auto_pull: None,
    force_recreate: None,
    destroy_before_deploy: None,
  })
  .await?;
```

With a signing key (the `private_key` the profile page or `km create signing-key` returned, or `file:/path/to/key`),
every request is signed for the host of the address, which has to be Core's `host` or one of its `extra_hosts`, with the Ed25519 key and the derived [post-quantum key](../setup/advanced.mdx#post-quantum-signatures):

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
  type: "signing-key",
  // Signing uses WebCrypto, which is supported by
  // most javascript runtimes (ie. Node 22+, Deno, Bun).
  // Also signs with the post-quantum key if WebCrypto has ML-DSA-65
  // (for example Node 24.7+ with OpenSSL 3.5+, or Deno 2.9).
  // Can also use type: "api-key".
  params: { privateKey: process.env.KOMODO_SIGNING_KEY },
});

// Inferred as Types.StackListItem[]
const stacks = await komodo.read("ListStacks", {});

// Inferred as Types.Update
const update = await komodo.execute("DeployStack", {
  stack: stacks[0].name,
});
```

## Signing Keys

A **signing key** is an Ed25519 key pair used for signature based authentication. Komodo stores only the public key used to verify the key's signatures. The private key is never sent directly. It can be disabled, expire, and be restricted to source IPs. See [Signed requests](../setup/advanced.mdx#signed-requests).

Signing keys have post-quantum protection. A sufficiently large quantum computer could make Ed25519 signatures with only the public key. To prevent this attack, clients also sign each request with a post-quantum (ML-DSA-65) key, which they calculate from the private key. The first request with the two signatures enrolls the signing key for post-quantum signatures: Komodo keeps the fingerprint of the post-quantum key. Komodo then accepts the requests of the signing key only with the two signatures. Refer to [Post-quantum signatures](../setup/advanced.mdx#post-quantum-signatures).

Users can create signing keys on their profile page, admins can create them for service users (`CreateSigningKeyForServiceUser`), and `km create signing-key` writes one for any user through the database instead of the API.

```bash
openssl genpkey -algorithm ed25519 -out komodo.key  # the private key. Keep it on the client.
openssl pkey -in komodo.key -pubout                 # the public key. Give it to Komodo.
```

When Komodo creates the signing key, its private key is given as one line of base64. This must be formatted as **PEM** for OpenSSL to be able to read. To do so, put the line in the file `saved.key`, and use the command:

```bash
openssl base64 -d -A -in saved.key | openssl pkey -inform DER -out komodo.key
```

You can give a public key with the fingerprint of its post-quantum key: `<public key>.<fingerprint>` (105 characters). The key is then enrolled for post-quantum signatures from the start, and Komodo accepts its requests only with the two signatures. This is necessary for each key when `signed_request_post_quantum_signatures` is `required`.

Only a client that has the private key can calculate the fingerprint:

- `km create signing-key` shows the public key of a new key pair with the fingerprint.
- The TypeScript client gives the value with `hybridPublicKey(await signingKeys(privateKey))`.

With OpenSSL 3.5 or a subsequent version (`openssl version`), these commands calculate the value for the key from the commands above:

```bash
key=komodo.key
seed=$(openssl pkey -in "$key" -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n') &&
[ ${#seed} -eq 64 ] &&
pq_seed=$(openssl kdf -keylen 32 -kdfopt digest:SHA256 -kdfopt hexkey:"$seed" -kdfopt salt: \
  -kdfopt info:'mogh_pki ML-DSA-65 seed v1' HKDF | tr -d :) &&
[ ${#pq_seed} -eq 64 ] &&
pq_key=$(openssl genpkey -algorithm ML-DSA-65 -pkeyopt hexseed:"$pq_seed") &&
fingerprint=$(printf '%s\n' "$pq_key" | openssl pkey -pubout -outform DER | openssl dgst -sha256 -binary | base64) &&
echo "$(openssl pkey -in "$key" -pubout | sed -n 2p).$fingerprint"
```

Each command starts only if the previous command had no error. As a result, an OpenSSL version without ML-DSA-65 shows errors and does not show a value. Komodo rejects the example fingerprint `47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=`.

### Signed requests

This example creates a signed request using `curl` and OpenSSL 3. The private key must be available as a PEM file at `key_path`. The example signs with only the Ed25519 key. Komodo only accepts this for a key that is not [enrolled for post-quantum signatures](../setup/advanced.mdx#post-quantum-signatures) (see post-quantum example below):

```bash
address=https://komodo.example.com
host=komodo.example.com  # the host of the address, as it is signed
path=/read/GetVersion
body='{}'
key_path=komodo.key

public_key=$(openssl pkey -in $key_path -pubout -outform DER | openssl base64 -A)
body_sha256=$(printf '%s' "$body" | openssl dgst -sha256 -r | cut -d' ' -f1)
# Sign right before sending: Core accepts the timestamp for 10 seconds by default.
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

#### Post-quantum example

This example signs the same request including the post quantum key (requires OpenSSL 3.5+). A post quantum enrolled key _must_ sign each request with both keys. When `signed_request_post_quantum_signatures` is `required`, Komodo rejects the request of a key that is not enrolled for post-quantum signatures. The commands calculate the post-quantum key as shown above:

```bash
address=https://komodo.example.com
host=komodo.example.com  # the host of the address, as it is signed
path=/read/GetVersion
body='{}'
key_path=komodo.key

public_key=$(openssl pkey -in $key_path -pubout -outform DER | openssl base64 -A)
# The post-quantum key. Keep pq.key as secret as the private key.
# Each command starts only if the previous command had no error.
# Without the seed, genpkey makes a random key.
rm -f pq.key
seed=$(openssl pkey -in $key_path -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n') &&
[ ${#seed} -eq 64 ] &&
pq_seed=$(openssl kdf -keylen 32 -kdfopt digest:SHA256 -kdfopt hexkey:"$seed" -kdfopt salt: \
  -kdfopt info:'mogh_pki ML-DSA-65 seed v1' HKDF | tr -d :) &&
[ ${#pq_seed} -eq 64 ] &&
openssl genpkey -algorithm ML-DSA-65 -pkeyopt hexseed:"$pq_seed" -out pq.key
pq_public_key=$(openssl pkey -in pq.key -pubout -outform DER | openssl base64 -A)
fingerprint=$(openssl pkey -in pq.key -pubout -outform DER | openssl dgst -sha256 -binary | openssl base64 -A)
body_sha256=$(printf '%s' "$body" | openssl dgst -sha256 -r | cut -d' ' -f1)
# Sign right before sending: Core accepts the timestamp for 10 seconds by default.
timestamp=$(date +%s%3N)  # unix milliseconds (GNU date)
nonce=$(openssl rand -hex 16)
printf 'MOGH2-ED25519-MLDSA65\n%s\n%s\n%s\nPOST\n%s\n%s\n%s\n%s' \
  "$public_key" "$fingerprint" "$host" "$path" "$timestamp" "$nonce" "$body_sha256" > message
# The Ed25519 signature (64 bytes), then the ML-DSA-65 signature.
signature=$({
  openssl pkeyutl -sign -rawin -inkey $key_path -in message
  openssl pkeyutl -sign -rawin -inkey pq.key -in message
} | openssl base64 -A)

curl "$address$path" \
  --header "Content-Type: application/json" \
  --header "X-API-PUBLIC-KEY: $public_key" \
  --header "X-API-PQ-PUBLIC-KEY: $pq_public_key" \
  --header "X-API-HOST: $host" \
  --header "X-API-TIMESTAMP: $timestamp" \
  --header "X-API-NONCE: $nonce" \
  --header "X-API-SIGNATURE: $signature" \
  --data "$body"
```
