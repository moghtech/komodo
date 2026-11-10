# Swarm

Komodo can manage Docker Swarm clusters through the `Swarm` resource. Connect your swarm manager nodes and manage nodes, services, stacks, configs, and secrets from a single interface.

## Configuration

A Swarm resource points to one or more **manager nodes**: Servers that already have Periphery installed and are part of a Docker Swarm as managers. Komodo sends every Swarm command to the first reachable Server in the list, and tries the next one if it fails. Only list managers: a worker node can't run Swarm commands, so it only adds a failed attempt. When every Server fails, the error names what went wrong with each.

- **Reads and status polls** go on to the next manager after any error.
- **Changes** (deploys, creating, removing or rotating configs and secrets, node updates) only go on to the next manager when they never reached the previous one: its Server is unreachable, disabled or not connected. A change which reached a manager and failed there may have run anyway, so Komodo stops with `Not sent to any other manager, as it may have run on this one`.

```toml
[[swarm]]
name = "production-swarm"
[swarm.config]
server_ids = ["manager-01", "manager-02", "manager-03"]
send_unhealthy_alerts = true
```

### Config fields

| Field | Description | Default |
|---|---|---|
| `servers` | List of Swarm manager Server names/IDs. Tried in order until one succeeds. | `[]` |
| `send_unhealthy_alerts` | Send alerts when nodes or tasks are unhealthy. | `true` |
| `maintenance_windows` | Scheduled windows during which alerts are suppressed. See [Maintenance Windows](configuration/alerting#maintenance-windows). | `[]` |
| `links` | Quick links displayed in the resource header. | `[]` |

## Getting Started

To use Docker Swarm with Komodo, you first need to initialize a swarm on one of your connected servers.

### 1. Initialize the Swarm

SSH into your server (or use a Komodo terminal) and run [`docker swarm init`](https://docs.docker.com/reference/cli/docker/swarm/init/):

```bash
docker swarm init --advertise-addr <SERVER_IP>
```

### 2. Create the Swarm resource in Komodo

Create a new Swarm resource and add the server as a manager node. Once created, Komodo will detect the swarm and display its nodes.

### 3. Join additional nodes

To add more servers to the swarm, navigate to the Swarm's node list in the UI and click the **Join** button. This will display the [`docker swarm join`](https://docs.docker.com/reference/cli/docker/swarm/join/) command with the correct token and address — copy it and run it on the server you want to add.

There are separate join commands for **worker** and **manager** nodes.
They hold the swarm's join tokens, so only admins and users with **Write** on the Swarm see them: any machine which can reach a manager can join with a token, and the manager token gives full control of the swarm (every node, service and secret).

:::tip
After a node joins, add it as a Server in Komodo and (for managers) include it in the Swarm resource's `servers` list for redundancy.
:::

## Nodes

View all nodes in the swarm with their role, availability, status, and other information.

## Services

Swarm services can be managed directly, or created from 
**Deployment** resources by configuring `swarm` instead of `server` in the Deployment config.

- View running, desired, and completed task counts.
- Inspect service configuration and attached configs/secrets.
- View and search service logs with grep support.

## Stacks

Deploy compose-based stacks to the swarm using `docker stack deploy`.
**Stack** resources can target a Swarm by configuring `swarm` instead of `server` in the Stack config.
Swarm Stacks need Docker 26.0 or newer on the manager Servers, since Komodo passes `--detach` to `docker stack deploy` and `docker stack rm`.

- Define compose files in the UI, on the host, or in a git repo (same as regular Stacks). The files are written or cloned on the manager node which runs the deploy.
- View the services and tasks that make up a stack. Swarm names each service `{stack}_{service}`.
- The `environment` and the `additional_env_files` interpolate the compose files like they do for a Compose Stack, but `docker stack deploy` has no `--env-file`:
  - Komodo reads the env file written from the `environment` and the **tracked** `additional_env_files` with the same rules as `docker compose --env-file` (after the `pre_deploy` command), and passes the variables as the environment of the `docker stack` commands. As with Compose, a variable already set in Periphery's own environment wins. The files may start with a UTF-8 byte order mark.
  - **Untracked** `additional_env_files` (`track = false`) are sourced by the shell running the `docker stack` command (`set -a && . <file>`), inside the `compose_cmd_wrapper` when one is set. So they can be files which only exist while the wrapper runs, like the one `sops exec-file` decrypts to (`{}`). They use shell syntax, and their variables win over the other env files and Periphery's own environment.
  - The variables the docker CLI takes its own connection and credentials from are left out of the env files, and Periphery's own values are used: `DOCKER_HOST`, `DOCKER_CONFIG`, `DOCKER_CONTEXT`, `DOCKER_API_VERSION`, `DOCKER_CERT_PATH`, `DOCKER_CONTENT_TRUST`, `DOCKER_TLS`, `DOCKER_TLS_VERIFY` and `HOME`. Tracked files have them dropped, with an `Env Files` log line naming them. For sourced files, Periphery's values are put back after sourcing.
- `docker stack deploy` always deploys the whole Stack, so deploying, or destroying, specific services is not available in Swarm mode.
- `docker stack deploy` only updates the services whose spec changed. Set `force_recreate` to also restart every service after the deploy (`docker service update --force`, rolling per each service's update config), eg. to pick up a changed bind mounted file. **Deploy If Changed** does this for changed files which require a restart or a recreate, and otherwise deploys the whole Stack.
- Services removed from the compose file stay in the Swarm unless `--prune` is added to the Stack's `extra_args`.
- Container terminals are not available for Stacks in Swarm mode: the containers are Swarm tasks, on any node. Use a Server terminal on the node running the task.

## Configs and Secrets

Manage Docker Swarm configs and secrets directly from Komodo.

- **Create** configs and secrets with labels and an optional template driver.
- The content is stored **exactly as entered**: Komodo trims nothing and adds no trailing newline, so a program reading a secret gets exactly the characters you entered. Add the trailing newline yourself when a config file needs one. Docker refuses empty content, except for a secret with a `driver`, which gets its value from the driver and must be left empty.
- **Rotate** configs and secrets — since they are immutable in Docker, Komodo handles the rotation pattern automatically:
  1. Creates a temporary replacement.
  2. Updates all referencing services to use the temporary version.
  3. Removes and recreates the original with the new data.
  4. Updates services back to the original name.

  When no service uses it, Komodo removes and recreates it directly. Content Docker would refuse, like empty content, is rejected before anything is removed, so the original stays in place.
  A rotation keeps every reference a service has to the config or secret, with its target, uid, gid and mode.
  The service updates use `--detach`: they return once Docker accepts them, without waiting for the tasks to restart.
- **Remove** configs and secrets.
- A [Procedure](automate/procedures.md#refused-stages) can't create or rotate secrets, as it would store the secret data.

:::note
Configs and secrets have a maximum size of 500KB.
:::

## Health Monitoring

Komodo tracks the overall health of each Swarm from the status of its nodes:

| State | Meaning |
|---|---|
| **Healthy** | Every node is `ready`. |
| **Unhealthy** | At least one node is not `ready` (eg. `down` or `disconnected`). |
| **Unknown** | No manager Server could answer, or none is configured. The Swarm shows the error. |

A manager which can't report on the swarm (a worker, a demoted manager, or a manager which lost quorum) counts as failing,
so the Swarm shows **Unknown** with its error rather than **Healthy** with empty lists.

The health of the services running on the Swarm is tracked by their Stacks and Deployments, see below.

When `send_unhealthy_alerts` is enabled, Komodo will route alerts through your configured [Alerters](configuration/alerting#alerters).

Deployments and Stacks deployed to a Swarm also get the `ContainerUnhealthy` / `StackUnhealthy` alerts described in [Containers](deploy/containers.md#container-health) and [Compose](deploy/compose.md#stack-state) while their service tasks don't match the desired state, after the core `unhealthy_alert_dwell`. Disable them per resource with `send_unhealthy_alerts = false`.

## Deploying to a Swarm

Both **Deployments** and **Stacks** can target a Swarm instead of a single Server:

- On a **Deployment**, set `swarm` to deploy the container as a Swarm service. You can attach swarm configs and secrets to the service. `replicas` sets the number of tasks, unless the `extra_args` set `--replicas` themselves or a global `--mode`. Deploying removes the existing service and creates it again (`docker service rm`, then `docker service create`), so the service is briefly down, like a container Deployment is recreated on its Server. Swarm's rolling update and `docker service rollback` don't apply: the new service has no previous spec to roll back to. Use a Stack for services which need rolling updates.
- On a **Stack**, set `swarm` to deploy via `docker stack deploy` instead of `docker compose up`.

Deploys use `--detach` (`docker service create --detach`, `docker stack deploy --detach=true`): they return once Docker accepts the change,
not once the tasks run. Tasks which can't start (eg. the image can't be pulled, or no node matches a constraint) show as **Unhealthy**, and get the unhealthy alerts described above.

A service which exists but runs no tasks (scaled to 0, or a finished job) shows as **Exited** on a Deployment and **Stopped** on a Stack.
It is still deployed: Destroy (or deleting the resource) removes it.
