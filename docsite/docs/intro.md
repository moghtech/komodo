---
slug: /intro
---

# What is Komodo?

Komodo is a web application for managing servers, builds, deployments, and automated procedures.

- [**Connect servers**](./setup/connect-servers.mdx). Monitor CPU, memory, and disk usage with alerts. Connect to shell sessions.
- [**Deploy compose stacks**](./deploy/compose.md). Define compose files in the UI, on the host, or in a git repo with auto-deploy on push.
- [**Deploy containers**](./deploy/containers.md). Create, start, stop, and redeploy Docker containers. View status, logs, and exec into shells.
- [**Manage Docker Swarms**](./swarm.md). Connect swarm managers and deploy services and stacks across your cluster.
- [**Build images**](./build.md). Define the dockerfile in UI or clone a git repo. Deploy [single-use AWS EC2 instances](./build.md#aws-ec2-builder) on demand.
- [**Run automation**](./automate/procedures.md). Multi-step workflows with Procedures and Actions. [Schedule automations](./automate/schedules.md) to run regularly.
- [**Manage configuration**](./configuration/variables.md). Shared secrets with interpolation across all resources. Secrets are [encrypted at rest](./configuration/encryption.md).
- [**Multi-user permissioning**](./configuration/permissioning.md). Give users access only to intended Resources. Supports [OIDC group mapping](./setup/authentication.mdx#oidc-group-mapping).

It works well alongside [Cicada](https://docs.mogh.tech/cicada/docs/intro) for delivering secrets and configuration files securely. Komodo can also [load its own configuration](./setup/advanced.mdx#config-files) directly from Cicada.

There is no limit to the number of servers you can connect, and there never will be.

## Architecture

Komodo is composed of two components: **Core** and **Periphery**.

| Component     | Role                                                                                                                                          |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| **Core**      | Web server hosting the API and browser UI. All user interaction flows through Core.                                                           |
| **Periphery** | Small, stateless agent running on each connected server. Called by Core to perform actions, report system usage, and retrieve container logs. |

```mermaid
flowchart LR
  Core["Komodo Core"] <-->|HTTPS| Clients["Browser / CLI / API clients"]
  Core <-->|Websocket| P1["Periphery (Server 1)"]
  P1 -->|manages| A1["Containers, compose stacks"]
  Core <-->|Websocket| P2["Periphery (Server 2)"]
  P2 -->|manages| A2["Image builds, swarm services"]
```

## API

Core exposes a REST and WebSocket API for programmatic access. Client libraries are available:

- [**Komodo CLI**](./ecosystem/cli.mdx)
- [**Rust crate**](https://crates.io/crates/komodo_client)
- [**NPM package**](https://www.npmjs.com/package/komodo_client)
- [**curl examples**](https://docs.rs/komodo_client/latest/komodo_client/api/index.html#curl-example)

## Permissioning

Komodo has a granular, role-based permissioning system so teams of developers, operators, and administrators can collaborate safely. See [Permissioning](/docs/configuration/permissioning) for details.

User sign-on supports **username/password**, **OAuth (GitHub, Google, and generic OIDC)**, and **2FA (Passkey and TOTP)**. See [Authentication](./setup/authentication.mdx).

## Container engine

Komodo targets [Docker](https://docs.docker.com/) as the container engine. [Podman](https://podman.io/) is only supported through the `podman` → `docker` alias.
