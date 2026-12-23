#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Unit and integration tests for tools/generate_sbom.py and M7 packaging.

Authorities: ADR-14 (Q-06, Q-16), INV-046, INV-049, INV-055, EXT-OSS, EXT-DIST.
"""
import base64
import hashlib
import importlib.util
import json
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
TOOLS_DIR = Path(__file__).resolve().parent
GENERATOR_PATH = TOOLS_DIR / "generate_sbom.py"
SOURCE_PACKAGE_PATH = TOOLS_DIR / "source-package.py"
WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "release-package.yml"
PURL_RE = re.compile(r"^pkg:(cargo|npm)/[A-Za-z0-9._%~/-]+@[^\s@+]+$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
HEX128_RE = re.compile(r"^[0-9a-f]{128}$")


def load_generator():
    if not GENERATOR_PATH.exists():
        raise AssertionError(f"missing generator script: {GENERATOR_PATH}")
    spec = importlib.util.spec_from_file_location("generate_sbom", GENERATOR_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def get_prop(obj, name):
    for prop in obj.get("properties", []):
        if prop.get("name") == name:
            return prop.get("value")
    return None


class SbomGeneratorTests(unittest.TestCase):
    def test_reproducibility_byte_for_byte(self):
        gen = load_generator()
        sbom_a = gen.render_sbom_bytes(REPO_ROOT)
        sbom_b = gen.render_sbom_bytes(REPO_ROOT)
        self.assertEqual(sbom_a, sbom_b)

        notices_a = gen.render_third_party_licenses_bytes(REPO_ROOT)
        notices_b = gen.render_third_party_licenses_bytes(REPO_ROOT)
        self.assertEqual(notices_a, notices_b)

    def test_cyclonedx_15_structure_sorting_honesty_and_key_components(self):
        gen = load_generator()
        bom = json.loads(gen.render_sbom_bytes(REPO_ROOT).decode("utf-8"))

        self.assertEqual(bom["bomFormat"], "CycloneDX")
        self.assertEqual(bom["specVersion"], "1.5")
        self.assertEqual(bom["version"], 1)

        meta = bom["metadata"]
        self.assertEqual(meta["component"]["name"], "ovpt-unleash")
        self.assertEqual(meta["component"]["type"], "application")
        licenses = meta["component"]["licenses"]
        self.assertTrue(
            any(entry.get("license", {}).get("id") == "Apache-2.0" for entry in licenses),
            f"expected Apache-2.0 license in metadata.component: {licenses}",
        )
        tools_blob = json.dumps(meta["tools"])
        self.assertIn("tools/generate_sbom.py", tools_blob)
        self.assertEqual(meta["timestamp"], gen.DEFAULT_TIMESTAMP)

        # Honesty & traceability metadata properties (E3 / M4)
        self.assertEqual(get_prop(meta, "unleash:sbom:generation_mode"), "lockfile-only-offline")
        self.assertEqual(get_prop(meta, "unleash:sbom:third_party_license_resolution"), "pending-ext-oss")
        self.assertEqual(get_prop(meta, "unleash:policy:cargo_deny_scope"), "cargo-only")
        self.assertIn("spikes", get_prop(meta, "unleash:sbom:excluded_scopes") or "")

        components = bom["components"]
        self.assertGreater(len(components), 1000)

        seen_purls = set()
        seen_keys = set()
        sort_keys = []
        by_eco_name = {}

        for comp in components:
            self.assertEqual(comp["type"], "library")
            purl = comp["purl"]
            self.assertRegex(purl, PURL_RE)
            self.assertEqual(comp["bom-ref"], purl)
            self.assertNotIn(purl, seen_purls, f"duplicate purl: {purl}")
            seen_purls.add(purl)

            eco = get_prop(comp, "unleash:ecosystem")
            scope = get_prop(comp, "unleash:scope")
            self.assertIn(eco, {"cargo", "npm"})
            self.assertIn(scope, {"workspace", "external"})
            self.assertEqual(comp["scope"], "required")

            key = (eco, comp["name"], comp["version"])
            self.assertNotIn(key, seen_keys, f"duplicate component key: {key}")
            seen_keys.add(key)
            sort_keys.append(key)
            by_eco_name.setdefault((eco, comp["name"]), []).append(comp)

            hashes = comp.get("hashes", [])
            if eco == "cargo" and scope == "external":
                self.assertEqual(len(hashes), 1)
                self.assertEqual(hashes[0]["alg"], "SHA-256")
                self.assertRegex(hashes[0]["content"], HEX64_RE)
            elif eco == "npm":
                self.assertEqual(len(hashes), 1)
                self.assertEqual(hashes[0]["alg"], "SHA-512")
                self.assertRegex(hashes[0]["content"], HEX128_RE)

        self.assertEqual(sort_keys, sorted(sort_keys), "components must be strictly sorted")

        for crate in ["rusqlite", "tokio", "ring", "ratatui", "tauri"]:
            matches = by_eco_name.get(("cargo", crate), [])
            self.assertTrue(matches, f"missing external cargo crate: {crate}")
            self.assertTrue(
                all(get_prop(c, "unleash:scope") == "external" for c in matches),
                f"{crate} should have external scope",
            )

        for crate in [
            "unleash-daemon",
            "unleash-update",
            "unleash-connectors",
            "unleash-guard-adapter",
        ]:
            matches = by_eco_name.get(("cargo", crate), [])
            self.assertEqual(len(matches), 1, f"missing workspace cargo crate: {crate}")
            self.assertEqual(get_prop(matches[0], "unleash:scope"), "workspace")
            self.assertEqual(matches[0]["licenses"][0]["license"]["id"], "Apache-2.0")

        for pkg in ["react", "vite", "vitest"]:
            matches = by_eco_name.get(("npm", pkg), [])
            self.assertTrue(matches, f"missing npm package: {pkg}")
            self.assertTrue(
                all(get_prop(c, "unleash:scope") == "external" for c in matches),
                f"{pkg} should have external scope",
            )

        scoped_matches = by_eco_name.get(("npm", "@codemirror/state"), [])
        self.assertTrue(scoped_matches, "missing scoped npm package @codemirror/state")
        self.assertTrue(
            scoped_matches[0]["purl"].startswith("pkg:npm/%40codemirror/state@"),
            f"unexpected scoped purl: {scoped_matches[0]['purl']}",
        )

    def test_purl_encodes_semver_plus_and_scoped_npm(self):
        gen = load_generator()
        self.assertEqual(
            gen.make_purl("cargo", "ring", "0.17.14+build.1"),
            "pkg:cargo/ring@0.17.14%2Bbuild.1",
        )
        self.assertEqual(
            gen.make_purl("npm", "@scope/pkg", "1.2.3+meta.4"),
            "pkg:npm/%40scope/pkg@1.2.3%2Bmeta.4",
        )

    def test_sri_dynamic_algorithms_and_length_validation(self):
        gen = load_generator()
        for prefix, alg, hasher in [
            ("sha512", "SHA-512", hashlib.sha512),
            ("sha384", "SHA-384", hashlib.sha384),
            ("sha256", "SHA-256", hashlib.sha256),
        ]:
            raw = hasher(b"ovpt-unleash").digest()
            sri = f"{prefix}-{base64.b64encode(raw).decode('ascii')}"
            decoded = gen._decode_sri(sri)
            self.assertEqual(decoded, {"alg": alg, "content": raw.hex()})

        # Wrong decoded byte length for sha512 must raise ValueError
        wrong_len = "sha512-" + base64.b64encode(b"too-short").decode("ascii")
        with self.assertRaises(ValueError):
            gen._decode_sri(wrong_len)

        # Unsupported algorithms must raise ValueError
        for bad_prefix in ("md5", "sha1"):
            bad = f"{bad_prefix}-" + base64.b64encode(b"\x00" * 20).decode("ascii")
            with self.assertRaises(ValueError):
                gen._decode_sri(bad)

    def test_cargo_lock_pure_python_parser_matches_tomllib(self):
        gen = load_generator()
        try:
            import tomllib  # type: ignore[import-not-found]
        except ModuleNotFoundError:
            self.skipTest("tomllib not available in this Python version")

        raw = (REPO_ROOT / "Cargo.lock").read_text(encoding="utf-8")
        fallback_pkgs = gen._parse_cargo_lock_fallback(raw)
        stdlib_pkgs = tomllib.loads(raw)["package"]
        self.assertEqual(len(fallback_pkgs), len(stdlib_pkgs))
        for parsed, expected in zip(fallback_pkgs, stdlib_pkgs):
            self.assertEqual(parsed["name"], expected["name"])
            self.assertEqual(parsed["version"], expected["version"])
            self.assertEqual(parsed.get("source"), expected.get("source"))
            self.assertEqual(parsed.get("checksum"), expected.get("checksum"))

    def test_third_party_licenses_contents_and_honesty_limits(self):
        gen = load_generator()
        text = gen.render_third_party_licenses_bytes(REPO_ROOT).decode("utf-8")
        self.assertIn("Apache-2.0", text)
        self.assertIn("deny.toml", text)
        self.assertIn("lockfile-only-offline", text)
        self.assertIn("EXT-OSS", text)
        self.assertIn("cargo-only", text)
        self.assertIn("spikes/", text)
        for allowed in ["MIT", "BSD-3-Clause", "MPL-2.0", "ISC"]:
            self.assertIn(allowed, text)
        self.assertIn("Matt Pocock", text)
        self.assertIn("HumanLayer", text)
        self.assertIn("pkg:cargo/rusqlite@", text)
        self.assertIn("pkg:npm/react@", text)
        self.assertNotIn("pkg:cargo/unleash-daemon@", text)

    def test_committed_files_pass_cli_check(self):
        result = subprocess.run(
            [sys.executable, "-B", str(GENERATOR_PATH), "--check"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
        )
        self.assertEqual(
            result.returncode,
            0,
            f"--check failed:\nstdout={result.stdout}\nstderr={result.stderr}",
        )

    def test_cli_write_and_check_detects_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_root = Path(tmp)
            for rel in [
                "Cargo.toml",
                "Cargo.lock",
                "deny.toml",
                "LICENSE",
                "NOTICE",
                "skills-lock.json",
                "apps/gui-renderer/package.json",
                "apps/gui-renderer/pnpm-lock.yaml",
                ".agents/licenses/mattpocock-skills.MIT.txt",
                ".agents/licenses/humanlayer-show-me.MIT.txt",
            ]:
                dst = tmp_root / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(REPO_ROOT / rel, dst)
            for crate_toml in (REPO_ROOT / "crates").glob("*/Cargo.toml"):
                rel = crate_toml.relative_to(REPO_ROOT)
                dst = tmp_root / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(crate_toml, dst)

            before = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(tmp_root), "--check"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(before.returncode, 0)

            written = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(tmp_root), "--write"],
                capture_output=True,
                text=True,
            )
            self.assertEqual(written.returncode, 0, written.stderr)

            sbom_path = tmp_root / "qualification" / "packaging" / "sbom.cdx.json"
            notices_path = tmp_root / "qualification" / "packaging" / "THIRD-PARTY-LICENSES"
            self.assertTrue(sbom_path.is_file())
            self.assertTrue(notices_path.is_file())

            ok = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(tmp_root), "--check"],
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)

            original_sbom = sbom_path.read_bytes()
            sbom_path.write_bytes(original_sbom + b"\n")
            drifted_sbom = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(tmp_root), "--check"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(drifted_sbom.returncode, 0)

            sbom_path.write_bytes(original_sbom)
            notices_path.write_text(
                notices_path.read_text(encoding="utf-8") + "tampered\n",
                encoding="utf-8",
            )
            drifted_notices = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(tmp_root), "--check"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(drifted_notices.returncode, 0)

    def test_check_spdx_pass_fail_and_relative_exclusions(self):
        with tempfile.TemporaryDirectory() as tmp:
            # Nest repo inside a parent named 'dist' to prove S1: exclusions apply to rel.parts only
            root = Path(tmp) / "dist" / "repo"
            (root / "crates" / "demo" / "src").mkdir(parents=True)
            (root / "crates" / "demo" / "target").mkdir(parents=True)
            (root / "apps" / "gui-renderer" / "src").mkdir(parents=True)
            (root / "tools").mkdir(parents=True)

            rs_file = root / "crates" / "demo" / "src" / "lib.rs"
            ignored_rs = root / "crates" / "demo" / "target" / "generated.rs"
            ts_file = root / "apps" / "gui-renderer" / "src" / "app.tsx"
            py_file = root / "tools" / "helper.py"

            rs_file.write_text("// SPDX-License-Identifier: Apache-2.0\npub fn ok() {}\n", encoding="utf-8")
            ignored_rs.write_text("pub fn ignored() {}\n", encoding="utf-8")
            ts_file.write_text("// SPDX-License-Identifier: Apache-2.0\nexport const x = 1;\n", encoding="utf-8")
            py_file.write_text("#!/usr/bin/env python3\n# SPDX-License-Identifier: Apache-2.0\n", encoding="utf-8")

            ok = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(root), "--check-spdx"],
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
            self.assertIn("scanned: 3, present: 3, missing: 0", ok.stdout)

            ts_file.write_text("export const x = 1;\n", encoding="utf-8")
            fail = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(root), "--check-spdx"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(fail.returncode, 0)
            self.assertIn("scanned: 3, present: 2, missing: 1", fail.stdout)
            self.assertIn("apps/gui-renderer/src/app.tsx", fail.stdout)

    def test_prepare_source_inputs_reads_pinned_commit_ignoring_dirty_worktree(self):
        """Regression test for B2/E2: dirty working tree must never pollute commit-pinned inputs."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            repo = tmp_path / "repo"
            repo.mkdir()
            subprocess.check_call(["git", "init", "-q"], cwd=repo)
            subprocess.check_call(["git", "config", "user.name", "Test"], cwd=repo)
            subprocess.check_call(["git", "config", "user.email", "test@example.com"], cwd=repo)

            (repo / "crates" / "unleash-demo").mkdir(parents=True)
            (repo / "apps" / "gui-renderer").mkdir(parents=True)
            (repo / ".agents" / "licenses").mkdir(parents=True)

            sri_committed = "sha512-" + base64.b64encode(hashlib.sha512(b"committed-pkg").digest()).decode("ascii")
            sri_dirty = "sha512-" + base64.b64encode(hashlib.sha512(b"dirty-pkg").digest()).decode("ascii")

            committed_files = {
                "LICENSE": "Apache-2.0\n",
                "NOTICE": "OVPT Unleash committed notice\n",
                "CONTRIBUTING.md": "# Contributing\n",
                "SECURITY.md": "# Security\n",
                "README.md": "# Readme\n",
                "deny.toml": '[licenses]\nallow = ["Apache-2.0", "MIT"]\n',
                "Cargo.toml": (
                    '[workspace]\nmembers = ["crates/unleash-demo"]\nexclude = ["spikes"]\n\n'
                    '[workspace.package]\nversion = "0.1.0"\nlicense = "Apache-2.0"\n'
                ),
                "crates/unleash-demo/Cargo.toml": (
                    '[package]\nname = "unleash-demo"\nversion = "0.1.0"\nlicense.workspace = true\n'
                ),
                "Cargo.lock": (
                    'version = 4\n\n'
                    '[[package]]\nname = "unleash-demo"\nversion = "0.1.0"\n\n'
                    '[[package]]\nname = "committed-crate"\nversion = "1.0.0"\n'
                    'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                    f'checksum = "{hashlib.sha256(b"committed-crate").hexdigest()}"\n'
                ),
                "apps/gui-renderer/package.json": '{"name": "@unleash/gui-renderer", "version": "0.1.0"}\n',
                "apps/gui-renderer/pnpm-lock.yaml": (
                    "lockfileVersion: '9.0'\n\npackages:\n\n"
                    f"  committed-npm@1.0.0:\n    resolution: {{integrity: {sri_committed}}}\n"
                ),
                ".agents/licenses/demo.MIT.txt": "MIT License — Committed Skill\n",
            }
            for rel, content in committed_files.items():
                (repo / rel).write_text(content, encoding="utf-8")

            subprocess.check_call(["git", "add", "."], cwd=repo)
            subprocess.check_call(["git", "commit", "-q", "-m", "init"], cwd=repo)
            commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo).decode("ascii").strip()

            # Mutate the working tree WITHOUT committing!
            (repo / "NOTICE").write_text("DIRTY UNCOMMITTED NOTICE\n", encoding="utf-8")
            (repo / "deny.toml").write_text('[licenses]\nallow = ["DIRTY-LICENSE"]\n', encoding="utf-8")
            (repo / ".agents/licenses/demo.MIT.txt").write_text("DIRTY LICENSE TEXT\n", encoding="utf-8")
            (repo / "Cargo.lock").write_text(
                committed_files["Cargo.lock"]
                + '\n[[package]]\nname = "dirty-crate"\nversion = "9.9.9"\n'
                + 'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                + f'checksum = "{hashlib.sha256(b"dirty-crate").hexdigest()}"\n',
                encoding="utf-8",
            )
            (repo / "apps/gui-renderer/pnpm-lock.yaml").write_text(
                committed_files["apps/gui-renderer/pnpm-lock.yaml"]
                + f"\n  dirty-npm@9.9.9:\n    resolution: {{integrity: {sri_dirty}}}\n",
                encoding="utf-8",
            )

            meta_dir = tmp_path / "inputs"
            out_dir = tmp_path / "packaged"
            prep = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(GENERATOR_PATH),
                    "--root",
                    str(repo),
                    "--prepare-source-inputs",
                    str(meta_dir),
                    "--commit",
                    commit,
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(prep.returncode, 0, prep.stdout + prep.stderr)

            bom = json.loads((meta_dir / "sbom.source-candidate.cdx.json").read_text(encoding="utf-8"))
            names = {c["name"] for c in bom["components"]}
            self.assertEqual(names, {"unleash-demo", "committed-crate", "committed-npm"})
            self.assertNotIn("dirty-crate", names)
            self.assertNotIn("dirty-npm", names)

            notices = (meta_dir / "THIRD-PARTY-LICENSES.candidate").read_text(encoding="utf-8")
            self.assertTrue(notices.startswith(f"OVPT Unleash source candidate {commit}\n"))
            self.assertIn("OVPT Unleash committed notice", notices)
            self.assertNotIn("DIRTY", notices)
            self.assertNotIn("dirty-crate", notices)
            self.assertNotIn("dirty-npm", notices)

            graph = json.loads((meta_dir / "source-lock-graph.json").read_text(encoding="utf-8"))
            self.assertEqual(
                get_prop(bom["metadata"], "unleash:lockfile:Cargo.lock:sha256"),
                graph["lock_sha256"]["Cargo.lock"],
            )
            self.assertEqual(
                get_prop(bom["metadata"], "unleash:lockfile:apps/gui-renderer/pnpm-lock.yaml:sha256"),
                graph["lock_sha256"]["apps/gui-renderer/pnpm-lock.yaml"],
            )

            # Packaging the pinned commit must succeed even with dirty working tree!
            pkg = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SOURCE_PACKAGE_PATH),
                    commit,
                    str(out_dir),
                    "--inputs",
                    str(meta_dir),
                ],
                cwd=repo,
                capture_output=True,
                text=True,
            )
            self.assertEqual(pkg.returncode, 0, pkg.stdout + pkg.stderr)
            receipt = json.loads((out_dir / "source-package-receipt.json").read_text(encoding="utf-8"))
            self.assertTrue(receipt["reproduced_byte_for_byte"])

    def test_prepare_source_inputs_and_source_package_end_to_end(self):
        commit = (
            subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO_ROOT)
            .decode("ascii")
            .strip()
        )
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            meta_dir = tmp_path / "inputs"
            out_dir = tmp_path / "packaged"

            prep = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(GENERATOR_PATH),
                    "--prepare-source-inputs",
                    str(meta_dir),
                    "--commit",
                    commit,
                ],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertEqual(prep.returncode, 0, prep.stdout + prep.stderr)

            pkg = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SOURCE_PACKAGE_PATH),
                    commit,
                    str(out_dir),
                    "--inputs",
                    str(meta_dir),
                ],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertEqual(pkg.returncode, 0, pkg.stdout + pkg.stderr)

            receipt = json.loads((out_dir / "source-package-receipt.json").read_text(encoding="utf-8"))
            self.assertTrue(receipt["reproduced_byte_for_byte"])
            self.assertEqual(receipt["commit"], commit)

            archive_path = out_dir / f"ovpt-unleash-{commit[:12]}-source.tar.gz"
            self.assertTrue(archive_path.is_file())
            prefix = f"ovpt-unleash-{commit[:12]}/"
            with tarfile.open(archive_path, "r:gz") as tf:
                sbom_member = tf.getmember(prefix + "sbom.cdx.json")
                embedded_bom = json.loads(tf.extractfile(sbom_member).read().decode("utf-8"))
                self.assertEqual(embedded_bom["metadata"]["component"]["version"], commit)
                self.assertEqual(embedded_bom["specVersion"], "1.5")

                notices_member = tf.getmember(prefix + "THIRD-PARTY-LICENSES")
                embedded_notices = tf.extractfile(notices_member).read().decode("utf-8")
                self.assertTrue(
                    embedded_notices.startswith(f"OVPT Unleash source candidate {commit}\n")
                )

    def test_release_workflow_hardening_and_authorities(self):
        self.assertTrue(WORKFLOW_PATH.is_file(), f"missing workflow: {WORKFLOW_PATH}")
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("# SPDX-License-Identifier: Apache-2.0\n"))
        self.assertIn("workflow_dispatch:", text)
        self.assertIn("version_label:", text)
        self.assertNotRegex(text, r"(?m)^\s*(push|pull_request|release):")
        self.assertIn("[[ ! \"$VERSION_LABEL\" =~ ^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$ ]]", text)
        self.assertNotIn("GITHUB_ENV", text)
        self.assertIn("GITHUB_OUTPUT", text)
        self.assertIn("python3 -B tools/generate_sbom.py --check", text)
        self.assertIn("python3 -B -m unittest discover -s tools -p 'test_*.py'", text)
        self.assertIn("tools/source-package.py", text)
        self.assertIn("SHA256SUMS", text)
        self.assertIn("ADR-14", text)
        self.assertIn("EXT-OSS", text)
        self.assertIn("EXT-DIST", text)
        # SEC-006: all GitHub Actions uses must be pinned to 40-char commit SHAs, permissions read-only,
        # persist-credentials disabled, and code signing/notarization explicitly gated fail-closed.
        uses_refs = re.findall(r"(?m)^\s*(?:-\s*)?uses:\s*([^\s#]+)", text)
        self.assertGreaterEqual(len(uses_refs), 3)
        for ref in uses_refs:
            self.assertRegex(ref, r"^[^@]+@[0-9a-f]{40}$", f"unpinned GitHub Action ref: {ref}")
        self.assertIn("persist-credentials: false", text)
        self.assertIn("contents: read", text)
        self.assertIn("require_signed_release", text)
        self.assertIn("APPLE_DEVELOPER_ID_CERT_B64", text)
        self.assertIn("APPLE_NOTARIZATION_APPLE_ID", text)
        self.assertIn("WINDOWS_AUTHENTICODE_PFX_B64", text)
        self.assertIn("UNLEASH_RELEASE_MANIFEST_URL", text)
        self.assertIn("UNLEASH_RELEASE_PUBLIC_KEY_HEX", text)
        # M5: no nonexistent REQ-DIST-* identifiers in packaging scripts or workflow
        for check_path in (GENERATOR_PATH, WORKFLOW_PATH):
            self.assertNotIn("REQ-DIST-", check_path.read_text(encoding="utf-8"))

    def test_ci_workflow_sha_pinning_format_and_fixture_skips(self):
        ci_path = REPO_ROOT / ".github" / "workflows" / "ci.yml"
        gates_path = TOOLS_DIR / "bench" / "gates.sh"
        ci_text = ci_path.read_text(encoding="utf-8")
        gates_text = gates_path.read_text(encoding="utf-8")

        self.assertIn("permissions:\n  contents: read", ci_text)
        uses_refs = re.findall(r"(?m)^\s*(?:-\s*)?uses:\s*([^\s#]+)", ci_text)
        self.assertEqual(len(uses_refs), 12, f"expected 12 uses entries in ci.yml, got {len(uses_refs)}")
        for ref in uses_refs:
            self.assertRegex(ref, r"^[^@]+@[0-9a-f]{40}$", f"unpinned GitHub Action ref in ci.yml: {ref}")
        self.assertTrue(
            any(
                ref.startswith("ovpt-production/.github/.github/workflows/secret-scan.yml@")
                for ref in uses_refs
            ),
            "ci.yml must invoke SHA-pinned ovpt-production/.github secret-scan.yml",
        )

        checkout_count = len(re.findall(r"uses:\s*actions/checkout@[0-9a-f]{40}", ci_text))
        persist_false_count = len(re.findall(r"persist-credentials:\s*false", ci_text))
        self.assertEqual(checkout_count, 4)
        self.assertEqual(persist_false_count, 4)

        self.assertIn("pnpm --dir apps/gui-renderer run format:check", ci_text)
        self.assertIn("pnpm --dir apps/gui-renderer run format:check", gates_text)
        self.assertIn("--skip ::track_b_process_host_driver", ci_text)
        self.assertIn("--skip ::track_b_process_host_driver", gates_text)
        self.assertIn("--skip ownership_listener_fixture_child", ci_text)
        self.assertIn("--skip ownership_listener_fixture_child", gates_text)
        self.assertIn("--skip t_lot5_aiguard_bin_", ci_text)
        self.assertIn("--skip t_lot5_aiguard_bin_", gates_text)

    def test_gen_m2_evidence_never_promotes_passed_without_full_clauses(self):
        gen_path = TOOLS_DIR / "qualification" / "gen_m2_evidence.py"
        spec = importlib.util.spec_from_file_location("gen_m2_evidence", gen_path)
        assert spec is not None and spec.loader is not None
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)

        records = {
            ("crate::target", "t_f003_001_demo"): {
                "statuses": {"bench/campaign": ({"status": "ok", "reason": ""}, {})}
            }
        }
        status, ok, failed, ignored = mod.status_of(records)
        self.assertEqual(status, "partial")
        self.assertEqual(len(ok), 1)
        self.assertFalse(failed)
        self.assertFalse(ignored)

        note_partial = {"full_clauses_verified": False, "gaps": []}
        self.assertEqual(mod.status_of(records, note_partial, notes_match_sha=True)[0], "partial")

        note_full = {"full_clauses_verified": True, "gaps": []}
        self.assertEqual(mod.status_of(records, note_full, notes_match_sha=False)[0], "partial")
        self.assertEqual(mod.status_of(records, note_full, notes_match_sha=True)[0], "passed")

        note_ext = {"full_clauses_verified": True, "gaps": [], "external_gates": ["EXT-OS"]}
        self.assertEqual(mod.status_of(records, note_ext, notes_match_sha=True)[0], "partial")


if __name__ == "__main__":
    unittest.main()
