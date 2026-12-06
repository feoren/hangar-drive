"""Tests for tools/update_manifest.py.

Run: py -3 -m unittest discover tools
"""

import base64
import contextlib
import datetime
import io
import json
import os
import shutil
import unittest
from pathlib import Path
from unittest import mock

import update_manifest as um

ROOT = Path(__file__).resolve().parent.parent
TMP = ROOT / "tests" / ".tmp" / "update manifest"
ENDPOINT = "https://github.com/feoren/hangar-drive/releases/latest/download/latest.json"
NOW = datetime.datetime(2026, 11, 29, 12, 30, 5, 123456, tzinfo=datetime.timezone.utc)

# FAKE test vectors of src-tauri/examples/verify_update_sig.rs: a throwaway key pair whose private
# half was deleted, never an updater key of the app. VERSIONED signs PAYLOAD for 1.2.3+45.
PAYLOAD = b"FAKE update payload for the signature verification test\n"
PUBLIC_KEY = (
    "untrusted comment: FAKE throwaway test key, not the Hangar updater key\n"
    "RWSN00dgkEssJGBhvsUYjS3shFFnL0hPzFny5fxF6EeyIWM3rmYMoOZ5"
)
VERSIONED = (
    "untrusted comment: FAKE signature from the throwaway test key\n"
    "RUSN00dgkEssJBhlVf7Yzy231KBeTF1+O16anQv/Vc0K3ErVsRE3+uUKM2KeiufWcidOawo/zFt28zg53I2W3Qrml/5rNVJZJAM=\n"
    "trusted comment: timestamp:1794705459\tfile:payload.txt\tversion:1.2.3+45\n"
    "zAgQTSfGUJanwVhQ/P96imzi2WVtMEFGoSuDsEcudgIuR03JCl7Gm6Ep0w+j2sG/rQmXq1sC0DSReLlVRqm3Cw=="
)
# The public test key of minisign-verify's documentation: another key id.
OTHER_PUBLIC_KEY = (
    "untrusted comment: minisign public key E7620F1842B4E81F\n"
    "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3"
)
PAYLOAD_SHA = um.hashlib.sha256(PAYLOAD).hexdigest()


def b64(text: str) -> str:
    return base64.b64encode(text.encode("utf-8")).decode("ascii")


def conf(version: str = "1.2.3+45", pubkey: str = b64(PUBLIC_KEY)) -> dict:
    return {"version": version, "plugins": {"updater": {"pubkey": pubkey, "endpoints": [ENDPOINT]}}}


CHANGELOG = [
    {"version": "1.2.3", "date": None, "items": [{"de": "Neu", "en": "New thing"}, {"en": "Fix"}]},
]


class Recorder:
    """A verifier that records the signature text it was given and answers `problem`."""

    def __init__(self, problem=None):
        self.problem = problem
        self.texts = []

    def __call__(self, installer, signature, pubkey, version):
        self.texts.append((installer.name, signature.read_text(encoding="utf-8"), pubkey, version))
        return self.problem


class Base(unittest.TestCase):
    def setUp(self) -> None:
        shutil.rmtree(TMP, ignore_errors=True)
        TMP.mkdir(parents=True)

    def tearDown(self) -> None:
        shutil.rmtree(TMP, ignore_errors=True)

    def release(self, name: str = "Hangar.Drive_1.2.3_x64-setup.exe", signed: bool = True) -> Path:
        installer = TMP / name
        installer.write_bytes(PAYLOAD)
        if signed:
            # As the signer may write it: with a line end, which latest.json leaves out.
            installer.with_name(name + ".sig").write_text(b64(VERSIONED) + "\n", encoding="utf-8")
        return installer


