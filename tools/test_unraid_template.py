"""Tests for the Unraid template of the server (unraid/hangar-drive-server.xml).

The template repeats settings of docker-compose.yml by hand; these tests keep the two in step.
"""

from __future__ import annotations

import re
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TEMPLATE = ROOT / "unraid" / "hangar-drive-server.xml"
RAW = "https://raw.githubusercontent.com/feoren/hangar-drive/main/"


class UnraidTemplateTest(unittest.TestCase):
    def setUp(self) -> None:
        self.root = ET.parse(TEMPLATE).getroot()
        self.compose = (ROOT / "docker-compose.yml").read_text(encoding="utf-8")
        self.configs = {c.get("Target"): c for c in self.root.iter("Config")}

    def text(self, tag: str) -> str:
        return (self.root.findtext(tag) or "").strip()

    def test_runs_the_public_image(self) -> None:
        image = re.search(r"^    image: (\S+):[0-9.]+$", self.compose, re.M)
        assert image is not None
        self.assertEqual(self.text("Repository"), f"{image[1]}:latest")

    def test_keeps_the_safety_settings_of_the_compose_file(self) -> None:
        self.assertEqual(self.text("Privileged"), "false")
        params = self.text("ExtraParams")
        for compose, flag in {
            "read_only: true": "--read-only",
            "cap_drop: [ALL]": "--cap-drop ALL",
            "- no-new-privileges:true": "--security-opt no-new-privileges:true",
            "mem_limit: 1g": "--memory 1g",
            "pids_limit: 256": "--pids-limit 256",
            "stop_grace_period: 20s": "--stop-timeout 20",
            'max-size: "10m"': "--log-opt max-size=10m",
            'max-file: "5"': "--log-opt max-file=5",
        }.items():
            with self.subTest(flag):
                self.assertIn(compose, self.compose)
                self.assertIn(f" {flag} ", f" {params} ")

    def test_every_variable_exists_with_the_default_of_the_compose_file(self) -> None:
        variables = {t: c for t, c in self.configs.items() if c.get("Type") == "Variable"}
        self.assertIn("HANGAR_DRIVE_PUBLIC_URL", variables)
        for name, config in variables.items():
            with self.subTest(name):
                self.assertIn(f"{name}:", self.compose)
                default = re.search(r"\$\{" + name + r":-([^}]*)\}", self.compose)
                self.assertEqual(config.get("Default"), default[1] if default else "")
                self.assertEqual((config.text or "").strip(), config.get("Default"))

    def test_the_public_address_is_required_and_has_no_preset(self) -> None:
        config = self.configs["HANGAR_DRIVE_PUBLIC_URL"]
        self.assertEqual(config.get("Required"), "true")
        self.assertEqual(config.get("Default"), "")

    def test_links_into_the_repository_name_existing_files(self) -> None:
        for tag in ("TemplateURL", "Icon"):
            with self.subTest(tag):
                url = self.text(tag)
                self.assertTrue(url.startswith(RAW), url)
                self.assertTrue((ROOT / url.removeprefix(RAW)).is_file(), url)


if __name__ == "__main__":
    unittest.main()
