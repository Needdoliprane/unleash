#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Unit and integration tests for tools/generate_sbom.py and M7 packaging."""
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
PURL_RE = re.compile(r"^pkg:(cargo|npm)/[A-Za-z0-9._%~/-]+@[^\s@]+$")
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


def get_prop(component, name):
    for prop in component.get("properties", []):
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

    def test_cyclonedx_15_structure_sorting_and_key_components(self):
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

        # Key external Cargo crates
        for crate in ["rusqlite", "tokio", "ring", "ratatui", "tauri"]:
            matches = by_eco_name.get(("cargo", crate), [])
            self.assertTrue(matches, f"missing external cargo crate: {crate}")
            self.assertTrue(
                all(get_prop(c, "unleash:scope") == "external" for c in matches),
                f"{crate} should have external scope",
            )

        # Key workspace Cargo crates
        for crate in [
            "unleash-daemon",
            "unleash-update",
            "unleash-connectors",
            "unleash-guard-adapter",
        ]:
            matches = by_eco_name.get(("cargo", crate), [])
            self.assertEqual(len(matches), 1, f"missing workspace cargo crate: {crate}")
            self.assertEqual(get_prop(matches[0], "unleash:scope"), "workspace")

        # Key npm packages
        for pkg in ["react", "vite", "vitest"]:
            matches = by_eco_name.get(("npm", pkg), [])
            self.assertTrue(matches, f"missing npm package: {pkg}")
            self.assertTrue(
                all(get_prop(c, "unleash:scope") == "external" for c in matches),
                f"{pkg} should have external scope",
            )

        # Scoped npm PURL encoding (@ -> %40, slash preserved)
        scoped_matches = by_eco_name.get(("npm", "@codemirror/state"), [])
        self.assertTrue(scoped_matches, "missing scoped npm package @codemirror/state")
        self.assertTrue(
            scoped_matches[0]["purl"].startswith("pkg:npm/%40codemirror/state@"),
            f"unexpected scoped purl: {scoped_matches[0]['purl']}",
        )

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

    def test_third_party_licenses_contents(self):
        gen = load_generator()
        text = gen.render_third_party_licenses_bytes(REPO_ROOT).decode("utf-8")
        self.assertIn("Apache-2.0", text)
        self.assertIn("deny.toml", text)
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
            # Copy minimal lockfiles & metadata files required by generator
            for rel in [
                "Cargo.toml",
                "Cargo.lock",
                "deny.toml",
                "NOTICE",
                "skills-lock.json",
                "apps/gui-renderer/pnpm-lock.yaml",
                ".agents/licenses/mattpocock-skills.MIT.txt",
                ".agents/licenses/humanlayer-show-me.MIT.txt",
            ]:
                dst = tmp_root / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(REPO_ROOT / rel, dst)

            # Before write, --check must fail
            before = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(tmp_root), "--check"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(before.returncode, 0)

            # --write creates both artifacts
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

            # --check passes immediately after --write
            ok = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(tmp_root), "--check"],
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)

            # Tamper SBOM -> --check must return non-zero
            original_sbom = sbom_path.read_bytes()
            sbom_path.write_bytes(original_sbom + b"\n")
            drifted_sbom = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(tmp_root), "--check"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(drifted_sbom.returncode, 0)

            # Restore SBOM, tamper THIRD-PARTY-LICENSES -> --check must return non-zero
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

    def test_check_spdx_pass_and_fail_on_temp_tree(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "crates" / "demo" / "src").mkdir(parents=True)
            (root / "apps" / "gui-renderer" / "src").mkdir(parents=True)
            (root / "tools").mkdir(parents=True)

            rs_file = root / "crates" / "demo" / "src" / "lib.rs"
            ts_file = root / "apps" / "gui-renderer" / "src" / "app.tsx"
            py_file = root / "tools" / "helper.py"

            rs_file.write_text("// SPDX-License-Identifier: Apache-2.0\npub fn ok() {}\n", encoding="utf-8")
            ts_file.write_text("// SPDX-License-Identifier: Apache-2.0\nexport const x = 1;\n", encoding="utf-8")
            py_file.write_text("#!/usr/bin/env python3\n# SPDX-License-Identifier: Apache-2.0\n", encoding="utf-8")

            ok = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(root), "--check-spdx"],
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
            self.assertIn("missing: 0", ok.stdout)

            # Remove SPDX header from ts_file -> must fail and name the file
            ts_file.write_text("export const x = 1;\n", encoding="utf-8")
            fail = subprocess.run(
                [sys.executable, "-B", str(GENERATOR_PATH), "--root", str(root), "--check-spdx"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(fail.returncode, 0)
            self.assertIn("missing: 1", fail.stdout)
            self.assertIn("apps/gui-renderer/src/app.tsx", fail.stdout)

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

    def test_release_workflow_manual_dispatch_only(self):
        self.assertTrue(WORKFLOW_PATH.is_file(), f"missing workflow: {WORKFLOW_PATH}")
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("# SPDX-License-Identifier: Apache-2.0\n"))
        self.assertIn("workflow_dispatch:", text)
        self.assertIn("version_label:", text)
        self.assertNotRegex(text, r"(?m)^\s*(push|pull_request|release):")
        self.assertIn("tools/generate_sbom.py --check", text)
        self.assertIn("tools/source-package.py", text)
        self.assertIn("SHA256SUMS", text)
        self.assertIn("EXT-DIST", text)


if __name__ == "__main__":
    unittest.main()
