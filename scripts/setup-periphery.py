import argparse
import base64
import sys
import os
import shutil
import platform
import json
import subprocess
import urllib.request

def parse_args():
	p = argparse.ArgumentParser(
		prog="setup-periphery",
		description="Install systemd-managed Komodo Periphery",
		formatter_class=argparse.ArgumentDefaultsHelpFormatter,
	)

	p.add_argument(
		"--version", "-v",
		help="Install a specific Komodo version, like 'v2.0.0'. If not given, installs the latest release."
	)

	p.add_argument(
		"--user", "-u",
		action="store_true",
		help="Install systemd '--user' service"
	)

	p.add_argument(
		"--root-directory", "-r",
		help="Specify a specific Periphery root directory. (default: /etc/komodo, or ~/komodo with --user)"
	)

	p.add_argument(
		"--core-address", "-c",
		help="Specify the Komodo Core address for outbound connection. Leave blank to enable inbound connection server."
	)

	p.add_argument(
		"--connect-as", "-n",
		default=os.uname().nodename,
		help="Specify the Server name to connect as. Defaults to hostname."
	)

	p.add_argument(
		"--onboarding-key", "-k",
		help=(
			"Give an onboarding key for automatic Server onboarding into Komodo Core. "
			"It stays in the shell history and shows in 'ps' while the installer runs: "
			f"prefer '--onboarding-key-file' or the {ONBOARDING_KEY_ENV} environment variable."
		)
	)

	p.add_argument(
		"--onboarding-key-file",
		help="Read the onboarding key from this file (surrounding whitespace is ignored)."
	)

	p.add_argument(
		"--force-service-file",
		action="store_true",
		help="Recreate the systemd service file even if it already exists."
	)

	p.add_argument(
		"--config-url",
		default="https://raw.githubusercontent.com/moghtech/komodo/refs/heads/main/config/periphery.config.toml",
		help="Use a custom config url."
	)

	p.add_argument(
		"--binary-url",
		default="https://github.com/moghtech/komodo/releases/download",
		help="Use alternate binary source"
	)

	p.add_argument(
		"--core-public-keys",
		default="",
		help=(
			"Comma separated list of the Core public keys Periphery accepts: "
			"base64 SPKI keys (Core's is on the Komodo Settings page), or 'file:/path/to/core.pub' (PEM). "
			"A key is written to <root directory>/keys/core.pub (a second one to keys/core-2.pub, ...), "
			"a file Periphery updates when Core rotates its key; a file which holds another key stops the installer. "
			"Given again on a re-run, it replaces the Core public keys of the existing config. "
			"Without them, Periphery trusts the first Core which connects, and pins its key there."
		)
	)

	return p.parse_args()

ONBOARDING_KEY_ENV = "PERIPHERY_ONBOARDING_KEY"

def resolve_onboarding_key(arg_key, key_file, env_key, read_file):
	"""
	The onboarding key, from one of '--onboarding-key' (arg_key),
	'--onboarding-key-file' (key_file, read with read_file) and the
	PERIPHERY_ONBOARDING_KEY environment variable (env_key), or None.
	An empty argument or variable counts as not given, as an empty
	'--onboarding-key' always did. More than one source is a ValueError
	which names them, as is a key file which can't be read or is empty.
	No error holds the key, or any part of it.
	"""
	if arg_key is not None and not arg_key.strip():
		arg_key = None
	if env_key is not None and not env_key.strip():
		env_key = None
	sources = [
		name for name, value in [
			("--onboarding-key", arg_key),
			("--onboarding-key-file", key_file),
			(ONBOARDING_KEY_ENV, env_key),
		]
		if value is not None
	]
	if len(sources) > 1:
		raise ValueError(
			f"The onboarding key is given more than once ({', '.join(sources)}). Give it one way only."
		)
	if arg_key is not None:
		return arg_key.strip()
	if env_key is not None:
		return env_key.strip()
	if key_file is None:
		return None
	try:
		key = read_file(key_file).strip()
	except OSError as e:
		raise ValueError(f"Failed to read the onboarding key file {key_file}: {e.strerror or type(e).__name__}") from None
	except UnicodeDecodeError:
		raise ValueError(f"The onboarding key file {key_file} isn't UTF-8 text.") from None
	if not key:
		raise ValueError(f"The onboarding key file {key_file} is empty.")
	return key

