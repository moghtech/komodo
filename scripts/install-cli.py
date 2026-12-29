import argparse
import sys
import os
import platform
import json
import subprocess
import urllib.request

def parse_args():
	p = argparse.ArgumentParser(
		prog="setup-km",
		description="Install the Komodo CLI",
		formatter_class=argparse.ArgumentDefaultsHelpFormatter,
	)

	p.add_argument(
		"--version", "-v",
		help="Install a specific version, like 'v2.0.0'. If not given, installs the latest release."
	)

	p.add_argument(
		"--user", "-u",
		action="store_true",
		help="Install km to ~/.local/bin for the current user, instead of /usr/local/bin"
	)

	p.add_argument(
		"--binary-url",
		default="https://github.com/moghtech/komodo/releases/download",
		help="Use alternate binary source"
	)

	return p.parse_args()

def latest_version():
	try:
		with urllib.request.urlopen("https://api.github.com/repos/moghtech/komodo/releases/latest") as res:
			return json.load(res)["tag_name"]
	except Exception as e:
		raise RuntimeError(
			f"Failed to get the latest Komodo version from the GitHub API ({e})."
			"\nPass the version to install with '--version', like '--version=v2.0.0'."
		)

def load_bin_dir(args):
	home_dir = os.environ['HOME']
	if args.user:
		return f'{home_dir}/.local/bin'
	else:
		return "/usr/local/bin"

def download_binary(args, bin_dir):
	# ensure bin_dir exists
	if not os.path.isdir(bin_dir):
		os.makedirs(bin_dir)

	km_bin = "km-x86_64"
	arch = platform.machine().lower()
	if arch == "aarch64" or arch == "arm64":
		print("aarch64 detected")
		km_bin = "km-aarch64"
	else:
		print("using x86_64 binary")

	url = f'{args.binary_url}/{args.version}/{km_bin}'
	bin_path = f'{bin_dir}/km'
	# Download next to the installed binary, and only replace it
	# once the new one is complete and runs.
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

		os.replace(download_path, bin_path)
	finally:
		if os.path.exists(download_path):
			os.remove(download_path)

def main():
	args = parse_args()

	print("======================")
	print(" KOMODO CLI INSTALLER ")
	print("======================")

	# Only asks GitHub for the latest version when none is given.
	if args.version is None:
		args.version = latest_version()

	bin_dir = load_bin_dir(args)

	print(f'version: {args.version}')
	print(f'user install: {args.user}')
	print(f'bin dir: {bin_dir}')

	download_binary(args, bin_dir)

	print("Finished komodo-cli setup. Try running 'km --help'.\n")

main()
