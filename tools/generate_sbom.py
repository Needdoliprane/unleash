#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Generate deterministic CycloneDX 1.5 SBOM, THIRD-PARTY-LICENSES, and source-package inputs.

Authorities: ADR-14 (Q-06, Q-16), INV-046, INV-049, INV-055, EXT-OSS, EXT-DIST.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path, PurePosixPath
from typing import Any, Protocol
from urllib.parse import quote

try:
    import tomllib  # type: ignore[import-not-found]
except ModuleNotFoundError:  # Python 3.9 / 3.10 fallback
    tomllib = None  # type: ignore[assignment]

TOOL_NAME = "tools/generate_sbom.py"
TOOL_VERSION = "1.1.0"
DEFAULT_TIMESTAMP = "1970-01-01T00:00:00Z"
CYCLONEDX_SCHEMA = "http://cyclonedx.org/schema/bom-1.5.schema.json"

SBOM_REL_PATH = Path("qualification/packaging/sbom.cdx.json")
NOTICES_REL_PATH = Path("qualification/packaging/THIRD-PARTY-LICENSES")
CARGO_TOML_REL = "Cargo.toml"
CARGO_LOCK_REL = "Cargo.lock"
GUI_PACKAGE_JSON_REL = "apps/gui-renderer/package.json"
PNPM_LOCK_REL = "apps/gui-renderer/pnpm-lock.yaml"
DENY_TOML_REL = "deny.toml"
LICENSE_REL = "LICENSE"
NOTICE_REL = "NOTICE"
SKILLS_LOCK_REL = "skills-lock.json"
AGENT_LICENSES_DIR_REL = ".agents/licenses"

LOCK_FILENAMES = {"Cargo.lock", "pnpm-lock.yaml"}

# SRI prefix -> (CycloneDX hash algorithm, expected decoded byte length)
SRI_SPECS: dict[str, tuple[str, int]] = {
    "sha512": ("SHA-512", 64),
    "sha384": ("SHA-384", 48),
    "sha256": ("SHA-256", 32),
}

SKIP_DIR_NAMES = {"target", "node_modules", "dist", "__pycache__", ".git"}


class InputSource(Protocol):
    """Abstraction over a working tree or a specific Git commit."""

    def exists(self, rel_path: str) -> bool: ...

    def read_bytes(self, rel_path: str) -> bytes: ...

    def read_text(self, rel_path: str) -> str: ...

    def list_dir_files(self, rel_dir: str) -> list[str]: ...


class WorktreeSource:
    """Read packaging inputs from a local checkout directory."""

    def __init__(self, repo_root: Path) -> None:
        self.repo_root = repo_root.resolve()

    def exists(self, rel_path: str) -> bool:
        return (self.repo_root / rel_path).is_file()

    def read_bytes(self, rel_path: str) -> bytes:
        return (self.repo_root / rel_path).read_bytes()

    def read_text(self, rel_path: str) -> str:
        return self.read_bytes(rel_path).decode("utf-8")

    def list_dir_files(self, rel_dir: str) -> list[str]:
        directory = self.repo_root / rel_dir
        if not directory.is_dir():
            return []
        return sorted(
            p.relative_to(self.repo_root).as_posix()
            for p in directory.iterdir()
            if p.is_file()
        )


class GitCommitSource:
    """Read all packaging inputs exclusively from a pinned Git commit object."""

    def __init__(self, repo_root: Path, commit: str) -> None:
        self.repo_root = repo_root.resolve()
        self.commit = commit
        raw_paths = (
            subprocess.check_output(
                ["git", "ls-tree", "-r", "--name-only", commit],
                cwd=self.repo_root,
            )
            .decode("utf-8")
            .splitlines()
        )
        self._sorted_paths = sorted(raw_paths)
        self._paths = set(self._sorted_paths)
        self._cache: dict[str, bytes] = {}

    @property
    def tracked_paths(self) -> list[str]:
        return self._sorted_paths

    def exists(self, rel_path: str) -> bool:
        return rel_path in self._paths

    def read_bytes(self, rel_path: str) -> bytes:
        if rel_path not in self._paths:
            raise FileNotFoundError(f"{rel_path} not present in commit {self.commit}")
        cached = self._cache.get(rel_path)
        if cached is not None:
            return cached
        blob = subprocess.check_output(
            ["git", "show", f"{self.commit}:{rel_path}"],
            cwd=self.repo_root,
        )
        self._cache[rel_path] = blob
        return blob

    def read_text(self, rel_path: str) -> str:
        return self.read_bytes(rel_path).decode("utf-8")

    def list_dir_files(self, rel_dir: str) -> list[str]:
        prefix = rel_dir.rstrip("/") + "/"
        return [
            p
            for p in self._sorted_paths
            if p.startswith(prefix) and "/" not in p[len(prefix) :]
        ]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _strip_toml_comment(line: str) -> str:
    """Strip an unquoted TOML `#` comment from a single line."""
    in_double = False
    in_single = False
    escaped = False
    for idx, ch in enumerate(line):
        if escaped:
            escaped = False
            continue
        if in_double:
            if ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
            elif ch == "'":
                in_single = True
            elif ch == "#":
                return line[:idx]
    return line


