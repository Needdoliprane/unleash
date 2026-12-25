"""Keep ordinary feature scopes in their section when a short marker is part of a word."""
import argparse
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent))
import render_release_notes as notes


class ReleaseSections(unittest.TestCase):
    def render(self, subjects):
        with tempfile.TemporaryDirectory() as tmp:
            manifest = Path(tmp) / "manifest.json"
            manifest.write_text(json.dumps({"schema": "ovpt.release.v1", "slug": "example"}))
            args = argparse.Namespace(repo_dir=tmp, manifest=str(manifest), tag="v26.12.20.1",
                                      commit_sha="a" * 40, previous_tag="", released_at="2026-12-20T11:00:00Z",
                                      prerelease="auto", ci_run_url="", images_digests="", scout_summary="",
                                      deps_audit="", binaries="", assets_dir="", out_md="", out_json="",
                                      fail_on_gate=False)

            def history(argv, _):
                if argv[0] == "rev-parse":
                    return "false" if "--is-shallow-repository" in argv else args.commit_sha
                if argv[0] == "log":
                    return "".join(f"{i:08x}" + "a" * 32 + "\0" + s + "\0\0"
                                   for i, s in enumerate(subjects, 1))
                if argv[0] == "rev-list":
                    return str(len(subjects))
                if argv[0] == "ls-tree":
                    return ""
                raise AssertionError(argv)

            with patch.object(notes, "_run_git", side_effect=history):
                md, receipt = notes.render(args)
            self.assertEqual(receipt["commit_sha"], args.commit_sha)
            return md

    def test_feature_and_fix_names_do_not_manufacture_a_section(self):
        md = self.render(["feat(section): sommaire", "fix(intersection): tracé",
                          "perf(milliseconds): unités", "fix(secondary-panel): tableau"])
        self.assertNotIn("### Sécurité\n", md)
        for label, item in (("Nouveautés", "sommaire"), ("Correctifs", "tracé"),
                            ("Performance, UX & Maintenance", "unités"), ("Correctifs", "tableau")):
            section = md.split("### " + label + "\n", 1)[1].split("\n\n", 1)[0]
            self.assertIn(item, section)

    def test_explicit_category_and_compound_scopes_are_preserved(self):
        md = self.render(["sec(ui): premier", "security(api): deuxième", "fix(web-sec): troisième",
                          "fix(Security): quatrième", "fix(AppSec): cinquième", "feat(section): sixième"])
        section = md.split("### Sécurité\n", 1)[1].split("\n\n", 1)[0]
        for word in ("premier", "deuxième", "troisième", "quatrième", "cinquième"):
            self.assertIn(word, section)
        self.assertNotIn("sixième", section)
