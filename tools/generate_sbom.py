#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Generate deterministic CycloneDX 1.5 SBOM, THIRD-PARTY-LICENSES, and source-package inputs."""
from __future__ import annotations

import argparse
import base64
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Any
from urllib.parse import quote

try:
    import tomllib  # type: ignore[import-not-found]
except ModuleNotFoundError:  # Python 3.9 / 3.10 fallback
    tomllib = None  # type: ignore[assignment]

TOOL_NAME = "tools/generate_sbom.py"
TOOL_VERSION = "1.0.0"
DEFAULT_TIMESTAMP = "1970-01-01T00:00:00Z"
CYCLONEDX_SCHEMA = "http://cyclonedx.org/schema/bom-1.5.schema.json"

SBOM_REL_PATH = Path("qualification/packaging/sbom.cdx.json")
NOTICES_REL_PATH = Path("qualification/packaging/THIRD-PARTY-LICENSES")
CARGO_LOCK_REL = "Cargo.lock"
PNPM_LOCK_REL = "apps/gui-renderer/pnpm-lock.yaml"

SRI_ALG_MAP = {
    "sha512": "SHA-512",
    "sha384": "SHA-384",
    "sha256": "SHA-256",
    "sha1": "SHA-1",
}

SKIP_DIR_NAMES = {"target", "node_modules", "dist", "__pycache__", ".git"}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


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

    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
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
        if current is None or "=" not in line:
            continue

        key, val = line.split("=", 1)
        key = key.strip()
        val = val.strip()
        if val.startswith("[") and not val.endswith("]"):
            in_array = True
            continue
        if key in {"name", "version", "source", "checksum"}:
            current[key] = _unquote_toml_string(val)

    return packages


def parse_cargo_lock(path: Path) -> list[dict[str, Any]]:
    raw = path.read_text(encoding="utf-8")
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


def _parse_workspace_version(cargo_toml_path: Path) -> str:
    raw = cargo_toml_path.read_text(encoding="utf-8")
    if tomllib is not None:
        data = tomllib.loads(raw)
        ws_pkg = data.get("workspace", {}).get("package", {})
        if "version" in ws_pkg:
            return str(ws_pkg["version"])
        if "package" in data and "version" in data["package"]:
            return str(data["package"]["version"])
    in_ws_pkg = False
    for raw_line in raw.splitlines():
        line = raw_line.strip()
        if line.startswith("["):
            in_ws_pkg = line == "[workspace.package]"
            continue
        if in_ws_pkg and line.startswith("version"):
            _, val = line.split("=", 1)
            return _unquote_toml_string(val.split("#", 1)[0].strip())
    return "0.0.0"


def _parse_deny_license_allowlist(deny_toml_path: Path) -> list[str]:
    if not deny_toml_path.is_file():
        return []
    raw = deny_toml_path.read_text(encoding="utf-8")
    if tomllib is not None:
        data = tomllib.loads(raw)
        return [str(x) for x in data.get("licenses", {}).get("allow", [])]

    in_licenses = False
    in_allow = False
    allowed: list[str] = []
    for raw_line in raw.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            in_licenses = line == "[licenses]"
            in_allow = False
            continue
        if not in_licenses:
            continue
        if line.startswith("allow") and "=" in line:
            _, rest = line.split("=", 1)
            rest = rest.strip()
            if rest.startswith("["):
                in_allow = True
                for m in re.findall(r'"([^"]+)"', rest):
                    allowed.append(m)
                if "]" in rest:
                    in_allow = False
            continue
        if in_allow:
            code_part = line.split("#", 1)[0]
            for m in re.findall(r'"([^"]+)"', code_part):
                allowed.append(m)
            if "]" in code_part:
                in_allow = False
    return allowed


def _decode_sri(sri: str) -> dict[str, str]:
    sri = sri.strip().strip("'\"")
    if "-" not in sri:
        raise ValueError(f"invalid SRI integrity string: {sri!r}")
    alg_key, b64_digest = sri.split("-", 1)
    alg = SRI_ALG_MAP.get(alg_key.lower())
    if alg is None:
        raise ValueError(f"unsupported SRI hash algorithm: {alg_key!r}")
    digest_hex = base64.b64decode(b64_digest, validate=True).hex()
    return {"alg": alg, "content": digest_hex}


