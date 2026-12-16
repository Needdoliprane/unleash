#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Digest-exact single-build OCI verification, CVE gate, and promotion (ASTRA-120).

Enforces the ASTRA-120 supply-chain contract for OVPT Unleash:
1. Single attested build staged by digest (index F) without public diffusion tags.
2. Inspection of raw OCI index F -> unique linux/amd64 manifest M -> attestation manifest
   bound to M containing both SPDX SBOM and SLSA provenance matching GITHUB_SHA.
3. Blocking CVE scan (Docker Scout when Docker Hub auth is enabled, Trivy fallback
   otherwise) executed directly against immutable manifest M with isolated DOCKER_CONFIG.
4. Promotion of exact OCI index F (preserving manifests + attestations) to GHCR and
   optional Docker Hub, with fail-closed tag conflict checks, post-promotion digest
   verification, structured JSON receipt, and idempotent resume without rebuild.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any, Protocol

DIGEST_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
SHA40_RE = re.compile(r"^[0-9a-f]{40}$")
SPDX_PREDICATE_TYPE = "https://spdx.dev/Document"
SLSA_PREDICATE_PREFIX = "https://slsa.dev/provenance/"
NOT_FOUND_RE = re.compile(r"not found|manifest unknown|NAME_UNKNOWN|404", re.IGNORECASE)
ALLOWED_SCANNERS = frozenset({"docker-scout", "trivy"})


class OciPromotionError(RuntimeError):
    """Base fail-closed error for ASTRA-120 verification, scan, or promotion."""


class StagingVerificationError(OciPromotionError):
    """Staged index, platform manifest, or attestation failed verification."""


class CveGateError(OciPromotionError):
    """CVE scan failed, was missing/uninterpretable, or targeted the wrong digest."""


class PromotionConflictError(OciPromotionError):
    """An existing destination tag points to a different OCI digest."""


@dataclasses.dataclass(frozen=True)
class TagLookupResult:
    status: str  # "found" | "not_found" | "error"
    digest: str | None = None
    detail: str = ""


@dataclasses.dataclass(frozen=True)
class StagedArtifact:
    source_sha: str
    staging_repo: str
    index_digest: str
    manifest_digest: str
    attestation_manifest_digest: str
    spdx_predicate_type: str
    slsa_predicate_type: str
    provenance_revision: str

    def to_dict(self) -> dict[str, Any]:
        return dataclasses.asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> StagedArtifact:
        return cls(
            source_sha=str(data["source_sha"]),
            staging_repo=str(data["staging_repo"]),
            index_digest=str(data["index_digest"]),
            manifest_digest=str(data["manifest_digest"]),
            attestation_manifest_digest=str(data["attestation_manifest_digest"]),
            spdx_predicate_type=str(data["spdx_predicate_type"]),
            slsa_predicate_type=str(data["slsa_predicate_type"]),
            provenance_revision=str(data["provenance_revision"]),
        )


@dataclasses.dataclass(frozen=True)
class ScanReceipt:
    scanner: str
    target_ref: str
    scanned_manifest_digest: str
    platform: str
    verdict: str  # "PASS" | "FAIL"
    exit_code: int
    fixable_critical: int = 0
    fixable_high: int = 0
    detail: str = ""

    def to_dict(self) -> dict[str, Any]:
        return dataclasses.asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ScanReceipt:
        return cls(
            scanner=str(data["scanner"]),
            target_ref=str(data["target_ref"]),
            scanned_manifest_digest=str(data["scanned_manifest_digest"]),
            platform=str(data["platform"]),
            verdict=str(data["verdict"]),
            exit_code=int(data["exit_code"]),
            fixable_critical=int(data.get("fixable_critical", 0)),
            fixable_high=int(data.get("fixable_high", 0)),
            detail=str(data.get("detail", "")),
        )


