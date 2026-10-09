# Backup and Restore

Komodo can automatically back up its database on a schedule and restore from any previous snapshot. Backups are gzip-compressed and stored on disk or a remote server, and by default the most recent 14 backups are stored. The backup and restore operations are handled by the [Komodo CLI](../ecosystem/cli), which is packaged in the Core image for convenience.

## Scheduled Backup

New installs (v1.19.0+) automatically create the
**Backup Core Database** [Procedure](../automate/procedures#procedures), scheduled daily.
If you don't have it, this is the Toml:

```toml
[[procedure]]
name = "Backup Core Database"
description = "Triggers the Core database backup at the scheduled time."
tags = ["system"]
config.schedule = "Every day at 01:00"

[[procedure.config.stage]]
name = "Stage 1"
enabled = true
executions = [
  { execution.type = "BackupCoreDatabase", execution.params = {}, enabled = true }
]
```

:::info
You are also able to integrate `BackupCoreDatabase` into other Procedures, for example to trigger
this process before launching a backup container. There is nothing special about this Procedure,
it's just created by default for guidance / convenience.
:::

## Backups

When Komodo takes a database backup, it creates a **folder named for the time the backup was taken**,
and dumps the gzip-compressed documents to files in this folder. 
In order to store the backups to disk, **mount a host path to `/backups`** in the Komodo Core container.
The bundled compose files mount `COMPOSE_KOMODO_BACKUPS_PATH` from `compose.env` there, by default `/etc/komodo/backups`.

The backups hold everything on the database which isn't [encrypted](./encryption.md), such as user password hashes
and resource configs (eg. Stack and Deployment environments). So the backup folders and files are written readable
by their owner only (`0700` / `0600`), which is root in the Core container.

- Backups taken before v2.4 keep the permissions they were written with. Restrict them with
  `chmod -R go-rwx /etc/komodo/backups` (or your backups path).
- The default path is inside the Periphery root directory (`/etc/komodo`), which the bundled compose files mount into Periphery.
  Periphery runs as root, so users with `Terminal` access on that Server, or who can run commands there, can read the backups.
  Use a path outside the Periphery root directory to keep them from Periphery.

Due to its larger size and relative unimportance, the `Stats` collection (containing historical server cpu / mem / disk usage)
is not included in dated backups. Just latest Stats are maintained at the top level of the backup folder.

In order to prevent unbounded growth, the backup process implements a pruning feature which will ensure
only the most recent 14 complete backup folders are kept (see below). To change this number, set `max_backups` (`KOMODO_CLI_MAX_BACKUPS`)
in `core.config.toml`, `komodo.cli.toml`, or in the Core container environment.
Prune only touches the dated backup folders (named like `2025-08-12_03-00-01`): anything else in the backups folder,
like the `.stfolder` of a sync tool or the `lost+found` of a dedicated disk, is left alone.

Each collection is written to `<Collection>.gz.tmp` first, and renamed to `<Collection>.gz` once complete.
A backup which fails to write, compress or sync a file:

- fails: `km database backup` exits with `1`, and the `BackupCoreDatabase` Update shows as failed,
- doesn't prune old backups,
- never truncates an existing file, like the `Stats.gz` of the previous backup.

Once every collection is backed up, the backup marks its dated folder complete: it writes a `COMPLETE` file
(listing the documents backed up per collection) last. A failed backup leaves its folder with only the collections
which finished, and without the mark:

- `km database restore` without `--restore-folder` restores the newest complete backup (and logs which).
  An incomplete folder is only restored when given with `--restore-folder`, with a warning.
- Pruning keeps the newest `max_backups` complete backups, and removes the folders older than them.
  Incomplete folders don't count towards `max_backups`, and the ones newer than the oldest kept backup stay, to look into.
- Only folders named like a backup (eg. `2025-08-12_03-00-01`) count. Other files and directories in the backups
  folder (eg. `lost+found`, a `.stfolder` or `.git`) are left alone.

Backups made before v2.4 have no mark: restore one of them with `--restore-folder`.
Pruning removes them once `max_backups` marked backups exist.

```
# Folder structure
/backups
| 2025-08-12_03-00-01
| | Action.gz
| | Alerter.gz
| | ...
| | COMPLETE
| 2025-08-13_03-00-01
| 2025-08-14_03-00-01
| ...
| Stats.gz
```

:::warning Back up the encryption key
The secrets Komodo stores on the database (secret Variables, provider tokens, 2FA credentials, ...)
are [encrypted](./encryption.md) with the Core encryption key, so the backups hold them as ciphertext.
Copies of secrets in other places, such as in [deployed Stack files](./encryption.md#deployed-stack-files), are not encrypted.
**A backup is only fully usable with the same key.** Back up `/config/keys/encryption.key` separately from the database backups.

The rest of the database, such as resource configuration, is not encrypted.
You may want to encrypt the files before backing up remotely if your backup solution doesn't support that natively.
:::

## Remote Backups

Since database backup is actually a function of the [Komodo CLI](../ecosystem/cli), you can also backup directly to
a remote server using the `ghcr.io/moghtech/komodo-cli` image. This service will backup once and then exit, so the scheduled deployment should still happen using a Procedure or Action:

```yaml
services:
  cli:
    image: ghcr.io/moghtech/komodo-cli
    command: km database backup -y
    volumes:
      - /path/to/komodo/backups:/backups
    environment:
      ## Database port must be reachable.
      KOMODO_DATABASE_ADDRESS: komodo.example.com:27017
      KOMODO_DATABASE_USERNAME: <db username>
      KOMODO_DATABASE_PASSWORD: <db password>
      KOMODO_DATABASE_DB_NAME: komodo
      KOMODO_CLI_MAX_BACKUPS: 30 # set to your preference
```

:::warning
This needs the database port published to the remote host, which the bundled compose files don't do
(their commented out mapping only publishes it on the local host). Anyone who can reach the port can try to log in:
first change the database credentials from the `compose.env` defaults, and limit which hosts can reach the port.
:::

## Restore

The Komodo CLI handles database restores as well.

```yaml
services:
  cli:
    image: ghcr.io/moghtech/komodo-cli
    ## Optionally specify a specific folder with `--restore-folder`,
    ## otherwise restores the most recent complete backup.
    command: km database restore -y # --restore-folder 2025-08-14_03-00-01
    volumes:
      # Same mount to backup files as above
      - /path/to/komodo/backups:/backups
    environment:
      ## Database port must be reachable.
      ## Note the different env vars needed compared to backup.
      ## This is to prevent any accidental restores.
      KOMODO_CLI_DATABASE_TARGET_ADDRESS: komodo.example.com:27017
      KOMODO_CLI_DATABASE_TARGET_USERNAME: <db username>
      KOMODO_CLI_DATABASE_TARGET_PASSWORD: <db password>
      KOMODO_CLI_DATABASE_TARGET_DB_NAME: komodo-restore
```

:::warning
The restore process can be run multiple times with same backup files, and won't create any extra copies.
HOWEVER it will not "clear" the target database beforehand. If the restore database is already populated,
those old documents will also remain. You may want to drop / delete the target database
before restoring to it in this case.
:::

:::info
Core must be started with the [encryption key](./encryption.md) the backup's secrets were encrypted with,
as `encryption_key` or `last_encryption_key`. Otherwise it refuses to start, listing the key ids the database needs.
:::

## Consistency

So long as the backup process completes successfully, the files produces can always be restored
no matter how active the Komodo instance is at the time of backup. However writes that happen during
the backup process, such as updates to the resource configuration, may or may not be included in the backup
depending on the timing.

While it should be rare that this causes any kind of issue when it comes to restoring, if your
Komodo undergoes a lot of usage at all hours and you are worried about consistency,
you could consider [locking](https://www.mongodb.com/docs/manual/reference/method/db.fsyncLock/#mongodb-method-db.fsyncLock)
Mongo before the backup. Just make sure to [unlock](https://www.mongodb.com/docs/manual/reference/method/db.fsyncUnlock/)
the database afterwards.