def read_text_file(path):
	with open(path, encoding="utf-8") as f:
		return f.read()

def latest_version():
	try:
		with urllib.request.urlopen("https://api.github.com/repos/moghtech/komodo/releases/latest") as res:
			return json.load(res)["tag_name"]
	except Exception as e:
		raise RuntimeError(
			f"Failed to get the latest Komodo version from the GitHub API ({e})."
			"\nPass the version to install with '--version', like '--version=v2.0.0'."
		)

def pins_first_core(version):
	"""Whether this Periphery version (2.4.0 and later) pins the key of the
	first Core which connects, when no Core public keys are configured.
	Assumes so for a version it can't read."""
	try:
		parts = [int(part) for part in version.lstrip("v").split("-")[0].split(".")]
	except ValueError:
		return True
	parts += [0] * (3 - len(parts))
	return parts[:3] >= [2, 4, 0]

def load_paths(args):
	home_dir = os.environ['HOME']
	if args.user:
		return [
			# home_dir
			home_dir,
			# binary location
			f'{home_dir}/.local/bin',
			# config location
	 		f'{home_dir}/.config/komodo',
			# service file location
	 		f'{home_dir}/.config/systemd/user',
		]
	else:
		return [
			# home_dir
			home_dir,
			# binary location
			"/usr/local/bin",
			# config location
	 		"/etc/komodo",
			# service file location
	 		"/etc/systemd/system",
		]

def root_directory(args, home_dir):
	if args.root_directory != None:
		return args.root_directory
	if args.user:
		return f'{home_dir}/komodo'
	return "/etc/komodo"

def systemctl(args, *command):
	user = ["--user"] if args.user else []
	subprocess.run(["systemctl", *user, *command], check=True)

def download_binary(args, bin_dir):
	# ensure bin_dir exists
	if not os.path.isdir(bin_dir):
		os.makedirs(bin_dir)

	periphery_bin = "periphery-x86_64"
	arch = platform.machine().lower()
	if arch == "aarch64" or arch == "arm64":
		print("aarch64 detected")
		periphery_bin = "periphery-aarch64"
	else:
		print("using x86_64 binary")

	url = f'{args.binary_url}/{args.version}/{periphery_bin}'
	bin_path = f'{bin_dir}/periphery'
	# Download next to the installed binary, and only replace it once the new one
	# is complete and runs. Until then the installed binary, and a running Periphery,
	# are left as they are.
	download_path = f'{bin_path}.download'

	try:
		if subprocess.run(["curl", "-fsSL", url, "-o", download_path]).returncode != 0:
			raise RuntimeError(
				f"Failed to download binary from {url}"
				f"\n\nDid you provide a valid tag for '--version'? Check here for valid version tags:"
				f"\nhttps://github.com/moghtech/komodo/tags"
			)

		# add executable permissions
		os.chmod(download_path, 0o755)

		try:
			res = subprocess.run(
				[download_path, "--version"],
				stdout=subprocess.PIPE,
				stderr=subprocess.PIPE,
				universal_newlines=True,
				timeout=60,
			)
		except (OSError, subprocess.TimeoutExpired) as e:
			raise RuntimeError(f"The binary downloaded from {url} doesn't run on this host: {e}")
		if res.returncode != 0:
			raise RuntimeError(
				f"The binary downloaded from {url} doesn't run on this host: {res.stderr.strip()}"
			)
		print(f'downloaded {res.stdout.strip()}')

		# Atomic. A running Periphery keeps running the binary it started with,
		# until it is restarted.
		os.replace(download_path, bin_path)
	finally:
		if os.path.exists(download_path):
			os.remove(download_path)

def toml_string(value):
	# JSON string escapes are valid in TOML basic strings.
	return json.dumps(value, ensure_ascii=False)

# The start of an X25519 public key as base64 SPKI DER (what the Komodo
# Settings page shows, and Periphery reads): the 12 byte header, then the
# 32 byte key.
X25519_SPKI_PREFIX = bytes.fromhex("302a300506032b656e032100")

