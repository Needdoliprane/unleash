# SPDX-License-Identifier: Apache-2.0
"""Vérifications du périmètre parcouru par les outils du dossier."""

from pathlib import Path
from unittest import TestCase
from unittest.mock import patch

import common


class PackageScopeTests(TestCase):
    ROOT = Path("/unleash-design-fixture")
    MANIFEST = {
        "excluded_prefixes": ["worktrees/", "state/", "catalog/temporary/"],
        "excluded_paths": ["catalog/package-manifest.json", "settings.local.json"],
    }

    def files(self, base):
        dirs = ["worktrees", "worktrees-old", "state", "catalog"]
        yield base, dirs, ["README.md", "settings.local.json"]
        self.assertEqual(dirs, ["worktrees-old", "catalog"])
        yield base / "worktrees-old", [], ["reference.md"]

        dirs = ["temporary"]
        yield base / "catalog", dirs, ["package-manifest.json", "operations.json"]
        self.assertEqual(dirs, [])

    def test_manifest_skips_excluded_directories_before_descending(self):
        with patch.object(common.os, "walk", self.files):
            self.assertEqual(
                common.package_files(self.ROOT / ".claude", self.MANIFEST),
                ["README.md", "catalog/operations.json", "worktrees-old/reference.md"],
            )

    def test_skips_directory_alias_listed_as_file_on_smb(self):
        base = self.ROOT / ".claude"
        alias = base / "local-skill"

        def is_alias(path):
            return path == alias

        with (
            patch.object(common.os, "walk", return_value=[(base, [], ["README.md", alias.name])]),
            patch.object(Path, "is_symlink", is_alias),
            patch.object(Path, "is_dir", is_alias),
        ):
            self.assertEqual(common.walk(base), ["README.md"])

    def test_checksum_keeps_manifest_but_skips_excluded_directories(self):
        with (
            patch.object(common.os, "walk", self.files),
            patch.object(Path, "is_file", return_value=False),
            patch.object(Path, "is_dir", return_value=False),
        ):
            self.assertEqual(
                common.checksum_scope(self.ROOT, self.MANIFEST),
                [
                    ".claude/README.md",
                    ".claude/catalog/operations.json",
                    ".claude/catalog/package-manifest.json",
                    ".claude/worktrees-old/reference.md",
                ],
            )


class ConflictMarkerLinesTests(TestCase):
    """RETEX-014 : un marqueur de fusion suivi doit être vu par le validateur du dossier."""

    def test_reports_each_conflict_marker_line_with_its_number(self):
        text = "# Titre\n- entrée A\n<<<<<<< HEAD\n- entrée B\n=======\n- entrée C\n>>>>>>> branche\nfin\n"
        self.assertEqual(common.conflict_marker_lines(text), [3, 5, 7])

    def test_ignores_markers_indented_or_extended_and_rules_of_three(self):
        text = "    <<<<<<< indenté\n======= plus de sept\n---\n***\nun texte avec >>>>>>> au milieu\n"
        self.assertEqual(common.conflict_marker_lines(text), [])

    def test_an_empty_text_has_no_marker(self):
        self.assertEqual(common.conflict_marker_lines(""), [])
