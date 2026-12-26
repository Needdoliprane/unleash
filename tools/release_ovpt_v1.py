#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""OVPT Unleash supply-chain helpers for the canonical Zero-AI release pipeline (ovpt.release.v1).

Strict Python 3 stdlib only. Fail-closed throughout, zero AI, zero secret output.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import math
import os
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import release_bundle  # noqa: E402

CANONICAL_RENDERER_REL = Path(".github/scripts/render_release_notes.py")
CANONICAL_RENDERER_SHA256 = "6f49355502f1aee1b78258b54df946017b3abf365033e658e98c335ba7bbdda2"

CALVER_TAG_RE = re.compile(
    r"^v[0-9]{2}\.(?:0[1-9]|1[0-2])\.(?:0[1-9]|[12][0-9]|3[01])\.[0-9]+(?:-[0-9A-Za-z.-]+)?$"
)
LEGACY_SEMVER_TAG_RE = re.compile(r"^v[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$")
SEMVER_TAG_RE = LEGACY_SEMVER_TAG_RE
DIGEST_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
SHA40_RE = re.compile(r"^[0-9a-f]{40}$")

# Exact path filters that trigger `.github/workflows/container-image.yml`.
CONTAINER_BUILD_PATHS: tuple[str, ...] = (
    "deploy/k8s/Dockerfile",
    ".dockerignore",
    ".claude/schemas/skill.schema.json",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "crates/",
    "apps/gui-renderer/",
    "tools/ci/oci_promote.py",
    ".github/workflows/ci.yml",
    ".github/workflows/container-image.yml",
)

PINNED_TOOLS: dict[str, dict[str, str]] = {
    "syft": {
        "version": "1.58.0",
        "url": "https://github.com/anchore/syft/releases/download/v1.58.0/syft_1.58.0_linux_amd64.tar.gz",
        "sha256": "8bf6b1b9f1cd0b9eaca595f8f4b45f5d2815850a5b0f78d31fac0023772d24e8",
        "member": "syft",
        "archive": "tar.gz",
        "binary_sha256": "13015b73402eaea5fb8eb3d681b8f7e687a1eb430d9a29e98cdb53c5d47affbc",
    },
    "docker-scout": {
        "version": "1.30.0",
        "url": "https://github.com/docker/scout-cli/releases/download/v1.30.0/docker-scout_1.30.0_linux_amd64.tar.gz",
        "sha256": "bd8d24896d2aa0f9e01d25830ac53cfd416a3254f8fbfce2cb10bcd7a1afe152",
        "member": "docker-scout",
        "archive": "tar.gz",
        "binary_sha256": "751570fb93dade461246701813ac6da6c04a8030786d8acbbec86c5f8aa47f97",
    },
    "trivy": {
        "version": "0.77.0",
        "url": "https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_Linux-64bit.tar.gz",
        "sha256": "c9504e6ff8184b91e8e7266c84ad8538f76347f1e5488e07cb083855883cd9a6",
        "member": "trivy",
        "archive": "tar.gz",
        "binary_sha256": "ced1c210b96d6c27142c6d08b2abcd5a818cc3248c9d98deb23e8f93ed39ac37",
    },
    "cargo-deny": {
        "version": "0.22.3",
        "url": "https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-x86_64-unknown-linux-musl.tar.gz",
        "sha256": "f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c",
        "member": "cargo-deny",
        "archive": "tar.gz",
        "binary_sha256": "5e7b8eeebfd444dad8e949ca7ba2148091fd56e5a7e6464dc59c76a2225f81ad",
    },
    "cosign": {
        "version": "3.1.7",
        "archive": "raw",
        "url": "https://github.com/sigstore/cosign/releases/download/v3.1.7/cosign-linux-amd64",
        "sha256": "51c91de4d1a42872db0067b48518175e8cb08f6c1d53c21bdc8cb1c552f53afe",
        "binary_sha256": "51c91de4d1a42872db0067b48518175e8cb08f6c1d53c21bdc8cb1c552f53afe",
        "member": "cosign",
    },
}

SEVERITY_ALIASES: dict[str, str] = {
    "CRITICAL": "CRITICAL",
    "CRIT": "CRITICAL",
    "HIGH": "HIGH",
    "MODERATE": "MEDIUM",
    "MEDIUM": "MEDIUM",
    "LOW": "LOW",
    "INFO": "LOW",
    "UNKNOWN": "UNKNOWN",
    "UNSPECIFIED": "UNKNOWN",
    "NONE": "UNKNOWN",
}

SYNTHETIC_SARIF_RULES: frozenset[str] = frozenset({
    "no-vulnerabilities",
    "none",
    "no-findings",
})

# M183 §164: bounded retry/backoff for post-sign `cosign verify` to absorb
# docker.io / GHCR signature propagation latency while staying strictly fail-closed.
DEFAULT_COSIGN_VERIFY_MAX_ATTEMPTS: int = 5
DEFAULT_COSIGN_VERIFY_BACKOFF_SECS: tuple[float, ...] = (5.0, 5.0, 10.0, 10.0)

UNFIXED_MARKERS: frozenset[str] = frozenset({
    "",
    "not fixed",
    "none",
    "unfixed",
    "n/a",
    "<0.0.0",
})

SECRET_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    ("dockerhub_oat", re.compile(r"\bdckr_oat_[A-Za-z0-9_-]{8,}")),
    ("dockerhub_pat", re.compile(r"\bdckr_pat_[A-Za-z0-9_-]{8,}")),
    ("github_pat_classic", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}")),
    ("github_pat_fine", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}")),
    ("aws_access_key", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("private_key_pem", re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----")),
    ("slack_token", re.compile(r"\bxox[baprs]-[0-9A-Za-z-]{16,}")),
    ("openai_or_anthropic_key", re.compile(r"\bsk-(?:proj|ant)-[A-Za-z0-9_-]{12,}")),
    ("bearer_jwt", re.compile(r"\bBearer\s+eyJ[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}")),
    ("auth_basic_header", re.compile(r"(?i)\bAuthorization:\s*Basic\s+[A-Za-z0-9+/=]{16,}")),
    ("auth_bearer_header", re.compile(r"(?i)\bAuthorization:\s*Bearer\s+[A-Za-z0-9._-]{20,}")),
    ("git_access_token_url", re.compile(r"\bx-access-token:[^\s\"']{8,}")),
)

SECRET_ENV_KEYS: tuple[str, ...] = (
    "DOCKERHUB_TOKEN",
    "DOCKER_SCOUT_HUB_PASSWORD",
    "CVE_BOT_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
)

TEXT_SCAN_SUFFIXES: frozenset[str] = frozenset({
    ".json",
    ".jsonl",
    ".sarif",
    ".txt",
    ".md",
    ".yml",
    ".yaml",
    ".toml",
})
TEXT_SCAN_EXACT_NAMES: frozenset[str] = frozenset({
    "SHA256SUMS",
    "SHA256SUMS.txt",
    "THIRD-PARTY-LICENSES",
})
TAR_TEXT_SCAN_PREFIXES: tuple[str, ...] = (
    "security-reports-",
    "sbom-images-",
)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def normalize_severity(raw: Any) -> str:
    if raw is None:
        return "UNKNOWN"
    if isinstance(raw, (int, float)):
        score = float(raw)
        if score >= 9.0:
            return "CRITICAL"
        if score >= 7.0:
            return "HIGH"
        if score >= 4.0:
            return "MEDIUM"
        return "LOW"
    text = str(raw).strip()
    if re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", text):
        return normalize_severity(float(text))
    return SEVERITY_ALIASES.get(text.upper(), "UNKNOWN")


def validate_release_tag(tag: str, *, allow_legacy_semver: bool = True) -> str:
    cleaned = tag.strip()
    is_calver = bool(CALVER_TAG_RE.fullmatch(cleaned))
    is_legacy = allow_legacy_semver and bool(LEGACY_SEMVER_TAG_RE.fullmatch(cleaned))
    if not (is_calver or is_legacy):
        raise ValueError(
            f"invalid CalVer release tag {tag!r}: expected vYY.MM.DD.FIX (e.g. v26.12.20.0 or v26.12.20.0-rc.0)"
        )
    if "latest" in cleaned.lower():
        raise ValueError(f"forbidden mutable tag containing 'latest': {tag!r}")
    if is_calver or not allow_legacy_semver:
        return release_bundle.validate_calver_tag(cleaned)
    return release_bundle.validate_tag(cleaned)


def validate_semver_tag(tag: str) -> str:
    """Validate an OVPT CalVer tag (vYY.MM.DD.FIX) or legacy SemVer tag (vX.Y.Z)."""
    return validate_release_tag(tag, allow_legacy_semver=True)


def verify_canonical_renderer(repo_root: Path) -> str:
    script = repo_root / CANONICAL_RENDERER_REL
    if not script.is_file():
        raise FileNotFoundError(f"missing canonical release renderer: {script}")
    actual = sha256_file(script)
    if actual != CANONICAL_RENDERER_SHA256:
        raise ValueError(
            f"canonical renderer SHA-256 mismatch: expected {CANONICAL_RENDERER_SHA256}, got {actual}"
        )
    return actual


def _download_with_retry(url: str, dest: Path, attempts: int = 3) -> None:
    last_exc: Exception | None = None
    for attempt in range(1, attempts + 1):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "ovpt-unleash-release/1.0"})
            with urllib.request.urlopen(req, timeout=120) as resp, dest.open("wb") as out:
                shutil.copyfileobj(resp, out)
            return
        except Exception as exc:  # pragma: no cover - network retry path
            last_exc = exc
            if attempt < attempts:
                time.sleep(3 * attempt)
    raise RuntimeError(f"failed downloading {url} after {attempts} attempts: {last_exc}")


