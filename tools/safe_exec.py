"""Finds the programs the tools start, never one that a synced folder could carry.

The repository folder is synced between devices, so a program placed in it (or in the working
folder) arrives on every device without git seeing it. On Windows a bare program name also
matches the current folder first. Every tool starts external programs by the absolute path this
module returns, as an argv list, never through a shell.
"""
import os
import shutil
from pathlib import Path


class UnsafeProgram(Exception):
    """A program that is missing or lies where it must not be run from."""


def safe_program(name, forbidden_folders):
    """The absolute path of `name` from PATH, never from one of `forbidden_folders`.

    NoDefaultCurrentDirectoryInExePath switches off the current-folder lookup of Windows for this
    process (and for the children that inherit it). The program is run under the name PATH found,
    not its link target: on Linux and macOS ~/.cargo/bin/cargo links to rustup, which picks the
    tool by that name. Both the link and its target must lie outside every forbidden folder.
    """
    os.environ["NoDefaultCurrentDirectoryInExePath"] = "1"
    found = shutil.which(name)
    if found is None:
        raise UnsafeProgram(f"{name} is not on PATH")
    path = Path(found).absolute()
    for candidate in (path, path.resolve()):
        for folder in forbidden_folders:
            folder = Path(folder).resolve()
            if candidate == folder or folder in candidate.parents:
                raise UnsafeProgram(
                    f"{name} resolves to {candidate}, inside {folder}; refusing to run it"
                )
    return str(path)
