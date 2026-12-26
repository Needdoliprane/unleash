#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Unit and contract tests for OVPT Unleash Zero-AI release pipeline (ovpt.release.v1)."""

from __future__ import annotations

import base64
import hashlib
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

try:
    import yaml  # type: ignore[import-not-found]
except ModuleNotFoundError:  # stdlib-only runners (release-package.yml, source-bundle)
    yaml = None  # type: ignore[assignment]

REPO_ROOT = Path(__file__).resolve().parent.parent
TOOLS_DIR = Path(__file__).resolve().parent
HELPER_PATH = TOOLS_DIR / "release_ovpt_v1.py"
RENDERER_PATH = REPO_ROOT / ".github" / "scripts" / "render_release_notes.py"
MANIFEST_PATH = REPO_ROOT / ".github" / "release-manifest.json"
WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "release.yml"

EXPECTED_RENDERER_SHA256 = "6f49355502f1aee1b78258b54df946017b3abf365033e658e98c335ba7bbdda2"
EXPECTED_RELEASE_LINUX_RUNNER = (
    "${{ vars.CI_RELEASE_RUNS_ON && !github.event.pull_request.head.repo.fork "
    "&& fromJSON(vars.CI_RELEASE_RUNS_ON) || 'ubuntu-24.04' }}"
)
EXPECTED_BUILD_LINUX_RUNNER = (
    "${{ matrix.runner == 'ubuntu-24.04' && vars.CI_RELEASE_RUNS_ON "
    "&& !github.event.pull_request.head.repo.fork && fromJSON(vars.CI_RELEASE_RUNS_ON) || matrix.runner }}"
)
ALLOWED_RELEASE_RUNNERS = frozenset({
    EXPECTED_RELEASE_LINUX_RUNNER,
    "ubuntu-24.04-arm",
    "macos-latest",
})


