# Variables and Secrets

A variable / secret in Komodo is just a key-value pair.

```toml
KEY_1 = "value_1"
```

You can interpolate the value into any resource Environment
(and most other user configurable inputs, such as Repo `On Clone` and `On Pull`, or Stack `Extra Args`)
using double brackets around the key to trigger interpolation:

```toml
# Before interpolation
SOME_ENV_VAR = [[KEY_1]] # <- wrap the key in double brackets '[[]]'

# After interpolation:
SOME_ENV_VAR = value_1
```

## Defining Variables and Secrets

- **In the UI**, you can go to `Settings` page, `Variables` tab. Here, you can create some Variables to store in the Komodo database.
  - There is a "secret" option you can check, this will **mask the value in updates / logs**, and only admins can read the value through the API.
    Secret values are also stored [encrypted](/docs/configuration/encryption) on the database.
    The value can still be seen where it is filled in, see [Where secrets show](#where-secrets-show).
  - Variables can also be managed in ResourceSyncs (see [example](/docs/automate/sync-resources#deployments)) but should only be done for non-secret variables, to avoid committing sensitive data. You should manage secrets using one of the following options.

- **Mount a config file to Core**: [Advanced Configuration](/docs/setup/advanced#mount-a-config-file)
  - In the Komodo Core config file, you can configure `secrets` using a block like:
		```toml
		# in core.config.toml
		[secrets]
		KEY_1 = "value_1"
		KEY_2 = "value_2"
		```
  - `KEY_1` and `KEY_2` will be available for interpolation on all your resources, as if they were Variables set up in the UI.
  - The keys are queryable and show up on the variable page (so you know they are available for use),
		but the API doesn't return the values. Like secret Variables, they are masked in updates / logs,
		and can still be seen where they are filled in: users with Write on a Stack (and admins) see them
		in plain text in its deployed files, see [Where secrets show](#where-secrets-show).

- **Mount a config file to Periphery agent**:

  - In the Komodo Periphery config file, you can also configure `secrets` using the same syntax as the Core config file.
  - The variable **WILL NOT be available globally to all Komodo resources**, it will only be available to the resources on the associated Server resource on which that single Periphery agent is running.
  - This effectively distributes your secret locations, can be good or bad depending on your security requirements. Periphery fills these secrets in itself, so Core never sends them to Periphery.
  - **Core can't mask them**, as it doesn't know them. When they are filled into a Stack's files (a Stack defined in the UI,
    or the env file of its `environment` when tracked in `additional_env_files`), Periphery sends the deployed files back to Core,
    which stores them [encrypted](./encryption.md) on the database, but shows them in plain text to **everyone with Write or
    [`Inspect`](./permissioning.md#specific-permissions) on the Stack**.
    In a Stack, use them only in its `environment`, refer to them as `${VARIABLE}` in the compose file,
    and don't track its env file in `additional_env_files`.

- **Use a dedicated secret management tool** such as Hashicorp Vault, alongside Komodo
  - Ultimately Komodo variable / secret features **may not fill enterprise level secret management requirements**, organizations of this level should still use a dedicated secret management solution. At this point Komodo is not intended as an enterprise level secret management solution.
  - These solutions do require application level integrations, your applications should only receive credentials to access the secret management API. **Your applications will pull the actual secret values from the dedicated secret management tool, they stay out of Komodo entirely**.

## Where secrets show

A secret is filled in where it is used, and from then on it is part of what it was filled into:

- **Container environments.** Users with `Inspect` on a Deployment or Stack, or on its Server, can read its containers' environment,
  and so can users with `Terminal` access there. See [Permissioning](./permissioning.md#specific-permissions).
- **Deployed Stack files.** For a Stack defined in the UI, and for the env file of a Stack's `environment` when tracked in `additional_env_files`,
  Core stores the deployed files as Periphery wrote them (encrypted on the database). Users with Write on the Stack (and admins) see secret Variables
  and Core config secrets there in plain text, users with `Inspect` see them masked as `<SECRET_NAME>`. Periphery config secrets aren't masked for anyone.
  See [Deployed Stack files](/docs/configuration/encryption#deployed-stack-files).
- **Command and script output.** Logs mask the values Komodo knows, but not every form a command or script could print them in.