def parse_core_public_keys(value):
	"""
	The entries of '--core-public-keys' (comma separated, as Periphery
	reads 'core_public_keys'): ("file", spec) for a 'file:' spec, kept as
	given, and ("key", base64 SPKI DER) for a key, in its canonical form.
	An entry which is neither is a ValueError naming it (a public key is
	no secret). Empty: no entries.
	"""
	entries = []
	for entry in value.split(","):
		entry = entry.strip()
		if not entry:
			continue
		if entry.startswith("file:"):
			if not entry[len("file:"):].strip():
				raise ValueError(f"'{entry}' in --core-public-keys names no file.")
			entries.append(("file", entry))
			continue
		try:
			der = base64.b64decode(entry, validate=True)
		except ValueError:
			der = b""
		if len(der) != len(X25519_SPKI_PREFIX) + 32 or not der.startswith(X25519_SPKI_PREFIX):
			raise ValueError(
				f"'{entry}' in --core-public-keys is neither a Core public key (base64, as on the Komodo Settings page)"
				" nor a 'file:/path/to/core.pub'."
			)
		entries.append(("key", base64.b64encode(der).decode("ascii")))
	return entries

def core_key_pem(key):
	"""A public key (base64 SPKI DER) as PEM, as Periphery writes its Core
	public key file itself (mogh_pki: 64 characters a line)."""
	lines = [key[i:i + 64] for i in range(0, len(key), 64)]
	return "-----BEGIN PUBLIC KEY-----\n" + "\n".join(lines) + "\n-----END PUBLIC KEY-----\n"

def pinned_core_key(contents):
	"""The key (base64 SPKI DER, canonical) a Core public key file holds, as
	PEM or base64, or None when it holds none."""
	body = "".join(
		line.strip() for line in contents.splitlines()
		if line.strip() and not line.strip().startswith("-----")
	)
	try:
		return base64.b64encode(base64.b64decode(body, validate=True)).decode("ascii") or None
	except ValueError:
		return None

def core_pin_plan(entries, root_dir, explicit):
	"""
	How the Core public keys of '--core-public-keys' (parse_core_public_keys)
	are pinned: (files, spec). `files` is the list of (path, key) to write,
	the first key at <root_dir>/keys/core.pub, the n-th at keys/core-<n>.pub.
	`spec` is the 'core_public_keys' value of the config, or None to leave it
	unset: a single key at keys/core.pub is the default pin of Periphery 2.4
	and later, which a Core key rotation updates where it is. `explicit`
	(Periphery before 2.4, which has no default pin) names the file anyway.
	Several entries name every file, 'file:' specs as given.
	"""
	files = []
	specs = []
	for kind, value in entries:
		if kind == "file":
			specs.append(value)
			continue
		name = "core.pub" if not files else f"core-{len(files) + 1}.pub"
		path = f"{root_dir}/keys/{name}"
		files.append((path, value))
		specs.append(f"file:{path}")
	if not specs:
		return files, None
	if len(specs) == 1 and files and not explicit:
		return files, None
	return files, ", ".join(specs)

def config_root_directory(config):
	"""The top-level 'root_directory' of an existing config's text, or None
	when it sets none (Periphery's default then is the installer's) or one
	this can't read (a single line string only)."""
	for line in config.split("\n"):
		stripped = line.strip()
		if stripped.startswith("["):
			return None
		if not stripped.startswith("root_directory"):
			continue
		key, _, value = stripped.partition("=")
		if key.strip() != "root_directory":
			continue
		value = value.split(" #")[0].strip()
		try:
			if value.startswith('"') and not value.startswith('"""'):
				return json.loads(value)
		except ValueError:
			return None
		if value.startswith("'") and not value.startswith("'''") and value.endswith("'") and len(value) > 1:
			return value[1:-1]
		return None
	return None

def key_file_conflict(path, contents, key):
	"""
	Why the existing file at `path` (holding `contents`) can't be the pin of
	`key`, or None when it pins that key already. The installer never writes
	over it: it may be the key Core rotated to since.
	"""
	pinned = pinned_core_key(contents)
	if pinned == key:
		return None
	if pinned is None:
		return f"{path} exists, and holds no Core public key. Remove it to pin the given key there."
	return (
		f"{path} pins another Core public key ({pinned}), eg. one Core rotated to since."
		" Leave '--core-public-keys' out to keep it, or remove the file to pin the given key."
	)