def _unquote_toml_string(raw: str) -> str:
    raw = raw.strip()
    if len(raw) >= 2 and raw[0] == '"' and raw[-1] == '"':
        return json.loads(raw)
    if len(raw) >= 2 and raw[0] == "'" and raw[-1] == "'":
        return raw[1:-1]
    return raw


def _parse_cargo_lock_fallback(text: str) -> list[dict[str, Any]]:
    """Pure-Python parser for Cargo.lock [[package]] entries (Python 3.9+ safe)."""
    packages: list[dict[str, Any]] = []
    current: dict[str, Any] | None = None
    in_array = False
    kv_re = re.compile(r"^\s*(name|version|source|checksum)\s*=\s*(.+)$")

    for raw_line in text.splitlines():
        line = _strip_toml_comment(raw_line).strip()
        if not line:
            continue
        if in_array:
            if "]" in line:
                in_array = False
            continue
        if line == "[[package]]":
            current = {}
            packages.append(current)
            continue
        if line.startswith("["):
            current = None
            continue
        if current is None:
            continue
        if "=" in line:
            _, rhs = line.split("=", 1)
            rhs = rhs.strip()
            if rhs.startswith("[") and not rhs.endswith("]"):
                in_array = True
                continue
        m = kv_re.match(line)
        if m:
            current[m.group(1)] = _unquote_toml_string(m.group(2))

    return packages


def parse_cargo_lock_text(raw: str) -> list[dict[str, Any]]:
    if tomllib is not None:
        data = tomllib.loads(raw)
        packages = data.get("package", [])
    else:
        packages = _parse_cargo_lock_fallback(raw)

    result: list[dict[str, Any]] = []
    for pkg in packages:
        name = str(pkg["name"])
        version = str(pkg["version"])
        source = pkg.get("source")
        checksum = pkg.get("checksum")
        scope = "external" if source else "workspace"
        entry: dict[str, Any] = {
            "ecosystem": "cargo",
            "name": name,
            "version": version,
            "scope": scope,
            "source": str(source) if source else None,
            "hashes": [],
        }
        if checksum:
            entry["hashes"].append({"alg": "SHA-256", "content": str(checksum).lower()})
        result.append(entry)
    return result


def parse_cargo_lock(path: Path) -> list[dict[str, Any]]:
    return parse_cargo_lock_text(path.read_text(encoding="utf-8"))


def _parse_workspace_manifest_text(raw: str) -> dict[str, Any]:
    """Extract workspace version, license, members, and excludes from root Cargo.toml."""
    if tomllib is not None:
        data = tomllib.loads(raw)
        ws = data.get("workspace", {})
        ws_pkg = ws.get("package", {})
        pkg = data.get("package", {})
        return {
            "version": str(ws_pkg.get("version") or pkg.get("version") or "0.0.0"),
            "license": str(ws_pkg.get("license") or pkg.get("license") or "Apache-2.0"),
            "members": [str(m) for m in ws.get("members", [])],
            "exclude": [str(e) for e in ws.get("exclude", [])],
        }

    section = ""
    version = "0.0.0"
    license_id = "Apache-2.0"
    members: list[str] = []
    exclude: list[str] = []
    active_list: list[str] | None = None
    version_re = re.compile(r"^\s*version\s*=\s*(.+)$")
    license_re = re.compile(r"^\s*license\s*=\s*(.+)$")
    list_re = re.compile(r"^\s*(members|exclude)\s*=\s*\[(.*)$")

    for raw_line in raw.splitlines():
        line = _strip_toml_comment(raw_line).strip()
        if not line:
            continue
        if active_list is not None:
            for item in re.findall(r'"([^"]+)"', line):
                active_list.append(item)
            if "]" in line:
                active_list = None
            continue
        if line.startswith("["):
            section = line
            continue
        if section == "[workspace]":
            m_list = list_re.match(line)
            if m_list:
                target = members if m_list.group(1) == "members" else exclude
                rest = m_list.group(2)
                for item in re.findall(r'"([^"]+)"', rest):
                    target.append(item)
                if "]" not in rest:
                    active_list = target
        elif section in {"[workspace.package]", "[package]"}:
            m_ver = version_re.match(line)
            if m_ver:
                version = _unquote_toml_string(m_ver.group(1))
            m_lic = license_re.match(line)
            if m_lic:
                license_id = _unquote_toml_string(m_lic.group(1))

    return {
        "version": version,
        "license": license_id,
        "members": members,
        "exclude": exclude,
    }


