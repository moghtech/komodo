# Sync Resources

Komodo is able to create, update, delete, and deploy resources declared in TOML files by diffing them against the existing resources,
and apply updates based on the diffs. Similar to Stacks, the files can be configured in UI, in a local file, or in files pushed to a remote git repo.
The Komodo Core backend will poll the files for any updates, and alert about pending changes when diffs are detected.

For files on the Core host, the resource paths are relative to the sync's directory, `<sync_directory>/<sync name>` (default `/syncs/<sync name>`),
and for a git repo, to the repo root. Core rejects paths which lead outside of it (absolute paths, `..`, symlinks pointing outside) or into `.git`.

You can spread out your resource declarations across any number of files
and use any nesting of folders to organize resources inside a root folder.
Additionally, you can create multiple `ResourceSyncs` and configure `Match Tags` to filter down which resources are synced,
and each sync will be handled independently. This allows different syncs to manage resources on a "per-project" basis.

The UI will display the computed sync actions and only execute them upon manual confirmation.
Or the sync execution git webhook may be configured on the git repo to
automatically execute syncs upon pushes to the configured branch.

:::warning
A Sync which links a Komodo **Repo** reads its files from wherever that Repo points (its git provider, account, repository,
branch and commit), which anyone with **Write on the Repo** can change. So Write on a linked Repo is equivalent to Write on the Sync,
which is equivalent to Admin (see [Permissioning](../configuration/permissioning.md)). Give Write on such a Repo only to users
you would give Write on the Sync, or set the repository on the Sync itself.
:::

## Commit to Syncs

If the Sync is pointing to just a single file, you can enable "Managed Mode" to allow Core to write the updates you made in UI _back to the file_.
This works no matter where the files are located, and will create a commit to your git repository for repo based files.

## Delete mode

With `delete` (always on in managed mode), running the Sync also deletes the resources it includes which its files no longer declare,
and with `include_variables` / `include_user_groups` the Variables / User Groups. Deleting a Deployment or Stack destroys its containers first.
The deletes run after every create and update, in reverse dependency order, before the deploys.

- **Files which declare nothing don't delete everything.** When the files declare nothing the Sync manages (an empty file,
  a file renamed or moved away from the `resource_path`, an empty directory, or UI contents left empty), a delete pass would delete
  everything the Sync includes. The run refuses the delete pass instead and logs why, whether it was started from the UI, a webhook,
  a schedule, a Procedure, an Action or `km`, and the pending view shows the same error. Set `allow_empty_delete` on the Sync
  to let it delete everything it includes.
- A Sync with its files in a repo or on the Core host needs a `resource_path`: without one it reads nothing, which is a file error.
- **Deletes and deploys wait for a run without failures.** When a create or update fails, the run holds the deletes
  and the deploys back, and logs it as an error ("deletes held back: 1 create / update failure"). A renamed or moved resource is
  "declare the new one, drop the old one": when the new one fails to create, the old one (and its containers) stays.
  Fix the failure and run the Sync again to apply them.

## Secrets in sync files

Komodo [encrypts](../configuration/encryption.md) the secrets it stores on the database, but sync files are plain TOML.
**Commit to Syncs writes these values in plaintext**, and so does `Export to Toml` for admins and users with Write access on the resource
(the values of secret Variables only for admins):

- Custom webhook secrets of Builds, Repos, Stacks, Syncs, Actions and Procedures.
- Alerter endpoint urls.
- The values of secret [Variables](../configuration/variables.md), when the sync sets `include_variables`.

They end up in the sync file, and so in the git repo (and its history) of a repo based sync.
For a sync with its files in the UI, the committed file is the sync's `file_contents` config, stored encrypted on the database.

