"""Tests for tools/third_party_notices.py and the release files it feeds.

Run: py -3 -m unittest discover tools
"""

import json
import re
import shutil
import tomllib
import unittest
from pathlib import Path

import third_party_notices as notices

ROOT = Path(__file__).resolve().parent.parent
TMP = ROOT / "tests" / ".tmp" / "notices"

MIT_BODY = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software, to deal in the Software without restriction.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND."""
APACHE = """                                 Apache License
                           Version 2.0, January 2004

   (c) You must retain, in the Source form of any Derivative Works

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");"""


def package(
    name: str,
    license: str,
    files: dict[str, str],
    kind: str = "crate",
    authors: tuple[str, ...] = (),
) -> notices.Component:
    directory = TMP / name
    directory.mkdir(parents=True, exist_ok=True)
    for file_name, text in files.items():
        (directory / file_name).write_text(text, encoding="utf-8")
    return notices.Component(
        kind=kind,
        name=name,
        version="1.0.0",
        license=license,
        shipped="App (Windows)",
        source=f"https://example.org/{name}",
        directory=directory,
        authors=authors,
    )


def entry(out: str, name: str) -> str:
    match = re.search(rf"\n### {re.escape(name)} 1\.0\.0\n\n(.*?)\n\n", out, re.S)
    assert match, name
    return match.group(1)


class ExpressionTest(unittest.TestCase):
    def test_a_choice_takes_the_most_preferred_license(self) -> None:
        self.assertEqual(notices.chosen("MIT OR Apache-2.0"), ("MIT",))
        self.assertEqual(notices.chosen("Apache-2.0 OR MIT"), ("MIT",))
        self.assertEqual(notices.chosen("Unlicense/MIT"), ("MIT",))
        self.assertEqual(notices.chosen("CC0-1.0 OR MIT-0 OR Apache-2.0"), ("Apache-2.0",))
        self.assertEqual(
            notices.chosen("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT"), ("MIT",)
        )

    def test_licenses_that_apply_together_are_all_used(self) -> None:
        self.assertEqual(notices.chosen("Apache-2.0 AND ISC"), ("Apache-2.0", "ISC"))
        self.assertEqual(
            notices.chosen("(MIT OR Apache-2.0) AND Unicode-3.0"), ("MIT", "Unicode-3.0")
        )
        self.assertEqual(notices.chosen("MPL-2.0"), ("MPL-2.0",))


class TextTest(unittest.TestCase):
    def test_a_text_is_classified_by_its_wording(self) -> None:
        self.assertEqual(notices.classify(MIT_BODY), {"MIT"})
        boost = "Boost Software License - Version 1.0\n\nPermission is hereby granted, free of charge, to any person or organization obtaining a copy"
        self.assertEqual(notices.classify(boost), {"BSL-1.0"})
        bsd = "Redistribution and use in source and binary forms, with or without modification"
        self.assertEqual(notices.classify(bsd), {"BSD-2-Clause"})
        self.assertEqual(notices.classify(bsd + "\nNeither the name of the copyright holder"), {"BSD-3-Clause"})
        self.assertEqual(notices.classify("Licensed under either of Apache or MIT."), frozenset())

    def test_the_copyright_lines_on_top_are_split_from_the_text(self) -> None:
        text = "MIT License\n\nCopyright (c) 2020 Ada\nCopyright (c) 2021 Bob,\n  and Carol\n\n" + MIT_BODY
        copyrights, body = notices.split_header(text)
        self.assertEqual(copyrights, ["Copyright (c) 2020 Ada", "Copyright (c) 2021 Bob, and Carol"])
        self.assertEqual(body, MIT_BODY)
        copyrights, body = notices.split_header("Copyright 2016 Eve.\nAll rights reserved.\n\n" + MIT_BODY)
        self.assertEqual(copyrights, ["Copyright 2016 Eve. All rights reserved."])

    def test_a_template_line_is_no_notice(self) -> None:
        copyrights, body = notices.split_header("MIT License\n\nCopyright (c) <year> <copyright holders>\n\n" + MIT_BODY)
        self.assertEqual(copyrights, [])
        self.assertEqual(body, MIT_BODY)
        # The Apache text keeps its appendix, and its clause "(c)" is no copyright line.
        copyrights, body = notices.split_header(APACHE)
        self.assertEqual(copyrights, [])
        self.assertEqual(body, APACHE)
        self.assertFalse(notices.is_copyright("(c) You must retain, in the Source form"))

    def test_a_fence_outlasts_the_backticks_inside(self) -> None:
        self.assertEqual(notices.fenced("plain"), ["```text", "plain", "```"])
        self.assertEqual(notices.fenced("a ```` b")[0], "`````text")

    def test_line_endings_and_a_byte_order_mark_do_not_matter(self) -> None:
        self.assertEqual(notices.normalized("\ufeffa  \r\nb\r\n\r\n"), "a\nb")


