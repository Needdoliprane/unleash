#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Regression tests for container CVE hardening, digest pinning, nativegui isolation,
supply-chain attestations, and pre-publish CVE gates (Mandat 21 / g0029).
"""

from __future__ import annotations

import importlib.util
import re
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DOCKERFILE_PATH = REPO_ROOT / "deploy" / "k8s" / "Dockerfile"
WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "container-image.yml"
STAGE_SCRIPT_PATH = REPO_ROOT / "tools" / "e2e" / "stage_ovtp_ops_stack.py"
HARNESS_SCRIPT_PATH = REPO_ROOT / "tools" / "e2e" / "e2e_harness.py"
FIXTURE_SERVER_TS_PATH = (
    REPO_ROOT / "apps" / "gui-renderer" / "e2e" / "helpers" / "fixtureModelServer.ts"
)

DIGEST_RE = re.compile(r"@sha256:[0-9a-f]{64}\b")
SHA40_USES_RE = re.compile(r"^\s*-?\s*uses:\s*([^@\s]+)@([0-9a-f]{40})\b")


def _load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class ContainerHardeningTests(unittest.TestCase):
    def test_k8s_dockerfile_pinned_debian_trixie_minimal_runtime(self) -> None:
        text = DOCKERFILE_PATH.read_text(encoding="utf-8")
        from_lines = [
            line.strip()
            for line in text.splitlines()
            if line.strip().upper().startswith("FROM ")
        ]
        self.assertEqual(len(from_lines), 3, f"Expected 3 stages, got: {from_lines}")
        for line in from_lines:
            self.assertRegex(line, DIGEST_RE, f"FROM stage not pinned by @sha256: {line}")
            self.assertNotIn("bookworm", line.lower())
            self.assertNotIn("nativegui", line.lower())
            self.assertNotIn("webkit2gtk", line.lower())
        self.assertIn("node:22-trixie-slim@sha256:", from_lines[0])
        self.assertIn("rust:1.94.1-trixie@sha256:", from_lines[1])
        self.assertIn("debian:trixie-slim@sha256:", from_lines[2])

        runtime_stage = text.split("AS runtime", 1)[1]
        self.assertIn("apt-get upgrade -y", runtime_stage)
        self.assertIn("ca-certificates", runtime_stage)
        self.assertIn("USER 1000:1000", runtime_stage)
        self.assertNotIn(".claude", runtime_stage)
        # Ensure git/python3/curl are not installed in the runtime apt-get install line.
        install_match = re.search(
            r"apt-get install -y --no-install-recommends ([^\n\\]+)", runtime_stage
        )
        self.assertIsNotNone(install_match)
        installed_pkgs = install_match.group(1).split()
        self.assertEqual(installed_pkgs, ["ca-certificates"])

    def test_container_workflow_supply_chain_and_cve_gate_before_push(self) -> None:
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        for raw_line in text.splitlines():
            if re.match(r"^\s*-?\s*uses:\s*", raw_line):
                self.assertRegex(
                    raw_line, SHA40_USES_RE, f"Unpinned GitHub Action in container-image.yml: {raw_line}"
                )

        self.assertIn("provenance: mode=max", text)
        self.assertIn("sbom: true", text)
        self.assertIn("docker scout cves", text)
        self.assertIn("--platform linux/amd64", text)
        self.assertIn("--only-severity critical,high", text)
        self.assertIn("--only-fixed", text)
        self.assertIn("--exit-code", text)
        self.assertIn("sha256sum -c -", text)
        self.assertIn("aquasecurity/trivy-action@", text)
        self.assertIn('exit-code: "1"', text)
        self.assertIn("ignore-unfixed: true", text)

        candidate_idx = text.index("Build local linux/amd64 candidate for Docker Scout CVE gate")
        scout_idx = text.index("Gate Docker Scout CVEs")
        trivy_idx = text.index("Gate Trivy CVEs fallback")
        push_idx = text.index("Build and push linux/amd64 runtime image with SBOM and SLSA provenance")
        self.assertLess(candidate_idx, scout_idx)
        self.assertLess(scout_idx, push_idx)
        self.assertLess(trivy_idx, push_idx)

    def test_stage_script_guards_nativegui_and_matches_dockerfile_digest(self) -> None:
        stage = _load_module("stage_ovtp_ops_stack", STAGE_SCRIPT_PATH)
        dockerfile_text = DOCKERFILE_PATH.read_text(encoding="utf-8")

        m_debian = re.search(r"(debian:trixie-slim@sha256:[0-9a-f]{64})", dockerfile_text)
        self.assertIsNotNone(m_debian)
        self.assertEqual(stage.RUNTIME_BASE_IMAGE, m_debian.group(1))

        # Allowed Dockerfile & comments mentioning nativegui must pass.
        stage._assert_allowed_dockerfile(dockerfile_text)
        stage._assert_allowed_dockerfile(
            "# Never use unleash-qualif-v1-nativegui or webkit2gtk\n"
            f"FROM {stage.RUNTIME_BASE_IMAGE} AS runtime\n"
        )

        # Forbidden tokens in base image strings, FROM, or ARG must fail closed.
        for bad in (
            "unleash-qualif-v1-nativegui:1.94.1",
            "local/webkit2gtk:latest",
        ):
            with self.assertRaises(SystemExit):
                stage._assert_allowed_base_image(bad)
            with self.assertRaises(SystemExit):
                stage._assert_allowed_dockerfile(f"FROM {bad}\n")
            with self.assertRaises(SystemExit):
                stage._assert_allowed_dockerfile(f"ARG BASE={bad}\nFROM $BASE\n")

    def test_e2e_harness_guard_and_playwright_sidecar_digest_parity(self) -> None:
        harness = _load_module("e2e_harness", HARNESS_SCRIPT_PATH)
        harness.assert_allowed_runtime_image("ovpt/unleash-runtime:local")
        with self.assertRaises(SystemExit):
            harness.assert_allowed_runtime_image("unleash-qualif-v1-nativegui:1.94.1")
        with self.assertRaises(SystemExit):
            harness.assert_allowed_runtime_image("foo/webkit2gtk:1")

        compose_text = (REPO_ROOT / "deploy" / "web" / "compose.ovtp-ops.yaml").read_text(
            encoding="utf-8"
        )
        m_nginx = re.search(r"(nginx:stable-alpine@sha256:[0-9a-f]{64})", compose_text)
        self.assertIsNotNone(m_nginx)
        fixture_ts = FIXTURE_SERVER_TS_PATH.read_text(encoding="utf-8")
        self.assertIn(m_nginx.group(1), fixture_ts)
        self.assertNotIn("/usr/bin/python3", fixture_ts)

    def test_no_nativegui_in_deploy_manifests_or_workflows(self) -> None:
        for path in [
            *(REPO_ROOT / "deploy").rglob("*"),
            *(REPO_ROOT / ".github" / "workflows").rglob("*.yml"),
        ]:
            if not path.is_file() or path.suffix == ".md":
                continue
            content = path.read_text(encoding="utf-8", errors="ignore").lower()
            self.assertNotIn(
                "nativegui",
                content,
                f"Forbidden nativegui reference in pipeline/deploy file: {path}",
            )


if __name__ == "__main__":
    unittest.main()
