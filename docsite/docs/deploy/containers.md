# Containers

Komodo can deploy Docker containers through the `Deployment` resource. It translates your configuration into a `docker run` or `docker service create` command and executes it on the target Server or Swarm via the Periphery agent.

```mermaid
flowchart LR
  Build["Komodo Build"] --> Dep["Deployment"]
  Custom["Custom image"] --> Dep
  Dep -->|docker run| C["Container on a Server"]
  Dep -->|docker service create| S["Service on a Swarm"]
```

## Configuration

```toml
[[deployment]]
name = "my-app"
[deployment.config]
server = "server-prod"
image.type = "Image"
image.params.image = "ghcr.io/myorg/my-app:latest"
network = "host"
restart = "on-failure"
environment = """
DB_HOST = db.example.com
LOG_LEVEL = info
"""
volumes = """
/data/my-app/data:/app/data
/data/my-app/config:/app/config
"""
```

### Config fields

| Field                   | Description                                                                                                    | Default          |
| ----------------------- | -------------------------------------------------------------------------------------------------------------- | ---------------- |
| `server`                | The Server to deploy on.                                                                                       | —                |
| `image`                 | Docker image — either a custom image string or an attached Komodo Build.                                       | —                |
| `network`               | Docker network to connect to. `host` bypasses the virtual network layer.                                       | `host`           |
| `restart`               | Restart policy (`no`, `on-failure`, `always`, `unless-stopped`).                                               | `no`             |
| `ports`                 | Port mappings when not using `host` network (e.g. `27018:27017`).                                              | `[]`             |
| `volumes`               | Bind mounts in `host_path:container_path` format.                                                              | `""`             |
| `environment`           | Environment variables in `KEY=value` format. Supports [variable interpolation](../configuration/variables.md). | `""`             |
| `labels`                | Docker labels in `key=value` format.                                                                           | `""`             |
| `command`               | Override the default image command. Appended after the image in `docker run`.                                  | `""`             |
| `extra_args`            | Additional flags passed directly to `docker run`.                                                              | `""`             |
| `send_alerts`           | Send alerts on container state changes.                                                                        | `true`           |
| `send_unhealthy_alerts` | Send alerts when the container is running but failing its healthcheck.                                         | `true`           |
| `auto_update`           | Automatically redeploy when a newer image digest is available (same tag).                                      | `false`          |
| `poll_for_updates`      | Check for newer images and show an update indicator (without auto-deploying).                                  | `false`          |
| `links`                 | Quick links displayed in the resource header.                                                                  | `[]`             |

### Image source

There are two ways to specify the image:

- **Komodo Build** — attach a Build resource and Komodo deploys the latest (or a pinned) version. The registry credentials are inherited from the Build by default.
  Which of the Build's tags is deployed (and pulled) is described in [Deployment image tag](../build.md#deployment-image-tag).
  Deploying a Build image which isn't a valid image reference (eg. a Build saved before v2.4) fails, see [Validation](../build.md#validation).
- **Custom image** — specify an image string directly, e.g. `mongo` or `ghcr.io/myorg/my-app:1.0.0`. Select a Docker registry account if the image is private.

## Container Lifecycle

Komodo tracks container state and provides actions to manage the lifecycle:

| Action                | Description                                                                                                                               |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| **Deploy / Redeploy** | Destroys the existing container (if any) and creates a new one with the current config. Config changes only take effect after a redeploy. |
| **Cancel Deploy**     | Stops a deploy in progress at the step it is on. Shown in place of **Deploy** while the Deployment is deploying.                          |
| **Start**             | Starts a stopped container with its existing config.                                                                                      |
| **Stop**              | Stops the container but preserves its logs and state.                                                                                     |
| **Remove**            | Destroys the container entirely.                                                                                                          |

:::note
Stopping and starting a container does **not** apply config changes — you must redeploy for that.
:::

### Cancel a Deploy

**Cancel Deploy** (`CancelDeploy` in the API, `km x cancel-deploy <deployment>`) stops the step the deploy is on (Komodo sends `SIGTERM`, and `SIGKILL` after 10 seconds if the step continues), and the steps after it don't run. Nothing is rolled back:

- Cancelled during the image pull, the running container is left as it is.
- Cancelled while the existing container is stopped and removed, that container is left stopped (**Start** brings it back) or removed, and the new one isn't created.
- In Swarm mode, Komodo removes the previous service before it makes the new service. After a cancel between these two steps, the Deployment has no service until you deploy it again. **Start** is not available in Swarm mode.

The deploy's Update shows the steps which ran and ends with **Deploy Cancelled**. The cancel's own Update completes once the deploy is over.
Cancelling needs Periphery v2.4 or newer on the Server. With an older Periphery the cancel fails, and the deploy goes on.

## Container Health

If the image or the Deployment config defines a Docker `HEALTHCHECK`, Komodo uses the result when computing the Deployment state. A running container whose healthcheck reports `unhealthy` puts the Deployment in the **Unhealthy** state. A healthcheck that is still `starting` counts as running.

When `send_unhealthy_alerts` is enabled, a `ContainerUnhealthy` alert is opened once the container has been unhealthy for the core `unhealthy_alert_dwell` (default `1-min`), and resolved once the healthcheck passes again. Changes to the container lifecycle state (starting, stopping, crashing) still trigger `ContainerStateChange` alerts, controlled separately by `send_alerts`. In Swarm mode, the Deployment counts as unhealthy while its service tasks don't match their desired state, and gets the same alert.

Resource Syncs, update checks and auto update look at the lifecycle state only, so an unhealthy container is redeployed by a Sync only when its config changed, and still receives image updates.

## Deploying to a Swarm

Instead of targeting a single Server, a Deployment can target a **Swarm** to deploy the container as a Swarm service. You can attach Swarm configs and secrets to the service. See [Swarm](../swarm.md) for details.