class RenderTest(unittest.TestCase):
    def setUp(self) -> None:
        shutil.rmtree(TMP, ignore_errors=True)

    def tearDown(self) -> None:
        shutil.rmtree(TMP, ignore_errors=True)

    def test_equal_texts_are_printed_once_and_the_holders_stay_with_each_package(self) -> None:
        out = notices.render(
            [
                package("ada", "MIT", {"LICENSE": "Copyright (c) 2020 Ada\n\n" + MIT_BODY}),
                package("bob", "MIT OR Apache-2.0", {
                    "LICENSE-MIT": "MIT License\n\nCopyright (c) 2021 Bob\n\n" + MIT_BODY,
                    "LICENSE-APACHE": APACHE,
                }),
            ]
        )
        self.assertEqual(out.count("Permission is hereby granted"), 1)
        self.assertIn("Copyright (c) 2020 Ada", entry(out, "ada"))
        self.assertIn("Copyright (c) 2021 Bob", entry(out, "bob"))
        self.assertIn("used under MIT", entry(out, "bob"))
        # Bob is used under MIT, so the Apache text he also ships is left out.
        self.assertNotIn("Apache License", out)
        self.assertIn("Used by: ada 1.0.0, bob 1.0.0.", out)
        self.assertIn("| bob | 1.0.0 | MIT OR Apache-2.0 | App (Windows) |", out)

    def test_a_package_without_a_license_file_takes_the_usual_text_and_its_authors(self) -> None:
        out = notices.render(
            [
                package("ada", "MIT", {"LICENSE": "Copyright (c) 2020 Ada\n\n" + MIT_BODY}),
                package("bare", "Zlib OR MIT", {}, authors=("Dana <dana@example.org>",)),
                package("nobody", "MIT", {}),
            ]
        )
        self.assertIn("[text 1](#license-text-1)", entry(out, "bare"))
        self.assertIn("the authors named in the package: Dana", entry(out, "bare"))
        self.assertNotIn("dana@example.org", out)
        self.assertIn("names no holder", entry(out, "nobody"))

    def test_a_package_without_any_text_of_its_license_fails_loudly(self) -> None:
        with self.assertRaises(SystemExit):
            notices.render([package("lonely", "BSL-1.0", {})])

    def test_a_notice_file_is_shown_whole_and_a_covered_pointer_is_left_out(self) -> None:
        out = notices.render(
            [
                package("apache", "Apache-2.0", {
                    "LICENSE": "This crate is licensed under the terms in LICENSE-APACHE.",
                    "LICENSE-APACHE": APACHE,
                    "NOTICE": "Apache Thing\nCopyright 2024 The Thing Authors",
                }),
            ]
        )
        self.assertIn("Notice file `NOTICE`:", out)
        self.assertIn("Copyright 2024 The Thing Authors", out)
        self.assertNotIn("licensed under the terms in LICENSE-APACHE", out)

    def test_an_uncovered_pointer_stays_beside_the_usual_text(self) -> None:
        out = notices.render(
            [
                package("ada", "MIT", {"LICENSE": "Copyright (c) 2020 Ada\n\n" + MIT_BODY}),
                package("gtk", "MIT", {"COPYRIGHT": "The project is MIT licensed, see LICENSE."}),
            ]
        )
        self.assertIn("The project is MIT licensed", out)
        self.assertIn("[text 1](#license-text-1)", entry(out, "gtk"))

    def test_the_holders_of_a_left_out_text_stay_with_the_package(self) -> None:
        bsd = (
            "Copyright (c) 2016 Dropbox, Inc.\nAll rights reserved.\n\n"
            "Redistribution and use in source and binary forms, with or without modification.\n"
            "Neither the name of the copyright holder may be used to endorse"
        )
        out = notices.render(
            [
                package("ada", "MIT", {"LICENSE": "Copyright (c) 2020 Ada\n\n" + MIT_BODY}),
                package("brot", "BSD-3-Clause/MIT", {"LICENSE": bsd}, authors=("Dan",)),
                package("sip", "MIT OR Apache-2.0", {
                    "COPYING": "Copyright 2012-2016 The Rust Project Developers.\n\n"
                    "Licensed under the Apache License, Version 2.0 or the MIT license.",
                    "LICENSE-MIT": MIT_BODY,
                }),
            ]
        )
        # Used under MIT: the BSD text is left out, its holder is not.
        self.assertNotIn("Redistribution and use", out)
        self.assertIn("Copyright (c) 2016 Dropbox, Inc. All rights reserved.", entry(out, "brot"))
        self.assertNotIn("the authors named in the package", entry(out, "brot"))
        self.assertIn("Copyright 2012-2016 The Rust Project Developers.", entry(out, "sip"))

    def test_a_third_party_license_file_is_shown(self) -> None:
        third = "MIT License\n\nCopyright (c) 2020 Evan Wallace\n\n" + MIT_BODY
        out = notices.render(
            [
                package("tool", "MIT", {
                    "LICENSE": "Copyright (c) 2024 Tool\n\n" + MIT_BODY,
                    "THIRD-PARTY-LICENSE": third,
                }, kind="npm"),
            ]
        )
        self.assertIn("Copyright (c) 2020 Evan Wallace", entry(out, "tool"))

    def test_the_licenses_of_a_build_tools_bundled_libraries_are_cut(self) -> None:
        text = "# Core license\nCopyright (c) 2019 Tool\n\n" + MIT_BODY + "\n\n# Licenses of bundled dependencies\nOther text"
        out = notices.render([package("tool", "MIT", {"LICENSE.md": text}, kind="npm")])
        self.assertNotIn("Other text", out)
        self.assertIn("Copyright (c) 2019 Tool", entry(out, "tool"))


