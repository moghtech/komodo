# Docker Compose

Komodo can deploy Docker Compose projects through the `Stack` resource.

## Configuration

```toml
[[stack]]
name = "my-stack"
[stack.config]
server = "server-prod"
run_directory = "my-stack" # Relative to the repo root
file_paths = ["compose.yaml"]
git_account = "my-user"
repo = "myorg/stacks"
environment = """
DB_HOST = db.example.com
LOG_LEVEL = info
"""
```

### Config fields

| Field | Description | Default |
|---|---|---|
| `server` | The Server to deploy on. | — |
| `file_paths` | List of compose files. Supports composing multiple files via `docker compose -f ... -f ...`. | `[]` |
| `run_directory` | Working directory for compose commands. | — |
| `project_name` | Override the compose project name. Defaults to the Stack name. | Stack name |
| `environment` | Environment variables written to a `.env` file and passed via `--env-file`. Supports [variable interpolation](../configuration/variables.md). | `""` |
| `extra_args` | Additional flags passed to `docker compose up`. | `""` |
| `auto_pull` | Run `docker compose pull --ignore-buildable` before deploying. Services with a `build` section are skipped. | `true` |
| `force_recreate` | Pass `--force-recreate` to `docker compose up`, recreating containers even when the compose config and images are unchanged. Keeps the project network and anonymous volumes. | `false` |
| `destroy_before_deploy` | Run `docker compose down` before `docker compose up`. Tears down the whole project, including its network and anonymous volumes. On a partial (per service) deploy, just the given services are removed (`compose rm -sf`), keeping the project network and any services which `depends_on` them running. | `false` |
| `ignore_services` | Services to exclude when computing the Stack state (container state and healthcheck results), e.g. init containers that exit after startup. | `[]` |
| `git_provider` | Git provider domain. | `github.com` |
| `git_account` | Git provider account for private repos. | — |
| `repo` | Repository in `owner/repo` format. | — |
| `branch` | Branch to clone. | `main` |
| `auto_update` | Automatically redeploy when newer image digests are available. | `false` |
| `poll_for_updates` | Check for newer images and show an update indicator. | `false` |
| `send_alerts` | Send alerts on stack state changes. | `true` |
| `send_unhealthy_alerts` | Send alerts when a service's container is running but failing its healthcheck. | `true` |
| `links` | Quick links displayed in the resource header. | `[]` |

## Defining Compose Files

Stacks support three ways to provide compose files:

1. **Write in the UI** — Komodo writes the files to the host at deploy time.
2. **Files on the host** — Point to existing files on the server.
3. **Git repo** — Komodo clones the repo onto the host to deploy. Changes are tracked in git and you can use [webhooks](../automate/webhooks.md) to auto-redeploy on push.
   The `run_directory` is relative to the repo root, and the `file_paths` to the `run_directory`. When Core reads the files itself, to show them and to detect changes,
   it rejects paths which lead out of the repo (absolute paths, `..`, symlinks pointing outside) or into `.git`.
   Periphery, which deploys the Stack, doesn't restrict the paths, see [Limitations](../setup/encryption.md#limitations).

## Importing Existing Projects

To import a running compose project, create a Stack in Komodo with access to the same compose files and attach the correct Server. Komodo matches projects by compose project name — if the running project name differs from the Stack name, set a custom `project_name` in the config. Run `docker compose ls` on the host to find existing project names.

## Stack State

The Stack state is derived from the containers of each service, excluding any listed in `ignore_services`:

- **Running**: all containers are running, and none has a failing healthcheck.
- **Unhealthy**: the containers are in a mix of states, a service is missing its container, or a running container's Docker `healthcheck` reports `unhealthy`. A healthcheck that is still `starting` counts as running.
- **Stopped**, **Paused**, etc.: all containers share that state.
- **Down**: no containers exist for the project.

Changes to the lifecycle state (containers starting, stopping, crashing) trigger a `StackStateChange` alert when `send_alerts` is enabled. When `send_unhealthy_alerts` is enabled, failing healthchecks instead open a `StackUnhealthy` alert once a service has been unhealthy for the core `unhealthy_alert_dwell` (default `1-min`), listing the unhealthy services, and resolve it once all healthchecks pass again. Services in `ignore_services` are excluded. In Swarm mode, a service counts as unhealthy while its tasks don't match their desired state.

Resource Syncs, update checks and auto update use the lifecycle state, so a Stack with a failing healthcheck is redeployed by a Sync only when its config or files changed, and still receives image updates.

## Deploying to a Swarm

A Stack can target a **Swarm** instead of a single Server to deploy via `docker stack deploy`. See [Swarm](../swarm.md) for details.
