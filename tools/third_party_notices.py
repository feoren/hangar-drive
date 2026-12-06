"""Writes THIRD_PARTY_NOTICES.md: every third-party component the app and the server ship, with
its license, its copyright holders and the full license texts.

What "shipped" means:
- Crates: what the binaries link. `cargo tree -e normal,no-proc-macro` per target of APP_TARGETS
  (the app, package `hangar-drive`) and SERVER_TARGETS (the server image, package
  `hangar-drive-server`). Dev and build dependencies are left out, and so are proc macros and
  everything only they pull: all of these run at build time and leave no code of their own in a
  binary. `cargo tree` resolves the features of the one package, as its build does.
- npm packages: what Vite bundles into the window: the `dependencies` of package.json and theirs,
  plus the two build tools whose runtime code ends up in the bundle (BUNDLED_TOOLS).
- Other components (tools/third_party/components.toml): the Rust standard library, musl in the
  server image and Microsoft's WebView2 loader in the Windows app.

The texts come from the packages themselves: the crates in Cargo's registry, the packages in
node_modules, and the copies under tools/third_party/. Of a package under a choice of licenses
(`MIT OR Apache-2.0`) only the license used is shown, the first of PREFERENCE; NOTICE files are
always shown. Equal license texts are printed once; the copyright lines at their top stay with
each package.

The script runs Cargo with `--offline` and never touches the network: the crates of every target
must be in Cargo's cache (`cargo fetch --locked`) and node_modules installed
(`pnpm install --frozen-lockfile`); otherwise it says so and exits with 2. The output only
depends on Cargo.lock, pnpm-lock.yaml and those sources, so every platform writes the same bytes.

Run from the repository root:
    py -3 tools/third_party_notices.py          # writes THIRD_PARTY_NOTICES.md
    py -3 tools/third_party_notices.py --check  # fails when the file is out of date
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tomllib
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path

# The tools run from a synced working copy: no bytecode there (it would reach every device).
# The folder of this script is added by hand because `python -I` leaves it out.
sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import safe_exec  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "THIRD_PARTY_NOTICES.md"
EXTRAS = ROOT / "tools" / "third_party" / "components.toml"
APP_PACKAGE = "hangar-drive"
SERVER_PACKAGE = "hangar-drive-server"
# The platforms the app is built for (Windows ships today; macOS and Linux are built in CI and
# planned), and the two architectures of the server image (server/Dockerfile, static musl).
APP_TARGETS = {
    "x86_64-pc-windows-msvc": "Windows",
    "aarch64-apple-darwin": "macOS",
    "x86_64-apple-darwin": "macOS",
    "x86_64-unknown-linux-gnu": "Linux",
}
SERVER_TARGETS = {"x86_64-unknown-linux-musl": "amd64", "aarch64-unknown-linux-musl": "arm64"}
PLATFORM_ORDER = ("Windows", "macOS", "Linux")
# Vite puts its module preload helper and Rolldown its CommonJS interop into the bundle; the path
# is how each is found from the repository root (pnpm does not hoist Rolldown).
BUNDLED_TOOLS = (("vite",), ("vite", "rolldown"))
# Of a choice of licenses, the first of these that the package offers is the one used: the
# allowlist of deny.toml first, then the exceptions of ADR 0001, section 8.
PREFERENCE = (
    "MIT",
    "Apache-2.0",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "Unicode-3.0",
    "Apache-2.0 WITH LLVM-exception",
    "MPL-2.0",
    "BSL-1.0",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
)
# "third-party": Rolldown's THIRD-PARTY-LICENSE holds the licenses of the Rollup and esbuild code
# its runtime helpers (in the bundle) come from.
LICENSE_FILE_PREFIXES = (
    "license",
    "licence",
    "copying",
    "copyright",
    "unlicense",
    "notice",
    "third-party",
)
# What identifies a license in a text (whitespace collapsed). BSD-2-Clause is BSD without the
# endorsement clause, so it is told apart in classify().
SIGNATURES = (
    ("MIT", r"Permission is hereby granted, free of charge, to any person obtaining a copy"),
    ("Apache-2.0", r"Apache License,? Version 2\.0"),
    ("BSD", r"Redistribution and use in source and binary forms"),
    ("ISC", r"Permission to use, copy, modify, and(/or)? distribute this software for any purpose"),
    ("Zlib", r"This software is provided 'as-is', without any express or implied warranty"),
    ("Unicode-3.0", r"UNICODE LICENSE V3"),
    ("MPL-2.0", r"Mozilla Public License,? [Vv]ersion 2\.0"),
    ("BSL-1.0", r"Boost Software License"),
    ("CC0-1.0", r"CC0 1\.0 Universal|Creative Commons Legal Code"),
    ("CDLA-Permissive-2.0", r"Community Data License Agreement"),
    ("Unlicense", r"This is free and unencumbered software released into the public domain"),
)
# "(c)" only with a year: Apache-2.0 section 4 has a clause "(c) You must retain ...".
COPYRIGHT_LINE = re.compile(r"^\s*(copyright\b|\(c\)\s*\d|©)", re.IGNORECASE)
# A template line, such as the one in the appendix of the Apache License, holds no notice.
PLACEHOLDER = re.compile(
    r"<year>|\[yyyy\]|\{yyyy\}|<copyright holders?>|\[name of copyright owner\]|"
    r"\{name of copyright owner\}|<owner>",
    re.IGNORECASE,
)
# Vite's LICENSE.md appends the licenses of the libraries inside its build tool; none of them is
# in the bundle, only Vite's own helper code.
BUNDLED_DEPENDENCIES_HEADING = re.compile(r"^#+ Licenses of bundled dependencies", re.MULTILINE)
EMAIL = re.compile(r"\s*<[^<>@\s]+@[^<>\s]+>")


class MissingSources(Exception):
    """A source the notices are read from is not on this machine."""


@dataclass
class Component:
    kind: str  # "crate", "npm" or "other"
    name: str
    version: str
    license: str
    shipped: str
    source: str
    directory: Path
    repository: str = ""
    authors: tuple[str, ...] = ()
    extra_files: tuple[str, ...] = ()
    extra_copyright: tuple[str, ...] = ()
    note: str = ""
    # Set by render(): what is printed for the component.
    used: tuple[str, ...] = ()
    copyright: list[str] = field(default_factory=list)
    copyright_from: str = ""
    texts: list[int] = field(default_factory=list)
    notices: list[tuple[str, str]] = field(default_factory=list)

    @property
    def key(self) -> str:
        return f"{self.name}@{self.version}"


# --- License expressions -------------------------------------------------------------------------


def alternatives(expression: str) -> list[frozenset[str]]:
    """The SPDX expression as its alternatives, each the set of licenses that apply together.
    The old slash notation (`MIT/Apache-2.0`) counts as OR."""
    tokens = re.findall(r"\(|\)|[^\s()/]+|/", expression)
    position = 0

    def peek() -> str | None:
        return tokens[position] if position < len(tokens) else None

    def take() -> str:
        nonlocal position
        position += 1
        return tokens[position - 1]

    def either() -> list[frozenset[str]]:
        result = both()
        while peek() in ("OR", "/"):
            take()
            result = result + both()
        return result

    def both() -> list[frozenset[str]]:
        result = single()
        while peek() == "AND":
            take()
            right = single()
            result = [a | b for a in result for b in right]
        return result

    def single() -> list[frozenset[str]]:
        token = take()
        if token == "(":
            inner = either()
            take()
            return inner
        if peek() == "WITH":
            take()
            token = f"{token} WITH {take()}"
        return [frozenset([token])]

    if not tokens:
        return [frozenset()]
    return either()


def rank(license_id: str) -> int:
    return PREFERENCE.index(license_id) if license_id in PREFERENCE else len(PREFERENCE)


def chosen(expression: str) -> tuple[str, ...]:
    """The licenses the package is used under: the alternative of the most preferred licenses."""
    best = min(
        alternatives(expression),
        key=lambda a: (max((rank(x) for x in a), default=0), sum(rank(x) for x in a), sorted(a)),
    )
    return tuple(sorted(best, key=lambda x: (rank(x), x)))


def classify(text: str) -> frozenset[str]:
    flat = " ".join(text.split())
    found = {name for name, pattern in SIGNATURES if re.search(pattern, flat)}
    if "BSD" in found:
        found.discard("BSD")
        endorsement = re.search(r"Neither the name|may not be used to endorse", flat)
        found.add("BSD-3-Clause" if endorsement else "BSD-2-Clause")
    return frozenset(found)


def covers(classes: frozenset[str], license_id: str) -> bool:
    base = license_id.split(" WITH ")[0]
    return license_id in classes or base in classes


# --- Texts ---------------------------------------------------------------------------------------


def normalized(text: str) -> str:
    text = text.lstrip("\ufeff").replace("\r\n", "\n").replace("\r", "\n")
    return "\n".join(line.rstrip() for line in text.split("\n")).strip("\n")


def read_text(path: Path) -> str:
    data = path.read_bytes()
    try:
        return normalized(data.decode("utf-8"))
    except UnicodeDecodeError:
        return normalized(data.decode("latin-1"))


def is_copyright(line: str) -> bool:
    if not COPYRIGHT_LINE.match(line) or PLACEHOLDER.search(line):
        return False
    return bool(re.search(r"\d|©|\(c\)", line, re.IGNORECASE))


def copyright_like(line: str) -> bool:
    """A copyright line or a template of one."""
    return is_copyright(line) or bool(COPYRIGHT_LINE.match(line) and PLACEHOLDER.search(line))


def split_header(text: str) -> tuple[list[str], str]:
    """The copyright lines at the top of a license text, and the text below them. A short title
    above them ("MIT License") goes with the header; a text that starts with anything else keeps
    its first line, and its copyright lines further down stay where they are."""
    lines = text.split("\n")
    copyrights: list[str] = []
    titles = 0
    index = 0
    while index < len(lines):
        line = lines[index].strip()
        if not line:
            index += 1
            continue
        if copyright_like(line):
            if is_copyright(line):
                copyrights.append(line)
            index += 1
            # Continuations: "All rights reserved." and indented lines after an open line.
            while index < len(lines):
                follow = lines[index]
                if re.match(r"\s*all rights reserved", follow, re.IGNORECASE) or (
                    follow.startswith(("  ", "\t"))
                    and follow.strip()
                    and re.search(r"(,|\band|&)$", lines[index - 1].strip())
                ):
                    if copyrights:
                        copyrights[-1] += " " + follow.strip()
                    index += 1
                    continue
                break
            continue
        is_title = (
            not copyrights
            and titles < 2
            and len(line) <= 60
            and not line.endswith(".")
            and not classify(line)
        )
        if is_title and any(copyright_like(x.strip()) for x in lines[index + 1 : index + 4]):
            titles += 1
            index += 1
            continue
        break
    if not copyrights and not any(PLACEHOLDER.search(x) for x in lines[:index]):
        return [], text
    return copyrights, "\n".join(lines[index:]).strip("\n")


def text_key(body: str) -> str:
    return " ".join(body.split())


def license_files(directory: Path, extra: tuple[str, ...]) -> list[Path]:
    # Sorted by the name as a string: Windows paths compare without case, which would order the
    # texts differently than on Linux and macOS.
    files = sorted(
        (
            f
            for f in directory.iterdir()
            if f.is_file() and f.name.lower().startswith(LICENSE_FILE_PREFIXES)
        ),
        key=lambda f: f.name,
    )
    for name in extra:
        path = directory / name
        if not path.is_file():
            raise SystemExit(f"{directory.name}: the added license file {name} does not exist")
        files.append(path)
    return files


# --- Sources -------------------------------------------------------------------------------------


def cargo(args: list[str]) -> str:
    # By absolute path: on Windows a bare `cargo` would start a cargo.exe of the working folder,
    # which is a synced folder that other devices write to.
    try:
        program = safe_exec.safe_program("cargo", (Path.cwd(), ROOT))
    except safe_exec.UnsafeProgram as error:
        raise SystemExit(str(error)) from None
    try:
        result = subprocess.run(
            [program, *args, "--locked", "--offline"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            encoding="utf-8",
        )
    except FileNotFoundError:
        raise SystemExit("cargo is not on PATH") from None
    if result.returncode != 0:
        if "offline" in result.stderr or "download" in result.stderr:
            raise MissingSources(
                "Cargo has not fetched every crate of the lock file: run `cargo fetch --locked`.\n"
                + result.stderr
            )
        raise SystemExit(f"cargo {' '.join(args)} failed:\n{result.stderr}")
    return result.stdout


def tree(package: str, target: str) -> set[tuple[str, str]]:
    """The registry crates a build of the package for the target links."""
    out = cargo(
        [
            "tree",
            "--package",
            package,
            "--target",
            target,
            "--edges",
            "normal,no-proc-macro",
            "--prefix",
            "none",
            "--format",
            "{p}",
        ]
    )
    crates = set()
    for line in out.splitlines():
        line = line.removesuffix(" (*)").strip()
        match = re.fullmatch(r"(\S+) v(\S+)", line)
        # A workspace member carries its path in parentheses; it is this project's own code.
        if match:
            crates.add((match.group(1), match.group(2)))
    return crates


def shipped_label(app: list[str], server: list[str]) -> str:
    parts = []
    if app:
        platforms = [p for p in PLATFORM_ORDER if p in app]
        parts.append(f"App ({', '.join(platforms)})")
    if server:
        every = len(server) == len(SERVER_TARGETS)
        parts.append("Server" if every else f"Server ({', '.join(server)})")
    return ", ".join(parts)


def crate_components(extras: dict) -> list[Component]:
    metadata = json.loads(cargo(["metadata", "--format-version", "1"]))
    packages = {
        (p["name"], p["version"]): p
        for p in metadata["packages"]
        if (p.get("source") or "").startswith("registry+")
    }
    where: dict[tuple[str, str], tuple[list[str], list[str]]] = {}
    for target, platform in APP_TARGETS.items():
        for crate in tree(APP_PACKAGE, target):
            app = where.setdefault(crate, ([], []))[0]
            if platform not in app:
                app.append(platform)
    for target, arch in SERVER_TARGETS.items():
        for crate in tree(SERVER_PACKAGE, target):
            where.setdefault(crate, ([], []))[1].append(arch)
    additions = extras.get("crate", {})
    unused = set(additions) - {f"{n}@{v}" for n, v in where}
    if unused:
        raise SystemExit(f"components.toml adds to crates that are not shipped: {sorted(unused)}")
    components = []
    for crate in sorted(where):
        if crate not in packages:
            continue  # a workspace member
        p = packages[crate]
        addition = additions.get(f"{crate[0]}@{crate[1]}", {})
        components.append(
            Component(
                kind="crate",
                name=p["name"],
                version=p["version"],
                license=p.get("license") or "",
                shipped=shipped_label(*where[crate]),
                source=f"https://crates.io/crates/{p['name']}/{p['version']}",
                directory=Path(p["manifest_path"]).parent,
                repository=p.get("repository") or "",
                authors=tuple(p.get("authors") or ()),
                extra_files=tuple(addition.get("files", ())),
                extra_copyright=tuple(addition.get("copyright", ())),
                note=addition.get("note", ""),
            )
        )
    return components


def node_resolve(name: str, start: Path) -> Path:
    """Node's lookup of a package from a folder: node_modules of the folder and its parents, up
    to the repository root; pnpm's links are followed to the real folder."""
    for folder in (start, *start.parents):
        if folder.name != "node_modules":
            candidate = folder / "node_modules" / name
            if (candidate / "package.json").is_file():
                return Path(os.path.realpath(candidate))
        if folder == ROOT:
            break
    where = start.relative_to(ROOT).as_posix() if start.is_relative_to(ROOT) else start.name
    raise MissingSources(
        f"npm package {name} not found from {where or '.'}: run `pnpm install --frozen-lockfile`."
    )


