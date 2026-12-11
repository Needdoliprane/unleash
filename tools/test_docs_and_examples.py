#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Contrôles automatisés d'hygiène pour README.md, docs/, examples/, Makefile et deploy/web/compose.local.yaml."""

from __future__ import annotations

import csv
import json
import os
import re
import subprocess
import unittest
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    tomllib = None

REPO_ROOT = Path(__file__).resolve().parents[1]

PERSONAL_PATH_PATTERNS = (
    re.compile(r"/Volumes/personal_folder"),
    re.compile(r"/Volumes/Home/"),
    re.compile(r"/Users/[A-Za-z0-9._-]+"),
)

RAW_SECRET_PATTERNS = (
    re.compile(r"sk-proj-[A-Za-z0-9_-]{12,}"),
    re.compile(r"sk-ant-[A-Za-z0-9_-]{12,}"),
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----"),
    re.compile(r"\?key=[A-Za-z0-9_-]{12,}"),
)

REQUIRED_MAKE_TARGETS = {
    "help",
    "doctor",
    "build",
    "seed",
    "quickstart",
    "up",
    "up-tui",
    "up-web-docker",
    "up-oidc",
    "up-mysql",
    "up-nats",
    "up-guard",
    "k8s-dry-run",
    "up-k8s-dev",
    "demo",
    "demo-workflow",
    "test-quick",
    "example-01-first-project",
    "example-02-workflow-simple",
    "example-03-workflow-intermediate",
    "example-04-workflow-complete",
    "example-05-automation",
    "example-06-providers",
    "example-07-web-oidc",
    "example-08-ai-guard",
    "examples-check",
    "examples-all",
    "status",
    "logs",
    "backup",
    "down",
    "down-all",
    "reset",
}

MD_LINK_RE = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
MAKE_TARGET_RE = re.compile(r"^([A-Za-z0-9_.-]+):(?:\s|$)")


def _iter_doc_and_code_files() -> list[Path]:
    files: list[Path] = [
        REPO_ROOT / "README.md",
        REPO_ROOT / "Makefile",
        REPO_ROOT / "deploy" / "web" / "compose.local.yaml",
    ]
    for base in (REPO_ROOT / "docs", REPO_ROOT / "examples", REPO_ROOT / "tools" / "make"):
        if base.exists():
            for p in sorted(base.rglob("*")):
                if (
                    p.is_file()
                    and "__pycache__" not in p.parts
                    and p.suffix.lower() not in {".png", ".jpg", ".webp", ".pyc", ".pyo"}
                ):
                    files.append(p)
    return [p for p in files if p.exists()]


