#!/usr/bin/env python3
"""Canonical CVE-Watch engine (Python 3 stdlib only, identical across all 7 repos).

Driven exclusively by `.github/cve-watch.json`.
"""
from __future__ import annotations

import argparse
import base64
import dataclasses
import datetime as dt
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

# ---------------------------------------------------------------------------
# Pinned tool versions and verified SHA-256 digests (Linux x86_64)
# ---------------------------------------------------------------------------
PINNED_TOOLS: dict[str, dict[str, str]] = {
    "trivy": {
        "version": "0.77.0",
        "url": "https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_Linux-64bit.tar.gz",
        "sha256": "c9504e6ff8184b91e8e7266c84ad8538f76347f1e5488e07cb083855883cd9a6",
        "archive": "tar.gz",
        "member_basename": "trivy",
        "binary_sha256": "ced1c210b96d6c27142c6d08b2abcd5a818cc3248c9d98deb23e8f93ed39ac37",
    },
    "docker-scout": {
        "version": "1.30.0",
        "url": "https://github.com/docker/scout-cli/releases/download/v1.30.0/docker-scout_1.30.0_linux_amd64.tar.gz",
        "sha256": "bd8d24896d2aa0f9e01d25830ac53cfd416a3254f8fbfce2cb10bcd7a1afe152",
        "archive": "tar.gz",
        "member_basename": "docker-scout",
        "binary_sha256": "751570fb93dade461246701813ac6da6c04a8030786d8acbbec86c5f8aa47f97",
    },
    "cargo-deny": {
        "version": "0.22.3",
        "url": "https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-x86_64-unknown-linux-musl.tar.gz",
        "sha256": "f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c",
        "archive": "tar.gz",
        "member_basename": "cargo-deny",
        "binary_sha256": "5e7b8eeebfd444dad8e949ca7ba2148091fd56e5a7e6464dc59c76a2225f81ad",
    },
    "cargo-audit": {
        "version": "0.23.0",
        "url": "https://github.com/rustsec/rustsec/releases/download/cargo-audit/v0.23.0/cargo-audit-x86_64-unknown-linux-musl-v0.23.0.tgz",
        "sha256": "4f01c74ed84b2dffd0b1d37012a62cdf2a92c96e25bdf8eec7fcc0d4d3eb7811",
        "archive": "tar.gz",
        "member_basename": "cargo-audit",
        "binary_sha256": "ae133cc7bdfc6d61d1f9d000da3259423f1a232e6275e9ade45b4b4c67207b64",
    },
    "pnpm": {
        "version": "10.34.10",
        "url": "https://github.com/pnpm/pnpm/releases/download/v10.34.10/pnpm-linux-x64",
        "sha256": "fceb713618a4251feabbdf397d0ff941a098096f04e4f83df244d8745d74b62c",
        "archive": "raw",
        "member_basename": "pnpm",
        "binary_sha256": "fceb713618a4251feabbdf397d0ff941a098096f04e4f83df244d8745d74b62c",
    },
}

PIP_AUDIT_VERSION = "2.10.1"
ISSUE_TITLE = "[CVE-Watch] Vulnérabilités en attente d'action humaine"
PR_BRANCH = "sec/cve-watch"
PR_LABELS = ["security", "automated-cve"]
ISSUE_LABELS = ["security", "cve-watch"]

SEVERITY_ORDER = {"CRITICAL": 4, "HIGH": 3, "MEDIUM": 2, "LOW": 1, "UNKNOWN": 0}
OS_TYPES = {
    "debian", "alpine", "ubuntu", "wolfi", "redhat", "centos", "rocky",
    "alma", "amazon", "oracle", "suse", "opensuse", "photon", "cbl-mariner",
    "azurelinux", "chainguard", "distro",
}
SEMVER_TAG_RE = re.compile(r"^v([0-9]+)\.([0-9]+)\.([0-9]+)$")
CALVER_TAG_RE = re.compile(
    r"^v([0-9]{2})\.(0[1-9]|1[0-2])\.(0[1-9]|[12][0-9]|3[01])\.([0-9]+)$"
)
FORBIDDEN_STAGE_PARTS = frozenset({
    "target",
    "node_modules",
    "dist",
    "build",
    ".venv",
    "__pycache__",
    ".git",
})
SEMVER_CORE_RE = re.compile(r"^[vV=<>~^! ]*([0-9]+)(?:\.([0-9]+))?(?:\.([0-9]+))?")
EPOCH_RE = re.compile(r"^epoch=([0-9]{10,14})$")
ARG_REFRESH_RE = re.compile(r"^(ARG\s+CVE_BASE_REFRESH=)([^\s#]+)(.*)$", re.MULTILINE)
FROM_RE = re.compile(
    r"^\s*FROM\s+(?:--platform=(\S+)\s+)?(\S+?)(?:\s+AS\s+(\S+))?\s*$",
    re.IGNORECASE,
)
EXPECTED_RUNS_ON = (
    "${{ vars.CI_RELEASE_RUNS_ON && !github.event.pull_request.head.repo.fork "
    "&& fromJSON(vars.CI_RELEASE_RUNS_ON) || 'ubuntu-24.04' }}"
)
VALID_MERGE_METHODS = frozenset({"MERGE", "SQUASH", "REBASE"})
PINNED_IMAGE_RE = re.compile(r"^([^:@\s]+):([^@\s]+)@(sha256:[0-9a-f]{64})$")
SHA40_RE = re.compile(r"^[0-9a-f]{40}$")
USES_RE = re.compile(r"^\s*(?:-\s*)?uses:\s*([^\s#]+)")
RUNS_ON_RE = re.compile(r"^\s*runs-on:\s*(.+?)\s*$")
ATTESTATION_TAG_RE = re.compile(r"(^sha256-|\.(att|sig|sbom)$)")


@dataclasses.dataclass
class Finding:
    vuln_id: str
    scanner: str
    ecosystem: str  # os | rust | npm | pnpm | python | binary | library
    target: str
    package: str
    installed_version: str
    fixed_version: str
    severity: str  # CRITICAL | HIGH | MEDIUM | LOW | UNKNOWN
    title: str = ""
    url: str = ""
    category: str = ""
    notes: list[str] = dataclasses.field(default_factory=list)
    aliases: list[str] = dataclasses.field(default_factory=list)
    manual_only: bool = False
    trusted_compatible: bool = False

    def key(self) -> tuple[str, str, str, str, str]:
        return (
            self.vuln_id.strip(),
            self.ecosystem.strip().lower(),
            self.target.strip(),
            self.package.strip(),
            self.installed_version.strip(),
        )

    def to_dict(self) -> dict[str, Any]:
        return dataclasses.asdict(self)


# ---------------------------------------------------------------------------
# Version & SemVer helpers
# ---------------------------------------------------------------------------
def normalize_severity(raw: str | None) -> str:
    if not raw:
        return "UNKNOWN"
    val = str(raw).strip().upper()
    if val in SEVERITY_ORDER:
        return val
    if val == "MODERATE":
        return "MEDIUM"
    if val in ("ERROR", "CRIT"):
        return "CRITICAL"
    if val in ("WARN", "WARNING"):
        return "HIGH"
    if val in ("INFO", "NOTE", "NONE", "UNSPECIFIED"):
        return "LOW"
    return "UNKNOWN"


def parse_semver(version: str | None) -> tuple[int, int, int] | None:
    if not version:
        return None
    s = version.strip()
    if not s or s.lower() in ("*", "<0.0.0", "none", "n/a"):
        return None
    # Strip prerelease/build after extracting core numbers
    m = SEMVER_CORE_RE.match(s)
    if not m:
        return None
    major = int(m.group(1))
    minor = int(m.group(2) or 0)
    patch = int(m.group(3) or 0)
    return (major, minor, patch)


def is_semver_compatible(installed: str, fixed: str, ecosystem: str) -> bool:
    eco = ecosystem.lower()
    if eco == "os":
        return True
    cur = parse_semver(installed)
    tgt = parse_semver(fixed)
    if cur is None or tgt is None:
        return False
    if tgt < cur:
        return False
    if cur[0] == 0:
        if cur[0] != tgt[0]:
            return False
        if cur[1] == 0 and eco == "rust":
            return cur[2] == tgt[2]
        return cur[1] == tgt[1]
    return cur[0] == tgt[0]


def extract_fixed_candidates(raw_fixed: str | None) -> list[str]:
    if not raw_fixed:
        return []
    text = str(raw_fixed).strip()
    if not text or text == "<0.0.0":
        return []
    out: list[str] = []
    # Split on ',', ';', '||'
    for chunk in re.split(r"[,;]|\|\|", text):
        part = chunk.strip()
        if not part:
            continue
        # Handle comparator ranges like ">=1.2.3 <2.0.0" or "^1.2.3"
        m = re.search(r">=\s*([0-9][0-9A-Za-z._+-]*)", part)
        if m:
            out.append(m.group(1))
            continue
        m_gt = re.search(r">\s*([0-9][0-9A-Za-z._+-]*)", part)
        if m_gt and "<" not in part[:m_gt.start()]:
            out.append(m_gt.group(1))
            continue
        if part.startswith("<"):
            continue
        cleaned = re.sub(r"^[vV=^~]+", "", part.split()[0])
        if cleaned and re.match(r"^[0-9]", cleaned):
            out.append(cleaned)
    return out


def choose_fixed_version(installed: str, candidates: list[str], ecosystem: str) -> tuple[str, bool]:
    """Return (chosen_version, is_major_bump)."""
    if not candidates:
        return ("", False)
    eco = ecosystem.lower()
    if eco == "os":
        return (candidates[0], False)
    cur = parse_semver(installed)
    compat: list[tuple[tuple[int, int, int], str]] = []
    major: list[tuple[tuple[int, int, int], str]] = []
    for c in candidates:
        parsed = parse_semver(c)
        if parsed is None:
            continue
        if cur is not None and parsed < cur:
            continue
        if is_semver_compatible(installed, c, eco):
            compat.append((parsed, c))
        else:
            major.append((parsed, c))
    if compat:
        compat.sort(key=lambda x: x[0])
        return (compat[0][1], False)
    if major:
        major.sort(key=lambda x: x[0])
        return (major[0][1], True)
    # Fallback when installed is unparseable: require manual if non-empty
    return (candidates[0], cur is None and eco != "os")


def classify_finding(f: Finding) -> str:
    sev = normalize_severity(f.severity)
    f.severity = sev
    eco = f.ecosystem.lower()
    if eco == "binary":
        f.category = "manual_binary"
        return f.category
    if sev not in ("CRITICAL", "HIGH"):
        f.category = "medium_low"
        return f.category
    if not f.fixed_version:
        f.category = "unfixable_critical" if sev == "CRITICAL" else "unfixable_high"
        return f.category
    if f.manual_only:
        f.category = "manual_major"
        return f.category
    if not f.trusted_compatible and eco != "os" and not is_semver_compatible(f.installed_version, f.fixed_version, eco):
        f.category = "manual_major"
        return f.category
    if eco in ("npm", "pnpm") and "semver-major" in " ".join(f.notes).lower():
        f.category = "manual_major"
        return f.category
    f.category = "fixable_critical" if sev == "CRITICAL" else "fixable_high"
    return f.category


def is_safe_remediation_path(rel_path: str) -> bool:
    """Return True iff rel_path is a clean repo-relative file path outside build artifact trees."""
    norm = rel_path.replace("\\", "/").strip()
    if not norm or norm.startswith("/") or norm.startswith(".."):
        return False
    parts = [p for p in norm.split("/") if p]
    if not parts or ".." in parts:
        return False
    if any(p in FORBIDDEN_STAGE_PARTS for p in parts):
        return False
    return True


def _calendar_version(tag: str) -> re.Match[str] | None:
    match = CALVER_TAG_RE.fullmatch(tag)
    if match:
        try:
            dt.date(2000 + int(match[1]), int(match[2]), int(match[3]))
        except ValueError:
            return None
    return match


def compute_next_tag(tags: list[str], today_utc: dt.date | None = None) -> str:
    """Compute the next aligned CalVer vYY.MM.DD.FIX tag (release-contract.md §0).

    Returns NO_BASE_TAG when the repository has no stable base tag yet (neither CalVer nor legacy SemVer).
    Solitary pushing is disabled; aligned release trains use ovtp-ops/scripts/release/align_ovpt_release_tags.py.
    """
    d = today_utc or dt.datetime.now(dt.timezone.utc).date()
    yy, mm, dd = d.year % 100, d.month, d.day
    has_base = False
    max_fix = -1
    for raw in tags:
        t = raw.strip()
        cm = _calendar_version(t)
        if cm:
            has_base = True
            if (int(cm.group(1)), int(cm.group(2)), int(cm.group(3))) == (yy, mm, dd):
                fix = int(cm.group(4))
                if fix > max_fix:
                    max_fix = fix
            continue
        if SEMVER_TAG_RE.match(t):
            has_base = True
    if not has_base:
        return "NO_BASE_TAG"
    return f"v{yy:02d}.{mm:02d}.{dd:02d}.{max_fix + 1}"


def next_refresh_epoch(current_text: str, now: dt.datetime | None = None) -> str:
    now = now or dt.datetime.now(dt.timezone.utc)
    today_prefix = now.strftime("%Y%m%d")
    current_val = 0
    for line in current_text.splitlines():
        m = EPOCH_RE.match(line.strip())
        if m:
            current_val = int(m.group(1))
            break
    candidate = int(f"{today_prefix}01")
    if current_val >= candidate:
        return str(current_val + 1)
    return str(candidate)


def deduplicate_findings(findings: list[Finding]) -> list[Finding]:
    merged: dict[tuple[str, str, str, str, str], Finding] = {}
    alias_to_canon: dict[str, str] = {}
    known_sev: dict[str, str] = {}
    # Prefer CVE-* over GHSA-*/RUSTSEC-*/PYSEC-* as canonical grouping ID when aliased
    def _id_rank(vid: str) -> int:
        if vid.startswith("CVE-"):
            return 3
        if vid.startswith("RUSTSEC-"):
            return 2
        if vid.startswith("GHSA-"):
            return 1
        return 0

    for f in findings:
        group_ids = [vid for vid in [f.vuln_id, *f.aliases] if vid]
        if group_ids:
            best = max(group_ids, key=lambda x: (_id_rank(x), x))
            for vid in group_ids:
                prev = alias_to_canon.get(vid)
                if prev is None or _id_rank(best) > _id_rank(prev):
                    alias_to_canon[vid] = best
        s = normalize_severity(f.severity)
        if s != "UNKNOWN":
            for vid in group_ids:
                if SEVERITY_ORDER[s] > SEVERITY_ORDER.get(known_sev.get(vid, "UNKNOWN"), 0):
                    known_sev[vid] = s

    for f in findings:
        if normalize_severity(f.severity) == "UNKNOWN":
            for vid in [f.vuln_id, *f.aliases]:
                if vid in known_sev:
                    f.severity = known_sev[vid]
                    break
            else:
                if f.scanner == "pip-audit":
                    f.severity = "HIGH"
                    f.notes.append("sévérité non fournie par pip-audit (classée HIGH par défaut)")
        canon_id = alias_to_canon.get(f.vuln_id, f.vuln_id)
        k = (
            canon_id.strip(),
            f.ecosystem.strip().lower(),
            f.target.strip(),
            f.package.strip(),
            f.installed_version.strip(),
        )
        if k not in merged:
            all_aliases = [a for a in dict.fromkeys([f.vuln_id, *f.aliases]) if a != canon_id]
            merged[k] = dataclasses.replace(
                f,
                vuln_id=canon_id,
                notes=list(dict.fromkeys(f.notes)),
                aliases=all_aliases,
            )
            continue
        cur = merged[k]
        scanners = dict.fromkeys(cur.scanner.split("+") + f.scanner.split("+"))
        cur.scanner = "+".join(scanners)
        if SEVERITY_ORDER[normalize_severity(f.severity)] > SEVERITY_ORDER[normalize_severity(cur.severity)]:
            cur.severity = normalize_severity(f.severity)
        if not cur.fixed_version and f.fixed_version:
            cur.fixed_version = f.fixed_version
        if not cur.title and f.title:
            cur.title = f.title
        if not cur.url and f.url:
            cur.url = f.url
        cur.manual_only = cur.manual_only or f.manual_only
        cur.trusted_compatible = cur.trusted_compatible or f.trusted_compatible
        cur.notes = list(dict.fromkeys(cur.notes + f.notes))
        cur.aliases = [a for a in dict.fromkeys(cur.aliases + [f.vuln_id] + f.aliases) if a != cur.vuln_id]

    result = list(merged.values())
    for f in result:
        classify_finding(f)
    result.sort(
        key=lambda f: (
            -SEVERITY_ORDER.get(f.severity, 0),
            f.category,
            f.ecosystem,
            f.target,
            f.package,
            f.vuln_id,
        )
    )
    return result