def _split_pnpm_package_key(key: str) -> tuple[str, str]:
    key = key.strip()
    if len(key) >= 2 and key[0] == key[-1] and key[0] in {"'", '"'}:
        key = key[1:-1]
    # Strip peer-dependency suffix if ever present (e.g. foo@1.0.0(bar@2.0.0))
    paren_idx = key.find("(")
    if paren_idx != -1:
        key = key[:paren_idx]
    at_idx = key.rfind("@")
    if at_idx <= 0:
        raise ValueError(f"cannot split pnpm package key {key!r}")
    return key[:at_idx], key[at_idx + 1 :]


def parse_pnpm_lock(path: Path) -> list[dict[str, Any]]:
    """Pure-Python parser for pnpm-lock.yaml v9 packages: section."""
    raw = path.read_text(encoding="utf-8")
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


def make_purl(ecosystem: str, name: str, version: str) -> str:
    enc_ver = quote(version, safe=".-_+")
    if ecosystem == "cargo":
        enc_name = quote(name, safe=".-_")
        return f"pkg:cargo/{enc_name}@{enc_ver}"
    if ecosystem == "npm":
        if name.startswith("@") and "/" in name:
            scope, pkg = name.split("/", 1)
            return f"pkg:npm/{quote(scope, safe='.-_')}/{quote(pkg, safe='.-_')}@{enc_ver}"
        return f"pkg:npm/{quote(name, safe='.-_')}@{enc_ver}"
    raise ValueError(f"unsupported ecosystem: {ecosystem}")


def collect_components(repo_root: Path) -> list[dict[str, Any]]:
    cargo_pkgs = parse_cargo_lock(repo_root / CARGO_LOCK_REL)
    npm_pkgs = parse_pnpm_lock(repo_root / PNPM_LOCK_REL)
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


def build_sbom(
    repo_root: Path,
    *,
    timestamp: str = DEFAULT_TIMESTAMP,
    component_version: str | None = None,
) -> dict[str, Any]:
    components = collect_components(repo_root)
    version = component_version or _parse_workspace_version(repo_root / "Cargo.toml")
    cargo_lock_sha = sha256_bytes((repo_root / CARGO_LOCK_REL).read_bytes())
    pnpm_lock_sha = sha256_bytes((repo_root / PNPM_LOCK_REL).read_bytes())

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
            cdx_comp["licenses"] = [{"license": {"id": "Apache-2.0"}}]
        if pkg["hashes"]:
            cdx_comp["hashes"] = pkg["hashes"]
        cdx_comp["properties"] = props
        cdx_components.append(cdx_comp)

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
                "licenses": [{"license": {"id": "Apache-2.0"}}],
            },
            "properties": [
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
            ],
        },
        "components": cdx_components,
    }


