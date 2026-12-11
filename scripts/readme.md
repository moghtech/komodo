# Periphery setup script

```
usage: setup-periphery [-h] [--version VERSION] [--user] [--root-directory ROOT_DIRECTORY] [--core-address CORE_ADDRESS]
                       [--connect-as CONNECT_AS] [--onboarding-key ONBOARDING_KEY] [--onboarding-key-file ONBOARDING_KEY_FILE]
                       [--force-service-file] [--config-url CONFIG_URL] [--binary-url BINARY_URL]
                       [--core-public-keys CORE_PUBLIC_KEYS]

Install systemd-managed Komodo Periphery

options:
  -h, --help            show this help message and exit
  --version, -v VERSION
                        Install a specific Komodo version, like 'v2.0.0'. If not given, installs the latest release. (default:
                        None)
  --user, -u            Install systemd '--user' service (default: False)
  --root-directory, -r ROOT_DIRECTORY
                        Specify a specific Periphery root directory. (default: /etc/komodo, or ~/komodo with --user)
  --core-address, -c CORE_ADDRESS
                        Specify the Komodo Core address for outbound connection. Leave blank to enable inbound connection
                        server. (default: None)
  --connect-as, -n CONNECT_AS
                        Specify the Server name to connect as. Defaults to hostname. (default: hostname)
  --onboarding-key, -k ONBOARDING_KEY
                        Give an onboarding key for automatic Server onboarding into Komodo Core. It stays in the shell history
                        and shows in 'ps' while the installer runs: prefer '--onboarding-key-file' or the
                        PERIPHERY_ONBOARDING_KEY environment variable. (default: None)
  --onboarding-key-file ONBOARDING_KEY_FILE
                        Read the onboarding key from this file (surrounding whitespace is ignored). (default: None)
  --force-service-file  Recreate the systemd service file even if it already exists. (default: False)
  --config-url CONFIG_URL
                        Use a custom config url. (default:
                        https://raw.githubusercontent.com/moghtech/komodo/refs/heads/main/config/periphery.config.toml)
  --binary-url BINARY_URL
                        Use alternate binary source (default: https://github.com/moghtech/komodo/releases/download)
  --core-public-keys CORE_PUBLIC_KEYS
                        Comma separated list of the Core public keys Periphery accepts: base64 SPKI keys (Core's is on
                        the Komodo Settings page), or 'file:/path/to/core.pub' (PEM). A key is written to <root
                        directory>/keys/core.pub (a second one to keys/core-2.pub, ...), a file Periphery updates when
                        Core rotates its key; a file which holds another key stops the installer. A key given as
                        '<key>.<fingerprint>' (as Core 2.4 and later shows it) also pins Core's post-quantum key, in
                        keys/core.pq: Core has to prove both from its first login. Given again on a re-run, it
                        replaces the Core public keys of the existing config. Without them, Periphery trusts the first
                        Core which connects, and pins its key there. (default: )
```

These scripts will set up Komodo Periphery on your hosts, managed by systemd.

*Note*. This script can be **run multiple times without issue**, and it won't change existing config after the first run. Just run it again after a Komodo version release, and it will update the periphery version.
The new binary is downloaded next to the installed one, and only replaces it once it is complete and runs (`periphery --version`). A failed download leaves the installed Periphery running.
Periphery is restarted at the end. When the script runs in a Komodo terminal on the same Server, the terminal closes with the restart.

*Note*. Going back to a version before 2.4 (`--version=v2.3.4`): Periphery 2.4 adds a post-quantum key to its private key file, and a
version before can't read the file then. The installer stops before it changes anything, and prints the command which writes the file
again without that key. Such a version also accepts inbound connections from any Core while `core_public_keys` isn't set: the installer
warns about it, and `--core-public-keys` sets it.

*Note*. The script can usually detect aarch64 system and use the periphery-aarch64 binary.