def npm_components() -> list[Component]:
    root_manifest = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
    # The window is the same on every platform.
    shipped = shipped_label(list(PLATFORM_ORDER), [])
    found: dict[str, Path] = {}
    for chain in BUNDLED_TOOLS:
        folder = ROOT
        for name in chain:
            folder = node_resolve(name, folder)
        found[str(folder)] = folder
    stack = [(name, ROOT) for name in sorted(root_manifest.get("dependencies", {}))]
    while stack:
        name, start = stack.pop()
        folder = node_resolve(name, start)
        if str(folder) in found:
            continue
        found[str(folder)] = folder
        manifest = json.loads((folder / "package.json").read_text(encoding="utf-8"))
        for dependency in sorted(manifest.get("dependencies", {})):
            stack.append((dependency, folder))
    components = []
    for folder in found.values():
        manifest = json.loads((folder / "package.json").read_text(encoding="utf-8"))
        author = manifest.get("author")
        if isinstance(author, dict):
            author = author.get("name")
        repository = manifest.get("repository")
        if isinstance(repository, dict):
            repository = repository.get("url")
        license_field = manifest.get("license")
        if isinstance(license_field, dict):
            license_field = license_field.get("type")
        components.append(
            Component(
                kind="npm",
                name=manifest["name"],
                version=manifest["version"],
                license=license_field or "",
                shipped=shipped,
                source=f"https://www.npmjs.com/package/{manifest['name']}/v/{manifest['version']}",
                directory=folder,
                repository=(repository or "").removeprefix("git+"),
                authors=(author,) if author else (),
            )
        )
    return sorted(components, key=lambda c: (c.name, c.version))


