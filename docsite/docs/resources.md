# Resources

Komodo is extendible through the **Resource** abstraction. Entities like `Server`, `Deployment`, and `Stack` are all **Komodo Resources**.

All resources have common traits, such as a unique `name` and `id` amongst all other resources of the same resource type.
All resources can be assigned `tags`, which can be used to group related resources.

:::note
Many resources need access to git repos / docker registries. There is an in-built token management system (managed in UI or in config file) to give resources access to credentials.
All resources which depend on git repos / docker registries are able to use these credentials to access private repos.
:::

## [Server](setup/connect-servers)

- Configure the connection to periphery agents.
- Set alerting thresholds.
- Can be attached to by **Deployments**, **Stacks**, **Repos**, and **Builders**.

## [Swarm](swarm)

- Configure the manager nodes to control the Swarm through.
- Manage swarm nodes, stacks, services, tasks, configs, and secrets.
- Can be attached to by **Deployments** and **Stacks**.

## [Deployment](deploy/containers)

- Deploy a docker container on the attached Server.
- Manage services at the container level, perform orchestration using **Procedures** and **ResourceSyncs**.

## [Stack](deploy/compose)

- Deploy with docker compose.
- Provide the compose file in UI, or move the files to a git repo and use a webhook for auto redeploy on push.
- Supports composing multiple compose files using `docker compose -f ... -f ...`.
- Pass environment variables usable within the compose file. Interpolate in app-wide variables / secrets.

## Repo

- Put scripts in git repos, and run them on a Server, or using a Builder.
- Can build binaries, perform automation, really whatever you can think of.
- Can be linked by Stacks, Builds and Resource Syncs as their source. **Write on a Repo which a Resource Sync links is equivalent
  to Write on that Sync** (and so to Admin), see [Permissioning](configuration/permissioning.md).

## [Build](build)

- Build application source into docker images, and push them to the configured registry.
- The source can be any git repo containing a Dockerfile.

## [Builder](build#builders)

- Either points to a connected server, or holds configuration to launch a single-use AWS instance to build the image.
- Can be attached to **Builds** and **Repos**.

## [Procedure](automate/procedures#procedures)

- Compose many actions on other resource type, like `RunBuild` or `DeployStack`, and run it on button push (or with a webhook).
- Can run one or more actions in parallel "stages", and compose a series of parallel stages to run sequentially.

## [Action](automate/procedures#actions)

- Write scripts calling the Komodo API in Typescript
- Use a pre-initialized Komodo client within the script, no api keys necessary.
- Type aware in UI editor. Get suggestions and see in depth docs as you type.
- The Typescript client is also [published on NPM](https://www.npmjs.com/package/komodo_client).

## [Resource Sync](automate/sync-resources)

- Orchestrate all your configuration declaratively by defining it in `toml` files, which are checked into a git repo.
- Can deploy **Deployments** and **Stacks** if changes are suggested.
- Specify deploy ordering with `after` array. (like docker compose `depends_on` but can span across servers.).

## Alerter

- Route alerts to various endpoints.
- Can configure rules on each Alerter, such as resource whitelist, blacklist, or alert type filter.
- A notification which fails with a rate limit (`429`) or a server error (`5xx`) is tried up to 3 times, 2 then 4 seconds apart.

## Maintenance Windows

**Servers**, **Swarms** and **Alerters** can have maintenance windows: daily, weekly or one time windows during which alerts are held.

- A **Server** or **Swarm** in a window opens no new alerts for itself, nor for the **Deployments** and **Stacks** on it (state changes, unhealthy). A Swarm Deployment or Stack follows its Swarm's windows. Alerts still resolve during the window, and a Deployment or Stack still unhealthy after the window then alerts.
- An **Alerter** in a window sends nothing.
- Windows follow the wall clock of their `timezone` (else Core's `timezone`, else the host's). A window which spans a daylight saving change runs an hour longer or shorter that day, and one starting in a skipped hour starts at the end of the skipped hour.
- An `hour` outside 0 - 23, a `minute` outside 0 - 59, an unknown weekly `day_of_week`, a one time `date` not in `YYYY-MM-DD`, or an unknown `timezone` is refused when saving.
