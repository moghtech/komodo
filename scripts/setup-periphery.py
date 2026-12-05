import argparse
import base64
import sys
import os
import pwd
import shlex
import shutil
import stat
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
			"A key given as '<key>.<fingerprint>' (as Core 2.4 and later shows it) also pins Core's post-quantum key, "
			"in keys/core.pq: Core has to prove both from its first login. "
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

def read_owned_file(path):
	"""The text of a file with its (uid, gid, mode), both of the same open
	file: what one file holds never goes to the owner of another."""
	with open(path, encoding="utf-8") as f:
		info = os.fstat(f.fileno())
		return f.read(), (info.st_uid, info.st_gid, stat.S_IMODE(info.st_mode))

def create_file(path, text, owner):
	"""Creates a file, never over one which exists. `owner` is its (uid, gid,
	mode), in place before anything is written to it."""
	uid, gid, mode = owner
	fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
	with open(fd, "w", encoding="utf-8", newline="\n") as f:
		# Only root can give a file to another user.
		if os.geteuid() == 0:
			os.fchown(fd, uid, gid)
		os.fchmod(fd, mode)
		f.write(text)
		f.flush()
		os.fsync(fd)

def replace_file(path, text, owner):
	"""Renames a new file over the one at `path`, so an interrupted write
	never leaves half a file."""
	new_file = f"{path}.new"
	if os.path.lexists(new_file):
		os.remove(new_file)
	create_file(new_file, text, owner)
	os.replace(new_file, path)

def make_directory(path, owner):
	"""Creates a directory Periphery writes to, with the missing ones above
	it. They belong to the user Periphery runs as, as its files do."""
	missing = []
	directory = os.path.abspath(path)
	while not os.path.isdir(directory):
		missing.append(directory)
		directory = os.path.dirname(directory)
	os.makedirs(path, exist_ok=True)
	if os.geteuid() == 0:
		for directory in missing:
			os.chown(directory, owner[0], owner[1], follow_symlinks=False)

def latest_version():
	try:
		with urllib.request.urlopen("https://api.github.com/repos/moghtech/komodo/releases/latest") as res:
			return json.load(res)["tag_name"]
	except Exception as e:
		raise RuntimeError(
			f"Failed to get the latest Komodo version from the GitHub API ({e})."
			"\nPass the version to install with '--version', like '--version=v2.0.0'."
		)

def at_least_v2_4(version):
	"""Whether this Periphery version is 2.4.0 or later: those have post-quantum
	keys, and pin the key of the first Core which connects when no Core public
	keys are configured. Assumes so for a version it can't read."""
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

def new_file_owner(args):
	"""
	The (uid, gid, mode) of the files this installer creates for Periphery:
	only the user Periphery runs as can read them. That is who runs the
	installer, or the 'User=' the operator set in the systemd service.
	"""
	uid = os.geteuid()
	if not args.user:
		show = subprocess.run(
			["systemctl", "show", "--property=User", "periphery"],
			stdout=subprocess.PIPE,
			universal_newlines=True,
		)
		user = show.stdout.strip()[len("User="):]
		try:
			uid = pwd.getpwnam(user).pw_uid
		except KeyError:
			# No 'User=', or one given as a number.
			uid = int(user) if user.isdigit() else uid
	return uid, -1, 0o600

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

# The SHA-256 of nothing, as base64: what a fingerprint recipe gives when
# the command before the digest failed. Never the fingerprint of a key.
SHA256_OF_NOTHING = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="

def split_core_public_key(entry):
	"""
	A Core public key as the Komodo Settings page shows it: the X25519 key
	(base64 SPKI DER), which Core 2.4 and later follows with a '.' and the
	fingerprint of its post-quantum (ML-DSA-65) key (the base64 SHA-256 of
	that public key). Gives (key, fingerprint) in their canonical form, the
	fingerprint None when the entry has none. ValueError for what is
	neither form.
	"""
	key, dot, fingerprint = entry.partition(".")
	der = base64.b64decode(key, validate=True)
	if len(der) != len(X25519_SPKI_PREFIX) + 32 or not der.startswith(X25519_SPKI_PREFIX):
		raise ValueError("not an X25519 public key")
	key = base64.b64encode(der).decode("ascii")
	if not dot:
		return key, None
	digest = base64.b64decode(fingerprint, validate=True)
	fingerprint = base64.b64encode(digest).decode("ascii")
	if len(digest) != 32 or fingerprint == SHA256_OF_NOTHING:
		raise ValueError("not the fingerprint of a post-quantum key")
	return key, fingerprint

