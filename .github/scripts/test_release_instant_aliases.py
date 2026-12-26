"""Preserve a release instant when the same UTC offset includes whole seconds."""
from argparse import Namespace
from datetime import datetime, timezone
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import render_release_notes as notes


class ReleaseInstant(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.manifest = self.root / "timeline.json"
        self.manifest.write_text('{"schema":"ovpt.release.v1","slug":"bilan"}', encoding="utf-8")

    def render(self, instant):
        def history(argv, cwd):
            self.assertEqual(self.root.resolve(), cwd)
            if argv[0] == "rev-parse":
                return "false" if "--is-shallow-repository" in argv else "a" * 40
            if argv[0] == "rev-list":
                return "0"
            self.assertEqual(argv[0], "log")
            return ""

        args = Namespace(repo_dir=str(self.root), manifest=str(self.manifest), tag="v28.03.01.1",
                         commit_sha="a" * 40, previous_tag="", released_at=instant,
                         prerelease="auto", ci_run_url="", images_digests="", scout_summary="",
                         deps_audit="", binaries="", assets_dir="", out_md="", out_json="",
                         fail_on_gate=False)
        with patch.object(notes, "_run_git", side_effect=history):
            md, receipt = notes.render(args)
        result = receipt["released_at_utc"]
        self.assertIn("`" + result + "`", md)
        return result

    def test_submicroseconds_survive_all_integral_offsets(self):
        for day in ("2028-03-01T00:00:00", "2026-12-31T23:59:59"):
            for zone in ("Z", "+00:00", "+00:00:00", "+05:45", "+05:45:00", "+05:45:00.000",
                         "-03:30:15", "-033015", "+03:00:00,0", "-00:00:01"):
                with self.subTest(day=day, zone=zone):
                    utc = datetime.fromisoformat(day + zone).astimezone(timezone.utc)
                    prefix = utc.strftime("%Y-%m-%dT%H:%M:%S.")
                    values = ["123456001", "123456999", "123456789123"]
                    readings = [self.render(day + "." + v + zone) for v in values]
                    self.assertEqual(readings, [prefix + v + "Z" for v in values])

    def test_impossible_offset_stays_rejected(self):
        for zone in ("+01:60:00", "-01:30:60", "+013060"):
            with self.subTest(zone=zone), self.assertRaises(SystemExit):
                self.render("2028-03-01T00:00:00.123456001" + zone)
