# Procedures and Actions

Komodo offers `Procedure` and `Action` resources for orchestrating multi-resource workflows. Both can be run on a **[schedule](schedules)**

## Procedures

A Procedure composes multiple executions (like `RunBuild`, `DeployStack`, `Deploy`) into a series of **Stages**. Executions within a stage run **in parallel**; stages run **sequentially**. The Procedure waits for all executions in a stage to complete before moving to the next.

```toml
[[procedure]]
name = "build-and-deploy"
description = "Builds the app, then deploys both instances"

[[procedure.config.stage]]
name = "Build"
executions = [
  { execution.type = "RunBuild", execution.params.build = "my-app" },
]

[[procedure.config.stage]]
name = "Deploy"
executions = [
  { execution.type = "Deploy", execution.params.deployment = "my-app-01" },
  { execution.type = "Deploy", execution.params.deployment = "my-app-02" },
]
```

### Config fields

| Field | Description | Default |
|---|---|---|
| `config.stage[].name` | Display name for the stage. | — |
| `config.stage[].enabled` | Whether the stage is active. | `true` |
| `config.stage[].executions` | List of executions to run in parallel within the stage. | `[]` |
| `schedule` | Schedule expression. See [Schedules](schedules). | `""` |
| `schedule_format` | `English` or `Cron`. | `English` |
| `schedule_enabled` | Whether the schedule is active. | `true` |

### Refused stages

A Procedure can't have `CreateSwarmSecret` or `RotateSwarmSecret` stages: the secret data would be stored in plain text
in the Procedure config, visible to every user with Read on it, and written to the logs of each run.
Saving a Procedure with one is refused, for every user and for Resource Syncs. Create and rotate Swarm secrets directly instead.

A Procedure saved before v2.4 which still has such a stage enabled refuses to run: nothing runs, and the run fails with that message.
Remove or disable the stage.

Each stage runs as the built in Procedure user, an admin, so the permissions are checked when the Procedure is saved:
the user saving it needs what running each execution directly needs, eg. Execute and `Terminal` on the Stack for `RunStackService`.

### Batch Executions

Many executions have a `Batch` variant (e.g. [**BatchDeployStackIfChanged**](https://docs.rs/komodo_client/latest/komodo_client/api/execute/struct.BatchDeployStackIfChanged.html)) that matches multiple resources by name using [wildcard](https://docs.rs/wildcard/latest/wildcard) and [regex](https://docs.rs/regex/latest/regex) syntax.

```toml
[[procedure.config.stage]]
name = "Deploy matching stacks"
executions = [
  { execution.type = "BatchDeployStackIfChanged", execution.params.pattern = "foo-* , \\^bar-.*$\\" },
]
```

## Actions

Actions let you write Typescript scripts that call the Komodo API. A pre-initialized `komodo` client is available — no API key configuration needed.
The in UI editor provides type-aware suggestions and inline documentation.

```ts
const VERSION = "1.16.5";
const BRANCH = "dev/" + VERSION;
const APPS = ["core", "periphery"];
const ARCHS = ["x86", "aarch64"];

await komodo.write("UpdateVariableValue", {
  name: "KOMODO_DEV_VERSION",
  value: VERSION,
});

for (const app of APPS) {
  for (const arch of ARCHS) {
    const name = `komodo-${app}-${arch}-dev`;
    await komodo.write("UpdateBuild", {
      id: name,
      config: { version: VERSION as any, branch: BRANCH },
    });
    console.log(`Updated Build ${name}`);
  }
}
```

The Typescript client is also [published on NPM](https://www.npmjs.com/package/komodo_client).

### Arguments

The script gets its arguments as `ARGS`: the Action's configured `arguments`, with the arguments of the run request
merged over them. A run triggered by a [webhook](webhooks.md) passes `WEBHOOK_BRANCH` (the branch pushed to; with `__ANY__`, the
whole ref of a push which isn't to a branch, eg. `refs/tags/v1`) and `WEBHOOK_BODY` (the webhook payload).

[Variables and secrets](../configuration/variables.md) (`[[VARIABLE]]`) are interpolated into the Action's configured `arguments`
and its script only. The arguments of a run request, and those a webhook passes, reach the script exactly as sent:
a `[[SECRET]]` in them, eg. in a commit message, stays as written.

### How Actions reach Core

Each run's `komodo` client authenticates as the built in Action user (an admin), with a credential Core holds in memory for
the length of the run. The client reaches Core on its **Action listener**: a second listener, on a loopback address only
(`action_listen_address`, default `127.0.0.1` on a free port), which serves the Komodo API to Action runs and accepts
nothing but these credentials. Core's public port refuses them, so a reverse proxy in front of Core can't pass them on,
and a credential which leaks (eg. printed by the script) is of no use from another host. Core also adds the listener's ip
to `NO_PROXY` for the script, so a proxy set for Core's own requests (`HTTP_PROXY`) never gets them.

Code calling the API itself, rather than through `komodo`, gets the listener's url and the run's credential as
`[[ACTION_API_URL]]`, `[[ACTION_API_KEY]]` and `[[ACTION_API_SECRET]]`. A client made with any other api key calls Core
at its usual url.

### Action examples

#### Restart all deployments matching tags

```ts
const deployments = await komodo.read("ListDeployments", {
  query: { tags: ["backend"] },
});

for (const deployment of deployments) {
  await komodo.execute("RestartDeployment", {
    deployment: deployment.name,
  });
  console.log(`Restarted ${deployment.name}`);
}
```

#### Run a command on a server terminal

```ts
await komodo.execute_server_terminal({
  server: "server-prod",
  command: "df -h",
  init: { command: "bash" },
}, {
  onLine: (line) => console.log(line),
  onFinish: (code) => console.log("Exit code:", code),
});
```

#### Scale a deployment based on time of day

```ts
const hour = new Date().getHours();
const replicas = hour >= 9 && hour <= 17 ? "4" : "1";

await komodo.write("UpdateDeployment", {
  id: "api-server",
  config: {
    extra_args: [`--replicas=${replicas}`],
  },
});

await komodo.execute("Deploy", { deployment: "api-server" });
console.log(`Scaled api-server to ${replicas} replicas`);
```