# ---------------------------------------------------------------------------
# Subprocess & HTTP helpers
# ---------------------------------------------------------------------------
def run_cmd(
    cmd: list[str],
    cwd: Path | str | None = None,
    env: dict[str, str] | None = None,
    timeout: int = 900,
    input_data: str | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=str(cwd) if cwd is not None else None,
        env=env,
        input=input_data,
        text=True,
        capture_output=True,
        timeout=timeout,
        check=False,
    )


def http_json(
    url: str,
    headers: dict[str, str] | None = None,
    data: dict[str, Any] | None = None,
    timeout: int = 20,
) -> tuple[int, Any, dict[str, str]]:
    req_headers = {"User-Agent": "ovpt-cve-watch/1.0"}
    if headers:
        req_headers.update(headers)
    body = None
    if data is not None:
        body = json.dumps(data).encode("utf-8")
        req_headers.setdefault("Content-Type", "application/json")
    req = urllib.request.Request(url, data=body, headers=req_headers)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            resp_headers = {k.lower(): v for k, v in resp.headers.items()}
            try:
                return resp.status, json.loads(raw) if raw else None, resp_headers
            except json.JSONDecodeError:
                return resp.status, raw, resp_headers
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8", errors="replace") if exc.fp else ""
        return exc.code, raw, {k.lower(): v for k, v in exc.headers.items()}
    except Exception as exc:
        return 0, str(exc), {}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def ensure_pinned_tool(name: str, tools_dir: Path) -> Path:
    spec = PINNED_TOOLS[name]
    bin_dir = tools_dir / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    target = bin_dir / spec["member_basename"]
    stamp = bin_dir / f".{spec['member_basename']}.sha256"
    expected = spec["sha256"]
    expected_bin = spec["binary_sha256"]
    # CLD-065: never trust a cached stamp file alone — verify the executable's exact SHA-256 on every hit.
    if (
        not target.is_symlink()
        and target.is_file()
        and os.access(target, os.X_OK)
        and sha256_file(target) == expected_bin
    ):
        if not stamp.is_file() or stamp.read_text().strip() != expected:
            stamp.write_text(expected + "\n")
        return target

    with tempfile.TemporaryDirectory(prefix=f"cve-dl-{name}-", dir=str(tools_dir)) as td:
        archive_path = Path(td) / "download"
        proc = run_cmd(
            ["curl", "-fsSL", "--proto", "=https", "--tlsv1.2", "--retry", "3", "-o", str(archive_path), spec["url"]],
            timeout=180,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"download failed for {name}: {proc.stderr.strip()[:300]}")
        actual = sha256_file(archive_path)
        if actual != expected:
            raise RuntimeError(f"SHA-256 mismatch for {name}: expected {expected}, got {actual}")

        tmp_target = Path(td) / f"{spec['member_basename']}.tmp"
        if spec["archive"] == "raw":
            shutil.copy2(archive_path, tmp_target)
        elif spec["archive"] == "tar.gz":
            extracted = False
            with tarfile.open(archive_path, "r:gz") as tf:
                for member in tf.getmembers():
                    if not member.isfile():
                        continue
                    norm = os.path.normpath(member.name)
                    if norm.startswith("..") or os.path.isabs(norm):
                        continue
                    if os.path.basename(norm) == spec["member_basename"]:
                        src = tf.extractfile(member)
                        if src is None:
                            continue
                        with src, tmp_target.open("wb") as dst:
                            shutil.copyfileobj(src, dst)
                        extracted = True
                        break
            if not extracted:
                raise RuntimeError(f"binary {spec['member_basename']} not found in {name} archive")
        else:
            raise RuntimeError(f"unsupported archive type {spec['archive']}")
        actual_bin = sha256_file(tmp_target)
        if actual_bin != expected_bin:
            raise RuntimeError(
                f"CLD-065 binary SHA-256 mismatch for {name}: expected {expected_bin}, got {actual_bin}"
            )
        tmp_target.chmod(tmp_target.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        os.replace(tmp_target, target)

    stamp.write_text(expected + "\n")
    return target


def ensure_pip_audit(tools_dir: Path) -> Path:
    venv_dir = tools_dir / "pip-audit-venv"
    exe = venv_dir / "bin" / "pip-audit"
    stamp = venv_dir / ".version"
    if exe.is_file() and stamp.is_file() and stamp.read_text().strip() == PIP_AUDIT_VERSION:
        return exe
    if venv_dir.exists():
        shutil.rmtree(venv_dir)
    proc = run_cmd([sys.executable, "-m", "venv", str(venv_dir)], timeout=120)
    if proc.returncode != 0:
        raise RuntimeError(f"venv creation failed: {proc.stderr.strip()[:200]}")
    pip_exe = venv_dir / "bin" / "python"
    proc = run_cmd(
        [str(pip_exe), "-m", "pip", "install", "--quiet", "--no-cache-dir", f"pip-audit=={PIP_AUDIT_VERSION}"],
        timeout=300,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"pip-audit install failed: {proc.stderr.strip()[:300]}")
    stamp.write_text(PIP_AUDIT_VERSION + "\n")
    return exe


# ---------------------------------------------------------------------------
# Output parsers (pure functions — heavily unit-tested with fixtures)
# ---------------------------------------------------------------------------
def parse_trivy_json(data: dict[str, Any], target_label: str, scanner_name: str, manual_os: bool = False) -> list[Finding]:
    findings: list[Finding] = []
    if not isinstance(data, dict):
        return findings
    for result in data.get("Results") or []:
        if not isinstance(result, dict):
            continue
        r_class = str(result.get("Class") or "").lower()
        r_type = str(result.get("Type") or "").lower()
        r_target = str(result.get("Target") or target_label)
        if r_class == "os-pkgs" or r_type in OS_TYPES:
            eco = "os"
        elif r_type == "cargo":
            eco = "rust"
        elif r_type == "npm":
            eco = "npm"
        elif r_type == "pnpm":
            eco = "pnpm"
        elif r_type in ("pip", "poetry", "pipenv", "python-pkg", "uv"):
            eco = "python"
        else:
            eco = "library"

        for vuln in result.get("Vulnerabilities") or []:
            if not isinstance(vuln, dict):
                continue
            vid = str(vuln.get("VulnerabilityID") or "").strip()
            pkg = str(vuln.get("PkgName") or "").strip()
            if not vid or not pkg:
                continue
            installed = str(vuln.get("InstalledVersion") or "").strip()
            raw_fixed = vuln.get("FixedVersion")
            candidates = extract_fixed_candidates(raw_fixed)
            chosen, is_major = choose_fixed_version(installed, candidates, eco)
            notes: list[str] = []
            if is_major and chosen:
                notes.append(f"saut majeur requis ({installed} -> {chosen})")
            if r_target and r_target != target_label:
                notes.append(f"source: {r_target}")
            findings.append(
                Finding(
                    vuln_id=vid,
                    scanner=scanner_name,
                    ecosystem=eco,
                    target=target_label if scanner_name == "trivy-image" else r_target,
                    package=pkg,
                    installed_version=installed,
                    fixed_version=chosen,
                    severity=normalize_severity(vuln.get("Severity")),
                    title=str(vuln.get("Title") or "").strip()[:200],
                    url=str(vuln.get("PrimaryURL") or "").strip(),
                    notes=notes,
                    manual_only=(manual_os and eco == "os"),
                )
            )
    return findings


def parse_scout_sarif(data: dict[str, Any], target_label: str, manual_os: bool = False) -> list[Finding]:
    findings: list[Finding] = []
    if not isinstance(data, dict):
        return findings
    for run in data.get("runs") or []:
        if not isinstance(run, dict):
            continue
        rules: dict[str, dict[str, Any]] = {}
        driver = (run.get("tool") or {}).get("driver") or {}
        for rule in driver.get("rules") or []:
            if isinstance(rule, dict) and rule.get("id"):
                rules[str(rule["id"])] = rule
        for res in run.get("results") or []:
            if not isinstance(res, dict):
                continue
            rid = str(res.get("ruleId") or "").strip()
            if not rid:
                continue
            rule = rules.get(rid, {})
            r_props = rule.get("properties") or {}
            res_props = res.get("properties") or {}
            sev_raw = (
                res_props.get("severity")
                or r_props.get("cvssV3_severity")
                or r_props.get("security-severity")
                or res.get("level")
            )
            if isinstance(sev_raw, (int, float)) or (isinstance(sev_raw, str) and re.match(r"^[0-9]+(\.[0-9]+)?$", sev_raw)):
                score = float(sev_raw)
                sev = "CRITICAL" if score >= 9.0 else "HIGH" if score >= 7.0 else "MEDIUM" if score >= 4.0 else "LOW"
            else:
                sev = normalize_severity(str(sev_raw) if sev_raw is not None else None)
            msg = str((res.get("message") or {}).get("text") or "")
            pkg = str(res_props.get("package") or r_props.get("affected_package") or "").strip()
            installed = str(res_props.get("version") or r_props.get("affected_version") or "").strip()
            fixed_raw = str(res_props.get("fixedVersion") or r_props.get("fixed_version") or "").strip()
            purl = str(res_props.get("purl") or r_props.get("purls", [""])[0] if isinstance(r_props.get("purls"), list) and r_props.get("purls") else r_props.get("purl") or "")
            if not pkg and purl.startswith("pkg:"):
                no_q = purl.split("?", 1)[0]
                if "@" in no_q:
                    lhs, rhs = no_q.rsplit("@", 1)
                    pkg = urllib.parse.unquote(lhs.rsplit("/", 1)[-1])
                    installed = installed or urllib.parse.unquote(rhs)
            if not fixed_raw:
                m_fix = re.search(r"Fixed version\s*:\s*([^\s\n]+)", msg, re.IGNORECASE)
                if m_fix and m_fix.group(1).lower() not in ("not", "none", "n/a", "fixed"):
                    fixed_raw = m_fix.group(1)
            eco = "os" if purl.startswith(("pkg:deb/", "pkg:apk/", "pkg:rpm/")) else (
                "rust" if purl.startswith("pkg:cargo/") else
                "npm" if purl.startswith("pkg:npm/") else
                "python" if purl.startswith("pkg:pypi/") else
                "library"
            )
            chosen, _ = choose_fixed_version(installed, extract_fixed_candidates(fixed_raw), eco)
            if not pkg:
                pkg = "unknown"
            findings.append(
                Finding(
                    vuln_id=rid,
                    scanner="docker-scout",
                    ecosystem=eco,
                    target=target_label,
                    package=pkg,
                    installed_version=installed,
                    fixed_version=chosen,
                    severity=sev,
                    title=str((rule.get("shortDescription") or {}).get("text") or "").strip()[:200],
                    url=str(rule.get("helpUri") or "").strip(),
                    manual_only=(manual_os and eco == "os"),
                )
            )
    return findings


def parse_cargo_deny_ndjson(output: str, lockfile: str) -> list[Finding]:
    findings: list[Finding] = []
    for line in output.splitlines():
        line = line.strip()
        if not line or not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if obj.get("type") != "diagnostic":
            continue
        fields = obj.get("fields") or {}
        advisory = fields.get("advisory")
        if not isinstance(advisory, dict):
            continue
        code = str(fields.get("code") or "")
        if code and code not in ("vulnerability", "A001", "unsound", "A003", "yanked", "A002"):
            # Only treat real vulnerabilities/unsound as CVEs; skip unmaintained notices
            if "vuln" not in code.lower():
                continue
        if str(fields.get("severity") or "").lower() not in ("error", "warning"):
            continue
        vid = str(advisory.get("id") or "").strip()
        pkg = str(advisory.get("package") or "").strip()
        if not vid or not pkg:
            continue
        installed = ""
        for g in fields.get("graphs") or []:
            if isinstance(g, dict) and g.get("Krate", {}).get("name") == pkg:
                installed = str(g["Krate"].get("version") or "")
                break
            if isinstance(g, dict) and g.get("name") == pkg:
                installed = str(g.get("version") or "")
                break
        if not installed:
            for lbl in fields.get("labels") or []:
                m = re.search(rf"{re.escape(pkg)}\s+([0-9]+\.[0-9]+\.[0-9][^\s]*)", str(lbl.get("message") or ""))
                if m:
                    installed = m.group(1)
                    break
        patched = (advisory.get("versions") or {}).get("patched") or fields.get("versions", {}).get("patched") or []
        cands: list[str] = []
        for p in patched:
            cands.extend(extract_fixed_candidates(str(p)))
        chosen, _ = choose_fixed_version(installed, cands, "rust")
        cvss = advisory.get("cvss")
        sev = _cvss_or_default(cvss, "CRITICAL" if fields.get("severity") == "error" and "critical" in str(advisory.get("title", "")).lower() else "HIGH")
        aliases = [str(a) for a in (advisory.get("aliases") or [])]
        findings.append(
            Finding(
                vuln_id=vid,
                scanner="cargo-deny",
                ecosystem="rust",
                target=lockfile,
                package=pkg,
                installed_version=installed,
                fixed_version=chosen,
                severity=sev,
                title=str(advisory.get("title") or "").strip()[:200],
                url=str(advisory.get("url") or f"https://rustsec.org/advisories/{vid}.html"),
                aliases=aliases,
            )
        )
    return findings


def _cvss_or_default(cvss: Any, default: str) -> str:
    if isinstance(cvss, (int, float)):
        return "CRITICAL" if cvss >= 9.0 else "HIGH" if cvss >= 7.0 else "MEDIUM" if cvss >= 4.0 else "LOW"
    if isinstance(cvss, str):
        m = re.match(r"^\s*([0-9]+(?:\.[0-9]+)?)\s*$", cvss)
        if m:
            score = float(m.group(1))
            return "CRITICAL" if score >= 9.0 else "HIGH" if score >= 7.0 else "MEDIUM" if score >= 4.0 else "LOW"
    return default


def parse_cargo_audit_json(data: dict[str, Any], lockfile: str) -> list[Finding]:
    findings: list[Finding] = []
    if not isinstance(data, dict):
        return findings
    vulns = (data.get("vulnerabilities") or {}).get("list") or []
    for item in vulns:
        if not isinstance(item, dict):
            continue
        adv = item.get("advisory") or {}
        pkg_info = item.get("package") or {}
        vid = str(adv.get("id") or "").strip()
        pkg = str(pkg_info.get("name") or adv.get("package") or "").strip()
        if not vid or not pkg:
            continue
        installed = str(pkg_info.get("version") or "").strip()
        patched = (item.get("versions") or {}).get("patched") or []
        cands: list[str] = []
        for p in patched:
            cands.extend(extract_fixed_candidates(str(p)))
        chosen, _ = choose_fixed_version(installed, cands, "rust")
        findings.append(
            Finding(
                vuln_id=vid,
                scanner="cargo-audit",
                ecosystem="rust",
                target=lockfile,
                package=pkg,
                installed_version=installed,
                fixed_version=chosen,
                severity=_cvss_or_default(adv.get("cvss"), "HIGH"),
                title=str(adv.get("title") or "").strip()[:200],
                url=str(adv.get("url") or f"https://rustsec.org/advisories/{vid}.html"),
                aliases=[str(a) for a in (adv.get("aliases") or [])],
            )
        )
    return findings


def parse_deny_toml_ignores(deny_path: Path | None) -> set[str]:
    if deny_path is None or not deny_path.is_file():
        return set()
    text = deny_path.read_text(errors="replace")
    ignored: set[str] = set()
    in_advisories = False
    in_ignore = False
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if line.startswith("["):
            in_advisories = line == "[advisories]"
            in_ignore = False
            continue
        if not in_advisories:
            continue
        if re.match(r"^ignore\s*=\s*\[", line):
            in_ignore = True
        if in_ignore:
            for m in re.finditer(r'"((?:RUSTSEC|CVE|GHSA)-[0-9A-Za-z-]+)"', line):
                ignored.add(m.group(1))
            if "]" in line:
                in_ignore = False
    return ignored


def parse_npm_audit_json(data: dict[str, Any], lockfile: str) -> list[Finding]:
    findings: list[Finding] = []
    if not isinstance(data, dict):
        return findings
    vulns = data.get("vulnerabilities")
    if not isinstance(vulns, dict):
        return findings
    for pkg, info in vulns.items():
        if not isinstance(info, dict):
            continue
        fix_avail = info.get("fixAvailable")
        fix_ver = ""
        is_major = False
        notes: list[str] = []
        if isinstance(fix_avail, dict):
            fix_ver = str(fix_avail.get("version") or "").strip()
            is_major = bool(fix_avail.get("isSemVerMajor"))
            if is_major:
                notes.append("fixAvailable: semver-major")
        elif fix_avail is True:
            # Transitive or minor fix supported by npm audit fix
            fix_ver = "audit-fix"
        via = info.get("via") or []
        dict_vias = [v for v in via if isinstance(v, dict)]
        if not dict_vias:
            continue
        installed = str(info.get("range") or "").strip()
        for v in dict_vias:
            url = str(v.get("url") or "").strip()
            vid = ""
            m = re.search(r"(GHSA-[0-9a-zA-Z-]+|CVE-[0-9-]+)", url)
            if m:
                vid = m.group(1)
            elif v.get("source"):
                vid = f"NPM-{v['source']}"
            else:
                vid = f"NPM-{pkg}"
            sev = normalize_severity(v.get("severity") or info.get("severity"))
            # Use clean version string when fixAvailable was True
            chosen = fix_ver
            if chosen == "audit-fix":
                chosen = "semver-patch"
            findings.append(
                Finding(
                    vuln_id=vid,
                    scanner="npm-audit",
                    ecosystem="npm",
                    target=lockfile,
                    package=str(v.get("name") or pkg),
                    installed_version=installed,
                    fixed_version=chosen,
                    severity=sev,
                    title=str(v.get("title") or "").strip()[:200],
                    url=url,
                    notes=list(notes),
                    manual_only=is_major,
                    trusted_compatible=bool(chosen and not is_major),
                )
            )
    return findings


def parse_pnpm_audit_json(data: dict[str, Any], lockfile: str) -> list[Finding]:
    findings: list[Finding] = []
    if not isinstance(data, dict):
        return findings
    advisories = data.get("advisories")
    if not isinstance(advisories, dict):
        return findings
    for adv_id, adv in advisories.items():
        if not isinstance(adv, dict):
            continue
        pkg = str(adv.get("module_name") or "").strip()
        if not pkg:
            continue
        cves = [str(c) for c in (adv.get("cves") or []) if c]
        ghsa = str(adv.get("github_advisory_id") or "").strip()
        vid = cves[0] if cves else (ghsa or f"PNPM-{adv_id}")
        aliases = [a for a in ([ghsa] + cves) if a and a != vid]
        versions = sorted({str(f.get("version") or "") for f in (adv.get("findings") or []) if isinstance(f, dict) and f.get("version")})
        installed = versions[0] if versions else ""
        cands = extract_fixed_candidates(adv.get("patched_versions"))
        chosen, is_major = choose_fixed_version(installed, cands, "pnpm")
        notes = [f"saut majeur requis ({installed} -> {chosen})"] if is_major and chosen else []
        findings.append(
            Finding(
                vuln_id=vid,
                scanner="pnpm-audit",
                ecosystem="pnpm",
                target=lockfile,
                package=pkg,
                installed_version=installed,
                fixed_version=chosen,
                severity=normalize_severity(adv.get("severity")),
                title=str(adv.get("title") or "").strip()[:200],
                url=str(adv.get("url") or "").strip(),
                notes=notes,
                aliases=aliases,
                manual_only=is_major,
            )
        )
    return findings


def parse_pip_audit_json(data: dict[str, Any] | list[Any], req_path: str, hashed: bool = False) -> list[Finding]:
    findings: list[Finding] = []
    deps = data.get("dependencies") if isinstance(data, dict) else (data if isinstance(data, list) else [])
    if not isinstance(deps, list):
        return findings
    for dep in deps:
        if not isinstance(dep, dict):
            continue
        pkg = str(dep.get("name") or "").strip()
        installed = str(dep.get("version") or "").strip()
        for vuln in dep.get("vulns") or []:
            if not isinstance(vuln, dict):
                continue
            vid = str(vuln.get("id") or "").strip()
            if not vid or not pkg:
                continue
            cands: list[str] = []
            for fv in vuln.get("fix_versions") or []:
                cands.extend(extract_fixed_candidates(str(fv)))
            chosen, is_major = choose_fixed_version(installed, cands, "python")
            notes: list[str] = []
            if hashed:
                notes.append("fichier verrouillé --hash=sha256: (mise à jour manuelle des hashes requise)")
            if is_major and chosen:
                notes.append(f"saut majeur requis ({installed} -> {chosen})")
            findings.append(
                Finding(
                    vuln_id=vid,
                    scanner="pip-audit",
                    ecosystem="python",
                    target=req_path,
                    package=pkg,
                    installed_version=installed,
                    fixed_version=chosen,
                    severity=normalize_severity(vuln.get("severity")),
                    title=str(vuln.get("description") or "").splitlines()[0][:200] if vuln.get("description") else "",
                    url=f"https://osv.dev/vulnerability/{vid}",
                    notes=notes,
                    aliases=[str(a) for a in (vuln.get("aliases") or [])],
                    manual_only=(hashed or is_major),
                )
            )
    return findings


# ---------------------------------------------------------------------------
# Dockerfile & Registry helpers
# ---------------------------------------------------------------------------
def parse_final_base_image(dockerfile: Path, target_stage: str | None = None) -> str | None:
    if not dockerfile.is_file():
        return None
    stages: dict[str, str] = {}
    order: list[str] = []
    global_args: dict[str, str] = {}
    seen_from = False
    for raw in dockerfile.read_text(errors="replace").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if not seen_from and line.upper().startswith("ARG "):
            spec = line[4:].strip()
            if "=" in spec:
                k, v = spec.split("=", 1)
                global_args[k.strip()] = v.strip().strip('"').strip("'")
            continue
        m = FROM_RE.match(line)
        if not m:
            continue
        seen_from = True
        img = m.group(2).strip()
        for k, v in global_args.items():
            img = img.replace(f"${{{k}}}", v).replace(f"${k}", v)
        alias = (m.group(3) or "").strip()
        stages[alias.lower() if alias else f"__stage_{len(order)}"] = img
        order.append(alias.lower() if alias else f"__stage_{len(order)}")
    if not order:
        return None
    cur = target_stage.lower() if target_stage and target_stage.lower() in stages else order[-1]
    visited: set[str] = set()
    while cur in stages and cur not in visited:
        visited.add(cur)
        ref = stages[cur]
        if ref.lower() in stages:
            cur = ref.lower()
            continue
        return ref
    return None


def dockerhub_auth_header(username: str, token: str) -> str | None:
    """Authenticate to Docker Hub API v2 (supports both OAT dckr_oat_* and PAT)."""
    if not username or not token:
        return None
    if token.startswith("dckr_oat_"):
        status, body, _ = http_json(
            "https://hub.docker.com/v2/auth/token",
            data={"identifier": username, "secret": token},
            timeout=15,
        )
        if status == 200 and isinstance(body, dict) and body.get("access_token"):
            return f"Bearer {body['access_token']}"
    status, body, _ = http_json(
        "https://hub.docker.com/v2/users/login",
        data={"username": username, "password": token},
        timeout=15,
    )
    if status == 200 and isinstance(body, dict) and body.get("token"):
        return f"JWT {body['token']}"
    if not token.startswith("dckr_oat_"):
        status, body, _ = http_json(
            "https://hub.docker.com/v2/auth/token",
            data={"identifier": username, "secret": token},
            timeout=15,
        )
        if status == 200 and isinstance(body, dict) and body.get("access_token"):
            return f"Bearer {body['access_token']}"
    return None


def select_best_tag(tags: list[str], prefixes: list[str]) -> str | None:
    clean = [t for t in tags if t and not ATTESTATION_TAG_RE.search(t)]
    clean = [t for t in clean if not CALVER_TAG_RE.fullmatch(t) or _calendar_version(t)]
    if not clean:
        return None
    for pref in prefixes:
        if pref == "v":
            calver_tags = [t for t in clean if CALVER_TAG_RE.match(t)]
            if calver_tags:
                calver_tags.sort(
                    key=lambda t: tuple(int(x) for x in t[1:].split(".")),
                    reverse=True,
                )
                return calver_tags[0]
            semver_tags = [t for t in clean if SEMVER_TAG_RE.match(t)]
            if semver_tags:
                semver_tags.sort(key=lambda t: tuple(int(x) for x in t[1:].split(".")), reverse=True)
                return semver_tags[0]
        else:
            for t in clean:
                if t.startswith(pref):
                    return t
    return clean[0]


_OCI_REPO_PATH_RE = re.compile(r"^[a-z0-9]+(?:[._-][a-z0-9]+)*(?:/[a-z0-9]+(?:[._-][a-z0-9]+)*)*$")


def _parse_registry_host_and_repo(base_ref: str) -> tuple[str, str] | None:
    """Parse an OCI image base_ref and return (registry_hostname, repo_path) for allowlisted hosts."""
    if not base_ref or "://" in base_ref or "@" in base_ref or "\\" in base_ref:
        return None
    parsed = urllib.parse.urlparse(f"https://{base_ref}")
    if parsed.username or parsed.password or parsed.port is not None or parsed.query or parsed.fragment:
        return None
    host = (parsed.hostname or "").lower()
    if host not in ("docker.io", "ghcr.io"):
        return None
    repo_path = parsed.path.lstrip("/")
    if not repo_path or ".." in repo_path.split("/") or not _OCI_REPO_PATH_RE.fullmatch(repo_path):
        return None
    return host, repo_path


def resolve_registry_ref(
    base_ref: str,
    prefixes: list[str],
    dh_jwt: str | None,
    github_token: str | None,
    short_sha: str | None = None,
) -> str | None:
    if not base_ref:
        return None
    if "@sha256:" in base_ref:
        return base_ref
    last_part = base_ref.rsplit("/", 1)[-1]
    if ":" in last_part:
        if not base_ref.endswith(":auto"):
            return base_ref
        base_ref = base_ref[: -len(":auto")]

    parsed_reg = _parse_registry_host_and_repo(base_ref)
    if parsed_reg is None:
        return None
    registry_host, repo_path = parsed_reg

    if registry_host == "docker.io":
        if "/" not in repo_path:
            repo_path = f"library/{repo_path}"
        url = f"https://hub.docker.com/v2/repositories/{repo_path}/tags?page_size=40&ordering=last_updated"
        attempts: list[dict[str, str]] = []
        if dh_jwt:
            attempts.append({"Authorization": dh_jwt})
        attempts.append({})
        for hdrs in attempts:
            status, body, _ = http_json(url, headers=hdrs, timeout=20)
            if status == 200 and isinstance(body, dict):
                names = [str(r.get("name") or "") for r in (body.get("results") or []) if isinstance(r, dict)]
                chosen = select_best_tag(names, prefixes)
                if chosen:
                    return f"docker.io/{repo_path}:{chosen}"
                return None
        return None

    if registry_host == "ghcr.io":
        tok_url = f"https://ghcr.io/token?service=ghcr.io&scope=repository:{repo_path}:pull"
        hdrs: dict[str, str] = {}
        if github_token:
            creds = base64.b64encode(f"x-access-token:{github_token}".encode()).decode()
            hdrs["Authorization"] = f"Basic {creds}"
        status, body, _ = http_json(tok_url, headers=hdrs, timeout=15)
        if status != 200 and hdrs:
            status, body, _ = http_json(tok_url, timeout=15)
        if status != 200 or not isinstance(body, dict) or not body.get("token"):
            return None
        bearer = str(body["token"])
        status, tags_body, _ = http_json(
            f"https://ghcr.io/v2/{repo_path}/tags/list?n=100",
            headers={"Authorization": f"Bearer {bearer}"},
            timeout=20,
        )
        if status == 200 and isinstance(tags_body, dict):
            names = list(reversed([str(t) for t in (tags_body.get("tags") or [])]))
            if short_sha:
                for p in prefixes:
                    cand = f"{p}{short_sha}"
                    if cand in names:
                        return f"ghcr.io/{repo_path}:{cand}"
            chosen = select_best_tag(names, prefixes)
            if chosen:
                return f"ghcr.io/{repo_path}:{chosen}"
        return None

    return base_ref


def fetch_remote_digest(image_no_digest: str) -> str | None:
    """Resolve current OCI manifest/index digest for a public <image>:<tag> reference."""
    if ":" not in image_no_digest.rsplit("/", 1)[-1]:
        return None
    name, tag = image_no_digest.rsplit(":", 1)
    parts = name.split("/", 1)
    if len(parts) == 1 or ("." not in parts[0] and ":" not in parts[0]):
        registry = "registry-1.docker.io"
        repo = name if "/" in name else f"library/{name}"
    elif parts[0] == "docker.io":
        registry = "registry-1.docker.io"
        repo = parts[1] if "/" in parts[1] else f"library/{parts[1]}"
    else:
        registry = parts[0]
        repo = parts[1]

    headers = {
        "Accept": ", ".join([
            "application/vnd.oci.image.index.v1+json",
            "application/vnd.docker.distribution.manifest.list.v2+json",
            "application/vnd.oci.image.manifest.v1+json",
            "application/vnd.docker.distribution.manifest.v2+json",
        ])
    }
    if registry == "registry-1.docker.io":
        st, body, _ = http_json(
            f"https://auth.docker.io/token?service=registry.docker.io&scope=repository:{repo}:pull",
            timeout=15,
        )
        if st != 200 or not isinstance(body, dict) or not body.get("token"):
            return None
        headers["Authorization"] = f"Bearer {body['token']}"
    elif registry == "ghcr.io":
        st, body, _ = http_json(
            f"https://ghcr.io/token?service=ghcr.io&scope=repository:{repo}:pull",
            timeout=15,
        )
        if st == 200 and isinstance(body, dict) and body.get("token"):
            headers["Authorization"] = f"Bearer {body['token']}"

    url = f"https://{registry}/v2/{repo}/manifests/{tag}"
    req = urllib.request.Request(url, headers=headers, method="HEAD")
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            digest = resp.headers.get("Docker-Content-Digest", "").strip()
            if re.match(r"^sha256:[0-9a-f]{64}$", digest):
                return digest
    except Exception:
        return None
    return None


def refresh_dockerfile_base_digests(dockerfile: Path, digest_resolver=fetch_remote_digest) -> list[str]:
    """Update FROM <image>:<tag>@sha256:<old> to latest digest of the same <tag>."""
    if not dockerfile.is_file():
        return []
    lines = dockerfile.read_text(errors="replace").splitlines(keepends=True)
    changes: list[str] = []
    new_lines: list[str] = []
    for ln in lines:
        m = FROM_RE.match(ln.strip())
        if m:
            ref = m.group(2)
            pm = PINNED_IMAGE_RE.match(ref)
            if pm:
                img, tag, old_digest = pm.group(1), pm.group(2), pm.group(3)
                new_digest = digest_resolver(f"{img}:{tag}")
                if new_digest and new_digest != old_digest:
                    ln = ln.replace(old_digest, new_digest, 1)
                    changes.append(f"{dockerfile.name}: {img}:{tag} {old_digest[:19]}.. -> {new_digest[:19]}..")
        new_lines.append(ln)
    if changes:
        dockerfile.write_text("".join(new_lines))
    return changes


def bump_dockerfile_refresh_arg(dockerfile: Path, new_epoch: str) -> bool:
    if not dockerfile.is_file():
        return False
    text = dockerfile.read_text(errors="replace")
    updated, count = ARG_REFRESH_RE.subn(rf"\g<1>{new_epoch}\g<3>", text)
    if count > 0 and updated != text:
        dockerfile.write_text(updated)
        return True
    return False


# ---------------------------------------------------------------------------
# Pinned binaries verification
# ---------------------------------------------------------------------------
def check_pinned_binaries(
    entries: list[dict[str, Any]],
    repo_root: Path,
    github_token: str | None,
) -> tuple[list[Finding], list[dict[str, Any]]]:
    findings: list[Finding] = []
    checks: list[dict[str, Any]] = []
    release_cache: dict[tuple[str, str, int | None], str | None] = {}
    hdrs: dict[str, str] = {"Accept": "application/vnd.github+json"}
    if github_token:
        hdrs["Authorization"] = f"Bearer {github_token}"

    for entry in entries:
        name = str(entry.get("name") or "").strip()
        version = str(entry.get("version") or "").strip()
        rel_file = str(entry.get("file") or "").strip()
        source_repo = str(entry.get("source_repo") or "").strip()
        tag_prefix = str(entry.get("tag_prefix") or "").strip()
        raw_major = entry.get("major_version")
        major_version: int | None = (
            raw_major if isinstance(raw_major, int) and not isinstance(raw_major, bool) and raw_major >= 0 else None
        )
        file_path = repo_root / rel_file
        in_file = False
        if file_path.is_file():
            content = file_path.read_text(errors="replace")
            in_file = (version in content) or (version.lstrip("v") in content)

        cache_key = (source_repo, tag_prefix, major_version)
        if cache_key not in release_cache:
            latest = None
            if tag_prefix or major_version is not None:
                per_page = 100 if major_version is not None else 30
                st, body, _ = http_json(
                    f"https://api.github.com/repos/{source_repo}/releases?per_page={per_page}",
                    headers=hdrs,
                )
                if st == 200 and isinstance(body, list):
                    best_sv: tuple[int, int, int] | None = None
                    for rel in body:
                        if not isinstance(rel, dict) or rel.get("prerelease") or rel.get("draft"):
                            continue
                        tn = str(rel.get("tag_name") or "")
                        if tag_prefix:
                            if not tn.startswith(tag_prefix):
                                continue
                            candidate = tn[len(tag_prefix):]
                        else:
                            candidate = tn
                        if major_version is not None:
                            cand_sv = parse_semver(candidate)
                            if cand_sv is None or cand_sv[0] != major_version:
                                continue
                            if best_sv is None or cand_sv > best_sv:
                                best_sv = cand_sv
                                latest = candidate
                        else:
                            latest = candidate
                            break
            else:
                st, body, _ = http_json(f"https://api.github.com/repos/{source_repo}/releases/latest", headers=hdrs)
                if st == 200 and isinstance(body, dict) and body.get("tag_name"):
                    latest = str(body["tag_name"])
            release_cache[cache_key] = latest
        latest = release_cache[cache_key]

        cur_sv = parse_semver(version)
        lat_sv = parse_semver(latest)
        status = "up-to-date"
        if latest is None:
            status = "lookup-skipped"
        elif cur_sv and lat_sv and lat_sv > cur_sv:
            status = "outdated"
            findings.append(
                Finding(
                    vuln_id=f"BIN-DRIFT-{name.upper()}",
                    scanner="pinned-binaries",
                    ecosystem="binary",
                    target=rel_file,
                    package=name,
                    installed_version=version,
                    fixed_version=latest,
                    severity="HIGH" if lat_sv[0] > cur_sv[0] or (lat_sv[1] - cur_sv[1]) >= 2 else "MEDIUM",
                    title=f"Binaire épinglé {name} en retard ({version} -> {latest})",
                    url=f"https://github.com/{source_repo}/releases",
                    notes=["vérifier changelog, CVE et SHA-256 avant mise à jour"],
                    manual_only=True,
                )
            )
        if not in_file:
            status = f"{status} (version absente de {rel_file})"
        checks.append(
            {
                "name": name,
                "version": version,
                "latest": latest or "n/a",
                "file": rel_file,
                "source_repo": source_repo,
                "present_in_file": in_file,
                "status": status,
            }
        )
    return findings, checks


# ---------------------------------------------------------------------------
# Full scan orchestration
# ---------------------------------------------------------------------------
def is_private_dolicorp_ref(ref: str) -> bool:
    return ref.startswith("docker.io/dolicorp/") or ref.startswith("dolicorp/")


def scan_repository(
    config: dict[str, Any],
    repo_root: Path,
    tools_dir: Path,
    out_dir: Path,
    force_rebuild: bool = False,
    local_image_overrides: dict[str, str] | None = None,
    ephemeral_log: Path | None = None,
    only_images: set[str] | None = None,
    only_ecosystems: set[str] | None = None,
) -> tuple[list[Finding], dict[str, str], list[dict[str, Any]], list[dict[str, Any]]]:
    findings: list[Finding] = []
    scanners_status: dict[str, str] = {}
    images_scanned: list[dict[str, Any]] = []
    pinned_checks: list[dict[str, Any]] = []

    trivy_cache = tools_dir.parent / "trivy-cache"
    trivy_cache.mkdir(parents=True, exist_ok=True)
    raw_dir = out_dir / "cve-raw"
    raw_dir.mkdir(parents=True, exist_ok=True)

    dh_user = os.environ.get("DOCKERHUB_USERNAME", "").strip()
    dh_token = os.environ.get("DOCKERHUB_TOKEN", "").strip()
    scout_user = os.environ.get("DOCKER_SCOUT_HUB_USER", "").strip() or dh_user
    scout_token = os.environ.get("DOCKER_SCOUT_HUB_PASSWORD", "").strip() or dh_token
    gh_token = os.environ.get("GITHUB_TOKEN", "").strip()
    short_sha_proc = run_cmd(["git", "rev-parse", "--short=8", "HEAD"], cwd=repo_root, timeout=15)
    short_sha = short_sha_proc.stdout.strip() if short_sha_proc.returncode == 0 else None

    trivy_bin: Path | None = None
    try:
        trivy_bin = ensure_pinned_tool("trivy", tools_dir)
        scanners_status["trivy"] = f"active (v{PINNED_TOOLS['trivy']['version']})"
    except Exception as exc:
        scanners_status["trivy"] = f"error ({exc})"

    trivy_db_warm = False

    # 1. Container images
    images_cfg = config.get("images") or []
    if images_cfg and (only_ecosystems is None or "os" in only_ecosystems):
        scout_bin: Path | None = None
        scout_cfg_dir: Path | None = None
        if scout_user and scout_token and shutil.which("docker"):
            try:
                scout_bin = ensure_pinned_tool("docker-scout", tools_dir)
                scout_cfg_dir = out_dir / "cve-scout-cfg"
                if scout_cfg_dir.exists():
                    shutil.rmtree(scout_cfg_dir)
                scout_cfg_dir.mkdir(mode=0o700, parents=True)
                plugins_dir = scout_cfg_dir / "cli-plugins"
                plugins_dir.mkdir(mode=0o700)
                os.symlink(scout_bin, plugins_dir / "docker-scout")
                scanners_status["docker-scout"] = f"active (v{PINNED_TOOLS['docker-scout']['version']})"
            except Exception as exc:
                scanners_status["docker-scout"] = f"error ({exc}), trivy: {scanners_status.get('trivy', 'unknown')}"
        elif not shutil.which("docker") and scout_user and scout_token:
            scanners_status["docker-scout"] = f"skipped (docker absent), trivy: {scanners_status.get('trivy', 'unknown')}"
        else:
            scanners_status["docker-scout"] = f"skipped (no credentials), trivy: {scanners_status.get('trivy', 'unknown')}"

        dh_jwt = dockerhub_auth_header(dh_user, dh_token) if (dh_user and dh_token) else None
        ref_cache: dict[tuple[str, str], list[Finding]] = {}
        local_overrides = dict(local_image_overrides or {})
        scout_errors = 0
        last_scout_err = ""

        for img in images_cfg:
            name = str(img["name"])
            if only_images is not None and name not in only_images:
                continue
            df_rel = str(img.get("dockerfile") or "")
            df_path = repo_root / df_rel if df_rel else None
            target_stage = img.get("target")
            snapshot_pinned = bool(img.get("snapshot_pinned", False))
            prefixes = list(img.get("tag_prefixes") or [f"{config.get('target_branch', 'dev')}-", "sha-", "v"])

            resolved: str | None = None
            scan_mode = "registry"
            is_local = False

            if name in local_overrides:
                resolved = local_overrides[name]
                scan_mode = "rebuilt-local"
                is_local = True
            else:
                if not force_rebuild:
                    for cand_ref in [img.get("registry_ref")] + list(img.get("fallback_registry_refs") or []):
                        if not cand_ref:
                            continue
                        r = resolve_registry_ref(str(cand_ref), prefixes, dh_jwt, gh_token, short_sha=short_sha)
                        if r:
                            resolved = r
                            break
                if resolved is None and force_rebuild and not img.get("skip_auto_build"):
                    tag = f"local/cve-watch-{name}:{os.environ.get('GITHUB_RUN_ID', 'local')}"
                    ok, msg = build_ephemeral_image(img, repo_root, tag, tools_dir, local_overrides, ephemeral_log)
                    if ok:
                        resolved = tag
                        local_overrides[name] = tag
                        scan_mode = "force-rebuilt-local"
                        is_local = True
                    else:
                        images_scanned.append({"name": name, "ref": "build-failed", "mode": "force-rebuild", "note": msg[:200]})
                        continue
                if resolved is None and df_path is not None:
                    base_img = parse_final_base_image(df_path, target_stage)
                    if base_img is None:
                        images_scanned.append({"name": name, "ref": "none", "mode": "skipped", "note": "FROM introuvable"})
                        continue
                    if base_img.lower() == "scratch":
                        images_scanned.append({"name": name, "ref": "scratch", "mode": "scratch-runtime", "note": "runtime scratch (0 paquet OS)"})
                        continue
                    if "${" in base_img or base_img.startswith("ovpt-"):
                        images_scanned.append({"name": name, "ref": base_img, "mode": "skipped", "note": "image de base locale/dynamique non publiée"})
                        continue
                    resolved = base_img
                    scan_mode = "base-image-fallback"

            if not resolved:
                images_scanned.append({"name": name, "ref": "none", "mode": "skipped", "note": "aucune image publiée"})
                continue

            img_findings: list[Finding] = []
            # Trivy image scan
            if trivy_bin is not None:
                ck = ("trivy", resolved)
                if ck in ref_cache:
                    for cf in ref_cache[ck]:
                        img_findings.append(dataclasses.replace(cf, target=name, manual_only=(snapshot_pinned and cf.ecosystem == "os")))
                else:
                    out_json = raw_dir / f"trivy-img-{re.sub(r'[^A-Za-z0-9._-]', '_', name)}.json"
                    t_env = dict(os.environ)
                    for k in ("DOCKER_CONFIG", "TRIVY_USERNAME", "TRIVY_PASSWORD", "DOCKER_AUTH_CONFIG"):
                        t_env.pop(k, None)
                    t_cmd = [
                        str(trivy_bin), "image",
                        "--pkg-types", "os,library",
                        "--scanners", "vuln",
                        "--severity", "CRITICAL,HIGH,MEDIUM,LOW",
                        "--platform", "linux/amd64",
                        "--format", "json",
                        "--output", str(out_json),
                        "--cache-dir", str(trivy_cache),
                        "--quiet",
                    ]
                    if trivy_db_warm:
                        t_cmd.append("--skip-db-update")
                    t_cmd.append(resolved)

                    use_auth = (not is_local) and is_private_dolicorp_ref(resolved) and bool(dh_user and dh_token)
                    if use_auth:
                        t_env["TRIVY_USERNAME"] = dh_user
                        t_env["TRIVY_PASSWORD"] = dh_token
                    proc = run_cmd(t_cmd, env=t_env, timeout=300)
                    if proc.returncode != 0 and use_auth:
                        # Retry anonymously in case repo is public and OAT rejects it
                        t_env.pop("TRIVY_USERNAME", None)
                        t_env.pop("TRIVY_PASSWORD", None)
                        proc = run_cmd(t_cmd, env=t_env, timeout=300)
                    if proc.returncode != 0 and trivy_db_warm and "DB" in proc.stderr:
                        t_cmd = [c for c in t_cmd if c != "--skip-db-update"]
                        proc = run_cmd(t_cmd, env=t_env, timeout=300)

                    parsed_list: list[Finding] = []
                    if proc.returncode == 0 and out_json.is_file():
                        trivy_db_warm = True
                        try:
                            parsed_list = parse_trivy_json(json.loads(out_json.read_text()), name, "trivy-image", manual_os=snapshot_pinned)
                        except json.JSONDecodeError:
                            parsed_list = []
                        ref_cache[ck] = parsed_list
                        img_findings.extend(parsed_list)
                    else:
                        images_scanned.append({
                            "name": name, "ref": resolved, "mode": scan_mode,
                            "note": f"trivy error: {proc.stderr.strip().splitlines()[-1][:160] if proc.stderr.strip() else proc.returncode}",
                        })
                        continue

            # Docker Scout scan (best-effort alongside Trivy)
            if scout_bin is not None and scout_cfg_dir is not None and scan_mode != "base-image-fallback":
                ck = ("scout", resolved)
                if ck in ref_cache:
                    for cf in ref_cache[ck]:
                        img_findings.append(dataclasses.replace(cf, target=name, manual_only=(snapshot_pinned and cf.ecosystem == "os")))
                else:
                    s_out = raw_dir / f"scout-{re.sub(r'[^A-Za-z0-9._-]', '_', name)}.sarif"
                    s_env = dict(os.environ)
                    scout_tmp = out_dir / "cve-scout-tmp"
                    scout_tmp.mkdir(mode=0o700, parents=True, exist_ok=True)
                    s_env["DOCKER_CONFIG"] = str(scout_cfg_dir)
                    s_env["DOCKER_SCOUT_HUB_USER"] = scout_user
                    s_env["DOCKER_SCOUT_HUB_PASSWORD"] = scout_token
                    s_env["DOCKER_SCOUT_CACHE_DIR"] = str(tools_dir / "scout-cache")
                    s_env["TMPDIR"] = str(scout_tmp)
                    s_ref = f"local://{resolved}" if is_local else f"registry://{resolved}"
                    proc = run_cmd(
                        ["docker", "scout", "cves", "--platform", "linux/amd64", "--format", "sarif", "--output", str(s_out), s_ref],
                        env=s_env,
                        timeout=300,
                    )
                    if proc.returncode == 0 and s_out.is_file():
                        try:
                            sp = parse_scout_sarif(json.loads(s_out.read_text()), name, manual_os=snapshot_pinned)
                        except json.JSONDecodeError:
                            sp = []
                        ref_cache[ck] = sp
                        img_findings.extend(sp)
                    else:
                        scout_errors += 1
                        err_lines = (proc.stderr or proc.stdout).strip().splitlines()
                        if err_lines and not last_scout_err:
                            last_scout_err = err_lines[-1][:140]

            note = ""
            if scan_mode == "base-image-fallback":
                note = "image publiée non trouvée → scan image de base FROM uniquement (pré-apt/apk upgrade, 0 rebuild)"
                for ff in img_findings:
                    if ff.ecosystem == "os":
                        ff.notes.append("base FROM uniquement (pré-upgrade Dockerfile)")
            if snapshot_pinned:
                note = (note + "; " if note else "") + "snapshot.debian.org épinglé"
            images_scanned.append({"name": name, "ref": resolved, "mode": scan_mode, "note": note})
            findings.extend(img_findings)

        if scout_errors and scout_bin is not None:
            detail = f": {last_scout_err}" if last_scout_err else ""
            scanners_status["docker-scout"] = f"partial ({scout_errors} erreur(s){detail}), trivy: {scanners_status.get('trivy', 'unknown')}"
        if scout_cfg_dir and scout_cfg_dir.exists():
            shutil.rmtree(scout_cfg_dir, ignore_errors=True)
    else:
        scanners_status["docker-scout"] = "skipped (aucune image configurée)"

    # 2. Trivy FS
    if trivy_bin is not None and only_images is None and (only_ecosystems is None or bool(only_ecosystems - {"os"})):
        fs_json = raw_dir / "trivy-fs.json"
        fs_cmd = [
            str(trivy_bin), "fs",
            "--scanners", "vuln",
            "--severity", "CRITICAL,HIGH,MEDIUM,LOW",
            "--format", "json",
            "--output", str(fs_json),
            "--cache-dir", str(trivy_cache),
            "--skip-dirs", ".git,node_modules,target,.venv,dist,build",
            "--quiet",
        ]
        for sf in config.get("trivy_skip_files") or []:
            fs_cmd.extend(["--skip-files", str(sf)])
        if trivy_db_warm:
            fs_cmd.append("--skip-db-update")
        fs_cmd.append(str(repo_root))
        proc = run_cmd(fs_cmd, timeout=300)
        if proc.returncode == 0 and fs_json.is_file():
            try:
                findings.extend(parse_trivy_json(json.loads(fs_json.read_text()), "filesystem", "trivy-fs"))
            except json.JSONDecodeError:
                pass
            scanners_status["trivy-fs"] = "active"
        else:
            scanners_status["trivy-fs"] = f"error ({proc.stderr.strip()[:120]})"

    # 3. Rust (cargo-deny + cargo-audit)
    rust_entries = config.get("rust") or []
    deny_ignores_by_lock: dict[str, set[str]] = {}
    if rust_entries and (only_ecosystems is None or "rust" in only_ecosystems):
        deny_bin: Path | None = None
        audit_bin: Path | None = None
        try:
            deny_bin = ensure_pinned_tool("cargo-deny", tools_dir)
            scanners_status["cargo-deny"] = f"active (v{PINNED_TOOLS['cargo-deny']['version']})"
        except Exception as exc:
            scanners_status["cargo-deny"] = f"error ({exc})"
        try:
            audit_bin = ensure_pinned_tool("cargo-audit", tools_dir)
            scanners_status["cargo-audit"] = f"active (v{PINNED_TOOLS['cargo-audit']['version']})"
        except Exception as exc:
            scanners_status["cargo-audit"] = f"error ({exc})"

        for entry in rust_entries:
            manifest = str(entry["manifest"])
            lockfile = str(entry["lockfile"])
            deny_rel = entry.get("deny")
            deny_path = repo_root / str(deny_rel) if deny_rel else None
            ignores = parse_deny_toml_ignores(deny_path)
            if ignores:
                deny_ignores_by_lock[lockfile] = ignores
            if deny_bin is not None and (repo_root / manifest).is_file():
                cmd = [str(deny_bin), "--manifest-path", str(repo_root / manifest), "--locked", "--format", "json"]
                if deny_path and deny_path.is_file():
                    cmd.extend(["--config", str(deny_path)])
                cmd.extend(["check", "advisories"])
                proc = run_cmd(cmd, cwd=repo_root, timeout=300)
                findings.extend(parse_cargo_deny_ndjson(proc.stdout + "\n" + proc.stderr, lockfile))
            if audit_bin is not None and (repo_root / lockfile).is_file():
                cmd = [str(audit_bin), "audit", "--file", str(repo_root / lockfile), "--json"]
                proc = run_cmd(cmd, cwd=repo_root, timeout=300)
                try:
                    if proc.stdout.strip().startswith("{"):
                        findings.extend(parse_cargo_audit_json(json.loads(proc.stdout), lockfile))
                except json.JSONDecodeError:
                    pass
    elif not rust_entries:
        scanners_status["cargo-deny"] = "skipped (aucun lockfile Rust)"

    # Filter out advisories explicitly ignored in the corresponding deny.toml
    if deny_ignores_by_lock:
        filtered: list[Finding] = []
        for f in findings:
            if f.ecosystem == "rust" and f.target in deny_ignores_by_lock:
                ign = deny_ignores_by_lock[f.target]
                if f.vuln_id in ign or any(a in ign for a in f.aliases):
                    continue
            filtered.append(f)
        findings = filtered

    # 4. Node (npm / pnpm)
    node_entries = config.get("node") or []
    if node_entries and (only_ecosystems is None or bool(only_ecosystems & {"npm", "pnpm"})):
        pnpm_bin: Path | None = None
        if any(e.get("manager") == "pnpm" for e in node_entries):
            try:
                pnpm_bin = ensure_pinned_tool("pnpm", tools_dir)
                scanners_status["pnpm-audit"] = f"active (pnpm v{PINNED_TOOLS['pnpm']['version']})"
            except Exception as exc:
                scanners_status["pnpm-audit"] = f"error ({exc})"
        if any(e.get("manager") == "npm" for e in node_entries):
            scanners_status["npm-audit"] = "active" if shutil.which("npm") else "skipped (npm absent)"

        for entry in node_entries:
            mgr = str(entry.get("manager") or "npm")
            directory = repo_root / str(entry.get("directory") or ".")
            lockfile = str(entry["lockfile"])
            if not (repo_root / lockfile).is_file():
                continue
            if mgr == "npm" and shutil.which("npm"):
                proc = run_cmd(["npm", "audit", "--json", "--package-lock-only"], cwd=directory, timeout=180)
                if proc.stdout.strip().startswith("{"):
                    try:
                        findings.extend(parse_npm_audit_json(json.loads(proc.stdout), lockfile))
                    except json.JSONDecodeError:
                        pass
            elif mgr == "pnpm" and pnpm_bin is not None:
                proc = run_cmd([str(pnpm_bin), "audit", "--json"], cwd=directory, timeout=180)
                if proc.stdout.strip().startswith("{"):
                    try:
                        findings.extend(parse_pnpm_audit_json(json.loads(proc.stdout), lockfile))
                    except json.JSONDecodeError:
                        pass
    elif not node_entries:
        scanners_status["npm-audit"] = "skipped (aucun lockfile Node)"

    # 5. Python (pip-audit)
    py_entries = config.get("python") or []
    hashed_py_paths = {str(e["path"]) for e in py_entries if e.get("hashed")}
    if hashed_py_paths:
        for f in findings:
            if f.ecosystem == "python" and f.target in hashed_py_paths:
                f.manual_only = True
                if "hash" not in " ".join(f.notes).lower():
                    f.notes.append("fichier verrouillé --hash=sha256: (mise à jour manuelle des hashes requise)")
    if py_entries and (only_ecosystems is None or "python" in only_ecosystems):
        pip_audit_bin: Path | None = None
        try:
            pip_audit_bin = ensure_pip_audit(tools_dir)
            scanners_status["pip-audit"] = f"active (v{PIP_AUDIT_VERSION})"
        except Exception as exc:
            scanners_status["pip-audit"] = f"error ({exc})"
        if pip_audit_bin is not None:
            for entry in py_entries:
                req_rel = str(entry["path"])
                req_path = repo_root / req_rel
                if not req_path.is_file():
                    continue
                hashed = bool(entry.get("hashed", False))
                proc = run_cmd(
                    [str(pip_audit_bin), "-r", str(req_path), "--format", "json", "--no-deps", "--disable-pip"],
                    cwd=repo_root,
                    timeout=180,
                )
                if not proc.stdout.strip().startswith(("{", "[")) and not hashed:
                    proc = run_cmd(
                        [str(pip_audit_bin), "-r", str(req_path), "--format", "json", "--no-deps"],
                        cwd=repo_root,
                        timeout=180,
                    )
                if proc.stdout.strip().startswith(("{", "[")):
                    try:
                        findings.extend(parse_pip_audit_json(json.loads(proc.stdout), req_rel, hashed=hashed))
                    except json.JSONDecodeError:
                        pass
    elif not py_entries:
        scanners_status["pip-audit"] = "skipped (aucun requirements Python)"

    # 6. Pinned binaries
    bin_entries = config.get("pinned_binaries") or []
    if bin_entries and only_images is None and only_ecosystems is None:
        bf, bc = check_pinned_binaries(bin_entries, repo_root, gh_token)
        findings.extend(bf)
        pinned_checks.extend(bc)
        scanners_status["pinned-binaries"] = f"active ({len(bc)} vérifiés)"

    return deduplicate_findings(findings), scanners_status, images_scanned, pinned_checks


def build_ephemeral_image(
    img: dict[str, Any],
    repo_root: Path,
    tag: str,
    tools_dir: Path,
    local_overrides: dict[str, str],
    ephemeral_log: Path | None,
    refresh_epoch: str | None = None,
) -> tuple[bool, str]:
    if not shutil.which("docker"):
        return (False, "docker absent sur le runner")
    dep_name = img.get("depends_on")
    if dep_name and dep_name not in local_overrides:
        return (False, f"dépendance {dep_name} non construite localement")

    empty_cfg = Path(os.environ.get("RUNNER_TEMP", "/tmp")) / "cve-anon-docker-cfg"
    empty_cfg.mkdir(mode=0o700, parents=True, exist_ok=True)
    if (empty_cfg / "config.json").exists():
        (empty_cfg / "config.json").unlink()
    env = dict(os.environ)
    env["DOCKER_CONFIG"] = str(empty_cfg)
    env["DOCKER_BUILDKIT"] = "1"

    df = str(repo_root / str(img["dockerfile"]))
    ctx = str(repo_root / str(img.get("context") or "."))
    cmd = ["docker", "build", "--pull", "--no-cache", "--platform", "linux/amd64", "-f", df, "-t", tag]
    if img.get("target"):
        cmd.extend(["--target", str(img["target"])])
    if refresh_epoch is not None:
        cmd.extend(["--build-arg", f"CVE_BASE_REFRESH={refresh_epoch}"])
    for k, v in (img.get("build_args") or {}).items():
        val = str(v)
        if "${DEPENDENCY_REF}" in val and dep_name:
            val = val.replace("${DEPENDENCY_REF}", local_overrides[dep_name])
        cmd.extend(["--build-arg", f"{k}={val}"])
    for k, v in (img.get("build_contexts") or {}).items():
        cmd.extend(["--build-context", f"{k}={repo_root / str(v)}"])
    cmd.append(ctx)

    proc = run_cmd(cmd, cwd=repo_root, env=env, timeout=1200)
    if proc.returncode == 0:
        if ephemeral_log is not None:
            with ephemeral_log.open("a") as fh:
                fh.write(tag + "\n")
        return (True, "ok")
    tail = (proc.stderr or proc.stdout).strip().splitlines()[-3:]
    return (False, " | ".join(tail)[:300])


# ---------------------------------------------------------------------------
# Safe semver-compatible remediation
# ---------------------------------------------------------------------------
def bump_python_requirement_line(req_path: Path, package: str, new_version: str) -> bool:
    if not req_path.is_file():
        return False
    text = req_path.read_text(errors="replace")
    if "--hash=" in text:
        return False
    norm_pkg = re.sub(r"[-_.]+", "[-_.]+", package)
    pattern = re.compile(rf"^({norm_pkg}(?:\[[^\]]+\])?\s*==\s*)([^\s;#]+)(.*)$", re.IGNORECASE | re.MULTILINE)
    updated, count = pattern.subn(rf"\g<1>{new_version}\g<3>", text)
    if count > 0 and updated != text:
        req_path.write_text(updated)
        return True
    return False


def remediate_and_rescan(
    config: dict[str, Any],
    before_findings: list[Finding],
    repo_root: Path,
    tools_dir: Path,
    out_dir: Path,
    ephemeral_log: Path,
) -> dict[str, Any]:
    fixable_before = [f for f in before_findings if f.category in ("fixable_critical", "fixable_high")]
    result: dict[str, Any] = {
        "attempted": False,
        "before_fixable": len(fixable_before),
        "after_fixable": len(fixable_before),
        "actions": [],
        "failures": [],
        "reverted": False,
        "touched_files": [],
        "fixed_findings": [],
        "remaining_findings": before_findings,
    }
    if not fixable_before:
        return result

    result["attempted"] = True
    touched_files: set[str] = set()
    touched_ecos: set[str] = set()
    rebuilt_images: dict[str, str] = {}
    affected_images = {f.target for f in fixable_before if f.ecosystem == "os"}

    # 1. OS / Base image remediation
    if affected_images:
        refresh_file = repo_root / ".github/cve-base-refresh.txt"
        old_refresh = refresh_file.read_text() if refresh_file.is_file() else ""
        new_epoch = next_refresh_epoch(old_refresh)
        refresh_file.parent.mkdir(parents=True, exist_ok=True)
        refresh_file.write_text(f"epoch={new_epoch}\n")
        os_any_ok = False
        img_by_name = {str(i["name"]): i for i in (config.get("images") or [])}
        # Ensure dependencies (e.g. aifm-python-base) are built before dependents
        ordered = sorted(affected_images, key=lambda n: 1 if img_by_name.get(n, {}).get("depends_on") else 0)
        for name in ordered:
            img = img_by_name.get(name)
            if not img or img.get("snapshot_pinned") or img.get("skip_auto_build"):
                result["failures"].append(f"{name}: remédiation OS ignorée (snapshot épinglé ou build manuel requis)")
                continue
            df_rel = str(img["dockerfile"])
            df_path = repo_root / df_rel
            df_backup = df_path.read_text() if df_path.is_file() else None
            digest_changes = refresh_dockerfile_base_digests(df_path)
            arg_bumped = bump_dockerfile_refresh_arg(df_path, new_epoch)
            tag = f"local/cve-watch-{name}:{os.environ.get('GITHUB_RUN_ID', 'local')}"
            ok, msg = build_ephemeral_image(img, repo_root, tag, tools_dir, rebuilt_images, ephemeral_log, refresh_epoch=new_epoch)
            if ok:
                rebuilt_images[name] = tag
                os_any_ok = True
                touched_ecos.add("os")
                if df_backup is not None and df_path.read_text() != df_backup:
                    touched_files.add(df_rel)
                result["actions"].append(f"Image {name}: rebuild --pull --no-cache OK (epoch={new_epoch})" + (f"; {', '.join(digest_changes)}" if digest_changes else ""))
                if not arg_bumped and not digest_changes:
                    result["actions"].append(f"Image {name}: aucun digest/ARG modifié dans {df_rel}")
            else:
                if df_backup is not None:
                    df_path.write_text(df_backup)
                result["failures"].append(f"Image {name}: échec rebuild ({msg})")
        if os_any_ok:
            touched_files.add(".github/cve-base-refresh.txt")
        elif old_refresh:
            refresh_file.write_text(old_refresh)

    # 2. Rust remediation
    rust_by_lock = {str(e["lockfile"]): str(e["manifest"]) for e in (config.get("rust") or [])}
    rust_targets: dict[tuple[str, str], str] = {}
    for f in fixable_before:
        if f.ecosystem == "rust" and f.target in rust_by_lock and f.fixed_version:
            if is_semver_compatible(f.installed_version, f.fixed_version, "rust"):
                key = (f.target, f.package)
                prev = rust_targets.get(key)
                if prev is None:
                    rust_targets[key] = f.fixed_version
                else:
                    p_prev = parse_semver(prev)
                    p_new = parse_semver(f.fixed_version)
                    if p_new is not None and (p_prev is None or p_new > p_prev):
                        rust_targets[key] = f.fixed_version
    if rust_targets and not shutil.which("cargo"):
        result["failures"].append("Rust: cargo absent sur le runner (remédiation automatique impossible)")
        rust_targets.clear()
    cargo_tmp_dir: Path | None = None
    if rust_targets:
        out_dir.mkdir(parents=True, exist_ok=True)
        cargo_tmp_dir = Path(tempfile.mkdtemp(prefix="cve-cargo-target-", dir=str(out_dir)))
    try:
        for (lock_rel, crate), fixed in sorted(rust_targets.items()):
            manifest_rel = rust_by_lock[lock_rel]
            lock_path = repo_root / lock_rel
            backup = lock_path.read_text() if lock_path.is_file() else None
            upd = run_cmd(["cargo", "update", "--manifest-path", manifest_rel, "-p", crate, "--precise", fixed], cwd=repo_root, timeout=300)
            if upd.returncode != 0:
                if backup is not None:
                    lock_path.write_text(backup)
                result["failures"].append(f"Rust {crate} -> {fixed} ({lock_rel}): cargo update a échoué")
                continue
            chk_cmd = ["cargo", "check", "--manifest-path", manifest_rel, "--locked"]
            if cargo_tmp_dir is not None:
                chk_cmd.extend(["--target-dir", str(cargo_tmp_dir)])
            chk = run_cmd(chk_cmd, cwd=repo_root, timeout=600)
            if chk.returncode != 0:
                if backup is not None:
                    lock_path.write_text(backup)
                result["failures"].append(f"Rust {crate} -> {fixed} ({lock_rel}): cargo check --locked a échoué (revert)")
                continue
            touched_files.add(lock_rel)
            touched_ecos.add("rust")
            result["actions"].append(f"Rust {lock_rel}: {crate} -> {fixed} (cargo check --locked OK)")
    finally:
        if cargo_tmp_dir is not None and cargo_tmp_dir.exists():
            shutil.rmtree(cargo_tmp_dir, ignore_errors=True)

    # 3. Node remediation
    node_by_lock = {str(e["lockfile"]): e for e in (config.get("node") or [])}
    npm_locks = {f.target for f in fixable_before if f.ecosystem == "npm" and f.target in node_by_lock}
    if npm_locks and not shutil.which("npm"):
        result["failures"].append("npm: npm absent sur le runner (remédiation automatique impossible)")
        npm_locks.clear()
    for lock_rel in sorted(npm_locks):
        entry = node_by_lock[lock_rel]
        directory = repo_root / str(entry.get("directory") or ".")
        lock_path = repo_root / lock_rel
        backup = lock_path.read_text() if lock_path.is_file() else None
        # NEVER use --force
        proc = run_cmd(["npm", "audit", "fix", "--package-lock-only"], cwd=directory, timeout=300)
        if proc.returncode == 0 and backup is not None and lock_path.read_text() != backup:
            touched_files.add(lock_rel)
            touched_ecos.add("npm")
            result["actions"].append(f"npm {lock_rel}: npm audit fix --package-lock-only OK")
        else:
            if backup is not None:
                lock_path.write_text(backup)
            result["failures"].append(f"npm {lock_rel}: aucun correctif sûr appliqué par npm audit fix")

    pnpm_locks = {f.target for f in fixable_before if f.ecosystem == "pnpm" and f.target in node_by_lock}
    if pnpm_locks:
        try:
            pnpm_bin = ensure_pinned_tool("pnpm", tools_dir)
        except Exception as exc:
            pnpm_bin = None
            result["failures"].append(f"pnpm indisponible: {exc}")
        if pnpm_bin is not None:
            for lock_rel in sorted(pnpm_locks):
                entry = node_by_lock[lock_rel]
                directory = repo_root / str(entry.get("directory") or ".")
                lock_path = repo_root / lock_rel
                backup = lock_path.read_text() if lock_path.is_file() else None
                pkgs = sorted({(f.package, f.fixed_version) for f in fixable_before if f.ecosystem == "pnpm" and f.target == lock_rel and f.fixed_version and is_semver_compatible(f.installed_version, f.fixed_version, "pnpm")})
                specs = [f"{p}@{v}" for p, v in pkgs]
                if not specs:
                    continue
                proc = run_cmd([str(pnpm_bin), "up", "--lockfile-only", *specs], cwd=directory, timeout=300)
                if proc.returncode == 0 and backup is not None and lock_path.read_text() != backup:
                    touched_files.add(lock_rel)
                    touched_ecos.add("pnpm")
                    result["actions"].append(f"pnpm {lock_rel}: {', '.join(specs)} OK")
                else:
                    if backup is not None:
                        lock_path.write_text(backup)
                    result["failures"].append(f"pnpm {lock_rel}: échec pnpm up --lockfile-only")

    # 4. Python remediation (unhashed requirements only)
    for f in fixable_before:
        if f.ecosystem == "python" and not f.manual_only and f.fixed_version and is_semver_compatible(f.installed_version, f.fixed_version, "python"):
            req_path = repo_root / f.target
            if bump_python_requirement_line(req_path, f.package, f.fixed_version):
                touched_files.add(f.target)
                touched_ecos.add("python")
                result["actions"].append(f"Python {f.target}: {f.package} -> {f.fixed_version}")

    safe_touched = sorted(p for p in touched_files if is_safe_remediation_path(p))
    if not safe_touched:
        return result

    # Mandatory re-scan of touched targets
    rescan_dir = out_dir / "cve-rescan"
    rescan_findings, _, _, _ = scan_repository(
        config=config,
        repo_root=repo_root,
        tools_dir=tools_dir,
        out_dir=rescan_dir,
        force_rebuild=False,
        local_image_overrides=rebuilt_images,
        ephemeral_log=ephemeral_log,
        only_images=set(rebuilt_images.keys()) if (touched_ecos == {"os"}) else None,
        only_ecosystems=touched_ecos,
    )
    # Combine untouched before_findings with rescan_findings
    kept_before = [f for f in before_findings if f.ecosystem not in touched_ecos or (f.ecosystem == "os" and f.target not in rebuilt_images)]
    after_all = deduplicate_findings(kept_before + rescan_findings)
    fixable_after = [f for f in after_all if f.category in ("fixable_critical", "fixable_high")]
    result["after_fixable"] = len(fixable_after)

    if len(fixable_after) >= len(fixable_before):
        # Revert everything cleanly — never push a broken or ineffective PR
        run_cmd(["git", "checkout", "--", *safe_touched], cwd=repo_root, timeout=60)
        result["reverted"] = True
        result["failures"].append(
            f"Re-scan inefficace ({len(fixable_before)} -> {len(fixable_after)} fixables C/H) : revert complet, aucune PR ouverte."
        )
        return result

    after_keys = {f.key() for f in after_all if f.category in ("fixable_critical", "fixable_high", "unfixable_critical", "unfixable_high", "manual_major")}
    result["touched_files"] = safe_touched
    result["fixed_findings"] = [f for f in fixable_before if f.key() not in after_keys]
    result["remaining_findings"] = after_all
    return result


# ---------------------------------------------------------------------------
# Report, SARIF & Markdown rendering
# ---------------------------------------------------------------------------
def build_sarif(findings: list[Finding], *, actionable_only: bool = True) -> dict[str, Any]:
    filtered: list[tuple[Finding, str, str, str]] = []
    for f in findings:
        cat = f.category or classify_finding(f)
        sev = normalize_severity(f.severity)
        fixed = (f.fixed_version or "").strip()
        if actionable_only:
            if sev not in ("CRITICAL", "HIGH"):
                continue
            if not fixed:
                continue
            if cat not in ("fixable_critical", "fixable_high", "manual_major", "manual_binary"):
                continue
        filtered.append((f, cat, sev, fixed))

    sevs_by_vuln: dict[str, set[str]] = {}
    for f, _cat, sev, _fixed in filtered:
        sevs_by_vuln.setdefault(f.vuln_id, set()).add(sev)

    rules: dict[str, dict[str, Any]] = {}
    grouped: dict[tuple[str, str, str, str, str, str], dict[str, Any]] = {}

    for f, cat, sev, fixed in filtered:
        rule_id = f"{f.vuln_id}-{sev.lower()}" if len(sevs_by_vuln[f.vuln_id]) > 1 else f.vuln_id
        if rule_id not in rules:
            rules[rule_id] = {
                "id": rule_id,
                "name": rule_id,
                "shortDescription": {"text": f.title or f"{f.vuln_id} ({f.package})"},
                "fullDescription": {"text": f"{f.vuln_id} in {f.package} ({f.ecosystem}) — {f.title}"},
                "helpUri": f.url or "https://nvd.nist.gov/",
                "properties": {
                    "tags": ["security", "cve-watch", f.ecosystem],
                    "security-severity": (
                        "9.0" if sev == "CRITICAL"
                        else "7.5" if sev == "HIGH"
                        else "5.0" if sev == "MEDIUM"
                        else "2.0"
                    ),
                },
            }
        else:
            rule = rules[rule_id]
            tags = rule["properties"]["tags"]
            if f.ecosystem and f.ecosystem not in tags:
                tags.append(f.ecosystem)
            if f.title and rule["shortDescription"]["text"] == f"{f.vuln_id} ({f.package})":
                rule["shortDescription"]["text"] = f.title
                rule["fullDescription"]["text"] = f"{f.vuln_id} in {f.package} ({f.ecosystem}) — {f.title}"
            if f.url and rule["helpUri"] == "https://nvd.nist.gov/":
                rule["helpUri"] = f.url

        uri = f.target if "/" in f.target or "." in f.target else ".github/cve-watch.json"
        gkey = (rule_id, sev, f.package, f.installed_version, fixed, uri)
        entry = grouped.get(gkey)
        if entry is None:
            entry = {
                "rule_id": rule_id,
                "sev": sev,
                "package": f.package,
                "installed_version": f.installed_version,
                "fixed_version": fixed,
                "uri": uri,
                "categories": [],
                "targets": set(),
                "scanners": set(),
            }
            grouped[gkey] = entry
        if cat and cat not in entry["categories"]:
            entry["categories"].append(cat)
        if f.target.strip():
            entry["targets"].add(f.target.strip())
        for sc in f.scanner.split("+"):
            sc_clean = sc.strip()
            if sc_clean:
                entry["scanners"].add(sc_clean)

    results: list[dict[str, Any]] = []
    for entry in grouped.values():
        sev = entry["sev"]
        level = "error" if sev in ("CRITICAL", "HIGH") else "warning" if sev == "MEDIUM" else "note"
        cat_str = ", ".join(sorted(entry["categories"]))
        targets_sorted = sorted(entry["targets"])
        scanners_sorted = sorted(entry["scanners"])
        scanner_str = "+".join(scanners_sorted) if scanners_sorted else "cve-watch"
        target_part = f", targets: {', '.join(targets_sorted)}" if targets_sorted else ""
        fixed_str = entry["fixed_version"] or "unfixed"
        results.append(
            {
                "ruleId": entry["rule_id"],
                "level": level,
                "message": {
                    "text": (
                        f"[{sev}] {entry['package']} {entry['installed_version']} -> {fixed_str} "
                        f"({cat_str}{target_part}, via {scanner_str})"
                    )
                },
                "locations": [
                    {"physicalLocation": {"artifactLocation": {"uri": entry["uri"]}}}
                ],
            }
        )

    return {
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [
            {
                "tool": {
                    "driver": {
                        "name": "CVE-Watch",
                        "version": "1.0.0",
                        "informationUri": "https://github.com/ovpt-production",
                        "rules": list(rules.values()),
                    }
                },
                "results": results,
            }
        ],
    }


def count_by_category(findings: list[Finding]) -> dict[str, int]:
    keys = [
        "fixable_critical", "fixable_high",
        "unfixable_critical", "unfixable_high",
        "manual_major", "manual_binary",
        "medium_low",
    ]
    counts = {k: 0 for k in keys}
    for f in findings:
        counts[f.category] = counts.get(f.category, 0) + 1
    return counts


def _md_escape(val: str) -> str:
    return val.replace("|", "\\|").replace("\n", " ").strip()


def render_findings_table(findings: list[Finding], limit: int = 80) -> str:
    if not findings:
        return "_Aucune vulnérabilité dans cette catégorie._\n"
    lines = [
        "| Sévérité | ID | Écosystème | Cible | Paquet | Installée | Corrigée | Scanner | Notes |",
        "|---|---|---|---|---|---|---|---|---|",
    ]
    for f in findings[:limit]:
        vid = f"[{f.vuln_id}]({f.url})" if f.url.startswith("http") else f"`{f.vuln_id}`"
        notes = _md_escape("; ".join(f.notes))[:120]
        lines.append(
            f"| **{f.severity}** | {vid} | `{f.ecosystem}` | `{_md_escape(f.target)}` | `{_md_escape(f.package)}` | `{_md_escape(f.installed_version)}` | `{_md_escape(f.fixed_version or '—')}` | `{f.scanner}` | {notes} |"
        )
    if len(findings) > limit:
        lines.append(f"\n_… et {len(findings) - limit} entrée(s) supplémentaire(s) dans `cve-report.json`._")
    return "\n".join(lines) + "\n"


def render_summary_md(report: dict[str, Any], findings: list[Finding]) -> str:
    c = report["counts"]
    lines = [
        "# CVE-Watch — Résumé de sécurité",
        "",
        f"- **Date UTC** : `{report['timestamp_utc']}`",
        f"- **Mode** : `{'dry-run' if report['dry_run'] else 'remediation'}`"
        + (" *(fallback `CVE_BOT_TOKEN` absent)*" if report.get("fallback_no_bot_token") else ""),
        f"- **Branche cible** : `{report['target_branch']}`",
        "",
        "## État des scanners",
        "",
        "| Scanner | Statut |",
        "|---|---|",
    ]
    for k, v in sorted(report["scanners_status"].items()):
        lines.append(f"| `{k}` | {_md_escape(v)} |")

    lines += [
        "",
        "## Images analysées",
        "",
        "| Image | Référence | Mode | Note |",
        "|---|---|---|---|",
    ]
    for img in report["images_scanned"]:
        lines.append(f"| `{img['name']}` | `{_md_escape(img['ref'])}` | `{img['mode']}` | {_md_escape(img.get('note', ''))} |")
    if not report["images_scanned"]:
        lines.append("| — | — | — | Aucune image |")

    lines += [
        "",
        "## Synthèse des vulnérabilités",
        "",
        "| Catégorie | Nombre | Action |",
        "|---|---:|---|",
        f"| `fixable_critical` | {c['fixable_critical']} | PR automatique (`sec/cve-watch`) |",
        f"| `fixable_high` | {c['fixable_high']} | PR automatique (`sec/cve-watch`) |",
        f"| `unfixable_critical` | {c['unfixable_critical']} | Issue unique |",
        f"| `unfixable_high` | {c['unfixable_high']} | Issue unique |",
        f"| `manual_major` | {c['manual_major']} | Issue unique |",
        f"| `manual_binary` | {c['manual_binary']} | Issue unique |",
        f"| `medium_low` | {c['medium_low']} | Résumé uniquement |",
        "",
    ]

    rem = report["remediation"]
    if rem["attempted"]:
        lines += [
            "## Remédiation",
            "",
            f"- Avant : **{rem['before_fixable']}** C/H fixables → Après : **{rem['after_fixable']}**",
            f"- Revert : `{rem['reverted']}`",
        ]
        for a in rem["actions"]:
            lines.append(f"- [OK] {a}")
        for fail in rem["failures"]:
            lines.append(f"- [ÉCHEC] {fail}")
        lines.append("")

    if report["pinned_binary_checks"]:
        lines += [
            "## Binaires épinglés vérifiés",
            "",
            "| Binaire | Version | Dernière | Fichier | Statut |",
            "|---|---|---|---|---|",
        ]
        for b in report["pinned_binary_checks"]:
            lines.append(f"| `{b['name']}` | `{b['version']}` | `{b['latest']}` | `{b['file']}` | `{b['status']}` |")
        lines.append("")

    fixable = [f for f in findings if f.category in ("fixable_critical", "fixable_high")]
    if fixable:
        lines += ["## CVE CRITICAL / HIGH fixables", "", render_findings_table(fixable)]
    manual = [f for f in findings if f.category in ("unfixable_critical", "unfixable_high", "manual_major", "manual_binary")]
    if manual:
        lines += ["## CVE non corrigées / manuelles / binaires", "", render_findings_table(manual)]
    return "\n".join(lines) + "\n"


def render_pr_body(fixed: list[Finding], rem: dict[str, Any], target_branch: str) -> str:
    lines = [
        "<!-- cve-watch-pr -->",
        "## Remédiation CVE automatique",
        "",
        f"Branche cible : `{target_branch}`  ",
        f"CVE CRITICAL/HIGH fixables : **{rem['before_fixable']} → {rem['after_fixable']}** (re-scan validé avant ouverture).",
        "",
        "### Actions appliquées",
        "",
    ]
    for a in rem["actions"]:
        lines.append(f"- {a}")
    lines += [
        "",
        "### CVE corrigées",
        "",
        render_findings_table(fixed),
        "---",
        "_PR générée et dédupliquée par `.github/workflows/cve-watch.yml` (correctifs sûrs et compatibles SemVer uniquement)._",
    ]
    return "\n".join(lines) + "\n"


def render_issue_body(manual: list[Finding], failures: list[str], target_branch: str) -> str:
    lines = [
        "<!-- cve-watch-issue -->",
        "## Vulnérabilités en attente d'action humaine",
        "",
        f"Branche suivie : `{target_branch}`. Cette issue unique est mise à jour automatiquement par `cve-watch.yml` et fermée dès que le compteur revient à **0**.",
        "",
    ]
    if failures:
        lines += ["### Échecs de remédiation automatique", ""]
        for fail in failures:
            lines.append(f"- {fail}")
        lines.append("")
    lines += ["### Détail (unfixed / saut majeur / binaire épinglé)", "", render_findings_table(manual)]
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# Repository configuration & workflow validation
# ---------------------------------------------------------------------------
def validate_repo(repo_root: Path) -> list[str]:
    errors: list[str] = []
    cfg_path = repo_root / ".github/cve-watch.json"
    if not cfg_path.is_file():
        return [f"missing {cfg_path}"]
    try:
        cfg = json.loads(cfg_path.read_text())
    except json.JSONDecodeError as exc:
        return [f"invalid JSON in {cfg_path}: {exc}"]

    if cfg.get("target_branch") not in ("main", "dev"):
        errors.append("target_branch must be 'main' or 'dev'")
    for key in ("images", "rust", "node", "python", "pinned_binaries"):
        if not isinstance(cfg.get(key), list):
            errors.append(f"{key} must be a list")

    for img in cfg.get("images") or []:
        if not img.get("name") or not img.get("dockerfile"):
            errors.append(f"image entry missing name/dockerfile: {img}")
            continue
        if not (repo_root / img["dockerfile"]).is_file():
            errors.append(f"missing Dockerfile: {img['dockerfile']}")
        ctx = img.get("context") or "."
        if not (repo_root / ctx).is_dir():
            errors.append(f"missing context dir: {ctx}")
        for bc_name, bc_dir in (img.get("build_contexts") or {}).items():
            if not (repo_root / bc_dir).is_dir():
                errors.append(f"missing build_context {bc_name}: {bc_dir}")

    for r in cfg.get("rust") or []:
        for k in ("manifest", "lockfile"):
            if not (repo_root / r[k]).is_file():
                errors.append(f"missing rust {k}: {r[k]}")
        if r.get("deny") and not (repo_root / r["deny"]).is_file():
            errors.append(f"missing deny.toml: {r['deny']}")

    for n in cfg.get("node") or []:
        if n.get("manager") not in ("npm", "pnpm"):
            errors.append(f"invalid node manager: {n}")
        if not (repo_root / n["lockfile"]).is_file():
            errors.append(f"missing node lockfile: {n['lockfile']}")

    for p in cfg.get("python") or []:
        if not (repo_root / p["path"]).is_file():
            errors.append(f"missing python requirements: {p['path']}")

    for b in cfg.get("pinned_binaries") or []:
        for k in ("name", "version", "file", "source_repo"):
            if not b.get(k):
                errors.append(f"pinned_binary missing {k}: {b}")
        if b.get("file") and not (repo_root / b["file"]).is_file():
            errors.append(f"missing pinned_binary file: {b['file']}")
        if "major_version" in b:
            mv = b["major_version"]
            if isinstance(mv, bool) or not isinstance(mv, int) or mv < 0:
                errors.append(f"pinned_binary invalid major_version: {b}")

    ref_file = repo_root / ".github/cve-base-refresh.txt"
    if not ref_file.is_file():
        errors.append("missing .github/cve-base-refresh.txt")
    elif not any(EPOCH_RE.match(ln.strip()) for ln in ref_file.read_text().splitlines()):
        errors.append(".github/cve-base-refresh.txt must contain epoch=<digits>")

    for wf_rel in (".github/workflows/cve-watch.yml", ".github/workflows/cve-auto-tag.yml"):
        wf_path = repo_root / wf_rel
        if not wf_path.is_file():
            errors.append(f"missing {wf_rel}")
            continue
        text = wf_path.read_text()
        if "github.event.pull_request.head.repo.full_name == github.repository" not in text:
            errors.append(f"{wf_rel} missing anti-fork head.repo.full_name == github.repository check")
        if "timeout-minutes:" not in text:
            errors.append(f"{wf_rel} missing timeout-minutes")
        if "concurrency:" not in text:
            errors.append(f"{wf_rel} missing concurrency")
        for lineno, line in enumerate(text.splitlines(), 1):
            rm = RUNS_ON_RE.match(line)
            if rm:
                val = rm.group(1).strip("'\"")
                if val != EXPECTED_RUNS_ON:
                    errors.append(f"{wf_rel}:{lineno} invalid runs-on: {val}")
            um = USES_RE.match(line)
            if um:
                ref = um.group(1).strip("'\"")
                if ref.startswith("./"):
                    continue
                if "@" not in ref or not SHA40_RE.match(ref.rsplit("@", 1)[1]):
                    errors.append(f"{wf_rel}:{lineno} action not pinned to 40-hex SHA: {ref}")
            if wf_rel.endswith("cve-watch.yml") and re.search(r"secrets\.(CVE_BOT_TOKEN|OVPT_APP_PRIVATE_KEY|DOCKERHUB_|DOCKER_SCOUT_)", line):
                if "github.event_name != 'pull_request'" not in line:
                    errors.append(f"{wf_rel}:{lineno} secret must be guarded against pull_request")
        if wf_rel.endswith("cve-watch.yml"):
            if "actions: read" not in text:
                errors.append(f"{wf_rel} missing 'actions: read' permission (required by upload-sarif)")
            if re.search(r"(?m)^\s*git\s+add\s+(-A|--all|\.)(?:\s|$)", text):
                errors.append(f"{wf_rel} must not use 'git add -A/.' (stage only explicit remediation files)")
        non_comment_lines = [
            (lineno, ln)
            for lineno, ln in enumerate(text.splitlines(), 1)
            if not ln.lstrip().startswith("#")
        ]
        for lineno, ln in non_comment_lines:
            if re.search(r"(?:^\s*|[;&|(`]\s*)gh\s+", ln):
                errors.append(f"{wf_rel}:{lineno} must not depend on gh CLI (absent on NAS self-hosted runner)")
            if (
                re.search(r"\bpush\b[^\n]*(?:--delete|-d)\b[^\n]*\b(?:refs/heads/)?(?:dev|main)(?:\s|$|['\"])", ln)
                or re.search(r"\bpush\b[^\n]*\s:(?:refs/heads/)?(?:dev|main)(?:\s|$|['\"])", ln)
                or re.search(r"(?:\bDELETE\b[^\n]*git/refs?/heads/(?:dev|main)|git/refs?/heads/(?:dev|main)[^\n]*\bDELETE\b)", ln)
            ):
                errors.append(f"{wf_rel}:{lineno} must never delete permanent branch dev or main")
            if wf_rel.endswith("cve-auto-tag.yml") and re.search(r"\bpush\b[^\n]*refs/tags/", ln):
                errors.append(f"{wf_rel}:{lineno} must not push solitary tags outside aligned CalVer release train")

    return errors


# ---------------------------------------------------------------------------
# Diff idempotence & CLI
# ---------------------------------------------------------------------------
def is_diff_identical_to_branch(repo_root: Path, head_ref: str, remote_ref: str) -> bool:
    """Return True if HEAD and remote_ref have identical git tree (idempotent PR)."""
    h = run_cmd(["git", "rev-parse", f"{head_ref}^{{tree}}"], cwd=repo_root)
    r = run_cmd(["git", "rev-parse", f"{remote_ref}^{{tree}}"], cwd=repo_root)
    if h.returncode == 0 and r.returncode == 0 and h.stdout.strip() == r.stdout.strip():
        return True
    # Also compare patch against their merge-base with HEAD~1
    return False


def write_github_outputs(path: Path, mapping: dict[str, str]) -> None:
    lines = [f"{k}={v}" for k, v in mapping.items()]
    path.write_text("\n".join(lines) + "\n")


def cmd_run(args: argparse.Namespace) -> int:
    repo_root = Path(args.repo_root).resolve()
    cfg_path = (repo_root / args.config).resolve() if not Path(args.config).is_absolute() else Path(args.config)
    config = json.loads(cfg_path.read_text())
    out_dir = Path(args.out_dir).resolve()
    tools_dir = Path(args.tools_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    tools_dir.mkdir(parents=True, exist_ok=True)
    ephemeral_log = out_dir / "cve-watch-ephemeral-images.txt"
    ephemeral_log.write_text("")

    target_branch = os.environ.get("CVE_TARGET_BRANCH", "").strip() or str(config.get("target_branch", "dev"))
    findings, scanners_status, images_scanned, pinned_checks = scan_repository(
        config=config,
        repo_root=repo_root,
        tools_dir=tools_dir,
        out_dir=out_dir,
        force_rebuild=bool(args.force_rebuild),
        ephemeral_log=ephemeral_log,
    )

    if args.dry_run:
        fixable_n = sum(1 for f in findings if f.category in ("fixable_critical", "fixable_high"))
        rem = {
            "attempted": False,
            "before_fixable": fixable_n,
            "after_fixable": fixable_n,
            "actions": [],
            "failures": [],
            "reverted": False,
            "touched_files": [],
            "fixed_findings": [],
            "remaining_findings": findings,
        }
    else:
        rem = remediate_and_rescan(config, findings, repo_root, tools_dir, out_dir, ephemeral_log)

    final_findings: list[Finding] = rem["remaining_findings"]
    fixed_findings: list[Finding] = rem["fixed_findings"]
    touched_files: list[str] = [p for p in (rem.get("touched_files") or []) if is_safe_remediation_path(p)]
    counts = count_by_category(final_findings)
    fixed_c = sum(1 for f in fixed_findings if f.severity == "CRITICAL")
    fixed_h = sum(1 for f in fixed_findings if f.severity == "HIGH")
    should_open_pr = (
        (not args.dry_run)
        and rem["attempted"]
        and (not rem["reverted"])
        and bool(touched_files)
        and (rem["after_fixable"] < rem["before_fixable"])
    )
    manual_findings = [f for f in final_findings if f.category in ("unfixable_critical", "unfixable_high", "manual_major", "manual_binary")]
    should_open_issue = bool(manual_findings) or bool(rem["failures"])
    pr_title = f"fix(security): remédiation CVE automatique ({fixed_c}C/{fixed_h}H)"

    report = {
        "timestamp_utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "target_branch": target_branch,
        "dry_run": bool(args.dry_run),
        "fallback_no_bot_token": bool(args.fallback_no_bot_token),
        "counts": counts,
        "scanners_status": scanners_status,
        "images_scanned": images_scanned,
        "pinned_binary_checks": pinned_checks,
        "remediation": {
            "attempted": rem["attempted"],
            "before_fixable": rem["before_fixable"],
            "after_fixable": rem["after_fixable"],
            "actions": rem["actions"],
            "failures": rem["failures"],
            "reverted": rem["reverted"],
            "touched_files": touched_files,
            "fixed_count": len(fixed_findings),
        },
        "should_open_pr": should_open_pr,
        "should_open_issue": should_open_issue,
        "pr_title": pr_title,
        "issue_title": ISSUE_TITLE,
        "findings": [f.to_dict() for f in final_findings],
        "fixed_findings": [f.to_dict() for f in fixed_findings],
    }

    (out_dir / "cve-report.json").write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    (out_dir / "cve-summary.md").write_text(render_summary_md(report, final_findings))
    (out_dir / "cve-watch.sarif").write_text(json.dumps(build_sarif(final_findings), indent=2) + "\n")
    (out_dir / "cve-touched-files.txt").write_text(
        ("\n".join(touched_files) + "\n") if touched_files else ""
    )
    if should_open_pr:
        (out_dir / "cve-pr-body.md").write_text(render_pr_body(fixed_findings, rem, target_branch))
    if should_open_issue:
        (out_dir / "cve-issue-body.md").write_text(render_issue_body(manual_findings, rem["failures"], target_branch))

    write_github_outputs(
        out_dir / "cve-watch-outputs.env",
        {
            "target_branch": target_branch,
            "should_open_pr": "true" if should_open_pr else "false",
            "should_open_issue": "true" if should_open_issue else "false",
            "pr_title": pr_title,
            "fixable_critical": str(counts["fixable_critical"]),
            "fixable_high": str(counts["fixable_high"]),
            "manual_count": str(len(manual_findings)),
        },
    )
    print(f"CVE-Watch finished: counts={counts} should_open_pr={should_open_pr} should_open_issue={should_open_issue}")
    return 0


def _gh_rest(
    method: str,
    api_base: str,
    path: str,
    token: str,
    payload: dict[str, Any] | None = None,
    timeout: int = 30,
) -> tuple[int, Any]:
    url = f"{api_base.rstrip('/')}/{path.lstrip('/')}"
    headers = {
        "Accept": "application/vnd.github+json",
        "Authorization": f"Bearer {token}",
        "X-GitHub-Api-Version": "2022-11-28",
        "User-Agent": "ovpt-cve-watch/1.1",
    }
    body = None
    if payload is not None:
        body = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            try:
                return resp.status, json.loads(raw) if raw else None
            except json.JSONDecodeError:
                return resp.status, raw
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8", errors="replace") if exc.fp else ""
        try:
            return exc.code, json.loads(raw) if raw else {}
        except json.JSONDecodeError:
            return exc.code, raw


def _ensure_gh_label(api_base: str, repo: str, token: str, name: str, color: str, description: str) -> None:
    st, _ = _gh_rest(
        "POST",
        api_base,
        f"repos/{repo}/labels",
        token,
        {"name": name, "color": color, "description": description},
    )
    if st == 422:
        _gh_rest(
            "PATCH",
            api_base,
            f"repos/{repo}/labels/{urllib.parse.quote(name, safe='')}",
            token,
            {"color": color, "description": description},
        )


def _enable_pr_auto_merge_graphql(
    api_base: str,
    token: str,
    pr_node_id: str,
    merge_method: str = "SQUASH",
) -> bool:
    if not pr_node_id:
        return False
    method = str(merge_method).strip().upper()
    if method not in VALID_MERGE_METHODS:
        raise ValueError(f"Unsupported merge_method: {merge_method!r} (expected MERGE|SQUASH|REBASE)")
    query = (
        "mutation($id: ID!) { "
        f"enablePullRequestAutoMerge(input: {{pullRequestId: $id, mergeMethod: {method}}}) "
        "{ pullRequest { number } } }"
    )
    st, data = _gh_rest("POST", api_base, "graphql", token, {"query": query, "variables": {"id": pr_node_id}})
    if st != 200 or not isinstance(data, dict) or data.get("errors"):
        return False
    return True


def cmd_sync_pr(args: argparse.Namespace) -> int:
    token = os.environ.get("GH_TOKEN", "").strip()
    if not token:
        print("ERROR: GH_TOKEN absent for sync-pr", file=sys.stderr)
        return 1
    repo = args.repo.strip()
    owner = repo.split("/", 1)[0]
    api_base = args.api_url.strip()
    base_branch = args.base.strip()
    head_branch = args.head.strip()
    title = args.title.strip()
    body = Path(args.body_file).read_text(encoding="utf-8") if Path(args.body_file).is_file() else ""

    q = urllib.parse.urlencode({"state": "open", "base": base_branch, "head": f"{owner}:{head_branch}"})
    st, prs = _gh_rest("GET", api_base, f"repos/{repo}/pulls?{q}", token)
    if st != 200 or not isinstance(prs, list):
        print(f"ERROR: list PRs failed HTTP {st}", file=sys.stderr)
        return 1

    existing = prs[0] if prs else None
    if args.check_only:
        print(str(existing["number"]) if existing else "")
        return 0

    _ensure_gh_label(api_base, repo, token, "security", "d73a4a", "Security fixes and audits")
    _ensure_gh_label(api_base, repo, token, "automated-cve", "fbca04", "Automated CVE-Watch remediation PR")

    if existing:
        pr_num = int(existing["number"])
        st, pr_obj = _gh_rest(
            "PATCH",
            api_base,
            f"repos/{repo}/pulls/{pr_num}",
            token,
            {"title": title, "body": body},
        )
        if st not in (200, 201) or not isinstance(pr_obj, dict):
            print(f"ERROR: update PR #{pr_num} failed HTTP {st}", file=sys.stderr)
            return 1
        pr_node_id = str(pr_obj.get("node_id") or existing.get("node_id") or "")
        print(f"Updated PR #{pr_num}")
    else:
        st, pr_obj = _gh_rest(
            "POST",
            api_base,
            f"repos/{repo}/pulls",
            token,
            {"title": title, "head": head_branch, "base": base_branch, "body": body},
        )
        if st not in (200, 201) or not isinstance(pr_obj, dict):
            print(f"ERROR: create PR failed HTTP {st}", file=sys.stderr)
            return 1
        pr_num = int(pr_obj["number"])
        pr_node_id = str(pr_obj.get("node_id") or "")
        print(f"Created PR #{pr_num}")

    _gh_rest(
        "POST",
        api_base,
        f"repos/{repo}/issues/{pr_num}/labels",
        token,
        {"labels": ["security", "automated-cve"]},
    )

    if args.auto_merge == "true":
        if not _enable_pr_auto_merge_graphql(api_base, token, pr_node_id):
            print("::warning::Auto-merge indisponible (activer Allow auto-merge et les checks requis).")
    return 0


def cmd_sync_promote_pr(args: argparse.Namespace) -> int:
    token = os.environ.get("GH_TOKEN", "").strip()
    if not token:
        print("ERROR: GH_TOKEN absent for sync-promote-pr", file=sys.stderr)
        return 1
    repo = args.repo.strip()
    if "/" not in repo:
        print(f"ERROR: invalid repo {repo!r} for sync-promote-pr", file=sys.stderr)
        return 1
    owner = repo.split("/", 1)[0]
    api_base = args.api_url.strip()
    head_branch = args.head.strip()
    base_branch = args.base.strip()
    if not head_branch or not base_branch or head_branch == base_branch:
        print(
            f"ERROR: fail-closed sync-promote-pr requires distinct non-empty head/base (got head={head_branch!r}, base={base_branch!r})",
            file=sys.stderr,
        )
        return 1

    base_q = urllib.parse.quote(base_branch, safe="/")
    head_q = urllib.parse.quote(head_branch, safe="/")
    st, cmp_obj = _gh_rest("GET", api_base, f"repos/{repo}/compare/{base_q}...{head_q}", token)
    if st != 200 or not isinstance(cmp_obj, dict):
        print(f"ERROR: compare {base_branch}...{head_branch} failed HTTP {st}", file=sys.stderr)
        return 1
    ahead_by = int(cmp_obj.get("ahead_by") or 0)
    if ahead_by <= 0:
        print(f"No-op: {head_branch} is not ahead of {base_branch} (ahead_by={ahead_by}); skipping promote PR.")
        return 0

    q = urllib.parse.urlencode({"state": "open", "base": base_branch, "head": f"{owner}:{head_branch}"})
    st, prs = _gh_rest("GET", api_base, f"repos/{repo}/pulls?{q}", token)
    if st != 200 or not isinstance(prs, list):
        print(f"ERROR: list promote PRs failed HTTP {st}", file=sys.stderr)
        return 1
    existing = prs[0] if prs else None

    label = args.label.strip() or "automated-cve-promote"
    title = args.title.strip() or f"chore(security): promote {head_branch} -> {base_branch}"
    body_path = Path(args.body_file) if args.body_file else None
    if body_path is not None and body_path.is_file():
        body = body_path.read_text(encoding="utf-8")
    else:
        body = (
            "<!-- cve-watch-promote-pr -->\n"
            f"## Promotion automatique `{head_branch}` -> `{base_branch}`\n\n"
            f"- Commits en avance sur `{base_branch}` : **{ahead_by}**\n"
            f"- Fusion uniquement en mode `MERGE` une fois 100 % des checks CI au VERT (branche `{head_branch}` préservée).\n"
        )

    _ensure_gh_label(api_base, repo, token, "security", "d73a4a", "Security fixes and audits")
    _ensure_gh_label(api_base, repo, token, label, "0e8a16", "Automated CVE-Watch dev -> main promotion PR")
    labels = list(dict.fromkeys(["security", label]))

    if existing:
        pr_num = int(existing["number"])
        st, pr_obj = _gh_rest(
            "PATCH",
            api_base,
            f"repos/{repo}/pulls/{pr_num}",
            token,
            {"title": title, "body": body},
        )
        if st not in (200, 201) or not isinstance(pr_obj, dict):
            print(f"ERROR: update promote PR #{pr_num} failed HTTP {st}", file=sys.stderr)
            return 1
        pr_node_id = str(pr_obj.get("node_id") or existing.get("node_id") or "")
        print(f"Updated promote PR #{pr_num} ({head_branch} -> {base_branch})")
    else:
        st, pr_obj = _gh_rest(
            "POST",
            api_base,
            f"repos/{repo}/pulls",
            token,
            {"title": title, "head": head_branch, "base": base_branch, "body": body},
        )
        if st not in (200, 201) or not isinstance(pr_obj, dict):
            print(f"ERROR: create promote PR failed HTTP {st}", file=sys.stderr)
            return 1
        pr_num = int(pr_obj["number"])
        pr_node_id = str(pr_obj.get("node_id") or "")
        print(f"Created promote PR #{pr_num} ({head_branch} -> {base_branch})")

    _gh_rest(
        "POST",
        api_base,
        f"repos/{repo}/issues/{pr_num}/labels",
        token,
        {"labels": labels},
    )

    if args.auto_merge == "true":
        if not _enable_pr_auto_merge_graphql(api_base, token, pr_node_id, merge_method="MERGE"):
            print("::warning::Auto-merge MERGE indisponible pour la PR de promotion (vérifier Allow auto-merge et les checks requis).")
    return 0


def cmd_sync_issue(args: argparse.Namespace) -> int:
    token = os.environ.get("GH_TOKEN", "").strip()
    if not token:
        print("::warning::GH_TOKEN absent — synchronisation issue ignorée.")
        return 0
    repo = args.repo.strip()
    api_base = args.api_url.strip()
    title = args.title.strip() or ISSUE_TITLE
    should_open = args.should_open == "true"
    body_path = Path(args.body_file) if args.body_file else None

    st, issues = _gh_rest("GET", api_base, f"repos/{repo}/issues?state=open&per_page=50", token)
    if st != 200 or not isinstance(issues, list):
        print(f"::warning::Impossible de lister les issues (HTTP {st}).")
        return 0

    existing = next((it for it in issues if isinstance(it, dict) and "pull_request" not in it and it.get("title") == title), None)
    if should_open and body_path is not None and body_path.is_file():
        new_body = body_path.read_text(encoding="utf-8")
        _ensure_gh_label(api_base, repo, token, "security", "d73a4a", "Security fixes and audits")
        _ensure_gh_label(api_base, repo, token, "cve-watch", "0075ca", "Tracked by CVE-Watch")
        if existing:
            num = int(existing["number"])
            if str(existing.get("body") or "") != new_body:
                st_u, _ = _gh_rest(
                    "PATCH",
                    api_base,
                    f"repos/{repo}/issues/{num}",
                    token,
                    {"body": new_body, "labels": ["security", "cve-watch"]},
                )
                if st_u not in (200, 201):
                    print(f"::warning::Impossible de mettre à jour l'issue #{num} (HTTP {st_u}).")
                else:
                    print(f"Updated issue #{num}")
            else:
                print(f"Issue #{num} déjà à jour.")
        else:
            st_c, _ = _gh_rest(
                "POST",
                api_base,
                f"repos/{repo}/issues",
                token,
                {"title": title, "body": new_body, "labels": ["security", "cve-watch"]},
            )
            if st_c not in (200, 201):
                st_c2, _ = _gh_rest("POST", api_base, f"repos/{repo}/issues", token, {"title": title, "body": new_body})
                if st_c2 not in (200, 201):
                    print(f"::warning::Impossible de créer l'issue dédupliquée (HTTP {st_c2}).")
    elif existing:
        num = int(existing["number"])
        _gh_rest(
            "POST",
            api_base,
            f"repos/{repo}/issues/{num}/comments",
            token,
            {"body": "Toutes les vulnérabilités manuelles/non corrigées sont revenues à 0. Fermeture automatique par CVE-Watch."},
        )
        _gh_rest("PATCH", api_base, f"repos/{repo}/issues/{num}", token, {"state": "closed"})
        print(f"Closed issue #{num}")
    return 0


def cmd_next_tag(args: argparse.Namespace) -> int:
    tags = [ln.strip() for ln in sys.stdin.read().splitlines() if ln.strip()]
    print(compute_next_tag(tags))
    return 0


def cmd_validate(args: argparse.Namespace) -> int:
    errors = validate_repo(Path(args.repo_root).resolve())
    if errors:
        for e in errors:
            print(f"ERROR: {e}", file=sys.stderr)
        return 1
    print("CVE-Watch config & workflows validation: OK")
    return 0


def cmd_diff_same(args: argparse.Namespace) -> int:
    same = is_diff_identical_to_branch(Path(args.repo_root).resolve(), args.head_ref, args.remote_ref)
    print("true" if same else "false")
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="CVE-Watch canonical runner")
    sub = p.add_subparsers(dest="command", required=True)

    r = sub.add_parser("run", help="Scan (and optionally remediate) repository")
    r.add_argument("--config", default=".github/cve-watch.json")
    r.add_argument("--repo-root", default=".")
    r.add_argument("--out-dir", default=os.environ.get("RUNNER_TEMP", "/tmp"))
    r.add_argument("--tools-dir", default=os.path.join(os.environ.get("RUNNER_TEMP", "/tmp"), "cve-tools"))
    r.add_argument("--dry-run", action="store_true")
    r.add_argument("--force-rebuild", action="store_true")
    r.add_argument("--fallback-no-bot-token", action="store_true")
    r.set_defaults(func=cmd_run)

    nt = sub.add_parser("next-tag", help="Compute next aligned CalVer vYY.MM.DD.FIX tag from stdin")
    nt.set_defaults(func=cmd_next_tag)

    v = sub.add_parser("validate", help="Validate .github/cve-watch.json and workflows")
    v.add_argument("--repo-root", default=".")
    v.set_defaults(func=cmd_validate)

    ds = sub.add_parser("diff-same", help="Check whether HEAD tree matches remote branch tree")
    ds.add_argument("--repo-root", default=".")
    ds.add_argument("--head-ref", default="HEAD")
    ds.add_argument("--remote-ref", required=True)
    ds.set_defaults(func=cmd_diff_same)

    sp = sub.add_parser("sync-pr", help="Create or update deduplicated sec/cve-watch PR via GitHub REST API (no gh CLI)")
    sp.add_argument("--api-url", default="https://api.github.com")
    sp.add_argument("--repo", required=True)
    sp.add_argument("--base", required=True)
    sp.add_argument("--head", default=PR_BRANCH)
    sp.add_argument("--title", default="")
    sp.add_argument("--body-file", default="")
    sp.add_argument("--auto-merge", default="false")
    sp.add_argument("--check-only", action="store_true")
    sp.set_defaults(func=cmd_sync_pr)

    spp = sub.add_parser(
        "sync-promote-pr",
        help="Create or update idempotent dev -> main promotion PR via GitHub REST API (MERGE auto-merge only, no gh CLI)",
    )
    spp.add_argument("--api-url", default="https://api.github.com")
    spp.add_argument("--repo", required=True)
    spp.add_argument("--head", default="dev")
    spp.add_argument("--base", default="main")
    spp.add_argument("--title", default="")
    spp.add_argument("--body-file", default="")
    spp.add_argument("--label", default="automated-cve-promote")
    spp.add_argument("--auto-merge", default="false")
    spp.set_defaults(func=cmd_sync_promote_pr)

    si = sub.add_parser("sync-issue", help="Create, update or close deduplicated CVE-Watch issue via GitHub REST API (no gh CLI)")
    si.add_argument("--api-url", default="https://api.github.com")
    si.add_argument("--repo", required=True)
    si.add_argument("--title", default=ISSUE_TITLE)
    si.add_argument("--should-open", default="false")
    si.add_argument("--body-file", default="")
    si.set_defaults(func=cmd_sync_issue)
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    return int(args.func(args))


if __name__ == "__main__":
    sys.exit(main())