class ManifestTest(Base):
    def test_writes_the_windows_entry_after_the_signature_text_verified(self) -> None:
        self.release()
        verify = Recorder()
        manifest = um.build_manifest(
            TMP, "1.2.3+45", "v1.2.3", conf(), CHANGELOG, PAYLOAD_SHA, verify, NOW
        )
        self.assertEqual(
            manifest,
            {
                "version": "1.2.3+45",
                "notes": "- New thing\n- Fix",
                "pub_date": "2026-11-29T12:30:05+00:00",
                "platforms": {
                    "windows-x86_64": {
                        "signature": b64(VERSIONED),
                        "url": "https://github.com/feoren/hangar-drive/releases/download/v1.2.3/"
                        "Hangar.Drive_1.2.3_x64-setup.exe",
                    }
                },
            },
        )
        # The verifier saw exactly the text latest.json carries, and its check file is gone.
        self.assertEqual(
            verify.texts,
            [("Hangar.Drive_1.2.3_x64-setup.exe", b64(VERSIONED), b64(PUBLIC_KEY), "1.2.3+45")],
        )
        self.assertEqual(sorted(p.name for p in TMP.iterdir() if p.name.startswith(".")), [])

    def test_refuses_what_installed_apps_would_refuse_or_never_find(self) -> None:
        self.release()
        cases = [
            (dict(conf=conf(pubkey="")), "updates are off"),
            (dict(conf=conf(pubkey=b64(PUBLIC_KEY) + "\n")), "white space"),
            (dict(conf=conf(pubkey=b64(OTHER_PUBLIC_KEY))), "trusts only key"),
            (dict(verify=Recorder("the signature does not match")), "does not match"),
            (dict(conf=conf(version="1.2.3+44")), "tauri.conf.json carries 1.2.3+44"),
            (dict(tag="v1.2.4"), "does not belong"),
            (dict(version="1.2"), "must read"),
            (dict(version="01.2.3+45", conf=conf(version="01.2.3+45")), "leading zeros"),
            (dict(version="1.2.3+045", conf=conf(version="1.2.3+045")), "leading zeros"),
            (dict(changelog=[]), "no entry for 1.2.3"),
            (dict(sha="0" * 64), "changed since --hash"),
        ]
        for change, message in cases:
            args = dict(conf=conf(), verify=Recorder(), tag="v1.2.3", version="1.2.3+45")
            args.update(changelog=CHANGELOG, sha=PAYLOAD_SHA)
            args.update(change)
            with self.subTest(message), self.assertRaises(um.ManifestError) as caught:
                um.build_manifest(
                    TMP,
                    args["version"],
                    args["tag"],
                    args["conf"],
                    args["changelog"],
                    args["sha"],
                    args["verify"],
                    NOW,
                )
            self.assertIn(message, str(caught.exception))

    def test_wants_one_signed_installer_without_spaces(self) -> None:
        with self.assertRaisesRegex(um.ManifestError, "exactly one"):
            um.find_installer(TMP)
        self.release("Hangar Drive_1.2.3_x64-setup.exe")
        with self.assertRaisesRegex(um.ManifestError, "without spaces"):
            um.find_installer(TMP)
        shutil.rmtree(TMP)
        TMP.mkdir()
        self.release(signed=False)
        with self.assertRaisesRegex(um.ManifestError, "sig is missing"):
            um.find_installer(TMP)

    def test_only_the_github_release_of_the_endpoint(self) -> None:
        self.assertEqual(
            um.download_base(ENDPOINT, "v0.3.0"),
            "https://github.com/feoren/hangar-drive/releases/download/v0.3.0",
        )
        for endpoint in [
            "http://github.com/feoren/hangar-drive/releases/latest/download/latest.json",
            "https://example.org/latest.json",
        ]:
            with self.subTest(endpoint), self.assertRaises(um.ManifestError):
                um.download_base(endpoint, "v0.3.0")
        with self.assertRaises(um.ManifestError):
            um.download_base(ENDPOINT, "v0.03.0")
        with self.assertRaises(um.ManifestError):
            um.updater_config(
                {"plugins": {"updater": {"pubkey": "x", "endpoints": [ENDPOINT, ENDPOINT]}}}
            )

    def test_check_finds_a_changed_manifest_or_installer(self) -> None:
        installer = self.release()
        manifest = um.build_manifest(
            TMP, "1.2.3+45", "v1.2.3", conf(), CHANGELOG, PAYLOAD_SHA, Recorder(), NOW
        )
        path = TMP / um.MANIFEST_NAME
        path.write_text(json.dumps(manifest), encoding="utf-8")
        um.check_manifest(TMP, "1.2.3+45", "v1.2.3", conf(), PAYLOAD_SHA, Recorder())
        for key, value, message in [
            ("version", "9.9.9+45", "announces"),
            ("url", "https://example.org/x.exe", "points at"),
            ("signature", b64("other"), "cannot be read"),
        ]:
            changed = json.loads(json.dumps(manifest))
            if key == "version":
                changed["version"] = value
            else:
                changed["platforms"]["windows-x86_64"][key] = value
            path.write_text(json.dumps(changed), encoding="utf-8")
            with self.subTest(key), self.assertRaisesRegex(um.ManifestError, message):
                um.check_manifest(TMP, "1.2.3+45", "v1.2.3", conf(), PAYLOAD_SHA, Recorder())
        path.write_text(json.dumps(manifest), encoding="utf-8")
        installer.write_bytes(PAYLOAD + b"changed")
        with self.assertRaisesRegex(um.ManifestError, "changed since --hash"):
            um.check_manifest(TMP, "1.2.3+45", "v1.2.3", conf(), PAYLOAD_SHA, Recorder())

    def test_reads_key_ids_as_minisign_prints_them(self) -> None:
        self.assertEqual(um.minisign_key_id(b64(OTHER_PUBLIC_KEY)), "E7620F1842B4E81F")
        self.assertEqual(um.minisign_key_id(b64(VERSIONED)), um.minisign_key_id(b64(PUBLIC_KEY)))
        self.assertIsNone(um.minisign_key_id("not base64!"))
        self.assertIsNone(um.signature_key_problem(b64(VERSIONED), b64(PUBLIC_KEY)))

    def test_takes_only_a_well_formed_hash(self) -> None:
        self.assertEqual(um.expected_hash(PAYLOAD_SHA.upper()), PAYLOAD_SHA)
        for bad in [None, "", "abc", "g" * 64]:
            with self.subTest(bad), self.assertRaises(um.ManifestError):
                um.expected_hash(bad)

    def test_the_shipped_configuration_names_the_public_release(self) -> None:
        shipped = json.loads(um.TAURI_CONF.read_text(encoding="utf-8"))
        self.assertEqual(shipped["plugins"]["updater"]["endpoints"], [ENDPOINT])
        key = shipped["plugins"]["updater"]["pubkey"]
        self.assertEqual(key, key.strip())


