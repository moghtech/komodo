# Automatic Updates

Komodo can automatically check for newer Docker image digests and redeploy resources when updates are found.

## Configuration

Both **Stacks** and **Deployments** support two update modes:

| Mode | Behavior |
|---|---|
| **Poll for Updates** | Checks for newer images with the same tag. Displays an update indicator in the UI and sends an alert (if an Alerter is configured). Does not redeploy. |
| **Auto Update** | Same check, but automatically redeploys services with newer images. Also sends an alert. |

:::note
Auto-update requires a "rolling" image tag like `:latest`. For pinned tags in git-sourced stacks, consider [Renovate](https://github.com/renovatebot/renovate).
:::

## Image Pulling

An auto-update redeploy of a **Stack** always runs `docker compose pull` first, even when the Stack's **Pre Pull Images** (`auto_pull`) setting is off. Without the pull there is nothing new on the host, `docker compose up` finds no change, the container keeps running the old digest — and the same update is rediscovered on the next poll. The forced pull is recorded on the update as a `Run Overrides` log.

**Deployments** always pull as part of a deploy, so this does not apply to them.
When that pull fails, an auto-update deploy fails before touching the running container, and its log shows the failed pull. Every other deploy whose pull fails still runs the image already on the host, eg. one built there, and its log shows the failed pull.

The pull passes `--ignore-buildable`, which skips services that declare a `build` section instead of failing the whole pull for a locally built image.

:::warning
A service declaring both `image` and `build` counts as buildable, so it is not pulled. If you rely on pulling a prebuilt image for such a service, remove the `build` section or pull it in a separate Stack.
:::

## Global Auto Update Procedure

New installs include a **Global Auto Update** Procedure, scheduled daily. It loops through all resources with either mode enabled and checks registries for newer digests.

```toml
[[procedure]]
name = "Global Auto Update"
description = "Pulls and auto updates Stacks and Deployments using 'poll_for_updates' or 'auto_update'."
tags = ["system"]
config.schedule = "Every day at 03:00"

[[procedure.config.stage]]
name = "Stage 1"
enabled = true
executions = [
  { execution.type = "GlobalAutoUpdate", execution.params = {}, enabled = true }
]
```

:::info
`GlobalAutoUpdate` can be integrated into other Procedures to coordinate timing with processes like backups. There is nothing special about the default Procedure — it is created for convenience.
:::

An auto update waits up to 1 hour for its deploy to finish, to send the auto updated alert, and `GlobalAutoUpdate` waits up to 1 hour for each resource it checks.
A deploy still running after that (eg. on a Docker daemon which stopped answering) goes on, but isn't waited for:
it sends no alert, and `GlobalAutoUpdate` logs it and moves on to the next resource.
