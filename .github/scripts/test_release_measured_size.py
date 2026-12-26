"""HORS-001. A spelling difference must not make a measured artifact inconsistent."""
import argparse
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent))
import render_release_notes as notes


class MeasuredArtifact(unittest.TestCase):
    def test_numeric_spelling_does_not_change_the_measured_size(self):
        def git(argv, _):
            if argv[0] == "rev-parse":
                return "false" if "--is-shallow-repository" in argv else "a" * 40
            return {"log": "", "rev-list": "0", "ls-tree": ""}[argv[0]]

        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            data = work / "binaries.json"
            manifest = work / "manifest.json"
            manifest.write_text(json.dumps({"schema": "ovpt.release.v1", "slug": "example"}))
            assets = work / "files"
            assets.mkdir()
            (assets / "app.bin").write_bytes(b"abc")
            args = argparse.Namespace(repo_dir=tmp, manifest=str(manifest), tag="v26.12.20.1",
                                      commit_sha="a" * 40, previous_tag="", released_at="2026-12-20T11:00:00Z",
                                      prerelease="auto", ci_run_url="", images_digests="", scout_summary="",
                                      deps_audit="", binaries=str(data), assets_dir=str(assets), out_md="", out_json="",
                                      fail_on_gate=False)
            for size in (3, "3", "03", " 003 ", None, 4, "004"):
                with self.subTest(size=size), patch.object(notes, "_run_git", side_effect=git):
                    data.write_text(json.dumps([{"name":"app.bin", "size_bytes":size}]))
                    if size in (4, "004"):
                        with self.assertRaisesRegex(SystemExit, "app.bin"):
                            notes.render(args)
                        continue
                    try:
                        note, receipt = notes.render(args)
                    except SystemExit as exc:
                        self.fail(f"equivalent size rejected: {exc}")
                    self.assertIn("3 B", note)
                    self.assertEqual(int(receipt["binaries"][0]["size_bytes"]), 3)
                    self.assertEqual(receipt["binaries"][0]["sha256"], hashlib.sha256(b"abc").hexdigest())
