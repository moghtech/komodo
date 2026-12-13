# Komodo CLI

`km` is the command line tool of [Komodo](https://komo.do). It can:
  - **Run executions** and update **resources** and **variables**.
  - **Reset user passwords** and elevate users to **Super Admin**.
  - Perform database **backup**, **restore**, and **copy**.
  - **Connect to server / container shells** through Komodo Terminals.

The full documentation is at [komo.do/docs/ecosystem/cli](https://komo.do/docs/ecosystem/cli).

## Install

```sh
cargo install komodo_cli
```

Binaries for Linux (x86_64 / aarch64) and MacOS, a Homebrew tap (`brew tap moghtech/komodo && brew install km`)
and the `ghcr.io/moghtech/komodo-cli` image are also available, see the docs.

The Komodo Core image comes with `km`: `docker exec -it komodo-core km ...` uses Core's database config,
eg. to take a backup with `km db backup -y`.

## Configure

`km` reads `komodo.cli.toml` files (also YAML / JSON) from `~/.config/komodo` and the current directory,
with profiles for several Komodo instances (`km -p <profile> ...`). Every field can be overridden with
`KOMODO_CLI_*` environment variables, and some with arguments. `km config` prints the configuration in use.
An example: [config/komodo.cli.toml](https://github.com/moghtech/komodo/blob/main/config/komodo.cli.toml).

```toml
host = "https://komodo.example.com"
key = "K_..._K"
secret = "S_..._S"
```

## Secrets

`km` never takes a secret (api secret, password, secret Variable value, swarm secret data, private or
encryption key) as the value of an argument, where the process list and shell history show it. The argument
says where to read it from instead: `-` (typed without echo on a terminal, or piped in) or `file:/path/to/file`.
The api secret also comes from `KOMODO_CLI_SECRET_FILE`, `KOMODO_CLI_SECRET` or the config file.

## Examples

```sh
km --help
km ls
km deploy stack my-stack
km run action my-action -y
km set var MY_VAR my_value -y
km set var MY_SECRET --secret true      # asks for the value
km set user admin password              # asks for the password
km update build my-build "version=1.19.0&branch=release"
km database backup
km ssh my-server                        # Alt+Q leaves, the session keeps running
```