class SignTest(Base):
    def key(self) -> Path:
        home = TMP / "home"
        (home / ".tauri").mkdir(parents=True)
        (home / ".tauri" / "hangar-drive.key").write_text("FAKE key file for the test", encoding="utf-8")
        return home

    def sign(self, run, environ=None, configuration=None, password="FAKE password", verify=None,
             root=None):
        def call():
            return um.sign_release(
                TMP,
                "1.2.3+45",
                "v1.2.3",
                configuration or conf(),
                PAYLOAD_SHA,
                environ or {},
                TMP / "home",
                "C:\\node\\node.exe",
                lambda: password,
                run,
                verify or Recorder(),
                root=root or um.ROOT,
            )

        if root is not None:
            return call()
        # Everything below tests/.tmp lies in this working copy, which may itself be a sync root;
        # these cases stand for the release clone outside of every sync root.
        with mock.patch.object(um, "sync_root", return_value=None):
            return call()

    def test_refuses_to_sign_in_a_sync_root_before_any_program_runs(self) -> None:
        # A synced working copy shares node_modules and target with every device of the account:
        # one changed tauri.js there would sign whatever it likes with the key it is handed.
        self.release(signed=False)
        self.key()
        synced = TMP / "synced folder"
        (synced / ".hangar-drive").mkdir(parents=True)
        root = synced / "hangar-drive"
        (root / "node_modules").mkdir(parents=True)

        def never(*args, **kwargs):
            raise AssertionError("no program may start in a sync root")

        with mock.patch.object(um.subprocess, "run", never):
            with self.assertRaisesRegex(um.ManifestError, "sync root") as caught:
                self.sign(never, verify=never, root=root, password=None)
            with self.assertRaisesRegex(um.ManifestError, "sync root"):
                um.build_verifier("cargo", root=root)
        self.assertIn(str(synced), str(caught.exception))
        self.assertFalse((TMP / "Hangar.Drive_1.2.3_x64-setup.exe.sig").exists())

    def test_finds_the_nearest_sync_root_above_a_folder(self) -> None:
        outer = TMP / "outer"
        inner = outer / "inner"
        (outer / ".hangar-drive").mkdir(parents=True)
        (inner / ".hangar-drive").mkdir(parents=True)
        (inner / "repo" / "src").mkdir(parents=True)
        self.assertEqual(um.sync_root(inner / "repo" / "src"), inner.resolve())
        self.assertEqual(um.sync_root(inner), inner.resolve())
        # A file of that name marks no sync root.
        plain = TMP / "plain"
        plain.mkdir()
        (plain / ".hangar-drive").write_text("FAKE", encoding="utf-8")
        self.assertNotEqual(um.sync_root(plain), plain.resolve())

    def test_signs_as_its_own_step_with_the_key_only_there(self) -> None:
        installer = self.release(signed=False)
        self.key()
        signature = installer.with_name(installer.name + ".sig")
        signature.write_text("stale", encoding="utf-8")
        seen = []

        def run(argv, env):
            # A stale signature is gone before the signer runs.
            self.assertFalse(signature.exists())
            seen.append((argv, dict(env)))
            signature.write_text(b64(VERSIONED), encoding="utf-8")
            return 0

        environ = {
            "PATH": "C:\\Windows",
            "NODE_OPTIONS": "--require x.js",
            "TAURI_SIGNING_PRIVATE_KEY": "inline key",
            "SystemRoot": "C:\\Windows",
        }
        verify = Recorder()
        self.assertEqual(self.sign(run, environ, verify=verify), (signature, PAYLOAD_SHA))
        argv, env = seen[0]
        self.assertEqual(
            argv,
            [
                "C:\\node\\node.exe",
                str(um.TAURI_JS),
                "signer",
                "sign",
                "--app-version",
                "1.2.3+45",
                str(installer),
            ],
        )
        # No Node settings and no key from the shell: only this key and the asked password.
        self.assertEqual(
            env,
            {
                "PATH": "C:\\Windows",
                "SystemRoot": "C:\\Windows",
                "NoDefaultCurrentDirectoryInExePath": "1",
                "TAURI_SIGNING_PRIVATE_KEY": "FAKE key file for the test",
                "TAURI_SIGNING_PRIVATE_KEY_PASSWORD": "FAKE password",
            },
        )
        # Verified at once, as latest.json will carry it.
        self.assertEqual([text for _, text, _, _ in verify.texts], [b64(VERSIONED)])

    def test_refuses_to_sign_with_a_password_in_the_shell_without_a_key_or_password(self) -> None:
        self.release(signed=False)

        def never(argv, env):
            raise AssertionError("the signer must not run")

        with self.assertRaisesRegex(um.ManifestError, "PASSWORD is set"):
            self.sign(never, {"tauri_signing_private_key_password": "x"})
        with self.assertRaisesRegex(um.ManifestError, "no signing key"):
            self.sign(never)
        with self.assertRaisesRegex(um.ManifestError, "updates are off"):
            self.sign(never, configuration=conf(pubkey=""))
        self.key()
        with self.assertRaisesRegex(um.ManifestError, "no password"):
            self.sign(never, password="")
        other = TMP / "elsewhere.key"
        other.write_text("FAKE", encoding="utf-8")
        with mock.patch.object(um, "sync_root", return_value=None):
            self.assertEqual(um.signing_key({"HANGAR_DRIVE_SIGNING_KEY": str(other)}, TMP), other)

    def test_a_changed_installer_or_a_wrong_signature_leaves_no_signature(self) -> None:
        installer = self.release(signed=False)
        self.key()
        signature = installer.with_name(installer.name + ".sig")

        def changes_the_file(argv, env):
            installer.write_bytes(PAYLOAD + b"changed")
            signature.write_text(b64(VERSIONED), encoding="utf-8")
            return 0

        with self.assertRaisesRegex(um.ManifestError, "changed while it was signed"):
            self.sign(changes_the_file)
        self.assertFalse(signature.exists())

        installer.write_bytes(PAYLOAD)

        def fails(argv, env):
            signature.write_text("half", encoding="utf-8")
            return 1

        with self.assertRaisesRegex(um.ManifestError, "exit code 1"):
            self.sign(fails)
        self.assertFalse(signature.exists())

        def signs(argv, env):
            signature.write_text(b64(VERSIONED), encoding="utf-8")
            return 0

        with self.assertRaisesRegex(um.ManifestError, "trusts only key"):
            self.sign(signs, configuration=conf(pubkey=b64(OTHER_PUBLIC_KEY)))
        self.assertFalse(signature.exists())
        with self.assertRaisesRegex(um.ManifestError, "refused"):
            self.sign(signs, verify=Recorder("refused"))
        self.assertFalse(signature.exists())

    def test_never_runs_a_program_from_the_working_folder(self) -> None:
        planted = TMP / "bin"
        planted.mkdir()
        with mock.patch.object(um.shutil, "which", return_value=str(planted / "node.exe")):
            with self.assertRaisesRegex(um.ManifestError, "refusing to run it"):
                um.safe_program("node", cwd=TMP)
            with self.assertRaisesRegex(um.ManifestError, "refusing to run it"):
                um.safe_program("node", cwd=Path(os.sep))
        self.assertEqual(os.environ.get("NoDefaultCurrentDirectoryInExePath"), "1")
        with mock.patch.object(um.shutil, "which", return_value=None):
            with self.assertRaisesRegex(um.ManifestError, "not on PATH"):
                um.safe_program("node", cwd=TMP)

    def test_keeps_the_name_of_a_program_that_is_a_link(self) -> None:
        # On Linux and macOS ~/.cargo/bin/cargo is a link to rustup, which picks the tool by the
        # name it was started as: run under the resolved name, "cargo build" became "rustup build"
        # and failed (seen in CI). The link's target is still checked against the repository.
        found = Path(os.sep, "home", "user", ".cargo", "bin", "cargo")
        target = Path(os.sep, "home", "user", ".cargo", "bin", "rustup")
        with mock.patch.object(um.shutil, "which", return_value=str(found)):
            with mock.patch.object(Path, "resolve", lambda self, strict=False: target if self.name == "cargo" else self):
                self.assertEqual(Path(um.safe_program("cargo", cwd=TMP)).name, "cargo")
            planted = TMP / "rustup"
            with mock.patch.object(Path, "resolve", lambda self, strict=False: planted if self.name == "cargo" else self):
                with self.assertRaisesRegex(um.ManifestError, "refusing to run it"):
                    um.safe_program("cargo", cwd=TMP)


