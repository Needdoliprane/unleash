#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Tests unitaires de falsifiabilité pour `tools/e2e/audit_pass5_coverage.py` (AUD-P5-UNLEASH-013)."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "e2e"))
import audit_pass5_coverage as mod


class TestAuditPass5CoverageFalsifiability(unittest.TestCase):
    def _make_fixture(self, tmp: Path, *, include_untested_button: bool = False, toast_only: bool = False, silent_guard: bool = False) -> tuple[Path, Path, Path]:
        gui_src = tmp / "apps" / "gui-renderer" / "src"
        tests_dir = gui_src / "__tests__"
        pass5_dir = tmp / "apps" / "gui-renderer" / "e2e" / "pass5"
        out_root = tmp / "out"
        tests_dir.mkdir(parents=True)
        pass5_dir.mkdir(parents=True)
        (out_root / "qa-cloud" / "01-test").mkdir(parents=True)

        (gui_src / "OverviewSpace.tsx").write_text(
            'export function OverviewSpace() { return <button aria-label="Créer">Créer</button>; }\n',
            encoding="utf-8",
        )
        (tests_dir / "overview.test.tsx").write_text(
            'import { OverviewSpace } from "../OverviewSpace";\n'
            'test("clicks", async () => { await user.click(btn); expect(res).toBe(200); });\n',
            encoding="utf-8",
        )
        if include_untested_button:
            (gui_src / "OrphanUntestedPanel.tsx").write_text(
                'export function OrphanUntestedPanel() { return <Button aria-label="DeadBtn">Dead</Button>; }\n',
                encoding="utf-8",
            )

        spec_body = (
            'test("clean", async ({ page }) => { await expect(page.getByRole("button")).toBeVisible(); });\n'
            if not silent_guard
            else 'test("bad", async ({ page }) => { if (await page.getByRole("button").isVisible()) {} });\n'
        )
        (pass5_dir / "01-sample.spec.ts").write_text(spec_body, encoding="utf-8")

        probe = {
            "envProfile": "qa-cloud",
            "specSlug": "01-test",
            "domControlsHarvested": 1,
            "buttonProofs": [
                {
                    "buttonId": "OVERVIEW-TEST-1",
                    "space": "overview",
                    "label": "Créer",
                    "layer1_click": "Click Créer",
                    "layer2_api": "POST /api/v1/command/CreateProject -> 200",
                    "layer3_backend": "SQLite count=1",
                    "layer4_ui": "Toast affiché uniquement" if toast_only else "Project row visible in DOM",
                    "layer5_f5_session2": "Verified after F5",
                }
            ],
        }
        (out_root / "qa-cloud" / "01-test" / "01-test.probes.json").write_text(
            json.dumps(probe), encoding="utf-8"
        )
        return gui_src, pass5_dir, out_root

    def test_untested_button_fails_audit_with_unverified_1(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            gui_src, pass5_dir, out_root = self._make_fixture(tmp, include_untested_button=True)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp, gui_src=gui_src, pass5_dir=pass5_dir, out_root=out_root, strict_probes=False
            )
            self.assertEqual(rc, 1)
            self.assertEqual(res["matrix"]["summary"]["unverified_buttons"], 1)
            unverified = [b for b in res["matrix"]["buttons"] if not b["verified"]]
            self.assertEqual(len(unverified), 1)
            self.assertIn("OrphanUntestedPanel.tsx", unverified[0]["sourceFile"])

    def test_toast_only_button_proof_fails_audit(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            gui_src, pass5_dir, out_root = self._make_fixture(tmp, toast_only=True)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp, gui_src=gui_src, pass5_dir=pass5_dir, out_root=out_root, strict_probes=False
            )
            self.assertEqual(rc, 1)
            self.assertGreaterEqual(res["matrix"]["summary"]["toast_only_assertions"], 1)

    def test_silent_isvisible_guard_fails_audit(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            gui_src, pass5_dir, out_root = self._make_fixture(tmp, silent_guard=True)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp, gui_src=gui_src, pass5_dir=pass5_dir, out_root=out_root, strict_probes=False
            )
            self.assertEqual(rc, 1)
            self.assertEqual(res["matrix"]["summary"]["silent_isvisible_guards"], 1)

    def test_verified_button_passes_with_distinct_evidence(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            gui_src, pass5_dir, out_root = self._make_fixture(tmp)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp, gui_src=gui_src, pass5_dir=pass5_dir, out_root=out_root, strict_probes=False
            )
            self.assertEqual(rc, 0)
            self.assertEqual(res["matrix"]["summary"]["unverified_buttons"], 0)
            self.assertEqual(res["matrix"]["summary"]["toast_only_assertions"], 0)
            self.assertEqual(res["matrix"]["buttons"][0]["matchedVitestTests"], ["overview.test.tsx"])


if __name__ == "__main__":
    unittest.main()
