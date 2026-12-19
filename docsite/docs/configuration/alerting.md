# Alerting

Komodo opens an **alert** when something may need attention, like an unreachable Server, a container which changes state, a failed Procedure, an available image update, and more. Alerts are listed on the **Alerts** page with a level of `OK`, `WARNING` or `CRITICAL`, and most resolve on their own once the condition clears. They are stored in the database and pruned after `keep_alerts_for_days` (`14` by default).

## Alerters

**Alerters** deliver the alerts to various endpoints, filtering which alerts are sent based on its configuration. Every alert goes to every enabled Alerter with matching filters, unless the Alerter is in a [maintenance window](#maintenance-windows). Create Alerters on the **Alerters** page, or in a [Resource Sync](../automate/sync-resources.md) file.

```mermaid
flowchart LR
  Alert["Alert"] --> A1["Alerter 1"]
  Alert --> A2["Alerter 2"]
  Alert --> A3["Alerter 3"]
  A1 -->|filters match| E1["Discord"]
  A2 -->|filters match| E2["ntfy"]
  A3 -.->|"filtered out, or in a maintenance window"| E3["Not sent"]
```

### Configuration

| Setting               | Description                                                                                      |
| --------------------- | ------------------------------------------------------------------------------------------------ |
| `endpoint`            | Where the alerts go. See [Endpoints](#endpoints).                                                |
| `alert_types`         | Only send these [alert types](#alert-types). Empty sends every type.                             |
| `resources`           | Only send alerts about these resources. Empty sends alerts about every resource.                 |
| `except_resources`    | Never send alerts about these resources.                                                         |
| `maintenance_windows` | Windows during which the Alerter sends nothing. See [Maintenance Windows](#maintenance-windows). |
| `enabled`             | A disabled Alerter sends nothing.                                                                |

If you delete the last resource of the `resources` list, Komodo disables the Alerter. It does not start to send alerts about every resource.

#### TOML Example

```toml
[[alerter]]
name = "ops-slack"
config.endpoint.type = "Slack"
config.endpoint.params.url = "[[SLACK_WEBHOOK_URL]]"
config.alert_types = ["ServerUnreachable", "ServerDisk", "StackUnhealthy", "BuildFailed"]
config.resources = [{ type = "Server", id = "prod-1" }, { type = "Stack", id = "shop" }]
config.except_resources = [{ type = "Stack", id = "scratch" }]
```

:::info
The endpoint url is stored [encrypted](./encryption.md) on the database and never returned by the API, but `CommitSync` writes it to the sync file [in plaintext](../automate/sync-resources.md#secrets-in-sync-files). Store it as a secret [Variable](./variables.md) and interpolate it with `[[SECRET_VARIABLE]]`, as shown above, to keep it out of the file.
:::

### Endpoints

| Type       | `url`                                                                                                                                                                                                                                    |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Slack`    | The incoming webhook url of a Slack app.                                                                                                                                                                                                 |
| `Discord`  | The webhook url of a Discord channel.                                                                                                                                                                                                    |
| `Ntfy`     | The ntfy topic url. `email` additionally sends the alert by email, when the ntfy server has SMTP configured.                                                                                                                             |
| `Pushover` | The Pushover url, with the application and user tokens as parameters.                                                                                                                                                                    |
| `Custom`   | Any HTTP(S) endpoint. Komodo POSTs the [`Alert`](https://docs.rs/komodo_client/latest/komodo_client/entities/alert/struct.Alert.html) as JSON. The [community Alerters](../ecosystem/community.md#community-alerters) are built on this. |

### Delivery

A delivery answered with a rate limit (`429`) or a server error (`5xx`) is sent up to 3 times in total, with exponential backoff, or after the `Retry-After` the endpoint asks for (up to a minute). Failed sends are logged by Komodo with the url redacted.

Use the **Test Alerter** execution on the Alerter page to send a `Test` alert through the Alerter. It is sent whatever the Alerter's filters, so an Alerter can be set up and tested before it is enabled.

### Custom alerts

`SendAlert` (`km x send-alert`) opens a `Custom` alert with a level, a message and optional details. By default it is sent to every enabled Alerter which sends `Custom` alerts, but can be limited to specific alerters by adding them to the request:

```bash
curl https://komodo.example.com/execute/SendAlert \
  --header "Content-Type: application/json" \
  --header "X-API-KEY: your_api_key" \
  --header "X-API-SECRET: your_api_secret" \
  --data '{ "level": "WARNING", "message": "Backup disk nearly full", "details": "92% used on /mnt/backups", "alerters": ["ops-slack"] }'
```

## Alert types

| Alert                                                     | Resource          | Opened when                                                                                                                                                                                  |
| --------------------------------------------------------- | ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ServerUnreachable`                                       | Server            | Core can't reach the Periphery agent (`send_unreachable_alerts`).                                                                                                                            |
| `ServerDockerUnavailable`                                 | Server            | The Periphery agent answers, but Docker doesn't list the containers, at two checks in a row, and a Stack or Deployment of the Server is `Unknown` because of it (`send_unreachable_alerts`). |
| `ServerCpu`, `ServerMem`, `ServerDisk`                    | Server            | Usage is above the Server's warning or critical [threshold](#server-thresholds) (`send_cpu_alerts`, `send_mem_alerts`, `send_disk_alerts`).                                                  |
| `ServerVersionMismatch`                                   | Server            | The Periphery version differs from Core's (`send_version_mismatch_alerts`).                                                                                                                  |
| `SwarmUnhealthy`                                          | Swarm             | Nodes or tasks of the [Swarm](../swarm.md#health-monitoring) are unhealthy (`send_unhealthy_alerts`).                                                                                        |
| `ContainerStateChange`                                    | Deployment        | The container's state changed unexpectedly (`send_alerts`).                                                                                                                                  |
| `ContainerUnhealthy`                                      | Deployment        | The container has been failing its healthcheck for `unhealthy_alert_dwell` (`send_unhealthy_alerts`). See [Container Health](../deploy/containers.md#container-health).                      |
| `DeploymentImageUpdateAvailable`, `DeploymentAutoUpdated` | Deployment        | A newer image is available, or was deployed by an [automatic update](../deploy/auto-update.md).                                                                                              |
| `StackStateChange`                                        | Stack             | The Stack's state changed unexpectedly (`send_alerts`). See [Stack State](../deploy/compose.md#stack-state).                                                                                 |
| `StackUnhealthy`                                          | Stack             | A service's container has been failing its healthcheck for `unhealthy_alert_dwell` (`send_unhealthy_alerts`).                                                                                |
| `StackImageUpdateAvailable`, `StackAutoUpdated`           | Stack             | A newer image is available for a service, or was deployed by an [automatic update](../deploy/auto-update.md).                                                                                |
| `BuildFailed`                                             | Build             | A build failed.                                                                                                                                                                              |
| `RepoBuildFailed`                                         | Repo              | A Repo's build failed.                                                                                                                                                                       |
| `ProcedureFailed`, `ActionFailed`                         | Procedure, Action | A run failed (`failure_alert`).                                                                                                                                                              |
| `ScheduleRun`                                             | Procedure, Action | A [scheduled](../automate/schedules.md#alerts) run happened (`schedule_alert`).                                                                                                              |
| `ResourceSyncPendingUpdates`                              | Resource Sync     | The sync has pending changes to review.                                                                                                                                                      |
| `AwsBuilderTerminationFailed`                             | Builder           | An AWS builder instance failed to terminate, and may still be billed.                                                                                                                        |
| `Test`                                                    | Alerter           | **Test Alerter** was run.                                                                                                                                                                    |
| `Custom`                                                  |                   | `SendAlert` was called. See [Custom alerts](#custom-alerts).                                                                                                                                 |

### Server thresholds

Komodo reads each Server's stats every `monitoring_interval` (`15-sec` by default). The usage alerts open at `WARNING` above the warning threshold and can escalate to `CRITICAL` if the usage keeps rising. They resolve once usage is back under the threshold. The thresholds are given as percentages and can be modified for each Server:

| Setting                          | Default     |
| -------------------------------- | ----------- |
| `cpu_warning` / `cpu_critical`   | `90` / `99` |
| `mem_warning` / `mem_critical`   | `75` / `95` |
| `disk_warning` / `disk_critical` | `75` / `95` |

## Maintenance Windows

**Servers**, **Swarms** and **Alerters** can be given maintenance windows to suppress alerts. These can be `Daily`, `Weekly`, or `OneTime` windows. Server / Swarm maintenance windows will also suppress any alerts for attached Stacks / Deployments.

```toml
[[server]]
name = "prod-1"
[server.config]
enabled = true

## Daily maintenance window
[[server.config.maintenance_windows]]
name = "Nightly backup"
schedule_type = "Daily"
hour = 2
minute = 30
duration_minutes = 60
timezone = "Europe/Berlin" # Otherwise uses the default TZ
enabled = true

## Weekly maintenance window
[[server.config.maintenance_windows]]
name = "Weekly reboot"
schedule_type = "Weekly"
day_of_week = "Sunday"
hour = 4
duration_minutes = 30
enabled = true

## one-time maintenance window
[[server.config.maintenance_windows]]
name = "Kernel upgrade"
schedule_type = "OneTime"
date = "2026-12-06" # YYYY-MM-DD
hour = 22
duration_minutes = 120
enabled = true
```