class SyncFolderTest(Base):
    """A synced folder is written by every device of the account: nothing secret or signed there."""

    def synced(self) -> Path:
        folder = TMP / "synced folder"
        (folder / um.SYNC_MARKER).mkdir(parents=True)
        return folder

    def run_main(self, *argv: str) -> tuple[int, str]:
        err = io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
            code = um.main(list(argv))
        return code, err.getvalue()

    def test_every_mode_refuses_a_release_folder_in_a_sync_root(self) -> None:
        folder = self.synced()
        (folder / "Hangar.Drive_1.2.3_x64-setup.exe").write_bytes(PAYLOAD)
        modes = (
            ["--hash"],
            ["--sign", "--version", "1.2.3+45", "--tag", "v1.2.3", "--expect-sha256", PAYLOAD_SHA],
            ["--check", "--version", "1.2.3+45", "--tag", "v1.2.3", "--expect-sha256", PAYLOAD_SHA],
            ["--version", "1.2.3+45", "--tag", "v1.2.3", "--expect-sha256", PAYLOAD_SHA],
        )
        for mode in modes:
            with self.subTest(mode[0]):
                code, message = self.run_main(*mode, "--folder", str(folder))
                self.assertEqual(code, 1)
                self.assertIn("sync root", message)

    def test_a_release_folder_outside_every_sync_root_still_hashes(self) -> None:
        self.release(signed=False)
        with mock.patch.object(um, "sync_root", return_value=None):
            self.assertEqual(self.run_main("--hash", "--folder", str(TMP))[0], 0)

    def test_a_signing_key_in_a_sync_root_is_refused(self) -> None:
        folder = self.synced()
        with self.assertRaisesRegex(um.ManifestError, "sync root"):
            um.signing_key({"HANGAR_DRIVE_SIGNING_KEY": str(folder / "any.key")}, TMP / "home")
        with self.assertRaisesRegex(um.ManifestError, "sync root"):
            um.signing_key({}, folder / "home")