def other_components(extras: dict) -> list[Component]:
    return [
        Component(
            kind="other",
            name=entry["name"],
            version=entry["version"],
            license=entry["license"],
            shipped=entry["shipped"],
            source=entry["source"],
            directory=EXTRAS.parent,
            extra_files=tuple(entry["files"]),
            extra_copyright=tuple(entry.get("copyright", ())),
            note=entry.get("note", ""),
            used=(entry["used"],),
        )
        for entry in extras.get("component", [])
    ]


def load_extras() -> dict:
    with EXTRAS.open("rb") as f:
        return tomllib.load(f)


# --- Rendering -----------------------------------------------------------------------------------


def selected_files(component: Component) -> list[tuple[Path, str, frozenset[str]]]:
    """The license and notice files shown for the component, with their text and licenses."""
    if component.kind == "other":
        files = [component.directory / name for name in component.extra_files]
    else:
        files = license_files(component.directory, component.extra_files)
    added = {component.directory / name for name in component.extra_files}
    result = []
    for path in files:
        if path.suffix.lower() == ".spdx" and path not in added:
            continue  # an SPDX document: metadata about the package, no license text
        text = read_text(path)
        if component.kind == "npm":
            cut = BUNDLED_DEPENDENCIES_HEADING.search(text)
            if cut:
                text = text[: cut.start()].rstrip("\n")
        result.append((path, text, classify(text)))
    if component.kind == "other":
        return result
    # A text under a license the package is not used under (LICENSE-APACHE beside LICENSE-MIT) is
    # left out. A text that names no license it knows is a pointer ("see LICENSE-MIT") and only
    # kept when the known texts do not cover the licenses used.
    kept = [
        f
        for f in result
        if f[0] in added
        or is_notice(f[0])
        or (f[2] and any(covers(f[2], used) for used in component.used))
    ]
    known = frozenset().union(*(f[2] for f in kept))
    if all(covers(known, used) for used in component.used):
        return kept
    return [f for f in result if f in kept or not f[2]]


