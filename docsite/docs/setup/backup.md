# Backup and Restore

Komodo can automatically back up its database on a schedule and restore from any previous snapshot. Backups are gzip-compressed and stored on disk or a remote server, and by default the most recent 14 backups are stored. The backup and restore operations are handled by the [Komodo CLI](../ecosystem/cli), which is packaged in the Core image for convenience.

## Scheduled Backup

New installs (v1.19.0+) automatically create the **Backup Core Database** [Procedure](../automate/procedures#procedures), scheduled daily.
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
and dumps the gzip-compressed documents to files in this folder. In order to store the backups to disk, **mount a host path to `/backups`** in the Komodo Core container. The bundled compose files mount `COMPOSE_KOMODO_BACKUPS_PATH` from `core.env` there, by default `/etc/komodo/backups`. Folders / files are written with `0700` / `0600`.

:::warning Back up the encryption key
The backups are a full dump of each collection in the database, but **do not include the encryption key**. Secrets and other sensitive data are still [encrypted](../configuration/encryption.md) in the backup. Komodo must be given the same encryption key (`/config/keys/encryption.key`) used when the backup was taken or it refuses to start, so make sure to **back the key up as well**. Avoid storing the database backup and the encryption key together, as access to both reveals the secrets.

Also make a backup of `/config/keys/core.key`. Without this file, Periphery rejects connections from Komodo Core after a restore.
:::

### Stats

Due to its larger size and relative unimportance, the `Stats` collection (containing historical server cpu / mem / disk usage) is not included in dated backups. Just latest Stats are maintained at the top level of the backup folder.

### Completion

Each collection is written to `<Collection>.gz.tmp` first, and renamed to `<Collection>.gz` once complete. Once every collection is complete, the backup marks its dated folder complete by writing a `COMPLETE` file which lists the documents backed up per collection. A failed backup leaves its folder with only the collections which finished successfully and with no `COMPLETE` file.

A backup also writes a `STARTED` file when it starts. A folder that has `STARTED` but not `COMPLETE` is a failed backup. This differentiates folders that have no marker files at all as backups from before v2.4.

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
The restore process can be run multiple times with the same backup files, and won't create any extra copies.
HOWEVER it will not "clear" the target database beforehand. If the restore database is already populated,
those old documents will also remain. You may want to drop / delete the target database
before restoring to it in this case.
:::

## Consistency

So long as the backup process completes successfully, the files it produces can always be restored
no matter how active the Komodo instance is at the time of backup. However writes that happen during
the backup process, such as updates to the resource configuration, may or may not be included in the backup
depending on the timing.

While it should be rare that this causes any kind of issue when it comes to restoring, if your Komodo undergoes a lot of usage at all hours and you are worried about consistency, you could consider [locking](https://www.mongodb.com/docs/manual/reference/method/db.fsyncLock/#mongodb-method-db.fsyncLock) Mongo before the backup is taken. Just make sure to [unlock](https://www.mongodb.com/docs/manual/reference/method/db.fsyncUnlock/) the database afterwards.

## Pruning

In order to prevent unbounded growth, the backup process implements a pruning feature which will ensure only the most recent 14 complete backup folders are kept (see below). To change this number, set `max_backups` (`KOMODO_CLI_MAX_BACKUPS`) in `core.config.toml`, `komodo.cli.toml`, or in the Core container environment. Prune only touches the dated backup folders (named like `2025-08-12_03-00-01`): anything else in the backups folder, like the `.stfolder` of a sync tool or the `lost+found` of a dedicated disk, is left alone. Incomplete backups do not count toward the `max_backups`, but rather count to their own maximum of `max_backups` before being pruned. A backup from before v2.4 is kept until `max_backups` complete backups are newer.
