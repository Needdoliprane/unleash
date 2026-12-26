#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Tests unitaires de falsifiabilité (9 cas de sabotage négatifs + cas nominaux + garde anti-mock dépôt)
pour `tools/e2e/audit_pass6_coverage.py` (M296 Phase B-1 · Pass 6 `6 Maillons`).
"""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools" / "e2e"))
import audit_pass6_coverage as mod  # noqa: E402


def _make_valid_button_proof(
    *,
    button_id: str = "OVERVIEW-CREATE-1",
    space: str = "overview",
    label: str = "Créer",
    action_ts: str = "2026-12-26T12:00:00Z",
    f5_ts: str = "2026-12-26T12:00:05Z",
    dom_witness: str = "Project row visible in DOM table",
    vlogs_hits: int = 3,
    correlation_id: str = "req-abc123456789",
    s1_ctx: str = "ctx1-overview-aaaa1111",
    s2_ctx: str = "ctx2-viewer-bbbb2222",
    s2_outcome: str = "unauthorized_403_401",
    s2_status: int = 403,
) -> dict[str, Any]:
    return {
        "buttonId": button_id,
        "space": space,
        "label": label,
        "layer1_front": {
            "action": "Click Créer",
            "selectorOrTestId": 'button[aria-label="Créer"]',
            "observedTimestampUtc": action_ts,
        },
        "layer2_network": {
            "method": "POST",
            "path": "/api/v1/command/CreateProject",
            "status": 200,
            "latencyMs": 42.5,
            "requestId": correlation_id,
        },
        "layer3_persistence": {
            "backendKind": "sqlite",
            "verificationOp": "unleash runtime inspect-persist + ListProjects",
            "observedWitness": "SQLite ListProjects count=1 project_id=00000000-0000-4000-8000-000000000001",
        },
        "layer4_audit_vlogs": {
            "source": "victoria-logs",
            "query": 'cluster_env:="dev" kubernetes.pod_namespace:="unleash" request_id:="req-abc123456789"',
            "totalHits": vlogs_hits,
            "correlationId": correlation_id,
            "secretLeaks": 0,
        },
        "layer5_ui_f5": {
            "derivedDomWitness": dom_witness,
            "f5ReloadExecuted": True,
            "f5TimestampUtc": f5_ts,
            "postF5DomWitness": "Project row still visible in DOM after full F5 reload",
        },
        "layer6_session2": {
            "session1ContextId": s1_ctx,
            "session2ContextId": s2_ctx,
            "actorRole": "unleash-viewer",
            "expectedOutcome": s2_outcome,
            "observedStatus": s2_status,
            "observedWitness": "Independent viewer BrowserContext received HTTP 403 on OIDC callback",
        },
        "status": "PASS",
    }


class TestAuditPass6CoverageFalsifiability(unittest.TestCase):
    def _make_fixture(
        self,
        tmp: Path,
        *,
        include_orphan_button: bool = False,
        include_shared_component: bool = True,
        import_shared_in_overview: bool = True,
        button_proof_override: dict[str, Any] | None = None,
        probe_overrides: dict[str, Any] | None = None,
        spec_code: str | None = None,
        extra_e2e_file: tuple[str, str] | None = None,
        plant_dev_mp4: bool = False,
        har_external_host: str | None = None,
        env_profile: str = "dev-airgap",
    ) -> tuple[Path, Path, Path, Path]:
        gui_src = tmp / "apps" / "gui-renderer" / "src"
        tests_dir = gui_src / "__tests__"
        e2e_root = tmp / "apps" / "gui-renderer" / "e2e"
        pass6_dir = e2e_root / "pass6"
        out_root = tmp / "out"
        spec_out = out_root / env_profile / "01-sample"
        tests_dir.mkdir(parents=True)
        pass6_dir.mkdir(parents=True)
        spec_out.mkdir(parents=True)

        if include_shared_component:
            (gui_src / "SharedActionWidget.tsx").write_text(
                'export function SharedActionWidget() { return <button aria-label="Partagé">Partagé</button>; }\n',
                encoding="utf-8",
            )

        overview_import = 'import { SharedActionWidget } from "./SharedActionWidget";\n' if (include_shared_component and import_shared_in_overview) else ""
        (gui_src / "OverviewSpace.tsx").write_text(
            overview_import
            + 'export function OverviewSpace() { return <div><button aria-label="Créer">Créer</button></div>; }\n',
            encoding="utf-8",
        )
        (tests_dir / "overview.test.tsx").write_text(
            'import { OverviewSpace } from "../OverviewSpace";\n'
            + ('import { SharedActionWidget } from "../SharedActionWidget";\n' if include_shared_component else "")
            + 'test("clicks", async () => { await user.click(btn); expect(res).toBe(200); });\n',
            encoding="utf-8",
        )

        if include_orphan_button:
            (gui_src / "OrphanUntestedPanel.tsx").write_text(
                'export function OrphanUntestedPanel() { return <Button aria-label="DeadBtn">Dead</Button>; }\n',
                encoding="utf-8",
            )

        (pass6_dir / "01-sample.spec.ts").write_text(
            spec_code
            or 'test("clean", async ({ page }) => { await expect(page.getByRole("button")).toBeVisible(); });\n',
            encoding="utf-8",
        )
        if extra_e2e_file is not None:
            ef = e2e_root / extra_e2e_file[0]
            ef.parent.mkdir(parents=True, exist_ok=True)
            ef.write_text(extra_e2e_file[1], encoding="utf-8")

        har_entries = [{"request": {"url": "https://unleash-airgap.dev.k8s.home.arpa/api/v1/auth/status"}, "time": 12}]
        if har_external_host:
            har_entries.append({"request": {"url": f"https://{har_external_host}/font.woff2"}, "time": 25})
        har_path = spec_out / "network.har"
        har_path.write_text(json.dumps({"log": {"entries": har_entries}}), encoding="utf-8")

        if plant_dev_mp4:
            (spec_out / "illegal-dev-recording.mp4").write_bytes(b"ftypmp42")

        bp = button_proof_override if button_proof_override is not None else _make_valid_button_proof()
        probe: dict[str, Any] = {
            "schemaVersion": "ovpt.pass6.qualif.v6.0",
            "envProfile": env_profile,
            "specSlug": "01-sample",
            "harFile": str(har_path),
            "harEntriesCount": len(har_entries),
            "latencyMetrics": {"sampleCount": 3, "p50Ms": 12.0, "p95Ms": 42.5, "p99Ms": 45.0},
            "externalNetworkCount": 0,
            "consoleErrorsCount": 0,
            "pageErrorsCount": 0,
            "unexpectedHttpErrorsCount": 0,
            "requestFailedCount": 0,
            "domControlsHarvested": 2,
            "buttonProofs": [bp],
            "probes": [{"action": "sample"}],
        }
        if probe_overrides:
            probe.update(probe_overrides)
        (spec_out / "01-sample.probes.json").write_text(json.dumps(probe), encoding="utf-8")
        return gui_src, e2e_root, pass6_dir, out_root

    def test_00_nominal_6maillons_passes_and_resolves_shared_ui_via_import_graph(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(tmp)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 0, res["errors"])
            s = res["matrix"]["summary"]
            self.assertEqual(s["total_tsx_buttons"], 2)
            self.assertEqual(s["unverified_buttons"], 0)
            self.assertEqual(s["toast_only_assertions"], 0)
            self.assertEqual(s["har_files_checked"], 1)
            shared_btn = next(b for b in res["matrix"]["buttons"] if "SharedActionWidget" in b["sourceFile"])
            self.assertEqual(shared_btn["resolvedHostSpaces"], ["overview"])
            self.assertTrue(shared_btn["verified"])

    def test_01_sabotage_orphan_untested_button_and_unimported_shared_ui_fail(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(
                tmp, include_orphan_button=True, import_shared_in_overview=False
            )
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 1)
            # Both OrphanUntestedPanel AND unimported SharedActionWidget MUST fail (zero shared-ui bypass!)
            self.assertEqual(res["matrix"]["summary"]["unverified_buttons"], 2)

    def test_02_sabotage_toast_only_witness_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            bp = _make_valid_button_proof(dom_witness="Toast affiché uniquement")
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(tmp, button_proof_override=bp)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 1)
            self.assertGreaterEqual(res["matrix"]["summary"]["toast_only_assertions"], 1)

    def test_03_sabotage_console_errors_nonzero_fails_m1(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(
                tmp, probe_overrides={"consoleErrorsCount": 1}
            )
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 1)
            self.assertTrue(any("consoleErrorsCount=1" in e for e in res["errors"]))

    def test_04_sabotage_vlogs_zero_hits_fails_m4(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            bp = _make_valid_button_proof(vlogs_hits=0)
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(tmp, button_proof_override=bp)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 1)
            self.assertTrue(any("totalHits" in e for e in res["errors"]))

    def test_05_sabotage_missing_or_fake_correlation_id_fails_m4(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            bp = _make_valid_button_proof(correlation_id="none")
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(tmp, button_proof_override=bp)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 1)
            self.assertTrue(any("correlationId" in e for e in res["errors"]))

    def test_06_sabotage_f5_timestamp_before_action_fails_m5(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            bp = _make_valid_button_proof(
                action_ts="2026-12-26T12:05:00Z", f5_ts="2026-12-26T12:01:00Z"
            )
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(tmp, button_proof_override=bp)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 1)
            self.assertTrue(any("ordre temporel F5" in e for e in res["errors"]))

    def test_07_sabotage_session2_same_context_as_session1_fails_m6(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            bp = _make_valid_button_proof(s1_ctx="ctx-same", s2_ctx="ctx-same")
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(tmp, button_proof_override=bp)
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 1)
            self.assertTrue(any("deux contextes distincts" in e for e in res["errors"]))

    def test_08_sabotage_page_route_mock_or_waitfortimeout_or_allowfail_fails_lint(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(
                tmp,
                spec_code=(
                    'test("bad", async ({ page }) => {\n'
                    '  await page.waitForTimeout(500);\n'
                    '  runKubectl(p, ["get", "pods"], true);\n'
                    "});\n"
                ),
                extra_e2e_file=(
                    "05-legacy.spec.ts",
                    'await page.route("**/api/v1/events*", (r) => r.abort());\n',
                ),
            )
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 1)
            self.assertEqual(res["lint"]["page_route_mocks"], 1)
            self.assertEqual(res["lint"]["wait_for_timeout_count"], 1)
            self.assertEqual(res["lint"]["allow_fail_true_count"], 1)

    def test_09_sabotage_dev_mp4_and_airgap_har_external_host_fail(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            gui_src, e2e_root, pass6_dir, out_root = self._make_fixture(
                tmp, plant_dev_mp4=True, har_external_host="fonts.googleapis.com"
            )
            rc, res = mod.audit_button_coverage(
                repo_root=tmp,
                gui_src=gui_src,
                e2e_root=e2e_root,
                pass6_dir=pass6_dir,
                out_root=out_root,
                strict_probes=True,
                required_spaces={"overview"},
            )
            self.assertEqual(rc, 1)
            self.assertTrue(any("illegal-dev-recording.mp4" in e for e in res["errors"]))
            self.assertTrue(any("fonts.googleapis.com" in e for e in res["errors"]))

    def test_10_repo_e2e_has_zero_page_route_mocks_live(self) -> None:
        """Garde permanente sur le vrai dépôt : 0 appel page.route / route.fulfill dans apps/gui-renderer/e2e/."""
        lint = mod.lint_e2e_and_pass6(
            e2e_root=REPO_ROOT / "apps" / "gui-renderer" / "e2e",
            pass6_dir=REPO_ROOT / "apps" / "gui-renderer" / "e2e" / "pass6",
        )
        self.assertEqual(
            lint["page_route_mocks"],
            0,
            f"Mocks/page.route interdits détectés dans apps/gui-renderer/e2e/: {lint['errors']}",
        )


if __name__ == "__main__":
    unittest.main()