def is_notice(path: Path) -> bool:
    return path.name.lower().startswith("notice")


def fenced(text: str) -> list[str]:
    """The text as a code block whose fence no backtick run inside it can close."""
    longest = max((len(run) for run in re.findall(r"`+", text)), default=0)
    fence = "`" * max(3, longest + 1)
    return [fence + "text", text, fence]


def render(components: list[Component]) -> str:
    for c in components:
        if c.kind != "other":
            c.used = chosen(c.license)

    # First pass: every license text, to find the usual text of a license for the packages that
    # ship none of their own.
    files_of: dict[str, list[tuple[Path, str, frozenset[str]]]] = {}
    usual: dict[str, Counter[str]] = {}
    body_of: dict[str, str] = {}
    for c in components:
        files_of[c.key + c.kind] = selected_files(c)
        for path, text, classes in files_of[c.key + c.kind]:
            if is_notice(path):
                continue
            _, body = split_header(text)
            key = text_key(body)
            body_of.setdefault(key, body)
            if len(classes) == 1:
                usual.setdefault(next(iter(classes)), Counter())[key] += 1

    def usual_text(license_id: str) -> str | None:
        counts = usual.get(license_id) or usual.get(license_id.split(" WITH ")[0])
        if not counts:
            return None
        return min(counts, key=lambda k: (-counts[k], k))

    distinct: list[str] = []

    def number(key: str) -> int:
        if key not in distinct:
            distinct.append(key)
        return distinct.index(key) + 1

    for c in components:
        covered: set[str] = set()
        body_copyrights: list[str] = []
        for path, text, classes in files_of[c.key + c.kind]:
            label = path.relative_to(c.directory).as_posix()
            if is_notice(path):
                c.notices.append((label, text))
                continue
            copyrights, body = split_header(text)
            c.copyright += [x for x in copyrights if x not in c.copyright]
            body_copyrights += [line.strip() for line in body.split("\n") if is_copyright(line.strip())]
            covered.update(classes)
            if body.strip():
                n = number(text_key(body))
                if n not in c.texts:
                    c.texts.append(n)
        left_out: list[str] = []
        if c.kind != "other":
            # A copyright notice belongs to the package, not to one of its licenses: the holders
            # named in a file left out above (the BSD text of a package used under MIT, a pointer
            # file with the holders on top) are kept all the same.
            shown = {path for path, _, _ in files_of[c.key + c.kind]}
            for path in license_files(c.directory, c.extra_files):
                if path in shown or path.suffix.lower() == ".spdx":
                    continue
                copyrights, body = split_header(read_text(path))
                left_out += copyrights
                left_out += [x.strip() for x in body.split("\n") if is_copyright(x.strip())]
            for used in c.used:
                if covers(frozenset(covered), used):
                    continue
                key = usual_text(used)
                if key is None:
                    raise SystemExit(f"{c.key}: no text of {used} in its files or any other package")
                n = number(key)
                if n not in c.texts:
                    c.texts.append(n)
        if not c.copyright:
            c.copyright = list(dict.fromkeys(body_copyrights))
        c.copyright += [x for x in (*left_out, *c.extra_copyright) if x not in c.copyright]
        if c.copyright:
            c.copyright_from = "license"
        elif c.authors:
            c.copyright = [EMAIL.sub("", a).strip() for a in c.authors]
            c.copyright_from = "authors"
        else:
            c.copyright_from = "none"

    crates = [c for c in components if c.kind == "crate"]
    npm = [c for c in components if c.kind == "npm"]
    other = [c for c in components if c.kind == "other"]
    app_targets = ", ".join(f"`{t}`" for t in APP_TARGETS)
    server_targets = ", ".join(f"`{t}`" for t in SERVER_TARGETS)
    out = [
        "# Third-party notices",
        "",
        "Hangar Drive is MIT licensed. The desktop app and the server are built from the",
        "third-party components below. Each is listed with its license, its copyright holders and",
        "the full text of its license; equal texts are printed once, at the end. Every component",
        "is used unmodified; its complete source is at the address given.",
        "",
        "A component offered under a choice of licenses is used under the one named as used.",
        "For the components under the Mozilla Public License 2.0, the address given is where the",
        "source of the covered files is available (MPL-2.0, section 3.2). No file of Hangar Drive",
        "itself is covered by the MPL.",
        "",
        "The list holds what the binaries contain:",
        "",
        f"- the Rust crates the app links on {app_targets};",
        f"- the Rust crates the server links on {server_targets};",
        "- the npm packages bundled into the app's window, and the build tools whose code the",
        "  bundle contains;",
        '- the components under "Other components".',
        "",
        "Development and build dependencies and procedural macros are left out: they run at build",
        "time and leave no code of their own in a binary. One file serves every platform; \"Shipped",
        'in" names where each component is.',
        "",
        "This file is generated by `tools/third_party_notices.py`; do not edit it by hand.",
        "",
        f"{len(crates)} Rust crates, {len(npm)} npm packages, {len(other)} other components, "
        f"{len(distinct)} distinct license texts.",
        "",
        "| Component | Version | License | Shipped in |",
        "| --------- | ------- | ------- | ---------- |",
    ]
    for c in components:
        out.append(f"| {c.name} | {c.version} | {c.license} | {c.shipped} |")
    out.append("")
    for title, group in (("Rust crates", crates), ("npm packages", npm), ("Other components", other)):
        out += [f"## {title}", ""]
        for c in group:
            out += [f"### {c.name} {c.version}", ""]
            used = " AND ".join(c.used)
            out.append(f"- License: {c.license}" + ("" if used == c.license else f", used under {used}"))
            out.append(f"- Shipped in: {c.shipped}")
            out.append(f"- Source: <{c.source}>")
            if c.repository and c.repository != c.source:
                out.append(f"- Repository: <{c.repository}>")
            if c.copyright_from == "authors":
                out.append("- Copyright: the authors named in the package: " + "; ".join(c.copyright))
            elif c.copyright_from == "none":
                out.append("- Copyright: the package names no holder; they are the authors of its source.")
            else:
                out.append("- Copyright:")
                out += [f"  - {line}" for line in c.copyright]
            links = ", ".join(f"[text {n}](#license-text-{n})" for n in c.texts)
            out.append(f"- License text: {links}")
            if c.note:
                out.append(f"- Note: {c.note}")
            out.append("")
            for label, text in c.notices:
                out += [f"Notice file `{label}`:", "", *fenced(text), ""]
    out += ["## License texts", ""]
    for index, key in enumerate(distinct, start=1):
        users = ", ".join(f"{c.name} {c.version}" for c in components if index in c.texts)
        out += [
            f'<a id="license-text-{index}"></a>',
            "",
            f"### License text {index}",
            "",
            f"Used by: {users}.",
            "",
            *fenced(body_of[key]),
            "",
        ]
    return "\n".join(out)


def generate() -> str:
    extras = load_extras()
    return render(crate_components(extras) + npm_components() + other_components(extras))


def main(argv: list[str]) -> int:
    try:
        content = generate()
    except MissingSources as missing:
        print(missing, file=sys.stderr)
        return 2
    if "--check" in argv:
        current = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
        if current != content:
            print(f"{OUTPUT.name} is out of date: run py -3 tools/third_party_notices.py", file=sys.stderr)
            return 1
        return 0
    OUTPUT.write_text(content, encoding="utf-8", newline="\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