def _parse_member_crate_manifest_text(raw: str, workspace_license: str) -> tuple[str | None, str]:
    """Extract (package.name, resolved license) from a workspace member Cargo.toml."""
    if tomllib is not None:
        data = tomllib.loads(raw)
        pkg = data.get("package", {})
        name = str(pkg["name"]) if "name" in pkg else None
        lic = pkg.get("license")
        if isinstance(lic, dict) and lic.get("workspace") is True:
            return name, workspace_license
        if isinstance(lic, str):
            return name, lic
        return name, workspace_license

    in_pkg = False
    name = None
    license_id = workspace_license
    name_re = re.compile(r"^\s*name\s*=\s*(.+)$")
    lic_ws_re = re.compile(r"^\s*license\.workspace\s*=\s*true\s*$")
    lic_str_re = re.compile(r"^\s*license\s*=\s*(.+)$")

    for raw_line in raw.splitlines():
        line = _strip_toml_comment(raw_line).strip()
        if not line:
            continue
        if line.startswith("["):
            in_pkg = line == "[package]"
            continue
        if not in_pkg:
            continue
        m_name = name_re.match(line)
        if m_name:
            name = _unquote_toml_string(m_name.group(1))
            continue
        if lic_ws_re.match(line):
            license_id = workspace_license
            continue
        m_lic = lic_str_re.match(line)
        if m_lic and not m_lic.group(1).strip().startswith("{"):
            license_id = _unquote_toml_string(m_lic.group(1))

    return name, license_id


def _parse_deny_license_allowlist_text(raw: str) -> list[str]:
    if tomllib is not None:
        data = tomllib.loads(raw)
        return [str(x) for x in data.get("licenses", {}).get("allow", [])]

    in_licenses = False
    in_allow = False
    allowed: list[str] = []
    allow_re = re.compile(r"^\s*allow\s*=\s*\[(.*)$")

    for raw_line in raw.splitlines():
        line = _strip_toml_comment(raw_line).strip()
        if not line:
            continue
        if line.startswith("["):
            in_licenses = line == "[licenses]"
            in_allow = False
            continue
        if not in_licenses:
            continue
        if not in_allow:
            m = allow_re.match(line)
            if m:
                rest = m.group(1)
                for item in re.findall(r'"([^"]+)"', rest):
                    allowed.append(item)
                if "]" not in rest:
                    in_allow = True
            continue
        for item in re.findall(r'"([^"]+)"', line):
            allowed.append(item)
        if "]" in line:
            in_allow = False
    return allowed


def _decode_sri(sri: str) -> dict[str, str]:
    """Decode an SRI integrity string (sha512-/sha384-/sha256-) and validate byte length."""
    sri = sri.strip().strip("'\"")
    if "-" not in sri:
        raise ValueError(f"invalid SRI integrity string: {sri!r}")
    alg_key, b64_digest = sri.split("-", 1)
    spec = SRI_SPECS.get(alg_key.lower())
    if spec is None:
        raise ValueError(f"unsupported SRI hash algorithm: {alg_key!r}")
    cdx_alg, expected_bytes = spec
    raw_bytes = base64.b64decode(b64_digest, validate=True)
    if len(raw_bytes) != expected_bytes:
        raise ValueError(
            f"unexpected decoded length for {alg_key}: got {len(raw_bytes)} bytes, expected {expected_bytes}"
        )
    return {"alg": cdx_alg, "content": raw_bytes.hex()}


def _split_pnpm_package_key(key: str) -> tuple[str, str]:
    key = key.strip()
    if len(key) >= 2 and key[0] == key[-1] and key[0] in {"'", '"'}:
        key = key[1:-1]
    paren_idx = key.find("(")
    if paren_idx != -1:
        key = key[:paren_idx]
    at_idx = key.rfind("@")
    if at_idx <= 0:
        raise ValueError(f"cannot split pnpm package key {key!r}")
    return key[:at_idx], key[at_idx + 1 :]


