# Permissioning

Komodo has a granular, layer-based permissioning system to provide non-admin users access only to intended Resources.

## User Groups

While Komodo can assign permissions to specific users directly, it is recommended to instead **create User Groups and assign permissions to them**, as if they were a user.

Users can then be **added to multiple User Groups** and they **inherit the group's permissions**, similar to linux permissions.
There is also an `Everyone` mode for User Groups, if this is enabled then **all users implicitly gain the groups permissions**.

For permissioning at scale, users can define [**User Groups in Resource Syncs**](/docs/automate/sync-resources#user-group).

User Group membership can also be managed by an OIDC provider with [**group mapping**](/docs/setup/authentication#oidc-group-mapping),
and [**workload users**](/docs/setup/authentication#workload-users) are members of the User Groups their rule names.

## Permission Levels

There are 4 permission levels a user / group can be given on a Resource:

 1. **None**. The user will not have any access to the resource. The user **will not see it in the GUI, and it will not show up if the user queries the Komodo API directly**. All attempts to view or update the resource will be blocked. This is the default for non-admins, unless using `KOMODO_TRANSPARENT_MODE=true`.

 2. **Read**. This is the first permission level that grants any access. It will enable the user to **see the resource in the GUI and read the configuration**. Any attempts to update configuration or trigger any action **will be blocked**.  Using `KOMODO_TRANSPARENT_MODE=true` will make this level the base level on all resources, for all users.

 3. **Execute**. This level will allow the user to execute actions on the resource, **like send a build command** or **trigger a redeploy**. The user will still be blocked from updating configuration on the resource.

 4. **Write**. The user has full config write access to the resource, **they can execute any actions, update the configuration, and delete the resource**.

:::warning
**Write on an `Action` or `Resource Sync` is equivalent giving Admin.**

An `Action` executes its user-provided code with an API key for the built-in `Action` user, and a `Resource Sync` applies its contents as the built-in `Resource Sync` user. **Both of those are admins.** A user with Write can change what runs, and so can create, update, delete and deploy **any** resource, and grant **any** permission if the sync sets `include_user_groups`.

Only admins can create these two resource types, and only admins can grant Write on them, so both gates are already in admin hands. Just treat granting Write here as promoting the user, rather than as scoped access to a single resource.

**Write on a `Repo` which a `Resource Sync` links is equivalent to Write on that Sync**, so to Admin as well.
The Sync reads its files from wherever the Repo points: its git provider, account, repository, branch and commit,
which Write on the Repo changes. Linking the Repo needs Read and `Attach` on it, checked for the user saving the Sync,
but later changes to the Repo are not checked against the Sync. Grant Write on a Repo a Sync links only to users you would
give Write on the Sync, or set the repository on the Sync itself instead of linking a shared Repo.
Builds and Stacks linking a Repo follow it the same way, at lower stakes: they build or deploy what the Repo points to.

**Execute** permission is narrower. It only runs whatever an admin has already configured.
:::

:::note
A **Procedure** runs its stages as the built in Procedure user, an admin. So the permissions are checked when the Procedure is saved:
the user saving it needs what running each stage directly needs on its target, eg. Execute on a Deployment for `Deploy`,
and Execute **and** `Terminal` on the Stack for `RunStackService`. Anyone with Execute on the Procedure can then run the stages.
:::

:::note
Resource **names** aren't treated as secret. A user can learn that a resource exists without any permission on it:

- Asking for a resource they can't read by name answers `403` when it exists and `404` when it doesn't, and creating one answers `409` when the name is taken.
- List items show the names of the resources they link to (eg. a Deployment's Server or Swarm, a Build's Builder, a Stack's linked Repo) from the resources the user can read, even when the user can't read the linked resource itself.

Their configs, states and logs stay hidden. Name resources accordingly where that matters.
:::

## Specific Permissions

Permission levels alone are not quite enough to provide granular access control.
Some features are additionally gated behind a specific permission for that feature.

- **`Logs`**: User can retrieve docker / docker compose logs on the associated resource.
  - Valid on `Server`, `Swarm`, `Stack`, `Deployment`.
  - For admins wanting this permission by default for all users with read permissions, see below on default user groups.
- **`Inspect`**:  User can "inspect" docker containers, images, networks and volumes, or the Swarm's nodes, services, tasks, configs and secrets.
  - Valid on `Server`, `Swarm`, `Stack`, `Deployment`, `Build`, `ResourceSync`.
  - **On Servers**: Covers container, image (and image history), network and volume inspect.
  Access to this api will expose all container environments on the given server (and the environment, options and labels
  baked into images, networks and volumes), and can easily lead to secrets being leaked to unintended users if not protected.
  The image, network and volume pages still show their summary from the list data without it.
  - **On Swarms**: The swarm's join tokens are only included for admins and users with **Write** on the Swarm.
  Any machine which can reach a manager can join the swarm with them, and the manager token gives full control of the swarm.
  - **On Stacks, Builds and Resource Syncs**: Also needed to see the file contents Core caches on the resource's **Info** tab:
  a Stack's remote / deployed files and resolved compose config, a Build's dockerfile, a Sync's files
  (`GetStack`, `GetBuild`, `GetResourceSync` and the full lists). They can hold secrets the masking doesn't know.
  Users with **Write** on the resource see them without it.
- **`Terminal`**: User can access the associated resource's terminal.
  - If given on a `Server`, this allows server level terminal access, and all container exec priviledges (Including attached `Stacks` / `Deployments`).
  - If given on a `Stack` or `Deployment`, this allows container exec terminal (even without `Terminal` on `Server`).
- **`Attach`**: User can "attach" *other resources* to the resource.
  - If given on a `Server`, allows users to attach `Stacks`, `Deployments`, `Repos`, and `Builders`, and to add it to a `Swarm`.
  - If given on a `Swarm`, allows users to attach `Stacks` and `Deployments`.
  - If given on a `Builder`, allows users to attach `Builds` and `Repos`.
  - If given on a `Build`, allows users to attach it to `Deployments`.
  - If given on a `Repo`, allows users to attach it to `Stacks`, `Builds`, and `Resource Syncs`.
- **`Processes`**: User can retrieve the full running process list on the `Server`.

The user who creates a resource gets `Write` on it, along with the specific permissions which apply to its type.

## Permissioning by Resource Type

Users or User Groups can be given a base permission level on all Resources of a particular type, such as Stack.
In TOML form, this looks like:

```toml
[[user_group]]
name = "groupo"
users = ["mbecker20", "karamvirsingh98"]
all.Build = "Execute" # <- Group members can run all builds (but not update config),
all.Stack = { level = "Read", specific = ["Logs"] }    # <- And see all Stacks / logs (no deploy / update, inspect, or terminal access).
```

A user / group can still be given a greater permission level on select resources:

```toml
permissions = [
  # Grant addition specific permission (Logs are already granted above)
  { target.type = "Stack", target.id = "my-stack", level = "Execute", specific = ["Inspect", "Terminal"] },
  # Use regex to match multiple resources, for example give john execute on all of their Stacks
  { target.type = "Stack", target.id = "\\^john-(.+)$\\", level = "Execute" },
]
```

## Administration

Users can be given Admin privileges by a `Super Admin` (only the first user is given this status, set with `super_admin: true` on a User document in database, or with [`km set user <username> super-admin true`](../ecosystem/cli.mdx), which also makes the user an Admin). Super admins will see the "Make Admin" button when on a User page `/users/${user_id}`.

These users have unrestricted access to all Komodo Resources. Additionally, these users can update other (non-admin) user's permissions on resources.

Komodo admins are responsible for managing user accounts as well. When a user logs into Komodo for the first time, they will not immediately be granted access (this can changed with `KOMODO_ENABLE_NEW_USERS=true`). An admin must first **enable** the user, which can be done from the `Users` tab on `Settings` page. Users can also be **disabled** by an admin at any time, which blocks all their access to the GUI and API. 

Users also have some configurable global permissions, these are:

 - create server permission
 - create build permission

Only users with these permissions (as well as admins) can add additional servers to Komodo, and can create additional builds, respectively.
