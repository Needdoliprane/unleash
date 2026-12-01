#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Unit tests for tools/source-package.py."""
import importlib.util
import io
import json
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).with_name("source-package.py")
SPEC = importlib.util.spec_from_file_location("source_package", MODULE_PATH)
source_package = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(source_package)


def make_tar_bytes(entries):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT) as tf:
        for name, data in entries.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = 0o644
            tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


class SourcePackageTests(unittest.TestCase):
    def test_archive_inventory_rejects_claude_state_and_env_files(self):
        prefix = "ovpt-unleash-0123456789ab/"
        for forbidden_rel in [
            ".claude/state/goals/g0000/goal.md",
            ".claude/worktrees/wt/file.txt",
            ".claude/settings.local.json",
            ".DS_Store",
            "crates/.DS_Store",
            ".env",
            "target/debug/bin",
        ]:
            raw = make_tar_bytes({prefix + forbidden_rel: b"secret"})
            with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as tf:
                with self.assertRaises(ValueError):
                    source_package.archive_inventory(tf, prefix)

    def test_archive_inventory_rejects_traversal_and_unsafe_symlinks(self):
        prefix = "ovpt-unleash-0123456789ab/"
        # Path traversal with '..'
        for bad_name in [
            prefix + "../escape.txt",
            prefix + "crates/../escape.txt",
            "../outside/file.txt",
        ]:
            raw = make_tar_bytes({bad_name: b"bad"})
            with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as tf:
                with self.assertRaises(ValueError):
                    source_package.archive_inventory(tf, prefix)

        # Escaping symlink (relative '..' or absolute) and orphan symlink
        for linkname in ["../../outside", "/etc/passwd", "missing_target"]:
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT) as tf:
                readme = tarfile.TarInfo(prefix + "README.md")
                readme.size = 2
                readme.mode = 0o644
                tf.addfile(readme, io.BytesIO(b"ok"))
                sym = tarfile.TarInfo(prefix + "crates/bad_link")
                sym.type = tarfile.SYMTYPE
                sym.linkname = linkname
                tf.addfile(sym)
            with tarfile.open(fileobj=io.BytesIO(buf.getvalue()), mode="r:") as tf:
                with self.assertRaises(ValueError):
                    source_package.archive_inventory(tf, prefix)

    def test_archive_inventory_allows_env_example_and_reproducible_assemble(self):
        prefix = "ovpt-unleash-0123456789ab/"
        raw = make_tar_bytes(
            {
                prefix + ".env.example": b"KEY=placeholder\n",
                prefix + "README.md": b"# OVPT Unleash\n",
            }
        )
        with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as tf:
            inv = source_package.archive_inventory(tf, prefix)
        self.assertIn(".env.example", inv)
        artifacts = {
            "sbom.cdx.json": b'{"bomFormat":"CycloneDX"}',
            "THIRD-PARTY-LICENSES": b"OVPT Unleash source candidate test\n",
        }
        pkg1 = source_package.assemble(raw, prefix, artifacts, 1_700_000_000)
        pkg2 = source_package.assemble(raw, prefix, artifacts, 1_700_000_000)
        self.assertEqual(pkg1, pkg2)

    def test_end_to_end_cli_on_synthetic_git_repo(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            repo = tmp_path / "repo"
            repo.mkdir()
            subprocess.check_call(["git", "init", "-q"], cwd=repo)
            subprocess.check_call(["git", "config", "user.name", "Test"], cwd=repo)
            subprocess.check_call(["git", "config", "user.email", "test@example.com"], cwd=repo)

            (repo / ".gitattributes").write_text("/.claude/state export-ignore\n", encoding="utf-8")
            (repo / ".claude/state").mkdir(parents=True)
            (repo / ".claude/state/secret.md").write_text("internal state", encoding="utf-8")
            (repo / "apps/gui-renderer").mkdir(parents=True)
            files = {
                "LICENSE": b"Apache-2.0\n",
                "NOTICE": b"OVPT Unleash\n",
                "CONTRIBUTING.md": b"# Contributing\n",
                "SECURITY.md": b"# Security\n",
                "README.md": b"# Readme\n",
                "Cargo.lock": b"version = 4\n",
                "apps/gui-renderer/pnpm-lock.yaml": b"lockfileVersion: '9.0'\n",
            }
            for rel, content in files.items():
                (repo / rel).write_bytes(content)

            subprocess.check_call(["git", "add", "."], cwd=repo)
            subprocess.check_call(["git", "commit", "-q", "-m", "init"], cwd=repo)
            commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo).decode().strip()

            inputs = tmp_path / "inputs"
            inputs.mkdir()
            (inputs / "sbom.source-candidate.cdx.json").write_text(
                json.dumps({"metadata": {"component": {"version": commit}}}),
                encoding="utf-8",
            )
            (inputs / "THIRD-PARTY-LICENSES.candidate").write_text(
                f"OVPT Unleash source candidate {commit}\n",
                encoding="utf-8",
            )
            (inputs / "source-lock-graph.json").write_text(
                json.dumps(
                    {
                        "commit": commit,
                        "lock_sha256": {
                            "Cargo.lock": source_package.digest(files["Cargo.lock"]),
                            "apps/gui-renderer/pnpm-lock.yaml": source_package.digest(
                                files["apps/gui-renderer/pnpm-lock.yaml"]
                            ),
                        },
                    }
                ),
                encoding="utf-8",
            )

            out_dir = tmp_path / "out"
            subprocess.check_call(
                ["python3", "-B", str(MODULE_PATH), commit, str(out_dir), "--inputs", str(inputs)],
                cwd=repo,
            )
            receipt = json.loads((out_dir / "source-package-receipt.json").read_text(encoding="utf-8"))
            self.assertTrue(receipt["reproduced_byte_for_byte"])
            archive_path = out_dir / f"ovpt-unleash-{commit[:12]}-source.tar.gz"
            with tarfile.open(archive_path, "r:gz") as tf:
                members = tf.getmembers()
                names = [m.name for m in members]
            self.assertFalse(any(".claude/state" in n for n in names))
            self.assertTrue(any(n.endswith("/sbom.cdx.json") for n in names))
            readme_member = next(m for m in members if m.name.endswith("/README.md"))
            self.assertEqual(readme_member.mode & 0o777, 0o644)


if __name__ == "__main__":
    unittest.main()
