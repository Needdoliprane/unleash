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
                self.assertNotIn("sh", args)
                self.assertNotIn("/bin/sh", args)
                self.assertIn("inspect-persist", args)
                self.assertIn("/var/lib/unleash-persist", args)
                self.assertIn("--require-nfs", args)
                self.assertIn("--expect-needle", args)
                self.assertIn(project, args)
                self.assertIn("--require-needle", args)
                payload = (
                    json.dumps(
                        {
                            "status": "ok",
                            "persist_dir": "/var/lib/unleash-persist",
                            "mount": {
                                "device": "truenas:/mnt/nfs",
                                "mountpoint": "/var/lib/unleash-persist",
                                "fstype": "nfs4",
                                "is_nfs": True,
                            },
                            "current_is_symlink": True,
                            "db_exists": True,
                            "db_size_bytes": 4096,
                            "needle_found": True,
                        }
                    )
                    if probe_result == 0
                    else ""
                )
                return subprocess.CompletedProcess(args, probe_result, payload)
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

    def test_k8s_dockerfile_pinned_distroless_cc_debian13_zero_shell(self) -> None:
        text = DOCKERFILE_PATH.read_text(encoding="utf-8")
        from_lines = [
            line.strip()
            for line in text.splitlines()
            if line.strip().upper().startswith("FROM ")
        ]
        self.assertEqual(len(from_lines), 3, f"Expected 3 stages, got: {from_lines}")
        for line in from_lines:
            self.assertRegex(line, DIGEST_RE, f"FROM stage not pinned by @sha256: {line}")
            self.assertNotIn("nativegui", line.lower())
            self.assertNotIn("webkit2gtk", line.lower())
            # Never regress to Debian 12 bookworm / cc-debian12 (fixable HIGH CVEs + glibc 2.36/2.41 mismatch).
            self.assertNotIn("bookworm", line.lower())
            self.assertNotIn("debian12", line.lower())
        self.assertIn("node:22-trixie-slim@sha256:", from_lines[0])
        self.assertIn("rust:1.94.1-trixie@sha256:", from_lines[1])
        self.assertIn("gcr.io/distroless/cc-debian13:nonroot@sha256:", from_lines[2])

        runtime_stage = text.split("AS runtime", 1)[1]
        runtime_code = [
            line.strip()
            for line in runtime_stage.splitlines()
            if line.strip() and not line.strip().startswith("#")
        ]
        # Distroless runtime has no shell: zero RUN instructions allowed in final stage.
        self.assertFalse(
            any(line.upper().startswith("RUN ") for line in runtime_code),
            f"Distroless runtime stage must not contain RUN instructions: {runtime_code}",
        )
        self.assertIn("USER 1000:1000", runtime_stage)
        self.assertIn("/etc/passwd", runtime_stage)
        self.assertIn("/etc/group", runtime_stage)
        self.assertNotIn(".claude", runtime_stage)
        self.assertNotIn("apt-get", runtime_stage)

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

        # ASTRA-120: single attested build staged by digest (index F), verified & scanned on
        # immutable manifest M before any public diffusion tag is promoted.
        self.assertEqual(
            text.count("docker/build-push-action@"),
            1,
            "ASTRA-120 forbids a second build-push-action step (single attested build only)",
        )
        self.assertNotIn("load: true", text)
        self.assertIn("type=oci,dest=${{ runner.temp }}/oci/unleash.tar", text)
        self.assertIn("--oci-layout", text)
        self.assertIn("skopeo --version", text)
        self.assertIn("provenance: mode=max", text)
        self.assertIn("sbom: true", text)
        self.assertIn("sha256sum -c -", text)
        self.assertIn("tools/ci/oci_promote.py verify-and-scan", text)
        self.assertIn("tools/ci/oci_promote.py promote", text)
        self.assertIn("DOCKER_CONFIG=", text)

        build_idx = text.index(
            "Build and stage attested linux/amd64 OCI index by digest (single build, ASTRA-120)"
        )
        gate_idx = text.index(
            "Verify staged index F, attestations, and run blocking CVE gate on manifest M"
        )
        ghcr_promote_idx = text.index("Promote verified immutable OCI index F to GHCR")
        hub_promote_idx = text.index(
            "Promote verified immutable OCI index F to Docker Hub (dolicorp/unleash)"
        )
        self.assertLess(build_idx, gate_idx)
        self.assertLess(gate_idx, ghcr_promote_idx)
        self.assertLess(ghcr_promote_idx, hub_promote_idx)

    def test_stage_script_guards_nativegui_and_matches_dockerfile_digest(self) -> None:
        stage = _load_module("stage_ovtp_ops_stack", STAGE_SCRIPT_PATH)
        dockerfile_text = DOCKERFILE_PATH.read_text(encoding="utf-8")

        m_distroless = re.search(
            r"(gcr\.io/distroless/cc-debian13:nonroot@sha256:[0-9a-f]{64})", dockerfile_text
        )
        self.assertIsNotNone(m_distroless)
        self.assertEqual(stage.RUNTIME_BASE_IMAGE, m_distroless.group(1))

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

        expected_release_runs_on = (
            "${{ vars.CI_RELEASE_RUNS_ON && !github.event.pull_request.head.repo.fork "
            "&& fromJSON(vars.CI_RELEASE_RUNS_ON) || 'ubuntu-24.04' }}"
        )
        self.assertIn(f"runs-on: {expected_release_runs_on}", workflow_text)
        self.assertNotIn("CI_RUNS_ON", workflow_text)
        self.assertNotIn("self-hosted", workflow_text)
        self.assertIn("branches: [main, dev]", workflow_text)
        self.assertIn("dckr_oat_*", workflow_text)
        self.assertIn("type=oci,dest=${{ runner.temp }}/oci/unleash.tar", workflow_text)
        self.assertIn("provenance: mode=max", workflow_text)
        self.assertIn("sbom: true", workflow_text)

        build_idx = workflow_text.index(
            "Build and stage attested linux/amd64 OCI index by digest (single build, ASTRA-120)"
        )
        login_hub_idx = workflow_text.index(
            "Login to Docker Hub (optional, after anonymous library/* base pulls)"
        )
        gate_idx = workflow_text.index(
            "Verify staged index F, attestations, and run blocking CVE gate on manifest M"
        )
        promote_ghcr_idx = workflow_text.index("Promote verified immutable OCI index F to GHCR")
        promote_hub_idx = workflow_text.index(
            "Promote verified immutable OCI index F to Docker Hub (dolicorp/unleash)"
        )
        ref_idx = workflow_text.index("Record immutable digest references")
        summary_idx = workflow_text.index("Write workflow summary")
        self.assertLess(build_idx, login_hub_idx)
        self.assertLess(login_hub_idx, gate_idx)
        self.assertLess(gate_idx, promote_ghcr_idx)
        self.assertLess(promote_ghcr_idx, promote_hub_idx)
        self.assertLess(promote_hub_idx, ref_idx)
        self.assertLess(ref_idx, summary_idx)

        summary_script = _extract_workflow_step_run(workflow_text, "Write workflow summary")
        self.assertIn("DOCKERHUB_REF", summary_script)
        self.assertIn("GHCR_REF", summary_script)
        self.assertIn("mode=max", summary_script)
        self.assertIn("0 Critical / 0 High fixable sur M avant tout tag", summary_script)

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
                    "GITHUB_REPOSITORY": "ovpt-production/unleash",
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
        self.assertIn("ghcr.io/ovpt-production/unleash:sha-12345678", kv["tags"])
        self.assertEqual(
            kv["ghcr_tags"],
            "ghcr.io/ovpt-production/unleash:sha-12345678,ghcr.io/ovpt-production/unleash:dev-12345678",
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
            "ghcr.io/ovpt-production/unleash:sha-12345678,ghcr.io/ovpt-production/unleash:main-12345678",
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
                "${{ vars.CI_RELEASE_RUNS_ON && !github.event.pull_request.head.repo.fork && fromJSON(vars.CI_RELEASE_RUNS_ON) || 'ubuntu-24.04' }}",
            )
            self.assertNotIn("dockerhub_ref", job["outputs"])
            self.assertIn("primary_tag", job["outputs"])
            self.assertIn("manifest_digest", job["outputs"])
            self.assertGreaterEqual(len(job["steps"]), 14)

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
                    "GHCR_IMAGE": "ghcr.io/ovpt-production/unleash",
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
                    ref_kv["ghcr_ref"], f"ghcr.io/ovpt-production/unleash:sha-12345678@{valid_digest}"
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
                self.assertIn("Attestation SBOM + SLSA `mode=max`", summary_text)
                if hub_enabled == "true":
                    self.assertIn(expected_hub_ref, summary_text)
                    self.assertIn("0 Critical / 0 High fixable sur M avant tout tag", summary_text)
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
                    "GHCR_IMAGE": "ghcr.io/ovpt-production/unleash",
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

    def test_k8s_airgap_overlays_isolation_and_parity(self) -> None:
        dev_dir = REPO_ROOT / "deploy" / "k8s" / "overlays" / "homelab-dev-airgap"
        qa_dir = REPO_ROOT / "deploy" / "k8s" / "overlays" / "homelab-qa-airgap"
        dev_kust = (dev_dir / "kustomization.yaml").read_text(encoding="utf-8")
        qa_kust = (qa_dir / "kustomization.yaml").read_text(encoding="utf-8")
        self.assertIn("namespace: unleash-airgap", dev_kust)
        self.assertIn("namespace: unleash-airgap", qa_kust)
        self.assertIn("newName: registry.k8s.home.arpa/dev/unleash", dev_kust)
        self.assertIn("newName: docker.io/dolicorp/unleash", qa_kust)
        dev_tag = re.search(r"newTag:\s*(\S+)", dev_kust)
        qa_tag = re.search(r"newTag:\s*(\S+)", qa_kust)
        dev_dig = re.search(r"digest:\s*(sha256:[0-9a-f]{64})", dev_kust)
        qa_dig = re.search(r"digest:\s*(sha256:[0-9a-f]{64})", qa_kust)
        self.assertIsNotNone(dev_tag)
        self.assertIsNotNone(qa_tag)
        self.assertIsNotNone(dev_dig)
        self.assertIsNotNone(qa_dig)
        self.assertEqual(dev_tag.group(1), qa_tag.group(1))
        self.assertEqual(dev_dig.group(1), qa_dig.group(1))

        # QA airgap must never declare imagePullSecrets (public Docker Hub image).
        for qa_file in qa_dir.rglob("*"):
            if qa_file.is_file():
                self.assertNotIn("imagePullSecrets", qa_file.read_text(encoding="utf-8"))

        for env_name, odir in (("dev", dev_dir), ("qa", qa_dir)):
            toml_text = (odir / "unleash-web.toml").read_text(encoding="utf-8")
            self.assertIn(f'public_origin = "https://unleash-airgap.{env_name}.k8s.home.arpa"', toml_text)
            self.assertIn(f'issuer_url = "https://sso.{env_name}.k8s.home.arpa/realms/unleash"', toml_text)
            self.assertIn("allow_web_secret_write_only = false", toml_text)
            netpol = (odir / "networkpolicy-airgap.yaml").read_text(encoding="utf-8")
            netpol_code = "\n".join(ln for ln in netpol.splitlines() if not ln.lstrip().startswith("#"))
            self.assertNotIn("ipBlock", netpol_code)
            self.assertNotIn("0.0.0.0/0", netpol_code)
            self.assertNotIn("::/0", netpol_code)
            # CLD-011: DNS egress for `unleash-airgap` is enforced exclusively at L7 by
            # `CiliumClusterwideNetworkPolicy/ovtp-airgap-dns-l7` (`**.cluster.local`,
            # `*.*.k8s.home.arpa`). Keeping an L4 port 53 rule here would bypass Cilium L7 DNS.
            self.assertNotIn("kube-dns", netpol_code)
            self.assertNotIn("kube-system", netpol_code)
            self.assertNotRegex(netpol_code, r"\bport:\s*['\"]?53['\"]?\b")
            ns_matches = re.findall(r"kubernetes\.io/metadata\.name:\s*['\"]?([a-z0-9-]+)['\"]?", netpol_code)
            self.assertEqual(set(ns_matches), {"traefik", "ovtp-local-llm", "ovpt-aifm-airgap"})
            self.assertNotIn("ovpt-aifm", ns_matches)
            self.assertNotIn("unleash", ns_matches)

            patch_text = (odir / f"patches-{env_name}-airgap.yaml").read_text(encoding="utf-8")
            self.assertNotIn("ca-certificates.crt", patch_text)
            self.assertNotIn("/bin/sh", patch_text)
            self.assertIn("ovtp-local-llm-client-tls", patch_text)
            self.assertIn("UNLEASH_C14_RELAY_URL", patch_text)
            self.assertIn("stage-secrets", patch_text)
            self.assertIn("bootstrap-airgap-provider", patch_text)
            self.assertIn("--require-ovtp-ca", patch_text)
            self.assertIn("medium: Memory", patch_text)
            self.assertRegex(patch_text, r"name:\s*AIFM_ALLOW_EXTERNAL\s+value:\s*[\"']false[\"']")
            if yaml is not None:
                docs = [d for d in yaml.safe_load_all(patch_text) if isinstance(d, dict)]
                dep = next(d for d in docs if d.get("kind") == "Deployment")
                pod_spec = dep["spec"]["template"]["spec"]
                ctrs = {c["name"]: c for c in pod_spec["containers"]}
                web_mounts = {m["name"] for m in ctrs["unleash-web"].get("volumeMounts", [])}
                self.assertTrue(
                    web_mounts.isdisjoint({
                        "unleashd-llm-tls-ram",
                        "local-llm-tls-src",
                        "unleash-airgap-config",
                        "unleash-data",
                        "unleash-local",
                        "oidc-secret-src",
                    })
                )
                tls_mount = next(
                    m for m in ctrs["unleashd"]["volumeMounts"] if m["name"] == "unleashd-llm-tls-ram"
                )
                self.assertTrue(tls_mount.get("readOnly"))
                d_env = {e["name"]: e.get("value") for e in ctrs["unleashd"].get("env", [])}
                self.assertEqual(d_env.get("AIFM_ALLOW_EXTERNAL"), "false")
                self.assertEqual(d_env.get("AIFM_EGRESS_CLOUD_ALLOWED"), "false")
                self.assertEqual(d_env.get("AIFM_C14_ALLOWED_EGRESS_CLASSES"), "local")
                vols = {v["name"]: v for v in pod_spec.get("volumes", [])}
                self.assertEqual(vols["unleashd-llm-tls-ram"]["emptyDir"]["medium"], "Memory")
            else:
                patch_code = "\n".join(ln for ln in patch_text.splitlines() if not ln.lstrip().startswith("#"))
                web_block = patch_code.split("- name: unleash-web", 1)[1].split("volumes:", 1)[0]
                for forbidden in (
                    "unleashd-llm-tls-ram",
                    "local-llm-tls-src",
                    "unleash-airgap-config",
                    "unleash-data",
                    "unleash-local",
                    "oidc-secret-src",
                ):
                    self.assertNotIn(forbidden, web_block)
            for fname in ("provider-nemotron.json", "settings-airgap.json", "networkpolicy-airgap.yaml"):
                self.assertEqual(
                    (dev_dir / fname).read_bytes(),
                    (qa_dir / fname).read_bytes(),
                    f"Airgap DEV/QA drift detected in {fname}",
                )
            self.assertFalse(
                (odir / "bootstrap-airgap-provider.sh").exists(),
                f"Obsolete shell script still present in {odir}",
            )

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

    def test_k8s_dam_bridge_isolation_and_openrouter_free_only(self) -> None:
        # Apache-2.0 standalone autonomy: base and prod-ha MUST stay 100% DAM-bridge free.
        for standalone in (
            REPO_ROOT / "deploy" / "k8s" / "base" / "deployment.yaml",
            REPO_ROOT / "deploy" / "k8s" / "overlays" / "prod-ha" / "deployment-web-ha.yaml",
        ):
            text = standalone.read_text(encoding="utf-8")
            self.assertNotIn("unleash-dam-bridge", text, f"DAM bridge leaked into {standalone}")

        # Homelab overlays (DEV/QA Cloud + Airgap) mount DAM bridge RAM tmpfs (0400) ONLY in unleashd,
        # NEVER in unleash-web, with optional=true and OPENROUTER_FREE_ONLY=true on unleashd.
        overlays = (
            ("dev", "patches-dev.yaml"),
            ("qa", "patches-qa.yaml"),
            ("homelab-dev-airgap", "patches-dev-airgap.yaml"),
            ("homelab-qa-airgap", "patches-qa-airgap.yaml"),
        )
        for overlay_name, patch_file in overlays:
            patch_path = REPO_ROOT / "deploy" / "k8s" / "overlays" / overlay_name / patch_file
            patch_text = patch_path.read_text(encoding="utf-8")
            self.assertIn("init-unleashd-dam-bridge", patch_text)
            self.assertIn("unleash-dam-bridge-config", patch_text)
            self.assertIn("unleashd-dam-bridge-ram", patch_text)
            self.assertIn("stage-secrets", patch_text)
            self.assertNotIn("/bin/sh", patch_text)
            self.assertIn("OPENROUTER_FREE_ONLY", patch_text)
            if yaml is not None:
                docs = [d for d in yaml.safe_load_all(patch_text) if isinstance(d, dict)]
                dep = next(d for d in docs if d.get("kind") == "Deployment")
                pod_spec = dep["spec"]["template"]["spec"]
                ctrs = {c["name"]: c for c in pod_spec["containers"]}
                web_mounts = {m["name"] for m in ctrs["unleash-web"].get("volumeMounts", [])}
                self.assertTrue(
                    web_mounts.isdisjoint({"unleashd-dam-bridge-ram", "dam-bridge-src"}),
                    f"unleash-web must NEVER mount DAM bridge secrets in {overlay_name}",
                )
                d_mounts = {m["name"]: m for m in ctrs["unleashd"].get("volumeMounts", [])}
                self.assertIn("unleashd-dam-bridge-ram", d_mounts)
                self.assertTrue(d_mounts["unleashd-dam-bridge-ram"].get("readOnly"))
                d_env = {e["name"]: e.get("value") for e in ctrs["unleashd"].get("env", [])}
                self.assertEqual(d_env.get("OPENROUTER_FREE_ONLY"), "true")
                vols = {v["name"]: v for v in pod_spec.get("volumes", [])}
                self.assertEqual(vols["unleashd-dam-bridge-ram"]["emptyDir"]["medium"], "Memory")
                self.assertTrue(vols["dam-bridge-src"]["secret"].get("optional"))

    def test_k8s_qa_demo_public_overlays_additive_and_hardened(self) -> None:
        import shutil
        import tomllib

        expected_web_keys = {
            "listen_addr",
            "public_origin",
            "dist_dir",
            "auth_mode",
            "allow_unauthenticated_remote",
            "allow_insecure_http_remote",
            "allow_web_secret_write_only",
            "trusted_proxies",
            "session_ttl_secs",
            "session_idle_timeout_secs",
            "max_concurrent_sse_per_session",
            "max_concurrent_sse_global",
            "auth",
        }
        expected_oidc_keys = {
            "issuer_url",
            "client_id",
            "client_secret_file",
            "ca_cert_file",
            "scopes",
            "allowed_roles",
            "allowed_subjects",
            "workspace_claim_paths",
        }

        specs = (
            (
                "qa-demo",
                "../qa",
                "unleash",
                "unleash.cloud.demo.ovpt.ai",
                "unleash.qa.k8s.home.arpa",
                "patches-qa-demo.yaml",
            ),
            (
                "homelab-qa-airgap-demo",
                "../homelab-qa-airgap",
                "unleash-airgap",
                "unleash.airgap.demo.ovpt.ai",
                "unleash-airgap.qa.k8s.home.arpa",
                "patches-qa-airgap-demo.yaml",
            ),
        )

        kubectl_bin = shutil.which("kubectl")
        for overlay_name, parent_rel, ns, demo_host, lan_host, patch_file in specs:
            odir = REPO_ROOT / "deploy" / "k8s" / "overlays" / overlay_name
            self.assertTrue(odir.is_dir(), f"Missing demo overlay: {odir}")

            # Zero imagePullSecrets or legacy ovpt/unleash references in QA demo overlays.
            for fpath in odir.rglob("*"):
                if fpath.is_file():
                    raw = fpath.read_text(encoding="utf-8")
                    self.assertNotIn("imagePullSecrets", raw, f"{fpath}")
                    self.assertIsNone(LEGACY_OVPT_REPO_RE.search(raw), f"{fpath}")

            kust_text = (odir / "kustomization.yaml").read_text(encoding="utf-8")
            self.assertIn(f"namespace: {ns}", kust_text)
            self.assertIn(f"- {parent_rel}", kust_text)
            self.assertIn("- certificate-demo.yaml", kust_text)
            self.assertIn("- traefik-routing-demo.yaml", kust_text)
            self.assertIn("behavior: replace", kust_text)

            cert_text = (odir / "certificate-demo.yaml").read_text(encoding="utf-8")
            self.assertIn("name: unleash-web-demo-tls", cert_text)
            self.assertIn("secretName: unleash-web-demo-tls", cert_text)
            self.assertIn(f"commonName: {demo_host}", cert_text)
            self.assertIn(f"- {demo_host}", cert_text)
            self.assertIn("name: homelab-ca", cert_text)
            self.assertIn("kind: ClusterIssuer", cert_text)
            self.assertIn("algorithm: RSA", cert_text)
            self.assertIn("size: 2048", cert_text)
            self.assertIn("rotationPolicy: Always", cert_text)

            route_text = (odir / "traefik-routing-demo.yaml").read_text(encoding="utf-8")
            self.assertIn("name: unleash-web-demo-headers", route_text)
            self.assertIn('Clear-Site-Data: ""', route_text)
            self.assertIn('X-Powered-By: ""', route_text)
            self.assertIn("name: unleash-web-demo", route_text)
            self.assertIn("- websecure", route_text)
            self.assertIn("- demo-websecure", route_text)
            self.assertIn(f"Host(`{demo_host}`)", route_text)
            self.assertIn("serversTransport: unleash-web-sse", route_text)
            self.assertIn("flushInterval: 1ms", route_text)
            self.assertIn("secretName: unleash-web-demo-tls", route_text)

            patch_text = (odir / patch_file).read_text(encoding="utf-8")
            self.assertIn("secretName: ovtp-demo-identity-oidc-secret", patch_text)
            self.assertIn("name: ovtp-demo-identity-config", patch_text)
            self.assertEqual(patch_text.count(f"value: {demo_host}"), 3)

            toml_cfg = tomllib.loads((odir / "unleash-web.toml").read_text(encoding="utf-8"))
            self.assertEqual(set(toml_cfg.keys()), {"web"})
            web = toml_cfg["web"]
            self.assertEqual(set(web.keys()), expected_web_keys)
            self.assertEqual(web["public_origin"], f"https://{demo_host}")
            self.assertEqual(web["auth_mode"], "oidc")
            self.assertIs(web["allow_unauthenticated_remote"], False)
            self.assertIs(web["allow_insecure_http_remote"], False)
            self.assertIs(web["allow_web_secret_write_only"], False)
            self.assertEqual(
                web["trusted_proxies"],
                ["10.120.0.0/24", "10.120.2.0/24", "10.120.4.0/24", "127.0.0.1/32", "::1/128"],
            )
            oidc = web["auth"]["oidc"]
            self.assertEqual(set(oidc.keys()), expected_oidc_keys)
            self.assertEqual(oidc["issuer_url"], "https://sso.demo.ovpt.ai/realms/unleash")
            self.assertEqual(oidc["client_id"], "unleash-web")
            self.assertEqual(
                oidc["client_secret_file"], "/run/unleash/secrets/unleash_oidc_client_secret"
            )
            self.assertEqual(oidc["ca_cert_file"], "/etc/ovtp-pki/ca.crt")
            self.assertEqual(oidc["allowed_roles"], ["unleash-operator", "unleash-viewer"])
            self.assertEqual(oidc["workspace_claim_paths"], ["affectation"])

            if kubectl_bin is not None:
                res = subprocess.run(
                    [kubectl_bin, "kustomize", str(odir)],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(res.returncode, 0, f"kubectl kustomize failed for {odir}: {res.stderr}")
                rendered = res.stdout
                self.assertIn("secretName: ovtp-demo-identity-oidc-secret", rendered)
                self.assertIn("name: ovtp-demo-identity-config", rendered)
                self.assertIn(f"Host(`{demo_host}`)", rendered)
                self.assertIn(f"Host(`{lan_host}`)", rendered)
                self.assertIn("@sha256:", rendered)
                if yaml is not None:
                    docs = [d for d in yaml.safe_load_all(rendered) if isinstance(d, dict)]
                    routes = {d["metadata"]["name"]: d for d in docs if d.get("kind") == "IngressRoute"}
                    self.assertEqual(routes["unleash-web"]["spec"]["entryPoints"], ["websecure"])
                    self.assertEqual(
                        routes["unleash-web-demo"]["spec"]["entryPoints"],
                        ["websecure", "demo-websecure"],
                    )
                    dep = next(d for d in docs if d.get("kind") == "Deployment")
                    ps = dep["spec"]["template"]["spec"]
                    for ctr in [*ps.get("initContainers", []), *ps["containers"]]:
                        self.assertRegex(ctr["image"], DIGEST_RE)
                    web_ctr = next(c for c in ps["containers"] if c["name"] == "unleash-web")
                    for probe_name in ("startupProbe", "readinessProbe", "livenessProbe"):
                        self.assertEqual(
                            web_ctr[probe_name]["httpGet"]["httpHeaders"],
                            [{"name": "Host", "value": demo_host}],
                        )
                    vols = {v["name"]: v for v in ps["volumes"]}
                    self.assertEqual(
                        vols["oidc-secret-src"]["secret"]["secretName"],
                        "ovtp-demo-identity-oidc-secret",
                    )
                    self.assertEqual(
                        vols["ovtp-ca"]["configMap"]["name"],
                        "ovtp-demo-identity-config",
                    )

    def test_m299_lot_b_b1_to_b5_k8s_and_compose_hardening(self) -> None:
        """M299 Lot B (B1..B5): TLS isolation, zero-shell distroless manifests, CiliumNetworkPolicy L7,
        gVisor/runc annotations, and VAP ovpt-pod-runtime-hardening across all K8s overlays.
        """
        # B2: ZERO /bin/sh or /bin/bash in any deploy/k8s YAML manifest or deploy/web compose unleash services.
        for yaml_path in sorted((REPO_ROOT / "deploy" / "k8s").rglob("*.yaml")):
            code_lines = [
                ln for ln in yaml_path.read_text(encoding="utf-8").splitlines() if not ln.lstrip().startswith("#")
            ]
            code = "\n".join(code_lines)
            self.assertNotIn("/bin/sh", code, f"B2 violation: /bin/sh found in {yaml_path}")
            self.assertNotIn("/bin/bash", code, f"B2 violation: /bin/bash found in {yaml_path}")

        for compose_name in ("compose.local.yaml", "compose.ovtp-ops.yaml", "compose.ovtp-ops.tenants.yaml"):
            compose_text = (REPO_ROOT / "deploy" / "web" / compose_name).read_text(encoding="utf-8")
            self.assertNotIn("/bin/bash", compose_text, f"B2 violation: /bin/bash in {compose_name}")
            self.assertNotIn('["CMD", "test", "-S"', compose_text, f"B2 violation: shell test -S in {compose_name}")

        # B3: Cloud & prod-ha overlays define role-scoped CiliumNetworkPolicy with DNS proxy + L7 toFQDNs,
        # zero 0.0.0.0/0 CIDR and zero empty podSelector/endpointSelector.
        for rel_cnp, expected_name in (
            ("deploy/k8s/overlays/dev/ciliumnetworkpolicy-cloud-egress.yaml", "unleash-cloud-egress-cnp"),
            ("deploy/k8s/overlays/qa/ciliumnetworkpolicy-cloud-egress.yaml", "unleash-cloud-egress-cnp"),
            ("deploy/k8s/overlays/prod-ha/ciliumnetworkpolicy-web-ha-egress.yaml", "unleash-web-ha-egress-cnp"),
        ):
            cnp_path = REPO_ROOT / rel_cnp
            self.assertTrue(cnp_path.is_file(), f"Missing B3 CNP: {rel_cnp}")
            cnp_raw = cnp_path.read_text(encoding="utf-8")
            cnp_code = "\n".join(ln for ln in cnp_raw.splitlines() if not ln.lstrip().startswith("#"))
            self.assertNotIn("0.0.0.0/0", cnp_code)
            self.assertNotIn("ipBlock", cnp_code)
            self.assertIn("apiVersion: cilium.io/v2", cnp_code)
            self.assertIn("kind: CiliumNetworkPolicy", cnp_code)
            self.assertIn(f"name: {expected_name}", cnp_code)
            self.assertIn("toFQDNs:", cnp_code)
            self.assertIn('matchPattern: "*"', cnp_code)
            self.assertIn("kube-dns", cnp_code)
            if yaml is not None:
                doc = yaml.safe_load(cnp_raw)
                sel = doc["spec"]["endpointSelector"].get("matchLabels", {})
                self.assertTrue(sel, f"B3 forbids empty endpointSelector in {rel_cnp}")
                self.assertEqual(sel.get("app.kubernetes.io/component"), "remote-web-ui")

        # B1 + B4 + B5 across all Deployment manifests (base, prod-ha, dev-gvisor).
        if yaml is not None:
            for rel_dep, expect_gvisor in (
                ("deploy/k8s/base/deployment.yaml", False),
                ("deploy/k8s/overlays/prod-ha/deployment-web-ha.yaml", True),
            ):
                docs = [
                    d
                    for d in yaml.safe_load_all((REPO_ROOT / rel_dep).read_text(encoding="utf-8"))
                    if isinstance(d, dict)
                ]
                dep = next(d for d in docs if d.get("kind") == "Deployment")
                pod_meta = dep["spec"]["template"]["metadata"]
                ps = dep["spec"]["template"]["spec"]

                # B5: VAP ovpt-pod-runtime-hardening (incl. initContainers)
                self.assertIs(ps.get("enableServiceLinks"), False, f"{rel_dep}: enableServiceLinks must be false")
                self.assertIs(ps.get("automountServiceAccountToken"), False, f"{rel_dep}: automountServiceAccountToken")
                self.assertIs(ps["securityContext"].get("runAsNonRoot"), True)
                self.assertEqual(ps["securityContext"]["seccompProfile"]["type"], "RuntimeDefault")
                for v in ps.get("volumes", []):
                    if "emptyDir" in v:
                        self.assertIn("sizeLimit", v["emptyDir"], f"{rel_dep}: emptyDir {v['name']} missing sizeLimit")
                    # B1: NO server TLS secret ever referenced as pod volume; ovtp-ca must be ConfigMap ca.crt only.
                    if "secret" in v:
                        sname = v["secret"].get("secretName", "")
                        self.assertNotIn("unleash-web-tls", sname, f"B1 violation in {rel_dep}: {sname}")
                        self.assertNotIn("unleash-web-demo-tls", sname, f"B1 violation in {rel_dep}: {sname}")
                    if v.get("name") == "ovtp-ca":
                        self.assertIn("configMap", v)
                        self.assertEqual(v["configMap"]["items"], [{"key": "ca.crt", "path": "ca.crt"}])
                for c in [*ps.get("initContainers", []), *ps.get("containers", [])]:
                    sc = c["securityContext"]
                    self.assertIs(sc.get("readOnlyRootFilesystem"), True, f"{rel_dep}/{c['name']}")
                    self.assertIs(sc.get("allowPrivilegeEscalation"), False, f"{rel_dep}/{c['name']}")
                    self.assertEqual(sc["capabilities"]["drop"], ["ALL"], f"{rel_dep}/{c['name']}")
                    self.assertIn(
                        "ephemeral-storage",
                        c["resources"]["limits"],
                        f"{rel_dep}/{c['name']} missing resources.limits.ephemeral-storage",
                    )

                # B4: gVisor on prod-ha, documented runc-exception annotation on base
                if expect_gvisor:
                    self.assertEqual(ps.get("runtimeClassName"), "gvisor", f"{rel_dep} must set runtimeClassName: gvisor")
                else:
                    self.assertEqual(
                        pod_meta.get("annotations", {}).get("ovpt.io/runtime-class-policy"),
                        "runc-exception",
                    )

            # B4: opt-in dev-gvisor overlay sets runtimeClassName: gvisor
            gvisor_patch = yaml.safe_load(
                (REPO_ROOT / "deploy" / "k8s" / "overlays" / "dev-gvisor" / "patch-gvisor.yaml").read_text(
                    encoding="utf-8"
                )
            )
            self.assertEqual(gvisor_patch["spec"]["template"]["spec"]["runtimeClassName"], "gvisor")


if __name__ == "__main__":
    unittest.main()