def render_sbom_bytes(
    repo_root: Path,
    *,
    timestamp: str = DEFAULT_TIMESTAMP,
    component_version: str | None = None,
) -> bytes:
    bom = build_sbom(
        repo_root,
        timestamp=timestamp,
        component_version=component_version,
    )
    return (json.dumps(bom, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def render_third_party_licenses_bytes(
    repo_root: Path,
    *,
    candidate_commit: str | None = None,
) -> bytes:
    components = collect_components(repo_root)
    version = _parse_workspace_version(repo_root / "Cargo.toml")
    allowlist = _parse_deny_license_allowlist(repo_root / "deny.toml")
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
            "Project License: Apache-2.0 (see LICENSE and NOTICE)",
            f"Generated by: {TOOL_NAME} (deterministic lockfile inventory)",
            "Trademark Notice: 'OVPT' and 'Unleash' are not licensed under Apache-2.0 (see NOTICE / CONTRIBUTING.md).",
            "",
            "1. Dependency License Policy (deny.toml)",
            "----------------------------------------",
            "Allowed SPDX licenses enforced by cargo-deny (deny.toml [licenses].allow):",
        ]
    )
    for lic in allowlist:
        lines.append(f"  - {lic}")
    lines.extend(
        [
            "Disallowed licenses (ADR-14 Q-06): GPL, AGPL, statically linked LGPL, SSPL, BUSL, and non-commercial licenses.",
            "Per-artifact binary SBOMs and signing/notarization remain gated under EXT-OSS / EXT-DIST.",
            "",
            "2. Embedded Third-Party Development Materials (NOTICE & .agents/licenses/)",
            "--------------------------------------------------------------------------",
        ]
    )

    notice_path = repo_root / "NOTICE"
    if notice_path.is_file():
        lines.append("NOTICE excerpt:")
        for nline in notice_path.read_text(encoding="utf-8").splitlines():
            lines.append(f"  {nline}" if nline else "")
        lines.append("")

    skills_lock_path = repo_root / "skills-lock.json"
    if skills_lock_path.is_file():
        skills_data = json.loads(skills_lock_path.read_text(encoding="utf-8"))
        skills = skills_data.get("skills", {})
        by_source: dict[tuple[str, str], int] = {}
        for entry in skills.values():
            key = (str(entry.get("source", "")), str(entry.get("commit", "")))
            by_source[key] = by_source.get(key, 0) + 1
        lines.append("Locked development skills (skills-lock.json):")
        for (src, commit_sha), count in sorted(by_source.items()):
            lines.append(f"  - {src} @ {commit_sha} ({count} skills)")
        lines.append("")

    licenses_dir = repo_root / ".agents" / "licenses"
    if licenses_dir.is_dir():
        for lic_file in sorted(licenses_dir.iterdir()):
            if not lic_file.is_file():
                continue
            rel = lic_file.relative_to(repo_root).as_posix()
            lines.append(f"--- {rel} ---")
            lines.extend(lic_file.read_text(encoding="utf-8").splitlines())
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
        digest = comp["hashes"][0]["content"] if comp["hashes"] else "none"
        lines.append(
            f"  - {comp['name']} {comp['version']} | {comp['purl']} | sha512:{digest}"
        )

    lines.append("")
    return ("\n".join(lines)).encode("utf-8")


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
            if any(part in SKIP_DIR_NAMES for part in path.parts):
                continue
            scanned += 1
            head_lines = path.read_text(encoding="utf-8", errors="replace").splitlines()[:5]
            if any("SPDX-License-Identifier:" in line for line in head_lines):
                present += 1
            else:
                missing.append(path.relative_to(repo_root).as_posix())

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


LOCK_FILENAMES = {"Cargo.lock", "pnpm-lock.yaml"}


def collect_commit_lock_sha256(repo_root: Path, commit: str) -> dict[str, str]:
    """Compute SHA-256 of every Cargo.lock and pnpm-lock.yaml in the given Git commit."""
    raw_paths = (
        subprocess.check_output(
            ["git", "ls-tree", "-r", "--name-only", commit],
            cwd=repo_root,
        )
        .decode("utf-8")
        .splitlines()
    )
    lock_sha256: dict[str, str] = {}
    for rel in sorted(raw_paths):
        parts = Path(rel).parts
        if not parts or parts[-1] not in LOCK_FILENAMES:
            continue
        if parts[:2] in {
            (".claude", "worktrees"),
            (".claude", "cache"),
            (".claude", "evidence"),
            (".claude", "state"),
        }:
            continue
        blob = subprocess.check_output(
            ["git", "show", f"{commit}:{rel}"],
            cwd=repo_root,
        )
        lock_sha256[rel] = sha256_bytes(blob)
    return lock_sha256


def prepare_source_inputs(
    repo_root: Path,
    out_dir: Path,
    *,
    commit: str,
    timestamp: str = DEFAULT_TIMESTAMP,
) -> dict[str, str]:
    out_dir.mkdir(parents=True, exist_ok=True)
    sbom_bytes = render_sbom_bytes(
        repo_root,
        timestamp=timestamp,
        component_version=commit,
    )
    notices_bytes = render_third_party_licenses_bytes(
        repo_root,
        candidate_commit=commit,
    )
    lock_graph = {
        "commit": commit,
        "lock_sha256": collect_commit_lock_sha256(repo_root, commit),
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
        help="Generate source-package.py metadata inputs into DIR",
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