@dataclasses.dataclass
class PromotionReceipt:
    schema_version: int
    staged: StagedArtifact
    scan: ScanReceipt | None
    destinations: dict[str, dict[str, dict[str, Any]]]

    def to_dict(self) -> dict[str, Any]:
        return {
            "schema_version": self.schema_version,
            "staged": self.staged.to_dict(),
            "scan": self.scan.to_dict() if self.scan is not None else None,
            "destinations": self.destinations,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> PromotionReceipt:
        if int(data.get("schema_version", 0)) != 1:
            raise OciPromotionError("Unsupported promotion receipt schema_version")
        scan_raw = data.get("scan")
        return cls(
            schema_version=1,
            staged=StagedArtifact.from_dict(data["staged"]),
            scan=ScanReceipt.from_dict(scan_raw) if isinstance(scan_raw, dict) else None,
            destinations={
                str(dest): {str(tag): dict(info) for tag, info in tags.items()}
                for dest, tags in dict(data.get("destinations", {})).items()
            },
        )


class RegistryPort(Protocol):
    def inspect_raw(self, ref: str) -> dict[str, Any]:
        """Return parsed raw OCI manifest/index JSON for an immutable ref."""

    def inspect_provenance(self, ref: str) -> dict[str, Any]:
        """Return parsed SLSA provenance JSON (`--format '{{json .Provenance}}'`)."""

    def inspect_image_config(self, ref: str) -> dict[str, Any] | None:
        """Return parsed OCI image config JSON (`--format '{{json .Image}}'`) if available."""

    def lookup_tag_digest(self, ref: str) -> TagLookupResult:
        """Inspect a destination tag ref without mutating the registry."""

    def create_index_tags(self, source_ref: str, target_refs: list[str]) -> None:
        """Promote exact OCI index `source_ref` to all `target_refs` without rebuild."""


class ScannerPort(Protocol):
    def scan(
        self,
        scanner: str,
        target_ref: str,
        *,
        expected_manifest_digest: str,
        platform: str,
    ) -> ScanReceipt:
        """Run blocking CVE scan against an immutable manifest ref."""


def _require_digest(value: str, label: str) -> str:
    if not isinstance(value, str) or not DIGEST_RE.match(value):
        raise StagingVerificationError(f"Invalid or missing {label} digest: {value!r}")
    return value


def _require_sha40(value: str, label: str) -> str:
    if not isinstance(value, str) or not SHA40_RE.match(value):
        raise StagingVerificationError(f"Invalid {label} git SHA: {value!r}")
    return value


def _extract_provenance_revision(
    prov_doc: dict[str, Any],
    *,
    expected_repo: str | None = None,
) -> str:
    if not isinstance(prov_doc, dict) or not prov_doc:
        raise StagingVerificationError("Empty or missing structured SLSA provenance payload")

    cur: Any = prov_doc
    if isinstance(cur, dict) and "linux/amd64" in cur and isinstance(cur["linux/amd64"], dict):
        cur = cur["linux/amd64"]
    if isinstance(cur, dict) and "SLSA" in cur and isinstance(cur["SLSA"], dict):
        cur = cur["SLSA"]
    if not isinstance(cur, dict):
        raise StagingVerificationError("Malformed SLSA provenance root object")

    build_def = cur.get("buildDefinition") if isinstance(cur.get("buildDefinition"), dict) else {}
    ext_params = (
        build_def.get("externalParameters")
        if isinstance(build_def.get("externalParameters"), dict)
        else {}
    )
    req_args = (
        ext_params.get("request", {}).get("root", {}).get("request", {}).get("args", {})
        if isinstance(ext_params.get("request"), dict)
        else {}
    )
    if not isinstance(req_args, dict):
        req_args = {}
    int_params = (
        build_def.get("internalParameters")
        if isinstance(build_def.get("internalParameters"), dict)
        else {}
    )
    metadata = cur.get("metadata") if isinstance(cur.get("metadata"), dict) else {}
    buildkit_meta = (
        metadata.get("https://mobyproject.org/buildkit@v1#metadata")
        if isinstance(metadata.get("https://mobyproject.org/buildkit@v1#metadata"), dict)
        else {}
    )
    vcs = buildkit_meta.get("vcs") if isinstance(buildkit_meta.get("vcs"), dict) else {}
    invocation = cur.get("invocation") if isinstance(cur.get("invocation"), dict) else {}
    inv_params = (
        invocation.get("parameters") if isinstance(invocation.get("parameters"), dict) else {}
    )
    inv_args = inv_params.get("args") if isinstance(inv_params.get("args"), dict) else {}

    if expected_repo:
        gh_repo = int_params.get("github_repository")
        if isinstance(gh_repo, str) and gh_repo and gh_repo != expected_repo:
            raise StagingVerificationError(
                f"SLSA provenance github_repository mismatch: {gh_repo!r} != {expected_repo!r}"
            )
        vcs_src = req_args.get("vcs:source") or vcs.get("source")
        expected_source = f"https://github.com/{expected_repo}"
        if isinstance(vcs_src, str) and vcs_src and vcs_src != expected_source:
            raise StagingVerificationError(
                f"SLSA provenance vcs.source mismatch: {vcs_src!r} != {expected_source!r}"
            )

    candidates = [
        vcs.get("revision"),
        req_args.get("vcs:revision"),
        req_args.get("build-arg:VCS_REF"),
        int_params.get("github_workflow_sha"),
        inv_args.get("vcs:revision"),
        inv_args.get("build-arg:VCS_REF"),
    ]
    for cand in candidates:
        if isinstance(cand, str) and SHA40_RE.match(cand):
            return cand
    raise StagingVerificationError("SLSA provenance does not contain a valid 40-char git revision")


def inspect_staged_index(
    registry: RegistryPort,
    staging_repo: str,
    index_digest: str,
    expected_sha: str,
    *,
    expected_repo: str | None = None,
) -> StagedArtifact:
    """Verify staged OCI index F -> unique linux/amd64 manifest M + SPDX SBOM + SLSA provenance."""
    _require_digest(index_digest, "index")
    _require_sha40(expected_sha, "source")
    if not staging_repo or "@" in staging_repo:
        raise StagingVerificationError(f"Invalid staging repository: {staging_repo!r}")

    index_ref = f"{staging_repo}@{index_digest}"
    index_doc = registry.inspect_raw(index_ref)
    manifests = index_doc.get("manifests")
    if not isinstance(manifests, list) or not manifests:
        raise StagingVerificationError(f"OCI index {index_ref} has no manifests array")

    amd64_manifests: list[dict[str, Any]] = []
    for entry in manifests:
        if not isinstance(entry, dict):
            continue
        annotations = entry.get("annotations") if isinstance(entry.get("annotations"), dict) else {}
        if annotations.get("vnd.docker.reference.type") == "attestation-manifest":
            continue
        platform = entry.get("platform") if isinstance(entry.get("platform"), dict) else {}
        if platform.get("os") == "linux" and platform.get("architecture") == "amd64":
            amd64_manifests.append(entry)

    if len(amd64_manifests) != 1:
        raise StagingVerificationError(
            f"Expected exactly 1 linux/amd64 manifest in {index_ref}, found {len(amd64_manifests)}"
        )
    manifest_digest = _require_digest(amd64_manifests[0].get("digest", ""), "linux/amd64 manifest")

    att_manifests: list[dict[str, Any]] = []
    for entry in manifests:
        if not isinstance(entry, dict):
            continue
        annotations = entry.get("annotations") if isinstance(entry.get("annotations"), dict) else {}
        if (
            annotations.get("vnd.docker.reference.type") == "attestation-manifest"
            and annotations.get("vnd.docker.reference.digest") == manifest_digest
        ):
            att_manifests.append(entry)

    if len(att_manifests) != 1:
        raise StagingVerificationError(
            f"Expected exactly 1 attestation-manifest for {manifest_digest}, found {len(att_manifests)}"
        )
    att_digest = _require_digest(att_manifests[0].get("digest", ""), "attestation manifest")

    att_doc = registry.inspect_raw(f"{staging_repo}@{att_digest}")
    subject = att_doc.get("subject")
    if isinstance(subject, dict):
        subj_digest = subject.get("digest")
        if subj_digest != manifest_digest:
            raise StagingVerificationError(
                f"Attestation subject digest mismatch: {subj_digest!r} != {manifest_digest!r}"
            )

    layers = att_doc.get("layers")
    if not isinstance(layers, list) or not layers:
        raise StagingVerificationError(f"Attestation manifest {att_digest} has no layers")

    spdx_pred: str | None = None
    slsa_pred: str | None = None
    for layer in layers:
        if not isinstance(layer, dict):
            continue
        if layer.get("mediaType") != "application/vnd.in-toto+json":
            continue
        annotations = layer.get("annotations") if isinstance(layer.get("annotations"), dict) else {}
        pred = annotations.get("in-toto.io/predicate-type")
        if pred == SPDX_PREDICATE_TYPE:
            spdx_pred = pred
        elif isinstance(pred, str) and pred.startswith(SLSA_PREDICATE_PREFIX):
            slsa_pred = pred

    if spdx_pred is None:
        raise StagingVerificationError(
            f"Missing SPDX SBOM attestation ({SPDX_PREDICATE_TYPE}) for {manifest_digest}"
        )
    if slsa_pred is None:
        raise StagingVerificationError(
            f"Missing SLSA provenance attestation ({SLSA_PREDICATE_PREFIX}*) for {manifest_digest}"
        )

    prov_doc = registry.inspect_provenance(index_ref)
    prov_rev = _extract_provenance_revision(prov_doc, expected_repo=expected_repo)
    if prov_rev != expected_sha:
        raise StagingVerificationError(
            f"SLSA provenance revision mismatch: {prov_rev!r} != {expected_sha!r}"
        )

    config_doc = registry.inspect_image_config(f"{staging_repo}@{manifest_digest}")
    if isinstance(config_doc, dict):
        cfg_section = config_doc.get("config") if isinstance(config_doc.get("config"), dict) else {}
        labels = cfg_section.get("Labels") if isinstance(cfg_section.get("Labels"), dict) else {}
        oci_rev = labels.get("org.opencontainers.image.revision")
        if oci_rev is not None and oci_rev != expected_sha:
            raise StagingVerificationError(
                f"OCI label org.opencontainers.image.revision mismatch: {oci_rev!r} != {expected_sha!r}"
            )

    return StagedArtifact(
        source_sha=expected_sha,
        staging_repo=staging_repo,
        index_digest=index_digest,
        manifest_digest=manifest_digest,
        attestation_manifest_digest=att_digest,
        spdx_predicate_type=spdx_pred,
        slsa_predicate_type=slsa_pred,
        provenance_revision=prov_rev,
    )


def select_scanner(dockerhub_enabled: bool) -> str:
    return "docker-scout" if dockerhub_enabled else "trivy"


def run_cve_gate(
    scanner_port: ScannerPort,
    staged: StagedArtifact,
    *,
    dockerhub_enabled: bool,
) -> ScanReceipt:
    """Scan the exact immutable linux/amd64 manifest M and fail closed on any anomaly."""
    scanner_name = select_scanner(dockerhub_enabled)
    target_ref = f"{staged.staging_repo}@{staged.manifest_digest}"
    result = scanner_port.scan(
        scanner_name,
        target_ref,
        expected_manifest_digest=staged.manifest_digest,
        platform="linux/amd64",
    )
    if not isinstance(result, ScanReceipt):
        raise CveGateError("Missing or uninterpretable CVE scan result")
    if result.scanner != scanner_name or result.scanner not in ALLOWED_SCANNERS:
        raise CveGateError(
            f"Scanner mismatch: expected {scanner_name!r}, got {result.scanner!r}"
        )
    if result.platform != "linux/amd64":
        raise CveGateError(f"Scan platform mismatch: expected 'linux/amd64', got {result.platform!r}")
    if result.scanned_manifest_digest != staged.manifest_digest:
        raise CveGateError(
            f"Scan targeted wrong manifest digest: {result.scanned_manifest_digest!r} != {staged.manifest_digest!r}"
        )
    if result.exit_code != 0 or result.verdict != "PASS":
        raise CveGateError(
            f"CVE gate refused promotion ({result.scanner}, exit={result.exit_code}, verdict={result.verdict}): {result.detail}"
        )
    if result.fixable_critical > 0 or result.fixable_high > 0:
        raise CveGateError(
            f"CVE gate detected fixable vulnerabilities (critical={result.fixable_critical}, high={result.fixable_high})"
        )
    return result


def _validate_scan_for_promotion(staged: StagedArtifact, scan: ScanReceipt | None) -> None:
    if scan is None:
        raise CveGateError("Refusing promotion without a verified CVE scan receipt")
    if scan.scanner not in ALLOWED_SCANNERS:
        raise CveGateError(f"Unsupported scanner in receipt: {scan.scanner!r}")
    if scan.platform != "linux/amd64":
        raise CveGateError(f"Unsupported scanned platform in receipt: {scan.platform!r}")
    if scan.scanned_manifest_digest != staged.manifest_digest:
        raise CveGateError(
            f"Scan receipt digest {scan.scanned_manifest_digest!r} != staged manifest {staged.manifest_digest!r}"
        )
    if scan.exit_code != 0 or scan.verdict != "PASS" or scan.fixable_critical > 0 or scan.fixable_high > 0:
        raise CveGateError("Scan receipt is not PASS with 0 fixable Critical/High")


def save_receipt(receipt: PromotionReceipt, receipt_path: Path | None) -> None:
    if receipt_path is None:
        return
    receipt_path.parent.mkdir(parents=True, exist_ok=True)
    tmp = receipt_path.with_suffix(receipt_path.suffix + ".tmp")
    tmp.write_text(json.dumps(receipt.to_dict(), indent=2, sort_keys=True) + "\n", encoding="utf-8")
    tmp.replace(receipt_path)


def load_receipt(receipt_path: Path) -> PromotionReceipt:
    raw = json.loads(receipt_path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise OciPromotionError(f"Invalid promotion receipt JSON in {receipt_path}")
    return PromotionReceipt.from_dict(raw)


def promote_staged_index(
    registry: RegistryPort,
    staged: StagedArtifact,
    scan: ScanReceipt | None,
    destinations: dict[str, list[str]],
    *,
    receipt_path: Path | None = None,
    existing_destinations: dict[str, dict[str, dict[str, Any]]] | None = None,
) -> PromotionReceipt:
    """Promote exact staged OCI index F to destinations with conflict detection and digest parity."""
    _require_digest(staged.index_digest, "staged index")
    _require_digest(staged.manifest_digest, "staged manifest")
    _validate_scan_for_promotion(staged, scan)

    dest_state: dict[str, dict[str, dict[str, Any]]] = {
        k: {t: dict(v) for t, v in tags.items()}
        for k, tags in (existing_destinations or {}).items()
    }
    for dest_name, refs in destinations.items():
        bucket = dest_state.setdefault(dest_name, {})
        for ref in refs:
            bucket.setdefault(ref, {"status": "absent", "observed_digest": None})

    receipt = PromotionReceipt(
        schema_version=1,
        staged=staged,
        scan=scan,
        destinations=dest_state,
    )
    save_receipt(receipt, receipt_path)

    source_ref = f"{staged.staging_repo}@{staged.index_digest}"

    for dest_name, refs in destinations.items():
        if not refs:
            continue
        pending_refs: list[str] = []
        for ref in refs:
            lookup = registry.lookup_tag_digest(ref)
            if lookup.status == "not_found":
                dest_state[dest_name][ref] = {"status": "absent", "observed_digest": None}
                pending_refs.append(ref)
            elif lookup.status == "found" and lookup.digest == staged.index_digest:
                dest_state[dest_name][ref] = {
                    "status": "confirmed",
                    "observed_digest": lookup.digest,
                }
            elif lookup.status == "found":
                dest_state[dest_name][ref] = {
                    "status": "conflict",
                    "observed_digest": lookup.digest,
                    "detail": "Pre-existing tag points to a different OCI index digest",
                }
                save_receipt(receipt, receipt_path)
                raise PromotionConflictError(
                    f"Tag conflict on {ref}: existing digest {lookup.digest!r} != staged {staged.index_digest!r}"
                )
            else:
                dest_state[dest_name][ref] = {
                    "status": "unknown",
                    "observed_digest": None,
                    "detail": lookup.detail or "Unable to confirm pre-promotion tag status",
                }
                save_receipt(receipt, receipt_path)
                raise OciPromotionError(
                    f"Pre-promotion lookup failed closed for {ref}: {lookup.detail}"
                )

        if pending_refs:
            try:
                registry.create_index_tags(source_ref, pending_refs)
            except Exception as exc:
                for ref in pending_refs:
                    dest_state[dest_name][ref] = {
                        "status": "unknown",
                        "observed_digest": None,
                        "detail": f"Promotion outcome unknown: {exc}",
                    }
                save_receipt(receipt, receipt_path)
                raise OciPromotionError(
                    f"Promotion failed or outcome unknown for {dest_name} ({pending_refs}): {exc}"
                ) from exc

        for ref in refs:
            post = registry.lookup_tag_digest(ref)
            if post.status == "found" and post.digest == staged.index_digest:
                dest_state[dest_name][ref] = {
                    "status": "confirmed",
                    "observed_digest": post.digest,
                }
            elif post.status == "found":
                dest_state[dest_name][ref] = {
                    "status": "conflict",
                    "observed_digest": post.digest,
                    "detail": "Post-promotion digest mismatch",
                }
                save_receipt(receipt, receipt_path)
                raise PromotionConflictError(
                    f"Post-promotion digest mismatch on {ref}: {post.digest!r} != {staged.index_digest!r}"
                )
            else:
                dest_state[dest_name][ref] = {
                    "status": "unknown",
                    "observed_digest": None,
                    "detail": post.detail or "Post-promotion inspect failed",
                }
                save_receipt(receipt, receipt_path)
                raise OciPromotionError(
                    f"Post-promotion verification failed for {ref}: {post.detail}"
                )
        save_receipt(receipt, receipt_path)

    return receipt


def resume_promotion(
    registry: RegistryPort,
    receipt_path: Path,
    *,
    expected_sha: str | None = None,
    expected_repo: str | None = None,
) -> PromotionReceipt:
    """Re-verify a saved staging receipt and finish pending promotions without rebuild."""
    prior = load_receipt(receipt_path)
    if expected_sha is not None and prior.staged.source_sha != expected_sha:
        raise StagingVerificationError(
            f"Receipt source_sha mismatch: {prior.staged.source_sha!r} != {expected_sha!r}"
        )
    reverified = inspect_staged_index(
        registry,
        prior.staged.staging_repo,
        prior.staged.index_digest,
        prior.staged.source_sha,
        expected_repo=expected_repo,
    )
    if reverified.manifest_digest != prior.staged.manifest_digest:
        raise StagingVerificationError(
            f"Staged manifest drifted on resume: {reverified.manifest_digest!r} != {prior.staged.manifest_digest!r}"
        )
    destinations = {
        dest_name: list(tag_map.keys())
        for dest_name, tag_map in prior.destinations.items()
    }
    return promote_staged_index(
        registry,
        reverified,
        prior.scan,
        destinations,
        receipt_path=receipt_path,
        existing_destinations=prior.destinations,
    )


class DockerBuildxRegistry:
    """Real docker buildx imagetools adapter inheriting isolated DOCKER_CONFIG."""

    def _run(self, args: list[str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            args,
            capture_output=True,
            text=True,
            check=False,
        )

    def inspect_raw(self, ref: str) -> dict[str, Any]:
        proc = self._run(["docker", "buildx", "imagetools", "inspect", "--raw", ref])
        if proc.returncode != 0:
            raise StagingVerificationError(
                f"imagetools inspect --raw failed for {ref}: {proc.stderr.strip()}"
            )
        try:
            doc = json.loads(proc.stdout)
        except json.JSONDecodeError as exc:
            raise StagingVerificationError(f"Invalid JSON from imagetools inspect --raw {ref}") from exc
        if not isinstance(doc, dict):
            raise StagingVerificationError(f"Expected JSON object from imagetools inspect --raw {ref}")
        return doc

    def inspect_provenance(self, ref: str) -> dict[str, Any]:
        proc = self._run(
            ["docker", "buildx", "imagetools", "inspect", ref, "--format", "{{json .Provenance}}"]
        )
        if proc.returncode != 0:
            raise StagingVerificationError(
                f"imagetools inspect provenance failed for {ref}: {proc.stderr.strip()}"
            )
        try:
            doc = json.loads(proc.stdout)
        except json.JSONDecodeError as exc:
            raise StagingVerificationError(f"Invalid provenance JSON for {ref}") from exc
        if not isinstance(doc, dict):
            raise StagingVerificationError(f"Expected JSON object for provenance of {ref}")
        return doc

    def inspect_image_config(self, ref: str) -> dict[str, Any] | None:
        proc = self._run(
            ["docker", "buildx", "imagetools", "inspect", ref, "--format", "{{json .Image}}"]
        )
        if proc.returncode != 0 or not proc.stdout.strip():
            return None
        try:
            doc = json.loads(proc.stdout)
        except json.JSONDecodeError:
            return None
        return doc if isinstance(doc, dict) else None

    def lookup_tag_digest(self, ref: str) -> TagLookupResult:
        proc = self._run(
            ["docker", "buildx", "imagetools", "inspect", ref, "--format", "{{.Manifest.Digest}}"]
        )
        if proc.returncode == 0:
            digest = proc.stdout.strip()
            if DIGEST_RE.match(digest):
                return TagLookupResult(status="found", digest=digest)
            return TagLookupResult(
                status="error",
                detail=f"Unexpected digest format from inspect {ref}: {digest!r}",
            )
        err_text = (proc.stderr or proc.stdout or "").strip()
        if NOT_FOUND_RE.search(err_text):
            return TagLookupResult(status="not_found", detail=err_text)
        return TagLookupResult(status="error", detail=err_text)

    def create_index_tags(self, source_ref: str, target_refs: list[str]) -> None:
        cmd = ["docker", "buildx", "imagetools", "create"]
        for ref in target_refs:
            cmd.extend(["-t", ref])
        cmd.append(source_ref)
        proc = self._run(cmd)
        if proc.returncode != 0:
            raise OciPromotionError(
                f"imagetools create failed for {source_ref} -> {target_refs}: {proc.stderr.strip()}"
            )


class CliCveScanner:
    """Real CVE scanner running Docker Scout or Trivy against an immutable manifest ref."""

    def __init__(self, trivy_bin: str = "trivy") -> None:
        self._trivy_bin = trivy_bin

    def scan(
        self,
        scanner: str,
        target_ref: str,
        *,
        expected_manifest_digest: str,
        platform: str,
    ) -> ScanReceipt:
        if "@" not in target_ref or not target_ref.endswith(f"@{expected_manifest_digest}"):
            raise CveGateError(
                f"Refusing to scan non-immutable ref {target_ref!r} (expected @{expected_manifest_digest})"
            )
        if scanner == "docker-scout":
            subprocess.run(["docker", "scout", "quickview", target_ref], check=False)
            proc = subprocess.run(
                [
                    "docker",
                    "scout",
                    "cves",
                    "--platform",
                    platform,
                    "--only-severity",
                    "critical,high",
                    "--only-fixed",
                    "--exit-code",
                    target_ref,
                ],
                check=False,
            )
            verdict = "PASS" if proc.returncode == 0 else "FAIL"
            return ScanReceipt(
                scanner="docker-scout",
                target_ref=target_ref,
                scanned_manifest_digest=expected_manifest_digest,
                platform=platform,
                verdict=verdict,
                exit_code=proc.returncode,
                detail="docker scout cves --only-severity critical,high --only-fixed --exit-code",
            )
        if scanner == "trivy":
            proc = subprocess.run(
                [
                    self._trivy_bin,
                    "image",
                    "--platform",
                    platform,
                    "--severity",
                    "CRITICAL,HIGH",
                    "--ignore-unfixed",
                    "--exit-code",
                    "1",
                    target_ref,
                ],
                check=False,
            )
            verdict = "PASS" if proc.returncode == 0 else "FAIL"
            return ScanReceipt(
                scanner="trivy",
                target_ref=target_ref,
                scanned_manifest_digest=expected_manifest_digest,
                platform=platform,
                verdict=verdict,
                exit_code=proc.returncode,
                detail="trivy image --severity CRITICAL,HIGH --ignore-unfixed --exit-code 1",
            )
        raise CveGateError(f"Unsupported scanner {scanner!r}")


def _write_github_outputs(values: dict[str, str]) -> None:
    gh_out = os.environ.get("GITHUB_OUTPUT")
    if not gh_out:
        return
    with Path(gh_out).open("a", encoding="utf-8") as fh:
        for k, v in values.items():
            fh.write(f"{k}={v}\n")


def _parse_csv_refs(raw: str) -> list[str]:
    return [item.strip() for item in raw.split(",") if item.strip()]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="ASTRA-120 digest-exact OCI verifier and promoter")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_verify = sub.add_parser("verify-and-scan", help="Verify staged index F and scan manifest M")
    p_verify.add_argument("--staging-repo", required=True)
    p_verify.add_argument("--index-digest", required=True)
    p_verify.add_argument("--source-sha", required=True)
    p_verify.add_argument("--expected-repo", default=None)
    p_verify.add_argument("--dockerhub-enabled", choices=["true", "false"], required=True)
    p_verify.add_argument("--trivy-bin", default="trivy")
    p_verify.add_argument("--receipt", required=True)

    p_promote = sub.add_parser("promote", help="Promote verified staged index F to destination tags")
    p_promote.add_argument("--receipt", required=True)
    p_promote.add_argument("--destination", required=True)
    p_promote.add_argument("--tags-csv", required=True)

    p_resume = sub.add_parser("resume", help="Resume partial promotion from a saved receipt without rebuild")
    p_resume.add_argument("--receipt", required=True)
    p_resume.add_argument("--expected-sha", default=None)
    p_resume.add_argument("--expected-repo", default=None)

    args = parser.parse_args(argv)
    registry = DockerBuildxRegistry()

    try:
        if args.cmd == "verify-and-scan":
            staged = inspect_staged_index(
                registry,
                args.staging_repo,
                args.index_digest,
                args.source_sha,
                expected_repo=args.expected_repo,
            )
            scanner = CliCveScanner(trivy_bin=args.trivy_bin)
            scan = run_cve_gate(
                scanner,
                staged,
                dockerhub_enabled=(args.dockerhub_enabled == "true"),
            )
            receipt = PromotionReceipt(
                schema_version=1,
                staged=staged,
                scan=scan,
                destinations={},
            )
            receipt_path = Path(args.receipt)
            save_receipt(receipt, receipt_path)
            _write_github_outputs(
                {
                    "index_digest": staged.index_digest,
                    "manifest_digest": staged.manifest_digest,
                    "attestation_digest": staged.attestation_manifest_digest,
                    "scanner": scan.scanner,
                    "receipt_path": str(receipt_path),
                }
            )
            print(json.dumps(receipt.to_dict(), indent=2, sort_keys=True))
            return 0

        if args.cmd == "promote":
            receipt_path = Path(args.receipt)
            prior = load_receipt(receipt_path)
            tags = _parse_csv_refs(args.tags_csv)
            updated = promote_staged_index(
                registry,
                prior.staged,
                prior.scan,
                {args.destination: tags},
                receipt_path=receipt_path,
                existing_destinations=prior.destinations,
            )
            print(json.dumps(updated.to_dict(), indent=2, sort_keys=True))
            return 0

        if args.cmd == "resume":
            receipt_path = Path(args.receipt)
            updated = resume_promotion(
                registry,
                receipt_path,
                expected_sha=args.expected_sha,
                expected_repo=args.expected_repo,
            )
            print(json.dumps(updated.to_dict(), indent=2, sort_keys=True))
            return 0
    except OciPromotionError as exc:
        print(f"ERROR (ASTRA-120): {exc}", file=sys.stderr)
        return 1
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
