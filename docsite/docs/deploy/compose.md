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

| Field                   | Description                                                                                                                                                                                                                                                                                               | Default      |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------ |
| `server`                | The Server to deploy on.                                                                                                                                                                                                                                                                                  | —            |
| `file_paths`            | List of compose files. Supports composing multiple files via `docker compose -f ... -f ...`.                                                                                                                                                                                                              | `[]`         |
| `inline_files`          | UI companion sources as `{ path, contents }` entries; these do not add Compose roots.                                                                                                                                                                                                                     | `[]`         |
| `run_directory`         | Working directory for compose commands.                                                                                                                                                                                                                                                                   | —            |
| `project_name`          | Override the compose project name. Defaults to the Stack name.                                                                                                                                                                                                                                            | Stack name   |
| `environment`           | Environment variables written to a `.env` file and passed via `--env-file`. Supports [variable interpolation](../configuration/variables.md).                                                                                                                                                             | `""`         |
| `extra_args`            | Additional flags passed to `docker compose up`.                                                                                                                                                                                                                                                           | `""`         |
| `auto_pull`             | Run `docker compose pull --ignore-buildable` before deploying. Services with a `build` section are skipped.                                                                                                                                                                                               | `true`       |
| `force_recreate`        | Pass `--force-recreate` to `docker compose up`, recreating containers even when the compose config and images are unchanged. Keeps the project network and anonymous volumes.                                                                                                                             | `false`      |
| `destroy_before_deploy` | Run `docker compose down` before `docker compose up`. Tears down the whole project, including its network and anonymous volumes. On a partial (per service) deploy, just the given services are removed (`compose rm -sf`), keeping the project network and any services which `depends_on` them running. | `false`      |
| `ignore_services`       | Services to exclude when computing the Stack state (container state and healthcheck results), e.g. init containers that exit after startup.                                                                                                                                                               | `[]`         |
| `git_provider`          | Git provider domain.                                                                                                                                                                                                                                                                                      | `github.com` |
| `git_account`           | Git provider account for private repos.                                                                                                                                                                                                                                                                   | —            |
| `repo`                  | Repository in `owner/repo` format.                                                                                                                                                                                                                                                                        | —            |
| `branch`                | Branch to clone.                                                                                                                                                                                                                                                                                          | `main`       |
| `auto_update`           | Automatically redeploy when newer image digests are available.                                                                                                                                                                                                                                            | `false`      |
| `poll_for_updates`      | Check for newer images and show an update indicator.                                                                                                                                                                                                                                                      | `false`      |
| `send_alerts`           | Send alerts on stack state changes.                                                                                                                                                                                                                                                                       | `true`       |
| `send_unhealthy_alerts` | Send alerts when a service's container is running but failing its healthcheck.                                                                                                                                                                                                                            | `true`       |
| `links`                 | Quick links displayed in the resource header.                                                                                                                                                                                                                                                             | `[]`         |

## Defining Compose Files

Stacks support three ways to provide compose files:

1. **Write in the UI** — Komodo writes the files to the host at deploy time.
2. **Files on the host** — Point to existing files on the server.
3. **Git repo** — Komodo clones the repo onto the host to deploy. Changes are tracked in git and you can use [webhooks](../automate/webhooks.md) to auto-redeploy on push.
   The `run_directory` is relative to the repo root, and the `file_paths` to the `run_directory`. When Core reads the files itself, to show them and to detect changes,
   it rejects paths which lead out of the repo (absolute paths, `..`, symlinks pointing outside) or into `.git`.
   Periphery, which deploys the Stack, doesn't restrict the paths.

## Environment

Komodo writes the Stack's `environment` to an env file in the run directory (`env_file_path`, default `.env`),
and passes it to compose with `--env-file`. The file starts with the line
`# Written by Komodo from the configured environment. Changes made here are overwritten.`

When the `environment` is empty, Komodo does not write an env file. If a file is at that path, Komodo gives it to compose. Komodo deletes the file only if it starts with the identifier line above. Files that Komodo wrote before v2.4 do not have the line, so such files must be deleted to stop their use, since compose still loads an `.env` file in the project directory automatically.

`additional_env_files` are passed to compose with `--env-file` as well, before the Stack's own env file, which overrides them. Tracked files (the default) are shown by Komodo and compared for `DeployStackIfChanged`. Untracked files (`track = false`) are only passed to compose, eg. a file which a `compose_cmd_wrapper` like `sops exec-file` provides, or a [`.env` file mounted by Cicada](https://docs.mogh.tech/cicada/docs/delivery/mounts#environment-file-mounts).