Admins and users with Write on the sync see the file contents as they are. For everyone else, the UI and API show the secrets
as `##############` in the sync's file contents, pending changes and errors, and the file contents themselves are only returned
with the [`Inspect`](../configuration/permissioning.md#specific-permissions) permission on the sync. The update logs which show the file contents
(writing a file, Commit Sync, creating a sync) are masked for everyone.
The masked values are the secrets the file declares (secret Variable values and resource secrets), and the secrets Core knows
(secret Variables, Core config secrets and the current resource secrets) wherever they appear, such as in a Stack's compose file.
Masking is best effort: a secret which Core doesn't know, in a file which fails to parse, is shown as it is.

Either treat the sync repo as secret, or keep these values out of synced resources:

- Use the Core `webhook_secret` instead of custom webhook secrets on synced resources.
- Manage secret Variables in the UI, and leave `include_variables` off.
- Leave Alerters out of the sync, eg. with `Match Tags`.
- Reference secrets in the compose files and environments of Stacks with `[[SECRET_VARIABLE]]` [interpolation](../configuration/variables.md),
  instead of writing the values.

A resource secret or secret Variable value set to `"##############"` in a sync file keeps its current value,
so these survive contents copied from a masked view. A new resource is created without the secret, and a new Variable is **not created**
from the placeholder: the pending view says so, and running the sync logs an error. Set the value to create it.
Masked values elsewhere, such as in a Stack's compose file, are synced as they are.
A Commit to Syncs replaces the placeholders with the plaintext values again.

## Example Declarations

### Server

- [Server config schema](https://docs.rs/komodo_client/latest/komodo_client/entities/server/struct.ServerConfig.html)

```toml
[[server]] # Declare a new server
name = "server-prod"
description = "the prod server"
tags = ["prod"]
[server.config]
address = "http://localhost:8120"
region = "AshburnDc1"
enabled = true # default: false
```

### Swarm

- [Swarm config schema](https://docs.rs/komodo_client/latest/komodo_client/entities/swarm/struct.SwarmConfig.html)

```toml
[[swarm]]
name = "production-swarm"
description = "Production Docker Swarm cluster"
tags = ["prod"]
[swarm.config]
servers = ["manager-01", "manager-02", "manager-03"]
send_unhealthy_alerts = true
```

### Builder and build

- [Builder config schema](https://docs.rs/komodo_client/latest/komodo_client/entities/builder/enum.BuilderConfig.html)
- [Build config schema](https://docs.rs/komodo_client/latest/komodo_client/entities/build/struct.BuildConfig.html)

```toml
[[builder]] # Declare a builder
name = "builder-01"
tags = []
config.type = "Aws"
[builder.config.params]
region = "us-east-2"
ami_id = "ami-0e9bd154667944680"
# These things come from your specific setup
subnet_id = "subnet-xxxxxxxxxxxxxxxxxx"
key_pair_name = "xxxxxxxx"
assign_public_ip = true
use_public_ip = true
security_group_ids = [
  "sg-xxxxxxxxxxxxxxxxxx",
  "sg-xxxxxxxxxxxxxxxxxx"
]

##

[[build]]
name = "test_logger"
description = "Logs randomly at INFO, WARN, ERROR levels to test logging setups"
tags = ["test"]
[build.config]
builder = "builder-01"
repo = "mbecker20/test_logger"
branch = "master"
git_account = "mbecker20"
image_registry.type = "Standard"
image_registry.params.domain = "github.com" # or your custom domain
image_registry.params.account = "your_username"
image_registry.params.organization = "your_organization" # optional
# Set docker labels
labels = """
org.opencontainers.image.source = https://github.com/mbecker20/test_logger
org.opencontainers.image.description = Logs randomly at INFO, WARN, ERROR levels to test logging setups
org.opencontainers.image.licenses = GPL-3.0
"""
```

### Deployments

- [Deployment config schema](https://docs.rs/komodo_client/latest/komodo_client/entities/deployment/struct.DeploymentConfig.html)

```toml
# Declare variables
[[variable]]
name = "OTLP_ENDPOINT"
value = "http://localhost:4317"

##

[[deployment]] # Declare a deployment
name = "test-logger-01"
description = "test logger deployment 1"
tags = ["test"]
# sync will deploy the container:
#  - if it is not running.
#  - has relevant config updates.
#  - the attached build has new version.
deploy = true
[deployment.config]
server = "server-01"
image.type = "Build"
image.params.build = "test_logger"
# set the volumes / bind mounts
volumes = """
# Supports comments
/data/logs = /etc/logs
# And other formats (eg yaml list)
- "/data/config:/etc/config"
"""
# Set the environment variables
environment = """
# Comments supported
OTLP_ENDPOINT = [[OTLP_ENDPOINT]] # interpolate variables into the envs.
VARIABLE_1 = value_1
VARIABLE_2 = value_2
"""
# Set Docker labels
labels = "deployment.type = logger"

##

[[deployment]]
name = "test-logger-02"
description = "test logger deployment 2"
tags = ["test"]
deploy = true
# Create a dependency on test-logger-01. This deployment will only be deployed after test-logger-01 is deployed.
# Additionally, any sync deploy of test-logger-01 will also trigger sync deploy of this deployment.
after = ["test-logger-01"]
[deployment.config]
server = "server-01"
image.type = "Build"
image.params.build = "test_logger"
volumes = """
/data/logs = /etc/logs
/data/config = /etc/config"""
environment = """
VARIABLE_1 = value_1
VARIABLE_2 = value_2
"""
# Set Docker labels
labels = "deployment.type = logger"
```

### Stack

- [Stack config schema](https://docs.rs/komodo_client/latest/komodo_client/entities/stack/struct.StackConfig.html)

```toml
[[stack]]
name = "test-stack"
description = "stack test"
deploy = true
after = ["test-logger-01"] # Stacks can depend on deployments, and vice versa.
tags = ["test"]
[stack.config]
server = "server-prod"
file_paths = ["mongo.yaml", "redis.yaml"]
git_provider = "git.mogh.tech"
git_account = "mbecker20" # clone private repo by specifying account
repo = "mbecker20/stack_test"
```

### Procedure

- [Procedure config schema](https://docs.rs/komodo_client/latest/komodo_client/entities/procedure/struct.ProcedureConfig.html)

```toml
[[procedure]]
name = "test-procedure"
description = "Do some things in a specific order"
tags = ["test"]

[[procedure.config.stage]]
name = "Build stuff"
executions = [
  { execution.type = "RunBuild", execution.params.build = "test_logger" },
  # Uses the Batch version, which matches many builds by pattern
  # This one matches all builds prefixed with `foo-` (wildcard) and `bar-` (regex).
  { execution.type = "BatchRunBuild", execution.params.pattern = "foo-* , \\^bar-.*$\\" },
  { execution.type = "PullRepo", execution.params.repo = "komodo-periphery" },
]

[[procedure.config.stage]]
name = "Deploy test logger 1"
executions = [
  { execution.type = "Deploy", execution.params.deployment = "test-logger-01" },
  { execution.type = "Deploy", execution.params.deployment = "test-logger-03", enabled = false },
]

[[procedure.config.stage]]
name = "Deploy test logger 2"
enabled = false
executions = [
  { execution.type = "Deploy", execution.params.deployment = "test-logger-02" }
]
```

### Repo

- [Repo config schema](https://docs.rs/komodo_client/latest/komodo_client/entities/repo/struct.RepoConfig.html)

```toml
[[repo]]
name = "komodo-periphery"
description = "Builds new versions of the periphery binary. Requires Rust installed on the host."
tags = ["komodo"]
[repo.config]
server = "server-01"
git_provider = "git.mogh.tech" # use an alternate git provider (default is github.com)
git_account = "mbecker20"
repo = "moghtech/komodo"
# Run an action after the repo is pulled
on_pull.path = "."
on_pull.command = """
# Supports comments
/root/.cargo/bin/cargo build -p komodo_periphery --release
# Multiple lines will be combined together using '&&'
cp ./target/release/periphery /root/periphery
"""
```

### Resource sync

- [Resource sync config schema](https://docs.rs/komodo_client/latest/komodo_client/entities/sync/type.ResourceSync.html)

```toml
[[resource_sync]]
name = "resource-sync"
[resource_sync.config]
git_provider = "git.mogh.tech" # use an alternate git provider (default is github.com)
git_account = "mbecker20"
repo = "moghtech/komodo"
resource_path = ["stacks.toml", "repos.toml"]
```

### User Group:

- [UserGroup schema](https://docs.rs/komodo_client/latest/komodo_client/entities/toml/struct.UserGroupToml.html)

```toml
[[user_group]]
name = "groupo"
everyone = false # Set to true to give these permission to all users.
users = ["mbecker20", "karamvirsingh98"]
# Configure write access with all specific permissions
all.Server = { level = "Write", specific = ["Attach", "Logs", "Inspect", "Terminal", "Processes"] }
# Attach base level of Execute on all builds
all.Build = "Execute"
# Allow users to see all Builders, and attach builds to them.
all.Builder = { level = "Read", specific = ["Attach"] }
permissions = [
  # Attach permissions to specific resources by name
  { target.type = "Repo", target.id = "komodo-periphery", level = "Execute" },
  # Attach permissions to many resources with name matching regex (this uses '^(.+)-(.+)$' as regex expression)
  { target.type = "Server", target.id = "\\^(.+)-(.+)$\\", level = "Read" },
  { target.type = "Deployment", target.id = "\\^immich\\", level = "Execute" },
]
```