def parse_pnpm_lock_text(raw: str) -> list[dict[str, Any]]:
    """Pure-Python parser for pnpm-lock.yaml v9 packages: section."""
    packages: list[dict[str, Any]] = []
    in_packages = False
    in_resolution = False
    current: dict[str, Any] | None = None

    for raw_line in raw.splitlines():
        if not in_packages:
            if raw_line == "packages:":
                in_packages = True
            continue

        if raw_line and not raw_line.startswith(" ") and not raw_line.startswith("#"):
            break

        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue

        indent = len(raw_line) - len(raw_line.lstrip(" "))
        if indent == 2 and stripped.endswith(":"):
            in_resolution = False
            name, version = _split_pnpm_package_key(stripped[:-1])
            current = {
                "ecosystem": "npm",
                "name": name,
                "version": version,
                "scope": "external",
                "source": None,
                "hashes": [],
            }
            packages.append(current)
            continue

        if current is None:
            continue

        if indent == 4 and stripped.startswith("resolution:"):
            res_val = stripped[len("resolution:") :].strip()
            if res_val:
                in_resolution = False
                m = re.search(r"integrity:\s*([^\s,}]+)", res_val)
                if m:
                    current["hashes"].append(_decode_sri(m.group(1)))
            else:
                in_resolution = True
            continue

        if indent <= 4:
            in_resolution = False
            continue

        if in_resolution and stripped.startswith("integrity:"):
            sri_val = stripped[len("integrity:") :].strip()
            current["hashes"].append(_decode_sri(sri_val))

    return packages


def parse_pnpm_lock(path: Path) -> list[dict[str, Any]]:
    return parse_pnpm_lock_text(path.read_text(encoding="utf-8"))


def make_purl(ecosystem: str, name: str, version: str) -> str:
    # Per Package URL spec, '+' in SemVer build metadata must be percent-encoded as %2B.
    enc_ver = quote(version, safe=".-_")
    if ecosystem == "cargo":
        enc_name = quote(name, safe=".-_")
        return f"pkg:cargo/{enc_name}@{enc_ver}"
    if ecosystem == "npm":
        if name.startswith("@") and "/" in name:
            scope, pkg = name.split("/", 1)
            return f"pkg:npm/{quote(scope, safe='.-_')}/{quote(pkg, safe='.-_')}@{enc_ver}"
        return f"pkg:npm/{quote(name, safe='.-_')}@{enc_ver}"
    raise ValueError(f"unsupported ecosystem: {ecosystem}")


def _collect_workspace_licenses(source: InputSource, ws_manifest: dict[str, Any]) -> dict[str, str]:
    ws_license = ws_manifest["license"]
    licenses: dict[str, str] = {}
    for member in ws_manifest["members"]:
        member_toml = f"{member.rstrip('/')}/Cargo.toml"
        if not source.exists(member_toml):
            continue
        crate_name, crate_license = _parse_member_crate_manifest_text(
            source.read_text(member_toml),
            ws_license,
        )
        if crate_name:
            licenses[crate_name] = crate_license
    return licenses


def collect_components_from_source(source: InputSource) -> list[dict[str, Any]]:
    cargo_pkgs = parse_cargo_lock_text(source.read_text(CARGO_LOCK_REL))
    npm_pkgs = parse_pnpm_lock_text(source.read_text(PNPM_LOCK_REL))
    combined = cargo_pkgs + npm_pkgs

    seen: set[tuple[str, str, str]] = set()
    seen_purls: set[str] = set()
    for pkg in combined:
        key = (pkg["ecosystem"], pkg["name"], pkg["version"])
        if key in seen:
            raise ValueError(f"duplicate component detected: {key}")
        seen.add(key)
        purl = make_purl(pkg["ecosystem"], pkg["name"], pkg["version"])
        if purl in seen_purls:
            raise ValueError(f"duplicate PURL detected: {purl}")
        seen_purls.add(purl)
        pkg["purl"] = purl

    combined.sort(key=lambda p: (p["ecosystem"], p["name"], p["version"]))
    return combined


def collect_components(repo_root: Path) -> list[dict[str, Any]]:
    return collect_components_from_source(WorktreeSource(repo_root))