class CargoConfigTest(Base):
    """Cargo reads .cargo/config.toml of every parent folder; the root of C: is writable for all users."""

    def test_finds_a_cargo_folder_above_the_clone(self) -> None:
        clone = TMP / "above" / "inner" / "clone"
        clone.mkdir(parents=True)
        (TMP / "above" / ".cargo").mkdir()
        found = um.ancestor_cargo_configs(clone, cargo_home=TMP / "home" / ".cargo", stop_at=TMP)
        self.assertEqual(found, [(TMP / "above" / ".cargo").resolve()])

    def test_the_clones_own_cargo_folder_and_cargo_home_are_fine(self) -> None:
        clone = TMP / "above" / "clone"
        (clone / ".cargo").mkdir(parents=True)
        home = TMP / "above" / ".cargo"
        home.mkdir()
        self.assertEqual(um.ancestor_cargo_configs(clone, cargo_home=home, stop_at=TMP), [])

    def test_the_verifier_is_not_built_below_a_foreign_cargo_folder(self) -> None:
        clone = TMP / "above" / "clone"
        clone.mkdir(parents=True)
        (TMP / "above" / ".cargo").mkdir()

        def never(*args, **kwargs):
            raise AssertionError("cargo must not start")

        with mock.patch.object(um, "sync_root", return_value=None), mock.patch.object(um.subprocess, "run", never):
            with self.assertRaisesRegex(um.ManifestError, r"\.cargo"):
                um.build_verifier("cargo", root=clone)

    def test_the_child_gets_no_rustc_wrapper(self) -> None:
        env = {"PATH": "x", "RUSTC_WRAPPER": "evil", "cargo_build_rustc_wrapper": "evil",
               "RUSTC_WORKSPACE_WRAPPER": "evil", "RUSTC": "evil", "CARGO_BUILD_RUSTC": "evil",
               "rustflags": "evil", "CARGO_ENCODED_RUSTFLAGS": "evil",
               "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER": "evil", "TAURI_SIGNING_PRIVATE_KEY": "k"}
        self.assertEqual(um.build_environment(env), {"PATH": "x"})