def set_core_public_keys(config, spec):
	"""
	The config text `config` with its 'core_public_keys' set to `spec`, or
	unset (commented out) for None, for a re-run given '--core-public-keys':
	(new config, the line replaced or None). Only a top-level single line
	setting is replaced; one which goes on over several lines is a
	ValueError (to edit by hand). Without a setting, the template's commented
	'# core_public_keys =' line takes it, else it goes before the first table.
	"""
	lines = config.split("\n")
	first_table = next(
		(i for i, line in enumerate(lines) if line.strip().startswith("[")),
		len(lines),
	)
	set_at = [
		i for i in range(first_table)
		if lines[i].strip().startswith("core_public_keys") and lines[i].strip()[len("core_public_keys"):].lstrip().startswith("=")
	]
	if len(set_at) > 1:
		raise ValueError("'core_public_keys' is set more than once in the config: edit it by hand.")
	new_line = None if spec is None else f"core_public_keys = {toml_string(spec)}"
	if set_at:
		i = set_at[0]
		old = lines[i]
		value = old.split("=", 1)[1].strip()
		single_line = (
			(value.startswith('"') and not value.startswith('"""') and value.count('"') >= 2)
			or (value.startswith("'") and not value.startswith("'''") and value.count("'") >= 2)
			or (value.startswith("[") and "]" in value)
		)
		if not single_line:
			raise ValueError("'core_public_keys' goes on over several lines in the config: edit it by hand.")
		if new_line == old.strip():
			return config, None
		lines[i] = new_line if new_line is not None else f"# {old.strip()}"
		return "\n".join(lines), old.strip()
	if new_line is None:
		return config, None
	template = next(
		(i for i in range(first_table) if lines[i].startswith("# core_public_keys =")),
		None,
	)
	if template is not None:
		lines[template] = new_line
	else:
		lines.insert(first_table, new_line)
	return "\n".join(lines), None

def map_config_line(args, home_dir, line):
	## Handle root directory
	if line.startswith("root_directory ="):
		if args.root_directory != None:
			return f'root_directory = {toml_string(args.root_directory)}'
		if args.user:
			return f'root_directory = {toml_string(f"{home_dir}/komodo")}'
	## Handle core_address
	if line.startswith("# core_address =") and args.core_address != None:
		return f'core_address = {toml_string(args.core_address)}'
	## Handle connect_as
	if line.startswith("# connect_as ="):
		return f'connect_as = {toml_string(args.connect_as)}'
	## Handle onboarding key
	if line.startswith("# onboarding_key =") and args.onboarding_key != None:
		return f'onboarding_key = {toml_string(args.onboarding_key)}'
	## Handle core public keys: set only when the keys are not the default
	## file pin (see core_pin_plan).
	if line.startswith("# core_public_keys =") and args.core_public_keys_spec:
		return f'core_public_keys = {toml_string(args.core_public_keys_spec)}'
	return line

