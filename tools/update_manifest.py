"""Signs the installer of a release, then writes and checks latest.json, the file installed copies
of Hangar Drive poll for updates.

The app looks only at the public GitHub release (tauri.conf.json `plugins.updater.endpoints`,
`.../releases/latest/download/latest.json`) and installs an update only when its minisign
signature verifies against `plugins.updater.pubkey` and names the announced version
(`requireSignedVersion`). This script refuses to write that file unless every signature verifies
the way the installed app checks it.

Release steps (the owner's release machine; docs/wiki/pages/decisions/0002-version-scheme.md,
section "Signed updates"):

0. Everything below runs in a fresh clone of the tested tag outside of every Hangar Drive sync
   root, with its own `pnpm install --frozen-lockfile` and its own `target`. A synced working copy
   shares node_modules and target with every device of the account without git seeing them, so
   one device could swap the Tauri CLI that gets the key or the verifier that checks its output.
   Every step, --hash included, refuses to run when the repository, a folder above it, the
   release folder (--folder) or the signing key lies in a folder that holds `.hangar-drive`.
1. `pnpm tauri build` builds the installer. The build never gets the updater key:
   `bundle.createUpdaterArtifacts` stays off and no TAURI_SIGNING_PRIVATE_KEY* variable is set,
   so no build script or dependency can read it.
2. The installer is copied into the release folder under its release name, without spaces, as
   GitHub stores assets: `Hangar.Drive_X.Y.Z_x64-setup.exe`. Right then

       py -3 tools/update_manifest.py --hash --folder <folder>

   prints its SHA-256. Every later step takes it as `--expect-sha256` and stops when the file
   no longer has it.
3. Signing is a step of its own, the only process that gets the key:

       py -3 tools/update_manifest.py --sign --version 0.3.0 --tag v0.3.0 \\
           --folder <folder> --expect-sha256 <hash>

   First it builds the verifier (`cargo build --locked --offline --message-format=json --example
   verify_update_sig`, without any key in its environment), takes its path from Cargo's own
   report (so CARGO_TARGET_DIR cannot send the check to another file) and notes its SHA-256;
   nothing compiles after the key was used. It asks for the key's password on the terminal (never
   from the environment: it refuses to sign while TAURI_SIGNING_PRIVATE_KEY_PASSWORD is set in
   the shell, since a password there reached every program started from it) and runs
   `tauri signer sign --app-version <version> <installer>` through node.exe and the CLI's
   tauri.js directly (never the pnpm.cmd shim, so no argument passes cmd.exe). The child gets the
   key's content and the password through its own, reduced environment only, without NODE_OPTIONS
   or other Node settings. The key file is %USERPROFILE%\\.tauri\\hangar-drive.key, or
   HANGAR_DRIVE_SIGNING_KEY. The installer's hash must hold before and after the signer, the new
   signature's key id must be the one tauri.conf.json trusts, and the verifier checks it at once.
4. The same call without --sign writes latest.json: it builds the verifier again, verifies the
   signature text that latest.json gets (not the `.sig` file as it lies) and only then writes
   `<folder>/latest.json`. `--check` verifies a written file against the installer and the
   signature again, before the upload and once more on the downloaded copy.
5. Upload latest.json as the last file of the release: until it is there, `releases/latest`
   never announces a version whose installer is missing. The `.sig` file is not needed on the
   release page; its text is inside latest.json.

Linux and macOS ship no bundles yet. When they do, the sister app's way applies: CI builds the
bundles unsigned as a workflow artifact, the key never reaches CI, the release machine downloads
them (`gh run download`), signs the AppImage locally as in step 3 and adds it to latest.json as
`linux-x86_64-appimage` (tauri-plugin-updater 2.14.1 looks for `linux-x86_64-<bundle type>`
first), the macOS archives as `darwin-aarch64` and `darwin-x86_64`.

Run from the repository root:
    py -3 tools/update_manifest.py --hash --folder DIR
    py -3 tools/update_manifest.py --sign --version X.Y.Z --tag vX.Y.Z --folder DIR --expect-sha256 H
    py -3 tools/update_manifest.py --version X.Y.Z --tag vX.Y.Z --folder DIR --expect-sha256 H
    py -3 tools/update_manifest.py --check --version X.Y.Z --tag vX.Y.Z --folder DIR --expect-sha256 H
"""

