"""Tests for tools/safe_exec.py and the way the tools start Cargo.

Run: py -3 -m unittest discover tools
"""
import os
import shutil
import subprocess
import sys
import unittest
from pathlib import Path
from unittest import mock

import safe_exec
import third_party_notices as notices

ROOT = Path(__file__).resolve().parent.parent
TMP = ROOT / "tests" / ".tmp" / "safe exec"


class SafeProgramTest(unittest.TestCase):
    def setUp(self) -> None:
        shutil.rmtree(TMP, ignore_errors=True)
        TMP.mkdir(parents=True)
        self.addCleanup(shutil.rmtree, TMP, True)

    def test_a_program_inside_a_forbidden_folder_is_refused(self) -> None:
        planted = TMP / "bin" / "cargo.exe"
        with mock.patch.object(safe_exec.shutil, "which", return_value=str(planted)):
            with self.assertRaisesRegex(safe_exec.UnsafeProgram, "refusing to run it"):
                safe_exec.safe_program("cargo", (TMP,))

    def test_a_program_that_is_not_on_path_is_named(self) -> None:
        with mock.patch.object(safe_exec.shutil, "which", return_value=None):
            with self.assertRaisesRegex(safe_exec.UnsafeProgram, "cargo is not on PATH"):
                safe_exec.safe_program("cargo", (TMP,))

    @unittest.skipUnless(sys.platform == "win32" and shutil.which("cargo"), "needs Windows and cargo")
    def test_a_program_planted_in_the_working_folder_is_not_found(self) -> None:
        # hostname.exe stands in for a planted cargo.exe: harmless, and the test never starts it.
        planted = TMP / "cargo.exe"
        shutil.copy(Path(os.environ["SystemRoot"]) / "System32" / "hostname.exe", planted)
        cwd = os.getcwd()
        os.chdir(TMP)
        self.addCleanup(os.chdir, cwd)
        with mock.patch.dict(os.environ):
            os.environ.pop("NoDefaultCurrentDirectoryInExePath", None)
            found = safe_exec.safe_program("cargo", (Path.cwd(), ROOT))
        self.assertNotEqual(Path(found).resolve(), planted.resolve())


class CargoStartTest(unittest.TestCase):
    def test_cargo_runs_by_absolute_path(self) -> None:
        captured = {}

        def fake_run(argv, **kwargs):
            captured["argv"] = argv
            return subprocess.CompletedProcess(argv, 0, stdout="", stderr="")

        with mock.patch.object(notices.subprocess, "run", fake_run), mock.patch.object(
            notices.safe_exec, "safe_program", return_value=os.path.abspath("elsewhere-cargo")
        ):
            notices.cargo(["metadata"])
        self.assertTrue(os.path.isabs(captured["argv"][0]), captured["argv"])

    def test_cargo_in_the_working_folder_is_never_started(self) -> None:
        planted = TMP / "cargo.exe"
        with mock.patch.object(safe_exec.shutil, "which", return_value=str(planted)):
            with self.assertRaises(SystemExit) as stop:
                notices.cargo(["metadata"])
        self.assertIn("refusing to run it", str(stop.exception))


if __name__ == "__main__":
    unittest.main()