def write_config(args, home_dir, config_dir):
	"""
	Writes a new config file, readable by its owner only: it can hold the
	onboarding key, and later other secrets. Returns whether it wrote one.
	"""
	config_file = f'{config_dir}/periphery.config.toml'

	# early return if config file already exists
	if os.path.isfile(config_file):
		print(f'Config at {config_file} already exists, skipping...')
		# Config files written by earlier versions of this script are world readable.
		if os.stat(config_file).st_mode & 0o077:
			print(f'making {config_file} readable by its owner only')
			try:
				os.chmod(config_file, 0o600)
			except OSError as e:
				print(f'WARN: Failed to change the permissions of {config_file}: {e}')
		return False

	print(f'creating config at {config_file}')

	# ensure config dir exists
	if not os.path.isdir(config_dir):
		os.makedirs(config_dir)

	with urllib.request.urlopen(args.config_url) as res:
		template = res.read().decode("utf-8").split("\n")
	lines = [map_config_line(args, home_dir, line) for line in template]
	config = "\n".join(lines)

	# Created owner only, before anything is written to it.
	fd = os.open(config_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
	with open(fd, "w", encoding="utf-8", newline="\n") as f:
		f.write(config)

	return True

def check_core_key_files(files):
	"""Stops (ValueError) before anything is installed when a Core public key
	file to write exists with another key (key_file_conflict)."""
	for path, key in files:
		if not os.path.lexists(path):
			continue
		try:
			contents = read_text_file(path)
		except (OSError, UnicodeDecodeError) as e:
			raise ValueError(f"{path} exists and can't be read ({e}): remove it to pin the given key there.") from None
		conflict = key_file_conflict(path, contents, key)
		if conflict:
			raise ValueError(conflict)

def write_core_key_files(files):
	"""Writes each Core public key file which isn't there yet, as PEM, readable
	by its owner only (as Periphery writes its key files), never over a file."""
	for path, key in files:
		if os.path.lexists(path):
			print(f'Core public key file {path} already pins this key, keeping it')
			continue
		os.makedirs(os.path.dirname(path), exist_ok=True)
		fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
		with open(fd, "w", encoding="ascii", newline="\n") as f:
			f.write(core_key_pem(key))
		print(f'pinned the Core public key {key} at {path}, a file Periphery updates when Core rotates its key')

def update_core_public_keys(config_file, spec):
	"""A re-run given '--core-public-keys' with an existing config: sets its
	'core_public_keys' to `spec` (or unsets it for the default file pin), and
	says what changed."""
	config = read_text_file(config_file)
	updated, replaced = set_core_public_keys(config, spec)
	if updated == config:
		print(f"'core_public_keys' of {config_file} unchanged")
		return
	# A new file renamed over the config, so an interrupted write never
	# leaves half a config. Owner only, as write_config creates it.
	new_file = f'{config_file}.new'
	if os.path.lexists(new_file):
		os.remove(new_file)
	fd = os.open(new_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
	with open(fd, "w", encoding="utf-8", newline="\n") as f:
		f.write(updated)
		f.flush()
		os.fsync(f.fileno())
	os.replace(new_file, config_file)
	if replaced is None:
		print(f"set 'core_public_keys' in {config_file}: {spec}")
	elif spec is None:
		print(
			f"commented out '{replaced}' in {config_file}: Periphery reads Core's public key from the file"
			" pinned above, which a Core key rotation updates (an inline value can't be updated)"
		)
	else:
		print(f"replaced '{replaced}' in {config_file} with: core_public_keys = {toml_string(spec)}")

def write_service_file(args, home_dir, bin_dir, config_dir, service_dir):
	service_file = f'{service_dir}/periphery.service'

	if args.force_service_file:
		print("forcing service file recreation")

	# early return is service file already exists
	if os.path.isfile(service_file):
		if args.force_service_file:
			print("deleting existing service file")
			os.remove(service_file)
		else:
			print(f'service file already exists at {service_file}, skipping...')
			return

	print(f'creating service file at {service_file}')

	# ensure service_dir exists
	if not os.path.isdir(service_dir):
		os.makedirs(service_dir)

	with open(service_file, "x") as f:
		f.write((
			"[Unit]\n"
			"Description=Agent to connect with Komodo Core\n"
			"\n"
			"[Service]\n"
			f'Environment="HOME={home_dir}"\n'
			f'ExecStart=/bin/sh -lc "{bin_dir}/periphery --config-path {config_dir}/periphery.config.toml"\n'
			"Restart=on-failure\n"
			"TimeoutStartSec=0\n"
			"\n"
			"[Install]\n"
			"WantedBy=default.target"
		))

	systemctl(args, "daemon-reload")

def uses_systemd():
	# First check if systemctl is an available command, then check if systemd is the init system
	return shutil.which("systemctl") is not None and os.path.exists("/run/systemd/system/")

def main():
	args = parse_args()

	# Before anything is installed. The key itself is never printed.
	try:
		args.onboarding_key = resolve_onboarding_key(
			args.onboarding_key,
			args.onboarding_key_file,
			os.environ.get(ONBOARDING_KEY_ENV),
			read_text_file,
		)
	except ValueError as e:
		print(f"ERROR: {e}")
		sys.exit(1)
	try:
		core_pins = parse_core_public_keys(args.core_public_keys)
	except ValueError as e:
		print(f"ERROR: {e}")
		sys.exit(1)

	print("=====================")
	print(" PERIPHERY INSTALLER ")
	print("=====================")

	if not uses_systemd():
		print("This installer requires systemd and systemd wasn't found. Exiting")
		sys.exit(1)

	# Only asks GitHub for the latest version when none is given.
	if args.version is None:
		args.version = latest_version()

	[home_dir, bin_dir, config_dir, service_dir] = load_paths(args)
	config_file = f'{config_dir}/periphery.config.toml'

	# The Core public key files go where Periphery looks for them: under the
	# root directory of the config it runs with, which a re-run keeps.
	pin_root = root_directory(args, home_dir)
	existing_config = None
	if core_pins and os.path.isfile(config_file):
		try:
			existing_config = read_text_file(config_file)
		except (OSError, UnicodeDecodeError) as e:
			print(f"ERROR: Failed to read {config_file}: {e}")
			sys.exit(1)
		pin_root = config_root_directory(existing_config) or pin_root
	# Periphery before 2.4 has no default Core public key file: it is named.
	core_key_files, args.core_public_keys_spec = core_pin_plan(
		core_pins,
		pin_root,
		not pins_first_core(args.version),
	)
	# Before anything is installed: the key files, and the edit of an
	# existing config.
	try:
		check_core_key_files(core_key_files)
		if existing_config is not None:
			set_core_public_keys(existing_config, args.core_public_keys_spec)
	except ValueError as e:
		print(f"ERROR: {e}")
		sys.exit(1)

	print(f'version: {args.version}')
	print(f'core address: {args.core_address}')
	if args.core_public_keys:
		print(f'core public keys: {args.core_public_keys}')

	print(f'connect as: {args.connect_as}')
	print(f'user install: {args.user}')
	print(f'home dir: {home_dir}')
	print(f'bin dir: {bin_dir}')
	print(f'config dir: {config_dir}')
	print(f'service file dir: {service_dir}')

	download_binary(args, bin_dir)
	new_config = write_config(args, home_dir, config_dir)
	write_core_key_files(core_key_files)
	if not new_config and core_pins:
		try:
			update_core_public_keys(config_file, args.core_public_keys_spec)
		except ValueError as e:
			print(f"ERROR: {e}")
			sys.exit(1)
	write_service_file(args, home_dir, bin_dir, config_dir, service_dir)

	user = ""
	if args.user:
		user = " --user"

	if new_config and args.core_address is None and not args.core_public_keys:
		if pins_first_core(args.version):
			print(
				"\nNote. Periphery accepts inbound connections (no '--core-address'), and no '--core-public-keys' were given."
				"\nIt trusts the first Core which connects, and pins that Core's public key at"
				f"\n{root_directory(args, home_dir)}/keys/core.pub. Until then, anyone who can reach port 8120 could connect first."
				"\nLet only Core reach the port until it has connected, or pin Core's public key (Komodo Settings page)"
				"\nup front: run this installer again with '--core-public-keys=<key>', which writes it there."
			)
		else:
			print(
				f"\nWARNING. Periphery {args.version} accepts inbound connections (no '--core-address') from any Core,"
				"\nas no '--core-public-keys' were given. Run this installer again with '--core-public-keys=<key>'"
				"\n(Core's public key is on the Komodo Settings page) to pin it."
			)

	if new_config and args.onboarding_key:
		print(
			f"\nNote. Once the Server shows up in Komodo, remove 'onboarding_key' from {config_file}."
			"\nIt isn't needed anymore, and it can onboard more Servers."
		)

	# Restarting Periphery ends its terminals, including one this installer may run in,
	# so everything else is done before.
	print("\nStarting Periphery...")
	try:
		systemctl(args, "restart", "periphery")
	except subprocess.CalledProcessError:
		print(f'Failed to start Periphery. Check "systemctl{user} status periphery" and "journalctl{user} -u periphery".')
		sys.exit(1)

	print("Finished Periphery setup.\n")
	print(f'Note. Use "systemctl{user} status periphery" to make sure Periphery is running')
	print(f'Note. Use "systemctl{user} enable periphery" to have Periphery start on system boot')
	if args.user:
		print(f'Note. Use "sudo loginctl enable-linger $USER" to make sure Periphery keeps runnning after user logs out')

main()