def parse_core_public_keys(value):
	"""
	The entries of '--core-public-keys' (comma separated, as Periphery
	reads 'core_public_keys'): ("file", spec) for a 'file:' spec, kept as
	given, and ("key", key) for a key, in its canonical form: base64 SPKI
	DER, followed by '.<fingerprint>' when it was given with the
	fingerprint of Core's post-quantum key (split_core_public_key).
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
			key, fingerprint = split_core_public_key(entry)
		except ValueError:
			raise ValueError(
				f"'{entry}' in --core-public-keys is neither a Core public key (base64, as on the Komodo Settings page)"
				" nor a 'file:/path/to/core.pub'."
			) from None
		entries.append(("key", key if fingerprint is None else f"{key}.{fingerprint}"))
	return entries

def core_key_pem(key):
	"""A public key (base64 SPKI DER) as PEM, as Periphery writes its Core
	public key file itself (mogh_pki: 64 characters a line)."""
	lines = [key[i:i + 64] for i in range(0, len(key), 64)]
	return "-----BEGIN PUBLIC KEY-----\n" + "\n".join(lines) + "\n-----END PUBLIC KEY-----\n"

def pinned_core_key(contents):
	"""
	The key a Core public key file holds, as Periphery reads it: PEM or base64
	SPKI DER, which a '.' and the fingerprint of Core's post-quantum key may
	follow (as the Komodo Settings page shows Core's key). Gives
	(key, fingerprint), the fingerprint None without one, or None when the
	file holds no key.
	"""
	text, dot, fingerprint = contents.strip().rpartition(".")
	if not dot:
		text, fingerprint = fingerprint, None
	elif not is_post_quantum_fingerprint(fingerprint):
		return None
	lines = text.strip().splitlines()
	# As PEM, the key is the one line between the two which frame it.
	if len(lines) == 3 and lines[0].startswith("-----BEGIN") and lines[2].startswith("-----END"):
		lines = lines[1:2]
	if len(lines) != 1 or not is_core_public_key(lines[0]):
		return None
	return lines[0], fingerprint

def core_pin_plan(entries, root_dir, explicit):
	"""
	How the Core public keys of '--core-public-keys' (parse_core_public_keys)
	are pinned: (files, spec). `files` is the list of (path, key) to write
	(the key as given, also with its fingerprint), the first key at
	<root_dir>/keys/core.pub, the n-th at keys/core-<n>.pub.
	`spec` is the 'core_public_keys' value of the config, or None to leave it
	unset: a single key at keys/core.pub is the default pin of Periphery 2.4
	and later, which a Core key rotation updates where it is. `explicit`
	(Periphery before 2.4, which has no default pin) names the file anyway.
	Several entries name every file, 'file:' specs as given.
	A file holds the X25519 key alone, as every Periphery version reads it:
	the fingerprint a key was given with goes to the file of post-quantum
	pins (post_quantum_pins).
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

# What Periphery starts its file of post-quantum pins with.
POST_QUANTUM_PINS_HEADER = (
	"# The post-quantum (ML-DSA-65) keys this Periphery pinned for the Core public keys it trusts,\n"
	"# as <public key>.<fingerprint>: a Core has to prove the one of its key when it logs in.\n"
	"# Written by Periphery. Remove a line to accept that Core without (then restart Periphery).\n"
)

def post_quantum_pins(entries):
	"""The keys of '--core-public-keys' (parse_core_public_keys) which were
	given with the fingerprint of Core's post-quantum key, each as
	'<key>.<fingerprint>'."""
	return [value for kind, value in entries if kind == "key" and "." in value]

def post_quantum_pins_file(root_dir):
	"""Where Periphery 2.4 and later keeps the post-quantum keys it requires
	of the Cores it trusts, a '<key>.<fingerprint>' on each line: beside the
	default Core public key file. It adds the one a Core proves first there
	itself, so a key given with its fingerprint is written there too. A
	Periphery before 2.4 doesn't read the file."""
	return f"{root_dir}/keys/core.pq"

# The fingerprint no key has (32 zero bytes), which Periphery writes for a
# line of its file of post-quantum pins whose fingerprint it couldn't read.
UNPROVABLE_FINGERPRINT = "A" * 43 + "="

# The characters of base64: a line of the file of post-quantum pins starts
# with a key when the run of these it starts with is one.
BASE64_CHARACTERS = frozenset("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=")

def canonical_base64(text):
	"""The bytes `text` is the base64 of, when it is their one canonical
	spelling (padded, no bits left over in the last character): the only one
	Periphery reads. None for anything else, also the other spellings of the
	same bytes which Python's decoder takes."""
	try:
		data = base64.b64decode(text, validate=True)
	except ValueError:
		return None
	return data if base64.b64encode(data).decode("ascii") == text else None

def is_core_public_key(text):
	"""Whether `text` is an X25519 public key as Periphery reads one in its
	file of post-quantum pins: base64 SPKI DER, in its canonical spelling."""
	der = canonical_base64(text)
	return der is not None and len(der) == len(X25519_SPKI_PREFIX) + 32 and der.startswith(X25519_SPKI_PREFIX)

def is_post_quantum_fingerprint(text):
	"""Whether `text` is the fingerprint of a post-quantum key as Periphery
	reads one: the base64 of 32 bytes in its canonical spelling (44
	characters), other than the SHA-256 of nothing."""
	digest = canonical_base64(text)
	return digest is not None and len(digest) == 32 and text != SHA256_OF_NOTHING

def post_quantum_pin_line(line):
	"""
	A line of the file of post-quantum pins, as Periphery reads it:
	- (key, fingerprint) for a pin, '<key>.<fingerprint>'.
	- (key, None) for a line which starts with a key, followed by something
	  which is no fingerprint. Periphery keeps that key pinned, to a
	  fingerprint no key has: no Core logs in with the key until the line is
	  corrected or removed.
	- None for a line which pins nothing: empty, a comment, a key alone, or
	  what starts with no key.
	"""
	line = line.strip()
	if not line or line.startswith("#"):
		return None
	key, dot, fingerprint = line.rpartition(".")
	if dot:
		key = key.strip()
		if is_core_public_key(key) and is_post_quantum_fingerprint(fingerprint):
			return key, fingerprint
	elif is_core_public_key(line):
		return None
	end = 0
	while end < len(line) and line[end] in BASE64_CHARACTERS:
		end += 1
	return (line[:end], None) if is_core_public_key(line[:end]) else None

def add_post_quantum_pins(path, contents, pins):
	"""
	The text of the file of post-quantum pins at `path` (holding `contents`,
	None when there is no file) with the `pins` it doesn't hold yet added,
	or None when it holds them all. The lines are read as Periphery reads
	them (post_quantum_pin_line): the first line of a key counts, and lines
	which pin nothing are skipped. The installer never replaces a line
	(Periphery recorded it of a Core it trusted), so these are a ValueError:
	- A file which pins another post-quantum key for one of the keys.
	- A line which starts with a key, followed by something which is no
	  fingerprint: Periphery accepts no Core with that key, so the file
	  never counts as holding its pin, and a pin added below the line
	  would not be read.
	"""
	pinned = {}
	for line in (contents or "").split("\n"):
		entry = post_quantum_pin_line(line)
		if entry is None:
			continue
		key, fingerprint = entry
		if key in pinned:
			continue
		if fingerprint is None:
			raise ValueError(
				f"The line '{line.strip()}' of {path} starts with a Core public key, but what follows is no fingerprint of a"
				" post-quantum key (the base64 of 32 bytes, 44 characters): Periphery accepts no Core with that public key"
				" while the line is there. Correct the line ('<public key>.<fingerprint>', as the Komodo Settings page shows"
				" Core's key) or remove it."
			)
		pinned[key] = fingerprint
	added = []
	for pin in pins:
		key, fingerprint = pin.split(".")
		if key not in pinned:
			pinned[key] = fingerprint
			added.append(pin)
		elif pinned[key] == fingerprint:
			continue
		elif pinned[key] == UNPROVABLE_FINGERPRINT:
			raise ValueError(
				f"{path} pins the Core public key {key} to the fingerprint no post-quantum key has ({UNPROVABLE_FINGERPRINT}):"
				" Periphery wrote it for a line whose fingerprint it couldn't read, and accepts no Core with that public key."
				" Remove that line to pin the given one."
			)
		else:
			raise ValueError(
				f"{path} pins another post-quantum key ({pinned[key]}) for the Core public key {key},"
				" eg. the one this Core proved at its first login. Give the key without the fingerprint to keep it,"
				" or remove that line to pin the given one."
			)
	if not added:
		return None
	updated = POST_QUANTUM_PINS_HEADER if contents is None else contents
	if updated and not updated.endswith("\n"):
		updated += "\n"
	return updated + "".join(f"{pin}\n" for pin in added)

def config_value(config, *names):
	"""The value of a top-level setting (under one of its `names`) as the text
	of an existing config has it, or None when the config doesn't set it."""
	for line in config.split("\n"):
		line = line.strip()
		if line.startswith("["):
			return None
		name, equals, value = line.partition("=")
		if equals and name.strip() in names:
			return value.split(" #")[0].strip()
	return None

def config_string(config, name):
	"""A top-level string setting of an existing config's text, or None when
	it sets none or one this can't read (a single line string only)."""
	value = config_value(config, name) or ""
	try:
		if value.startswith('"') and not value.startswith('"""'):
			return json.loads(value)
	except ValueError:
		return None
	if value.startswith("'") and not value.startswith("'''") and value.endswith("'") and len(value) > 1:
		return value[1:-1]
	return None

def accepts_any_core(config):
	"""Whether a Periphery before 2.4 accepts inbound connections from any Core
	with this config's text. It has no default Core public key file for them,
	so the Core an earlier Periphery 2.4 pinned there doesn't count."""
	def unset(*names):
		return config_value(config, *names) in (None, '""', "''", "[]")

	inbound = config_value(config, "server_enabled")
	if inbound is None:
		inbound = "true" if unset("core_address", "core_addresses") else "false"
	# With passkeys, it asks for one of them.
	return inbound == "true" and unset("core_public_key", "core_public_keys") and config_value(config, "passkeys") is None

# The algorithm of a post-quantum key (ML-DSA-65) as a private key file names
# it: the DER of its object identifier.
ML_DSA_65_OID = bytes.fromhex("0609608648016503040312")

def holds_post_quantum_key(path):
	"""Whether the private key file at `path` (PEM or base64 DER) holds a
	post-quantum key beside the X25519 key. No error of this names what is in
	the file: one which can't be read holds none."""
	try:
		with open(path, "rb") as f:
			body = b"".join(line for line in f.read().splitlines() if not line.startswith(b"-----"))
		return ML_DSA_65_OID in base64.b64decode(body)
	except (OSError, ValueError):
		return False

def check_private_key_file(config, root_dir, version):
	"""Stops (ValueError) before a Periphery before 2.4 is installed which
	can't read the private key file it has with this `config`: Periphery 2.4
	adds a post-quantum key to the file, and one before doesn't start then."""
	spec = config_string(config, "private_key") or f"file:{root_dir}/keys/periphery.key"
	path = spec[len("file:"):].strip()
	if not spec.startswith("file:") or not holds_post_quantum_key(path):
		return
	key_file, plain = shlex.quote(path), shlex.quote(f"{path}.plain")
	raise ValueError(
		f"Periphery {version} can't read the private key file {path}: Periphery 2.4 added a post-quantum key to it."
		" Write the file again without that key (the public key stays the same), then run this installer again:"
		f"\nopenssl pkey -in {key_file} -out {plain} && cp {plain} {key_file} && rm {plain}"
		"\nThe other steps of a downgrade: https://komo.do/docs/releases/v2.4.0#downgrading"
	)

def key_file_conflict(path, contents, given, reads_fingerprint):
	"""
	Why the existing file at `path` (holding `contents`) can't be the pin of
	the `given` key ('<key>', or '<key>.<fingerprint>'), or None when it pins
	that key already. The installer never writes over it: it may be the key
	Core rotated to since. `reads_fingerprint` says whether the Periphery to
	install reads a fingerprint in the file (2.4 and later).
	"""
	pinned = pinned_core_key(contents)
	if pinned is None:
		return f"{path} exists, and holds no Core public key Periphery can read. Remove it to pin the given key there."
	key, fingerprint = pinned
	given_key, _, given_fingerprint = given.partition(".")
	if key != given_key:
		return (
			f"{path} pins another Core public key ({key}), eg. one Core rotated to since."
			" Leave '--core-public-keys' out to keep it, or remove the file to pin the given key."
		)
	if fingerprint is not None and not reads_fingerprint:
		return (
			f"{path} holds the fingerprint of Core's post-quantum key behind Core's public key,"
			" which a Periphery before 2.4 can't read. Remove the '.' and the fingerprint there."
		)
	if given_fingerprint and fingerprint not in (None, given_fingerprint):
		return (
			f"{path} pins another post-quantum key ({fingerprint}) for the Core public key {key}."
			" Give the key without the fingerprint to keep it, or remove the file to pin the given one."
		)
	return None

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

def write_config(args, home_dir, config_dir, owner):
	"""
	Writes a new config file for the `owner` of new files (new_file_owner): it
	can hold the onboarding key, and later other secrets. Returns whether it
	wrote one.
	"""
	config_file = f'{config_dir}/periphery.config.toml'

	# early return if config file already exists
	if os.path.isfile(config_file):
		print(f'Config at {config_file} already exists, skipping...')
		# Config files written by earlier versions of this script are world readable.
		info = os.stat(config_file)
		if owner[0] not in (0, info.st_uid):
			# Periphery runs as neither root nor the owner of the file: it reads
			# it through the group, or as every user can, and needs that to start.
			if info.st_mode & 0o004:
				print(
					f"WARN: Every user can read {config_file}, and it can hold secrets. It is left so, as Periphery runs as"
					" another user than its owner: give it to that user with 'chown', then make it readable by its owner only"
					" with 'chmod 600'."
				)
		elif info.st_mode & 0o077:
			print(f'making {config_file} readable by its owner only')
			try:
				os.chmod(config_file, 0o600)
			except OSError as e:
				print(f'WARN: Failed to change the permissions of {config_file}: {e}')
		return False

	print(f'creating config at {config_file}')

	make_directory(config_dir, owner)

	with urllib.request.urlopen(args.config_url) as res:
		template = res.read().decode("utf-8").split("\n")
	lines = [map_config_line(args, home_dir, line) for line in template]
	create_file(config_file, "\n".join(lines), owner)

	return True

def check_core_key_files(files, reads_fingerprint):
	"""Stops (ValueError) before anything is installed when a Core public key
	file to write exists and doesn't pin the key (key_file_conflict)."""
	for path, key in files:
		if not os.path.lexists(path):
			continue
		try:
			contents = read_text_file(path)
		except (OSError, UnicodeDecodeError) as e:
			raise ValueError(f"{path} exists and can't be read ({e}): remove it to pin the given key there.") from None
		conflict = key_file_conflict(path, contents, key, reads_fingerprint)
		if conflict:
			raise ValueError(conflict)

def write_core_key_files(files, owner):
	"""Writes each Core public key file which isn't there yet, as PEM, for the
	`owner` of new files (new_file_owner), never over a file. It holds the
	X25519 key alone (core_pin_plan)."""
	for path, given in files:
		key = given.partition(".")[0]
		if os.path.lexists(path):
			print(f'Core public key file {path} already pins this key, keeping it')
			continue
		make_directory(os.path.dirname(path), owner)
		create_file(path, core_key_pem(key), owner)
		print(f'pinned the Core public key {key} at {path}, a file Periphery updates when Core rotates its key')

def read_post_quantum_pins(path):
	"""The text of the file of post-quantum pins with its owner
	(read_owned_file), both None when there is none. ValueError for one which
	can't be read."""
	if not os.path.lexists(path):
		return None, None
	try:
		return read_owned_file(path)
	except (OSError, UnicodeDecodeError) as e:
		raise ValueError(
			f"{path} exists and can't be read ({e}): fix or remove it to pin the given post-quantum key there."
		) from None

def write_post_quantum_pins(path, pins, checked, owner):
	"""Adds the post-quantum `pins` (post_quantum_pins) which the file at
	`path` doesn't hold yet (add_post_quantum_pins). The file keeps its owner
	and mode, a new one is for the `owner` of new files (new_file_owner).
	`checked` says whether the installed Periphery checks them (2.4 and
	later)."""
	if not pins:
		return
	contents, existing_owner = read_post_quantum_pins(path)
	updated = add_post_quantum_pins(path, contents, pins)
	if updated is None:
		print(f"{path} already pins the post-quantum key given with the Core public key, keeping it")
		return
	make_directory(os.path.dirname(path), owner)
	replace_file(path, updated, existing_owner or owner)
	print(f"pinned the post-quantum key given with the Core public key at {path}: Core has to prove both from its first login")
	if not checked:
		print("Note. A Periphery before 2.4 doesn't check the post-quantum key: it is required once Periphery is updated.")

def update_core_public_keys(config_file, spec):
	"""A re-run given '--core-public-keys' with an existing config: sets its
	'core_public_keys' to `spec` (or unsets it for the default file pin), and
	says what changed. The config keeps its owner and mode."""
	config, owner = read_owned_file(config_file)
	updated, replaced = set_core_public_keys(config, spec)
	if updated == config:
		print(f"'core_public_keys' of {config_file} unchanged")
		return
	replace_file(config_file, updated, owner)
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
	v2_4 = at_least_v2_4(args.version)

	[home_dir, bin_dir, config_dir, service_dir] = load_paths(args)
	config_file = f'{config_dir}/periphery.config.toml'

	# The Core public key files go where Periphery looks for them: under the
	# root directory of the config it runs with, which a re-run keeps.
	pin_root = root_directory(args, home_dir)
	existing_config = None
	if (core_pins or not v2_4) and os.path.isfile(config_file):
		try:
			existing_config = read_text_file(config_file)
		except (OSError, UnicodeDecodeError) as e:
			print(f"ERROR: Failed to read {config_file}: {e}")
			sys.exit(1)
		pin_root = config_string(existing_config, "root_directory") or pin_root
	# Periphery before 2.4 has no default Core public key file: it is named.
	core_key_files, args.core_public_keys_spec = core_pin_plan(
		core_pins,
		pin_root,
		not v2_4,
	)
	# Before anything is installed: the key files, and the edit of an
	# existing config.
	core_post_quantum_pins = post_quantum_pins(core_pins)
	core_post_quantum_file = post_quantum_pins_file(pin_root)
	try:
		if not v2_4:
			check_private_key_file(existing_config or "", pin_root, args.version)
		check_core_key_files(core_key_files, v2_4)
		if core_post_quantum_pins:
			add_post_quantum_pins(
				core_post_quantum_file,
				read_post_quantum_pins(core_post_quantum_file)[0],
				core_post_quantum_pins,
			)
		if core_pins and existing_config is not None:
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
	owner = new_file_owner(args)
	new_config = write_config(args, home_dir, config_dir, owner)
	write_core_key_files(core_key_files, owner)
	try:
		write_post_quantum_pins(
			core_post_quantum_file,
			core_post_quantum_pins,
			v2_4,
			owner,
		)
	except ValueError as e:
		print(f"ERROR: {e}")
		sys.exit(1)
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

	if v2_4:
		if new_config and args.core_address is None and not args.core_public_keys:
			print(
				"\nNote. Periphery accepts inbound connections (no '--core-address'), and no '--core-public-keys' were given."
				"\nIt trusts the first Core which connects, and pins that Core's public key at"
				f"\n{root_directory(args, home_dir)}/keys/core.pub. Until then, anyone who can reach port 8120 could connect first."
				"\nLet only Core reach the port until it has connected, or pin Core's public key (Komodo Settings page)"
				"\nup front: run this installer again with '--core-public-keys=<key>', which writes it there."
			)
	elif accepts_any_core(read_text_file(config_file)):
		print(
			f"\nWARNING. Periphery {args.version} accepts inbound connections from any Core, as 'core_public_keys' isn't set"
			f"\nin {config_file}. Run this installer again with '--core-public-keys=<key>'"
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
