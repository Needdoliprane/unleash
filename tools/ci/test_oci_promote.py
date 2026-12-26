#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Offline decision-logic tests for ASTRA-120 digest-exact OCI promotion."""

from __future__ import annotations

import copy
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

TOOLS_CI_DIR = Path(__file__).resolve().parent
if str(TOOLS_CI_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_CI_DIR))

import oci_promote as mod  # noqa: E402

SHA_GOOD = "a" * 40
SHA_OTHER = "b" * 40
DIGEST_F = "sha256:" + ("1" * 64)
DIGEST_F_OTHER = "sha256:" + ("9" * 64)
DIGEST_M = "sha256:" + ("2" * 64)
DIGEST_M_OTHER = "sha256:" + ("8" * 64)
DIGEST_ATT = "sha256:" + ("3" * 64)
STAGING_REPO = "ghcr.io/ovpt-production/unleash"


def _make_index_doc(
    *,
    manifests: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    if manifests is not None:
        return {"schemaVersion": 2, "manifests": manifests}
    return {
        "schemaVersion": 2,
        "manifests": [
            {
                "mediaType": "application/vnd.oci.image.manifest.v1+json",
                "digest": DIGEST_M,
                "platform": {"os": "linux", "architecture": "amd64"},
            },
            {
                "mediaType": "application/vnd.oci.image.manifest.v1+json",
                "digest": DIGEST_ATT,
                "platform": {"os": "unknown", "architecture": "unknown"},
                "annotations": {
                    "vnd.docker.reference.type": "attestation-manifest",
                    "vnd.docker.reference.digest": DIGEST_M,
                },
            },
        ],
    }


def _make_att_doc(
    *,
    subject_digest: str = DIGEST_M,
    include_spdx: bool = True,
    include_slsa: bool = True,
) -> dict[str, Any]:
    layers: list[dict[str, Any]] = []
    if include_spdx:
        layers.append(
            {
                "mediaType": "application/vnd.in-toto+json",
                "annotations": {"in-toto.io/predicate-type": mod.SPDX_PREDICATE_TYPE},
            }
        )
    if include_slsa:
        layers.append(
            {
                "mediaType": "application/vnd.in-toto+json",
                "annotations": {"in-toto.io/predicate-type": "https://slsa.dev/provenance/v0.2"},
            }
        )
    return {
        "schemaVersion": 2,
        "subject": {"digest": subject_digest},
        "layers": layers,
    }


def _make_provenance_doc(
    *,
    sha: str = SHA_GOOD,
    repo: str = "ovpt-production/unleash",
) -> dict[str, Any]:
    return {
        "linux/amd64": {
            "SLSA": {
                "buildType": "https://mobyproject.org/buildkit@v1",
                "buildDefinition": {
                    "internalParameters": {
                        "github_repository": repo,
                        "github_workflow_sha": sha,
                    },
                    "externalParameters": {
                        "request": {
                            "root": {
                                "request": {
                                    "args": {
                                        "vcs:source": f"https://github.com/{repo}",
                                        "vcs:revision": sha,
                                    }
                                }
                            }
                        }
                    },
                },
            }
        }
    }


class FakeRegistry:
    def __init__(
        self,
        *,
        index_doc: dict[str, Any] | None = None,
        att_doc: dict[str, Any] | None = None,
        prov_doc: dict[str, Any] | None = None,
        image_cfg: dict[str, Any] | None = None,
        initial_tags: dict[str, str] | None = None,
    ) -> None:
        self.raw_docs: dict[str, dict[str, Any]] = {
            f"{STAGING_REPO}@{DIGEST_F}": index_doc if index_doc is not None else _make_index_doc(),
            f"{STAGING_REPO}@{DIGEST_ATT}": att_doc if att_doc is not None else _make_att_doc(),
        }
        self.prov_doc = prov_doc if prov_doc is not None else _make_provenance_doc()
        self.image_cfg = (
            image_cfg
            if image_cfg is not None
            else {"config": {"Labels": {"org.opencontainers.image.revision": SHA_GOOD}}}
        )
        self.tags: dict[str, str] = dict(initial_tags or {})
        self.create_calls: list[tuple[str, list[str]]] = []
        self.fail_on_dest_prefix: str | None = None
        self.lost_response_after_write_prefix: str | None = None

    def inspect_raw(self, ref: str) -> dict[str, Any]:
        if ref not in self.raw_docs:
            raise mod.StagingVerificationError(f"raw ref not found: {ref}")
        return copy.deepcopy(self.raw_docs[ref])

    def inspect_provenance(self, ref: str) -> dict[str, Any]:
        return copy.deepcopy(self.prov_doc)

    def inspect_image_config(self, ref: str) -> dict[str, Any] | None:
        return copy.deepcopy(self.image_cfg)

    def lookup_tag_digest(self, ref: str) -> mod.TagLookupResult:
        if ref in self.tags:
            return mod.TagLookupResult(status="found", digest=self.tags[ref])
        return mod.TagLookupResult(status="not_found")

    def create_index_tags(self, source_ref: str, target_refs: list[str]) -> None:
        self.create_calls.append((source_ref, list(target_refs)))
        if self.fail_on_dest_prefix and any(r.startswith(self.fail_on_dest_prefix) for r in target_refs):
            raise RuntimeError("simulated transport failure before registry write")
        digest = source_ref.split("@", 1)[1]
        for ref in target_refs:
            self.tags[ref] = digest
        if self.lost_response_after_write_prefix and any(
            r.startswith(self.lost_response_after_write_prefix) for r in target_refs
        ):
            raise RuntimeError("simulated lost response after Docker Hub write")


class FakeScanner:
    def __init__(
        self,
        *,
        verdict: str = "PASS",
        exit_code: int = 0,
        override_digest: str | None = None,
        override_platform: str | None = None,
        fixable_high: int = 0,
        return_none: bool = False,
    ) -> None:
        self.verdict = verdict
        self.exit_code = exit_code
        self.override_digest = override_digest
        self.override_platform = override_platform
        self.fixable_high = fixable_high
        self.return_none = return_none
        self.calls: list[tuple[str, str, str, str]] = []

    def scan(
        self,
        scanner: str,
        target_ref: str,
        *,
        expected_manifest_digest: str,
        platform: str,
    ) -> mod.ScanReceipt:
        self.calls.append((scanner, target_ref, expected_manifest_digest, platform))
        if self.return_none:
            return None  # type: ignore[return-value]
        return mod.ScanReceipt(
            scanner=scanner,
            target_ref=target_ref,
            scanned_manifest_digest=self.override_digest or expected_manifest_digest,
            platform=self.override_platform or platform,
            verdict=self.verdict,
            exit_code=self.exit_code,
            fixable_high=self.fixable_high,
        )


class OciPromoteAstra120Tests(unittest.TestCase):
    def test_nominal_single_build_scout_and_trivy_promote_exact_index_f(self) -> None:
        for dockerhub_enabled, expected_scanner in ((True, "docker-scout"), (False, "trivy")):
            with self.subTest(dockerhub_enabled=dockerhub_enabled), tempfile.TemporaryDirectory() as tmp:
                reg = FakeRegistry()
                scanner = FakeScanner()
                staged = mod.inspect_staged_index(
                    reg,
                    STAGING_REPO,
                    DIGEST_F,
                    SHA_GOOD,
                    expected_repo="ovpt-production/unleash",
                )
                self.assertEqual(staged.index_digest, DIGEST_F)
                self.assertEqual(staged.manifest_digest, DIGEST_M)

                scan = mod.run_cve_gate(scanner, staged, dockerhub_enabled=dockerhub_enabled)
                self.assertEqual(scan.scanner, expected_scanner)
                self.assertEqual(scanner.calls, [(expected_scanner, f"{STAGING_REPO}@{DIGEST_M}", DIGEST_M, "linux/amd64")])

                dests = {"ghcr": [f"{STAGING_REPO}:sha-aaaaaaaa", f"{STAGING_REPO}:dev-aaaaaaaa"]}
                if dockerhub_enabled:
                    dests["dockerhub"] = ["docker.io/dolicorp/unleash:sha-aaaaaaaa"]

                receipt_path = Path(tmp) / "receipt.json"
                receipt = mod.promote_staged_index(reg, staged, scan, dests, receipt_path=receipt_path)
                self.assertEqual(receipt.staged.index_digest, DIGEST_F)
                for dest_name, refs in dests.items():
                    for ref in refs:
                        self.assertEqual(reg.tags[ref], DIGEST_F)
                        self.assertEqual(receipt.destinations[dest_name][ref]["status"], "confirmed")
                        self.assertEqual(receipt.destinations[dest_name][ref]["observed_digest"], DIGEST_F)

    def test_refuses_zero_or_two_amd64_manifests_and_missing_attestations(self) -> None:
        # 0 linux/amd64 manifests
        reg_zero = FakeRegistry(index_doc=_make_index_doc(manifests=[{"platform": {"os": "linux", "architecture": "arm64"}, "digest": DIGEST_M}]))
        with self.assertRaises(mod.StagingVerificationError):
            mod.inspect_staged_index(reg_zero, STAGING_REPO, DIGEST_F, SHA_GOOD)

        # 2 linux/amd64 manifests
        reg_two = FakeRegistry(
            index_doc=_make_index_doc(
                manifests=[
                    {"platform": {"os": "linux", "architecture": "amd64"}, "digest": DIGEST_M},
                    {"platform": {"os": "linux", "architecture": "amd64"}, "digest": DIGEST_M_OTHER},
                ]
            )
        )
        with self.assertRaises(mod.StagingVerificationError):
            mod.inspect_staged_index(reg_two, STAGING_REPO, DIGEST_F, SHA_GOOD)

        # Missing SPDX SBOM
        reg_no_sbom = FakeRegistry(att_doc=_make_att_doc(include_spdx=False))
        with self.assertRaises(mod.StagingVerificationError):
            mod.inspect_staged_index(reg_no_sbom, STAGING_REPO, DIGEST_F, SHA_GOOD)

        # Missing SLSA provenance
        reg_no_slsa = FakeRegistry(att_doc=_make_att_doc(include_slsa=False))
        with self.assertRaises(mod.StagingVerificationError):
            mod.inspect_staged_index(reg_no_slsa, STAGING_REPO, DIGEST_F, SHA_GOOD)

        # Attestation subject digest mismatch
        reg_bad_subj = FakeRegistry(att_doc=_make_att_doc(subject_digest=DIGEST_M_OTHER))
        with self.assertRaises(mod.StagingVerificationError):
            mod.inspect_staged_index(reg_bad_subj, STAGING_REPO, DIGEST_F, SHA_GOOD)

        # Provenance revision mismatch
        reg_bad_sha = FakeRegistry(prov_doc=_make_provenance_doc(sha=SHA_OTHER))
        with self.assertRaises(mod.StagingVerificationError):
            mod.inspect_staged_index(reg_bad_sha, STAGING_REPO, DIGEST_F, SHA_GOOD)

    def test_refuses_promotion_on_non_green_or_mismatched_scan_with_zero_promotion_calls(self) -> None:
        reg = FakeRegistry()
        staged = mod.inspect_staged_index(reg, STAGING_REPO, DIGEST_F, SHA_GOOD)

        bad_scanners = [
            FakeScanner(verdict="FAIL", exit_code=1, fixable_high=2),
            FakeScanner(override_digest=DIGEST_M_OTHER),
            FakeScanner(override_platform="linux/arm64"),
            FakeScanner(return_none=True),
        ]
        for bad in bad_scanners:
            with self.assertRaises(mod.CveGateError):
                mod.run_cve_gate(bad, staged, dockerhub_enabled=True)

        # Even if someone invokes promote_staged_index with a missing or divergent scan receipt -> 0 calls.
        with self.assertRaises(mod.CveGateError):
            mod.promote_staged_index(reg, staged, None, {"ghcr": [f"{STAGING_REPO}:sha-aaaaaaaa"]})
        wrong_scan = mod.ScanReceipt(
            scanner="docker-scout",
            target_ref=f"{STAGING_REPO}@{DIGEST_M_OTHER}",
            scanned_manifest_digest=DIGEST_M_OTHER,
            platform="linux/amd64",
            verdict="PASS",
            exit_code=0,
        )
        with self.assertRaises(mod.CveGateError):
            mod.promote_staged_index(reg, staged, wrong_scan, {"ghcr": [f"{STAGING_REPO}:sha-aaaaaaaa"]})
        self.assertEqual(reg.create_calls, [])

    def test_refuses_preexisting_divergent_tag_with_zero_promotion_calls(self) -> None:
        ghcr_tag = f"{STAGING_REPO}:sha-aaaaaaaa"
        reg = FakeRegistry(initial_tags={ghcr_tag: DIGEST_F_OTHER})
        staged = mod.inspect_staged_index(reg, STAGING_REPO, DIGEST_F, SHA_GOOD)
        scan = mod.run_cve_gate(FakeScanner(), staged, dockerhub_enabled=False)

        with tempfile.TemporaryDirectory() as tmp:
            receipt_path = Path(tmp) / "receipt.json"
            with self.assertRaises(mod.PromotionConflictError):
                mod.promote_staged_index(reg, staged, scan, {"ghcr": [ghcr_tag]}, receipt_path=receipt_path)
            self.assertEqual(reg.create_calls, [])
            saved = mod.load_receipt(receipt_path)
            self.assertEqual(saved.destinations["ghcr"][ghcr_tag]["status"], "conflict")
            self.assertEqual(saved.destinations["ghcr"][ghcr_tag]["observed_digest"], DIGEST_F_OTHER)

    def test_partial_failure_lost_dockerhub_response_reconciles_and_resumes_without_rebuild(self) -> None:
        ghcr_tag = f"{STAGING_REPO}:sha-aaaaaaaa"
        hub_tag_1 = "docker.io/dolicorp/unleash:sha-aaaaaaaa"
        hub_tag_2 = "docker.io/dolicorp/unleash:dev-aaaaaaaa"

        # Case A: GHCR confirmed, Docker Hub lost response AFTER write -> resume verifies digest parity, 0 extra writes.
        with tempfile.TemporaryDirectory() as tmp:
            reg = FakeRegistry()
            reg.lost_response_after_write_prefix = "docker.io/"
            staged = mod.inspect_staged_index(reg, STAGING_REPO, DIGEST_F, SHA_GOOD)
            scan = mod.run_cve_gate(FakeScanner(), staged, dockerhub_enabled=True)
            receipt_path = Path(tmp) / "receipt-lost.json"

            with self.assertRaises(mod.OciPromotionError):
                mod.promote_staged_index(
                    reg,
                    staged,
                    scan,
                    {"ghcr": [ghcr_tag], "dockerhub": [hub_tag_1, hub_tag_2]},
                    receipt_path=receipt_path,
                )
            partial = mod.load_receipt(receipt_path)
            self.assertEqual(partial.destinations["ghcr"][ghcr_tag]["status"], "confirmed")
            self.assertEqual(partial.destinations["dockerhub"][hub_tag_1]["status"], "unknown")
            calls_before_resume = len(reg.create_calls)

            reg.lost_response_after_write_prefix = None
            resumed = mod.resume_promotion(reg, receipt_path, expected_sha=SHA_GOOD)
            self.assertEqual(resumed.destinations["ghcr"][ghcr_tag]["status"], "confirmed")
            self.assertEqual(resumed.destinations["dockerhub"][hub_tag_1]["status"], "confirmed")
            self.assertEqual(resumed.destinations["dockerhub"][hub_tag_2]["status"], "confirmed")
            self.assertEqual(len(reg.create_calls), calls_before_resume, "no redundant write when tags already equal F")

        # Case B: GHCR confirmed, Docker Hub failed BEFORE write -> resume promotes exact F to Docker Hub only.
        with tempfile.TemporaryDirectory() as tmp:
            reg = FakeRegistry()
            reg.fail_on_dest_prefix = "docker.io/"
            staged = mod.inspect_staged_index(reg, STAGING_REPO, DIGEST_F, SHA_GOOD)
            scan = mod.run_cve_gate(FakeScanner(), staged, dockerhub_enabled=True)
            receipt_path = Path(tmp) / "receipt-fail.json"

            with self.assertRaises(mod.OciPromotionError):
                mod.promote_staged_index(
                    reg,
                    staged,
                    scan,
                    {"ghcr": [ghcr_tag], "dockerhub": [hub_tag_1]},
                    receipt_path=receipt_path,
                )
            self.assertEqual(reg.tags.get(ghcr_tag), DIGEST_F)
            self.assertNotIn(hub_tag_1, reg.tags)

            reg.fail_on_dest_prefix = None
            resumed = mod.resume_promotion(reg, receipt_path, expected_sha=SHA_GOOD)
            self.assertEqual(resumed.destinations["ghcr"][ghcr_tag]["status"], "confirmed")
            self.assertEqual(resumed.destinations["dockerhub"][hub_tag_1]["status"], "confirmed")
            self.assertEqual(reg.tags[hub_tag_1], DIGEST_F)
            # Only Docker Hub was promoted on resume (GHCR already confirmed as F).
            self.assertEqual(reg.create_calls[-1], (f"{STAGING_REPO}@{DIGEST_F}", [hub_tag_1]))

    def test_local_oci_layout_verification_tamper_detection_and_skopeo_promotion(self) -> None:
        import hashlib
        import json
        import subprocess
        from unittest.mock import patch

        with tempfile.TemporaryDirectory() as tmp:
            oci_dir = Path(tmp) / "oci-dir"
            blobs = oci_dir / "blobs" / "sha256"
            blobs.mkdir(parents=True)
            (oci_dir / "oci-layout").write_text('{"imageLayoutVersion":"1.0.0"}\n', encoding="utf-8")

            def put_blob(obj: dict) -> tuple[str, int]:
                raw = json.dumps(obj, sort_keys=True).encode("utf-8")
                h = hashlib.sha256(raw).hexdigest()
                (blobs / h).write_bytes(raw)
                return f"sha256:{h}", len(raw)

            cfg_d, cfg_sz = put_blob(
                {"config": {"Labels": {"org.opencontainers.image.revision": SHA_GOOD}}}
            )
            m_d, m_sz = put_blob(
                {
                    "schemaVersion": 2,
                    "mediaType": "application/vnd.oci.image.manifest.v1+json",
                    "config": {"digest": cfg_d, "size": cfg_sz},
                    "layers": [],
                }
            )
            spdx_d, spdx_sz = put_blob({"_type": "https://in-toto.io/Statement/v1", "predicate": {}})
            slsa_d, slsa_sz = put_blob(
                {
                    "_type": "https://in-toto.io/Statement/v1",
                    "predicateType": "https://slsa.dev/provenance/v1",
                    "predicate": {
                        "buildDefinition": {
                            "externalParameters": {
                                "request": {"args": {"build-arg:VCS_REF": SHA_GOOD}}
                            }
                        }
                    },
                }
            )
            att_d, att_sz = put_blob(
                {
                    "schemaVersion": 2,
                    "subject": {"digest": m_d},
                    "layers": [
                        {
                            "mediaType": "application/vnd.in-toto+json",
                            "digest": spdx_d,
                            "size": spdx_sz,
                            "annotations": {"in-toto.io/predicate-type": mod.SPDX_PREDICATE_TYPE},
                        },
                        {
                            "mediaType": "application/vnd.in-toto+json",
                            "digest": slsa_d,
                            "size": slsa_sz,
                            "annotations": {
                                "in-toto.io/predicate-type": "https://slsa.dev/provenance/v1"
                            },
                        },
                    ],
                }
            )
            f_d, f_sz = put_blob(
                {
                    "schemaVersion": 2,
                    "mediaType": "application/vnd.oci.image.index.v1+json",
                    "manifests": [
                        {
                            "mediaType": "application/vnd.oci.image.manifest.v1+json",
                            "digest": m_d,
                            "size": m_sz,
                            "platform": {"os": "linux", "architecture": "amd64"},
                        },
                        {
                            "mediaType": "application/vnd.oci.image.manifest.v1+json",
                            "digest": att_d,
                            "size": att_sz,
                            "annotations": {
                                "vnd.docker.reference.type": "attestation-manifest",
                                "vnd.docker.reference.digest": m_d,
                            },
                        },
                    ],
                }
            )
            (oci_dir / "index.json").write_text(
                json.dumps(
                    {
                        "schemaVersion": 2,
                        "manifests": [
                            {
                                "mediaType": "application/vnd.oci.image.index.v1+json",
                                "digest": f_d,
                                "size": f_sz,
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )

            authfile = Path(tmp) / "config.json"
            authfile.write_text('{"auths":{}}', encoding="utf-8")
            self.assertEqual(mod.resolve_oci_layout_index_digest(oci_dir), f_d)

            reg = mod.OciLayoutRegistry(oci_dir, authfile=authfile)
            staged = mod.inspect_staged_index(reg, STAGING_REPO, f_d, SHA_GOOD)
            self.assertEqual(staged.index_digest, f_d)
            self.assertEqual(staged.manifest_digest, m_d)
            self.assertEqual(staged.attestation_manifest_digest, att_d)
            self.assertEqual(staged.provenance_revision, SHA_GOOD)

            # Verify both Docker Scout (oci-dir://) and Trivy (single-manifest M view) commands.
            seen_cmds: list[list[str]] = []

            def fake_scan_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                seen_cmds.append(list(cmd))
                if cmd[0] == "trivy":
                    view_dir = Path(cmd[cmd.index("--input") + 1])
                    view_idx = json.loads((view_dir / "index.json").read_text(encoding="utf-8"))
                    self.assertEqual(len(view_idx["manifests"]), 1)
                    self.assertEqual(view_idx["manifests"][0]["digest"], m_d)
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            scanner = mod.OciLayoutCveScanner(oci_dir, trivy_bin="trivy")
            with patch.object(mod.subprocess, "run", side_effect=fake_scan_run):
                scout_rec = mod.run_cve_gate(scanner, staged, dockerhub_enabled=True)
                trivy_rec = mod.run_cve_gate(scanner, staged, dockerhub_enabled=False)
            self.assertEqual(scout_rec.scanner, "docker-scout")
            self.assertEqual(trivy_rec.scanner, "trivy")
            self.assertTrue(any(c[:3] == ["docker", "scout", "cves"] and f"oci-dir://{oci_dir.resolve()}" in c for c in seen_cmds))
            self.assertTrue(any(c[:2] == ["trivy", "image"] and "--input" in c for c in seen_cmds))

            # Verify skopeo zero-rebuild promotion + post-push raw index digest parity.
            f_raw = (blobs / f_d.split(":", 1)[1]).read_bytes()
            remote_tags: dict[str, bytes] = {}
            skopeo_calls: list[list[str]] = []

            def fake_skopeo_run(cmd: list[str], **kwargs: object) -> subprocess.CompletedProcess[object]:
                skopeo_calls.append(list(cmd))
                if cmd[1] == "inspect":
                    ref = cmd[-1].removeprefix("docker://")
                    if ref in remote_tags:
                        return subprocess.CompletedProcess(cmd, 0, stdout=remote_tags[ref], stderr=b"")
                    return subprocess.CompletedProcess(cmd, 1, stdout=b"", stderr=b"manifest unknown")
                if cmd[1] == "copy":
                    self.assertIn("--all", cmd)
                    self.assertIn("--preserve-digests", cmd)
                    self.assertIn("--authfile", cmd)
                    ref = cmd[-1].removeprefix("docker://")
                    remote_tags[ref] = f_raw
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                raise AssertionError(f"unexpected skopeo cmd: {cmd}")

            with patch.object(mod.subprocess, "run", side_effect=fake_skopeo_run):
                rec = mod.promote_staged_index(
                    reg,
                    staged,
                    scout_rec,
                    {"ghcr": [f"{STAGING_REPO}:sha-aaaaaaaa"]},
                    receipt_path=Path(tmp) / "receipt.json",
                )
            self.assertEqual(rec.destinations["ghcr"][f"{STAGING_REPO}:sha-aaaaaaaa"]["status"], "confirmed")
            self.assertEqual(rec.destinations["ghcr"][f"{STAGING_REPO}:sha-aaaaaaaa"]["observed_digest"], f_d)

            # 1-byte corruption of index blob must fail closed.
            (blobs / f_d.split(":", 1)[1]).write_bytes(f_raw + b" ")
            with self.assertRaises(mod.StagingVerificationError):
                mod.resolve_oci_layout_index_digest(oci_dir)

    def test_distroless_zero_shell_gate_passes_clean_layers_and_rejects_shells_or_tools(self) -> None:
        import gzip
        import hashlib
        import io
        import json
        import tarfile

        def make_layer(entries: list[tuple[str, bytes]]) -> tuple[bytes, str]:
            buf = io.BytesIO()
            with gzip.GzipFile(fileobj=buf, mode="wb", mtime=0) as gz:
                with tarfile.open(fileobj=gz, mode="w") as tf:
                    for name, data in entries:
                        ti = tarfile.TarInfo(name=name)
                        ti.size = len(data)
                        ti.mode = 0o755
                        tf.addfile(ti, io.BytesIO(data))
            raw = buf.getvalue()
            return raw, "sha256:" + hashlib.sha256(raw).hexdigest()

        with tempfile.TemporaryDirectory() as tmp:
            oci_dir = Path(tmp) / "oci"
            blobs = oci_dir / "blobs" / "sha256"
            blobs.mkdir(parents=True)

            def write_manifest(layer_specs: list[tuple[bytes, str]]) -> str:
                layers = []
                for raw, dig in layer_specs:
                    (blobs / dig.split(":", 1)[1]).write_bytes(raw)
                    layers.append(
                        {
                            "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
                            "digest": dig,
                            "size": len(raw),
                        }
                    )
                m_raw = json.dumps({"schemaVersion": 2, "layers": layers}).encode("utf-8")
                m_dig = "sha256:" + hashlib.sha256(m_raw).hexdigest()
                (blobs / m_dig.split(":", 1)[1]).write_bytes(m_raw)
                return m_dig

            clean_layer = make_layer(
                [
                    ("usr/local/bin/unleash", b"\x7fELF"),
                    ("usr/local/bin/unleashd", b"\x7fELF"),
                    ("etc/ssl/certs/ca-certificates.crt", b"-----BEGIN CERTIFICATE-----\n"),
                    ("etc/passwd", b"unleash:x:1000:1000::/var/lib/unleash/home:/sbin/nologin\n"),
                ]
            )
            clean_m = write_manifest([clean_layer])
            report = mod.assert_distroless_zero_shell(oci_dir, clean_m)
            self.assertEqual(report["inspected_layers"], 1)
            self.assertEqual(report["forbidden_binaries_found"], 0)

            for bad_path in ("bin/sh", "usr/bin/bash", "usr/bin/curl", "usr/bin/python3", "usr/bin/psql", "usr/bin/apt-get"):
                with self.subTest(bad_path=bad_path):
                    bad_layer = make_layer([(bad_path, b"\x7fELF")])
                    bad_m = write_manifest([clean_layer, bad_layer])
                    with self.assertRaisesRegex(mod.StagingVerificationError, "zero-shell violation"):
                        mod.assert_distroless_zero_shell(oci_dir, bad_m)

            # Whiteout layer removing a forbidden binary in a later layer is honored accurately.
            sh_layer = make_layer([("bin/sh", b"\x7fELF")])
            wh_layer = make_layer([("bin/.wh.sh", b"")])
            cleaned_m = write_manifest([clean_layer, sh_layer, wh_layer])
            self.assertEqual(
                mod.assert_distroless_zero_shell(oci_dir, cleaned_m)["forbidden_binaries_found"],
                0,
            )


if __name__ == "__main__":
    unittest.main()