def build_sbom_from_source(
    source: InputSource,
    *,
    timestamp: str = DEFAULT_TIMESTAMP,
    component_version: str | None = None,
) -> dict[str, Any]:
    if not source.exists(LICENSE_REL):
        raise FileNotFoundError(f"missing required license file: {LICENSE_REL}")

    ws_manifest = _parse_workspace_manifest_text(source.read_text(CARGO_TOML_REL))
    ws_licenses = _collect_workspace_licenses(source, ws_manifest)
    components = collect_components_from_source(source)
    version = component_version or ws_manifest["version"]
    project_license = ws_manifest["license"]

    cargo_lock_sha = sha256_bytes(source.read_bytes(CARGO_LOCK_REL))
    pnpm_lock_sha = sha256_bytes(source.read_bytes(PNPM_LOCK_REL))

    gui_pkg_meta: str | None = None
    if source.exists(GUI_PACKAGE_JSON_REL):
        gui_pkg = json.loads(source.read_text(GUI_PACKAGE_JSON_REL))
        gui_name = gui_pkg.get("name", "@unleash/gui-renderer")
        gui_ver = gui_pkg.get("version", version)
        gui_pkg_meta = f"{gui_name}@{gui_ver}"

    cargo_workspace_count = sum(
        1 for c in components if c["ecosystem"] == "cargo" and c["scope"] == "workspace"
    )
    cargo_external_count = sum(
        1 for c in components if c["ecosystem"] == "cargo" and c["scope"] == "external"
    )
    npm_external_count = sum(1 for c in components if c["ecosystem"] == "npm")

    cdx_components: list[dict[str, Any]] = []
    for pkg in components:
        props = [
            {"name": "unleash:ecosystem", "value": pkg["ecosystem"]},
            {"name": "unleash:scope", "value": pkg["scope"]},
        ]
        if pkg["source"]:
            props.append({"name": "unleash:source", "value": pkg["source"]})

        cdx_comp: dict[str, Any] = {
            "type": "library",
            "bom-ref": pkg["purl"],
            "name": pkg["name"],
            "version": pkg["version"],
            "scope": "required",
            "purl": pkg["purl"],
        }
        if pkg["ecosystem"] == "cargo" and pkg["scope"] == "workspace":
            crate_lic = ws_licenses.get(pkg["name"], project_license)
            cdx_comp["licenses"] = [{"license": {"id": crate_lic}}]
        if pkg["hashes"]:
            cdx_comp["hashes"] = pkg["hashes"]
        cdx_comp["properties"] = props
        cdx_components.append(cdx_comp)

    excluded_desc = ", ".join(ws_manifest["exclude"]) if ws_manifest["exclude"] else "spikes"
    meta_properties = [
        {"name": "unleash:lockfile:Cargo.lock:sha256", "value": cargo_lock_sha},
        {
            "name": "unleash:lockfile:apps/gui-renderer/pnpm-lock.yaml:sha256",
            "value": pnpm_lock_sha,
        },
        {
            "name": "unleash:components:cargo:workspace",
            "value": str(cargo_workspace_count),
        },
        {
            "name": "unleash:components:cargo:external",
            "value": str(cargo_external_count),
        },
        {
            "name": "unleash:components:npm:external",
            "value": str(npm_external_count),
        },
        {
            "name": "unleash:sbom:generation_mode",
            "value": "lockfile-only-offline",
        },
        {
            "name": "unleash:sbom:third_party_license_resolution",
            "value": "pending-ext-oss",
        },
        {
            "name": "unleash:policy:cargo_deny_scope",
            "value": "cargo-only",
        },
        {
            "name": "unleash:sbom:excluded_scopes",
            "value": f"{excluded_desc} (excluded from Cargo workspace and V1 distribution)",
        },
    ]
    if gui_pkg_meta:
        meta_properties.append(
            {"name": "unleash:gui_renderer:package", "value": gui_pkg_meta}
        )

    return {
        "$schema": CYCLONEDX_SCHEMA,
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "tools": {
                "components": [
                    {
                        "type": "application",
                        "name": TOOL_NAME,
                        "version": TOOL_VERSION,
                    }
                ]
            },
            "component": {
                "type": "application",
                "bom-ref": "ovpt-unleash",
                "name": "ovpt-unleash",
                "version": version,
                "licenses": [{"license": {"id": project_license}}],
            },
            "properties": meta_properties,
        },
        "components": cdx_components,
    }


def build_sbom(
    repo_root: Path,
    *,
    timestamp: str = DEFAULT_TIMESTAMP,
    component_version: str | None = None,
) -> dict[str, Any]:
    return build_sbom_from_source(
        WorktreeSource(repo_root),
        timestamp=timestamp,
        component_version=component_version,
    )