from __future__ import annotations

import argparse
import base64
import binascii
import datetime
import getpass
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

# The tools run from a synced working copy: no bytecode there (it would reach every device).
sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import safe_exec  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
TAURI_CONF = ROOT / "src-tauri" / "tauri.conf.json"
APP_MANIFEST = ROOT / "src-tauri" / "Cargo.toml"
CHANGELOG = ROOT / "src" / "changelog.json"
TAURI_CLI = Path("node_modules", "@tauri-apps", "cli", "tauri.js")
TAURI_JS = ROOT / TAURI_CLI
# The folder Hangar Drive reserves in every sync root it syncs.
SYNC_MARKER = ".hangar-drive"
MANIFEST_NAME = "latest.json"
VERIFIER_NAME = "verify_update_sig"
# Only the Windows installer ships so far; macOS and Linux get their keys once they do.
WINDOWS_PLATFORM = "windows-x86_64"
WINDOWS_INSTALLER = re.compile(r"^[A-Za-z0-9._-]+_x64-setup\.exe$")
NUMBER = r"(?:0|[1-9]\d*)"
VERSION = re.compile(rf"^({NUMBER}\.{NUMBER}\.{NUMBER})(\+{NUMBER})?$")
TAG = re.compile(rf"^v{NUMBER}\.{NUMBER}\.{NUMBER}$")
SHA256 = re.compile(r"^[0-9a-f]{64}$")
ENDPOINT = re.compile(
    r"^https://github\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/releases/latest/download/latest\.json$"
)

# The variables through which Tauri takes the updater key, its path and its password.
KEY_VARIABLES = "TAURI_SIGNING_PRIVATE_KEY"
PASSWORD_VARIABLE = "TAURI_SIGNING_PRIVATE_KEY_PASSWORD"
KEY_OVERRIDE = "HANGAR_DRIVE_SIGNING_KEY"
KEY_NAME = "hangar-drive.key"
# The only variables the signer inherits: what programs on Windows, macOS and Linux need to start
# and to find their temporary and profile folders. Everything else stays out, above all
# NODE_OPTIONS and NODE_PATH, through which node would load other code into the process that holds
# the key.
SIGNER_VARIABLES = frozenset(
    name.upper()
    for name in (
        "PATH", "PATHEXT", "SystemRoot", "SystemDrive", "windir", "TEMP", "TMP", "TMPDIR",
        "USERPROFILE", "HOME", "APPDATA", "LOCALAPPDATA", "LANG", "LC_ALL",
    )
)

# (installer, file with the signature text, public key, version) -> None, or why it failed.
Verify = Callable[[Path, Path, str, str], "str | None"]
# (argv, environment) -> exit code of the signer.
Runner = Callable[[list, dict], int]


class ManifestError(Exception):
    """A release that must not be announced; the message says why."""


# ---------------------------------------------------------------------------------------------
# Configuration, version, notes


def updater_config(conf: dict) -> tuple[str, str]:
    """The public key and the one GitHub endpoint of tauri.conf.json `plugins.updater`."""
    updater = conf.get("plugins", {}).get("updater", {})
    pubkey = updater.get("pubkey", "")
    if not isinstance(pubkey, str) or not pubkey.strip():
        raise ManifestError(
            "tauri.conf.json has no updater public key (plugins.updater.pubkey): updates are off. "
            "Put the content of the .pub file there first (ADR 0002, section \"Signed updates\")."
        )
    if pubkey != pubkey.strip():
        # The plugin decodes the key as it stands (strict base64); every update would fail.
        raise ManifestError("plugins.updater.pubkey carries white space around it; remove it")
    endpoints = updater.get("endpoints", [])
    if not isinstance(endpoints, list) or len(endpoints) != 1 or not isinstance(endpoints[0], str):
        raise ManifestError("plugins.updater.endpoints must name exactly the GitHub release")
    return pubkey, endpoints[0]