class TestDocsAndExamples(unittest.TestCase):
    def test_no_personal_paths_or_secrets(self) -> None:
        scanned = _iter_doc_and_code_files()
        self.assertGreater(len(scanned), 25)
        for path in scanned:
            text = path.read_text(encoding="utf-8")
            rel = path.relative_to(REPO_ROOT)
            for pat in PERSONAL_PATH_PATTERNS:
                self.assertIsNone(
                    pat.search(text),
                    f"Chemin personnel interdit détecté dans {rel} ({pat.pattern})",
                )
            for pat in RAW_SECRET_PATTERNS:
                self.assertIsNone(
                    pat.search(text),
                    f"Motif de secret interdit détecté dans {rel} ({pat.pattern})",
                )

    def test_markdown_relative_links_exist(self) -> None:
        md_files = [REPO_ROOT / "README.md"]
        md_files.extend(sorted((REPO_ROOT / "docs").rglob("*.md")))
        md_files.extend(sorted((REPO_ROOT / "examples").rglob("*.md")))
        self.assertGreaterEqual(len(md_files), 18)

        for md in md_files:
            content = md.read_text(encoding="utf-8")
            # Ignore inline code spans / fenced blocks where syntax examples live.
            stripped = re.sub(r"```.*?```", "", content, flags=re.DOTALL)
            for raw_target in MD_LINK_RE.findall(stripped):
                target = raw_target.strip().split()[0]
                if (
                    target.startswith("http://")
                    or target.startswith("https://")
                    or target.startswith("mailto:")
                    or target.startswith("#")
                ):
                    continue
                target_path_str = target.split("#", 1)[0]
                if not target_path_str:
                    continue
                resolved = (md.parent / target_path_str).resolve()
                self.assertTrue(
                    resolved.exists(),
                    f"Lien Markdown cassé dans {md.relative_to(REPO_ROOT)} -> {raw_target}",
                )

    def test_makefile_has_all_required_targets_and_spdx(self) -> None:
        mk_path = REPO_ROOT / "Makefile"
        self.assertTrue(mk_path.exists())
        text = mk_path.read_text(encoding="utf-8")
        self.assertIn("SPDX-License-Identifier: Apache-2.0", "\n".join(text.splitlines()[:5]))
        self.assertIn(".DEFAULT_GOAL := help", text)
        defined = {
            m.group(1)
            for line in text.splitlines()
            if (m := MAKE_TARGET_RE.match(line)) is not None
        }
        missing = sorted(REQUIRED_MAKE_TARGETS - defined)
        self.assertEqual(missing, [], f"Cibles Makefile manquantes: {missing}")

    def test_examples_payloads_and_run_checks(self) -> None:
        ex_root = REPO_ROOT / "examples"
        dirs = sorted(p for p in ex_root.iterdir() if p.is_dir())
        self.assertEqual(len(dirs), 8, f"Attendu 8 exemples, trouvé {len(dirs)}")

        for d in dirs:
            self.assertTrue((d / "README.md").is_file(), f"README manquant dans {d.name}")
            run_sh = d / "run.sh"
            self.assertTrue(run_sh.is_file(), f"run.sh manquant dans {d.name}")
            self.assertTrue(os.access(run_sh, os.X_OK), f"{run_sh} doit être exécutable (+x)")
            for sh_file in sorted(d.glob("*.sh")):
                self.assertTrue(os.access(sh_file, os.X_OK), f"{sh_file} doit être exécutable (+x)")
            res = subprocess.run(
                ["sh", str(run_sh), "--check"],
                cwd=str(REPO_ROOT),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                check=False,
            )
            self.assertEqual(res.returncode, 0, f"{d.name}/run.sh --check a échoué: {res.stderr}")

        if (REPO_ROOT / ".git").exists():
            ls = subprocess.run(
                ["git", "-C", str(REPO_ROOT), "ls-files", "-s", "--", "examples", "tools/make"],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                check=False,
            )
            if ls.returncode == 0 and ls.stdout.strip():
                for line in ls.stdout.splitlines():
                    meta, rel_path = line.split("\t", 1)
                    mode = meta.split()[0]
                    if rel_path.endswith(".sh") or (
                        rel_path.startswith("tools/make/") and rel_path.endswith(".py")
                    ):
                        self.assertEqual(
                            mode,
                            "100755",
                            f"{rel_path} doit avoir le mode exécutable Git 100755 (trouvé {mode})",
                        )

        for json_file in sorted(ex_root.rglob("*.json")):
            json.loads(json_file.read_text(encoding="utf-8"))

        for toml_file in sorted(ex_root.rglob("*.toml")):
            txt = toml_file.read_text(encoding="utf-8")
            if tomllib is not None:
                tomllib.loads(txt)

        for csv_file in sorted(ex_root.rglob("*.csv")):
            with csv_file.open(encoding="utf-8", newline="") as f:
                rows = list(csv.reader(f))
            self.assertGreaterEqual(len(rows), 2, f"CSV trop court: {csv_file}")

    def test_compose_local_yaml_structure_and_spdx(self) -> None:
        compose = REPO_ROOT / "deploy" / "web" / "compose.local.yaml"
        text = compose.read_text(encoding="utf-8")
        self.assertIn("SPDX-License-Identifier: Apache-2.0", text)
        self.assertIn("network_mode: none", text)
        self.assertIn("127.0.0.1:${DOCKER_WEB_PORT:-17433}:7432", text)
        self.assertIn("public_origin", text)
        self.assertIn("allow_insecure_http_remote = true", text)
        self.assertIn("/etc/unleash-web/unleash-web.toml", text)
        self.assertNotIn("ovpt_ops_pg_data", text)

    def test_make_reset_guards_and_cli_helper_regressions(self) -> None:
        for dangerous in ("/tmp", "/private/tmp", str(REPO_ROOT), os.path.expanduser("~")):
            env = os.environ.copy()
            env["DATA_ROOT"] = dangerous
            env["CONFIRM"] = "1"
            env["REPO_ROOT"] = str(REPO_ROOT)
            proc = subprocess.run(
                ["sh", str(REPO_ROOT / "tools" / "make" / "daemon.sh"), "reset"],
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 2, f"reset aurait dû refuser {dangerous}: {proc.stderr}")

        demo_bad = subprocess.run(
            ["python3", "-B", str(REPO_ROOT / "tools" / "make" / "demo.py"), "--level", "invalid_level"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
        self.assertEqual(demo_bad.returncode, 2)
        self.assertNotIn("Traceback", demo_bad.stderr)

        import sys
        sys.path.insert(0, str(REPO_ROOT / "tools" / "make"))
        try:
            import unleash_ipc  # type: ignore[import-not-found]
            calls: list[str] = []

            class DummyCli(unleash_ipc.UnleashCli):
                def __init__(self) -> None:
                    pass

                def command(self, op: str, *args, **kwargs):
                    calls.append(op)
                    return {"receipt_id": "r1"}

                def query(self, op: str, *args, **kwargs):
                    calls.append(op)
                    if op == "GetWorkflowValidation":
                        return {"status": "valid", "normalized_digest": "sha256:" + "0" * 64}
                    if op == "GetRun":
                        return {"state": "succeeded"}
                    return {}

            dummy = DummyCli()
            res = dummy.create_validate_publish_run_workflow(
                "p1", "m1", {"kind": "project"}, {"workflow_id": "wf_from_doc"}
            )
            self.assertEqual(res["workflow_id"], "wf_from_doc")
            self.assertIn("StartRun", calls)

            import demo  # type: ignore[import-not-found]
            saved = {k: os.environ.pop(k, None) for k in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GOOGLE_API_KEY")}
            try:
                self.assertIsNone(demo._resolve_live_provider_from_env())
                os.environ["GOOGLE_API_KEY"] = "test-google-placeholder"
                lbl, spec, _ = demo._resolve_live_provider_from_env()
                self.assertEqual(lbl, "Google Gemini")
                self.assertEqual(spec["provider_kind"], "google_gemini")
                self.assertEqual(spec["dialect"]["kind"], "google_gemini_native")

                os.environ["ANTHROPIC_API_KEY"] = "test-anthropic-placeholder"
                lbl, spec, _ = demo._resolve_live_provider_from_env()
                self.assertEqual(lbl, "Anthropic")
                self.assertEqual(spec["provider_kind"], "anthropic")

                os.environ["OPENAI_API_KEY"] = "test-openai-placeholder"
                lbl, spec, _ = demo._resolve_live_provider_from_env()
                self.assertEqual(lbl, "OpenAI")
                self.assertEqual(spec["provider_kind"], "openai")
            finally:
                for k in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GOOGLE_API_KEY"):
                    os.environ.pop(k, None)
                    if saved[k] is not None:
                        os.environ[k] = saved[k]
        finally:
            if str(REPO_ROOT / "tools" / "make") in sys.path:
                sys.path.remove(str(REPO_ROOT / "tools" / "make"))


if __name__ == "__main__":
    unittest.main()
