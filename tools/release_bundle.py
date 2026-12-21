#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Release packaging helpers for OVPT Unleash multi-platform GitHub releases.

Authorities: ADR-14 (Q-06, Q-11, Q-16), INV-046, INV-049, INV-055, EXT-OSS, EXT-DIST.
"""
from __future__ import annotations

import argparse
import datetime
import gzip
import hashlib
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tarfile
from collections.abc import Iterable
from pathlib import Path

PRODUCT_BINARIES: tuple[str, ...] = (
    "unleash",
    "unleashd",
    "unleash-gui",
    "unleash-process-host",
    "unleash-agent-worker",
)
MACOS_HELPER_BINARIES: tuple[str, ...] = (
    "unleashd",
    "unleash",
    "unleash-process-host",
    "unleash-agent-worker",
)
LEGAL_DOCS: tuple[str, ...] = (
    "LICENSE",
    "NOTICE",
    "README.md",
    "THIRD-PARTY-LICENSES",
    "sbom.cdx.json",
)
VALID_DEB_ARCHES: tuple[str, ...] = ("amd64", "arm64")

TAG_RE = re.compile(r"\A[A-Za-z0-9][A-Za-z0-9._-]{0,63}\Z")
TARGET_RE = re.compile(r"\A[A-Za-z0-9][A-Za-z0-9._-]{0,63}\Z")
DEB_INVALID_CHAR_RE = re.compile(r"[^A-Za-z0-9.+:~-]+")
RELEASE_PRERELEASE_RE = re.compile(
    r"(?P<core>[0-9]+\.[0-9]+\.[0-9]+(?:\.[0-9]+)?)-(?P<prerelease>[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*)"
)
CALVER_TAG_RE = re.compile(
    r"^v(?P<yy>[0-9]{2})\.(?P<mm>0[1-9]|1[0-2])\.(?P<dd>0[1-9]|[12][0-9]|3[01])\.(?P<fix>0|[1-9][0-9]*)(?:-(?P<pre>[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*))?$"
)
APPLE_CALVER_VERSION_RE = re.compile(
    r"(?P<yy>[0-9]{2})\.(?P<mm>0[1-9]|1[0-2])\.(?P<dd>0[1-9]|[12][0-9]|3[01])\.(?P<fix>0|[1-9][0-9]*)(?:-(?P<pre>[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*))?"
)
APPLE_PRERELEASE_STAGE_RE = re.compile(
    r"^(?P<stage>dev|alpha|a|beta|b|rc)(?:[.\-_]?(?P<num>[0-9]+))?$"
)
APPLE_CORE_VERSION_RE = re.compile(
    r"(?P<major>[0-9]+)\.(?P<minor>[0-9]+)(?:\.(?P<patch>[0-9]+))?(?:-(?P<pre>[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*))?"
)
APPLE_THREE_INT_RE = re.compile(r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$")
APPLE_BUILD_INT_RE = re.compile(r"^(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){0,2}$")

LINUX_DEB_DEPENDS = (
    "libc6, libgtk-3-0t64 | libgtk-3-0, libwebkit2gtk-4.1-0, "
    "libayatana-appindicator3-1, librsvg2-2, libssl3t64 | libssl3"
)
REPOSITORY_URL = "https://github.com/ovpt-production/unleash"


def validate_tag(tag: str) -> str:
    """Validate a customizable release tag against strict ref and path-safety rules."""
    if not isinstance(tag, str) or not tag:
        raise ValueError("release tag must be a non-empty string")
    if any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in tag):
        raise ValueError(
            "release tag must not contain whitespace, newlines, or control characters"
        )
    if not TAG_RE.fullmatch(tag):
        raise ValueError(
            f"invalid release tag {tag!r}: expected ^[A-Za-z0-9][A-Za-z0-9._-]{{0,63}}$"
        )
    if ".." in tag:
        raise ValueError(f"invalid release tag {tag!r}: must not contain '..'")
    if tag.endswith((".", "-")):
        raise ValueError(
            f"invalid release tag {tag!r}: must not end with '.' or '-'"
        )
    if tag.endswith(".lock"):
        raise ValueError(
            f"invalid release tag {tag!r}: must not end with '.lock'"
        )
    return tag


def check_github_release_available(tag: str, repository: str) -> None:
    """Proceed only when both exact resources return HTTP 404."""
    tag = validate_tag(tag)
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise ValueError("GitHub repository must be owner/name")
    for kind, resource in (("tag", "git/ref/tags"), ("release", "releases/tags")):
        try:
            response = subprocess.run(
                ["gh", "api", "--include", f"repos/{repository}/{resource}/{tag}"],
                capture_output=True,
                timeout=30,
            )
        except subprocess.TimeoutExpired as err:
            raise ValueError(f"GitHub {kind} availability check timed out") from err
        line = response.stdout.partition(b"\n")[0].rstrip(b"\r")
        status_line = re.fullmatch(rb"HTTP/[0-9]+(?:\.[0-9]+)? ([1-5][0-9]{2})(?: [^\r\n]*)?", line)
        status = int(status_line[1]) if status_line else None
        if response.returncode != 0 and status == 404:
            continue
        if response.returncode == 0 and status is not None and 200 <= status < 300:
            raise ValueError(f"GitHub {kind} {tag!r} already exists in {repository}")
        observed = f"HTTP {status}" if status is not None else "no HTTP status"
        raise ValueError(f"Could not verify GitHub {kind} availability ({observed})")


def parse_calver_tag(tag: str) -> tuple[int, int, int, int, str | None]:
    """Parse and strictly validate an OVPT CalVer release tag `vYY.MM.DD.FIX[-pre]` (FIAB-049).

    Enforces Gregorian calendar validity (rejects e.g. `v26.02.29.0`, accepts leap `v28.02.29.2-rc.1`),
    forbids legacy SemVer (`v1.2.3`) and mutable `latest`, and bounds `0 <= fix <= 999`.
    """
    valid = validate_tag(tag)
    if "latest" in valid.lower():
        raise ValueError(f"forbidden mutable tag containing 'latest': {tag!r}")
    match = CALVER_TAG_RE.fullmatch(valid)
    if match is None:
        raise ValueError(
            f"invalid CalVer release tag {tag!r}: expected vYY.MM.DD.FIX (e.g. v26.12.20.0 or v28.02.29.2-rc.1)"
        )
    yy = int(match["yy"])
    mm = int(match["mm"])
    dd = int(match["dd"])
    fix = int(match["fix"])
    try:
        datetime.date(2000 + yy, mm, dd)
    except ValueError as err:
        raise ValueError(
            f"invalid Gregorian calendar date in CalVer tag {tag!r} ({2000 + yy:04d}-{mm:02d}-{dd:02d}): {err}"
        ) from err
    if fix > 999:
        raise ValueError(
            f"CalVer fix counter exceeds monotonic bound (<=999): {tag!r}"
        )
    pre = match["pre"]
    if pre is not None:
        _prerelease_build_offset(pre)
    return yy, mm, dd, fix, pre


def validate_calver_tag(tag: str) -> str:
    """Validate an OVPT CalVer tag `vYY.MM.DD.FIX[-pre]` including Gregorian date & macOS bounds."""
    parse_calver_tag(tag)
    return tag


def validate_target(target: str) -> str:
    """Validate a platform target identifier used in filenames and archive roots."""
    if not isinstance(target, str) or not target:
        raise ValueError("target must be a non-empty string")
    if not TARGET_RE.fullmatch(target) or ".." in target:
        raise ValueError(f"invalid target identifier {target!r}")
    return target


def debian_version(tag: str) -> str:
    """Normalize a tag into a version string valid for dpkg-deb."""
    if not isinstance(tag, str) or not tag:
        raise ValueError("tag must be a non-empty string")
    if any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in tag):
        raise ValueError(
            "tag must not contain whitespace, newlines, or control characters"
        )

    ver = tag[1:] if len(tag) >= 2 and tag[0] == "v" and tag[1].isdigit() else tag
    if prerelease := RELEASE_PRERELEASE_RE.fullmatch(ver):
        # A Debian revision after "-" would sort above the corresponding final release.
        return f"{prerelease['core']}~{prerelease['prerelease']}"
    ver = DEB_INVALID_CHAR_RE.sub(".", ver).strip(".-")
    if not ver:
        raise ValueError(f"tag {tag!r} normalizes to an empty Debian version")
    if not ver[0].isdigit():
        ver = f"0.0.0+{ver}"
    return ver


def _prerelease_build_offset(prerelease: str) -> int:
    """Map a prerelease label to a strictly monotonic, collision-free offset (< 99_000).

    Fail-closed on unknown stages, multi-dot compound suffixes (e.g. `rc.1.2`), or counters > 9998
    so two distinct tags can never collide or invert ordering (`FIAB-049`).
    """
    lower = prerelease.lower()
    stage_ranks = {
        "dev": 5_000,
        "alpha": 10_000,
        "a": 10_000,
        "beta": 20_000,
        "b": 20_000,
        "rc": 30_000,
    }
    match = APPLE_PRERELEASE_STAGE_RE.fullmatch(lower)
    if match is None:
        raise ValueError(
            f"unsupported or ambiguous prerelease label for monotonic Apple versioning: {prerelease!r} "
            "(expected dev|alpha|beta|rc with optional single counter 0..9998)"
        )
    base = stage_ranks[match["stage"]]
    num_raw = match["num"]
    if num_raw is None:
        return base
    counter = int(num_raw)
    if counter > 9_998:
        raise ValueError(
            f"prerelease counter exceeds monotonic bound (<=9998): {prerelease!r}"
        )
    # Bare stage (`rc`) -> base + 0; numbered (`rc.0`, `rc.1`, ...) -> base + 1 + counter
    # guarantees `rc < rc.0 < rc.1 < ... < rc.9998 < stable (99_000)` with zero clamping or overlap.
    return base + 1 + counter


def macos_bundle_versions(tag: str) -> tuple[str, str]:
    """Return strictly Apple-compliant & strictly monotonic (CFBundleShortVersionString, CFBundleVersion).

    For OVPT CalVer `vYY.MM.DD.FIX[-pre]` (`FIAB-049`):
      - Validates Gregorian calendar date `datetime.date(2000 + yy, mm, dd)` and `0 <= fix <= 999`.
      - `CFBundleShortVersionString = f"{yy}.{mm * 100 + dd}.{fix}"` (strictly separates same-day
        fixes, days, months, years, and stays strictly above any prior `1.0.0` or `26.12.21` bundle).
      - `CFBundleVersion = f"{yy}.{mm * 100 + dd}.{fix * 100_000 + offset}"` with `offset = 99_000`
        for stable and strictly ordered `< 99_000` prerelease offsets (`rc < rc.0 < rc.1 < stable`).
    """
    valid_tag = validate_tag(tag)
    ver = (
        valid_tag[1:]
        if len(valid_tag) >= 2 and valid_tag[0] == "v" and valid_tag[1].isdigit()
        else valid_tag
    )
    if calver := APPLE_CALVER_VERSION_RE.fullmatch(ver):
        yy = int(calver["yy"])
        mm = int(calver["mm"])
        dd = int(calver["dd"])
        fix = int(calver["fix"])
        try:
            datetime.date(2000 + yy, mm, dd)
        except ValueError as err:
            raise ValueError(
                f"invalid Gregorian calendar date in CalVer tag {valid_tag!r} ({2000 + yy:04d}-{mm:02d}-{dd:02d}): {err}"
            ) from err
        if fix > 999:
            raise ValueError(f"CalVer fix counter exceeds Apple monotonic bound (<=999): {valid_tag!r}")
        pre = calver["pre"]
        mmdd = mm * 100 + dd
        short_version = f"{yy}.{mmdd}.{fix}"
        offset = 99_000 if pre is None else _prerelease_build_offset(pre)
        bundle_version = f"{yy}.{mmdd}.{fix * 100_000 + offset}"
    elif match := APPLE_CORE_VERSION_RE.fullmatch(ver):
        major = int(match["major"])
        minor = int(match["minor"])
        patch = int(match["patch"]) if match["patch"] is not None else 0
        pre = match["pre"]
        short_version = f"{major}.{minor}.{patch}"
        offset = 99_000 if pre is None else _prerelease_build_offset(pre)
        bundle_version = f"{major}.{minor}.{patch * 100_000 + offset}"
    else:
        short_version = "0.0.0"
        trailing = re.fullmatch(r".*?[-_.]([0-9]{1,4})", valid_tag)
        if trailing is not None:
            build_num = int(trailing.group(1)) + 1
        else:
            digest = hashlib.sha256(valid_tag.encode("utf-8")).digest()
            build_num = 10_001 + (int.from_bytes(digest[:2], "big") % 10_000)
        bundle_version = f"0.0.{build_num}"

    if not APPLE_THREE_INT_RE.fullmatch(short_version):
        raise ValueError(f"invalid Apple CFBundleShortVersionString derived: {short_version!r}")
    if not APPLE_BUILD_INT_RE.fullmatch(bundle_version):
        raise ValueError(f"invalid Apple CFBundleVersion derived: {bundle_version!r}")
    return short_version, bundle_version


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def _resolve_release_inputs(
    bin_dir: Path,
    repo_root: Path,
    sbom_path: Path | None = None,
    notices_path: Path | None = None,
) -> tuple[dict[str, Path], dict[str, Path]]:
    resolved_bins: dict[str, Path] = {}
    for name in PRODUCT_BINARIES:
        candidate = bin_dir / name
        if not candidate.is_file():
            raise FileNotFoundError(f"missing required product binary: {candidate}")
        resolved_bins[name] = candidate

    doc_sources = {
        "LICENSE": repo_root / "LICENSE",
        "NOTICE": repo_root / "NOTICE",
        "README.md": repo_root / "README.md",
        "THIRD-PARTY-LICENSES": (
            notices_path
            if notices_path is not None
            else repo_root / "qualification" / "packaging" / "THIRD-PARTY-LICENSES"
        ),
        "sbom.cdx.json": (
            sbom_path
            if sbom_path is not None
            else repo_root / "qualification" / "packaging" / "sbom.cdx.json"
        ),
    }
    for doc_name, doc_path in doc_sources.items():
        if not doc_path.is_file():
            raise FileNotFoundError(
                f"missing required legal/SBOM file {doc_name}: {doc_path}"
            )
    return resolved_bins, doc_sources


def _prepare_empty_dir(directory: Path) -> None:
    if directory.exists():
        if not directory.is_dir():
            raise NotADirectoryError(f"expected directory path, got {directory}")
        if any(directory.iterdir()):
            raise FileExistsError(
                f"staging directory is not empty: {directory}"
            )
    else:
        directory.mkdir(parents=True, exist_ok=True)
    directory.chmod(0o755)


def _copy_with_mode(src: Path, dst: Path, mode: int) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst)
    dst.chmod(mode)


def _write_text_with_mode(dst: Path, content: str, mode: int) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_text(content, encoding="utf-8", newline="\n")
    dst.chmod(mode)


def package_tarball(
    tag: str,
    target: str,
    bin_dir: Path,
    repo_root: Path,
    output_path: Path,
    *,
    sbom_path: Path | None = None,
    notices_path: Path | None = None,
    mtime: int = 0,
) -> Path:
    """Create a deterministic, clean .tar.gz archive with binaries (0755) and docs/SBOM (0644)."""
    valid_tag = validate_tag(tag)
    valid_target = validate_target(target)
    binaries, docs = _resolve_release_inputs(bin_dir, repo_root, sbom_path, notices_path)

    prefix = f"ovpt-unleash-{valid_tag}-{valid_target}"
    entries: list[tuple[str, Path | None, int]] = [
        (prefix, None, 0o755),
        (f"{prefix}/bin", None, 0o755),
    ]
    for bin_name, bin_path in binaries.items():
        entries.append((f"{prefix}/bin/{bin_name}", bin_path, 0o755))
    for doc_name, doc_path in docs.items():
        entries.append((f"{prefix}/{doc_name}", doc_path, 0o644))

    entries.sort(key=lambda item: item[0])
    for arcname, _, _ in entries:
        parts = Path(arcname).parts
        if any(part.startswith(".") or part == ".." for part in parts):
            raise ValueError(f"forbidden hidden or relative archive member: {arcname}")

    output_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = output_path.with_name(f".{output_path.name}.tmp.{os.getpid()}")
    try:
        with tmp_path.open("wb") as raw_out:
            with gzip.GzipFile(
                filename="", fileobj=raw_out, mode="wb", mtime=0
            ) as compressed:
                with tarfile.open(
                    fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT
                ) as archive:
                    for arcname, src_path, mode in entries:
                        info = tarfile.TarInfo(arcname)
                        info.mode = mode
                        info.mtime = mtime
                        info.uid = 0
                        info.gid = 0
                        info.uname = ""
                        info.gname = ""
                        if src_path is None:
                            info.type = tarfile.DIRTYPE
                            archive.addfile(info)
                        else:
                            info.type = tarfile.REGTYPE
                            info.size = src_path.stat().st_size
                            with src_path.open("rb") as handle:
                                archive.addfile(info, handle)
        tmp_path.chmod(0o644)
        tmp_path.replace(output_path)
    finally:
        if tmp_path.exists():
            tmp_path.unlink(missing_ok=True)

    return output_path


def stage_deb(
    tag: str,
    arch: str,
    bin_dir: Path,
    repo_root: Path,
    output_dir: Path,
    *,
    sbom_path: Path | None = None,
    notices_path: Path | None = None,
) -> Path:
    """Stage a clean Debian package root for dpkg-deb --root-owner-group --build."""
    valid_tag = validate_tag(tag)
    if arch not in VALID_DEB_ARCHES:
        raise ValueError(
            f"unsupported Debian architecture {arch!r}; expected one of {VALID_DEB_ARCHES}"
        )
    deb_ver = debian_version(valid_tag)
    binaries, docs = _resolve_release_inputs(bin_dir, repo_root, sbom_path, notices_path)

    _prepare_empty_dir(output_dir)

    debian_dir = output_dir / "DEBIAN"
    usr_dir = output_dir / "usr"
    bin_out = usr_dir / "bin"
    apps_out = usr_dir / "share" / "applications"
    doc_out = usr_dir / "share" / "doc" / "ovpt-unleash"

    for dir_path in (
        debian_dir,
        usr_dir,
        bin_out,
        usr_dir / "share",
        apps_out,
        usr_dir / "share" / "doc",
        doc_out,
    ):
        dir_path.mkdir(parents=True, exist_ok=True)
        dir_path.chmod(0o755)

    total_bytes = 0
    for bin_name, bin_src in binaries.items():
        _copy_with_mode(bin_src, bin_out / bin_name, 0o755)
        total_bytes += bin_src.stat().st_size

    desktop_entry = (
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Version=1.0\n"
        "Name=OVPT Unleash\n"
        "Comment=Local orchestrator for AI agents and bounded workflows\n"
        "Exec=/usr/bin/unleash-gui\n"
        "Icon=ovpt-unleash\n"
        "Terminal=false\n"
        "Categories=Development;Utility;\n"
        "StartupWMClass=ovpt-unleash\n"
    )
    _write_text_with_mode(apps_out / "ovpt-unleash.desktop", desktop_entry, 0o644)
    total_bytes += len(desktop_entry.encode("utf-8"))

    icons_src_dir = repo_root / "crates" / "unleash-gui" / "icons"
    for icon_src_name, hicolor_size in (
        ("32x32.png", "32x32"),
        ("128x128.png", "128x128"),
        ("128x128@2x.png", "256x256"),
        ("icon.png", "512x512"),
    ):
        icon_src = icons_src_dir / icon_src_name
        if icon_src.is_file():
            hicolor_apps = usr_dir / "share" / "icons" / "hicolor" / hicolor_size / "apps"
            hicolor_apps.mkdir(parents=True, exist_ok=True)
            for p in (
                usr_dir / "share" / "icons",
                usr_dir / "share" / "icons" / "hicolor",
                usr_dir / "share" / "icons" / "hicolor" / hicolor_size,
                hicolor_apps,
            ):
                p.chmod(0o755)
            _copy_with_mode(icon_src, hicolor_apps / "ovpt-unleash.png", 0o644)
            total_bytes += icon_src.stat().st_size

    for doc_name, doc_src in docs.items():
        _copy_with_mode(doc_src, doc_out / doc_name, 0o644)
        total_bytes += doc_src.stat().st_size

    installed_kb = max(1, (total_bytes + 1023) // 1024)
    control_text = (
        "Package: ovpt-unleash\n"
        f"Version: {deb_ver}\n"
        f"Architecture: {arch}\n"
        "Section: devel\n"
        "Priority: optional\n"
        "Maintainer: OVPT Unleash Maintainers\n"
        f"Installed-Size: {installed_kb}\n"
        f"Homepage: {REPOSITORY_URL}\n"
        f"Depends: {LINUX_DEB_DEPENDS}\n"
        "Description: OVPT Unleash local agent and workflow orchestrator\n"
        " Local Rust daemon, SQLite state store, CLI, TUI, and Tauri desktop GUI\n"
        " for bounded agent orchestration and reproducible workflows.\n"
    )
    _write_text_with_mode(debian_dir / "control", control_text, 0o644)
    return output_dir


def stage_macos_app(
    tag: str,
    bin_dir: Path,
    repo_root: Path,
    output_dir: Path,
    *,
    sbom_path: Path | None = None,
    notices_path: Path | None = None,
    commit: str | None = None,
    applications_symlink: bool = False,
) -> Path:
    """Stage an unsigned macOS Apple Silicon OVPT Unleash.app bundle without stripping binaries."""
    valid_tag = validate_tag(tag)
    binaries, docs = _resolve_release_inputs(bin_dir, repo_root, sbom_path, notices_path)

    _prepare_empty_dir(output_dir)

    app_dir = output_dir / "OVPT Unleash.app"
    contents_dir = app_dir / "Contents"
    macos_dir = contents_dir / "MacOS"
    helpers_dir = contents_dir / "Helpers"
    resources_dir = contents_dir / "Resources"

    for dir_path in (app_dir, contents_dir, macos_dir, helpers_dir, resources_dir):
        dir_path.mkdir(parents=True, exist_ok=True)
        dir_path.chmod(0o755)

    # `commit` is retained for CLI compatibility; Apple CFBundleVersion must remain strictly numeric.
    _ = commit
    short_version, bundle_version = macos_bundle_versions(valid_tag)

    icns_src = repo_root / "crates" / "unleash-gui" / "icons" / "icon.icns"
    plist_payload = {
        "CFBundleDevelopmentRegion": "en",
        "CFBundleDisplayName": "OVPT Unleash",
        "CFBundleExecutable": "unleash-gui",
        "CFBundleIdentifier": "org.ovpt.unleash",
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleName": "OVPT Unleash",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": short_version,
        "CFBundleVersion": bundle_version,
        "LSArchitecturePriority": ["arm64"],
        "LSMinimumSystemVersion": "15.0",
        "NSHighResolutionCapable": True,
        "NSHumanReadableCopyright": "Copyright 2026 OVPT. Licensed under Apache-2.0.",
        "NSSupportsAutomaticGraphicsSwitching": True,
    }
    if icns_src.is_file():
        plist_payload["CFBundleIconFile"] = "icon.icns"
    plist_bytes = plistlib.dumps(plist_payload, fmt=plistlib.FMT_XML, sort_keys=True)
    plist_path = contents_dir / "Info.plist"
    plist_path.write_bytes(plist_bytes)
    plist_path.chmod(0o644)

    # Copy exact bytes (do not strip macOS ARM64 binaries, preserving ad-hoc signatures).
    _copy_with_mode(binaries["unleash-gui"], macos_dir / "unleash-gui", 0o755)
    for helper in MACOS_HELPER_BINARIES:
        _copy_with_mode(binaries[helper], helpers_dir / helper, 0o755)
    if icns_src.is_file():
        _copy_with_mode(icns_src, resources_dir / "icon.icns", 0o644)
    for doc_name, doc_src in docs.items():
        _copy_with_mode(doc_src, resources_dir / doc_name, 0o644)

    if applications_symlink:
        os.symlink("/Applications", output_dir / "Applications")

    return app_dir


def expected_release_assets(
    tag: str, *, include_linux_arm64: bool = True
) -> tuple[str, ...]:
    """Return the exact sorted allowlist of release asset filenames for a validated tag."""
    valid_tag = validate_tag(tag)
    deb_ver = debian_version(valid_tag)
    assets = [
        f"ovpt-unleash-{valid_tag}-source.tar.gz",
        "sbom.cdx.json",
        "THIRD-PARTY-LICENSES",
        "source-package-receipt.json",
        f"ovpt-unleash-{valid_tag}-linux-x86_64.tar.gz",
        f"ovpt-unleash_{deb_ver}_amd64.deb",
        f"ovpt-unleash-{valid_tag}-macos-aarch64.tar.gz",
        f"ovpt-unleash-{valid_tag}-macos-aarch64.dmg",
    ]
    if include_linux_arm64:
        assets.extend(
            [
                f"ovpt-unleash-{valid_tag}-linux-aarch64.tar.gz",
                f"ovpt-unleash_{deb_ver}_arm64.deb",
            ]
        )
    return tuple(sorted(assets))


def _normalize_expected_assets(expected_assets: Iterable[str]) -> tuple[str, ...]:
    normalized = sorted({str(name) for name in expected_assets})
    if not normalized:
        raise ValueError("expected release asset list must not be empty")
    for name in normalized:
        if (
            not name
            or name == "SHA256SUMS"
            or name.startswith(".")
            or "/" in name
            or "\\" in name
        ):
            raise ValueError(f"invalid expected release asset name: {name!r}")
    return tuple(normalized)


def write_sha256sums(
    directory: Path, *, expected_assets: Iterable[str] | None = None
) -> Path:
    """Write a sorted GNU sha256sum manifest, fail-closed on unexpected entries when allowlisted."""
    if not directory.is_dir():
        raise NotADirectoryError(f"checksum directory does not exist: {directory}")

    if expected_assets is not None:
        allowlist = _normalize_expected_assets(expected_assets)
        allowed_set = set(allowlist)
        present: dict[str, Path] = {}
        for entry in sorted(directory.iterdir(), key=lambda p: p.name):
            if entry.is_symlink():
                raise ValueError(
                    f"unexpected symlink in release asset directory: {entry.name}"
                )
            if entry.name == "SHA256SUMS":
                if not entry.is_file():
                    raise ValueError("SHA256SUMS path in asset directory is not a regular file")
                continue
            if not entry.is_file():
                raise ValueError(
                    f"unexpected non-regular entry in release asset directory: {entry.name}"
                )
            if entry.name not in allowed_set:
                raise ValueError(
                    f"unexpected regular file in release asset directory: {entry.name}"
                )
            if entry.stat().st_size <= 0:
                raise ValueError(f"empty expected release asset: {entry.name}")
            present[entry.name] = entry

        missing = sorted(allowed_set - set(present))
        if missing:
            raise ValueError(
                f"missing expected release assets: {', '.join(missing)}"
            )
        files = [present[name] for name in allowlist]
    else:
        files = sorted(
            (
                entry
                for entry in directory.iterdir()
                if entry.is_file()
                and not entry.is_symlink()
                and entry.name != "SHA256SUMS"
                and not entry.name.startswith(".")
            ),
            key=lambda p: p.name,
        )
        if not files:
            raise ValueError(f"no release assets found in directory: {directory}")

    lines = [f"{_sha256_file(path)}  {path.name}" for path in files]
    sums_path = directory / "SHA256SUMS"
    _write_text_with_mode(sums_path, "\n".join(lines) + "\n", 0o644)
    return sums_path


def aggregate_release_assets(
    download_dir: Path,
    assets_dir: Path,
    tag: str,
    *,
    include_linux_arm64: bool = True,
) -> tuple[Path, tuple[str, ...]]:
    """Collect and verify strictly allowlisted download assets and write SHA256SUMS."""
    if not download_dir.is_dir():
        raise NotADirectoryError(f"download directory does not exist: {download_dir}")

    allowlist = expected_release_assets(tag, include_linux_arm64=include_linux_arm64)
    allowed_set = set(allowlist)
    discovered: dict[str, Path] = {}

    for root, dirnames, filenames in os.walk(download_dir, followlinks=False):
        root_path = Path(root)
        dirnames.sort()
        for dname in dirnames:
            dpath = root_path / dname
            if dpath.is_symlink():
                raise ValueError(f"unexpected symlink directory in download staging: {dpath}")
        for fname in sorted(filenames):
            fpath = root_path / fname
            if fpath.is_symlink():
                raise ValueError(f"unexpected symlink in download staging: {fpath}")
            if not fpath.is_file():
                raise ValueError(f"unexpected non-regular entry in download staging: {fpath}")
            if fname == "SHA256SUMS" or fname.startswith("."):
                raise ValueError(f"unexpected artifact filename in download staging: {fname}")
            if fname not in allowed_set:
                raise ValueError(f"unexpected file in download staging: {fname}")
            if fname in discovered:
                raise ValueError(f"duplicate release asset filename detected: {fname}")
            if fpath.stat().st_size <= 0:
                raise ValueError(f"empty release asset in download staging: {fname}")
            discovered[fname] = fpath

    missing = sorted(allowed_set - set(discovered))
    if missing:
        raise ValueError(f"missing expected release assets: {', '.join(missing)}")

    _prepare_empty_dir(assets_dir)
    for name in allowlist:
        _copy_with_mode(discovered[name], assets_dir / name, 0o644)

    sums_path = write_sha256sums(assets_dir, expected_assets=allowlist)
    return sums_path, allowlist


def _classify_asset_platform(filename: str) -> str:
    if filename.endswith("-linux-x86_64.tar.gz") or filename.endswith("_amd64.deb"):
        return "Linux x86_64"
    if filename.endswith("-linux-aarch64.tar.gz") or filename.endswith("_arm64.deb"):
        return "Linux ARM64 (`aarch64`)"
    if filename.endswith("-macos-aarch64.tar.gz") or filename.endswith("-macos-aarch64.dmg"):
        return "macOS Apple Silicon (`aarch64`)"
    if (
        filename.endswith("-source.tar.gz")
        or filename in {"sbom.cdx.json", "THIRD-PARTY-LICENSES", "source-package-receipt.json"}
    ):
        return "Source & SBOM"
    if filename == "SHA256SUMS":
        return "Checksums"
    return "Other"


def _format_size(num_bytes: int) -> str:
    if num_bytes < 1024:
        return f"{num_bytes} B"
    if num_bytes < 1024 * 1024:
        return f"{num_bytes / 1024:.1f} KiB"
    return f"{num_bytes / (1024 * 1024):.1f} MiB"


def render_notes(
    tag: str,
    commit: str,
    *,
    assets_dir: Path | None = None,
    custom_notes: str = "",
) -> str:
    """Render structured Markdown release notes with honest unsigned status and checksums."""
    valid_tag = validate_tag(tag)
    clean_commit = commit.strip()
    if not clean_commit or any(ch.isspace() for ch in clean_commit):
        raise ValueError(f"invalid commit SHA: {commit!r}")

    lines: list[str] = [
        f"# OVPT Unleash {valid_tag}",
        "",
        f"- **Tag:** `{valid_tag}`",
        f"- **Commit:** `{clean_commit}`",
        "- **Signing & Attestation Status:** **Unsigned** (`EXT-DIST` / `EXT-OSS` pending)",
        "",
        "> [!WARNING]",
        "> All artifacts in this release are **unsigned** while `EXT-DIST` and `EXT-OSS`",
        "> remain unprovisioned: macOS Apple Silicon binaries carry only the compiler ad-hoc",
        "> signature (not Developer ID signed or Apple notarized), `.deb` packages are unsigned,",
        "> and Ed25519 updater manifests are not provisioned. `sbom.cdx.json` and",
        "> `THIRD-PARTY-LICENSES` provide a deterministic lockfile-only offline inventory",
        "> pending `EXT-OSS`.",
        "",
    ]

    if custom_notes.strip():
        lines.extend(
            [
                "## Release Notes",
                "",
                custom_notes.strip(),
                "",
            ]
        )

    lines.extend(
        [
            "## Release Assets",
            "",
        ]
    )

    if assets_dir is not None and assets_dir.is_dir():
        asset_files = sorted(
            (
                p
                for p in assets_dir.iterdir()
                if p.is_file() and not p.is_symlink() and not p.name.startswith(".")
            ),
            key=lambda p: (_classify_asset_platform(p.name), p.name),
        )
    else:
        asset_files = []

    if asset_files:
        lines.extend(
            [
                "| Platform | Asset | Size | SHA-256 |",
                "| --- | --- | ---: | --- |",
            ]
        )
        for asset in asset_files:
            platform = _classify_asset_platform(asset.name)
            size_label = _format_size(asset.stat().st_size)
            digest = _sha256_file(asset)
            lines.append(
                f"| {platform} | `{asset.name}` | {size_label} | `{digest}` |"
            )
        lines.append("")
    else:
        lines.extend(
            [
                "Multi-platform archives, installers, reproducible source tarball, CycloneDX 1.5 SBOM, and `SHA256SUMS`.",
                "",
            ]
        )

    lines.extend(
        [
            "## Verification",
            "",
            "Download the desired assets along with `SHA256SUMS` and verify integrity:",
            "",
            "```sh",
            "sha256sum -c SHA256SUMS",
            "# On macOS:",
            "shasum -a 256 -c SHA256SUMS",
            "```",
            "",
        ]
    )
    return "\n".join(lines)


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_val = sub.add_parser("validate-tag", help="Validate a custom release tag")
    p_val.add_argument("tag", help="Release tag to validate")
    p_val.add_argument(
        "--calver",
        action="store_true",
        help="Enforce strict OVPT CalVer vYY.MM.DD.FIX[-pre] + Gregorian calendar + macOS monotonicity",
    )

    p_calver = sub.add_parser(
        "validate-calver", help="Validate a strict OVPT CalVer release tag (vYY.MM.DD.FIX[-pre])"
    )
    p_calver.add_argument("tag", help="CalVer release tag to validate")

    p_macv = sub.add_parser(
        "macos-versions", help="Print strictly monotonic macOS CFBundleShortVersionString and CFBundleVersion"
    )
    p_macv.add_argument("tag", help="Release tag to map")

    p_debv = sub.add_parser(
        "debian-version", help="Normalize a release tag to a valid Debian version"
    )
    p_debv.add_argument("tag", help="Release tag to normalize")

    p_available = sub.add_parser(
        "check-release-available", help="Verify that the GitHub tag and release are absent"
    )
    p_available.add_argument("--tag", required=True)
    p_available.add_argument("--repository", required=True)

    p_tar = sub.add_parser(
        "package-tarball", help="Package binaries and legal/SBOM metadata into .tar.gz"
    )
    p_tar.add_argument("--tag", required=True)
    p_tar.add_argument("--target", required=True)
    p_tar.add_argument("--bin-dir", required=True, type=Path)
    p_tar.add_argument("--repo-root", required=True, type=Path)
    p_tar.add_argument("--output", required=True, type=Path)
    p_tar.add_argument("--sbom", type=Path, default=None)
    p_tar.add_argument("--notices", type=Path, default=None)
    p_tar.add_argument("--mtime", type=int, default=0)

    p_deb = sub.add_parser(
        "stage-deb", help="Stage a Debian package directory for dpkg-deb"
    )
    p_deb.add_argument("--tag", required=True)
    p_deb.add_argument("--arch", required=True, choices=VALID_DEB_ARCHES)
    p_deb.add_argument("--bin-dir", required=True, type=Path)
    p_deb.add_argument("--repo-root", required=True, type=Path)
    p_deb.add_argument("--output-dir", required=True, type=Path)
    p_deb.add_argument("--sbom", type=Path, default=None)
    p_deb.add_argument("--notices", type=Path, default=None)

    p_mac = sub.add_parser(
        "stage-macos-app", help="Stage OVPT Unleash.app bundle for macOS Apple Silicon"
    )
    p_mac.add_argument("--tag", required=True)
    p_mac.add_argument("--bin-dir", required=True, type=Path)
    p_mac.add_argument("--repo-root", required=True, type=Path)
    p_mac.add_argument("--output-dir", required=True, type=Path)
    p_mac.add_argument("--sbom", type=Path, default=None)
    p_mac.add_argument("--notices", type=Path, default=None)
    p_mac.add_argument("--commit", default=None)
    p_mac.add_argument("--applications-symlink", action="store_true")

    p_sums = sub.add_parser(
        "write-sha256sums", help="Write sorted SHA256SUMS for a directory of assets"
    )
    p_sums.add_argument("--dir", required=True, type=Path)
    p_sums.add_argument("--tag", default=None)
    p_sums.add_argument("--exclude-linux-arm64", action="store_true")
    p_sums.add_argument("--expected-asset", action="append", default=None)

    p_exp = sub.add_parser(
        "expected-assets", help="Print the exact allowlisted asset filenames for a release tag"
    )
    p_exp.add_argument("--tag", required=True)
    p_exp.add_argument("--exclude-linux-arm64", action="store_true")
    p_exp.add_argument("--include-sha256sums", action="store_true")

    p_agg = sub.add_parser(
        "aggregate-assets",
        help="Validate download bundle against exact asset allowlist and write SHA256SUMS",
    )
    p_agg.add_argument("--download-dir", required=True, type=Path)
    p_agg.add_argument("--assets-dir", required=True, type=Path)
    p_agg.add_argument("--tag", required=True)
    p_agg.add_argument("--exclude-linux-arm64", action="store_true")

    p_notes = sub.add_parser(
        "render-notes", help="Render structured Markdown release notes"
    )
    p_notes.add_argument("--tag", required=True)
    p_notes.add_argument("--commit", required=True)
    p_notes.add_argument("--assets-dir", type=Path, default=None)
    p_notes.add_argument("--notes", default="")
    p_notes.add_argument("--notes-file", type=Path, default=None)
    p_notes.add_argument("--output", type=Path, default=None)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)

    try:
        if args.command == "validate-tag":
            print(validate_calver_tag(args.tag) if args.calver else validate_tag(args.tag))
        elif args.command == "validate-calver":
            print(validate_calver_tag(args.tag))
        elif args.command == "macos-versions":
            short_v, bundle_v = macos_bundle_versions(args.tag)
            print(f"{short_v} {bundle_v}")
        elif args.command == "debian-version":
            print(debian_version(args.tag))
        elif args.command == "check-release-available":
            check_github_release_available(args.tag, args.repository)
        elif args.command == "package-tarball":
            out = package_tarball(
                args.tag,
                args.target,
                args.bin_dir,
                args.repo_root,
                args.output,
                sbom_path=args.sbom,
                notices_path=args.notices,
                mtime=args.mtime,
            )
            print(out)
        elif args.command == "stage-deb":
            out = stage_deb(
                args.tag,
                args.arch,
                args.bin_dir,
                args.repo_root,
                args.output_dir,
                sbom_path=args.sbom,
                notices_path=args.notices,
            )
            print(out)
        elif args.command == "stage-macos-app":
            out = stage_macos_app(
                args.tag,
                args.bin_dir,
                args.repo_root,
                args.output_dir,
                sbom_path=args.sbom,
                notices_path=args.notices,
                commit=args.commit,
                applications_symlink=args.applications_symlink,
            )
            print(out)
        elif args.command == "write-sha256sums":
            if args.tag is not None and args.expected_asset is not None:
                raise ValueError("--tag and --expected-asset are mutually exclusive")
            expected: tuple[str, ...] | list[str] | None = None
            if args.tag is not None:
                expected = expected_release_assets(
                    args.tag, include_linux_arm64=not args.exclude_linux_arm64
                )
            elif args.expected_asset is not None:
                expected = args.expected_asset
            out = write_sha256sums(args.dir, expected_assets=expected)
            print(out)
        elif args.command == "expected-assets":
            names = list(
                expected_release_assets(
                    args.tag, include_linux_arm64=not args.exclude_linux_arm64
                )
            )
            if args.include_sha256sums:
                names = sorted([*names, "SHA256SUMS"])
            for name in names:
                print(name)
        elif args.command == "aggregate-assets":
            sums_path, _assets = aggregate_release_assets(
                args.download_dir,
                args.assets_dir,
                args.tag,
                include_linux_arm64=not args.exclude_linux_arm64,
            )
            print(sums_path)
        elif args.command == "render-notes":
            notes_text = args.notes
            if args.notes_file is not None:
                notes_text = args.notes_file.read_text(encoding="utf-8")
            rendered = render_notes(
                args.tag,
                args.commit,
                assets_dir=args.assets_dir,
                custom_notes=notes_text,
            )
            if args.output is not None:
                _write_text_with_mode(args.output, rendered, 0o644)
            else:
                sys.stdout.write(rendered)
    except (ValueError, FileNotFoundError, FileExistsError, NotADirectoryError) as err:
        print(f"ERROR: {err}", file=sys.stderr)
        return 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