*Note*. The config file is written readable by its owner only, as it can hold the onboarding key and other secrets.
Re-running the script also restricts a config file written by an earlier version of the script (unless Periphery runs as another
user than the owner of the file, and couldn't read it anymore).
Remove `onboarding_key` from the config file once the Server shows up in Komodo.

*Note*. The onboarding key is taken from the `PERIPHERY_ONBOARDING_KEY` environment variable, from a file with
`--onboarding-key-file <path>`, or from `--onboarding-key <key>`: give it one way only (more than one is an error).
Prefer the variable or the file. A key given as `--onboarding-key` stays in the shell history, and any local user can read it
in `ps` while the installer runs. `read -rs` (bash) sets the variable without showing the key or putting it into the history,
as in the examples below. Standard input can't carry the key: it carries the piped script.

*Note*. Without `--core-address`, Periphery accepts inbound connections from Core on port 8120.
Without `--core-public-keys`, it trusts the first Core which connects, and pins that Core's public key at `<root directory>/keys/core.pub`.
Until Core has connected, let only Core reach the port, or pass Core's public key with `--core-public-keys` (it is on the Komodo Settings page).

*Note*. `--core-public-keys=<key>` writes the key to `<root directory>/keys/core.pub` (PEM, readable by its owner only), the file
Periphery reads Core's key from by default, and leaves `core_public_keys` out of the config. A Core key rotation (`RotateCoreKeys`)
updates that file where it is, which it can't do for a key written into `core_public_keys` itself. Several keys go to
`keys/core.pub`, `keys/core-2.pub`, ..., named in `core_public_keys` (each rotation updates the file of the Core rotating);
`file:` entries are kept as given. A file which already holds another key is never written over: the installer stops and says so
(eg. Core rotated its key since: leave `--core-public-keys` out to keep it).
Core 2.4 and later shows its key as `<key>.<fingerprint>`, with the fingerprint of its post-quantum key. Given in this form, the
key goes to the file as before, and `<key>.<fingerprint>` to `<root directory>/keys/core.pq`, where Periphery 2.4 and later keeps the
post-quantum keys it requires: Core then has to prove both from its first login. Without the fingerprint, Periphery pins the
post-quantum key Core proves first. A `core.pq` (or a file of the key) which holds another fingerprint for the key stops the installer
too. So does a line of `core.pq` which starts with a key but has no fingerprint after it which Periphery can read: Periphery accepts no
Core with that key until the line is corrected or removed.
Given on a re-run, the flag also replaces `core_public_keys` of the existing config: a key an earlier installer wrote into it
is commented out, and the file pin used instead (the installer prints what it changed).

There's two ways to install periphery: `System` and `User`

## System (requires root)

Note. Run this after switching to root user (eg `sudo su -`).

```sh
read -rsp "Onboarding key: " PERIPHERY_ONBOARDING_KEY && export PERIPHERY_ONBOARDING_KEY
curl -sSL https://raw.githubusercontent.com/moghtech/komodo/main/scripts/setup-periphery.py \
  | python3 - --core-address <YOUR-CORE-ADDRESS>
unset PERIPHERY_ONBOARDING_KEY
```

Will install to paths:
- periphery (binary) -> `/usr/local/bin/periphery`
- periphery.service -> `/etc/systemd/system/periphery.service`
- periphery.config.toml -> `/etc/komodo/periphery.config.toml`

## User

*Note*. The user running periphery must be a member of the docker group, in order to use the docker cli without sudo.

```sh
read -rsp "Onboarding key: " PERIPHERY_ONBOARDING_KEY && export PERIPHERY_ONBOARDING_KEY
curl -sSL https://raw.githubusercontent.com/moghtech/komodo/main/scripts/setup-periphery.py \
  | python3 - --user --core-address <YOUR-CORE-ADDRESS>
unset PERIPHERY_ONBOARDING_KEY
```

Will install to paths:
- periphery (binary) -> `$HOME/.local/bin`
- periphery.service -> `$HOME/.config/systemd/user/periphery.service`
- periphery.config.toml -> `$HOME/.config/komodo/periphery.config.toml`

*Note*. Ensure the user running periphery has write permissions to the configured `root_directory`.

*Note*. To ensure periphery stays running when your user logs out, use this:
```shell
sudo loginctl enable-linger $USER
```

For additional information on configuring the systemd service, see the systemd service file documentation here:
[https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html).

## Force Service File Recreation

Usually the installer will only create the systemd service files (`periphery.service`) if one doesn't already exist.
This means the user is free to customize it to fit their needs, such as changing the `User=` running the binary.
The config and the Core public key files the installer creates then belong to that user.

You can change this behavior by passing `--force-service-file`, which will restore the service file
to the current default.

Example:

```sh
curl -sSL https://raw.githubusercontent.com/moghtech/komodo/main/scripts/setup-periphery.py \
  | python3 - --core-address <YOUR-CORE-ADDRESS> \
  --force-service-file
```