def download_base(endpoint: str, tag: str) -> str:
    """The download folder of release `tag` that the endpoint's `releases/latest` points at."""
    match = ENDPOINT.match(endpoint)
    if not match:
        raise ManifestError(f"the endpoint is not a GitHub releases/latest URL: {endpoint}")
    if not TAG.match(tag):
        raise ManifestError(f"the tag must read vX.Y.Z: {tag}")
    owner, repo = match.groups()
    return f"https://github.com/{owner}/{repo}/releases/download/{tag}"


def check_version(version: str, tag: str, conf_version: str) -> None:
    """The announced version: exactly what tauri.conf.json carries (X.Y.Z during a release), matching the tag."""
    match = VERSION.match(version)
    if not match:
        raise ManifestError(f"the version must read X.Y.Z or X.Y.Z+Build, no leading zeros: {version}")
    if tag != f"v{match.group(1)}":
        raise ManifestError(f"the tag {tag} does not belong to version {version}")
    if conf_version != version:
        raise ManifestError(
            f"tauri.conf.json carries {conf_version}, but the release announces {version}: "
            "the installer must come from a build of exactly this version"
        )


def release_notes(changelog: list, version: str) -> str:
    """The English items of the changelog entry of X.Y.Z, one line each."""
    base = version.split("+", 1)[0]
    entry = next((item for item in changelog if item.get("version") == base), None)
    if entry is None:
        raise ManifestError(f"src/changelog.json has no entry for {base}")
    lines = [item.get("en", "").strip() for item in entry.get("items", [])]
    lines = [line for line in lines if line]
    if not lines:
        raise ManifestError(f"the changelog entry of {base} has no English items")
    return "\n".join(f"- {line}" for line in lines)


# ---------------------------------------------------------------------------------------------
# The installer and its hash


