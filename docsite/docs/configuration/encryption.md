# Encryption

Starting in **v2.4**, Komodo Core encrypts the secrets it stores on the database with an **encryption key**. The fields listed below are stored as ciphertext, so a copy of the database without the key doesn't reveal any sensitive information. Copies of these secrets in Updates before **v2.4** can still be in plaintext, see [What is encrypted](#what-is-encrypted) and [What stays in plaintext](#what-stays-in-plaintext).

:::info
By default, the key is a file in the `keys` volume on the Core host (`/config/keys/encryption.key`), and the bundled compose files keep the database volume on the same host. A copy of that host's disk holds both the database and the key, so it isn't protected. To improve security, keep the database and the key on different hosts.
:::

## What is encrypted

- **Secret Variables**, ie. Variables with the `secret` option checked in `Settings / Variables`. Non-secret Variables are stored in plaintext.
- **Git provider and image registry account tokens** added in `Settings / Providers`.
- **Login provider client secrets** of the providers added in `Settings / Login`.
- **2FA credentials**: users' TOTP secrets, TOTP recovery code hashes, and passkeys.
- **Resource secrets**: custom webhook secrets and Alerter endpoint urls.
- **Cached file contents**: the Stack `remote` and `deployed` file contents Core keeps cached, plus the full resolved compose config, the Resource Sync files, and the Build dockerfile. They can hold any secret, such as the secret Variables filled into a deployed Stack's files. They are only returned to admins and users with `Write` or the [`Inspect` specific permission](./permissioning.md#specific-permissions) on the resource, and users without Write see the values masked as `<SECRET_NAME>`.

Values stored before the upgrade are **encrypted automatically on startup**.

These are **not** encrypted:

- **Deployment / Stack environments, Build secret args, and file contents written in the UI**. To keep secrets out of these configs, store the secret as a secret [Variable](./variables.md) and reference it with `[[SECRET_VARIABLE]]` interpolation. The value is only filled in when deploying, but a deployed Stack's file contents then hold it, see [Deployed Stack files](#deployed-stack-files).
- **Values in the Core / Periphery config files** (`[secrets]`, `[[git_provider]]`, ...). Core doesn't store them on the database, except where they are filled into a deployed Stack's files.
- Copies of the secrets made before the upgrade, the files written by Resource Syncs, and deployed Stack files on the host. See [What stays in plaintext](#what-stays-in-plaintext).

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

Commit Sync (Managed Mode) writes the secrets **in plaintext**: custom webhook secrets, Alerter endpoint urls,
and with `include_variables`, the values of secret Variables. So does `Export to Toml`, for admins and users with Write access on the resource
(secret Variable values only for admins). They end up in the sync file, and so in the git repo of a repo based sync.
For a sync with its files in the UI, the committed file is the sync's `file_contents` config, stored on the database unencrypted
(the files Core caches from a repo or the host are encrypted).
The file contents are only returned to admins and users with Write or the [`Inspect`](./permissioning.md#specific-permissions) permission on the sync,
and users without Write see the secrets in them masked, but treat sync repos as secret, or keep these values out of synced resources.
See [Secrets in sync files](../automate/sync-resources.md#secrets-in-sync-files).

### Deployed Stack files

To deploy a Stack, Periphery writes its files **on the host, in plaintext**. For a UI defined Stack, it writes the compose file
with `[[SECRET_VARIABLE]]` and the Core / Periphery config `[secrets]` already filled in, and so does the env file Komodo writes
from the Stack `environment`, when it is tracked in `additional_env_files`. Anyone who can read the Stack's directory on the host
reads these values. Core stores the files as Periphery reads them back as the Stack's deployed contents (and for files from
a repo or the host, remote contents) encrypted, so a database backup holds them as ciphertext.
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
and only generates a missing file when nothing on the database is encrypted yet (or, when [rotating](#rotating-the-key), only with the previous keys).

:::warning
Set a raw key (`KOMODO_ENCRYPTION_KEY` / `KOMODO_LAST_ENCRYPTION_KEY`) only in the Core service's `environment:`, or pass it as a
[compose secret](#docker-compose-secret). **Never put it in `core.env` or `periphery.env`**: the compose files before v2.4 passed their one env file, `compose.env`,
to Periphery as well (now Periphery gets only `periphery.env`), where it can be read from the container environment, including from Server terminals.
:::

On startup, Core logs the id of the key it is using: `Encryption key id: 5f3c...`.
The id is derived from the key without revealing it. Use `km encryption-key id <key>`
(or `km encryption-key id file:/path/to/encryption.key`) to see which key has which id.

:::danger Back up the encryption key
**Without the key, the encrypted values can't be recovered.** Back it up separately from your
[database backups](../setup/backup.md), for example in a password manager.
Database backups (including `km database backup`) hold the encrypted values as ciphertext, and are only fully usable with the same key.
Back up the key again after each [rotation](#rotating-the-key).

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
which is [equivalent to admin](./permissioning.md#permission-levels). Actions run inside the Core container.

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

If a [rotation](#rotate-while-core-runs) left a previous key at `/config/keys/encryption.key.old`, move it to `/config/secrets/encryption.key.old`
the same way (steps 2 and 4), so it doesn't stay in the shared volume. Core then loads it from there as the previous key.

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

- **Git provider tokens are handed to git, not saved in clones.** Core (in its `repo_directory`, default `/repo-cache`) and Periphery
  give git the token as an `Authorization` header in the environment of each command which reaches the remote (clone, fetch, pull, push),
  scoped to the repo's url. It is not written to the clone's `.git/config` (where a Docker build whose context is the clone
  would ship it into the image), nor put on the git command line (which every local user can read in `ps`).
  While such a git command runs, its environment is readable by the same OS user (Periphery's) and root, eg. from a `Terminal` on the Server.
  Clones made before v2.4 keep the token in their remote url until Komodo pulls them next, which rewrites the url without it.
  For clones Komodo no longer pulls, re-clone them or run `git remote set-url origin <url without the token>` in them.
  The commands run in a clone (On Clone / On Pull, Terminals) don't get the token: a `git pull` or `git submodule update`
  of a private repo there needs credentials of its own.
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

- If a `<key file>.next` exists, a [rotation while Core runs](#rotate-while-core-runs) was interrupted. Core completes it before loading the keys:
  it keeps the key file's key at `<key file>.old` and renames `.next` onto the key file. If another process sharing the key files is rotating
  the key right now (eg. the Core container being replaced, which hasn't stopped yet), Core waits for it to finish instead. Core refuses to start if one of these files can't be read,
  or if `<key file>.old` holds a key that values on the database still need. In that case, move that file elsewhere and configure it as `last_encryption_key`.
  If completing the rotation replaced the key kept at `<key file>.old`, the startup warning names it, so you can make sure a copy is kept with older database backups.
- If the database holds values encrypted with a key which is not `encryption_key`, `last_encryption_key`,
  or the previous key kept at `<key file>.old` by a rotation, **Core refuses to start**.
  The error lists the key ids the database needs, so you can find the matching key.
- If `encryption_key` points to a file which doesn't exist, but the database already holds values encrypted with a key other than these previous keys,
  **Core refuses to generate a new key**, which couldn't decrypt them. Restore the key file, or configure the matching key.

## Rotating the key

There are two ways to rotate the key:

- **[While Core runs](#rotate-while-core-runs)**, with the `RotateEncryptionKey` execution.
  This works when the key is a file (`file:/path`, the default `/config/keys/encryption.key`) in a directory Core can write to.
- **[Through the config](#rotate-through-the-config)**, for any key: set the old key as `last_encryption_key`, the new one as `encryption_key`, and restart Core.
  Use this for keys passed directly (`KOMODO_ENCRYPTION_KEY`) and for [compose secrets](#docker-compose-secret).

### Rotate while Core runs

Run the `RotateEncryptionKey` execution. It is **admin only**. There are a few ways to run it:

- **From a [Procedure](../automate/procedures.md#procedures)**: add a `Rotate Encryption Key` execution to a stage (it has no parameters), and run the Procedure:

  ```toml
  [[procedure]]
  name = "Rotate Encryption Key"

  [[procedure.config.stage]]
  name = "Rotate"
  enabled = true
  executions = [
    { execution.type = "RotateEncryptionKey", execution.params = {}, enabled = true }
  ]
  ```

- **With the [CLI](../ecosystem/cli.mdx)**: `km x rotate-encryption-key`.
- **With the [API](../ecosystem/api.md)**: `komodo.execute("RotateEncryptionKey", {})`.

With the default `encryption_key = "file:/config/keys/encryption.key"`, the rotation:

1. Brings every value under the current key first, as the startup sweep does. If a value would still need a previous key after this,
   for example because it failed to decrypt, the rotation is refused, since step 3 may replace the only copy of that key.
2. Locks `encryption.key.lock`, so no other process sharing the key files (eg. a Core starting up) changes them at the same time, and checks that `encryption.key`
   still holds the key Core is using and can be replaced. Then generates a new key, and writes it to `encryption.key.next`.
3. Keeps the current key at `encryption.key.old`, replacing the key an earlier rotation kept there.
4. Renames `encryption.key.next` onto `encryption.key`. From here Core encrypts with the new key, and still decrypts values under the old one.
5. Re-encrypts every value under the new key. Values written during the rotation are handled too: Core re-encrypts again while any remain,
   and once none do, waits a few seconds and checks again for writes that were still in progress.

The rotation Update shows the old and new key ids, and how many values were re-encrypted in each field. It never contains the keys.
If any values are left under the old key (or under `last_encryption_key`), the Update shows them as `Values Remaining`, and Core re-encrypts them on the next startup.
Keep `encryption.key.old` (or `last_encryption_key`) until then.
If values are left under an earlier key that is no longer stored anywhere, such as the key this rotation replaced at `encryption.key.old`,
the Update shows them as `Previous Key Missing`. Core still decrypts them until it restarts, but then **refuses to start** while they remain:
restore that key from your key backups and configure it as `last_encryption_key` before restarting Core.

If writing or renaming the key files fails (steps 2 to 4), Core removes `encryption.key.next` and reads the key file back
before undoing anything, since a step can report an error and still have happened (eg. a rename retried over NFS,
or a directory sync failing after the rename):

- **The key file holds the current key**: the rotation is cancelled, and Core keeps using the current key.
  `encryption.key.old` gets back the key it held if step 3 replaced it (or is removed again, if there was none).
  If the key it held can't be put back, the error names the key id, so you can restore it from your key backups.
- **The key file holds the new key**: the rename happened after all. The rotation goes on (the current key is kept at `encryption.key.old`),
  and a warning logs the error.
- **Anything else** (the key file can't be read, or holds another key), or the key file holds the current key but `encryption.key.next`
  was already gone (the rename may have happened without the key file showing it yet, eg. on a network file system which caches it):
  nothing is undone. Core keeps using the current key, which it keeps at `encryption.key.old`,
  and the error asks you to check the key files before restarting Core.

In every case the key the values are encrypted with stays on disk. If `encryption.key.next` can't be removed, `encryption.key.old`
keeps the current key, and the next startup completes the rotation.
If Core stops partway through, the next startup completes the rotation. It makes a leftover `encryption.key.next` the key file,
keeping the current key at `encryption.key.old`, and re-encrypts the values still under the old key.

Core replaces `encryption.key.old` by removing it and writing a new file, never by writing into the existing file.
So a hard link to it (eg. a backup made with `ln`) keeps the key it held.

The rotation keeps who can read the key: the new `encryption.key` and `encryption.key.old` get the owner, group and mode
of `encryption.key`, and on Linux also its ACL (`setfacl`) and SELinux / Smack label. So a group or ACL giving a backup job
read access to the key file keeps working. Giving a file to another user needs root: if Core can't give them
(eg. Core doesn't run as root and the key file belongs to another user), the rotation is refused before the key file changes.
When completing an interrupted rotation on startup, Core logs a warning instead, as it has to complete it.

After the rotation:

- **Back up the new key file.** The encrypted values can't be recovered without it.
- The **previous key stays at `encryption.key.old`**. Database backups taken before the rotation need it to be restored,
  so keep a copy with those backups. On startup, Core loads it as a previous key, and logs whether any values still need it.
  Only delete it once those backups are no longer needed, and a Core restart has logged `No values remain encrypted with the previous encryption key`.
  **The next rotation replaces it**, so copy it off before rotating again. The rotation Update says when it replaced a key.

The rotation is refused, and the key stays the same, when:

- `encryption_key` is a key given directly, not a `file:` path (or `KOMODO_ENCRYPTION_KEY_FILE`). Rotate [through the config](#rotate-through-the-config) instead.
- The database holds values under a key Core doesn't know, or values still need a previous key after step 1. The error names the key ids and fields.
- Another rotation is already running, in this Core or in another process sharing the key files (eg. a Core starting up).
- `encryption.key.next` is left from an interrupted rotation. Restart Core to complete it.
- The key file no longer holds the key Core is using, for example because it was replaced outside Core. Restart Core first.
- The key file is mounted on its own, see below.
- The key file is a symlink. Replacing the link would leave the file it points to with the previous key: set `encryption_key` to the real path (the error names it) and restart Core first.
  A key file managed outside Core, such as a Kubernetes Secret (mounted as symlinks), is rotated [through the config](#rotate-through-the-config) instead.
- Core can't give the new key file the owner, group, mode or ACL / label of the key file, see above.

Core writes `.next`, `.old` and `.lock` next to the key file, and renames `.next` onto it, so the key file's **directory** must be writable
and on persistent storage, like the `keys` volume of the bundled compose files or a [Core only volume](#core-only-volume).
`encryption.key.lock` is an empty file that Core locks while it changes the key files. Leave it in place.
A key file mounted on its own, such as a [compose secret](#docker-compose-secret) or a single file bind mount, can't be replaced this way:
the rotation is refused before any file is changed, and Core keeps using the current key.

### Rotate through the config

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
   ## core.env
   KOMODO_LAST_ENCRYPTION_KEY_FILE=/config/keys/encryption.old.key
   ```
   or `last_encryption_key = "file:/config/keys/encryption.old.key"` in the config file.
3. Redeploy Core. It generates a new `encryption.key`, re-encrypts every value (logged as `Encryption sweep | ... | rotated N`),
   and then logs that `last_encryption_key` can be removed.
4. Remove `last_encryption_key`, redeploy, and **back up the new key**.

With the key in a [Core only volume](#core-only-volume), use the same steps with the `/config/secrets` paths.

With keys passed directly (`KOMODO_ENCRYPTION_KEY`, set in the Core service's `environment:`, not in `core.env`),
move the old value to `KOMODO_LAST_ENCRYPTION_KEY`, put the new key in `KOMODO_ENCRYPTION_KEY`, redeploy, and remove the last key afterwards.

With a [compose secret](#docker-compose-secret), generate the new key with `km encryption-key generate --out <file>`,
pass it as the `KOMODO_ENCRYPTION_KEY_FILE` secret, and pass the old key file as a second secret with `KOMODO_LAST_ENCRYPTION_KEY_FILE`.
Redeploy, and remove the last key afterwards.

:::info
Keep old keys for as long as you keep database backups made with them.
Restoring such a backup requires the old key as `encryption_key` or `last_encryption_key`, or at `<key file>.old`.
:::
