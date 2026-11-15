import argparse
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
			"Without them, Periphery trusts the first Core which connects, and pins its key."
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
	## Handle core public keys
	if line.startswith("# core_public_keys =") and args.core_public_keys:
		return f'core_public_keys = {toml_string(args.core_public_keys)}'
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
				"\nLet only Core reach the port until it has connected, or put Core's public key (Komodo Settings page)"
				f"\nin 'core_public_keys' in {config_file}, and restart Periphery."
			)
		else:
			print(
				f"\nWARNING. Periphery {args.version} accepts inbound connections (no '--core-address') from any Core,"
				"\nas no '--core-public-keys' were given. Put Core's public key (Komodo Settings page)"
				f"\nin 'core_public_keys' in {config_file}, and restart Periphery."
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