class ReleaseFilesTest(unittest.TestCase):
    def test_the_notices_follow_the_lock_files(self) -> None:
        if shutil.which("cargo") is None:
            self.skipTest("cargo is not on PATH")
        try:
            content = notices.generate()
        except notices.MissingSources as missing:
            # CI runs `--check` itself after fetching every source; a local run may lack them.
            self.skipTest(str(missing))
        current = (ROOT / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
        self.assertEqual(current, content, "run py -3 tools/third_party_notices.py")

    def test_a_missing_source_is_named_and_never_fetched(self) -> None:
        with self.assertRaisesRegex(notices.MissingSources, "pnpm install --frozen-lockfile"):
            notices.node_resolve("no-such-package-of-this-test", ROOT)

    def test_the_notices_name_what_the_license_review_asked_for(self) -> None:
        text = (ROOT / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
        for name in (
            "curve25519-dalek",
            "ed25519-dalek",
            "x25519-dalek",
            "subtle",
            "ring",
            "option-ext",
            "xxhash-rust",
            "clipboard-win",
            "react",
            "react-dom",
            "@tauri-apps/api",
            "musl",
            "Rust standard library",
        ):
            self.assertRegex(text, rf"\n\| {re.escape(name)} \| [0-9.]+ \| ", name)
        self.assertIn("Mozilla Public License Version 2.0", text)
        self.assertIn("Boost Software License - Version 1.0", text)
        self.assertIn("Copyright 1995-2020 The OpenSSL Project Authors", text)
        self.assertIn("Copyright 2015-2020 the fiat-crypto authors", text)
        # Rolldown's runtime helpers in the bundle come from esbuild (THIRD-PARTY-LICENSE).
        self.assertIn("Copyright (c) 2020 Evan Wallace", text)

    def test_the_notices_name_no_local_path(self) -> None:
        text = (ROOT / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
        self.assertNotRegex(text, r"[A-Za-z]:\\|/home/|/Users/|\.cargo[/\\]registry|node_modules")

    def test_the_added_components_match_the_build(self) -> None:
        extras = tomllib.loads((ROOT / "tools" / "third_party" / "components.toml").read_text(encoding="utf-8"))
        toolchain = tomllib.loads((ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))
        rust = next(c for c in extras["component"] if c["name"] == "Rust standard library")
        self.assertEqual(rust["version"], toolchain["toolchain"]["channel"])
        for component in extras["component"]:
            for name in component["files"]:
                self.assertTrue((ROOT / "tools" / "third_party" / name).is_file(), name)

    def test_the_bundle_and_the_server_image_ship_the_notices(self) -> None:
        conf = json.loads((ROOT / "src-tauri" / "tauri.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(
            conf["bundle"]["resources"], {"../THIRD_PARTY_NOTICES.md": "THIRD_PARTY_NOTICES.md"}
        )
        dockerfile = (ROOT / "server" / "Dockerfile").read_text(encoding="utf-8")
        self.assertRegex(dockerfile, r"\nCOPY LICENSE THIRD_PARTY_NOTICES\.md /licenses/\n")
        dockerignore = (ROOT / ".dockerignore").read_text(encoding="utf-8")
        for name in ("LICENSE", "THIRD_PARTY_NOTICES.md"):
            self.assertIn(f"\n!{name}\n", dockerignore)

    def test_package_json_names_the_license_of_license_file(self) -> None:
        manifest = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["license"], "MIT")
        self.assertTrue((ROOT / "LICENSE").read_text(encoding="utf-8").startswith("MIT License\n"))

    # Security review, information finding: the reverse proxy example names its image by digest.
    def test_the_caddy_example_is_pinned_by_digest(self) -> None:
        compose = (ROOT / "docker-compose.yml").read_text(encoding="utf-8")
        images = re.findall(r"image:\s*(caddy\S*)", compose)
        self.assertEqual(len(images), 1, images)
        self.assertRegex(images[0], r"^caddy:[0-9][^@]*@sha256:[0-9a-f]{64}$")


if __name__ == "__main__":
    unittest.main()