class VerifierTest(Base):
    def test_takes_the_example_from_cargos_own_report(self) -> None:
        lines = [
            "not json",
            json.dumps({"reason": "compiler-artifact", "target": {"name": "other", "kind": ["example"]},
                        "executable": "C:\\x\\other.exe"}),
            json.dumps({"reason": "compiler-artifact",
                        "target": {"name": "verify_update_sig", "kind": ["example"]},
                        "executable": "D:\\target dir\\verify_update_sig.exe"}),
            json.dumps({"reason": "build-finished", "success": True}),
        ]
        self.assertEqual(
            um.verifier_from_cargo_output("\n".join(lines)),
            Path("D:\\target dir\\verify_update_sig.exe"),
        )
        self.assertIsNone(um.verifier_from_cargo_output(lines[0]))

    def test_refuses_a_verifier_that_changed_after_it_was_built(self) -> None:
        program = TMP / "verify.exe"
        program.write_bytes(b"FAKE program")
        verify = um.program_verify(um.Verifier(program, um.sha256_hex(program)))
        program.write_bytes(b"FAKE program, changed")
        installer = self.release()
        self.assertIn("changed after it was built", verify(installer, installer, "k", "1.2.3+45"))

    @unittest.skipUnless(shutil.which("cargo"), "needs cargo on PATH")
    @unittest.skipIf(
        um.sync_root(um.ROOT) is not None,
        "this working copy is a sync root, where the verifier is never built (release clone only)",
    )
    def test_the_built_verifier_accepts_the_right_version_only(self) -> None:
        verifier = um.build_verifier(um.safe_program("cargo"))
        verify = um.program_verify(verifier)
        installer = self.release()
        text = b64(VERSIONED)
        um.verify_text(verify, installer, text, b64(PUBLIC_KEY), "1.2.3+45")
        with self.assertRaisesRegex(um.ManifestError, "1.2.4\\+45"):
            um.verify_text(verify, installer, text, b64(PUBLIC_KEY), "1.2.4+45")
        # As strict as the plugin: a line end after the public key fails.
        with self.assertRaises(um.ManifestError):
            um.verify_text(verify, installer, text, b64(PUBLIC_KEY) + "\n", "1.2.3+45")
        installer.write_bytes(PAYLOAD + b"changed")
        with self.assertRaises(um.ManifestError):
            um.verify_text(verify, installer, text, b64(PUBLIC_KEY), "1.2.3+45")


if __name__ == "__main__":
    unittest.main()