def verify_pinned_binary(name: str, binary_path: Path) -> str:
    """Fail-closed SHA-256 verification of an installed pinned tool binary (CLD-065)."""
    spec = PINNED_TOOLS[name]
    expected_bin_sha = spec["binary_sha256"]
    if binary_path.is_symlink() or not binary_path.is_file() or not os.access(binary_path, os.X_OK):
        raise RuntimeError(f"pinned binary {name} missing, symlinked, or non-executable: {binary_path}")
    actual_bin_sha = sha256_file(binary_path)
    if actual_bin_sha != expected_bin_sha:
        raise RuntimeError(
            f"CLD-065 binary SHA-256 mismatch for {name} v{spec['version']}: "
            f"expected {expected_bin_sha}, got {actual_bin_sha}"
        )
    return actual_bin_sha


def ensure_pinned_tool(name: str, tools_dir: Path) -> Path:
    spec = PINNED_TOOLS[name]
    version = spec["version"]
    expected_sha = spec["sha256"]
    expected_bin_sha = spec["binary_sha256"]
    archive_kind = spec.get("archive", "tar.gz")
    dest = tools_dir / name
    stamp = tools_dir / f".{name}.archive-sha256"
    tools_dir.mkdir(parents=True, exist_ok=True)
    # CLD-065: never trust a stamp file alone — verify the executable's exact SHA-256 on every cache hit.
    if (
        not dest.is_symlink()
        and dest.is_file()
        and os.access(dest, os.X_OK)
        and sha256_file(dest) == expected_bin_sha
    ):
        if not stamp.is_file() or stamp.read_text(encoding="utf-8").strip() != expected_sha:
            stamp.write_text(expected_sha + "\n", encoding="utf-8")
        return dest

    with tempfile.TemporaryDirectory(prefix=f"dl-{name}-") as td:
        archive = Path(td) / (f"{name}.bin" if archive_kind == "raw" else f"{name}.tar.gz")
        _download_with_retry(spec["url"], archive, attempts=3)
        actual_sha = sha256_file(archive)
        if actual_sha != expected_sha:
            raise RuntimeError(
                f"SHA-256 mismatch for {name} v{version}: expected {expected_sha}, got {actual_sha}"
            )
        extracted: bytes | None = None
        if archive_kind == "raw":
            extracted = archive.read_bytes()
        elif archive_kind == "tar.gz":
            with tarfile.open(archive, "r:gz") as tf:
                for member in tf.getmembers():
                    if member.isfile() and Path(member.name).name == spec["member"]:
                        fobj = tf.extractfile(member)
                        if fobj is not None:
                            extracted = fobj.read()
                            break
        else:
            raise RuntimeError(f"unsupported archive type {archive_kind!r} for {name}")
        if not extracted:
            raise RuntimeError(f"binary {spec['member']!r} not found in archive for {name}")
        tmp_bin = tools_dir / f".{name}.{os.getpid()}.tmp"
        tmp_bin.write_bytes(extracted)
        actual_bin_sha = sha256_file(tmp_bin)
        if actual_bin_sha != expected_bin_sha:
            tmp_bin.unlink(missing_ok=True)
            raise RuntimeError(
                f"extracted binary SHA-256 mismatch for {name} v{version}: "
                f"expected {expected_bin_sha}, got {actual_bin_sha}"
            )
        tmp_bin.chmod(stat.S_IRWXU | stat.S_IRGRP | stat.S_IXGRP | stat.S_IROTH | stat.S_IXOTH)
        tmp_bin.replace(dest)
        stamp.write_text(expected_sha + "\n", encoding="utf-8")
    return dest


def _skopeo_inspect_raw(ref: str, authfile: str | None = None) -> bytes | None:
    cmd = ["skopeo", "inspect", "--raw"]
    if authfile and Path(authfile).is_file():
        cmd.extend(["--authfile", authfile])
    cmd.append(ref)
    proc = subprocess.run(cmd, capture_output=True, check=False, timeout=60)
    if proc.returncode != 0 or not proc.stdout:
        return None
    return proc.stdout


def _skopeo_inspect_config(ref: str, authfile: str | None = None) -> dict[str, Any]:
    cmd = [
        "skopeo",
        "inspect",
        "--config",
        "--override-os",
        "linux",
        "--override-arch",
        "amd64",
    ]
    if authfile and Path(authfile).is_file():
        cmd.extend(["--authfile", authfile])
    cmd.append(ref)
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False, timeout=60)
    if proc.returncode != 0 or not proc.stdout.strip():
        return {}
    try:
        parsed = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return {}
    return parsed if isinstance(parsed, dict) else {}


def parse_oci_index_linux_amd64(raw: bytes) -> tuple[list[str], str]:
    """Return (platforms, linux_amd64_manifest_digest) from raw OCI manifest/index JSON."""
    doc = json.loads(raw.decode("utf-8"))
    manifests = doc.get("manifests")
    if isinstance(manifests, list) and manifests:
        platforms: list[str] = []
        amd64_digest = ""
        for entry in manifests:
            if not isinstance(entry, dict):
                continue
            ann = entry.get("annotations") or {}
            if ann.get("vnd.docker.reference.type") == "attestation-manifest":
                continue
            plat = entry.get("platform") or {}
            os_name = str(plat.get("os") or "").strip()
            arch = str(plat.get("architecture") or "").strip()
            variant = str(plat.get("variant") or "").strip()
            if not os_name or not arch or os_name == "unknown" or arch == "unknown":
                continue
            label = f"{os_name}/{arch}/{variant}" if variant else f"{os_name}/{arch}"
            if label not in platforms:
                platforms.append(label)
            if os_name == "linux" and arch == "amd64" and not amd64_digest:
                cand_digest = str(entry.get("digest") or "").strip()
                if DIGEST_RE.fullmatch(cand_digest):
                    amd64_digest = cand_digest
        return platforms, amd64_digest
    digest = "sha256:" + hashlib.sha256(raw).hexdigest()
    return ["linux/amd64"], digest


