#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Unit and workflow-hardening tests for tools/release_bundle.py and .github/workflows/release.yml."""
from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import unittest
from pathlib import Path

try:
    import yaml  # type: ignore[import-not-found]
except ModuleNotFoundError:  # stdlib-only CI runners (e.g. release-package.yml)
    yaml = None  # type: ignore[assignment]

WORKTREE_ROOT = Path(__file__).resolve().parent.parent
TOOLS_DIR = Path(__file__).resolve().parent
SCRIPT_PATH = TOOLS_DIR / "release_bundle.py"
WORKFLOW_PATH = WORKTREE_ROOT / ".github" / "workflows" / "release.yml"

EXPECTED_BINARIES = (
    "unleash",
    "unleashd",
    "unleash-gui",
    "unleash-process-host",
    "unleash-agent-worker",
)
EXPECTED_DOCS = (
    "LICENSE",
    "NOTICE",
    "README.md",
    "THIRD-PARTY-LICENSES",
    "sbom.cdx.json",
)


def load_release_bundle():
    if not SCRIPT_PATH.exists():
        raise AssertionError(f"missing release bundle script: {SCRIPT_PATH}")
    spec = importlib.util.spec_from_file_location("release_bundle", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def create_fixture_inputs(base: Path) -> tuple[Path, Path]:
    bin_dir = base / "bin"
    repo_root = base / "repo"
    pkg_dir = repo_root / "qualification" / "packaging"
    bin_dir.mkdir(parents=True)
    pkg_dir.mkdir(parents=True)

    for idx, name in enumerate(EXPECTED_BINARIES):
        binary = bin_dir / name
        binary.write_bytes(f"ELF-OR-MACHO-{name}-{idx}\n".encode("utf-8"))
        binary.chmod(0o755)

    (repo_root / "LICENSE").write_text("Apache-2.0\n", encoding="utf-8")
    (repo_root / "NOTICE").write_text("OVPT Unleash\n", encoding="utf-8")
    (repo_root / "README.md").write_text("# OVPT Unleash\n", encoding="utf-8")
    (pkg_dir / "THIRD-PARTY-LICENSES").write_text(
        "Third-party inventory\n", encoding="utf-8"
    )
    (pkg_dir / "sbom.cdx.json").write_text(
        json.dumps({"bomFormat": "CycloneDX", "specVersion": "1.5"}) + "\n",
        encoding="utf-8",
    )
    return bin_dir, repo_root


def extract_run_blocks_from_text(workflow_text: str) -> list[str]:
    """Fallback YAML run-block extractor when PyYAML is unavailable."""
    blocks: list[str] = []
    lines = workflow_text.splitlines()
    idx = 0
    while idx < len(lines):
        line = lines[idx]
        m = re.match(r"^(\s*)(?:-\s*)?run:\s*(.*)$", line)
        if not m:
            idx += 1
            continue
        base_indent = len(m.group(1))
        rest = m.group(2).strip()
        if rest in {"|", "|-", "|+", ">", ">-", ">+"}:
            idx += 1
            buf: list[str] = []
            while idx < len(lines):
                nxt = lines[idx]
                if nxt.strip() == "":
                    buf.append(nxt)
                    idx += 1
                    continue
                cur_indent = len(nxt) - len(nxt.lstrip(" "))
                if cur_indent <= base_indent:
                    break
                buf.append(nxt)
                idx += 1
            blocks.append("\n".join(buf))
        else:
            blocks.append(rest)
            idx += 1
    return blocks


class ReleaseBundleTests(unittest.TestCase):
    def test_validate_tag_accepts_valid_and_rejects_invalid(self):
        mod = load_release_bundle()
        for good in (
            "a",
            "v0.1.0",
            "v0.1.0-rc.1",
            "2026.12.04_1",
            "release_candidate_1",
            "A" * 64,
        ):
            self.assertEqual(mod.validate_tag(good), good)

        for bad in (
            "",
            " ",
            " v1.0.0",
            "v1.0.0 ",
            "v1.0.0\n",
            "v1.0.0\r",
            "v1.0 0",
            "v1..0",
            "..",
            ".v1.0",
            "-v1.0",
            "_v1.0",
            "v1.0.",
            "v1.0-",
            "v1.0/alpha",
            "v1.0:alpha",
            "v1.0;rm",
            "v1.0.lock",
            "A" * 65,
        ):
            with self.assertRaises(ValueError, msg=f"expected rejection for {bad!r}"):
                mod.validate_tag(bad)

    def test_debian_version_normalization(self):
        mod = load_release_bundle()
        cases = {
            "v0.1.0": "0.1.0",
            "v1.2.3-rc.1": "1.2.3~rc.1",
            "v26.12.20.0": "26.12.20.0",
            "v26.12.20.0-rc.0": "26.12.20.0~rc.0",
            "v26.12.20.1-beta.2": "26.12.20.1~beta.2",
            "v28.02.29.2-rc.1": "28.02.29.2~rc.1",
            "v26.01.01.10-rc.11": "26.01.01.10~rc.11",
            "1.2.3-alpha.2": "1.2.3~alpha.2",
            "v1.2.3-pre-release.1": "1.2.3~pre-release.1",
            "v1.2.3~rc.1": "1.2.3~rc.1",
            "0.2.0": "0.2.0",
            "2026.12.04": "2026.12.04",
            "rc-1": "0.0.0+rc-1",
            "v-alpha": "0.0.0+v-alpha",
            "nightly_2026_12_04": "0.0.0+nightly.2026.12.04",
            "v0.1.0_build.2": "0.1.0.build.2",
        }
        for tag, expected in cases.items():
            self.assertEqual(mod.debian_version(tag), expected)
            self.assertRegex(expected, r"^[0-9][A-Za-z0-9.+:~-]*$")

        for bad in ("", "v1.0\n", "bad tag"):
            with self.assertRaises(ValueError):
                mod.debian_version(bad)

    @unittest.skipUnless(shutil.which("dpkg"), "requires Debian version comparison")
    def test_debian_prerelease_can_upgrade_to_the_final_tag(self):
        mod = load_release_bundle()
        for final_tag, prereleases in (
            ("v1.0.0", ("v1.0.0-rc.1", "1.0.0-beta.2", "v1.0.0-pre-release.1")),
            ("v26.12.20.0", ("v26.12.20.0-rc.0", "v26.12.20.0-beta.1", "v26.12.20.0-rc.2")),
        ):
            final = mod.debian_version(final_tag)
            for tag in prereleases:
                with self.subTest(final_tag=final_tag, tag=tag):
                    candidate = mod.debian_version(tag)
                    result = subprocess.run(
                        ["dpkg", "--compare-versions", candidate, "lt", final],
                        check=False,
                    )
                    self.assertEqual(result.returncode, 0, f"{candidate} must sort before {final}")

    def test_package_tarball_layout_modes_sorting_and_reproducibility(self):
        mod = load_release_bundle()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bin_dir, repo_root = create_fixture_inputs(tmp_path)
            # Plant hidden/AppleDouble files in bin_dir to verify they are never packaged.
            (bin_dir / ".DS_Store").write_bytes(b"junk")
            (bin_dir / "._unleash").write_bytes(b"appledouble")

            out_a = tmp_path / "out" / "ovpt-unleash-v0.1.0-rc1-linux-x86_64.tar.gz"
            out_b = tmp_path / "out" / "copy.tar.gz"
            mod.package_tarball(
                "v0.1.0-rc1", "linux-x86_64", bin_dir, repo_root, out_a
            )
            mod.package_tarball(
                "v0.1.0-rc1", "linux-x86_64", bin_dir, repo_root, out_b
            )
            self.assertEqual(out_a.read_bytes(), out_b.read_bytes())

            prefix = "ovpt-unleash-v0.1.0-rc1-linux-x86_64"
            with tarfile.open(out_a, "r:gz") as tf:
                members = tf.getmembers()
                names = [m.name for m in members]
                self.assertEqual(names, sorted(names))
                self.assertFalse(
                    any(Path(n).name.startswith(".") for n in names),
                    f"hidden files leaked into tarball: {names}",
                )
                for bname in EXPECTED_BINARIES:
                    member = tf.getmember(f"{prefix}/bin/{bname}")
                    self.assertTrue(member.isfile())
                    self.assertEqual(member.mode & 0o777, 0o755)
                for dname in EXPECTED_DOCS:
                    member = tf.getmember(f"{prefix}/{dname}")
                    self.assertTrue(member.isfile())
                    self.assertEqual(member.mode & 0o777, 0o644)

    def test_package_tarball_rejects_missing_binary(self):
        mod = load_release_bundle()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bin_dir, repo_root = create_fixture_inputs(tmp_path)
            (bin_dir / "unleash-agent-worker").unlink()
            with self.assertRaises(FileNotFoundError):
                mod.package_tarball(
                    "v0.1.0",
                    "linux-x86_64",
                    bin_dir,
                    repo_root,
                    tmp_path / "bad.tar.gz",
                )

    def test_stage_deb_control_desktop_binaries_and_docs(self):
        mod = load_release_bundle()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bin_dir, repo_root = create_fixture_inputs(tmp_path)
            stage_dir = tmp_path / "deb-arm64"
            mod.stage_deb("v0.1.0-rc.1", "arm64", bin_dir, repo_root, stage_dir)

            control = (stage_dir / "DEBIAN" / "control").read_text(encoding="utf-8")
            self.assertIn("Package: ovpt-unleash\n", control)
            self.assertIn("Version: 0.1.0~rc.1\n", control)
            self.assertIn("Architecture: arm64\n", control)
            self.assertIn("Section: devel\n", control)
            self.assertIn("Priority: optional\n", control)
            self.assertIn("Maintainer: OVPT Unleash Maintainers\n", control)
            self.assertIn("Depends: ", control)
            self.assertIn("libwebkit2gtk-4.1-0", control)
            self.assertIn("libgtk-3-0", control)
            self.assertIn("Description: ", control)
            self.assertEqual(
                (stage_dir / "DEBIAN" / "control").stat().st_mode & 0o777, 0o644
            )

            for bname in EXPECTED_BINARIES:
                p = stage_dir / "usr" / "bin" / bname
                self.assertTrue(p.is_file(), f"missing deb binary: {p}")
                self.assertEqual(p.stat().st_mode & 0o777, 0o755)

            desktop = (
                stage_dir / "usr" / "share" / "applications" / "ovpt-unleash.desktop"
            )
            self.assertTrue(desktop.is_file())
            self.assertEqual(desktop.stat().st_mode & 0o777, 0o644)
            desktop_text = desktop.read_text(encoding="utf-8")
            self.assertIn("[Desktop Entry]", desktop_text)
            self.assertIn("Exec=/usr/bin/unleash-gui", desktop_text)

            for dname in EXPECTED_DOCS:
                p = stage_dir / "usr" / "share" / "doc" / "ovpt-unleash" / dname
                self.assertTrue(p.is_file(), f"missing deb doc: {p}")
                self.assertEqual(p.stat().st_mode & 0o777, 0o644)

            with self.assertRaises(ValueError):
                mod.stage_deb(
                    "v0.1.0", "riscv64", bin_dir, repo_root, tmp_path / "bad-arch"
                )

    def test_stage_macos_app_bundle_plist_helpers_resources_and_symlink(self):
        mod = load_release_bundle()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bin_dir, repo_root = create_fixture_inputs(tmp_path)
            dmg_stage = tmp_path / "dmg-stage"
            app_dir = mod.stage_macos_app(
                "v0.2.0-rc.1",
                bin_dir,
                repo_root,
                dmg_stage,
                commit="0123456789abcdef",
                applications_symlink=True,
            )
            self.assertEqual(app_dir, dmg_stage / "OVPT Unleash.app")
            contents = app_dir / "Contents"

            plist_path = contents / "Info.plist"
            self.assertTrue(plist_path.is_file())
            self.assertEqual(plist_path.stat().st_mode & 0o777, 0o644)
            plist = plistlib.loads(plist_path.read_bytes())
            self.assertEqual(plist["CFBundleExecutable"], "unleash-gui")
            self.assertEqual(plist["CFBundleIdentifier"], "org.ovpt.unleash")
            self.assertEqual(plist["CFBundleName"], "OVPT Unleash")
            self.assertEqual(plist["CFBundlePackageType"], "APPL")
            self.assertEqual(plist["CFBundleShortVersionString"], "0.2.0")
            self.assertRegex(
                plist["CFBundleVersion"],
                r"^(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){0,2}$",
            )
            self.assertNotIn("0123456789abcdef", plist["CFBundleVersion"])
            self.assertEqual(plist["LSMinimumSystemVersion"], "15.0")

            plutil_bin = shutil.which("plutil")
            if plutil_bin is not None:
                lint = subprocess.run(
                    [plutil_bin, "-lint", str(plist_path)],
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                self.assertEqual(
                    lint.returncode, 0, f"plutil -lint failed: {lint.stdout} {lint.stderr}"
                )

            gui_bin = contents / "MacOS" / "unleash-gui"
            self.assertTrue(gui_bin.is_file())
            self.assertEqual(gui_bin.stat().st_mode & 0o777, 0o755)
            # Must copy exact bytes (never strip ad-hoc Apple Silicon binaries).
            self.assertEqual(
                gui_bin.read_bytes(), (bin_dir / "unleash-gui").read_bytes()
            )

            for helper in (
                "unleashd",
                "unleash",
                "unleash-process-host",
                "unleash-agent-worker",
            ):
                hp = contents / "Helpers" / helper
                self.assertTrue(hp.is_file(), f"missing helper: {hp}")
                self.assertEqual(hp.stat().st_mode & 0o777, 0o755)
                self.assertEqual(hp.read_bytes(), (bin_dir / helper).read_bytes())

            for dname in EXPECTED_DOCS:
                rp = contents / "Resources" / dname
                self.assertTrue(rp.is_file(), f"missing resource: {rp}")
                self.assertEqual(rp.stat().st_mode & 0o777, 0o644)

            apps_link = dmg_stage / "Applications"
            self.assertTrue(apps_link.is_symlink())
            self.assertEqual(os.readlink(apps_link), "/Applications")

    def test_macos_bundle_versions_apple_spec_and_monotonic_order(self):
        mod = load_release_bundle()
        short_re = re.compile(r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$")
        bundle_re = re.compile(r"^(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){0,2}$")
        to_tuple = lambda s: tuple(int(p) for p in s.split("."))

        cases = [
            ("v1.0.0", "1.0.0"),
            ("v1.0.0-rc.1", "1.0.0"),
            ("v2.3.4-beta.2", "2.3.4"),
            ("v1.2", "1.2.0"),
            ("v2026.12.04", "2026.12.4"),
            ("v26.12.20.0-rc.0", "26.1220.0"),
            ("v26.12.20.0", "26.1220.0"),
            ("v26.12.20.1", "26.1220.1"),
            ("v28.02.29.2-rc.1", "28.229.2"),
            ("rc-1", "0.0.0"),
            ("custom-tag", "0.0.0"),
        ]
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bin_dir, repo_root = create_fixture_inputs(tmp_path)
            plutil_bin = shutil.which("plutil")
            for idx, (tag, expected_short) in enumerate(cases):
                stage = tmp_path / f"stage-{idx}"
                app_dir = mod.stage_macos_app(
                    tag,
                    bin_dir,
                    repo_root,
                    stage,
                    commit="deadbeefcafebabe0123456789abcdef01234567",
                )
                plist_path = app_dir / "Contents" / "Info.plist"
                plist = plistlib.loads(plist_path.read_bytes())
                self.assertEqual(
                    plist["CFBundleShortVersionString"],
                    expected_short,
                    f"tag={tag}",
                )
                self.assertRegex(plist["CFBundleShortVersionString"], short_re)
                self.assertRegex(plist["CFBundleVersion"], bundle_re)
                self.assertNotIn("deadbeef", plist["CFBundleVersion"])
                if plutil_bin is not None:
                    lint = subprocess.run(
                        [plutil_bin, "-lint", str(plist_path)],
                        capture_output=True,
                        text=True,
                        timeout=10,
                    )
                    self.assertEqual(
                        lint.returncode,
                        0,
                        f"plutil -lint failed for {tag}: {lint.stdout} {lint.stderr}",
                    )

        chain = [
            "rc-1",
            "rc-2",
            "v1.0.0-alpha.1",
            "v1.0.0-beta.2",
            "v1.0.0-rc",
            "v1.0.0-rc.0",
            "v1.0.0-rc.1",
            "v1.0.0-rc.2",
            "v1.0.0",
            "v1.0.1-rc.1",
            "v1.0.1",
            "v2.3.4-beta.2",
            "v2.3.4",
            "v26.01.01.0-rc.0",
            "v26.01.01.0",
            "v26.12.20.0-dev.1",
            "v26.12.20.0-alpha.0",
            "v26.12.20.0-beta.0",
            "v26.12.20.0-rc",
            "v26.12.20.0-rc.0",
            "v26.12.20.0-rc.1",
            "v26.12.20.0-rc.999",
            "v26.12.20.0-rc.1000",
            "v26.12.20.0",
            "v26.12.20.1-rc.0",
            "v26.12.20.1",
            "v26.12.21.0",
            "v26.12.31.0",
            "v27.01.01.0",
            "v28.02.28.0",
            "v28.02.29.0",
            "v28.02.29.2-rc.1",
            "v28.02.29.2",
            "v28.03.01.0",
        ]
        bundle_tuples = [to_tuple(mod.macos_bundle_versions(tag)[1]) for tag in chain]
        for earlier, later in zip(bundle_tuples, bundle_tuples[1:]):
            self.assertLess(earlier, later, f"expected monotonic order: {bundle_tuples}")

        # Strict monotonicity of CFBundleShortVersionString across distinct releases
        # (2 fixes same day, 2 days, month/year transition, transition from last served v1.0.0 / legacy 26.12.21).
        stable_chain = [
            "v1.0.0",
            "v26.01.01.0",
            "v26.12.20.0",
            "v26.12.20.1",
            "v26.12.21.0",
            "v26.12.31.0",
            "v27.01.01.0",
            "v28.02.29.2",
            "v28.03.01.0",
        ]
        short_tuples = [to_tuple(mod.macos_bundle_versions(tag)[0]) for tag in stable_chain]
        for earlier, later in zip(short_tuples, short_tuples[1:]):
            self.assertLess(earlier, later, f"expected strict short-version order: {short_tuples}")

        # Transition from last served legacy CalVer scheme (26.12.21 / 26.12.210099000):
        # even v26.01.01.0 -> (26, 101, 0) / (26, 101, 99000) is strictly > (26, 12, ...).
        first_new_short, first_new_bundle = mod.macos_bundle_versions("v26.01.01.0")
        self.assertGreater(to_tuple(first_new_short), (26, 12, 31))
        self.assertGreater(to_tuple(first_new_bundle), (26, 12, 310_099_000))

        # FIAB-049 strict CalVer acceptance and fail-closed rejections:
        self.assertEqual(mod.validate_calver_tag("v26.12.20.0"), "v26.12.20.0")
        self.assertEqual(mod.validate_calver_tag("v28.02.29.2-rc.1"), "v28.02.29.2-rc.1")
        for bad_calver in (
            "v26.02.29.0",
            "v1.2.3",
            "v26.12.20.0-latest",
            "v26.12.20.1000",
            "v26.12.20.0-rc.1.2",
            "v26.12.20.0-rc.9999",
            "v26.12.20.0-foo",
        ):
            with self.assertRaises(ValueError, msg=f"expected rejection for {bad_calver!r}"):
                mod.validate_calver_tag(bad_calver)
        with self.assertRaises(ValueError):
            mod.macos_bundle_versions("v26.02.29.0")
        with self.assertRaises(ValueError):
            mod.macos_bundle_versions("v26.12.20.0-rc.1.2")
        with self.assertRaises(ValueError):
            mod.macos_bundle_versions("v26.12.20.0-rc.9999")
        with self.assertRaises(ValueError):
            mod.macos_bundle_versions("v26.12.20.0-foo")

    def test_write_sha256sums_sorted_excludes_self_and_matches_standard_format(self):
        mod = load_release_bundle()
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "zeta.bin").write_bytes(b"zeta")
            (d / "alpha.tar.gz").write_bytes(b"alpha")
            (d / "SHA256SUMS").write_text("stale\n", encoding="utf-8")
            (d / ".DS_Store").write_bytes(b"junk")

            sums_path = mod.write_sha256sums(d)
            self.assertEqual(sums_path, d / "SHA256SUMS")
            lines = sums_path.read_text(encoding="utf-8").splitlines()
            expected = [
                f"{hashlib.sha256(b'alpha').hexdigest()}  alpha.tar.gz",
                f"{hashlib.sha256(b'zeta').hexdigest()}  zeta.bin",
            ]
            self.assertEqual(lines, expected)

        with tempfile.TemporaryDirectory() as empty_tmp:
            with self.assertRaises(ValueError):
                mod.write_sha256sums(Path(empty_tmp))

    def test_write_sha256sums_and_aggregate_assets_fail_closed_on_unexpected_files(self):
        mod = load_release_bundle()
        tag = "v1.0.0-rc.1"
        expected = mod.expected_release_assets(tag, include_linux_arm64=True)
        self.assertEqual(len(expected), 10)
        expected_no_arm = mod.expected_release_assets(tag, include_linux_arm64=False)
        self.assertEqual(len(expected_no_arm), 8)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            download_dir = root / "downloaded"
            assets_dir = root / "assets"

            for idx, name in enumerate(expected):
                sub = download_dir / f"job-{idx % 4}"
                sub.mkdir(parents=True, exist_ok=True)
                (sub / name).write_bytes(f"payload-{name}".encode("utf-8"))

            sums_path, staged = mod.aggregate_release_assets(
                download_dir, assets_dir, tag, include_linux_arm64=True
            )
            self.assertEqual(staged, expected)
            self.assertTrue(sums_path.is_file())
            sum_names = [line.split("  ", 1)[1] for line in sums_path.read_text(encoding="utf-8").splitlines()]
            self.assertEqual(sum_names, list(expected))

            # Unexpected regular file directly inside assets_dir breaks write_sha256sums fail-closed.
            intruder = assets_dir / "intruder.bin"
            intruder.write_bytes(b"intruder")
            with self.assertRaisesRegex(ValueError, "unexpected"):
                mod.write_sha256sums(assets_dir, expected_assets=expected)

            cli_bad_sums = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT_PATH),
                    "write-sha256sums",
                    "--dir",
                    str(assets_dir),
                    "--tag",
                    tag,
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(cli_bad_sums.returncode, 0)
            self.assertIn("unexpected", cli_bad_sums.stderr)
            intruder.unlink()

            # Missing expected asset fails closed.
            (assets_dir / expected[0]).unlink()
            with self.assertRaisesRegex(ValueError, "missing"):
                mod.write_sha256sums(assets_dir, expected_assets=expected)

            # Unexpected regular file in download_dir breaks aggregate_release_assets (Python + CLI) fail-closed.
            extra_file = download_dir / "job-0" / "unexpected-regular-file.txt"
            extra_file.write_bytes(b"sneaky")
            with self.assertRaisesRegex(ValueError, "unexpected"):
                mod.aggregate_release_assets(
                    download_dir, root / "assets-bad", tag, include_linux_arm64=True
                )
            cli_bad_agg = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT_PATH),
                    "aggregate-assets",
                    "--download-dir",
                    str(download_dir),
                    "--assets-dir",
                    str(root / "assets-bad-cli"),
                    "--tag",
                    tag,
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(cli_bad_agg.returncode, 0)
            self.assertIn("unexpected", cli_bad_agg.stderr)
            extra_file.unlink()

            # Hidden artifact in download_dir fails closed too.
            hidden_file = download_dir / "job-1" / ".hidden-junk"
            hidden_file.write_bytes(b"junk")
            with self.assertRaisesRegex(ValueError, "unexpected"):
                mod.aggregate_release_assets(
                    download_dir, root / "assets-hidden", tag, include_linux_arm64=True
                )
            hidden_file.unlink()

            # Duplicate asset across download subdirs fails closed.
            dup_file = download_dir / "job-3" / expected[0]
            if not dup_file.exists():
                dup_file.write_bytes(b"dup")
                with self.assertRaisesRegex(ValueError, "duplicate"):
                    mod.aggregate_release_assets(
                        download_dir, root / "assets-dup", tag, include_linux_arm64=True
                    )
                dup_file.unlink()

            # Without arm64, unexpected arm64 files in staging fail closed, and exact 8 succeed.
            arm64_dir = root / "dl-no-arm64"
            arm64_dir.mkdir()
            for name in expected_no_arm:
                (arm64_dir / name).write_bytes(f"p-{name}".encode("utf-8"))
            sums_no_arm, staged_no_arm = mod.aggregate_release_assets(
                arm64_dir, root / "assets-no-arm", tag, include_linux_arm64=False
            )
            self.assertEqual(staged_no_arm, expected_no_arm)
            self.assertTrue(sums_no_arm.is_file())

    def test_release_workflow_enforces_strict_asset_allowlist(self):
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertIn("aggregate-assets", text)
        self.assertIn("expected-assets", text)
        self.assertNotIn('find "$ASSETS_DIR" -maxdepth 1 -type f', text)

    def test_render_notes_contains_metadata_table_verification_unsigned_notice_and_custom(
        self,
    ):
        mod = load_release_bundle()
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            for fname in (
                "ovpt-unleash-v0.1.0-linux-x86_64.tar.gz",
                "ovpt-unleash_0.1.0_amd64.deb",
                "ovpt-unleash-v0.1.0-linux-aarch64.tar.gz",
                "ovpt-unleash_0.1.0_arm64.deb",
                "ovpt-unleash-v0.1.0-macos-aarch64.tar.gz",
                "ovpt-unleash-v0.1.0-macos-aarch64.dmg",
                "ovpt-unleash-v0.1.0-source.tar.gz",
                "sbom.cdx.json",
                "THIRD-PARTY-LICENSES",
                "source-package-receipt.json",
            ):
                (assets_dir / fname).write_bytes(fname.encode("utf-8"))
            mod.write_sha256sums(assets_dir)

            notes = mod.render_notes(
                "v0.1.0",
                "6176048364613ce5c757c49981da422186872565",
                assets_dir=assets_dir,
                custom_notes="First multi-platform preview build.",
            )
            self.assertIn("v0.1.0", notes)
            self.assertIn("6176048364613ce5c757c49981da422186872565", notes)
            self.assertIn("sha256sum -c SHA256SUMS", notes)
            self.assertIn("EXT-DIST", notes)
            self.assertIn("EXT-OSS", notes)
            self.assertIn("unsigned", notes.lower())
            self.assertIn("First multi-platform preview build.", notes)
            self.assertIn("ovpt-unleash-v0.1.0-macos-aarch64.dmg", notes)
            self.assertIn("ovpt-unleash_0.1.0_amd64.deb", notes)

    def test_cli_subcommands_end_to_end(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bin_dir, repo_root = create_fixture_inputs(tmp_path)

            res_val = subprocess.run(
                [sys.executable, "-B", str(SCRIPT_PATH), "validate-tag", "v0.3.0-rc.2"],
                capture_output=True,
                text=True,
            )
            self.assertEqual(res_val.returncode, 0, res_val.stderr)
            self.assertEqual(res_val.stdout.strip(), "v0.3.0-rc.2")

            res_bad = subprocess.run(
                [sys.executable, "-B", str(SCRIPT_PATH), "validate-tag", "../oops"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_bad.returncode, 0)

            res_deb = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT_PATH),
                    "debian-version",
                    "v0.3.0-rc.2",
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(res_deb.returncode, 0, res_deb.stderr)
            self.assertEqual(res_deb.stdout.strip(), "0.3.0~rc.2")

            dist_dir = tmp_path / "dist"
            dist_dir.mkdir()
            tar_out = dist_dir / "ovpt-unleash-v0.3.0-rc.2-linux-x86_64.tar.gz"
            subprocess.check_call(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT_PATH),
                    "package-tarball",
                    "--tag",
                    "v0.3.0-rc.2",
                    "--target",
                    "linux-x86_64",
                    "--bin-dir",
                    str(bin_dir),
                    "--repo-root",
                    str(repo_root),
                    "--output",
                    str(tar_out),
                ]
            )
            self.assertTrue(tar_out.is_file())

            subprocess.check_call(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT_PATH),
                    "write-sha256sums",
                    "--dir",
                    str(dist_dir),
                ]
            )
            self.assertTrue((dist_dir / "SHA256SUMS").is_file())

            notes_out = tmp_path / "notes.md"
            custom_notes_file = tmp_path / "custom-notes.md"
            custom_notes_file.write_text("- Bullet release note\n- Second line\n", encoding="utf-8")
            subprocess.check_call(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT_PATH),
                    "render-notes",
                    "--tag",
                    "v0.3.0-rc.2",
                    "--commit",
                    "deadbeef" * 5,
                    "--assets-dir",
                    str(dist_dir),
                    "--notes-file",
                    str(custom_notes_file),
                    "--output",
                    str(notes_out),
                ]
            )
            notes_rendered = notes_out.read_text(encoding="utf-8")
            self.assertIn("- Bullet release note", notes_rendered)

            sha_tool = shutil.which("sha256sum")
            if sha_tool is not None:
                subprocess.check_call([sha_tool, "-c", "SHA256SUMS"], cwd=dist_dir)
            else:
                shasum_tool = shutil.which("shasum")
                if shasum_tool is not None:
                    subprocess.check_call([shasum_tool, "-a", "256", "-c", "SHA256SUMS"], cwd=dist_dir)

    def test_stage_error_paths_and_default_render_notes(self):
        mod = load_release_bundle()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bin_dir, repo_root = create_fixture_inputs(tmp_path)

            non_empty = tmp_path / "non-empty"
            non_empty.mkdir()
            (non_empty / "existing.txt").write_text("occupied", encoding="utf-8")
            with self.assertRaises(FileExistsError):
                mod.stage_deb("v0.1.0", "amd64", bin_dir, repo_root, non_empty)
            with self.assertRaises(FileExistsError):
                mod.stage_macos_app("v0.1.0", bin_dir, repo_root, non_empty)

            (repo_root / "NOTICE").unlink()
            with self.assertRaises(FileNotFoundError):
                mod.stage_deb("v0.1.0", "amd64", bin_dir, repo_root, tmp_path / "deb-missing")

            default_notes = mod.render_notes("v0.1.0", "abcdef012345")
            self.assertIn("# OVPT Unleash v0.1.0", default_notes)
            self.assertIn("sha256sum -c SHA256SUMS", default_notes)
            self.assertNotIn("## Release Notes", default_notes)

    def test_spdx_headers_on_release_scripts(self):
        for path in (SCRIPT_PATH, Path(__file__).resolve()):
            head = path.read_text(encoding="utf-8").splitlines()[:5]
            self.assertTrue(
                any("SPDX-License-Identifier: Apache-2.0" in ln for ln in head),
                f"missing SPDX header in {path}",
            )

    def test_release_workflow_requires_http_404_at_both_availability_checks(self):
        workflow = WORKFLOW_PATH.read_text(encoding="utf-8")
        blocks = extract_run_blocks_from_text(workflow)
        validate = next(block for block in blocks if 'VALID_TAG="$(' in block)
        publish = next(block for block in blocks if "# Fail-closed guard:" in block)
        publish_guard = publish.split("# Fail-closed guard:", 1)[1].split("exp_args=(", 1)[0]
        # The first line is the rest of the comment. The publishing command is excluded.
        publish_guard = "set -euo pipefail\n" + textwrap.dedent(publish_guard.split("\n", 1)[1])

        with tempfile.TemporaryDirectory() as tmp:
            fixture = Path(tmp)
            fake_gh = fixture / "gh"
            fake_gh.write_text(
                f"#!{sys.executable}\n" + textwrap.dedent("""\
                import os
                import sys
                target = "release" if any("releases/tags" in a or a == "release"
                                         for a in sys.argv[1:]) else "tag"
                status = int(os.environ[target.upper() + "_STATUS"])
                if "--include" in sys.argv:
                    print(f"HTTP/2.0 {status}" if status else "unavailable")
                    print()
                if status == 404:
                    print("gh: Not Found (HTTP 404)", file=sys.stderr)
                elif status == 200:
                    print('{"ref":"refs/tags/v1.0.0"}')
                else:
                    print("gh: request id x404x (HTTP 503)", file=sys.stderr)
                sys.exit(0 if status == 200 else 1)
                """),
                encoding="utf-8",
            )
            fake_gh.chmod(0o700)
            for name, block in (("validate", validate), ("publish", publish_guard)):
                for tag, release, expected in (
                    (404, 404, 0), (200, 404, 1), (404, 200, 1),
                    (503, 404, 1), (404, 503, 1), (0, 404, 1), (404, 0, 1),
                ):
                    with self.subTest(stage=name, tag=tag, release=release):
                        sub_env = {
                            "PATH": f"{fixture}{os.pathsep}{os.environ['PATH']}",
                            "EVENT_NAME": "workflow_dispatch",
                            "TAG": "v26.12.20.0",
                            "INPUT_TAG": "v26.12.20.0",
                            "INPUT_PREVIOUS_TAG": "v1.0.0",
                            "INPUT_DRY_RUN": "false",
                            "INPUT_DRAFT": "false",
                            "INPUT_PRERELEASE": "auto",
                            "INPUT_INCLUDE_LINUX_ARM64": "false",
                            "GITHUB_REPOSITORY": "synthetic/unleash",
                            "GITHUB_OUTPUT": str(fixture / "output"),
                            "TAG_STATUS": str(tag),
                            "RELEASE_STATUS": str(release),
                        }
                        if os.environ.get("LD_LIBRARY_PATH"):
                            sub_env["LD_LIBRARY_PATH"] = os.environ["LD_LIBRARY_PATH"]
                        result = subprocess.run(
                            ["bash", "-c", block],
                            cwd=WORKTREE_ROOT,
                            env=sub_env,
                            capture_output=True,
                            text=True,
                            timeout=30,
                        )
                        self.assertEqual(result.returncode, expected, result.stderr + result.stdout)

    def test_release_workflow_security_pinning_and_deliverables(self):
        self.assertTrue(WORKFLOW_PATH.is_file(), f"missing workflow: {WORKFLOW_PATH}")
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("# SPDX-License-Identifier: Apache-2.0\n"))
        self.assertNotIn("REQ-DIST-", text)
        self.assertNotIn("GITHUB_ENV", text)

        self.assertIn("workflow_dispatch:", text)
        self.assertIn("push:", text)
        self.assertIn("- 'v*'", text)
        self.assertNotRegex(text, r"(?m)^\s*(pull_request|release):")

        # 100% SHA-40 pinning on every `uses:` and persist-credentials: false on every checkout.
        uses_refs = re.findall(r"(?m)^\s*(?:-\s*)?uses:\s*([^\s#]+)", text)
        self.assertGreaterEqual(len(uses_refs), 15)
        for ref in uses_refs:
            self.assertRegex(
                ref, r"^[^@]+@[0-9a-f]{40}$", f"unpinned action ref: {ref}"
            )
        checkout_count = len(re.findall(r"uses:\s*actions/checkout@[0-9a-f]{40}", text))
        persist_false_count = len(re.findall(r"persist-credentials:\s*false", text))
        self.assertEqual(checkout_count, 5)
        self.assertEqual(persist_false_count, 5)

        # Fallback regex check on all run blocks even when PyYAML is not installed.
        run_blocks = extract_run_blocks_from_text(text)
        self.assertGreaterEqual(len(run_blocks), 15)
        bash_path = shutil.which("bash")
        for run_block in run_blocks:
            self.assertNotIn("${{ inputs.", run_block)
            self.assertNotIn("${{", run_block)
            if bash_path is not None:
                syntax = subprocess.run(
                    [bash_path, "-n"],
                    input=run_block,
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(
                    syntax.returncode,
                    0,
                    f"bash -n failed on run block:\n{run_block}\nstderr={syntax.stderr}",
                )

        if yaml is not None:
            parsed = yaml.safe_load(text)
            self.assertIsInstance(parsed, dict)
            triggers = parsed.get("on") if "on" in parsed else parsed.get(True)
            self.assertIsInstance(triggers, dict)
            self.assertEqual(set(triggers.keys()), {"push", "workflow_dispatch"})
            self.assertEqual(triggers["push"]["tags"], ["v*"])

            inputs = triggers["workflow_dispatch"]["inputs"]
            for req_input in (
                "tag",
                "previous_tag",
                "dry_run",
                "draft",
                "prerelease",
                "release_name",
                "include_linux_arm64",
                "notes",
            ):
                self.assertIn(req_input, inputs)
            self.assertTrue(inputs["tag"]["required"])
            self.assertEqual(inputs["tag"]["type"], "string")
            self.assertEqual(inputs["dry_run"]["default"], True)
            self.assertEqual(inputs["include_linux_arm64"]["default"], True)

            self.assertEqual(parsed.get("permissions"), {"contents": "read"})
            jobs = parsed["jobs"]
            self.assertEqual(
                set(jobs.keys()),
                {
                    "validate",
                    "source-bundle",
                    "build-linux",
                    "build-macos",
                    "publish-release",
                },
            )
            for job_name, job in jobs.items():
                if job_name == "publish-release":
                    self.assertEqual(
                        job.get("permissions"),
                        {
                            "contents": "write",
                            "packages": "write",
                            "id-token": "write",
                            "attestations": "write",
                        },
                    )
                else:
                    self.assertEqual(
                        job.get("permissions", {"contents": "read"}),
                        {"contents": "read"},
                        f"job {job_name} must not have elevated permissions",
                    )

            self.assertEqual(
                set(jobs["publish-release"]["needs"]),
                {"validate", "source-bundle", "build-linux", "build-macos"},
            )

            for job in jobs.values():
                for step in job.get("steps", []):
                    run_body = step.get("run")
                    if run_body is not None:
                        self.assertNotIn(
                            "${{ inputs.",
                            run_body,
                            f"direct input interpolation in run step: {step.get('name')}",
                        )
                        self.assertNotIn(
                            "${{",
                            run_body,
                            f"direct GitHub expression interpolation in run step: {step.get('name')}",
                        )
                        if bash_path is not None:
                            syntax = subprocess.run(
                                [bash_path, "-n"],
                                input=run_body,
                                capture_output=True,
                                text=True,
                            )
                            self.assertEqual(
                                syntax.returncode,
                                0,
                                f"bash -n failed on step {step.get('name')}: {syntax.stderr}",
                            )

            macos_steps_blob = json.dumps(jobs["build-macos"]["steps"])
            self.assertNotRegex(macos_steps_blob, r"\bstrip\b")

        # Deliverables, binaries, smoke checks, fail-closed tag check, and platforms.
        for bname in EXPECTED_BINARIES:
            self.assertIn(bname, text)
        for fmt in (".tar.gz", ".deb", ".dmg", "source.tar.gz", "SHA256SUMS", "SHA256SUMS.txt"):
            self.assertIn(fmt, text)
        self.assertIn("./target/release/unleash --version", text)
        self.assertIn("./target/release/unleash-gui --version", text)
        self.assertIn("dpkg-deb --root-owner-group --build", text)
        self.assertIn("hdiutil create", text)
        self.assertIn("-format UDZO", text)
        self.assertIn("sha256sum -c SHA256SUMS", text)
        self.assertIn("sha256sum -c SHA256SUMS.txt", text)
        self.assertIn("gh release create", text)
        self.assertIn("ubuntu-24.04-arm", text)
        self.assertIn("macos-latest", text)
        self.assertIn("EXT-DIST", text)
        self.assertIn("EXT-OSS", text)
        self.assertIn("vars.UNLEASH_RELEASE_MANIFEST_URL", text)
        self.assertIn("vars.UNLEASH_RELEASE_PUBLIC_KEY_HEX", text)
        self.assertIn("vars.UNLEASH_RELEASE_KEY_ID", text)
        self.assertEqual(
            text.count("Partial Ed25519 updater trust anchor configuration"),
            2,
            "both build-linux and build-macos must fail closed on partial updater anchors",
        )

    def test_stage_macos_and_deb_bundle_icons_when_present(self):
        mod = load_release_bundle()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bin_dir, repo_root = create_fixture_inputs(tmp_path)
            icons_dir = repo_root / "crates" / "unleash-gui" / "icons"
            icons_dir.mkdir(parents=True, exist_ok=True)
            (icons_dir / "icon.icns").write_bytes(b"icns\x00\x00\x00\x08")
            for name in ("32x32.png", "128x128.png", "128x128@2x.png", "icon.png"):
                (icons_dir / name).write_bytes(b"\x89PNG\r\n\x1a\n" + name.encode("ascii"))

            app_dir = mod.stage_macos_app(
                "v0.2.0", bin_dir, repo_root, tmp_path / "dmg-stage"
            )
            plist = plistlib.loads((app_dir / "Contents" / "Info.plist").read_bytes())
            self.assertEqual(plist["CFBundleIconFile"], "icon.icns")
            bundled_icns = app_dir / "Contents" / "Resources" / "icon.icns"
            self.assertTrue(bundled_icns.is_file())
            self.assertEqual(bundled_icns.read_bytes(), b"icns\x00\x00\x00\x08")

            deb_dir = mod.stage_deb(
                "v0.2.0", "amd64", bin_dir, repo_root, tmp_path / "deb-stage"
            )
            for size in ("32x32", "128x128", "256x256", "512x512"):
                icon_path = (
                    deb_dir
                    / "usr"
                    / "share"
                    / "icons"
                    / "hicolor"
                    / size
                    / "apps"
                    / "ovpt-unleash.png"
                )
                self.assertTrue(icon_path.is_file(), f"missing hicolor icon {icon_path}")

    def test_repo_gui_icons_present_and_valid_headers(self):
        icons_dir = WORKTREE_ROOT / "crates" / "unleash-gui" / "icons"
        icns = icons_dir / "icon.icns"
        self.assertTrue(icns.is_file())
        self.assertEqual(icns.read_bytes()[:4], b"icns")
        for png_name in ("32x32.png", "128x128.png", "128x128@2x.png", "icon.png"):
            p = icons_dir / png_name
            self.assertTrue(p.is_file(), f"missing {p}")
            self.assertEqual(p.read_bytes()[:8], b"\x89PNG\r\n\x1a\n")
        tauri_conf = json.loads(
            (WORKTREE_ROOT / "crates" / "unleash-gui" / "tauri.conf.json").read_text(
                encoding="utf-8"
            )
        )
        configured_icons = tauri_conf.get("bundle", {}).get("icon", [])
        self.assertEqual(
            configured_icons,
            [
                "icons/32x32.png",
                "icons/128x128.png",
                "icons/128x128@2x.png",
                "icons/icon.icns",
                "icons/icon.png",
            ],
        )
        for rel in configured_icons:
            self.assertTrue((WORKTREE_ROOT / "crates" / "unleash-gui" / rel).is_file())


if __name__ == "__main__":
    unittest.main()
