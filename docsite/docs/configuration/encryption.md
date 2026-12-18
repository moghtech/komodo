# Encryption

Starting in **v2.4**, Komodo Core encrypts the secrets it stores on the database with an **encryption key**. The fields listed below are stored as ciphertext, so a copy of the database without the key doesn't reveal any sensitive information.

Values are envelope encrypted with **XChaCha20-Poly1305**. Every encrypted value records the **fingerprint** of the key it was encrypted with and is bound to its document ID and field. A value copied to another database row (ie. through direct access) fails to decrypt.

```mermaid
flowchart LR
  Store["Key file / config"] -->|holds| EK["Encryption key"]
  EK -->|decrypts| Items["Raw secrets"]
  DB[("Database")] -->|ciphertext| Items
```

:::info
By default, the key is a file in the `keys` volume on the Core host (`/config/keys/encryption.key`), and the bundled compose files store the database volume on the same host. If a single host's disk holds both the database _and_ the key, it isn't very protected. To improve security, keep the database and the key on different hosts.
:::

## What is encrypted

- **Secret Variables**, ie. Variables with the `secret` option checked in `Settings / Variables`. Non-secret Variables are stored in plaintext.
- **Git provider and image registry account tokens** added in `Settings / Providers`.
- **Login provider client secrets** of the providers added in `Settings / Login`.
- **2FA credentials**: users' TOTP secrets, TOTP recovery code hashes, and passkeys.
- **Resource secrets**: Environments, file contents written in the UI, secret args, custom webhook secrets, and Alerter endpoint urls.
- **Cached file contents**: Stack `remote` and `deployed` cache, the resolved compose config at deploy time, Resource Sync and Build file caches.
- **Update history**: the configuration text and the logs of each Update, and the pending changes of a Resource Sync.

Values stored before the **v2.4** upgrade are **encrypted automatically on startup**. Komodo encrypts the Update history in the background after it starts, and the Core log shows when this is done.

## The encryption key

By default, Komodo uses `encryption_key = "file:/config/keys/encryption.key"` (inside the `keys` volume). If the file doesn't exist on the first start, Komodo generates a new key at the specified path. If you change the path, make sure the key is mounted to some persistent storage.

The key can also be generated and provided inline:

```bash
km encryption-key generate --out encryption.key
## Or
openssl rand -base64 32
```

On startup, Komodo logs the fingerprint (id) of the encryption key it is using: `Encryption key id: 5f3c...`. The id is derived from the key without revealing it. Find it with `km encryption-key id file:/config/keys/encryption.key`.

:::danger Back up the encryption key
**Without the key, the encrypted values can't be recovered.** Back it up separately from your [database backups](../setup/backup.md), for example in a password manager.
:::

## Rotating the key

There are two ways to rotate the key:

- **The admin-only `RotateEncryptionKey` execution**. This works when the key is a file in a directory Komodo Core can write to (`file:/path`). It can be scheduled with a Procedure, just make sure to backup the new key afterwards. Note: this execution does not rotate a key file in `/run/secrets/`.
- **Through the config**: Set the old key as `last_encryption_key` and the new one as `encryption_key`, then restart Komodo.

A [Resource Sync](../automate/sync-resources.md#secrets-in-sync-files) commits secret Variables encrypted with the key. After a rotation, the encrypted values in its files are under the previous key: a managed Sync shows them as pending, and committing it again writes them under the new key. Until then, running the Sync only opens them while Komodo still has the previous key (eg. as `last_encryption_key`), so commit managed Syncs right after a rotation.

A key rotation also encrypts the texts of the Updates again with the new key, which can take some time with many updates. When you start Komodo with `last_encryption_key`, Komodo does this in the background. Keep the previous key until the log shows that the Updates are done.

:::info
Keep old keys for as long as you keep database backups made with them. Restoring such a backup requires the key in use when the backup was taken.
:::