:::info
In Swarm mode, `docker stack deploy` passes the env files a bit differently, see [Swarm Stacks](../swarm.md#stacks).
:::

### Run Stack Service

`RunStackService` runs a one off command in a new container of a service (`docker compose run`), which needs Execute and `Terminal` on the Stack.
Its extra `env` is passed in a temporary file only Periphery's user can read, with `docker compose run --env-from-file`,
which needs Docker Compose v2.34.0 or newer on the host (only when an `env` is given).

- The values are set exactly as written, without interpolation.
- The names can use letters, digits and `_ . - [ ]`.
- The `env` only sets the container's environment. It isn't interpolated into the compose files.

## Cancel a Deploy

While a Stack is deploying, **Cancel Deploy** takes the place of the **Deploy** button (`CancelStackDeploy` in the API, `km x cancel-stack-deploy <stack>`).
Komodo sends `SIGTERM` to the step that the deploy is on. If the step continues after 10 seconds, Komodo sends `SIGKILL`. The subsequent steps do not start. Nothing is rolled back, what the deploy did until then stays as it is:

- Cancelled during the pre deploy command, `docker compose build` or `docker compose pull`: the running services are untouched.
- Cancelled during `docker compose up`: Services can be down after the cancel. Compose replaces the changed services one at a time. It stops and removes the previous container of a service before it starts the new container. A service that compose made or replaced, but did not start, has a new container that did not start. The service that compose replaced at the time of the cancel has a stopped previous container, and a new container with a temporary name (`<id>_<container name>`). The deploy removes that new container, and the next deploy then starts the service with its correct name. A service that compose did not start to replace keeps its previous container. With `destroy_before_deploy`, the services are down before `docker compose up` starts.
- Cancelled during the post deploy command: The services use the new version, and Komodo records them as deployed. The Update of the deploy ends with **Deploy Cancelled**.
- In Swarm mode, cancelled while Komodo removes the previous stack (`destroy_before_deploy`, or a changed project name): The stack stays removed.

The step can start a container, for example with `docker run` or `docker compose run` in the pre deploy command. The container gets the signal only if the command sends it to the container. `docker run` and `docker compose run` do this. The container stops only if its main process stops on `SIGTERM`. A main process without a handler for `SIGTERM` ignores the signal, and the container continues to operate after the cancel.

The deploy's Update shows the steps which ran and ends with **Deploy Cancelled**. Deploy again to bring the Stack to the state of its files.
The cancel's own Update completes once the deploy is over, so the Stack can be deployed again right after it.

Writing the Stack's files to the host (the clone / pull of a repo) isn't interrupted: a cancel sent during it stops the deploy once they are written.
Cancelling needs Periphery v2.4 or newer on the Server. With an older Periphery the cancel fails, and the deploy goes on.

### Compose service discovery

For non-Swarm Host, Git, and UI stacks, service refresh follows local Compose `include`
dependencies. Keep `file_paths` as the ordered explicit roots; do not add included
files as extra roots. Git discovery uses a separate temporary checkout pinned to
the full revision selected by Core, without running repository or deployment hooks.
Host discovery reads the current on-disk environment and does not apply undeployed
changes to the Stack's `environment`.

If `compose_cmd_wrapper_include` contains `config`, the trusted
`compose_cmd_wrapper` also runs during background refresh. The default selection
is `up`, so it does not enable refresh wrapping. Wrapper filesystem/network side
effects remain the operator's responsibility.

Simple UI-defined files without includes retain legacy source-only parsing when no
wrapper is selected for `config`. Host and Git stacks with self-contained roots,
distinct service names across roots, and no wrapper selected for `config` also
retain that path when all tracked files can be read.
Sources containing includes, extensions, overlapping services, or other uncertain
forms use discovery. Include resolution requires compatible Core/Periphery versions
and a Compose command that supports the configured includes;
it does not require user or network namespace creation. Git checkout inputs must remain
inside the discovery checkout; existing external Host paths remain allowed.

UI stacks retain `file_contents` as their primary root. Supply included files in
`inline_files` using unique normalized relative paths. Every explicit `file_paths`
root must have supplied contents. Absolute paths, traversal, symlinks, file/directory
collisions, `.git`, and collisions with the generated environment or ownership manifest
are rejected. The complete supplied tree is limited to 512 files and 32 MiB of text.
Primary and companion contents share variable/secret interpolation and its opt-out.
When a companion is also configured as an additional config file, its configured
restart or redeploy policy applies to changes.
In UI Defined mode, use **Add Companion File** to add source contents and rename
their relative paths. Update the corresponding `include` references when renaming
or removing files. **Explicit Compose Roots** remains a separate ordered list.
Companion edits use the same save/unsaved-change workflow and write permissions
as the primary editor.

UI refresh uses a separate private temporary tree and never changes deployed input files.
Deployment writes files with restricted permissions and records only owned companion
paths in a private manifest. Removing a companion deletes only its previously owned file;
unrelated files are retained, and existing unowned companions are never overwritten.
Before deploy, pull, or run with companions, Core rechecks the additive discovery operation
so an older Periphery cannot silently ignore them. UI companions currently require a
Compose server target, not Swarm.

Compose may access remote includes during background refresh, as it can during deployment.
Remote include contents are not tracked as local dependencies; change decisions do not
detect changes confined to those remote inputs. Deploy manually to apply remote-only
changes. Unsupported syntax and resource limits fail explicitly. No source fallback
substitutes only explicit roots.

An older Periphery can continue to serve simple UI-defined and Host or Git files
without includes when they meet the conditions above.
Discovery requires a compatible Periphery; companions are rejected before deploy, pull,
or run instead of silently deploying only the primary root. Swarm stacks remain on the
existing deployment path.

Do not operate stacks with UI companion files after downgrading Core to v2.4.0:
the older Core does not read or send those files to Periphery.

The trusted `compose_cmd_wrapper` runs for wrappers selected by
`compose_cmd_wrapper_include`; background discovery may therefore inherit wrapper
filesystem/network effects. The wrapper must contain `[[COMPOSE_COMMAND]]` exactly once
when selected. Discovery never runs deploy hooks or repository hooks and never uses an
active Git checkout.

A failed refresh clears latest service discovery, reports a safe error, and blocks
change-driven deployment and automatic update decisions without changing deployed state.
`DeployStackIfChanged` uses the v2.4.0 comparison behavior and the observable source
dependencies recorded by refresh. It does not prove which immutable bytes a deployment
consumed; that guarantee is excluded from this feature and belongs in a future dedicated
feature branch and PR. When prior comparison data cannot account for every tracked input,
or when interpolation or wrappers make that comparison uncertain, it deploys rather than
treating the Stack as unchanged.

## Importing Existing Projects

To import a running compose project, create a Stack in Komodo with access to the same compose files and attach the correct Server. Komodo matches projects by compose project name — if the running project name differs from the Stack name, set a custom `project_name` in the config. Run `docker compose ls` on the host to find existing project names.

Komodo finds the containers of a Stack only in its compose project (Periphery v2.4 or a subsequent version). Komodo also does this after it deployed the Stack. Before Komodo deploys the Stack, it finds the containers by the service names in the compose files. Komodo does not show a container of a different project for the Stack, also when a service of the Stack has the same name (`container_name`). Komodo gives a service with a `container_name` only the container that has that name.

A second Stack cannot import, deploy, or use a project that Komodo deployed a different Stack to. Komodo rejects the container actions (Start, Stop, Destroy, ...), the log, Deploy, and Run Service of the second Stack. This continues until you change its `project_name` or delete the other Stack. A `project_name` can change to the project of a different Stack after the last deploy of its Stack. Komodo then also rejects a deploy or Run Service for that Stack.

## Stack State

The Stack state is derived from the containers of each service, excluding any listed in `ignore_services`:

- **Running**: all containers are running, and none has a failing healthcheck.
- **Unhealthy**: the containers are in a mix of states, a service is missing its container, or a running container's Docker `healthcheck` reports `unhealthy`. A healthcheck that is still `starting` counts as running.
- **Stopped**, **Paused**, etc.: all containers share that state.
- **Down**: no containers exist for the project.

A service which was added to the compose files since the last deploy, and isn't deployed yet, is listed as `Down` without making the Stack `Unhealthy`. So is a service behind an inactive profile. Such a service shows no image update. As a result, auto update does not redeploy the Stack for it.

Changes to the lifecycle state (containers starting, stopping, crashing) trigger a `StackStateChange` alert when `send_alerts` is enabled. When `send_unhealthy_alerts` is enabled, failing healthchecks instead open a `StackUnhealthy` alert once a service has been unhealthy for the core `unhealthy_alert_dwell` (default `1-min`), listing the unhealthy services, and resolve it once all healthchecks pass again. Services in `ignore_services` are excluded. In Swarm mode, a service counts as unhealthy while its tasks don't match their desired state.

Resource Syncs, update checks and auto update use the lifecycle state, so a Stack with a failing healthcheck is redeployed by a Sync only when its config or files changed, and still receives image updates.

## Deploying to a Swarm

A Stack can target a **Swarm** instead of a single Server to deploy via `docker stack deploy`. See [Swarm](../swarm.md) for details.