def sha256_hex(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def find_installer(folder: Path, signed: bool = True) -> Path:
    """The one Windows installer of the release folder, with its signature next to it."""
    found = sorted(path for path in folder.glob("*_x64-setup.exe") if path.is_file())
    if len(found) != 1:
        raise ManifestError(f"{folder} must hold exactly one *_x64-setup.exe, found {len(found)}")
    installer = found[0]
    if not WINDOWS_INSTALLER.match(installer.name):
        raise ManifestError(
            f"{installer.name}: rename it without spaces, as the release stores it "
            "(Hangar.Drive_X.Y.Z_x64-setup.exe)"
        )
    if signed and not installer.with_name(installer.name + ".sig").is_file():
        raise ManifestError(f"{installer.name}.sig is missing: sign the installer first (--sign)")
    return installer


def expected_hash(value: str | None) -> str:
    """The installer's SHA-256 taken right after the build (`--hash`), in lower case."""
    text = (value or "").strip().lower()
    if not SHA256.match(text):
        raise ManifestError("--expect-sha256 needs the installer's SHA-256 (64 hex digits, --hash)")
    return text


def check_hash(installer: Path, expected: str, when: str) -> None:
    actual = sha256_hex(installer)
    if actual != expected:
        raise ManifestError(
            f"{installer.name} changed {when}: SHA-256 {actual}, expected {expected}; "
            "nothing is signed or announced"
        )


# ---------------------------------------------------------------------------------------------
# Programs: found only outside the repository and the working folder


def safe_program(name: str, cwd: Path | None = None) -> str:
    """The absolute path of `name` from PATH, never from the working folder or the repository."""
    try:
        return safe_exec.safe_program(name, (Path(cwd or Path.cwd()), ROOT))
    except safe_exec.UnsafeProgram as error:
        raise ManifestError(str(error)) from None


def sync_root(folder: Path) -> Path | None:
    """The nearest folder at or above `folder` that holds a `.hangar-drive` folder, or None."""
    resolved = Path(folder).resolve()
    for candidate in (resolved, *resolved.parents):
        if (candidate / SYNC_MARKER).is_dir():
            return candidate
    return None


def refuse_sync_root(root: Path) -> None:
    """Stops a signing run whose code comes from a folder that other devices write to.

    In a sync root, node_modules and target reach every device of the account without git
    seeing them: a device that swapped tauri.js or a compiled library there would run its own
    code with the updater key, or fake the verifier, and ship a validly signed update.
    """
    synced = sync_root(root)
    if synced is not None:
        raise ManifestError(
            f"{root} lies in the Hangar Drive sync root {synced} (it holds {SYNC_MARKER}): "
            "its node_modules and target come from every synced device. Build, verify and sign "
            "in a fresh clone outside of every sync root; nothing was built or signed"
        )


def ancestor_cargo_configs(
    root: Path, cargo_home: Path | None = None, stop_at: Path | None = None
) -> list[Path]:
    """The `.cargo` folders above `root` that Cargo would read a configuration from.

    Cargo merges `.cargo/config.toml` of every parent folder up to the drive root, and on Windows
    anyone may create a `.cargo` folder in the root of C:. Such a file can name a build wrapper or a linker. Cargo's own
    home (CARGO_HOME, else ~/.cargo) is the owner's and does not count; `root`'s own `.cargo`
    belongs to the clone that git verified. `stop_at` limits the walk to that folder and the ones
    below it (tests use it to ignore the machine's real folders; the signing run never sets it).
    """
    home = Path(cargo_home or os.environ.get("CARGO_HOME") or Path.home() / ".cargo").resolve()
    limit = Path(stop_at).resolve() if stop_at is not None else None
    found = []
    for parent in Path(root).resolve().parents:
        if limit is not None and parent != limit and limit not in parent.parents:
            break
        candidate = parent / ".cargo"
        if candidate.exists() and candidate.resolve() != home:
            found.append(candidate)
    return found


# What changes the compiler Cargo starts or the flags and linker it passes: the exact names, and
# the prefixes of Cargo's build and per-target settings (CARGO_BUILD_*, CARGO_TARGET_<triple>_*).
BUILD_NAMES = frozenset(
    ("RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS")
)
BUILD_PREFIXES = ("CARGO_BUILD_", "CARGO_TARGET_")


def build_environment(environ: dict) -> dict:
    """The environment of the verifier build: no updater key and nothing that swaps the compiler,
    adds a wrapper, flags or a linker (names compared without regard to case)."""
    return {
        name: value
        for name, value in without_updater_key(environ).items()
        if name.upper() not in BUILD_NAMES and not name.upper().startswith(BUILD_PREFIXES)
    }


def without_updater_key(environ: dict) -> dict:
    """A copy of `environ` without any updater key variable (Windows names ignore case)."""
    return {
        name: value
        for name, value in environ.items()
        if not name.upper().startswith(KEY_VARIABLES)
    }


# ---------------------------------------------------------------------------------------------
# The verifier: built here, its hash checked before every run


@dataclass(frozen=True)
class Verifier:
    path: Path
    sha256: str


def verifier_from_cargo_output(output: str) -> Path | None:
    """The example's executable as Cargo reports it (`--message-format=json`)."""
    executable = None
    for line in output.splitlines():
        try:
            message = json.loads(line)
        except ValueError:
            continue
        target = message.get("target") if isinstance(message, dict) else None
        if (
            isinstance(message, dict)
            and message.get("reason") == "compiler-artifact"
            and isinstance(target, dict)
            and target.get("name") == VERIFIER_NAME
            and "example" in (target.get("kind") or [])
            and isinstance(message.get("executable"), str)
        ):
            executable = Path(message["executable"])
    return executable


def build_verifier(cargo: str, root: Path = ROOT) -> Verifier:
    """Builds src-tauri/examples/verify_update_sig.rs, without any key in Cargo's environment."""
    refuse_sync_root(root)
    foreign = ancestor_cargo_configs(root)
    if foreign:
        raise ManifestError(
            f"Cargo would read its configuration from {foreign[0]}, a folder above {root}; "
            "remove it or build in a clone that has no .cargo folder above it. Nothing was built"
        )
    command = [
        cargo, "build", "--locked", "--offline", "--message-format=json",
        "--manifest-path", str(root / APP_MANIFEST.relative_to(ROOT)), "--example", VERIFIER_NAME,
    ]
    result = subprocess.run(
        command,
        cwd=root,
        env=build_environment(dict(os.environ)),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        check=False,
    )
    if result.returncode != 0:
        raise ManifestError(f"cargo could not build the verifier (exit code {result.returncode})")
    executable = verifier_from_cargo_output(result.stdout)
    if executable is None or not executable.is_file():
        raise ManifestError(f"cargo built no {VERIFIER_NAME} example")
    return Verifier(executable, sha256_hex(executable))


def program_verify(verifier: Verifier) -> Verify:
    """Runs the built verifier as an argv list, without a shell and without the signing key."""

    def verify(installer: Path, signature: Path, pubkey: str, version: str) -> str | None:
        if not verifier.path.is_file() or sha256_hex(verifier.path) != verifier.sha256:
            return "the signature verifier changed after it was built; nothing was verified"
        result = subprocess.run(
            [str(verifier.path), str(installer), str(signature), pubkey, version],
            capture_output=True,
            text=True,
            env=without_updater_key(dict(os.environ)),
            stdin=subprocess.DEVNULL,
            check=False,
        )
        if result.returncode != 0:
            return (result.stderr or result.stdout).strip() or f"exit code {result.returncode}"
        return None

    return verify


def verify_text(verify: Verify, installer: Path, text: str, pubkey: str, version: str) -> None:
    """Verifies exactly the signature text latest.json carries, from a file of its own."""
    check_file = installer.with_name(f".{installer.name}.sig-check")
    try:
        check_file.write_text(text, encoding="utf-8", newline="\n")
        problem = verify(installer, check_file, pubkey, version)
    finally:
        check_file.unlink(missing_ok=True)
    if problem is not None:
        raise ManifestError(f"{installer.name}: {problem}")


# ---------------------------------------------------------------------------------------------
# Signing


def minisign_key_id(encoded: str) -> str | None:
    """The 8-byte key id of a Tauri updater signature or public key, as minisign shows it.

    Both are base64 of minisign's text form: a comment line, then base64 of two algorithm bytes,
    the key id and the key or signature. minisign prints the id as a little-endian number, so the
    bytes are reversed. None when the text has another shape.
    """
    try:
        text = base64.b64decode(encoded.strip(), validate=True).decode("utf-8")
        blob = base64.b64decode(text.splitlines()[1].strip(), validate=True)
    except (ValueError, IndexError, UnicodeDecodeError, binascii.Error):
        return None
    if len(blob) < 10:
        return None
    return blob[2:10][::-1].hex().upper()


def signature_key_problem(signature_text: str, pubkey: str) -> str | None:
    """None when the signature was made with the key whose public half the app ships."""
    signed = minisign_key_id(signature_text)
    if signed is None:
        return "the new updater signature cannot be read"
    shipped = minisign_key_id(pubkey)
    if shipped is None:
        return "the updater public key in tauri.conf.json cannot be read"
    if signed != shipped:
        return (
            f"the installer was signed with key {signed}, but the app trusts only key {shipped}; "
            "installed copies would refuse this update"
        )
    return None


def password_variable_problem(environ: dict) -> str | None:
    """Why this release shell must not sign, or None."""
    if any(name.upper() == PASSWORD_VARIABLE for name in environ):
        return (
            f"{PASSWORD_VARIABLE} is set in this shell: every program started from it could read "
            "the password. Remove it and open a new shell; this script asks for the password."
        )
    return None


def signing_key(environ: dict, home: Path) -> Path:
    """The private key: HANGAR_DRIVE_SIGNING_KEY, else ~/.tauri/hangar-drive.key."""
    override = environ.get(KEY_OVERRIDE, "").strip()
    path = Path(override) if override else home / ".tauri" / KEY_NAME
    synced = sync_root(path.parent)
    if synced is not None:
        raise ManifestError(
            f"the signing key {path} lies in the Hangar Drive sync root {synced}: it would reach "
            "every device of the account. Keep it outside of every sync root, e.g. in ~/.tauri"
        )
    return path


def signer_environment(environ: dict) -> dict:
    """The reduced environment of the signer process, without any updater key variable."""
    env = {name: value for name, value in environ.items() if name.upper() in SIGNER_VARIABLES}
    # Windows: never take a program of the current folder for a bare name.
    env["NoDefaultCurrentDirectoryInExePath"] = "1"
    return env


def signer_command(node: str, tauri_js: Path, version: str, installer: Path) -> list:
    """argv of `tauri signer sign`: node.exe with the CLI's tauri.js, no shell, no .cmd shim."""
    return [node, str(tauri_js), "signer", "sign", "--app-version", version, str(installer)]


def sign_release(
    folder: Path,
    version: str,
    tag: str,
    conf: dict,
    expected_sha256: str,
    environ: dict,
    home: Path,
    node: str,
    ask_password: Callable[[], str],
    run: Runner,
    verify: Verify,
    root: Path = ROOT,
) -> tuple[Path, str]:
    """Signs the release's installer as its own step; returns the `.sig` and the installer hash.

    The key's content and its password go only into the signer's own, reduced environment (the
    content avoids trouble with spaces in the path). The password is always set there: without
    it the signer assumes an empty one (Tauri CLI 2.12.4, as the sister app found). `root` is the
    checkout whose Tauri CLI signs; it must lie outside of every sync root.
    """
    refuse_sync_root(root)
    problem = password_variable_problem(environ)
    if problem:
        raise ManifestError(problem)
    pubkey, _ = updater_config(conf)
    check_version(version, tag, str(conf.get("version", "")))
    key = signing_key(environ, home)
    if not key.is_file():
        raise ManifestError(f"no signing key at {key} (or set {KEY_OVERRIDE})")
    installer = find_installer(folder, signed=False)
    check_hash(installer, expected_sha256, "since --hash")
    password = ask_password()
    if not password:
        raise ManifestError("no password given; the updater key has to be protected by one")
    env = signer_environment(environ)
    env[KEY_VARIABLES] = key.read_text(encoding="utf-8").strip()
    env[PASSWORD_VARIABLE] = password
    signature = installer.with_name(installer.name + ".sig")
    # A stale signature must never pass for a fresh one.
    signature.unlink(missing_ok=True)
    try:
        code = run(signer_command(node, root / TAURI_CLI, version, installer), env)
    finally:
        env.clear()
    try:
        if code != 0 or not signature.is_file():
            raise ManifestError(f"tauri signer sign failed (exit code {code})")
        check_hash(installer, expected_sha256, "while it was signed")
        text = signature.read_text(encoding="utf-8").strip()
        problem = signature_key_problem(text, pubkey)
        if problem:
            raise ManifestError(problem)
        verify_text(verify, installer, text, pubkey, version)
    except ManifestError:
        signature.unlink(missing_ok=True)
        raise
    return signature, expected_sha256


def run_signer(argv: list, env: dict) -> int:
    """Runs the signer without input: the password is in its environment, never asked there."""
    return subprocess.run(
        argv, env=env, cwd=ROOT, check=False, stdin=subprocess.DEVNULL
    ).returncode


def ask_password() -> str:
    """Asks for the key's password on the terminal, without echo."""
    try:
        return getpass.getpass("Password of the updater key: ")
    except EOFError:
        return ""


# ---------------------------------------------------------------------------------------------
# latest.json


def build_manifest(
    folder: Path,
    version: str,
    tag: str,
    conf: dict,
    changelog: list,
    expected_sha256: str,
    verify: Verify,
    now: datetime.datetime,
) -> dict:
    """latest.json for the release in `folder`, after every signature verified."""
    pubkey, endpoint = updater_config(conf)
    check_version(version, tag, str(conf.get("version", "")))
    base = download_base(endpoint, tag)
    notes = release_notes(changelog, version)
    installer = find_installer(folder)
    check_hash(installer, expected_sha256, "since --hash")
    signature = installer.with_name(installer.name + ".sig").read_text(encoding="utf-8").strip()
    problem = signature_key_problem(signature, pubkey)
    if problem:
        raise ManifestError(problem)
    verify_text(verify, installer, signature, pubkey, version)
    return {
        "version": version,
        "notes": notes,
        "pub_date": now.astimezone(datetime.timezone.utc).replace(microsecond=0).isoformat(),
        "platforms": {
            WINDOWS_PLATFORM: {"signature": signature, "url": f"{base}/{installer.name}"},
        },
    }


def check_manifest(
    folder: Path, version: str, tag: str, conf: dict, expected_sha256: str, verify: Verify
) -> None:
    """Checks a written latest.json against the installer and its signature once more."""
    path = folder / MANIFEST_NAME
    try:
        manifest = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise ManifestError(f"{path} cannot be read: {error}") from error
    pubkey, endpoint = updater_config(conf)
    base = download_base(endpoint, tag)
    if manifest.get("version") != version:
        raise ManifestError(f"latest.json announces {manifest.get('version')}, not {version}")
    platforms = manifest.get("platforms")
    if not isinstance(platforms, dict) or set(platforms) != {WINDOWS_PLATFORM}:
        raise ManifestError(f"latest.json must name exactly the platform {WINDOWS_PLATFORM}")
    installer = find_installer(folder)
    check_hash(installer, expected_sha256, "since --hash")
    entry = platforms[WINDOWS_PLATFORM]
    if entry.get("url") != f"{base}/{installer.name}":
        raise ManifestError(f"latest.json points at {entry.get('url')}, not at {installer.name}")
    signature = entry.get("signature")
    if not isinstance(signature, str):
        raise ManifestError("latest.json carries no signature")
    problem = signature_key_problem(signature, pubkey)
    if problem:
        raise ManifestError(problem)
    verify_text(verify, installer, signature, pubkey, version)


# ---------------------------------------------------------------------------------------------


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Sign a release and write or check latest.json.")
    parser.add_argument("--version", help="the version of tauri.conf.json, X.Y.Z during a release")
    parser.add_argument("--tag", help="the release tag vX.Y.Z")
    parser.add_argument("--folder", required=True, type=Path, help="the release folder")
    parser.add_argument("--expect-sha256", help="the installer's SHA-256 from --hash")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--hash", action="store_true", help="print the installer's SHA-256")
    mode.add_argument("--sign", action="store_true", help="sign the installer (own step)")
    mode.add_argument("--check", action="store_true", help="check an existing latest.json")
    args = parser.parse_args(argv)
    try:
        # The release folder holds the installer and the signature: not in a folder that other
        # devices write to, in any mode (the hash would otherwise vouch for a swapped file).
        refuse_sync_root(args.folder)
        if args.hash:
            installer = find_installer(args.folder, signed=False)
            print(f"{sha256_hex(installer)}  {installer.name}")
            return 0
        if not args.version or not args.tag:
            raise ManifestError("--version and --tag are needed")
        conf = json.loads(TAURI_CONF.read_text(encoding="utf-8"))
        expected = expected_hash(args.expect_sha256)
        # Fails early, before anything is built, while updates are off or in a sync root.
        updater_config(conf)
        refuse_sync_root(ROOT)
        # Built before the key is used, so nothing compiles afterwards.
        verify = program_verify(build_verifier(safe_program("cargo")))
        if args.sign:
            if not TAURI_JS.is_file():
                raise ManifestError("the Tauri CLI is missing (run pnpm install)")
            signature, sha = sign_release(
                args.folder,
                args.version,
                args.tag,
                conf,
                expected,
                dict(os.environ),
                Path.home(),
                safe_program("node"),
                ask_password,
                run_signer,
                verify,
            )
            print(f"signed and verified: {signature} (installer SHA-256 {sha})")
            print("now write latest.json: the same call without --sign")
            return 0
        if args.check:
            check_manifest(args.folder, args.version, args.tag, conf, expected, verify)
            print(f"latest.json verified for {args.version} (installer SHA-256 {expected})")
            return 0
        changelog = json.loads(CHANGELOG.read_text(encoding="utf-8"))
        manifest = build_manifest(
            args.folder,
            args.version,
            args.tag,
            conf,
            changelog,
            expected,
            verify,
            datetime.datetime.now(datetime.timezone.utc),
        )
    except ManifestError as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 1
    target = args.folder / MANIFEST_NAME
    text = json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"
    target.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {target} (installer SHA-256 {expected})")
    print(f"upload it as the last file of the release {args.tag}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
