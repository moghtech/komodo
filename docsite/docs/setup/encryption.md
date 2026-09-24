# Encryption

Starting in **v2.4**, Komodo Core encrypts the secrets it stores on the database with an **encryption key**.
The fields listed below are stored as ciphertext, so a copy of the database made without the key, such as a leaked backup
or a database hosted elsewhere, doesn't reveal them. Copies of these secrets in other places can still be in plaintext,
see [What is encrypted](#what-is-encrypted) and [What stays in plaintext](#what-stays-in-plaintext).

:::note
By default, the key is a file in the `keys` volume on the Core host, and the bundled compose files keep the database volume on the same host.
A copy of that host's disk holds both the database and the key, so it isn't protected.
To protect against that, keep the database and the key on different disks or hosts.
:::

## What is encrypted

- **Secret Variables**, ie. Variables with the `secret` option checked in `Settings / Variables`. Non-secret Variables are stored as they are.
- **Git provider and image registry account tokens** added in `Settings / Providers`.
- **2FA credentials**: users' TOTP secrets, TOTP recovery code hashes, and passkeys.
- **Login provider client secrets** of the providers added in `Settings / Login`.
- **Resource secrets**: custom webhook secrets (Builds, Repos, Stacks, Syncs, Actions, Procedures), Alerter endpoint urls, and Server / Builder passkeys.

Values stored before the upgrade are **encrypted automatically on startup**.

These are **not** encrypted:

- Build secret args, Deployment / Stack environments, and file contents written in the UI.
  To keep secrets out of these configs, store the secret as a secret [Variable](../configuration/variables.md) and reference it with `[[SECRET_VARIABLE]]` interpolation.
  The value is only filled in when deploying, but a deployed Stack's contents then hold it, see [Deployed Stack files](#deployed-stack-files).
- The Stack file contents Core keeps: the remote and deployed contents, and the resolved compose config.
  Users without Write on the Stack see the values of secret Variables (and Core config secrets) in these, and in the file contents written in the UI, masked as `<SECRET_NAME>`.
- Values in the Core / Periphery config files (`[secrets]`, `[[git_provider]]`, ...). Core doesn't store them on the database,
  except where they are filled into a deployed Stack's files.
- Copies of the secrets made before the upgrade, the files written by Resource Syncs, and deployed Stack files. See [What stays in plaintext](#what-stays-in-plaintext).

Each value is envelope encrypted with **XChaCha20-Poly1305**: it gets its own data key, which is encrypted with the encryption key.
Every encrypted value records the **id** of the key it needs, and is bound to its field and document, so a value copied somewhere else fails to decrypt.

## What stays in plaintext

Encryption covers the secrets where Core stores them. Copies made before the upgrade are **not** changed:

- **Update history written before v2.4.** Updates are kept until they are deleted, and older logs can contain secrets:
  the config logged when a resource was created, the before / after TOML stored on every resource update,
  the TOML logged on every resource delete (whether made in the UI, with the API or by a Resource Sync),
  the resources logged by Commit Sync, and the values of secret Variables in their create / delete logs.
  From v2.4, update logs redact resource secrets, and mask secret Variable values and the secrets in Stack and Resource Sync file contents.
- **Resource Sync pending views computed before v2.4.** They show the secrets until the sync is next refreshed,
  on the resource poll interval or with the refresh button.
- **Database backups taken before the upgrade** contain every secret in plaintext.

If these copies are a concern, **rotate the affected secrets after upgrading**, such as provider tokens, webhook secrets and secret Variables.
The old copies then become useless. Redeploy the Stacks which use a rotated secret, so their deployed contents no longer hold the old value
(see [Deployed Stack files](#deployed-stack-files)).

### Resource Sync files

Commit Sync (Managed Mode) writes the secrets **in plaintext**: custom webhook secrets, Alerter endpoint urls, Server / Builder passkeys,
and with `include_variables`, the values of secret Variables. So does `Export to Toml`, for admins and users with Write access on the resource
(secret Variable values only for admins). They end up in the sync file, and so in the git repo of a repo based sync.
For a sync with its files in the UI, the committed file is stored on the database unencrypted.
Users without Write on the sync see the secrets in its file contents masked, but treat sync repos as secret, or keep these values out of synced resources.
See [Secrets in sync files](../automate/sync-resources.md#secrets-in-sync-files).

### Deployed Stack files

To deploy a Stack, Periphery writes its files, and Core stores the files as Periphery reads them back as the Stack's
deployed contents (and for files from a repo or the host, remote contents), **unencrypted**.
For a UI defined Stack, Periphery writes the compose file with `[[SECRET_VARIABLE]]` and the Core / Periphery config `[secrets]`
already filled in, so its deployed contents hold these values in plaintext.
So does the env file Komodo writes from the Stack `environment`, when it is tracked in `additional_env_files`,
and any secret written in the files of a repo or on the host. They end up in database backups as well.
In the resolved compose config, Periphery replaces the filled in secrets with `<SECRET_NAME>`.

Users without Write on the Stack see the secret Variables and Core config secrets in these contents masked as `<SECRET_NAME>`.
Periphery config secrets aren't known to Core, so they aren't masked.
After rotating a secret, redeploy the Stacks which use it, so the old value leaves their deployed contents.

## The encryption key

By default, Core uses `encryption_key = "file:/config/keys/encryption.key"`.
If the file doesn't exist on the first start, Core generates a new key there (readable only by its owner, `0600`),
in the same `keys` volume as the Core private key (`core.key`). **No configuration is required.**
The key file must be on persistent storage, like the `keys` volume of the bundled compose files.
If `/config/keys` isn't a volume (eg. when the Core private key is passed inline), the generated key is lost when the container is recreated,
Core then refuses to start, and the encrypted values can't be recovered. Mount a volume there, or point `KOMODO_ENCRYPTION_KEY_FILE` at a persistent path.

To provide your own key instead, generate a 32 byte base64 key:

```bash
km encryption-key generate --out encryption.key
## Or
openssl rand -base64 32
```

and pass it with `KOMODO_ENCRYPTION_KEY`, or as a file (eg. a docker compose secret) with `KOMODO_ENCRYPTION_KEY_FILE`.
`KOMODO_ENCRYPTION_KEY_FILE=/path` is the same as `KOMODO_ENCRYPTION_KEY=file:/path`: Core reads the file on startup,
and only generates a missing file when nothing on the database is encrypted yet (or, when [rotating](#rotating-the-key), only with the last key).

:::warning
Set a raw key (`KOMODO_ENCRYPTION_KEY` / `KOMODO_LAST_ENCRYPTION_KEY`) only in the Core service's `environment:`, or pass it as a
[compose secret](#docker-compose-secret). **Never put it in `compose.env`**: the bundled compose files pass `compose.env` to Periphery as well,
where it can be read from the container environment, including from Server terminals.
:::

On startup, Core logs the id of the key it is using: `Encryption key id: 5f3c...`.
The id is derived from the key without revealing it. Use `km encryption-key id <key>`
(or `km encryption-key id file:/path/to/encryption.key`) to see which key has which id.

:::danger Back up the encryption key
**Without the key, the encrypted values can't be recovered.** Back it up separately from your
[database backups](./backup.md), for example in a password manager.
Database backups (including `km database backup`) hold the encrypted values as ciphertext, and are only fully usable with the same key.

```bash
## Copy the key out of the Core container
## ('komodo-core-1' when deployed with 'docker compose -p komodo')
## Use the path of your 'encryption_key' if you moved it.
docker cp komodo-core-1:/config/keys/encryption.key ./encryption.key
```
:::

:::warning
Downgrading Komodo to a version before v2.4 after upgrading is **not supported**.
Older versions would read the encrypted values as they are, breaking every secret listed above.
:::

## Protecting the key

The bundled compose files mount the same `keys` volume into **both Core and Periphery**.
They exchange their public keys (`core.pub`, `periphery.pub`) through it, and the Core private key (`core.key`) is stored there as well.
With the default `encryption_key`, this means the **Periphery container can read `encryption.key`**, and so can any
Komodo user who can run commands or deploy containers on the Server running that Periphery:

- Users with `Terminal` access on the Server, as the Server terminals run inside the Periphery container.
- Users with Write on the Stacks, Deployments, Repos or Builds which run on the Server
  (including the ones they can move onto it with `Attach` on the Server, or on a Builder using it):
  - Stack `pre_deploy` / `post_deploy`, Repo `on_clone` / `on_pull` and Build `pre_build` commands run inside the Periphery container.
  - Stacks and Deployments can mount the `keys` volume, or the Docker socket, into their containers.
  - Stacks and Builds can point their paths at any file Periphery can read, whether their files are in the UI, in a repo or on the host,
    see [Limitations](#limitations).

Periphery also has the Docker socket, which makes it effectively root on the host:
through Docker, the same users can reach the Core container and its volumes.
Moving the key out of the shared volume, with one of the options below, stops it from being read as a plain file through Periphery,
but not through Docker. For full separation, only give `Terminal` access, and Write on Stacks, Deployments, Repos and Builds,
on the Server running Core to users you would trust with the key.

Wherever the key is, admins can reach it, and so can users with Write on an Action or Resource Sync,
which is [equivalent to admin](../configuration/permissioning.md#permission-levels). Actions run inside the Core container.

To keep the key away from Periphery, use one of these options.

### Core only volume

Mount a second volume into the Core service only, and point `encryption_key` at it:

```yaml
services:
  core:
    volumes:
      - keys:/config/keys
      ## Only mounted into Core
      - core-secrets:/config/secrets
      - (...unchanged)
    environment:
      KOMODO_ENCRYPTION_KEY_FILE: /config/secrets/encryption.key
      (...unchanged)

volumes:
  keys:
  core-secrets:
  (...unchanged)
```

On a new install, Core generates the key in the new volume on the first start.
To move the key of an existing install:

1. Add the `core-secrets` volume to the Core service **without** changing the encryption key setting, and redeploy.
2. Copy the key into it, keeping its `0600` permissions:
   ```bash
   docker exec komodo-core-1 cp -p /config/keys/encryption.key /config/secrets/encryption.key
   ```
3. Set `KOMODO_ENCRYPTION_KEY_FILE=/config/secrets/encryption.key` and redeploy.
   Check that the `Encryption key id` Core logs on startup didn't change.
4. Remove the old copy from the shared volume:
   ```bash
   docker exec komodo-core-1 rm /config/keys/encryption.key
   ```

Should Core start with the new setting before the key is copied, it refuses to start rather than generating a new key,
as the database already holds values encrypted with the old one.

### Docker compose secret

Pass the key as a [compose secret](https://docs.docker.com/compose/how-tos/use-secrets/), which is only mounted into Core.
Create the key file first, in a `secrets` folder next to the compose file:

```bash
## Run from the directory containing the 'komodo' folder with the compose files.
## New install: generate a new key (written with 0600 permissions)
km encryption-key generate --out komodo/secrets/encryption.key
## Existing install: copy out the current key instead
mkdir -p komodo/secrets
docker cp komodo-core-1:/config/keys/encryption.key komodo/secrets/encryption.key
chmod 600 komodo/secrets/encryption.key
```

```yaml
services:
  core:
    secrets:
      - encryption_key
    environment:
      KOMODO_ENCRYPTION_KEY_FILE: /run/secrets/encryption_key
      (...unchanged)

secrets:
  encryption_key:
    file: ./secrets/encryption.key
```

The secret is mounted read-only, so the file **must exist before Core first starts with it**: Core can't generate a key into it.
Keep the file outside the Periphery root directory (`PERIPHERY_ROOT_DIRECTORY`, default `/etc/komodo`), which is mounted into Periphery.
After switching an existing install, check that the `Encryption key id` didn't change, and remove the old copy with
`docker exec komodo-core-1 rm /config/keys/encryption.key`.

## Limitations

Some secrets stay readable outside of Core by design. Keep them in mind when giving out permissions:

- **Git provider tokens are saved in every clone.** Core (in its `repo_directory`, default `/repo-cache`) and Periphery
  clone repos with the git provider token in the remote url, so it is saved in plaintext in each clone's `.git/config`.
  Anyone who can read the files of a clone can read the token, such as users with `Terminal` access on the Server,
  the commands Stacks, Repos and Builds run there, and containers which mount the clone directory.
  Core doesn't read or write files inside `.git` for users, but Periphery doesn't check.
  Use tokens with only the access Komodo needs, such as fine grained tokens scoped to the repos.
- **Periphery doesn't restrict file paths.** Periphery writes, reads and deploys the files of every Stack and Build,
  repo based ones included, at the configured paths (`run_directory` / `file_paths`, env and config files, `build_path` / `dockerfile_path`),
  which can be absolute or lead outside with `..`.
  So users with Write on a Stack or Build on a Server can read and write any file which Periphery can access on that host,
  such as the encryption key in a shared `keys` volume. The Stack files Periphery reads become its remote / deployed contents,
  which show in the Stack info to everyone who can read it. Only give Write on Stacks and Builds on a Server to users you would trust with the files on that host.
- **Core checks paths only for its own reads and writes, when used, not when saved.** Core rejects the file paths of repo based Stacks and Builds,
  and of Resource Syncs, which lead outside their directory when it reads or writes the files itself (to show, compare and commit them).
  A config with such a path can still be saved, and shows an error once Core reads the files. Deploys and builds on Periphery use the paths unchecked, see above.
- **Masking file contents is best effort.** For users without Write, Core masks the secret values it knows (and in sync files,
  the values declared as secrets) in their common quoted forms. A value which is encoded differently isn't masked,
  nor are secrets Core doesn't know, such as Periphery config secrets filled into a UI defined Stack.
  After a secret is rotated, contents still holding the old value (eg. a Stack's deployed contents until it is redeployed) show it.
- **Plaintext copies remain.** Update history written before v2.4, database backups taken before the upgrade, the files
  Commit Sync writes and the deployed Stack files keep secrets in plaintext. See [What stays in plaintext](#what-stays-in-plaintext).

## Startup checks

Before touching any encrypted value, Core checks that it has the keys the database needs.

- If the database holds values encrypted with a key which is neither `encryption_key` nor `last_encryption_key`,
  **Core refuses to start**. The error lists the key ids the database needs, so you can find the matching key.
- If `encryption_key` points to a file which doesn't exist, but the database already holds encrypted values,
  **Core refuses to generate a new key**, which couldn't decrypt them. Restore the key file, or configure the matching key.

## Rotating the key

Set the old key as `last_encryption_key` and the new key as `encryption_key`.
On the next startup, Core re-encrypts every value still under the old key.

Using the default key file:

1. Move the current key aside:
   ```bash
   docker exec komodo-core-1 mv /config/keys/encryption.key /config/keys/encryption.old.key
   ```
   Core keeps running with the key it already loaded.
   Should it restart before the next step, it refuses to start rather than generating a new key.
2. Configure the old key as the last key:
   ```bash
   ## compose.env
   KOMODO_LAST_ENCRYPTION_KEY_FILE=/config/keys/encryption.old.key
   ```
   or `last_encryption_key = "file:/config/keys/encryption.old.key"` in the config file.
3. Redeploy Core. It generates a new `encryption.key`, re-encrypts every value (logged as `Encryption sweep | ... | rotated N`),
   and then logs that `last_encryption_key` can be removed.
4. Remove `last_encryption_key`, redeploy, and **back up the new key**.

With the key in a [Core only volume](#core-only-volume), use the same steps with the `/config/secrets` paths.

With keys passed directly (`KOMODO_ENCRYPTION_KEY`, set in the Core service's `environment:`, not in `compose.env`),
move the old value to `KOMODO_LAST_ENCRYPTION_KEY`, put the new key in `KOMODO_ENCRYPTION_KEY`, redeploy, and remove the last key afterwards.

With a [compose secret](#docker-compose-secret), generate the new key with `km encryption-key generate --out <file>`,
pass it as the `KOMODO_ENCRYPTION_KEY_FILE` secret, and pass the old key file as a second secret with `KOMODO_LAST_ENCRYPTION_KEY_FILE`.
Redeploy, and remove the last key afterwards.

:::info
Keep old keys for as long as you keep database backups made with them.
Restoring such a backup requires the old key as `encryption_key` or `last_encryption_key`.
:::