def render_sbom_bytes_from_source(
    source: InputSource,
    *,
    timestamp: str = DEFAULT_TIMESTAMP,
    component_version: str | None = None,
) -> bytes:
    bom = build_sbom_from_source(
        source,
        timestamp=timestamp,
        component_version=component_version,
    )
    return (json.dumps(bom, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def render_sbom_bytes(
    repo_root: Path,
    *,
    timestamp: str = DEFAULT_TIMESTAMP,
    component_version: str | None = None,
) -> bytes:
    return render_sbom_bytes_from_source(
        WorktreeSource(repo_root),
        timestamp=timestamp,
        component_version=component_version,
    )


def render_third_party_licenses_bytes_from_source(
    source: InputSource,
    *,
    candidate_commit: str | None = None,
) -> bytes:
    if not source.exists(LICENSE_REL):
        raise FileNotFoundError(f"missing required license file: {LICENSE_REL}")

    ws_manifest = _parse_workspace_manifest_text(source.read_text(CARGO_TOML_REL))
    version = ws_manifest["version"]
    project_license = ws_manifest["license"]
    excluded_desc = ", ".join(ws_manifest["exclude"]) if ws_manifest["exclude"] else "spikes"

    allowlist = (
        _parse_deny_license_allowlist_text(source.read_text(DENY_TOML_REL))
        if source.exists(DENY_TOML_REL)
        else []
    )
    components = collect_components_from_source(source)
    cargo_ext = [c for c in components if c["ecosystem"] == "cargo" and c["scope"] == "external"]
    npm_ext = [c for c in components if c["ecosystem"] == "npm" and c["scope"] == "external"]

    lines: list[str] = []
    if candidate_commit is not None:
        lines.append(f"OVPT Unleash source candidate {candidate_commit}")
        lines.append("")
    lines.extend(
        [
            "OVPT Unleash — Third-Party Licenses and Component Inventory",
            "===========================================================",
            "",
            f"Product: ovpt-unleash (workspace version {version})",
            f"Project License: {project_license} (see LICENSE and NOTICE)",
            f"Generated by: {TOOL_NAME} (deterministic lockfile-only offline inventory)",
            "Authorities: ADR-14 (Q-06, Q-16), INV-046, INV-049, INV-055, EXT-OSS, EXT-DIST.",
            "Trademark Notice: 'OVPT' and 'Unleash' are not licensed under Apache-2.0 (see NOTICE / CONTRIBUTING.md).",
            "",
            "0. Scope, Provenance, and Honest Limits",
            "---------------------------------------",
            "- Generation mode (lockfile-only-offline): this file and the companion CycloneDX 1.5 SBOM provide",
            "  a complete, deterministic inventory of Cargo workspace/external crates (Cargo.lock) and GUI",
            "  renderer npm packages (apps/gui-renderer/pnpm-lock.yaml). Per-component resolution and bundling",
            "  of upstream third-party SPDX license texts remain pending external gate EXT-OSS (ADR-14).",
            "- cargo-deny scope (cargo-only): deny.toml enforces the SPDX allowlist below exclusively on Rust",
            "  Cargo crates. It does NOT cover npm packages from apps/gui-renderer/pnpm-lock.yaml.",
            f"- Excluded scopes: {excluded_desc}/ (including spikes/m0-04-contracts-knowledge/Cargo.lock) is",
            "  excluded from the Cargo workspace and out of scope for V1 distribution (though its lockfile",
            "  digest is tracked in source-lock-graph.json when assembling a repository source archive).",
            "- Distribution signing, notarization, and per-artifact binary SBOMs remain gated under EXT-DIST / EXT-OSS.",
            "",
            "1. Rust Dependency License Policy (deny.toml — cargo-only)",
            "----------------------------------------------------------",
            "Allowed SPDX licenses enforced by cargo-deny on Cargo crates (deny.toml [licenses].allow):",
        ]
    )
    for lic in allowlist:
        lines.append(f"  - {lic}")
    lines.extend(
        [
            "Disallowed licenses (ADR-14 Q-06): GPL, AGPL, statically linked LGPL, SSPL, BUSL, and non-commercial licenses.",
            "",
            "2. Embedded Third-Party Development Materials (NOTICE & .agents/licenses/)",
            "--------------------------------------------------------------------------",
        ]
    )

    if source.exists(NOTICE_REL):
        lines.append("NOTICE excerpt:")
        for nline in source.read_text(NOTICE_REL).splitlines():
            lines.append(f"  {nline}" if nline else "")
        lines.append("")

    if source.exists(SKILLS_LOCK_REL):
        skills_data = json.loads(source.read_text(SKILLS_LOCK_REL))
        skills = skills_data.get("skills", {})
        by_source: dict[tuple[str, str], int] = {}
        for entry in skills.values():
            key = (str(entry.get("source", "")), str(entry.get("commit", "")))
            by_source[key] = by_source.get(key, 0) + 1
        lines.append("Locked development skills (skills-lock.json):")
        for (src, commit_sha), count in sorted(by_source.items()):
            lines.append(f"  - {src} @ {commit_sha} ({count} skills)")
        lines.append("")

    for rel in source.list_dir_files(AGENT_LICENSES_DIR_REL):
        lines.append(f"--- {rel} ---")
        lines.extend(source.read_text(rel).splitlines())
        lines.append("")

    lines.extend(
        [
            f"3. External Rust Crates (Cargo.lock — {len(cargo_ext)} components)",
            "-----------------------------------------------------------------",
        ]
    )
    for comp in cargo_ext:
        digest = comp["hashes"][0]["content"] if comp["hashes"] else "none"
        lines.append(
            f"  - {comp['name']} {comp['version']} | {comp['purl']} | sha256:{digest}"
        )

    lines.extend(
        [
            "",
            f"4. External npm Packages (apps/gui-renderer/pnpm-lock.yaml — {len(npm_ext)} components)",
            "---------------------------------------------------------------------------------------",
        ]
    )
    for comp in npm_ext:
        if comp["hashes"]:
            alg_label = comp["hashes"][0]["alg"].lower().replace("-", "")
            digest_label = f"{alg_label}:{comp['hashes'][0]['content']}"
        else:
            digest_label = "none"
        lines.append(
            f"  - {comp['name']} {comp['version']} | {comp['purl']} | {digest_label}"
        )

    lines.append("")
    return ("\n".join(lines)).encode("utf-8")


def render_third_party_licenses_bytes(
    repo_root: Path,
    *,
    candidate_commit: str | None = None,
) -> bytes:
    return render_third_party_licenses_bytes_from_source(
        WorktreeSource(repo_root),
        candidate_commit=candidate_commit,
    )


def check_spdx(repo_root: Path) -> tuple[int, int, list[str]]:
    targets = [
        ("crates", "*.rs"),
        ("apps/gui-renderer/src", "*.ts"),
        ("apps/gui-renderer/src", "*.tsx"),
        ("tools", "*.py"),
    ]
    scanned = 0
    present = 0
    missing: list[str] = []

    for base_rel, pattern in targets:
        base_dir = repo_root / base_rel
        if not base_dir.is_dir():
            continue
        for path in sorted(base_dir.rglob(pattern)):
            if not path.is_file():
                continue
            rel = path.relative_to(repo_root)
            if any(part in SKIP_DIR_NAMES for part in rel.parts):
                continue
            scanned += 1
            head_lines = path.read_text(encoding="utf-8", errors="replace").splitlines()[:5]
            if any("SPDX-License-Identifier:" in line for line in head_lines):
                present += 1
            else:
                missing.append(rel.as_posix())

    missing.sort()
    return scanned, present, missing


def resolve_commit(repo_root: Path, commit_arg: str | None) -> str:
    ref = commit_arg or "HEAD"
    return (
        subprocess.check_output(
            ["git", "rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}"],
            cwd=repo_root,
        )
        .decode("ascii")
        .strip()
    )


def collect_commit_lock_sha256(git_source: GitCommitSource) -> dict[str, str]:
    """Compute SHA-256 of every Cargo.lock and pnpm-lock.yaml tracked in the Git commit."""
    lock_sha256: dict[str, str] = {}
    for rel in git_source.tracked_paths:
        parts = PurePosixPath(rel).parts
        if not parts or parts[-1] not in LOCK_FILENAMES:
            continue
        if parts[:2] in {
            (".claude", "worktrees"),
            (".claude", "cache"),
            (".claude", "evidence"),
            (".claude", "state"),
        }:
            continue
        lock_sha256[rel] = sha256_bytes(git_source.read_bytes(rel))
    return lock_sha256


def _get_bom_property(bom: dict[str, Any], prop_name: str) -> str | None:
    for prop in bom.get("metadata", {}).get("properties", []):
        if prop.get("name") == prop_name:
            return str(prop.get("value"))
    return None


def prepare_source_inputs(
    repo_root: Path,
    out_dir: Path,
    *,
    commit: str,
    timestamp: str = DEFAULT_TIMESTAMP,
) -> dict[str, str]:
    """Generate source-package.py inputs strictly from the pinned Git commit."""
    out_dir.mkdir(parents=True, exist_ok=True)
    git_source = GitCommitSource(repo_root, commit)

    bom = build_sbom_from_source(
        git_source,
        timestamp=timestamp,
        component_version=commit,
    )
    lock_sha256 = collect_commit_lock_sha256(git_source)

    # Explicit provenance parity check between SBOM metadata and source-lock-graph.json
    for lock_rel in (CARGO_LOCK_REL, PNPM_LOCK_REL):
        sbom_digest = _get_bom_property(bom, f"unleash:lockfile:{lock_rel}:sha256")
        graph_digest = lock_sha256.get(lock_rel)
        if sbom_digest is None or graph_digest is None or sbom_digest != graph_digest:
            raise ValueError(
                f"lockfile digest mismatch for {lock_rel} at commit {commit}: "
                f"sbom={sbom_digest!r}, graph={graph_digest!r}"
            )

    sbom_bytes = (json.dumps(bom, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    notices_bytes = render_third_party_licenses_bytes_from_source(
        git_source,
        candidate_commit=commit,
    )
    lock_graph = {
        "commit": commit,
        "lock_sha256": lock_sha256,
    }
    lock_graph_bytes = (json.dumps(lock_graph, indent=2, ensure_ascii=False) + "\n").encode("utf-8")

    files = {
        "sbom.source-candidate.cdx.json": sbom_bytes,
        "THIRD-PARTY-LICENSES.candidate": notices_bytes,
        "source-lock-graph.json": lock_graph_bytes,
    }
    digests: dict[str, str] = {}
    for name, content in files.items():
        (out_dir / name).write_bytes(content)
        digests[name] = sha256_bytes(content)
    return digests


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root directory (defaults to repo containing tools/)",
    )
    parser.add_argument(
        "--timestamp",
        default=DEFAULT_TIMESTAMP,
        help="Deterministic ISO-8601 UTC timestamp for CycloneDX metadata",
    )
    parser.add_argument(
        "--write",
        action="store_true",
        help="Write qualification/packaging/sbom.cdx.json and THIRD-PARTY-LICENSES",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify committed SBOM and THIRD-PARTY-LICENSES match byte-for-byte",
    )
    parser.add_argument(
        "--prepare-source-inputs",
        type=Path,
        metavar="DIR",
        help="Generate source-package.py metadata inputs strictly from a Git commit into DIR",
    )
    parser.add_argument(
        "--commit",
        default=None,
        help="Git commit SHA to pin for --prepare-source-inputs (defaults to HEAD)",
    )
    parser.add_argument(
        "--check-spdx",
        action="store_true",
        help="Report SPDX-License-Identifier header coverage across Rust, TS/TSX, and Python sources",
    )
    args = parser.parse_args(argv)

    if not (args.write or args.check or args.prepare_source_inputs or args.check_spdx):
        parser.error("specify at least one of --write, --check, --prepare-source-inputs, or --check-spdx")

    repo_root = args.root.resolve()
    exit_code = 0

    if args.write:
        sbom_bytes = render_sbom_bytes(repo_root, timestamp=args.timestamp)
        notices_bytes = render_third_party_licenses_bytes(repo_root)
        sbom_path = repo_root / SBOM_REL_PATH
        notices_path = repo_root / NOTICES_REL_PATH
        sbom_path.parent.mkdir(parents=True, exist_ok=True)
        sbom_path.write_bytes(sbom_bytes)
        notices_path.write_bytes(notices_bytes)
        bom = json.loads(sbom_bytes.decode("utf-8"))
        print(
            f"Wrote {SBOM_REL_PATH} ({len(bom['components'])} components, sha256={sha256_bytes(sbom_bytes)[:12]}) "
            f"and {NOTICES_REL_PATH} (sha256={sha256_bytes(notices_bytes)[:12]})"
        )

    if args.check:
        expected = {
            SBOM_REL_PATH: render_sbom_bytes(repo_root, timestamp=args.timestamp),
            NOTICES_REL_PATH: render_third_party_licenses_bytes(repo_root),
        }
        drifted = False
        for rel_path, expected_bytes in expected.items():
            full_path = repo_root / rel_path
            if not full_path.is_file():
                print(f"ERROR: missing generated artifact: {rel_path}", file=sys.stderr)
                drifted = True
                continue
            actual_bytes = full_path.read_bytes()
            if actual_bytes != expected_bytes:
                print(
                    f"ERROR: artifact drifted from lockfiles: {rel_path} "
                    f"(expected sha256={sha256_bytes(expected_bytes)}, actual sha256={sha256_bytes(actual_bytes)})",
                    file=sys.stderr,
                )
                drifted = True
        if drifted:
            exit_code = 1
        else:
            print("OK: qualification/packaging/sbom.cdx.json and THIRD-PARTY-LICENSES are up to date.")

    if args.prepare_source_inputs is not None:
        commit = resolve_commit(repo_root, args.commit)
        digests = prepare_source_inputs(
            repo_root,
            args.prepare_source_inputs.resolve(),
            commit=commit,
            timestamp=args.timestamp,
        )
        print(
            json.dumps(
                {"commit": commit, "inputs_dir": str(args.prepare_source_inputs), "sha256": digests},
                indent=2,
            )
        )

    if args.check_spdx:
        scanned, present, missing = check_spdx(repo_root)
        print(f"SPDX check summary: scanned: {scanned}, present: {present}, missing: {len(missing)}")
        for rel in missing:
            print(f"  MISSING SPDX: {rel}")
        if missing:
            exit_code = 1

    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
