#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Regression tests for container CVE hardening, digest pinning, nativegui isolation,
supply-chain attestations, and pre-publish CVE gates (Mandat 21 / g0029).
"""

from __future__ import annotations

import importlib.util
import os
import re
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

try:
    import yaml  # type: ignore[import-untyped]
except ModuleNotFoundError:
    yaml = None  # type: ignore[assignment]

REPO_ROOT = Path(__file__).resolve().parent.parent
DOCKERFILE_PATH = REPO_ROOT / "deploy" / "k8s" / "Dockerfile"
DOCKERIGNORE_PATH = REPO_ROOT / ".dockerignore"
WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "container-image.yml"
K8S_README_PATH = REPO_ROOT / "deploy" / "k8s" / "README.md"
DEV_KUSTOMIZATION_PATH = REPO_ROOT / "deploy" / "k8s" / "overlays" / "dev" / "kustomization.yaml"
QA_KUSTOMIZATION_PATH = REPO_ROOT / "deploy" / "k8s" / "overlays" / "qa" / "kustomization.yaml"
STAGE_SCRIPT_PATH = REPO_ROOT / "tools" / "e2e" / "stage_ovtp_ops_stack.py"
HARNESS_SCRIPT_PATH = REPO_ROOT / "tools" / "e2e" / "e2e_harness.py"
FIXTURE_SERVER_TS_PATH = (
    REPO_ROOT / "apps" / "gui-renderer" / "e2e" / "helpers" / "fixtureModelServer.ts"
)

DIGEST_RE = re.compile(r"@sha256:[0-9a-f]{64}\b")
SHA40_USES_RE = re.compile(r"^\s*-?\s*uses:\s*([^@\s]+)@([0-9a-f]{40})\b")
LEGACY_OVPT_REPO_RE = re.compile(r"ovpt/unleash(?![-\w])")


def _extract_workflow_step_run(workflow_text: str, step_name: str) -> str:
    """Extract the `run: |` bash script of a named step without external YAML deps."""
    lines = workflow_text.splitlines()
    step_header = f"- name: {step_name}"
    start_idx = next(
        (idx for idx, line in enumerate(lines) if line.strip() == step_header),
        None,
    )
    if start_idx is None:
        raise AssertionError(f"Step {step_name!r} not found in container-image.yml")

    run_idx = None
    run_indent = 0
    for idx in range(start_idx + 1, len(lines)):
        stripped = lines[idx].strip()
        if stripped.startswith("- name:") or stripped.startswith("- uses:"):
            break
        if stripped == "run: |":
            run_idx = idx
            run_indent = len(lines[idx]) - len(lines[idx].lstrip(" "))
            break
    if run_idx is None:
        raise AssertionError(f"`run: |` block not found for step {step_name!r}")

    block: list[str] = []
    for idx in range(run_idx + 1, len(lines)):
        line = lines[idx]
        if not line.strip():
            block.append("")
            continue
        indent = len(line) - len(line.lstrip(" "))
        if indent <= run_indent:
            break
        block.append(line)
    return textwrap.dedent("\n".join(block))


def _load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class ContainerHardeningTests(unittest.TestCase):
    def test_snapshot_witness_requires_replacement_and_same_project(self) -> None:
        import io
        import json
        import uuid
        from unittest.mock import patch

        verifier = _load_module("verify_k8s", REPO_ROOT / "tools/e2e/verify_k8s_unleash.py")
        project, pod_id = str(uuid.uuid4()), str(uuid.uuid4())
        pod = {
            "metadata": {"name": "unleash-a", "uid": pod_id},
            "status": {
                "phase": "Running",
                "conditions": [{"type": "Ready", "status": "True"}],
                "initContainerStatuses": [
                    {
                        "name": "init-unleashd-dirs",
                        "state": {"terminated": {"exitCode": 0}},
                    }
                ],
            },
        }
        state = {
            "stream_id": str(uuid.uuid4()),
            "authority_generation": str(uuid.uuid4()),
        }
        result = {"project_id": project, "name": "witness", "created_at_ms": 1}
        probe_result = 0

        def kubectl(_root, _env, *args, **kwargs):
            if args[-1] == "status":
                data = state
            elif args[-3:] == ("project", "show", project):
                data = {"result": result, "watermark": {"stream_id": state["stream_id"]}}
            else:
                cmd_str = " ".join(args)
                self.assertIn("/var/lib/unleash-persist/current/unleash-authority.db", cmd_str)
                self.assertIn("/var/lib/unleash-persist/data/db.sqlite", cmd_str)
                return subprocess.CompletedProcess(args, probe_result, "")
            return subprocess.CompletedProcess(args, 0, json.dumps(data))

        argv = ["--env", "dev", "--snapshot-project", project]
        with (
            patch.object(verifier, "get_active_unleash_pod", return_value=pod),
            patch.object(verifier, "kubectl", side_effect=kubectl),
            patch.object(verifier, "load_handoff_in_memory", side_effect=AssertionError),
            patch("sys.stdout", new_callable=io.StringIO) as stdout,
        ):
            self.assertEqual(verifier.main(argv), 0)
            receipt = json.loads(stdout.getvalue())
            after = [*argv, "--after-pod-loss", receipt["pod_uid"], receipt["digest"]]
            with self.assertRaisesRegex(RuntimeError, "UID"):
                verifier.main(after)
            pod["metadata"]["uid"] = str(uuid.uuid4())
            self.assertEqual(verifier.main(after), 0)
            for record, field in [
                (state, "authority_generation"),
                (state, "stream_id"),
                (result, "name"),
            ]:
                with (
                    self.subTest(field=field),
                    patch.dict(record, {field: str(uuid.uuid4())}),
                    self.assertRaisesRegex(RuntimeError, "witness"),
                ):
                    verifier.main(after)
            probe_result = 1
            with (
                patch.object(verifier.time, "monotonic", side_effect=[0, 76]),
                self.assertRaisesRegex(RuntimeError, "NFS"),
            ):
                verifier.main(after)
            pod["status"]["initContainerStatuses"] = []
            with self.assertRaisesRegex(RuntimeError, "init"):
                verifier.main(after)

    def test_k8s_dockerfile_pinned_debian_trixie_minimal_runtime(self) -> None:
        text = DOCKERFILE_PATH.read_text(encoding="utf-8")
        from_lines = [
            line.strip()
            for line in text.splitlines()
            if line.strip().upper().startswith("FROM ")
        ]
        self.assertEqual(len(from_lines), 3, f"Expected 3 stages, got: {from_lines}")
        for line in from_lines:
            self.assertRegex(line, DIGEST_RE, f"FROM stage not pinned by @sha256: {line}")
            self.assertNotIn("bookworm", line.lower())
            self.assertNotIn("nativegui", line.lower())
            self.assertNotIn("webkit2gtk", line.lower())
        self.assertIn("node:22-trixie-slim@sha256:", from_lines[0])
        self.assertIn("rust:1.94.1-trixie@sha256:", from_lines[1])
        self.assertIn("debian:trixie-slim@sha256:", from_lines[2])

        runtime_stage = text.split("AS runtime", 1)[1]
        self.assertIn("apt-get upgrade -y", runtime_stage)
        self.assertIn("ca-certificates", runtime_stage)
        self.assertIn("USER 1000:1000", runtime_stage)
        self.assertNotIn(".claude", runtime_stage)
        # Ensure git/python3/curl are not installed in the runtime apt-get install line.
        install_match = re.search(
            r"apt-get install -y --no-install-recommends ([^\n\\]+)", runtime_stage
        )
        self.assertIsNotNone(install_match)
        installed_pkgs = install_match.group(1).split()
        self.assertEqual(installed_pkgs, ["ca-certificates"])

    def test_container_workflow_supply_chain_and_cve_gate_before_push(self) -> None:
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        ci_text = (REPO_ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        for raw_line in text.splitlines():
            if re.match(r"^\s*-?\s*uses:\s*", raw_line):
                if re.match(r"^\s*-?\s*uses:\s*\./\.github/workflows/", raw_line):
                    continue
                self.assertRegex(
                    raw_line, SHA40_USES_RE, f"Unpinned GitHub Action in container-image.yml: {raw_line}"
                )

        # CDX-UNL-009 / NEW-UNL-CI: blocking ci-gate on exact SHA before build-and-push,
        # and least-privilege top-level permissions (packages: write only on build-and-push).
        self.assertIn("workflow_call:", ci_text)
        self.assertIn("github.workflow", ci_text)
        self.assertIn("ci-gate:", text)
        self.assertIn("uses: ./.github/workflows/ci.yml", text)
        self.assertIn("needs: [ci-gate]", text)
        top_section = text.split("jobs:", 1)[0]
        self.assertNotIn(
            "packages: write",
            top_section,
            "packages: write must be scoped to build-and-push after ci-gate, not top-level",
        )
        self.assertLess(text.index("ci-gate:"), text.index("build-and-push:"))

        self.assertIn("provenance: mode=max", text)
        self.assertIn("sbom: true", text)
        self.assertIn("docker scout cves", text)
        self.assertIn("--platform linux/amd64", text)
        self.assertIn("--only-severity critical,high", text)
        self.assertIn("--only-fixed", text)
        self.assertIn("--exit-code", text)
        self.assertIn("sha256sum -c -", text)
        self.assertIn("aquasecurity/trivy-action@", text)
        self.assertIn('exit-code: "1"', text)
        self.assertIn("ignore-unfixed: true", text)

        candidate_idx = text.index("Build local linux/amd64 candidate for Docker Scout CVE gate")
        scout_idx = text.index("Gate Docker Scout CVEs")
        trivy_idx = text.index("Gate Trivy CVEs fallback")
        push_idx = text.index("Build and push linux/amd64 runtime image with SBOM and SLSA provenance")
        self.assertLess(candidate_idx, scout_idx)
        self.assertLess(scout_idx, push_idx)
        self.assertLess(trivy_idx, push_idx)

    def test_stage_script_guards_nativegui_and_matches_dockerfile_digest(self) -> None:
        stage = _load_module("stage_ovtp_ops_stack", STAGE_SCRIPT_PATH)
        dockerfile_text = DOCKERFILE_PATH.read_text(encoding="utf-8")

        m_debian = re.search(r"(debian:trixie-slim@sha256:[0-9a-f]{64})", dockerfile_text)
        self.assertIsNotNone(m_debian)
        self.assertEqual(stage.RUNTIME_BASE_IMAGE, m_debian.group(1))

        # Allowed Dockerfile & comments mentioning nativegui must pass.
        stage._assert_allowed_dockerfile(dockerfile_text)
        stage._assert_allowed_dockerfile(
            "# Never use unleash-qualif-v1-nativegui or webkit2gtk\n"
            f"FROM {stage.RUNTIME_BASE_IMAGE} AS runtime\n"
        )

        # Forbidden tokens in base image strings, FROM, or ARG must fail closed.
        for bad in (
            "unleash-qualif-v1-nativegui:1.94.1",
            "local/webkit2gtk:latest",
        ):
            with self.assertRaises(SystemExit):
                stage._assert_allowed_base_image(bad)
            with self.assertRaises(SystemExit):
                stage._assert_allowed_dockerfile(f"FROM {bad}\n")
            with self.assertRaises(SystemExit):
                stage._assert_allowed_dockerfile(f"ARG BASE={bad}\nFROM $BASE\n")

    def test_e2e_harness_guard_and_playwright_sidecar_digest_parity(self) -> None:
        harness = _load_module("e2e_harness", HARNESS_SCRIPT_PATH)
        harness.assert_allowed_runtime_image("ovpt/unleash-runtime:local")
        with self.assertRaises(SystemExit):
            harness.assert_allowed_runtime_image("unleash-qualif-v1-nativegui:1.94.1")
        with self.assertRaises(SystemExit):
            harness.assert_allowed_runtime_image("foo/webkit2gtk:1")

        compose_text = (REPO_ROOT / "deploy" / "web" / "compose.ovtp-ops.yaml").read_text(
            encoding="utf-8"
        )
        m_nginx = re.search(r"(nginx:stable-alpine@sha256:[0-9a-f]{64})", compose_text)
        self.assertIsNotNone(m_nginx)
        fixture_ts = FIXTURE_SERVER_TS_PATH.read_text(encoding="utf-8")
        self.assertIn(m_nginx.group(1), fixture_ts)
        self.assertNotIn("/usr/bin/python3", fixture_ts)

    def test_no_nativegui_in_deploy_manifests_or_workflows(self) -> None:
        for path in [
            *(REPO_ROOT / "deploy").rglob("*"),
            *(REPO_ROOT / ".github" / "workflows").rglob("*.yml"),
        ]:
            if not path.is_file() or path.suffix == ".md":
                continue
            content = path.read_text(encoding="utf-8", errors="ignore").lower()
            self.assertNotIn(
                "nativegui",
                content,
                f"Forbidden nativegui reference in pipeline/deploy file: {path}",
            )

    def test_container_workflow_dolicorp_dockerhub_and_post_push_scout_gate(self) -> None:
        workflow_text = WORKFLOW_PATH.read_text(encoding="utf-8")
        qa_kustomize_text = QA_KUSTOMIZATION_PATH.read_text(encoding="utf-8")
        readme_text = K8S_README_PATH.read_text(encoding="utf-8")

        for label, content in (
            ("container-image.yml", workflow_text),
            ("overlays/qa/kustomization.yaml", qa_kustomize_text),
            ("deploy/k8s/README.md", readme_text),
        ):
            self.assertIn("docker.io/dolicorp/unleash", content, f"Missing dolicorp repo in {label}")
            self.assertIsNone(
                LEGACY_OVPT_REPO_RE.search(content),
                f"Legacy ovpt/unleash reference still present in {label}",
            )

        self.assertIn(
            "runs-on: ${{ vars.CI_RUNS_ON && !github.event.pull_request.head.repo.fork && fromJSON(vars.CI_RUNS_ON) || 'ubuntu-24.04' }}",
            workflow_text,
        )
        self.assertIn("branches: [main, dev]", workflow_text)
        self.assertIn("dckr_oat_*", workflow_text)
        self.assertIn("load: true", workflow_text)
        self.assertIn("provenance: mode=max", workflow_text)
        self.assertIn("sbom: true", workflow_text)

        candidate_idx = workflow_text.index(
            "Build local linux/amd64 candidate for Docker Scout CVE gate"
        )
        login_hub_pre_idx = workflow_text.index(
            "Login to Docker Hub (optional, after anonymous library/* base pulls)"
        )
        logout_hub_idx = workflow_text.index(
            "Logout Docker Hub before GHCR push (prevent OAT 401 on library/* base pulls)"
        )
        push_idx = workflow_text.index(
            "Build and push linux/amd64 runtime image with SBOM and SLSA provenance"
        )
        ref_idx = workflow_text.index("Record immutable digest references")
        promote_idx = workflow_text.index(
            "Promote immutable OCI index from GHCR to Docker Hub (dolicorp/unleash)"
        )
        post_scout_idx = workflow_text.index(
            "Verify pushed Docker Hub immutable image with Docker Scout"
        )
        summary_idx = workflow_text.index("Write workflow summary")
        self.assertLess(candidate_idx, login_hub_pre_idx)
        self.assertLess(login_hub_pre_idx, logout_hub_idx)
        self.assertLess(logout_hub_idx, push_idx)
        self.assertLess(push_idx, ref_idx)
        self.assertLess(ref_idx, promote_idx)
        self.assertLess(promote_idx, post_scout_idx)
        self.assertLess(post_scout_idx, summary_idx)

        post_scout_script = _extract_workflow_step_run(
            workflow_text, "Verify pushed Docker Hub immutable image with Docker Scout"
        )
        self.assertIn('docker scout quickview "${DOCKERHUB_REF}"', post_scout_script)
        self.assertIn("--platform linux/amd64", post_scout_script)
        self.assertIn("--only-severity critical,high", post_scout_script)
        self.assertIn("--only-fixed", post_scout_script)
        self.assertIn("--exit-code", post_scout_script)
        self.assertIn('"${DOCKERHUB_REF}"', post_scout_script)

        summary_script = _extract_workflow_step_run(workflow_text, "Write workflow summary")
        self.assertIn("DOCKERHUB_REF", summary_script)
        self.assertIn("GHCR_REF", summary_script)
        self.assertIn("mode=max", summary_script)
        self.assertIn("pre-publish + post-push immutable ref: PASS", summary_script)

    def test_container_workflow_oat_validation_behavior(self) -> None:
        workflow_text = WORKFLOW_PATH.read_text(encoding="utf-8")
        script = _extract_workflow_step_run(
            workflow_text, "Check optional Docker Hub publishing configuration"
        )

        def run_step(
            *, event_name: str, username: str | None, token: str | None
        ) -> tuple[subprocess.CompletedProcess[str], str]:
            with tempfile.TemporaryDirectory() as tmp:
                out_path = Path(tmp) / "github_output"
                out_path.write_text("", encoding="utf-8")
                env = {
                    "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                    "GITHUB_EVENT_NAME": event_name,
                    "GITHUB_OUTPUT": str(out_path),
                }
                if username is not None:
                    env["DOCKERHUB_USERNAME"] = username
                if token is not None:
                    env["DOCKERHUB_TOKEN"] = token
                proc = subprocess.run(
                    ["bash", "-c", script],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                return proc, out_path.read_text(encoding="utf-8")

        # 1. Valid OAT with exact username `dolicorp` -> enabled=true, secret never printed.
        oat_secret = "dckr_oat_DO_NOT_LEAK_TOKEN_VALUE"
        proc, out = run_step(event_name="push", username="dolicorp", token=oat_secret)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("enabled=true", out)
        self.assertIn("docker.io/dolicorp/unleash", proc.stdout)
        self.assertNotIn(oat_secret, proc.stdout + proc.stderr + out)

        # 2. OAT with wrong username -> immediate fail (exit 1), secret never printed.
        proc, out = run_step(event_name="push", username="needoliprane11", token=oat_secret)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("dolicorp", proc.stderr)
        self.assertNotIn(oat_secret, proc.stdout + proc.stderr + out)

        # 3. OAT with empty username -> immediate fail (exit 1), secret never printed.
        proc, out = run_step(event_name="push", username="", token=oat_secret)
        self.assertNotEqual(proc.returncode, 0)
        self.assertNotIn(oat_secret, proc.stdout + proc.stderr + out)

        # 4. Non-OAT PAT with valid username -> enabled=true.
        pat_secret = "dckr_pat_NON_OAT_SECRET_VALUE"
        proc, out = run_step(event_name="push", username="someuser", token=pat_secret)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("enabled=true", out)
        self.assertNotIn(pat_secret, proc.stdout + proc.stderr + out)

        # 5. Partial secret (username only) -> warning + enabled=false.
        proc, out = run_step(event_name="push", username="dolicorp", token="")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("enabled=false", out)
        self.assertIn("::warning::", proc.stdout)

        # 6. Missing secrets -> enabled=false.
        proc, out = run_step(event_name="push", username="", token="")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("enabled=false", out)

        # 7. Pull request -> skipped even if secrets set.
        proc, out = run_step(event_name="pull_request", username="needoliprane11", token=oat_secret)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("enabled=false", out)
        self.assertNotIn(oat_secret, proc.stdout + proc.stderr + out)

    def test_container_workflow_meta_tags_and_latest_refusal(self) -> None:
        workflow_text = WORKFLOW_PATH.read_text(encoding="utf-8")
        script = _extract_workflow_step_run(
            workflow_text, "Compute immutable tags and OCI metadata"
        )

        def run_meta(
            *,
            event_name: str = "push",
            ref_name: str = "dev",
            tag_suffix: str = "",
            release_tag: str = "",
            dockerhub_enabled: str = "true",
        ) -> tuple[subprocess.CompletedProcess[str], dict[str, str]]:
            with tempfile.TemporaryDirectory() as tmp:
                out_path = Path(tmp) / "github_output"
                out_path.write_text("", encoding="utf-8")
                env = {
                    "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                    "GITHUB_SHA": "1234567890abcdef1234567890abcdef12345678",
                    "GITHUB_REPOSITORY": "Needdoliprane/unleash",
                    "GITHUB_EVENT_NAME": event_name,
                    "GITHUB_REF_NAME": ref_name,
                    "TAG_SUFFIX": tag_suffix,
                    "RELEASE_TAG": release_tag,
                    "DOCKERHUB_ENABLED": dockerhub_enabled,
                    "GITHUB_OUTPUT": str(out_path),
                }
                proc = subprocess.run(
                    ["bash", "-c", script],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                kv = {}
                for line in out_path.read_text(encoding="utf-8").splitlines():
                    if "=" in line:
                        k, v = line.split("=", 1)
                        kv[k] = v
                return proc, kv

        proc, kv = run_meta(ref_name="dev")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(kv["dockerhub_image"], "docker.io/dolicorp/unleash")
        self.assertEqual(kv["primary_tag"], "sha-12345678")
        self.assertIn("docker.io/dolicorp/unleash:sha-12345678", kv["tags"])
        self.assertIn("ghcr.io/needdoliprane/unleash:sha-12345678", kv["tags"])
        self.assertEqual(
            kv["ghcr_tags"],
            "ghcr.io/needdoliprane/unleash:sha-12345678,ghcr.io/needdoliprane/unleash:dev-12345678",
        )
        self.assertEqual(
            kv["dockerhub_tags"],
            "docker.io/dolicorp/unleash:sha-12345678,docker.io/dolicorp/unleash:dev-12345678",
        )

        # Pushing to `main` must not label the release branch image as `dev-<short-sha>`.
        proc_main, kv_main = run_meta(ref_name="main")
        self.assertEqual(proc_main.returncode, 0, proc_main.stderr)
        self.assertEqual(
            kv_main["ghcr_tags"],
            "ghcr.io/needdoliprane/unleash:sha-12345678,ghcr.io/needdoliprane/unleash:main-12345678",
        )
        self.assertEqual(
            kv_main["dockerhub_tags"],
            "docker.io/dolicorp/unleash:sha-12345678,docker.io/dolicorp/unleash:main-12345678",
        )

        # Release event produces sha-<short>, vX.Y.Z, X.Y.Z with primary_tag=vX.Y.Z.
        proc_rel, kv_rel = run_meta(event_name="release", ref_name="v1.2.3", release_tag="v1.2.3")
        self.assertEqual(proc_rel.returncode, 0, proc_rel.stderr)
        self.assertEqual(kv_rel["primary_tag"], "v1.2.3")
        self.assertEqual(kv_rel["tag_names"], "sha-12345678,v1.2.3,1.2.3")
        self.assertEqual(
            kv_rel["dockerhub_tags"],
            "docker.io/dolicorp/unleash:sha-12345678,docker.io/dolicorp/unleash:v1.2.3,docker.io/dolicorp/unleash:1.2.3",
        )

        # Docker Hub disabled -> dockerhub_tags empty and tags contains only GHCR.
        proc_ghcr, kv_ghcr = run_meta(dockerhub_enabled="false")
        self.assertEqual(proc_ghcr.returncode, 0, proc_ghcr.stderr)
        self.assertEqual(kv_ghcr["dockerhub_tags"], "")
        self.assertEqual(kv_ghcr["tags"], kv_ghcr["ghcr_tags"])
        self.assertNotIn("dolicorp/unleash", kv_ghcr["tags"])

        for bad_suffix in ("latest", "LATEST", "bad/tag", "   "):
            proc_bad, _ = run_meta(event_name="workflow_dispatch", tag_suffix=bad_suffix)
            self.assertNotEqual(proc_bad.returncode, 0, f"Expected refusal for {bad_suffix!r}")

        proc_bad_rel, _ = run_meta(event_name="release", release_tag="latest")
        self.assertNotEqual(proc_bad_rel.returncode, 0)

    def test_container_workflow_yaml_outputs_ref_and_summary_scripts(self) -> None:
        workflow_text = WORKFLOW_PATH.read_text(encoding="utf-8")

        # Job-level outputs must never expose `dockerhub_ref` because `dolicorp` matches the
        # DOCKERHUB_USERNAME secret and causes GitHub Actions to drop the output with a warning.
        outputs_block = workflow_text.split("    outputs:", 1)[1].split("    steps:", 1)[0]
        self.assertNotIn("dockerhub_ref:", outputs_block)
        self.assertIn("primary_tag:", outputs_block)
        self.assertIn("digest:", outputs_block)
        self.assertIn("ghcr_ref:", outputs_block)
        self.assertIn("dockerhub_enabled:", outputs_block)

        if yaml is not None:
            parsed = yaml.safe_load(workflow_text)
            on_cfg = parsed.get("on", parsed.get(True))
            self.assertEqual(on_cfg["push"]["branches"], ["main", "dev"])
            self.assertIn("release", on_cfg)
            self.assertIn("workflow_dispatch", on_cfg)
            job = parsed["jobs"]["build-and-push"]
            self.assertEqual(
                job["runs-on"],
                "${{ vars.CI_RUNS_ON && !github.event.pull_request.head.repo.fork && fromJSON(vars.CI_RUNS_ON) || 'ubuntu-24.04' }}",
            )
            self.assertNotIn("dockerhub_ref", job["outputs"])
            self.assertIn("primary_tag", job["outputs"])
            self.assertGreaterEqual(len(job["steps"]), 15)

        ref_script = _extract_workflow_step_run(workflow_text, "Record immutable digest references")
        summary_script = _extract_workflow_step_run(workflow_text, "Write workflow summary")
        valid_digest = "sha256:" + ("a" * 64)

        for hub_enabled in ("true", "false"):
            with tempfile.TemporaryDirectory() as tmp:
                out_path = Path(tmp) / "github_output"
                summary_path = Path(tmp) / "step_summary"
                out_path.write_text("", encoding="utf-8")
                summary_path.write_text("", encoding="utf-8")
                ref_env = {
                    "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                    "GHCR_IMAGE": "ghcr.io/needdoliprane/unleash",
                    "DOCKERHUB_IMAGE": "docker.io/dolicorp/unleash",
                    "PRIMARY_TAG": "sha-12345678",
                    "DIGEST": valid_digest,
                    "DOCKERHUB_ENABLED": hub_enabled,
                    "GITHUB_OUTPUT": str(out_path),
                }
                proc_ref = subprocess.run(
                    ["bash", "-c", ref_script],
                    env=ref_env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(proc_ref.returncode, 0, proc_ref.stderr)
                ref_kv = dict(
                    line.split("=", 1)
                    for line in out_path.read_text(encoding="utf-8").splitlines()
                    if "=" in line
                )
                self.assertEqual(
                    ref_kv["ghcr_ref"], f"ghcr.io/needdoliprane/unleash:sha-12345678@{valid_digest}"
                )
                expected_hub_ref = (
                    f"docker.io/dolicorp/unleash:sha-12345678@{valid_digest}"
                    if hub_enabled == "true"
                    else ""
                )
                self.assertEqual(ref_kv["dockerhub_ref"], expected_hub_ref)

                sum_env = {
                    "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                    "GITHUB_SHA": "1234567890abcdef1234567890abcdef12345678",
                    "GHCR_REF": ref_kv["ghcr_ref"],
                    "DOCKERHUB_REF": ref_kv["dockerhub_ref"],
                    "TAG_NAMES": "sha-12345678,dev-12345678",
                    "DIGEST": valid_digest,
                    "DOCKERHUB_ENABLED": hub_enabled,
                    "GITHUB_STEP_SUMMARY": str(summary_path),
                }
                proc_sum = subprocess.run(
                    ["bash", "-c", summary_script],
                    env=sum_env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(proc_sum.returncode, 0, proc_sum.stderr)
                summary_text = summary_path.read_text(encoding="utf-8")
                self.assertIn(ref_kv["ghcr_ref"], summary_text)
                self.assertIn("SLSA Provenance (mode=max) + SPDX SBOM", summary_text)
                if hub_enabled == "true":
                    self.assertIn(expected_hub_ref, summary_text)
                    self.assertIn("pre-publish + post-push immutable ref: PASS", summary_text)
                else:
                    self.assertIn("Trivy fallback", summary_text)

        # Invalid digest must fail closed.
        with tempfile.TemporaryDirectory() as tmp:
            out_path = Path(tmp) / "github_output"
            out_path.write_text("", encoding="utf-8")
            proc_bad_digest = subprocess.run(
                ["bash", "-c", ref_script],
                env={
                    "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                    "GHCR_IMAGE": "ghcr.io/needdoliprane/unleash",
                    "DOCKERHUB_IMAGE": "docker.io/dolicorp/unleash",
                    "PRIMARY_TAG": "sha-12345678",
                    "DIGEST": "sha256:not-a-valid-digest",
                    "DOCKERHUB_ENABLED": "true",
                    "GITHUB_OUTPUT": str(out_path),
                },
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc_bad_digest.returncode, 0)

    def test_k8s_overlays_parity_and_zero_qa_pull_secrets(self) -> None:
        for k8s_file in (REPO_ROOT / "deploy" / "k8s").rglob("*"):
            if k8s_file.is_file():
                content = k8s_file.read_text(encoding="utf-8", errors="ignore")
                self.assertIsNone(
                    LEGACY_OVPT_REPO_RE.search(content),
                    f"Legacy ovpt/unleash reference found in {k8s_file}",
                )

        dev_text = DEV_KUSTOMIZATION_PATH.read_text(encoding="utf-8")
        qa_text = QA_KUSTOMIZATION_PATH.read_text(encoding="utf-8")
        self.assertIn("newName: registry.k8s.home.arpa/dev/unleash", dev_text)
        self.assertIn("newName: docker.io/dolicorp/unleash", qa_text)
        dev_tag = re.search(r"newTag:\s*(\S+)", dev_text)
        qa_tag = re.search(r"newTag:\s*(\S+)", qa_text)
        dev_dig = re.search(r"digest:\s*(sha256:[0-9a-f]{64})", dev_text)
        qa_dig = re.search(r"digest:\s*(sha256:[0-9a-f]{64})", qa_text)
        self.assertIsNotNone(dev_tag)
        self.assertIsNotNone(qa_tag)
        self.assertIsNotNone(dev_dig)
        self.assertIsNotNone(qa_dig)
        self.assertEqual(dev_tag.group(1), qa_tag.group(1))
        self.assertEqual(dev_dig.group(1), qa_dig.group(1))

        for qa_related in (
            REPO_ROOT / "deploy" / "k8s" / "base" / "deployment.yaml",
            REPO_ROOT / "deploy" / "k8s" / "base" / "serviceaccount.yaml",
            QA_KUSTOMIZATION_PATH,
            REPO_ROOT / "deploy" / "k8s" / "overlays" / "qa" / "patches-qa.yaml",
        ):
            self.assertNotIn("imagePullSecrets", qa_related.read_text(encoding="utf-8"))

    def test_dockerignore_hygiene(self) -> None:
        text = DOCKERIGNORE_PATH.read_text(encoding="utf-8")
        lines = {line.strip() for line in text.splitlines() if line.strip() and not line.strip().startswith("#")}
        for required in (
            ".git",
            ".env",
            ".env.*",
            "**/.env.*",
            ".state",
            ".state/**",
            ".claude/*",
            "!.claude/schemas/skill.schema.json",
            "deploy/*",
            "!deploy/k8s/Dockerfile",
            "**/*.pem",
            "**/*.key",
            "**/*.crt",
            "**/*.db",
        ):
            self.assertIn(required, lines, f".dockerignore missing hygiene rule: {required}")

    def test_container_workflow_ci_gate_enforced_for_all_triggers(self) -> None:
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertIn("push:", text)
        self.assertIn("release:", text)
        self.assertIn("workflow_dispatch:", text)
        self.assertRegex(text, r"(?m)^  ci-gate:\n[\s\S]*?uses:\s+\./\.github/workflows/ci\.yml")
        self.assertRegex(text, r"(?m)^  build-and-push:\n[\s\S]*?needs:\s*\[ci-gate\]")
        self.assertNotIn("actions/runs", text)
        top_section = text.split("jobs:", 1)[0]
        self.assertIn("contents: read", top_section)
        self.assertNotIn("packages: write", top_section)


if __name__ == "__main__":
    unittest.main()