def load_helper():
    spec = importlib.util.spec_from_file_location("release_ovpt_v1", HELPER_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _make_fake_oci_index(amd64_digest: str) -> bytes:
    doc = {
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [
            {
                "mediaType": "application/vnd.oci.image.manifest.v1+json",
                "digest": amd64_digest,
                "size": 1234,
                "platform": {"os": "linux", "architecture": "amd64"},
            },
            {
                "mediaType": "application/vnd.oci.image.manifest.v1+json",
                "digest": "sha256:" + ("b" * 64),
                "size": 567,
                "platform": {"os": "unknown", "architecture": "unknown"},
                "annotations": {
                    "vnd.docker.reference.type": "attestation-manifest",
                    "vnd.docker.reference.digest": amd64_digest,
                },
            },
        ],
    }
    return json.dumps(doc, sort_keys=True).encode("utf-8")


class ReleaseOvptV1Tests(unittest.TestCase):
    def test_canonical_renderer_sha256_and_executable_bit(self) -> None:
        self.assertTrue(RENDERER_PATH.is_file(), f"missing {RENDERER_PATH}")
        actual = hashlib.sha256(RENDERER_PATH.read_bytes()).hexdigest()
        self.assertEqual(actual, EXPECTED_RENDERER_SHA256)
        self.assertTrue(
            os.access(RENDERER_PATH, os.X_OK),
            f"{RENDERER_PATH} must be executable (0755)",
        )
        helper = load_helper()
        self.assertEqual(helper.verify_canonical_renderer(REPO_ROOT), EXPECTED_RENDERER_SHA256)

    def test_spdx_headers_on_helper_and_test(self) -> None:
        for path in (HELPER_PATH, Path(__file__).resolve()):
            head = path.read_text(encoding="utf-8").splitlines()[:5]
            self.assertTrue(
                any("SPDX-License-Identifier: Apache-2.0" in ln for ln in head),
                f"missing SPDX header in {path}",
            )

    def test_release_manifest_schema_profiles_images_and_migrations(self) -> None:
        self.assertTrue(MANIFEST_PATH.is_file(), f"missing {MANIFEST_PATH}")
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        self.assertEqual(manifest["schema"], "ovpt.release.v1")
        self.assertEqual(manifest["product_name"], "OVPT Unleash")
        self.assertEqual(manifest["slug"], "unleash")
        self.assertEqual(manifest["github_repository"], "ovpt-production/unleash")
        self.assertEqual(manifest["visibility"], "public")
        self.assertEqual(manifest["license"], "Apache-2.0")
        self.assertEqual(
            manifest["profiles"],
            [
                "Autonome",
                "OVPT Cloud (Proxy AI-Guard)",
                "OVPT Airgap (Nemotron)",
            ],
        )

        images = {img["service"]: img for img in manifest["images"]}
        self.assertEqual(set(images.keys()), {"unleash-dockerhub", "unleash-ghcr"})
        self.assertEqual(images["unleash-dockerhub"]["registry"], "dockerhub")
        self.assertEqual(images["unleash-dockerhub"]["repository"], "dolicorp/unleash")
        self.assertEqual(
            images["unleash-dockerhub"]["url"], "https://hub.docker.com/r/dolicorp/unleash"
        )
        self.assertEqual(images["unleash-dockerhub"]["platforms"], ["linux/amd64"])
        self.assertFalse(images["unleash-dockerhub"]["optional"])

        self.assertEqual(images["unleash-ghcr"]["registry"], "ghcr")
        self.assertEqual(images["unleash-ghcr"]["repository"], "ovpt-production/unleash")
        self.assertEqual(
            images["unleash-ghcr"]["url"],
            "https://github.com/ovpt-production/unleash/pkgs/container/unleash",
        )
        self.assertEqual(images["unleash-ghcr"]["platforms"], ["linux/amd64"])
        self.assertFalse(images["unleash-ghcr"]["optional"])

        globs = manifest["migrations_globs"]
        self.assertIn("crates/unleash-store/src/schema.sql", globs)
        self.assertIn("crates/unleash-store/src/mysql/schema.sql", globs)
        self.assertIn("deploy/k8s/**", globs)
        for direct in (
            "crates/unleash-store/src/schema.sql",
            "crates/unleash-store/src/schema.rs",
            "crates/unleash-store/src/mysql/schema.sql",
            "crates/unleash-store/src/mysql/schema.rs",
        ):
            self.assertTrue((REPO_ROOT / direct).is_file(), f"schema path missing: {direct}")

    def test_render_release_notes_end_to_end_unleash_manifest_pass_and_fail_closed(self) -> None:
        helper = load_helper()
        tag = "v26.12.20.0-rc.0"
        commit_sha = "ea28e0fc6a500ecf6dd4617036f2ae3453294dc3"
        digest = "sha256:e72e431ee416f2835f1f40411aa5ab272f1a52932f97735813083f5d9a879110"

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            repo.mkdir()
            subprocess.check_call(["git", "init", "-q"], cwd=repo)
            subprocess.check_call(["git", "config", "user.name", "Release Test"], cwd=repo)
            subprocess.check_call(["git", "config", "user.email", "release@example.org"], cwd=repo)
            (repo / "crates" / "unleash-store" / "src").mkdir(parents=True)
            (repo / "crates" / "unleash-store" / "src" / "schema.sql").write_text(
                "CREATE TABLE test(id INT);\n", encoding="utf-8"
            )
            (repo / "deploy" / "k8s").mkdir(parents=True)
            (repo / "deploy" / "k8s" / "deployment.yaml").write_text(
                "kind: Deployment\n", encoding="utf-8"
            )
            subprocess.check_call(["git", "add", "."], cwd=repo)
            subprocess.check_call(
                ["git", "commit", "-q", "-m", "chore(init): baseline v1.0.2"],
                cwd=repo,
            )
            subprocess.check_call(["git", "tag", "v1.0.2"], cwd=repo)
            (repo / "crates" / "unleash-store" / "src" / "schema.sql").write_text(
                "CREATE TABLE test(id INT, label TEXT);\n", encoding="utf-8"
            )
            (repo / "deploy" / "k8s" / "deployment.yaml").write_text(
                "kind: Deployment\nmetadata:\n  name: unleash\n", encoding="utf-8"
            )
            subprocess.check_call(["git", "add", "."], cwd=repo)
            subprocess.check_call(
                ["git", "commit", "-q", "-m", "feat(release): harmonise ovpt.release.v1"],
                cwd=repo,
            )
            real_sha = subprocess.check_output(
                ["git", "rev-parse", "HEAD"], cwd=repo, text=True
            ).strip()

            assets_dir = root / "assets"
            assets_dir.mkdir()
            all_expected = helper.expected_ovpt_v1_assets(
                tag, include_linux_arm64=True, include_sha256sums_txt=False
            )
            for fname in all_expected:
                if fname == f"release-manifest-{tag}.json":
                    continue
                if fname == f"sbom-source-{tag}.cdx.json":
                    (assets_dir / fname).write_text(
                        json.dumps(
                            {
                                "bomFormat": "CycloneDX",
                                "specVersion": "1.5",
                                "components": [{"name": "unleash", "version": "1.0.0"}],
                            }
                        ),
                        encoding="utf-8",
                    )
                elif fname.endswith(".tar.gz"):
                    with tarfile.open(assets_dir / fname, "w:gz") as tf:
                        payload = b'{"bomFormat":"CycloneDX","specVersion":"1.5"}\n'
                        info = tarfile.TarInfo("item.json")
                        info.size = len(payload)
                        tf.addfile(info, io.BytesIO(payload))
                else:
                    (assets_dir / fname).write_text(f"payload {fname}\n", encoding="utf-8")

            binaries = helper.collect_binaries(assets_dir, tag, include_linux_arm64=True)
            self.assertEqual(len(binaries), 7)

            work = root / "work"
            work.mkdir()
            (work / "binaries.json").write_text(json.dumps(binaries), encoding="utf-8")
            (work / "images-digests.json").write_text(
                json.dumps(
                    {
                        "unleash-dockerhub": {"digest": digest, "platforms": ["linux/amd64"]},
                        "unleash-ghcr": {"digest": digest, "platforms": ["linux/amd64"]},
                    }
                ),
                encoding="utf-8",
            )
            (work / "scout-summary.json").write_text(
                json.dumps(
                    {
                        "unleash-dockerhub": {
                            "critical": 0,
                            "high_fixable": 0,
                            "high_unfixed": 0,
                            "medium": 0,
                            "gate": "PASS",
                        },
                        "unleash-ghcr": {
                            "critical": 0,
                            "high_fixable": 0,
                            "high_unfixed": 0,
                            "medium": 0,
                            "gate": "PASS",
                        },
                    }
                ),
                encoding="utf-8",
            )
            (work / "deps-audit.json").write_text(
                json.dumps(
                    {
                        "critical": 0,
                        "high_fixable": 0,
                        "high_unfixed": 0,
                        "medium": 0,
                        "gate": "PASS",
                    }
                ),
                encoding="utf-8",
            )

            out_md = work / f"release-notes-{tag}.md"
            out_json = assets_dir / f"release-manifest-{tag}.json"
            proc = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(RENDERER_PATH),
                    "--manifest",
                    str(MANIFEST_PATH),
                    "--tag",
                    tag,
                    "--commit-sha",
                    real_sha,
                    "--released-at",
                    "2026-12-19T15:00:00Z",
                    "--prerelease",
                    "auto",
                    "--ci-run-url",
                    "https://github.com/ovpt-production/unleash/actions/runs/123456",
                    "--repo-dir",
                    str(repo),
                    "--images-digests",
                    str(work / "images-digests.json"),
                    "--scout-summary",
                    str(work / "scout-summary.json"),
                    "--deps-audit",
                    str(work / "deps-audit.json"),
                    "--binaries",
                    str(work / "binaries.json"),
                    "--assets-dir",
                    str(assets_dir),
                    "--out-md",
                    str(out_md),
                    "--out-json",
                    str(out_json),
                    "--fail-on-gate",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)

            md = out_md.read_text(encoding="utf-8")
            receipt = json.loads(out_json.read_text(encoding="utf-8"))

            self.assertIn("# OVPT Unleash — `v26.12.20.0-rc.0`", md)
            self.assertIn("`Autonome` · `OVPT Cloud (Proxy AI-Guard)` · `OVPT Airgap (Nemotron)`", md)
            self.assertIn("https://hub.docker.com/r/dolicorp/unleash", md)
            self.assertIn("https://github.com/ovpt-production/unleash/pkgs/container/unleash", md)
            self.assertIn(digest, md)
            self.assertIn("ovpt-unleash-v26.12.20.0-rc.0-linux-x86_64.tar.gz", md)
            self.assertIn("ovpt-unleash_26.12.20.0~rc.0_amd64.deb", md)
            self.assertIn("ovpt-unleash-v26.12.20.0-rc.0-macos-aarch64.dmg", md)
            self.assertIn("`PASS — 0 Critique · 0 Élevée corrigeable`", md)
            self.assertIn(f"`sbom-source-{tag}.cdx.json`", md)
            self.assertIn(f"`sbom-images-{tag}.tar.gz`", md)
            self.assertIn(f"`third-party-licenses-{tag}.txt`", md)
            self.assertIn("`SHA256SUMS.txt`", md)
            self.assertIn("gh attestation verify SHA256SUMS.txt -R ovpt-production/unleash", md)
            self.assertIn("crates/unleash-store/src/schema.sql", md)
            self.assertIn("deploy/k8s/deployment.yaml", md)

            self.assertEqual(receipt["schema"], "ovpt.release.v1")
            self.assertEqual(receipt["product"], "unleash")
            self.assertEqual(receipt["security_gate"], "PASS")
            self.assertTrue(receipt["prerelease"])
            self.assertEqual(len(receipt["images"]), 2)
            self.assertEqual(len(receipt["binaries"]), 7)

            # Unified SHA256SUMS.txt covers 100% of allowlisted assets and zero-secret audit passes.
            sums_txt = helper.write_unified_sha256sums(assets_dir, tag, include_linux_arm64=True)
            lines = sums_txt.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines), len(all_expected))
            self.assertEqual([ln.split("  ", 1)[1] for ln in lines], list(all_expected))
            self.assertEqual(helper.scan_path_for_secrets(out_md, []), [])
            self.assertEqual(helper.scan_path_for_secrets(assets_dir, []), [])

            # Fail-closed gate check: 1 fixable High in Scout -> exit 2 & security_gate=FAIL.
            (work / "scout-summary-fail.json").write_text(
                json.dumps(
                    {
                        "unleash-dockerhub": {
                            "critical": 0,
                            "high_fixable": 1,
                            "high_unfixed": 0,
                            "medium": 0,
                            "gate": "FAIL",
                        },
                        "unleash-ghcr": {
                            "critical": 0,
                            "high_fixable": 1,
                            "high_unfixed": 0,
                            "medium": 0,
                            "gate": "FAIL",
                        },
                    }
                ),
                encoding="utf-8",
            )
            fail_proc = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(RENDERER_PATH),
                    "--manifest",
                    str(MANIFEST_PATH),
                    "--tag",
                    "v26.12.20.0",
                    "--previous-tag",
                    "v1.0.2",
                    "--commit-sha",
                    real_sha,
                    "--repo-dir",
                    str(repo),
                    "--images-digests",
                    str(work / "images-digests.json"),
                    "--scout-summary",
                    str(work / "scout-summary-fail.json"),
                    "--deps-audit",
                    str(work / "deps-audit.json"),
                    "--out-md",
                    str(work / "fail.md"),
                    "--out-json",
                    str(work / "fail.json"),
                    "--fail-on-gate",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(fail_proc.returncode, 2)
            fail_receipt = json.loads((work / "fail.json").read_text(encoding="utf-8"))
            self.assertEqual(fail_receipt["security_gate"], "FAIL")
            self.assertEqual(fail_receipt["previous_tag"], "v1.0.2")

            # Legacy SemVer as target tag is rejected fail-closed by v1.1 CalVer renderer.
            bad_tag_proc = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(RENDERER_PATH),
                    "--manifest",
                    str(MANIFEST_PATH),
                    "--tag",
                    "v1.0.0",
                    "--commit-sha",
                    real_sha,
                    "--repo-dir",
                    str(repo),
                    "--out-md",
                    str(work / "bad.md"),
                    "--out-json",
                    str(work / "bad.json"),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(bad_tag_proc.returncode, 0)
            self.assertIn("CalVer", bad_tag_proc.stderr)

            # Invalid Gregorian calendar date (2026 is not leap) is rejected fail-closed (FIAB-049).
            bad_date_proc = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(RENDERER_PATH),
                    "--manifest",
                    str(MANIFEST_PATH),
                    "--tag",
                    "v26.02.29.0",
                    "--commit-sha",
                    real_sha,
                    "--repo-dir",
                    str(repo),
                    "--out-md",
                    str(work / "bad-date.md"),
                    "--out-json",
                    str(work / "bad-date.json"),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(bad_date_proc.returncode, 0)

    def test_cld_065_ensure_pinned_tool_rejects_tampered_cached_binary_and_cosign_pinned(self) -> None:
        helper = load_helper()
        self.assertIn("cosign", helper.PINNED_TOOLS)
        for name, spec in helper.PINNED_TOOLS.items():
            self.assertRegex(spec["sha256"], r"^[0-9a-f]{64}$", f"archive sha256 for {name}")
            self.assertRegex(
                spec["binary_sha256"], r"^[0-9a-f]{64}$", f"binary sha256 for {name}"
            )
        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            fake_bin = td / "cosign"
            fake_bin.write_bytes(b"#!/bin/sh\necho tampered\n")
            fake_bin.chmod(0o755)
            (td / ".cosign.archive-sha256").write_text(
                helper.PINNED_TOOLS["cosign"]["sha256"] + "\n", encoding="utf-8"
            )
            with self.assertRaises(RuntimeError) as ctx:
                helper.verify_pinned_binary("cosign", fake_bin)
            self.assertIn("CLD-065", str(ctx.exception))

    def test_comp_041_sign_oci_images_dry_run_and_live_keyless_oidc(self) -> None:
        helper = load_helper()
        digest = "sha256:" + ("e" * 64)
        digests = {
            "unleash-ghcr": {
                "registry": "ghcr",
                "repository": "ovpt-production/unleash",
                "digest": digest,
            },
            "unleash-dockerhub": {
                "registry": "dockerhub",
                "repository": "dolicorp/unleash",
                "digest": digest,
            },
        }
        calls: list[list[str]] = []

        def fake_run(cmd, **_kwargs):
            calls.append(list(cmd))
            if "triangulate" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout=f"{cmd[-1]}.sig\n", stderr="")
            return subprocess.CompletedProcess(cmd, 0, stdout="cosign v3.1.7\n", stderr="")

        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            fake_cosign = td / "cosign"
            fake_cosign.write_bytes(b"fake-cosign")
            fake_cosign.chmod(0o755)
            sums = td / "SHA256SUMS.txt"
            sums.write_text("0" * 64 + "  asset.tar.gz\n", encoding="utf-8")

            dry_res = helper.sign_oci_images(
                digests,
                cosign_bin=fake_cosign,
                docker_config=td,
                dockerhub_enabled=True,
                dry_run=True,
                github_repository="ovpt-production/unleash",
                sha256sums_path=sums,
                verify_binary_hash=False,
                run_fn=fake_run,
            )
            self.assertEqual(dry_res["status"], "PASS")
            self.assertFalse(dry_res["registry_mutated"])
            self.assertTrue(dry_res["offline_blob_roundtrip_verified"])
            self.assertTrue(any("signing-config" in c for c in calls))
            self.assertTrue(any("sign-blob" in c and "--bundle" in c for c in calls))
            self.assertTrue(any("verify-blob" in c and "--bundle" in c for c in calls))
            self.assertFalse(any("sign" in c for c in calls))

            calls.clear()
            live_res = helper.sign_oci_images(
                digests,
                cosign_bin=fake_cosign,
                docker_config=td,
                dockerhub_enabled=True,
                dry_run=False,
                github_repository="ovpt-production/unleash",
                verify_binary_hash=False,
                run_fn=fake_run,
            )
            self.assertEqual(live_res["status"], "PASS")
            self.assertEqual(live_res["mode"], "keyless_oidc")
            self.assertTrue(live_res["registry_mutated"])
            self.assertEqual(len(live_res["targets"]), 2)
            self.assertTrue(any("sign" in c and f"ghcr.io/ovpt-production/unleash@{digest}" in c for c in calls))
            self.assertTrue(any("verify" in c and "--certificate-oidc-issuer" in c for c in calls))

    def test_m183_164_cosign_verify_retries_transient_dockerhub_propagation_then_succeeds(self) -> None:
        helper = load_helper()
        self.assertEqual(helper.DEFAULT_COSIGN_VERIFY_MAX_ATTEMPTS, 5)
        self.assertEqual(helper.DEFAULT_COSIGN_VERIFY_BACKOFF_SECS, (5.0, 5.0, 10.0, 10.0))

        digest = "sha256:" + ("f" * 64)
        ghcr_ref = f"ghcr.io/ovpt-production/unleash@{digest}"
        dockerhub_ref = f"docker.io/dolicorp/unleash@{digest}"
        digests = {
            "unleash-ghcr": {
                "registry": "ghcr",
                "repository": "ovpt-production/unleash",
                "digest": digest,
            },
            "unleash-dockerhub": {
                "registry": "dockerhub",
                "repository": "dolicorp/unleash",
                "digest": digest,
            },
        }
        sign_counts: dict[str, int] = {}
        verify_counts: dict[str, int] = {}
        sleep_calls: list[float] = []

        def fake_run(cmd, **_kwargs):
            subcmd = cmd[1]
            if subcmd == "version":
                return subprocess.CompletedProcess(cmd, 0, stdout="cosign v3.1.7\n", stderr="")
            if subcmd == "sign":
                ref = cmd[-1]
                sign_counts[ref] = sign_counts.get(ref, 0) + 1
                return subprocess.CompletedProcess(cmd, 0, stdout="Pushed signature\n", stderr="")
            if subcmd == "verify":
                ref = cmd[-1]
                verify_counts[ref] = verify_counts.get(ref, 0) + 1
                if ref == dockerhub_ref and verify_counts[ref] < 3:
                    return subprocess.CompletedProcess(
                        cmd,
                        1,
                        stdout="",
                        stderr="Error: no matching signatures: manifest unknown on docker.io",
                    )
                return subprocess.CompletedProcess(cmd, 0, stdout="Verification OK\n", stderr="")
            raise AssertionError(f"unexpected cosign subcommand: {cmd}")

        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            fake_cosign = td / "cosign"
            fake_cosign.write_bytes(b"fake-cosign")
            fake_cosign.chmod(0o755)

            live_res = helper.sign_oci_images(
                digests,
                cosign_bin=fake_cosign,
                docker_config=td,
                dockerhub_enabled=True,
                dry_run=False,
                github_repository="ovpt-production/unleash",
                verify_binary_hash=False,
                run_fn=fake_run,
                sleep_fn=sleep_calls.append,
            )

        self.assertEqual(live_res["status"], "PASS")
        self.assertEqual(live_res["mode"], "keyless_oidc")
        self.assertTrue(live_res["registry_mutated"])
        self.assertEqual(live_res["verify_max_attempts"], 5)
        self.assertEqual(live_res["verify_attempts"][ghcr_ref], 1)
        self.assertEqual(live_res["verify_attempts"][dockerhub_ref], 3)
        self.assertEqual(sleep_calls, [5.0, 5.0])
        self.assertEqual(sign_counts, {ghcr_ref: 1, dockerhub_ref: 1})
        self.assertEqual(verify_counts, {ghcr_ref: 1, dockerhub_ref: 3})

    def test_m183_164_cosign_verify_fail_closed_after_exhausting_all_attempts(self) -> None:
        helper = load_helper()
        digest = "sha256:" + ("d" * 64)
        dockerhub_ref = f"docker.io/dolicorp/unleash@{digest}"
        digests = {
            "unleash-dockerhub": {
                "registry": "dockerhub",
                "repository": "dolicorp/unleash",
                "digest": digest,
            },
        }
        verify_calls = 0
        sleep_calls: list[float] = []

        def fake_run(cmd, **_kwargs):
            nonlocal verify_calls
            subcmd = cmd[1]
            if subcmd == "version":
                return subprocess.CompletedProcess(cmd, 0, stdout="cosign v3.1.7\n", stderr="")
            if subcmd == "sign":
                return subprocess.CompletedProcess(cmd, 0, stdout="Pushed signature\n", stderr="")
            if subcmd == "verify":
                verify_calls += 1
                return subprocess.CompletedProcess(
                    cmd,
                    1,
                    stdout="",
                    stderr="Error: invalid signature: certificate identity mismatch",
                )
            raise AssertionError(f"unexpected cosign subcommand: {cmd}")

        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            fake_cosign = td / "cosign"
            fake_cosign.write_bytes(b"fake-cosign")
            fake_cosign.chmod(0o755)

            with self.assertRaises(RuntimeError) as ctx:
                helper.sign_oci_images(
                    digests,
                    cosign_bin=fake_cosign,
                    docker_config=td,
                    dockerhub_enabled=True,
                    dry_run=False,
                    github_repository="ovpt-production/unleash",
                    verify_binary_hash=False,
                    run_fn=fake_run,
                    sleep_fn=sleep_calls.append,
                )

        self.assertIn(f"cosign verify failed for {dockerhub_ref} after 5 attempts", str(ctx.exception))
        self.assertIn("invalid signature", str(ctx.exception))
        self.assertEqual(verify_calls, 5)
        self.assertEqual(sleep_calls, [5.0, 5.0, 10.0, 10.0])

    def test_m183_164_cosign_verify_validation_empty_backoff_cli_and_workflow(self) -> None:
        helper = load_helper()
        digest = "sha256:" + ("c" * 64)
        dockerhub_ref = f"docker.io/dolicorp/unleash@{digest}"
        digests = {
            "unleash-dockerhub": {
                "registry": "dockerhub",
                "repository": "dolicorp/unleash",
                "digest": digest,
            },
        }
        verify_calls = 0
        sleep_calls: list[float] = []

        def fake_run_empty_backoff(cmd, **_kwargs):
            nonlocal verify_calls
            if cmd[1] == "verify":
                verify_calls += 1
                if verify_calls == 1:
                    return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="transient error")
            return subprocess.CompletedProcess(cmd, 0, stdout="ok\n", stderr="")

        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            fake_cosign = td / "cosign"
            fake_cosign.write_bytes(b"fake-cosign")
            fake_cosign.chmod(0o755)

            # Empty backoff tuple falls back to 5.0s default delay.
            res = helper.sign_oci_images(
                digests,
                cosign_bin=fake_cosign,
                docker_config=td,
                dockerhub_enabled=True,
                dry_run=False,
                github_repository="ovpt-production/unleash",
                verify_binary_hash=False,
                verify_max_attempts=3,
                verify_backoff_secs=(),
                run_fn=fake_run_empty_backoff,
                sleep_fn=sleep_calls.append,
            )
            self.assertEqual(res["verify_attempts"][dockerhub_ref], 2)
            self.assertEqual(res["verify_max_attempts"], 3)
            self.assertEqual(sleep_calls, [5.0])

            # Invalid parameters must fail closed with ValueError.
            with self.assertRaises(ValueError):
                helper.sign_oci_images(
                    digests,
                    cosign_bin=fake_cosign,
                    docker_config=td,
                    dockerhub_enabled=True,
                    dry_run=False,
                    github_repository="ovpt-production/unleash",
                    verify_binary_hash=False,
                    verify_max_attempts=0,
                    run_fn=fake_run_empty_backoff,
                    sleep_fn=sleep_calls.append,
                )
            with self.assertRaises(ValueError):
                helper.sign_oci_images(
                    digests,
                    cosign_bin=fake_cosign,
                    docker_config=td,
                    dockerhub_enabled=True,
                    dry_run=False,
                    github_repository="ovpt-production/unleash",
                    verify_binary_hash=False,
                    verify_backoff_secs=(5.0, -1.0),
                    run_fn=fake_run_empty_backoff,
                    sleep_fn=sleep_calls.append,
                )

        # CLI flags & defaults on `sign-oci-images`.
        parser = helper._build_parser()
        parsed_default = parser.parse_args(
            [
                "sign-oci-images",
                "--cosign",
                "/tmp/cosign",
                "--digests",
                "/tmp/digests.json",
                "--docker-config",
                "/tmp/docker",
                "--github-repository",
                "ovpt-production/unleash",
                "--out",
                "/tmp/out.json",
            ]
        )
        self.assertEqual(parsed_default.verify_max_attempts, 5)
        self.assertEqual(parsed_default.verify_backoff_secs, "5,5,10,10")

        parsed_custom = parser.parse_args(
            [
                "sign-oci-images",
                "--cosign",
                "/tmp/cosign",
                "--digests",
                "/tmp/digests.json",
                "--docker-config",
                "/tmp/docker",
                "--github-repository",
                "ovpt-production/unleash",
                "--verify-max-attempts",
                "7",
                "--verify-backoff-secs",
                "2.5,5,10",
                "--out",
                "/tmp/out.json",
            ]
        )
        self.assertEqual(parsed_custom.verify_max_attempts, 7)
        self.assertEqual(parsed_custom.verify_backoff_secs, "2.5,5,10")
        self.assertEqual(helper._parse_verify_backoff_secs("5,5,10,10"), (5.0, 5.0, 10.0, 10.0))
        self.assertEqual(helper._parse_verify_backoff_secs(""), ())
        for bad_raw in ("5,-1", "5,,10", "abc", "nan", "inf"):
            with self.assertRaises(ValueError):
                helper._parse_verify_backoff_secs(bad_raw)

        # Workflow `.github/workflows/release.yml` must wire explicit flags + M183 §164 comment.
        workflow_text = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertIn("--verify-max-attempts 5", workflow_text)
        self.assertIn("--verify-backoff-secs 5,5,10,10", workflow_text)
        self.assertIn("M183 §164", workflow_text)
        if yaml is not None:
            parsed_wf = yaml.safe_load(workflow_text)
            publish_steps = parsed_wf["jobs"]["publish-release"]["steps"]
            cosign_step = next(
                (
                    s
                    for s in publish_steps
                    if str(s.get("name", ""))
                    == "Sign and verify immutable OCI digests with Cosign keyless OIDC (COMP-041, live release only)"
                ),
                None,
            )
            self.assertIsNotNone(cosign_step)
            step_run = str(cosign_step.get("run", ""))
            self.assertIn("--verify-max-attempts 5", step_run)
            self.assertIn("--verify-backoff-secs 5,5,10,10", step_run)
            self.assertIn("M183 §164", step_run)

    def test_resolve_oci_digests_strict_live_and_dry_run_ancestor_fallback(self) -> None:
        helper = load_helper()
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        head_sha = "1" * 40
        ancestor_sha = "a" * 40
        amd64_digest = "sha256:" + ("c" * 64)
        raw_index = _make_fake_oci_index(amd64_digest)
        expected_index_digest = "sha256:" + hashlib.sha256(raw_index).hexdigest()

        def inspect_raw_ancestor_only(ref: str, _auth: str | None) -> bytes | None:
            if ref in (
                f"docker://ghcr.io/ovpt-production/unleash:sha-{ancestor_sha[:8]}",
                f"docker://docker.io/dolicorp/unleash:sha-{ancestor_sha[:8]}",
            ):
                return raw_index
            return None

        def inspect_cfg(ref: str, _auth: str | None) -> dict:
            if expected_index_digest in ref:
                return {"config": {"Labels": {"org.opencontainers.image.revision": ancestor_sha}}}
            return {}

        # 1. Live mode (dry_run=False) MUST fail closed when HEAD has no exact-SHA OCI image.
        with self.assertRaisesRegex(RuntimeError, "strict exact SHA"):
            helper.resolve_oci_digests(
                manifest,
                commit_sha=head_sha,
                tag="v26.12.20.0",
                repo_dir=REPO_ROOT,
                dry_run=False,
                inspect_raw_fn=inspect_raw_ancestor_only,
                inspect_config_fn=inspect_cfg,
                ancestors_fn=lambda _r, _c: [ancestor_sha],
            )

        # 2. Dry-run mode (dry_run=True) cleanly falls back to latest attested build-path ancestor.
        resolved = helper.resolve_oci_digests(
            manifest,
            commit_sha=head_sha,
            tag="v26.12.20.0-rc.0",
            repo_dir=REPO_ROOT,
            dry_run=True,
            inspect_raw_fn=inspect_raw_ancestor_only,
            inspect_config_fn=inspect_cfg,
            ancestors_fn=lambda _r, _c: [ancestor_sha],
        )
        self.assertEqual(resolved["unleash-ghcr"]["digest"], expected_index_digest)
        self.assertEqual(resolved["unleash-dockerhub"]["digest"], expected_index_digest)
        self.assertEqual(resolved["unleash-ghcr"]["source_commit"], ancestor_sha)
        self.assertTrue(resolved["unleash-ghcr"]["dry_run_fallback"])

        # 3. Docker Hub digest mismatch fails closed even in dry_run=True.
        def inspect_raw_mismatch(ref: str, _auth: str | None) -> bytes | None:
            from urllib.parse import urlparse

            reg_host = urlparse(ref if "://" in ref else f"docker://{ref}").hostname
            if reg_host == "ghcr.io" and ancestor_sha[:8] in ref:
                return raw_index
            if reg_host == "docker.io" and ancestor_sha[:8] in ref:
                return _make_fake_oci_index("sha256:" + ("d" * 64))
            return None

        with self.assertRaisesRegex(RuntimeError, "digest mismatch"):
            helper.resolve_oci_digests(
                manifest,
                commit_sha=head_sha,
                tag="v1.0.0-rc.0",
                repo_dir=REPO_ROOT,
                dry_run=True,
                inspect_raw_fn=inspect_raw_mismatch,
                inspect_config_fn=inspect_cfg,
                ancestors_fn=lambda _r, _c: [ancestor_sha],
            )

        # 4. Exact SHA live mode succeeds when exact revision matches.
        def inspect_raw_exact(ref: str, _auth: str | None) -> bytes | None:
            if f"sha-{head_sha[:8]}" in ref:
                return raw_index
            return None

        resolved_live = helper.resolve_oci_digests(
            manifest,
            commit_sha=head_sha,
            tag="v1.0.0",
            repo_dir=REPO_ROOT,
            dry_run=False,
            inspect_raw_fn=inspect_raw_exact,
            inspect_config_fn=lambda _r, _a: {
                "config": {"Labels": {"org.opencontainers.image.revision": head_sha}}
            },
            ancestors_fn=lambda _r, _c: [],
        )
        self.assertFalse(resolved_live["unleash-dockerhub"]["dry_run_fallback"])
        self.assertEqual(resolved_live["unleash-dockerhub"]["source_commit"], head_sha)

    def test_retag_oci_images_idempotent_conflict_and_preserve_digests(self) -> None:
        helper = load_helper()
        raw_index = _make_fake_oci_index("sha256:" + ("c" * 64))
        expected_digest = "sha256:" + hashlib.sha256(raw_index).hexdigest()
        digests = {
            "unleash-ghcr": {
                "registry": "ghcr",
                "repository": "ovpt-production/unleash",
                "digest": expected_digest,
            },
            "unleash-dockerhub": {
                "registry": "dockerhub",
                "repository": "dolicorp/unleash",
                "digest": expected_digest,
            },
        }
        with tempfile.TemporaryDirectory() as tmp:
            auth = Path(tmp) / "config.json"
            auth.write_text('{"auths":{}}', encoding="utf-8")

            # Absent -> copies with --all --preserve-digests -> verifies post-retag digest.
            registry_state: dict[str, bytes] = {}
            copied_cmds: list[list[str]] = []

            def fake_inspect(ref: str, _auth: str) -> bytes | None:
                return registry_state.get(ref)

            def fake_run(cmd: list[str], **_kwargs) -> subprocess.CompletedProcess[str]:
                copied_cmds.append(cmd)
                registry_state[cmd[-1]] = raw_index
                return subprocess.CompletedProcess(cmd, 0, "", "")

            promoted = helper.retag_oci_images(
                digests,
                tag="v1.0.0",
                authfile=str(auth),
                dockerhub_enabled=True,
                inspect_raw_fn=fake_inspect,
                run_fn=fake_run,
            )
            self.assertEqual(len(promoted), 2)
            self.assertEqual(len(copied_cmds), 2)
            for cmd in copied_cmds:
                self.assertIn("--all", cmd)
                self.assertIn("--preserve-digests", cmd)

            # Conflict with different digest fails closed.
            conflict_raw = _make_fake_oci_index("sha256:" + ("f" * 64))
            registry_state["docker://ghcr.io/ovpt-production/unleash:v1.0.0"] = conflict_raw
            with self.assertRaisesRegex(RuntimeError, "conflict"):
                helper.retag_oci_images(
                    digests,
                    tag="v1.0.0",
                    authfile=str(auth),
                    dockerhub_enabled=True,
                    inspect_raw_fn=fake_inspect,
                    run_fn=fake_run,
                )

    def test_parse_oci_scan_scout_and_trivy_gates(self) -> None:
        helper = load_helper()
        empty_sarif = {"runs": [{"tool": {"driver": {"rules": []}}, "results": []}]}
        unfixed_high_sarif = {
            "runs": [
                {
                    "tool": {
                        "driver": {
                            "rules": [
                                {
                                    "id": "CVE-2026-0001",
                                    "properties": {
                                        "cvssV3_severity": "HIGH",
                                        "fixed_version": "not fixed",
                                        "purls": ["pkg:deb/debian/openssl@3.0.1"],
                                    },
                                }
                            ]
                        }
                    },
                    "results": [{"ruleId": "CVE-2026-0001"}],
                }
            ]
        }
        fixable_high_sarif = {
            "runs": [
                {
                    "tool": {
                        "driver": {
                            "rules": [
                                {
                                    "id": "CVE-2026-0002",
                                    "properties": {
                                        "cvssV3_severity": "HIGH",
                                        "fixed_version": "3.0.2",
                                        "purls": ["pkg:deb/debian/openssl@3.0.1"],
                                    },
                                }
                            ]
                        }
                    },
                    "results": [{"ruleId": "CVE-2026-0002"}],
                }
            ]
        }

        # Unfixed HIGH only -> gate PASS (0C / 0H fixable).
        entry_ok, _ = helper.parse_oci_scan_docker_scout(
            unfixed_high_sarif,
            empty_sarif,
            gate_rc=0,
            digest="sha256:" + ("a" * 64),
            target_ref="docker.io/dolicorp/unleash@sha256:" + ("a" * 64),
        )
        self.assertEqual(entry_ok["gate"], "PASS")
        self.assertEqual(entry_ok["high_fixable"], 0)
        self.assertEqual(entry_ok["high_unfixed"], 1)

        # Fixable HIGH -> gate FAIL.
        entry_fail, _ = helper.parse_oci_scan_docker_scout(
            fixable_high_sarif,
            fixable_high_sarif,
            gate_rc=2,
            digest="sha256:" + ("a" * 64),
            target_ref="docker.io/dolicorp/unleash@sha256:" + ("a" * 64),
        )
        self.assertEqual(entry_fail["gate"], "FAIL")
        self.assertEqual(entry_fail["high_fixable"], 1)

        # Operational exit code -> raises RuntimeError (fail closed).
        with self.assertRaisesRegex(RuntimeError, "operational failure"):
            helper.parse_oci_scan_docker_scout(
                empty_sarif,
                empty_sarif,
                gate_rc=1,
                digest="sha256:" + ("a" * 64),
                target_ref="docker.io/dolicorp/unleash@sha256:" + ("a" * 64),
            )

        # Trivy fallback: PASS on clean, FAIL on fixable CRITICAL.
        trivy_clean = {"Results": [{"Target": "debian", "Vulnerabilities": []}]}
        t_ok, _ = helper.parse_oci_scan_trivy(
            trivy_clean,
            gate_rc=0,
            digest="sha256:" + ("a" * 64),
            target_ref="ghcr.io/ovpt-production/unleash@sha256:" + ("a" * 64),
        )
        self.assertEqual(t_ok["gate"], "PASS")

        trivy_bad = {
            "Results": [
                {
                    "Target": "debian",
                    "Vulnerabilities": [
                        {
                            "VulnerabilityID": "CVE-2026-9999",
                            "PkgName": "zlib1g",
                            "InstalledVersion": "1.3",
                            "FixedVersion": "1.3.1",
                            "Severity": "CRITICAL",
                        }
                    ],
                }
            ]
        }
        t_fail, _ = helper.parse_oci_scan_trivy(
            trivy_bad,
            gate_rc=1,
            digest="sha256:" + ("a" * 64),
            target_ref="ghcr.io/ovpt-production/unleash@sha256:" + ("a" * 64),
        )
        self.assertEqual(t_fail["gate"], "FAIL")
        self.assertEqual(t_fail["critical"], 1)

    def test_aggregate_deps_audit_cargo_deny_and_pnpm_audit(self) -> None:
        helper = load_helper()
        cd_ok = json.dumps(
            {
                "type": "summary",
                "fields": {
                    "advisories": {"errors": 0},
                    "licenses": {"errors": 0},
                    "bans": {"errors": 0},
                    "sources": {"errors": 0},
                },
            }
        )
        pnpm_ok = {
            "actions": [],
            "advisories": {},
            "metadata": {
                "vulnerabilities": {"info": 0, "low": 0, "moderate": 0, "high": 0, "critical": 0}
            },
        }
        res_ok = helper.aggregate_deps_audit(cd_ok, 0, pnpm_ok, 0)
        self.assertEqual(res_ok["gate"], "PASS")
        self.assertEqual(res_ok["critical"], 0)
        self.assertEqual(res_ok["high_fixable"], 0)

        pnpm_high_fix = {
            "advisories": {
                "1001": {"severity": "high", "patched_versions": ">=2.0.1"},
                "1002": {"severity": "high", "patched_versions": "<0.0.0"},
            },
            "metadata": {
                "vulnerabilities": {"info": 0, "low": 0, "moderate": 0, "high": 2, "critical": 0}
            },
        }
        res_fail = helper.aggregate_deps_audit(cd_ok, 0, pnpm_high_fix, 1)
        self.assertEqual(res_fail["gate"], "FAIL")
        self.assertEqual(res_fail["high_fixable"], 1)
        self.assertEqual(res_fail["high_unfixed"], 1)

        res_op_fail = helper.aggregate_deps_audit(cd_ok, 0, pnpm_ok, 1)
        self.assertEqual(res_op_fail["gate"], "FAIL")

        with self.assertRaisesRegex(ValueError, "missing 'summary'"):
            helper.aggregate_deps_audit("not json\n", 0, pnpm_ok, 0)

        with self.assertRaisesRegex(ValueError, "error payload"):
            helper.aggregate_deps_audit(cd_ok, 0, {"error": {"summary": "network"}}, 1)

    def test_audit_secrets_detects_patterns_env_and_tarball_members(self) -> None:
        helper = load_helper()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            clean = root / "release-notes-v1.0.0.md"
            clean.write_text("# OVPT Unleash — v1.0.0\n0 secrets here.\n", encoding="utf-8")
            self.assertEqual(helper.scan_path_for_secrets(clean, []), [])

            leaked = root / "leaked.json"
            leaked.write_text('{"token": "dckr_oat_abcdefghijklmnop"}\n', encoding="utf-8")
            hits = helper.scan_path_for_secrets(leaked, [])
            self.assertEqual(len(hits), 1)
            self.assertIn("dockerhub_oat", hits[0])

            secret_val = "SuperSecretValue123456"
            b64_val = base64.b64encode(f"dolicorp:{secret_val}".encode("utf-8")).decode("ascii")
            tar_path = root / "security-reports-v1.0.0.tar.gz"
            with tarfile.open(tar_path, "w:gz") as tf:
                payload = f"auth={b64_val}\n".encode("utf-8")
                info = tarfile.TarInfo("scout.json")
                info.size = len(payload)
                tf.addfile(info, io.BytesIO(payload))
            tar_hits = helper.scan_path_for_secrets(
                tar_path, [("DOCKERHUB_BASIC_B64", b64_val)]
            )
            self.assertEqual(len(tar_hits), 1)
            self.assertIn("DOCKERHUB_BASIC_B64", tar_hits[0])

            # M287 (#247): audit-secrets CLI must fail closed without logging any secret or key name.
            err_buf = io.StringIO()
            old_stderr = sys.stderr
            old_tok = os.environ.get("DOCKERHUB_TOKEN")
            os.environ["DOCKERHUB_TOKEN"] = secret_val
            try:
                sys.stderr = err_buf
                rc = helper.main(["audit-secrets", "--paths", str(leaked)])
            finally:
                sys.stderr = old_stderr
                if old_tok is None:
                    os.environ.pop("DOCKERHUB_TOKEN", None)
                else:
                    os.environ["DOCKERHUB_TOKEN"] = old_tok
            self.assertEqual(rc, 1)
            stderr_out = err_buf.getvalue()
            self.assertIn("SECRET_LEAK_DETECTED", stderr_out)
            self.assertNotIn("dckr_oat_abcdefghijklmnop", stderr_out)
            self.assertNotIn(secret_val, stderr_out)

    def test_release_workflow_static_invariants_ovpt_v1_public_github_hosted(self) -> None:
        text = WORKFLOW_PATH.read_text(encoding="utf-8")

        # 1. CLD-066 isolation: isolated CI_RELEASE_RUNS_ON pool (anti-fork) with ubuntu-24.04 fallback,
        # ZERO hardcoded self-hosted / NAS and ZERO shared CI_RUNS_ON pool on privileged release jobs.
        self.assertNotIn("self-hosted", text)
        self.assertNotIn("CI_RUNS_ON", text)
        self.assertNotRegex(text, r"(?i)\bnas\b(?=.*runs-on)|runs-on:.*nas")

        # 2. All uses: pinned by 40-hex commit SHA.
        uses_refs = re.findall(r"(?m)^\s*(?:-\s*)?uses:\s*([^\s#]+)", text)
        self.assertGreaterEqual(len(uses_refs), 15)
        for ref in uses_refs:
            self.assertRegex(ref, r"^[^@]+@[0-9a-f]{40}$", f"unpinned action: {ref}")

        # 3. Required triggers & ovpt.release.v1 components (CalVer vYY.MM.DD.FIX).
        self.assertIn("- 'v*'", text)
        self.assertIn("workflow_dispatch:", text)
        self.assertIn("dry_run:", text)
        self.assertIn("previous_tag:", text)
        self.assertIn("v26.12.20.0-rc.0", text)
        self.assertIn(".github/scripts/render_release_notes.py", text)
        self.assertIn(".github/release-manifest.json", text)
        self.assertIn("docker scout cves", text)
        self.assertIn("--only-fixed", text)
        self.assertIn("--exit-code", text)
        self.assertIn("--fail-on-gate", text)
        self.assertIn("actions/attest-build-provenance@", text)
        self.assertIn("audit-secrets", text)
        self.assertIn("GITHUB_STEP_SUMMARY", text)
        self.assertIn("sbom-source-${TAG}.cdx.json", text)
        self.assertIn("sbom-images-${TAG}.tar.gz", text)
        self.assertIn("security-reports-${TAG}.tar.gz", text)
        self.assertIn("third-party-licenses-${TAG}.txt", text)
        self.assertIn("release-manifest-${TAG}.json", text)
        self.assertIn("SHA256SUMS.txt", text)

        if yaml is not None:
            parsed = yaml.safe_load(text)
            for job_name, job in parsed["jobs"].items():
                runner = str(job["runs-on"])
                if job_name == "build-linux":
                    self.assertEqual(runner, EXPECTED_BUILD_LINUX_RUNNER)
                else:
                    self.assertIn(
                        runner,
                        ALLOWED_RELEASE_RUNNERS,
                        f"job {job_name} uses disallowed release runner: {runner}",
                    )
            publish_steps = parsed["jobs"]["publish-release"]["steps"]
            mutating_names = (
                "Re-tag verified OCI images",
                "Sign and verify immutable OCI digests with Cosign",
                "Generate SLSA v1 Build Provenance",
                "Create or update GitHub Release",
            )
            for prefix in mutating_names:
                step = next(
                    (s for s in publish_steps if str(s.get("name", "")).startswith(prefix)),
                    None,
                )
                self.assertIsNotNone(step, f"missing step starting with {prefix!r}")
                self.assertEqual(
                    step.get("if"),
                    "needs.validate.outputs.dry_run == 'false'",
                    f"mutating step {prefix!r} must be strictly gated on dry_run == 'false'",
                )
            upload_dry = next(
                (
                    s
                    for s in publish_steps
                    if str(s.get("name", "")).startswith("Upload dry-run release bundle")
                ),
                None,
            )
            self.assertIsNotNone(upload_dry)
            self.assertEqual(upload_dry.get("if"), "needs.validate.outputs.dry_run == 'true'")


if __name__ == "__main__":
    unittest.main()
