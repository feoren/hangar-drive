"""The tools run from a synced working copy: running them must leave no bytecode behind.

Run: py -3 -m unittest discover tools
"""
import os
import shutil
import subprocess
import sys
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
TMP = TOOLS.parent / "tests" / ".tmp" / "no bytecode"
# The public scripts and the modules they import.
SCRIPTS = ("update_manifest.py", "third_party_notices.py")
MODULES = ("safe_exec.py",)


class NoBytecodeTest(unittest.TestCase):
    def test_running_a_tool_writes_no_pyc_next_to_it(self) -> None:
        # A copy, because the tools folder itself already holds what `unittest discover` imported.
        shutil.rmtree(TMP, ignore_errors=True)
        copy = TMP / "tools"
        copy.mkdir(parents=True)
        self.addCleanup(shutil.rmtree, TMP, True)
        for name in SCRIPTS + MODULES:
            shutil.copy(TOOLS / name, copy / name)
        # Without -B and without PYTHONDONTWRITEBYTECODE: the tools must switch writing off themselves.
        env = {k: v for k, v in os.environ.items() if k != "PYTHONDONTWRITEBYTECODE"}
        for script in SCRIPTS:
            argv = [sys.executable, "-I", str(copy / script)]
            if script == "update_manifest.py":
                argv.append("--help")
            subprocess.run(argv, cwd=TMP, env=env, stdin=subprocess.DEVNULL,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=120, check=False)
        self.assertEqual(list(copy.rglob("*.pyc")), [])


if __name__ == "__main__":
    unittest.main()