def _git_build_path_ancestors(repo_dir: Path, commit_sha: str, limit: int = 40) -> list[str]:
    proc = subprocess.run(
        [
            "git",
            "log",
            f"-n{limit}",
            "--format=%H",
            commit_sha,
            "--",
            *CONTAINER_BUILD_PATHS,
        ],
        cwd=str(repo_dir),
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    if proc.returncode != 0:
        return []
    return [ln.strip() for ln in proc.stdout.splitlines() if SHA40_RE.fullmatch(ln.strip())]


def resolve_oci_digests(
    manifest: dict[str, Any],
    *,
    commit_sha: str,
    tag: str,
    repo_dir: Path,
    authfile: str | None = None,
    dry_run: bool = False,
    dockerhub_enabled: bool = True,
    inspect_raw_fn: Any = _skopeo_inspect_raw,
    inspect_config_fn: Any = _skopeo_inspect_config,
    ancestors_fn: Any = _git_build_path_ancestors,
) -> dict[str, dict[str, Any]]:
    """Resolve verified OCI index digests without rebuild.

    Live mode (`dry_run=False`) fails closed unless an attested image exists for the exact
    `commit_sha`. Dry-run mode (`dry_run=True`) falls back cleanly to the latest attested
    `container-image.yml` build-path ancestor commit when `commit_sha` only changed workflow/docs.
    """
    if not SHA40_RE.fullmatch(commit_sha):
        raise ValueError(f"invalid commit_sha: {commit_sha!r}")
    validate_semver_tag(tag)

    images = list(manifest.get("images") or [])
    ghcr_cfg = next((i for i in images if str(i.get("registry", "")).lower() == "ghcr"), None)
    dh_cfg = next((i for i in images if str(i.get("registry", "")).lower() == "dockerhub"), None)
    if ghcr_cfg is None or dh_cfg is None:
        raise ValueError("release-manifest.json must declare both 'ghcr' and 'dockerhub' images")

    ghcr_repo = str(ghcr_cfg["repository"]).strip()
    dh_repo = str(dh_cfg["repository"]).strip()
    ghcr_svc = str(ghcr_cfg["service"]).strip()
    dh_svc = str(dh_cfg["service"]).strip()

    def _try_resolve_for_commit(target_sha: str, candidate_tags: list[str]) -> dict[str, Any] | None:
        for cand_tag in candidate_tags:
            raw = inspect_raw_fn(f"docker://ghcr.io/{ghcr_repo}:{cand_tag}", authfile)
            if raw is None:
                continue
            digest = "sha256:" + hashlib.sha256(raw).hexdigest()
            platforms, manifest_digest = parse_oci_index_linux_amd64(raw)
            if "linux/amd64" not in platforms:
                continue
            cfg_doc = inspect_config_fn(f"docker://ghcr.io/{ghcr_repo}@{digest}", authfile)
            labels = (cfg_doc.get("config") or {}).get("Labels") or {}
            rev = str(labels.get("org.opencontainers.image.revision") or "").strip()
            if rev != target_sha:
                continue
            return {
                "digest": digest,
                "manifest_digest": manifest_digest or digest,
                "platforms": platforms,
                "source_tag": cand_tag,
                "source_commit": target_sha,
            }
        return None

    short8 = commit_sha[:8]
    exact_candidates = [f"sha-{short8}", f"main-{short8}", f"dev-{short8}"]
    if not dry_run:
        exact_candidates.append(tag)

    found = _try_resolve_for_commit(commit_sha, exact_candidates)
    used_fallback = False

    if found is None and dry_run:
        for ancestor_sha in ancestors_fn(repo_dir, commit_sha):
            if ancestor_sha == commit_sha:
                continue
            anc_short = ancestor_sha[:8]
            found = _try_resolve_for_commit(
                ancestor_sha,
                [f"sha-{anc_short}", f"main-{anc_short}", f"dev-{anc_short}"],
            )
            if found is not None:
                used_fallback = True
                break

    if found is None:
        mode_note = "or any attested build-path ancestor (dry_run)" if dry_run else "(strict exact SHA required)"
        raise RuntimeError(
            f"no attested GHCR OCI image found for commit {commit_sha} {mode_note}"
        )

    # Verify Docker Hub serves the exact same immutable OCI index digest.
    dh_raw = inspect_raw_fn(
        f"docker://docker.io/{dh_repo}:{found['source_tag']}",
        authfile if dockerhub_enabled else None,
    )
    if dh_raw is None:
        raise RuntimeError(
            f"Docker Hub image docker.io/{dh_repo}:{found['source_tag']} not found (parity check failed closed)"
        )
    dh_digest = "sha256:" + hashlib.sha256(dh_raw).hexdigest()
    if dh_digest != found["digest"]:
        raise RuntimeError(
            f"Docker Hub digest mismatch for {dh_repo}:{found['source_tag']}: "
            f"{dh_digest} != GHCR {found['digest']}"
        )

    common = {
        "digest": found["digest"],
        "manifest_digest": found["manifest_digest"],
        "platforms": found["platforms"],
        "source_tag": found["source_tag"],
        "source_commit": found["source_commit"],
        "dry_run_fallback": used_fallback,
    }
    return {
        dh_svc: {
            **common,
            "registry": "dockerhub",
            "repository": dh_repo,
            "source_ref": f"docker.io/{dh_repo}@{found['digest']}",
        },
        ghcr_svc: {
            **common,
            "registry": "ghcr",
            "repository": ghcr_repo,
            "source_ref": f"ghcr.io/{ghcr_repo}@{found['digest']}",
        },
    }


def retag_oci_images(
    digests: dict[str, dict[str, Any]],
    *,
    tag: str,
    authfile: str,
    dockerhub_enabled: bool,
    inspect_raw_fn: Any = _skopeo_inspect_raw,
    run_fn: Any = subprocess.run,
) -> list[str]:
    """Promote exact OCI index digests to `<tag>` without rebuild (fail-closed on conflict/drift)."""
    validate_semver_tag(tag)
    if not authfile or not Path(authfile).is_file():
        raise RuntimeError("isolated Docker authfile is required for OCI re-tag")

    promoted: list[str] = []
    for svc, info in sorted(digests.items()):
        registry = str(info.get("registry", "")).lower()
        repo = str(info["repository"]).strip()
        expected_digest = str(info["digest"]).strip()
        if not DIGEST_RE.fullmatch(expected_digest):
            raise ValueError(f"invalid digest for {svc}: {expected_digest!r}")
        host = "ghcr.io" if registry == "ghcr" else "docker.io"
        src_ref = f"docker://{host}/{repo}@{expected_digest}"
        dst_ref = f"docker://{host}/{repo}:{tag}"

        existing_raw = inspect_raw_fn(dst_ref, authfile)
        if existing_raw is not None:
            existing_digest = "sha256:" + hashlib.sha256(existing_raw).hexdigest()
            if existing_digest != expected_digest:
                raise RuntimeError(
                    f"immutable tag conflict on {host}/{repo}:{tag}: "
                    f"existing {existing_digest} != expected {expected_digest}"
                )
            promoted.append(f"{host}/{repo}:{tag}@{expected_digest}")
            continue

        if registry == "dockerhub" and not dockerhub_enabled:
            raise RuntimeError(
                f"Docker Hub credentials unavailable and {host}/{repo}:{tag} is absent"
            )

        ok = False
        last_err = ""
        for attempt in range(1, 4):
            proc = run_fn(
                [
                    "skopeo",
                    "copy",
                    "--all",
                    "--preserve-digests",
                    "--authfile",
                    authfile,
                    src_ref,
                    dst_ref,
                ],
                capture_output=True,
                text=True,
                check=False,
                timeout=180,
            )
            if proc.returncode == 0:
                ok = True
                break
            last_err = (proc.stderr or proc.stdout or "").strip()[:300]
            if attempt < 3:
                time.sleep(5)
        if not ok:
            raise RuntimeError(f"skopeo copy failed for {svc} -> {host}/{repo}:{tag}: {last_err}")

        verify_raw = inspect_raw_fn(dst_ref, authfile)
        if verify_raw is None:
            raise RuntimeError(f"post-retag inspect failed for {host}/{repo}:{tag}")
        actual_digest = "sha256:" + hashlib.sha256(verify_raw).hexdigest()
        if actual_digest != expected_digest:
            raise RuntimeError(
                f"post-retag digest drift on {host}/{repo}:{tag}: {actual_digest} != {expected_digest}"
            )
        promoted.append(f"{host}/{repo}:{tag}@{actual_digest}")
    return promoted


def _parse_verify_backoff_secs(raw: str) -> tuple[float, ...]:
    text = str(raw).strip()
    if not text:
        return ()
    parts = [part.strip() for part in text.split(",")]
    if any(not part for part in parts):
        raise ValueError(f"invalid verify_backoff_secs: {raw!r}")
    values: list[float] = []
    for part in parts:
        try:
            val = float(part)
        except ValueError as exc:
            raise ValueError(f"invalid verify_backoff_secs entry {part!r}: {exc}") from exc
        if not math.isfinite(val) or val < 0.0:
            raise ValueError(f"verify_backoff_secs values must be finite and >= 0.0, got {val!r}")
        values.append(val)
    return tuple(values)


def sign_oci_images(
    digests: dict[str, dict[str, Any]],
    *,
    cosign_bin: Path,
    docker_config: Path,
    dockerhub_enabled: bool,
    dry_run: bool,
    github_repository: str,
    sha256sums_path: Path | None = None,
    verify_binary_hash: bool = True,
    verify_max_attempts: int = DEFAULT_COSIGN_VERIFY_MAX_ATTEMPTS,
    verify_backoff_secs: tuple[float, ...] = DEFAULT_COSIGN_VERIFY_BACKOFF_SECS,
    run_fn: Any = subprocess.run,
    sleep_fn: Any = time.sleep,
) -> dict[str, Any]:
    """Sign and verify immutable OCI image digests with Cosign (COMP-041).

    - Always checks `cosign` binary SHA-256 (`CLD-065`) unless disabled by unit-test mocks.
    - In `dry_run=True`: zero registry push, zero Rekor upload — runs `cosign version`,
      `cosign triangulate <ref>` for every target digest, and an offline ephemeral ECDSA
      `sign-blob` + `verify-blob` round-trip over `SHA256SUMS.txt` (ephemeral key destroyed
      immediately upon TemporaryDirectory exit).
    - In `dry_run=False`: executes keyless GitHub OIDC `cosign sign --yes` followed by
      fail-closed `cosign verify` against exact immutable `@sha256:` digests with bounded
      retry/backoff (`M183 §164`) to absorb docker.io / GHCR propagation latency.
    """
    if (
        isinstance(verify_max_attempts, bool)
        or not isinstance(verify_max_attempts, int)
        or verify_max_attempts < 1
    ):
        raise ValueError(f"verify_max_attempts must be >= 1, got {verify_max_attempts!r}")
    normalized_backoff: list[float] = []
    for delay in verify_backoff_secs:
        if isinstance(delay, bool) or not isinstance(delay, (int, float)):
            raise ValueError(f"verify_backoff_secs entries must be numeric >= 0.0, got {delay!r}")
        delay_f = float(delay)
        if not math.isfinite(delay_f) or delay_f < 0.0:
            raise ValueError(f"verify_backoff_secs entries must be finite and >= 0.0, got {delay!r}")
        normalized_backoff.append(delay_f)
    backoff_schedule = tuple(normalized_backoff)

    cosign_sha = (
        verify_pinned_binary("cosign", cosign_bin)
        if verify_binary_hash
        else sha256_file(cosign_bin)
    )
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", github_repository):
        raise ValueError(f"invalid github_repository: {github_repository!r}")

    env = dict(os.environ)
    env["DOCKER_CONFIG"] = str(docker_config)
    env["COSIGN_YES"] = "true"

    targets: list[str] = []
    for svc, info in sorted(digests.items()):
        registry = str(info.get("registry", "")).lower()
        if registry == "dockerhub" and not dockerhub_enabled:
            continue
        repo = str(info["repository"]).strip()
        expected_digest = str(info["digest"]).strip()
        if not DIGEST_RE.fullmatch(expected_digest):
            raise ValueError(f"invalid digest for {svc}: {expected_digest!r}")
        host = "ghcr.io" if registry == "ghcr" else "docker.io"
        targets.append(f"{host}/{repo}@{expected_digest}")

    if not targets:
        raise RuntimeError("no OCI targets resolved for Cosign verification")

    ver_proc = run_fn(
        [str(cosign_bin), "version"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    if ver_proc.returncode != 0:
        raise RuntimeError(f"cosign version failed: {(ver_proc.stderr or ver_proc.stdout).strip()[:300]}")

    if dry_run:
        triangulated: dict[str, str] = {}
        for ref in targets:
            tri_proc = run_fn(
                [str(cosign_bin), "triangulate", ref],
                env=env,
                capture_output=True,
                text=True,
                check=False,
                timeout=30,
            )
            if tri_proc.returncode != 0 or not tri_proc.stdout.strip():
                raise RuntimeError(
                    f"cosign triangulate failed for {ref}: {(tri_proc.stderr or tri_proc.stdout).strip()[:300]}"
                )
            triangulated[ref] = tri_proc.stdout.strip().splitlines()[-1].strip()

        blob_verified = False
        if sha256sums_path is not None:
            if not sha256sums_path.is_file():
                raise FileNotFoundError(f"missing sha256sums file for dry-run cosign check: {sha256sums_path}")
            with tempfile.TemporaryDirectory(prefix="cosign-dryrun-") as td:
                td_path = Path(td)
                key_env = dict(env)
                key_env["COSIGN_PASSWORD"] = ""
                gen_proc = run_fn(
                    [str(cosign_bin), "generate-key-pair"],
                    cwd=str(td_path),
                    env=key_env,
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=30,
                )
                if gen_proc.returncode != 0:
                    raise RuntimeError(
                        f"cosign generate-key-pair failed: {(gen_proc.stderr or gen_proc.stdout).strip()[:300]}"
                    )
                signing_cfg = td_path / "signing-config.json"
                cfg_proc = run_fn(
                    [
                        str(cosign_bin),
                        "signing-config",
                        "create",
                        "--out",
                        str(signing_cfg),
                    ],
                    cwd=str(td_path),
                    env=key_env,
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=30,
                )
                if cfg_proc.returncode != 0:
                    raise RuntimeError(
                        f"cosign signing-config create failed: {(cfg_proc.stderr or cfg_proc.stdout).strip()[:300]}"
                    )
                bundle_out = td_path / "SHA256SUMS.sigstore.json"
                sign_proc = run_fn(
                    [
                        str(cosign_bin),
                        "sign-blob",
                        "--yes",
                        "--signing-config",
                        str(signing_cfg),
                        "--key",
                        str(td_path / "cosign.key"),
                        "--bundle",
                        str(bundle_out),
                        str(sha256sums_path),
                    ],
                    env=key_env,
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=60,
                )
                if sign_proc.returncode != 0:
                    raise RuntimeError(
                        f"cosign dry-run sign-blob failed: {(sign_proc.stderr or sign_proc.stdout).strip()[:300]}"
                    )
                verify_proc = run_fn(
                    [
                        str(cosign_bin),
                        "verify-blob",
                        "--insecure-ignore-tlog=true",
                        "--key",
                        str(td_path / "cosign.pub"),
                        "--bundle",
                        str(bundle_out),
                        str(sha256sums_path),
                    ],
                    env=key_env,
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=60,
                )
                if verify_proc.returncode != 0:
                    raise RuntimeError(
                        f"cosign dry-run verify-blob failed: {(verify_proc.stderr or verify_proc.stdout).strip()[:300]}"
                    )
                blob_verified = True

        return {
            "status": "PASS",
            "mode": "dry_run_offline_verification",
            "cosign_version": PINNED_TOOLS["cosign"]["version"],
            "cosign_sha256": cosign_sha,
            "targets": targets,
            "triangulated": triangulated,
            "offline_blob_roundtrip_verified": blob_verified,
            "registry_mutated": False,
        }

    identity_regex = rf"^https://github\.com/{re.escape(github_repository)}/\.github/workflows/release\.yml@.*$"
    signed_refs: list[str] = []
    verify_attempts: dict[str, int] = {}
    for ref in targets:
        sign_proc = run_fn(
            [str(cosign_bin), "sign", "--yes", ref],
            env=env,
            capture_output=True,
            text=True,
            check=False,
            timeout=180,
        )
        if sign_proc.returncode != 0:
            raise RuntimeError(
                f"cosign sign failed for {ref}: {(sign_proc.stderr or sign_proc.stdout).strip()[:300]}"
            )
        verified = False
        last_verify_err = ""
        for attempt in range(1, verify_max_attempts + 1):
            verify_proc = run_fn(
                [
                    str(cosign_bin),
                    "verify",
                    "--certificate-oidc-issuer",
                    "https://token.actions.githubusercontent.com",
                    "--certificate-identity-regexp",
                    identity_regex,
                    ref,
                ],
                env=env,
                capture_output=True,
                text=True,
                check=False,
                timeout=120,
            )
            if verify_proc.returncode == 0:
                verify_attempts[ref] = attempt
                verified = True
                break
            last_verify_err = (verify_proc.stderr or verify_proc.stdout).strip()[:300]
            if attempt < verify_max_attempts:
                backoff_delay = (
                    backoff_schedule[min(attempt - 1, len(backoff_schedule) - 1)]
                    if backoff_schedule
                    else 5.0
                )
                sleep_fn(backoff_delay)
        if not verified:
            raise RuntimeError(
                f"cosign verify failed for {ref} after {verify_max_attempts} attempts: {last_verify_err}"
            )
        signed_refs.append(ref)

    return {
        "status": "PASS",
        "mode": "keyless_oidc",
        "cosign_version": PINNED_TOOLS["cosign"]["version"],
        "cosign_sha256": cosign_sha,
        "targets": signed_refs,
        "verify_attempts": verify_attempts,
        "verify_max_attempts": verify_max_attempts,
        "oidc_issuer": "https://token.actions.githubusercontent.com",
        "registry_mutated": True,
    }


def _extract_sarif_pkg_ver(res_props: dict[str, Any], rule_props: dict[str, Any]) -> tuple[str, str]:
    pkg = str(res_props.get("package") or rule_props.get("affected_package") or "").strip()
    ver = str(res_props.get("version") or rule_props.get("affected_version") or "").strip()
    purl = str(res_props.get("purl") or "").strip()
    if not purl:
        purls = rule_props.get("purls")
        if isinstance(purls, list) and purls:
            purl = str(purls[0]).strip()
        elif rule_props.get("purl"):
            purl = str(rule_props.get("purl")).strip()
    if purl.startswith("pkg:") and (not pkg or not ver):
        no_q = purl.split("?", 1)[0]
        if "@" in no_q:
            lhs, rhs = no_q.rsplit("@", 1)
            pkg = pkg or urllib.parse.unquote(lhs.rsplit("/", 1)[-1])
            ver = ver or urllib.parse.unquote(rhs)
    return pkg or "unknown", ver


def parse_scout_sarif_findings(sarif_doc: dict[str, Any]) -> list[dict[str, str]]:
    if not isinstance(sarif_doc, dict) or not isinstance(sarif_doc.get("runs"), list):
        raise ValueError("invalid SARIF document: missing 'runs' list")
    seen: set[tuple[str, str, str]] = set()
    findings: list[dict[str, str]] = []
    for run in sarif_doc["runs"]:
        if not isinstance(run, dict):
            continue
        driver = (run.get("tool") or {}).get("driver") or {}
        rules_list: list[dict[str, Any]] = [
            r for r in (driver.get("rules") or []) if isinstance(r, dict)
        ]
        rules_by_id: dict[str, dict[str, Any]] = {
            str(r["id"]): r for r in rules_list if r.get("id")
        }
        for res in run.get("results") or []:
            if not isinstance(res, dict):
                continue
            rid = str(res.get("ruleId") or "").strip()
            if not rid or rid.lower() in SYNTHETIC_SARIF_RULES:
                continue
            if str(res.get("kind") or "").lower() == "pass":
                continue
            r_idx = res.get("ruleIndex")
            if isinstance(r_idx, int) and 0 <= r_idx < len(rules_list):
                rule_obj = rules_list[r_idx]
            else:
                rule_obj = rules_by_id.get(rid) or {}
            r_props = rule_obj.get("properties") or {}
            res_props = res.get("properties") or {}
            sev_raw = (
                res_props.get("severity")
                or r_props.get("cvssV3_severity")
                or r_props.get("security-severity")
                or res.get("level")
            )
            sev = normalize_severity(sev_raw)
            pkg, ver = _extract_sarif_pkg_ver(res_props, r_props)
            key = (rid, pkg, ver)
            if key in seen:
                continue
            seen.add(key)
            fixed_raw = str(res_props.get("fixedVersion") or r_props.get("fixed_version") or "").strip()
            findings.append(
                {
                    "id": rid,
                    "severity": sev,
                    "package": pkg,
                    "version": ver,
                    "fixed_version": fixed_raw,
                }
            )
    return findings


def _count_severities(findings: list[dict[str, str]]) -> dict[str, int]:
    counts = {"CRITICAL": 0, "HIGH": 0, "MEDIUM": 0, "LOW": 0, "UNKNOWN": 0}
    for f in findings:
        sev = f.get("severity", "UNKNOWN")
        counts[sev if sev in counts else "UNKNOWN"] += 1
    return counts


def parse_oci_scan_docker_scout(
    full_sarif_doc: dict[str, Any],
    fixable_sarif_doc: dict[str, Any],
    *,
    gate_rc: int,
    digest: str,
    target_ref: str,
) -> tuple[dict[str, Any], dict[str, Any]]:
    if gate_rc not in (0, 2):
        raise RuntimeError(f"Docker Scout operational failure (exit_code={gate_rc})")
    all_findings = parse_scout_sarif_findings(full_sarif_doc)
    fix_findings = parse_scout_sarif_findings(fixable_sarif_doc)
    all_counts = _count_severities(all_findings)
    fix_counts = _count_severities(fix_findings)

    crit_fix = fix_counts["CRITICAL"]
    high_fix = fix_counts["HIGH"]
    crit_unfix = max(0, all_counts["CRITICAL"] - crit_fix)
    high_unfix = max(0, all_counts["HIGH"] - high_fix)
    med = all_counts["MEDIUM"]
    low = all_counts["LOW"]

    # Fail-closed reconciliation with Docker Scout --only-fixed --exit-code verdict.
    if (gate_rc != 0 or len(fix_findings) > 0) and crit_fix == 0 and high_fix == 0:
        high_fix = max(1, len(fix_findings))

    gate = "PASS" if (gate_rc == 0 and crit_fix == 0 and high_fix == 0 and len(fix_findings) == 0) else "FAIL"
    summary_entry = {
        "critical": crit_fix,
        "critical_unfixed": crit_unfix,
        "high_fixable": high_fix,
        "high_unfixed": high_unfix,
        "medium": med,
        "low": low,
        "gate": gate,
        "scanner": "docker-scout",
        "gate_exit_code": gate_rc,
    }
    report = {
        "scanner": "docker-scout",
        "target_ref": target_ref,
        "digest": digest,
        "platform": "linux/amd64",
        "gate_policy": "0 Critical / 0 High fixable",
        "gate_exit_code": gate_rc,
        "gate": gate,
        "counts": {
            "critical_fixable": crit_fix,
            "critical_unfixed": crit_unfix,
            "high_fixable": high_fix,
            "high_unfixed": high_unfix,
            "medium": med,
            "low": low,
        },
        "fixable_critical_high_findings": fix_findings,
        "all_findings": all_findings,
    }
    return summary_entry, report


def parse_oci_scan_trivy(
    trivy_doc: dict[str, Any],
    *,
    gate_rc: int,
    digest: str,
    target_ref: str,
) -> tuple[dict[str, Any], dict[str, Any]]:
    if gate_rc not in (0, 1):
        raise RuntimeError(f"Trivy operational failure (exit_code={gate_rc})")
    if not isinstance(trivy_doc, dict) or not isinstance(trivy_doc.get("Results"), list):
        raise ValueError("invalid Trivy JSON document: missing 'Results' list")

    crit_fix = crit_unfix = high_fix = high_unfix = med = low = 0
    seen: set[tuple[str, str, str]] = set()
    all_findings: list[dict[str, str]] = []
    fix_ch_findings: list[dict[str, str]] = []

    for result in trivy_doc["Results"]:
        if not isinstance(result, dict):
            continue
        for vuln in result.get("Vulnerabilities") or []:
            if not isinstance(vuln, dict):
                continue
            vid = str(vuln.get("VulnerabilityID") or "").strip()
            pkg = str(vuln.get("PkgName") or "unknown").strip()
            ver = str(vuln.get("InstalledVersion") or "").strip()
            key = (vid, pkg, ver)
            if not vid or key in seen:
                continue
            seen.add(key)
            sev = normalize_severity(vuln.get("Severity"))
            fixed_ver = str(vuln.get("FixedVersion") or "").strip()
            is_fixed = fixed_ver.lower() not in UNFIXED_MARKERS
            entry = {
                "id": vid,
                "severity": sev,
                "package": pkg,
                "version": ver,
                "fixed_version": fixed_ver,
            }
            all_findings.append(entry)
            if sev == "CRITICAL":
                if is_fixed:
                    crit_fix += 1
                    fix_ch_findings.append(entry)
                else:
                    crit_unfix += 1
            elif sev == "HIGH":
                if is_fixed:
                    high_fix += 1
                    fix_ch_findings.append(entry)
                else:
                    high_unfix += 1
            elif sev == "MEDIUM":
                med += 1
            elif sev == "LOW":
                low += 1

    if gate_rc != 0 and crit_fix == 0 and high_fix == 0:
        high_fix = 1
    gate = "PASS" if (gate_rc == 0 and crit_fix == 0 and high_fix == 0) else "FAIL"
    summary_entry = {
        "critical": crit_fix,
        "critical_unfixed": crit_unfix,
        "high_fixable": high_fix,
        "high_unfixed": high_unfix,
        "medium": med,
        "low": low,
        "gate": gate,
        "scanner": "trivy",
        "gate_exit_code": gate_rc,
    }
    report = {
        "scanner": "trivy",
        "target_ref": target_ref,
        "digest": digest,
        "platform": "linux/amd64",
        "gate_policy": "0 Critical / 0 High fixable",
        "gate_exit_code": gate_rc,
        "gate": gate,
        "counts": {
            "critical_fixable": crit_fix,
            "critical_unfixed": crit_unfix,
            "high_fixable": high_fix,
            "high_unfixed": high_unfix,
            "medium": med,
            "low": low,
        },
        "fixable_critical_high_findings": fix_ch_findings,
        "all_findings": all_findings,
    }
    return summary_entry, report


def parse_cargo_deny_jsonl(text: str, exit_code: int) -> dict[str, Any]:
    summary: dict[str, Any] | None = None
    for line in text.splitlines():
        s = line.strip()
        if not s.startswith("{"):
            continue
        try:
            obj = json.loads(s)
        except json.JSONDecodeError:
            continue
        if isinstance(obj, dict) and obj.get("type") == "summary" and isinstance(obj.get("fields"), dict):
            summary = obj["fields"]
    if summary is None:
        raise ValueError("cargo-deny JSON output missing 'summary' record (fail-closed)")

    adv = int((summary.get("advisories") or {}).get("errors", 0))
    lic = int((summary.get("licenses") or {}).get("errors", 0))
    ban = int((summary.get("bans") or {}).get("errors", 0))
    src = int((summary.get("sources") or {}).get("errors", 0))
    total_err = adv + lic + ban + src
    status = "PASS" if (exit_code == 0 and total_err == 0) else "FAIL"
    return {
        "exit_code": exit_code,
        "advisories_errors": adv,
        "licenses_errors": lic,
        "bans_errors": ban,
        "sources_errors": src,
        "total_errors": total_err,
        "status": status,
    }


def parse_pnpm_audit_json(data: Any) -> dict[str, int]:
    if not isinstance(data, dict):
        raise ValueError("pnpm audit output is not a JSON object (fail-closed)")
    if "error" in data:
        err = data["error"]
        msg = err.get("summary") if isinstance(err, dict) else str(err)
        raise ValueError(f"pnpm audit returned error payload: {msg}")
    meta_vulns = (data.get("metadata") or {}).get("vulnerabilities")
    if not isinstance(meta_vulns, dict):
        raise ValueError("pnpm audit JSON missing metadata.vulnerabilities (fail-closed)")
    total_meta = sum(int(meta_vulns.get(k, 0)) for k in ("info", "low", "moderate", "high", "critical"))

    counts = {
        "critical": 0,
        "high_fixable": 0,
        "high_unfixed": 0,
        "medium": 0,
        "total_reported": total_meta,
    }

    # pnpm v10 / npm v6 advisory map
    advisories = data.get("advisories")
    if isinstance(advisories, dict) and advisories:
        for entry in advisories.values():
            if not isinstance(entry, dict):
                continue
            sev = normalize_severity(entry.get("severity"))
            patched = str(entry.get("patched_versions") or "").strip().lower()
            is_fixed = patched not in UNFIXED_MARKERS
            if sev == "CRITICAL":
                counts["critical"] += 1
            elif sev == "HIGH":
                counts["high_fixable" if is_fixed else "high_unfixed"] += 1
            elif sev == "MEDIUM":
                counts["medium"] += 1
        return counts

    # npm v7+ vulnerabilities map
    vulns = data.get("vulnerabilities")
    if isinstance(vulns, dict) and vulns:
        for entry in vulns.values():
            if not isinstance(entry, dict):
                continue
            sev = normalize_severity(entry.get("severity"))
            is_fixed = bool(entry.get("fixAvailable"))
            if sev == "CRITICAL":
                counts["critical"] += 1
            elif sev == "HIGH":
                counts["high_fixable" if is_fixed else "high_unfixed"] += 1
            elif sev == "MEDIUM":
                counts["medium"] += 1
        return counts

    counts["critical"] = int(meta_vulns.get("critical", 0))
    counts["high_fixable"] = int(meta_vulns.get("high", 0))
    counts["medium"] = int(meta_vulns.get("moderate", 0))
    return counts


def aggregate_deps_audit(
    cargo_deny_text: str,
    cargo_deny_rc: int,
    pnpm_audit_data: Any,
    pnpm_audit_rc: int,
) -> dict[str, Any]:
    cd = parse_cargo_deny_jsonl(cargo_deny_text, cargo_deny_rc)
    pn = parse_pnpm_audit_json(pnpm_audit_data)

    pnpm_operational_fail = pnpm_audit_rc != 0 and pn["total_reported"] == 0
    critical = cd["advisories_errors"] + pn["critical"]
    other_cd_errors = cd["licenses_errors"] + cd["bans_errors"] + cd["sources_errors"]
    high_fixable = pn["high_fixable"] + other_cd_errors
    if (cd["status"] != "PASS" or pnpm_operational_fail) and critical == 0 and high_fixable == 0:
        high_fixable = 1
    high_unfixed = pn["high_unfixed"]
    medium = pn["medium"]

    gate = (
        "PASS"
        if (cd["status"] == "PASS" and not pnpm_operational_fail and critical == 0 and high_fixable == 0)
        else "FAIL"
    )
    return {
        "critical": critical,
        "high_fixable": high_fixable,
        "high_unfixed": high_unfixed,
        "medium": medium,
        "gate": gate,
        "sources": {
            "cargo_deny": cd,
            "pnpm_audit": {
                "directory": "apps/gui-renderer",
                "exit_code": pnpm_audit_rc,
                **pn,
            },
        },
    }


def _classify_binary_platform(filename: str) -> str | None:
    if filename.endswith("-linux-x86_64.tar.gz"):
        return "linux/amd64 (tar.gz)"
    if filename.endswith("_amd64.deb"):
        return "linux/amd64 (deb)"
    if filename.endswith("-linux-aarch64.tar.gz"):
        return "linux/arm64 (tar.gz)"
    if filename.endswith("_arm64.deb"):
        return "linux/arm64 (deb)"
    if filename.endswith("-macos-aarch64.tar.gz"):
        return "darwin/arm64 (tar.gz)"
    if filename.endswith("-macos-aarch64.dmg"):
        return "darwin/arm64 (dmg)"
    if filename.endswith("-source.tar.gz"):
        return "source (tar.gz)"
    return None


def collect_binaries(
    assets_dir: Path, tag: str, *, include_linux_arm64: bool = True
) -> list[dict[str, Any]]:
    valid_tag = validate_semver_tag(tag)
    expected = release_bundle.expected_release_assets(
        valid_tag, include_linux_arm64=include_linux_arm64
    )
    rows: list[dict[str, Any]] = []
    for name in expected:
        platform = _classify_binary_platform(name)
        if platform is None:
            continue
        path = assets_dir / name
        if not path.is_file() or path.stat().st_size <= 0:
            raise FileNotFoundError(f"missing or empty expected binary/archive asset: {path}")
        rows.append(
            {
                "name": name,
                "platform": platform,
                "size_bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
        )
    if not rows:
        raise ValueError("no native/source binary assets collected")
    return rows


def expected_ovpt_v1_assets(
    tag: str,
    *,
    include_linux_arm64: bool = True,
    include_sha256sums_txt: bool = False,
) -> tuple[str, ...]:
    valid_tag = validate_semver_tag(tag)
    base = list(
        release_bundle.expected_release_assets(
            valid_tag, include_linux_arm64=include_linux_arm64
        )
    )
    base.extend(
        [
            "SHA256SUMS",
            f"release-manifest-{valid_tag}.json",
            f"sbom-images-{valid_tag}.tar.gz",
            f"sbom-source-{valid_tag}.cdx.json",
            f"security-reports-{valid_tag}.tar.gz",
            f"third-party-licenses-{valid_tag}.txt",
        ]
    )
    if include_sha256sums_txt:
        base.append("SHA256SUMS.txt")
    return tuple(sorted(set(base)))


def write_unified_sha256sums(
    assets_dir: Path,
    tag: str,
    *,
    include_linux_arm64: bool = True,
) -> Path:
    """Write sorted SHA256SUMS.txt covering 100% of allowlisted release assets (fail-closed)."""
    if not assets_dir.is_dir():
        raise NotADirectoryError(f"assets directory does not exist: {assets_dir}")
    allowlist = expected_ovpt_v1_assets(
        tag, include_linux_arm64=include_linux_arm64, include_sha256sums_txt=False
    )
    allowed_set = set(allowlist)
    present: dict[str, Path] = {}
    for entry in sorted(assets_dir.iterdir(), key=lambda p: p.name):
        if entry.is_symlink():
            raise ValueError(f"unexpected symlink in release assets directory: {entry.name}")
        if entry.name == "SHA256SUMS.txt":
            if not entry.is_file():
                raise ValueError("SHA256SUMS.txt is not a regular file")
            continue
        if not entry.is_file():
            raise ValueError(f"unexpected non-regular entry in release assets directory: {entry.name}")
        if entry.name not in allowed_set:
            raise ValueError(f"unexpected file in release assets directory: {entry.name}")
        if entry.stat().st_size <= 0:
            raise ValueError(f"empty expected release asset: {entry.name}")
        present[entry.name] = entry

    missing = sorted(allowed_set - set(present))
    if missing:
        raise ValueError(f"missing expected ovpt.release.v1 assets: {', '.join(missing)}")

    lines = [f"{sha256_file(present[name])}  {name}" for name in allowlist]
    out_path = assets_dir / "SHA256SUMS.txt"
    out_path.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    out_path.chmod(0o644)
    return out_path


def verify_sboms(source_path: Path, images_dir: Path, expected_services: list[str]) -> tuple[int, int]:
    if not source_path.is_file():
        raise FileNotFoundError(f"missing source SBOM: {source_path}")
    src = json.loads(source_path.read_text(encoding="utf-8"))
    if src.get("bomFormat") != "CycloneDX" or src.get("specVersion") != "1.5":
        raise ValueError(
            f"source SBOM must be CycloneDX 1.5, got {src.get('bomFormat')} {src.get('specVersion')}"
        )
    src_comps = src.get("components")
    if not isinstance(src_comps, list) or len(src_comps) == 0:
        raise ValueError("source SBOM contains 0 components")

    if not expected_services:
        raise ValueError("expected_services must not be empty")
    img_files = sorted(images_dir.glob("*.cdx.json"))
    expected_names = sorted(f"{svc}.cdx.json" for svc in expected_services)
    actual_names = [p.name for p in img_files]
    if actual_names != expected_names:
        raise ValueError(
            f"image SBOM inventory mismatch: expected {expected_names}, got {actual_names}"
        )
    for img_file in img_files:
        doc = json.loads(img_file.read_text(encoding="utf-8"))
        if doc.get("bomFormat") != "CycloneDX" or doc.get("specVersion") != "1.5":
            raise ValueError(
                f"image SBOM {img_file.name} must be CycloneDX 1.5, got {doc.get('bomFormat')} {doc.get('specVersion')}"
            )
        comps = doc.get("components")
        if not isinstance(comps, list) or len(comps) == 0:
            raise ValueError(f"image SBOM {img_file.name} contains 0 components")
    return len(src_comps), len(img_files)


def _collect_env_secrets() -> list[tuple[str, str]]:
    secrets_list: list[tuple[str, str]] = []
    for key in SECRET_ENV_KEYS:
        val = os.environ.get(key, "").strip()
        if len(val) >= 8:
            secrets_list.append((key, val))
    dh_user = os.environ.get("DOCKERHUB_USERNAME", "").strip()
    dh_tok = os.environ.get("DOCKERHUB_TOKEN", "").strip()
    if dh_user and len(dh_tok) >= 8:
        b64 = base64.b64encode(f"{dh_user}:{dh_tok}".encode("utf-8")).decode("ascii")
        secrets_list.append(("DOCKERHUB_BASIC_B64", b64))
    return secrets_list


def _scan_text_for_secrets(label: str, text: str, env_secrets: list[tuple[str, str]]) -> list[str]:
    hits: list[str] = []
    for rule_name, rx in SECRET_PATTERNS:
        if rx.search(text):
            hits.append(f"{label}: matched secret pattern '{rule_name}'")
    for env_name, secret_val in env_secrets:
        if secret_val in text:
            hits.append(f"{label}: leaked runtime secret '{env_name}'")
    return hits


def scan_path_for_secrets(target: Path, env_secrets: list[tuple[str, str]]) -> list[str]:
    hits: list[str] = []
    if target.is_dir():
        for child in sorted(target.rglob("*")):
            if child.is_file():
                hits.extend(scan_path_for_secrets(child, env_secrets))
        return hits
    if not target.is_file():
        return hits
    name = target.name
    if name.endswith(".tar.gz") and any(name.startswith(pref) for pref in TAR_TEXT_SCAN_PREFIXES):
        with tarfile.open(target, "r:gz") as tf:
            for member in tf.getmembers():
                if not member.isfile():
                    continue
                fobj = tf.extractfile(member)
                if fobj is None:
                    continue
                text = fobj.read().decode("utf-8", errors="ignore")
                hits.extend(_scan_text_for_secrets(f"{name}!{member.name}", text, env_secrets))
    elif name in TEXT_SCAN_EXACT_NAMES or target.suffix.lower() in TEXT_SCAN_SUFFIXES:
        text = target.read_text(encoding="utf-8", errors="ignore")
        hits.extend(_scan_text_for_secrets(name, text, env_secrets))
    return hits


def _write_github_outputs(path_str: str | None, pairs: dict[str, str]) -> None:
    if not path_str:
        return
    with Path(path_str).open("a", encoding="utf-8") as fh:
        for k, v in pairs.items():
            fh.write(f"{k}={v}\n")


def _build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="command", required=True)

    p_ver = sub.add_parser("verify-canonical-renderer")
    p_ver.add_argument("--repo-root", type=Path, default=Path("."))

    p_tools = sub.add_parser("ensure-tools")
    p_tools.add_argument("--tools-dir", type=Path, required=True)
    p_tools.add_argument("--docker-config", type=Path, required=True)
    p_tools.add_argument("--tools", nargs="+", required=True, choices=sorted(PINNED_TOOLS))

    p_oci = sub.add_parser("resolve-oci-digests")
    p_oci.add_argument("--manifest", type=Path, required=True)
    p_oci.add_argument("--commit-sha", required=True)
    p_oci.add_argument("--tag", required=True)
    p_oci.add_argument("--repo-dir", type=Path, default=Path("."))
    p_oci.add_argument("--authfile", default="")
    p_oci.add_argument("--dry-run", action="store_true")
    p_oci.add_argument("--dockerhub-enabled", choices=["true", "false"], default="true")
    p_oci.add_argument("--out", type=Path, required=True)
    p_oci.add_argument("--github-output", default="")

    p_retag = sub.add_parser("retag-oci-images")
    p_retag.add_argument("--digests", type=Path, required=True)
    p_retag.add_argument("--tag", required=True)
    p_retag.add_argument("--authfile", required=True)
    p_retag.add_argument("--dockerhub-enabled", choices=["true", "false"], default="true")

    p_cosign = sub.add_parser("sign-oci-images")
    p_cosign.add_argument("--cosign", type=Path, required=True)
    p_cosign.add_argument("--digests", type=Path, required=True)
    p_cosign.add_argument("--docker-config", type=Path, required=True)
    p_cosign.add_argument("--dockerhub-enabled", choices=["true", "false"], default="true")
    p_cosign.add_argument("--github-repository", required=True)
    p_cosign.add_argument("--dry-run", action="store_true")
    p_cosign.add_argument("--sha256sums", type=Path, default=None)
    p_cosign.add_argument(
        "--verify-max-attempts",
        type=int,
        default=DEFAULT_COSIGN_VERIFY_MAX_ATTEMPTS,
    )
    p_cosign.add_argument(
        "--verify-backoff-secs",
        default="5,5,10,10",
    )
    p_cosign.add_argument("--out", type=Path, required=True)

    p_scan = sub.add_parser("parse-oci-scan")
    p_scan.add_argument("--manifest", type=Path, required=True)
    p_scan.add_argument("--scanner", choices=["docker-scout", "trivy"], required=True)
    p_scan.add_argument("--digest", required=True)
    p_scan.add_argument("--target-ref", required=True)
    p_scan.add_argument("--full-sarif", type=Path, default=None)
    p_scan.add_argument("--fixable-sarif", type=Path, default=None)
    p_scan.add_argument("--trivy-json", type=Path, default=None)
    p_scan.add_argument("--gate-rc", type=int, required=True)
    p_scan.add_argument("--out", type=Path, required=True)
    p_scan.add_argument("--report-json", type=Path, required=True)
    p_scan.add_argument("--fail-on-gate", action="store_true")

    p_sbom = sub.add_parser("verify-sboms")
    p_sbom.add_argument("--source", type=Path, required=True)
    p_sbom.add_argument("--images-dir", type=Path, required=True)
    p_sbom.add_argument("--expected-services", nargs="+", required=True)

    p_bin = sub.add_parser("collect-binaries")
    p_bin.add_argument("--assets-dir", type=Path, required=True)
    p_bin.add_argument("--tag", required=True)
    p_bin.add_argument("--exclude-linux-arm64", action="store_true")
    p_bin.add_argument("--out", type=Path, required=True)

    p_deps = sub.add_parser("aggregate-deps")
    p_deps.add_argument("--cargo-deny-jsonl", type=Path, required=True)
    p_deps.add_argument("--cargo-deny-rc", type=int, required=True)
    p_deps.add_argument("--pnpm-audit-json", type=Path, required=True)
    p_deps.add_argument("--pnpm-audit-rc", type=int, required=True)
    p_deps.add_argument("--out", type=Path, required=True)
    p_deps.add_argument("--fail-on-gate", action="store_true")

    p_sums = sub.add_parser("write-unified-sha256sums")
    p_sums.add_argument("--assets-dir", type=Path, required=True)
    p_sums.add_argument("--tag", required=True)
    p_sums.add_argument("--exclude-linux-arm64", action="store_true")

    p_exp = sub.add_parser("expected-assets")
    p_exp.add_argument("--tag", required=True)
    p_exp.add_argument("--exclude-linux-arm64", action="store_true")
    p_exp.add_argument("--include-sha256sums-txt", action="store_true")

    p_sec = sub.add_parser("audit-secrets")
    p_sec.add_argument("--paths", nargs="+", required=True)

    return p


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "verify-canonical-renderer":
            digest = verify_canonical_renderer(args.repo_root)
            print(f"CANONICAL_RENDERER_OK sha256={digest}")
        elif args.command == "ensure-tools":
            args.docker_config.mkdir(parents=True, exist_ok=True)
            args.docker_config.chmod(0o700)
            cli_plugins = args.docker_config / "cli-plugins"
            cli_plugins.mkdir(parents=True, exist_ok=True)
            cli_plugins.chmod(0o700)
            for name in args.tools:
                path = ensure_pinned_tool(name, args.tools_dir)
                print(f"TOOL_READY {name}={path} (v{PINNED_TOOLS[name]['version']})")
                if name == "docker-scout":
                    link = cli_plugins / "docker-scout"
                    if link.exists() or link.is_symlink():
                        link.unlink()
                    link.symlink_to(path.resolve())
        elif args.command == "resolve-oci-digests":
            manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
            dockerhub_enabled = args.dockerhub_enabled == "true"
            resolved = resolve_oci_digests(
                manifest,
                commit_sha=args.commit_sha,
                tag=args.tag,
                repo_dir=args.repo_dir,
                authfile=args.authfile or None,
                dry_run=bool(args.dry_run),
                dockerhub_enabled=dockerhub_enabled,
            )
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(
                json.dumps(resolved, indent=2, sort_keys=True) + "\n", encoding="utf-8"
            )
            dh_svc = next(k for k, v in resolved.items() if v["registry"] == "dockerhub")
            ghcr_svc = next(k for k, v in resolved.items() if v["registry"] == "ghcr")
            chosen = resolved[dh_svc] if dockerhub_enabled else resolved[ghcr_svc]
            _write_github_outputs(
                args.github_output or None,
                {
                    "digest": chosen["digest"],
                    "manifest_digest": chosen["manifest_digest"],
                    "source_tag": chosen["source_tag"],
                    "source_commit": chosen["source_commit"],
                    "scan_target_ref": chosen["source_ref"],
                    "dry_run_fallback": "true" if chosen["dry_run_fallback"] else "false",
                },
            )
            print(
                f"OCI_RESOLVED digest={chosen['digest']} source_tag={chosen['source_tag']} "
                f"source_commit={chosen['source_commit'][:8]} fallback={chosen['dry_run_fallback']}"
            )
        elif args.command == "retag-oci-images":
            digests = json.loads(args.digests.read_text(encoding="utf-8"))
            promoted = retag_oci_images(
                digests,
                tag=args.tag,
                authfile=args.authfile,
                dockerhub_enabled=(args.dockerhub_enabled == "true"),
            )
            for item in promoted:
                print(f"OCI_RETAG_VERIFIED {item}")
        elif args.command == "sign-oci-images":
            digests = json.loads(args.digests.read_text(encoding="utf-8"))
            verify_backoff_secs = _parse_verify_backoff_secs(args.verify_backoff_secs)
            summary = sign_oci_images(
                digests,
                cosign_bin=args.cosign,
                docker_config=args.docker_config,
                dockerhub_enabled=(args.dockerhub_enabled == "true"),
                dry_run=bool(args.dry_run),
                github_repository=args.github_repository,
                sha256sums_path=args.sha256sums,
                verify_max_attempts=args.verify_max_attempts,
                verify_backoff_secs=verify_backoff_secs,
            )
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(
                json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8"
            )
            print(
                f"COSIGN_VERIFIED mode={summary['mode']} targets={len(summary['targets'])} "
                f"sha256={summary['cosign_sha256']}"
            )
        elif args.command == "parse-oci-scan":
            manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
            if args.scanner == "docker-scout":
                if args.full_sarif is None or args.fixable_sarif is None:
                    raise ValueError("--full-sarif and --fixable-sarif are required for docker-scout")
                entry, report = parse_oci_scan_docker_scout(
                    json.loads(args.full_sarif.read_text(encoding="utf-8")),
                    json.loads(args.fixable_sarif.read_text(encoding="utf-8")),
                    gate_rc=args.gate_rc,
                    digest=args.digest,
                    target_ref=args.target_ref,
                )
            else:
                if args.trivy_json is None:
                    raise ValueError("--trivy-json is required for trivy")
                entry, report = parse_oci_scan_trivy(
                    json.loads(args.trivy_json.read_text(encoding="utf-8")),
                    gate_rc=args.gate_rc,
                    digest=args.digest,
                    target_ref=args.target_ref,
                )
            summary = {str(img["service"]): dict(entry) for img in manifest.get("images") or []}
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(
                json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8"
            )
            args.report_json.parent.mkdir(parents=True, exist_ok=True)
            args.report_json.write_text(
                json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
            )
            print(
                f"OCI_SCAN scanner={entry['scanner']} gate={entry['gate']} "
                f"critical={entry['critical']} high_fixable={entry['high_fixable']} "
                f"high_unfixed={entry['high_unfixed']} medium={entry['medium']}"
            )
            if args.fail_on_gate and entry["gate"] != "PASS":
                print(
                    "ERROR: OCI security gate FAILED (Critical > 0 or High fixable > 0)",
                    file=sys.stderr,
                )
                return 2
        elif args.command == "verify-sboms":
            src_n, img_n = verify_sboms(args.source, args.images_dir, args.expected_services)
            print(f"SBOM_VERIFIED source=CycloneDX/1.5 ({src_n} components) images={img_n} CycloneDX/1.5")
        elif args.command == "collect-binaries":
            rows = collect_binaries(
                args.assets_dir,
                args.tag,
                include_linux_arm64=not args.exclude_linux_arm64,
            )
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(
                json.dumps(rows, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
            )
            print(f"BINARIES_COLLECTED count={len(rows)} -> {args.out}")
        elif args.command == "aggregate-deps":
            report = aggregate_deps_audit(
                args.cargo_deny_jsonl.read_text(encoding="utf-8", errors="replace"),
                args.cargo_deny_rc,
                json.loads(args.pnpm_audit_json.read_text(encoding="utf-8")),
                args.pnpm_audit_rc,
            )
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(
                json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
            )
            print(
                f"DEPS_AUDIT gate={report['gate']} critical={report['critical']} "
                f"high_fixable={report['high_fixable']} high_unfixed={report['high_unfixed']} "
                f"medium={report['medium']}"
            )
            if args.fail_on_gate and report["gate"] != "PASS":
                print("ERROR: Dependency audit gate FAILED", file=sys.stderr)
                return 2
        elif args.command == "write-unified-sha256sums":
            sums = write_unified_sha256sums(
                args.assets_dir,
                args.tag,
                include_linux_arm64=not args.exclude_linux_arm64,
            )
            print(sums)
        elif args.command == "expected-assets":
            for name in expected_ovpt_v1_assets(
                args.tag,
                include_linux_arm64=not args.exclude_linux_arm64,
                include_sha256sums_txt=bool(args.include_sha256sums_txt),
            ):
                print(name)
        elif args.command == "audit-secrets":
            env_secrets = _collect_env_secrets()
            finding_count = 0
            for raw_path in args.paths:
                p = Path(raw_path)
                if not p.exists():
                    raise FileNotFoundError(f"audit-secrets path does not exist: {p}")
                finding_count += len(scan_path_for_secrets(p, env_secrets))
            if finding_count > 0:
                print(
                    f"SECRET_LEAK_DETECTED (fail-closed): {finding_count} finding(s) across "
                    f"{len(args.paths)} target(s); details redacted",
                    file=sys.stderr,
                )
                return 1
            print(f"SECRET_AUDIT_PASS: 0 secret leaks across {len(args.paths)} target(s)")
    except (ValueError, FileNotFoundError, NotADirectoryError, RuntimeError, json.JSONDecodeError) as err:
        print(f"ERROR: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
