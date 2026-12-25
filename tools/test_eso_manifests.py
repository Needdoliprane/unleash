#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Automated offline regression suite for OpenBao + External Secrets Operator (ESO) manifests.

Validates all 8 declarative Kustomize targets under `deploy/k8s/eso/{staging,cutover}/{dev,qa}/{cloud,airgap}`:
- YAML validity and SPDX headers (with stdlib fallback parser if PyYAML is absent)
- Zero ClusterRole / ClusterRoleBinding / ClusterSecretStore
- Exact SecretStore/openbao-unleash alignment (strict TLS caProvider, server URL, namespace-scoped auth)
- Strict DEV != QA isolation and Cloud != Airgap isolation
- Sacred Airgap invariant ARB-2 (zero cloud LLM provider secrets/keys in airgap; local-llm mTLS Airgap-only)
- Cutover Phase 2 hot-reload Deployment patch isolation (unleash-web OIDC vs unleashd DAM/local-llm)
- Zero insecureSkipVerify, zero raw secrets, zero personal paths
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path
from typing import Any

try:
    import yaml  # type: ignore[import-untyped]
except ImportError:  # pragma: no cover - stdlib fallback below
    yaml = None  # type: ignore[assignment]

REPO_ROOT = Path(__file__).resolve().parent.parent
ESO_ROOT = REPO_ROOT / "deploy" / "k8s" / "eso"
OVERLAYS_ROOT = REPO_ROOT / "deploy" / "k8s" / "overlays"
BASE_ROOT = REPO_ROOT / "deploy" / "k8s" / "base"

STAGES = ("staging", "cutover")
ENVS = ("dev", "qa")
STACKS = ("cloud", "airgap")

EXPECTED_SERVER = "https://openbao.ovtp-secrets.svc.cluster.local:8200"
EXPECTED_CAPROVIDER = {
    "type": "ConfigMap",
    "name": "ovtp-identity-config",
    "key": "ca.crt",
}

FORBIDDEN_CLUSTER_KINDS = {
    "ClusterRole",
    "ClusterRoleBinding",
    "ClusterSecretStore",
}

ARB2_FORBIDDEN_TOKENS = (
    "llm-providers",
    "openai_api_key",
    "anthropic_api_key",
    "openrouter_api_key",
)

PERSONAL_PATH_PATTERNS = (
    re.compile(r"/Volumes/" + r"personal_folder"),
    re.compile(r"/Volumes/" + r"Home/"),
    re.compile(r"/" + r"Users/[A-Za-z0-9._-]+"),
)

RAW_SECRET_PATTERNS = (
    re.compile(r"sk-proj-[A-Za-z0-9_-]{12,}"),
    re.compile(r"sk-ant-[A-Za-z0-9_-]{12,}"),
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----"),
    re.compile(r"\bhvs\.[A-Za-z0-9_-]{12,}"),
)


def _parse_scalar(raw: str) -> Any:
    val = raw.strip()
    if not val or val in {"~", "null", "Null", "NULL"}:
        return None
    if val in {"true", "True", "TRUE"}:
        return True
    if val in {"false", "False", "FALSE"}:
        return False
    if (val.startswith('"') and val.endswith('"')) or (val.startswith("'") and val.endswith("'")):
        return val[1:-1]
    if re.fullmatch(r"-?[0-9]+", val):
        return int(val)
    return val


def _strip_comment(line: str) -> str:
    in_single = False
    in_double = False
    for idx, ch in enumerate(line):
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        elif ch == "#" and not in_single and not in_double:
            if idx == 0 or line[idx - 1].isspace():
                return line[:idx]
    return line


def _consume_block_scalar(
    lines: list[tuple[int, str]], idx: int, parent_indent: int
) -> tuple[str, int]:
    collected: list[str] = []
    block_indent: int | None = None
    while idx < len(lines):
        li, lt = lines[idx]
        if li <= parent_indent:
            break
        if block_indent is None:
            block_indent = li
        pad = " " * max(0, li - block_indent)
        collected.append(pad + lt)
        idx += 1
    return "\n".join(collected), idx


def _fallback_parse_block(lines: list[tuple[int, str]], idx: int, indent: int) -> tuple[Any, int]:
    if idx >= len(lines):
        return None, idx
    cur_indent, cur_text = lines[idx]
    if cur_indent < indent:
        return None, idx
    if cur_text.startswith("- ") or cur_text == "-":
        items: list[Any] = []
        while idx < len(lines):
            li, lt = lines[idx]
            if li != cur_indent or not (lt.startswith("- ") or lt == "-"):
                break
            after = lt[2:].strip() if lt.startswith("- ") else ""
            idx += 1
            if not after:
                val, idx = _fallback_parse_block(lines, idx, cur_indent + 1)
                items.append(val)
            elif after in {"|", "|-", ">", ">-"}:
                val, idx = _consume_block_scalar(lines, idx, cur_indent)
                items.append(val)
            elif ":" in after and not (after.startswith('"') or after.startswith("'")):
                key, _, rest = after.partition(":")
                key = key.strip()
                rest = rest.strip()
                item_dict: dict[str, Any] = {}
                if rest in {"|", "|-", ">", ">-"}:
                    val, idx = _consume_block_scalar(lines, idx, cur_indent + 1)
                    item_dict[key] = val
                elif rest:
                    item_dict[key] = _parse_scalar(rest)
                else:
                    val, idx = _fallback_parse_block(lines, idx, cur_indent + 3)
                    item_dict[key] = val
                while idx < len(lines) and lines[idx][0] > cur_indent:
                    sub_indent = lines[idx][0]
                    sub_obj, idx = _fallback_parse_block(lines, idx, sub_indent)
                    if isinstance(sub_obj, dict):
                        item_dict.update(sub_obj)
                    else:
                        break
                items.append(item_dict)
            else:
                items.append(_parse_scalar(after))
        return items, idx

    mapping: dict[str, Any] = {}
    while idx < len(lines):
        li, lt = lines[idx]
        if li < cur_indent or lt.startswith("- ") or lt == "-":
            break
        if li > cur_indent:
            break
        key, sep, rest = lt.partition(":")
        if not sep:
            raise ValueError(f"Invalid YAML line: {lt!r}")
        key = key.strip()
        rest = rest.strip()
        idx += 1
        if rest in {"|", "|-", ">", ">-"}:
            val, idx = _consume_block_scalar(lines, idx, cur_indent)
            mapping[key] = val
        elif rest:
            mapping[key] = _parse_scalar(rest)
        else:
            val, idx = _fallback_parse_block(lines, idx, cur_indent + 1)
            mapping[key] = val
    return mapping, idx


def _fallback_safe_load_all(text: str) -> list[dict[str, Any]]:
    docs: list[dict[str, Any]] = []
    chunks = re.split(r"(?m)^---\s*$", text)
    for chunk in chunks:
        cleaned: list[tuple[int, str]] = []
        for raw_line in chunk.splitlines():
            stripped = _strip_comment(raw_line).rstrip()
            if not stripped.strip():
                continue
            indent = len(stripped) - len(stripped.lstrip(" "))
            cleaned.append((indent, stripped.lstrip(" ")))
        if not cleaned:
            continue
        parsed, _ = _fallback_parse_block(cleaned, 0, cleaned[0][0])
        if isinstance(parsed, dict):
            docs.append(parsed)
    return docs


def load_yaml_docs(path: Path) -> list[dict[str, Any]]:
    text = path.read_text(encoding="utf-8")
    if yaml is not None:
        return [d for d in yaml.safe_load_all(text) if d is not None]
    return _fallback_safe_load_all(text)


def _container_by_name(deployment: dict[str, Any], name: str) -> dict[str, Any]:
    containers = deployment["spec"]["template"]["spec"].get("containers", [])
    matches = [c for c in containers if c.get("name") == name]
    if len(matches) != 1:
        raise AssertionError(f"Expected exactly 1 container named {name!r}, found {len(matches)}")
    return matches[0]


def _env_map(container: dict[str, Any]) -> dict[str, Any]:
    return {e["name"]: e.get("value") for e in container.get("env", [])}


class EsoManifestsTests(unittest.TestCase):
    def test_all_eight_combinations_exist_with_spdx_and_valid_yaml(self) -> None:
        for stage in STAGES:
            for env in ENVS:
                for stack in STACKS:
                    bundle = ESO_ROOT / stage / env / stack
                    self.assertTrue(bundle.is_dir(), f"Missing ESO directory: {bundle}")
                    required = ["kustomization.yaml", "secretstore.yaml", "externalsecrets.yaml"]
                    if stage == "cutover":
                        required.append("patch-deployment-hot-reload.yaml")
                    for fname in required:
                        fpath = bundle / fname
                        self.assertTrue(fpath.is_file(), f"Missing manifest: {fpath}")
                        text = fpath.read_text(encoding="utf-8")
                        self.assertIn(
                            "SPDX-License-Identifier: Apache-2.0",
                            "\n".join(text.splitlines()[:3]),
                            f"Missing SPDX header in {fpath.relative_to(REPO_ROOT)}",
                        )
                        docs = load_yaml_docs(fpath)
                        self.assertTrue(docs, f"Empty YAML in {fpath.relative_to(REPO_ROOT)}")

                    opt_in = bundle / "externalsecret-llm-providers.yaml"
                    if stage == "cutover" and stack == "cloud":
                        self.assertTrue(opt_in.is_file(), f"Missing Cloud opt-in manifest: {opt_in}")
                        self.assertTrue(load_yaml_docs(opt_in))
                    else:
                        self.assertFalse(
                            opt_in.exists(),
                            f"Forbidden llm-providers manifest outside cutover/cloud: {opt_in}",
                        )

    def test_fallback_parser_matches_pyyaml_when_available(self) -> None:
        if yaml is None:
            return
        for yaml_file in sorted(ESO_ROOT.rglob("*.yaml")):
            text = yaml_file.read_text(encoding="utf-8")
            pyyaml_docs = [d for d in yaml.safe_load_all(text) if d is not None]
            fallback_docs = _fallback_safe_load_all(text)
            self.assertEqual(
                fallback_docs,
                pyyaml_docs,
                f"Fallback parser diverged from PyYAML on {yaml_file.relative_to(REPO_ROOT)}",
            )

    def test_zero_cluster_scoped_rbac_or_secretstore(self) -> None:
        all_yamls = sorted(ESO_ROOT.rglob("*.yaml"))
        self.assertGreaterEqual(len(all_yamls), 30)
        for path in all_yamls:
            docs = load_yaml_docs(path)
            for doc in docs:
                kind = doc.get("kind")
                self.assertNotIn(
                    kind,
                    FORBIDDEN_CLUSTER_KINDS,
                    f"Forbidden cluster-scoped kind {kind!r} in {path.relative_to(REPO_ROOT)}",
                )
            text = path.read_text(encoding="utf-8")
            for forbidden in FORBIDDEN_CLUSTER_KINDS:
                self.assertIsNone(
                    re.search(rf"(?m)^\s*kind:\s*{forbidden}\b", text),
                    f"Forbidden kind {forbidden} declared in {path.relative_to(REPO_ROOT)}",
                )

    def test_secretstore_alignment_and_strict_tls(self) -> None:
        for stage in STAGES:
            expected_stage_label = (
                "phase1-staging-mirror" if stage == "staging" else "phase2-cutover"
            )
            for env in ENVS:
                for stack in STACKS:
                    expected_ns = "unleash" if stack == "cloud" else "unleash-airgap"
                    expected_role = f"eso-unleash-{stack}"
                    ss_path = ESO_ROOT / stage / env / stack / "secretstore.yaml"
                    docs = load_yaml_docs(ss_path)
                    self.assertEqual(len(docs), 1, f"Expected 1 SecretStore in {ss_path}")
                    ss = docs[0]
                    self.assertEqual(ss["apiVersion"], "external-secrets.io/v1")
                    self.assertEqual(ss["kind"], "SecretStore")
                    self.assertEqual(ss["metadata"]["name"], "openbao-unleash")
                    self.assertEqual(ss["metadata"]["namespace"], expected_ns)
                    labels = ss["metadata"]["labels"]
                    self.assertEqual(labels["app.kubernetes.io/part-of"], "unleash")
                    self.assertEqual(labels["ovtp.io/openbao-wave"], "v2")
                    self.assertEqual(labels["ovtp.io/openbao-stage"], expected_stage_label)

                    vault = ss["spec"]["provider"]["vault"]
                    self.assertEqual(vault["server"], EXPECTED_SERVER)
                    self.assertEqual(vault["path"], "secret")
                    self.assertEqual(vault["version"], "v2")
                    self.assertEqual(vault["caProvider"], EXPECTED_CAPROVIDER)
                    self.assertNotIn("insecureSkipVerify", vault)

                    k8s_auth = vault["auth"]["kubernetes"]
                    self.assertEqual(k8s_auth["mountPath"], "kubernetes")
                    self.assertEqual(k8s_auth["role"], expected_role)
                    self.assertEqual(k8s_auth["serviceAccountRef"], {"name": "eso-unleash-auth"})

    def test_strict_dev_vs_qa_and_cloud_vs_airgap_isolation(self) -> None:
        keys_by_env: dict[str, set[str]] = {"dev": set(), "qa": set()}
        keys_by_stack: dict[str, set[str]] = {"cloud": set(), "airgap": set()}

        for stage in STAGES:
            expected_stage_label = (
                "phase1-staging-mirror" if stage == "staging" else "phase2-cutover"
            )
            expected_refresh = "15s" if stage == "staging" else "30s"
            expected_creation = "Owner" if stage == "staging" else "Merge"

            for env in ENVS:
                other_env = "qa" if env == "dev" else "dev"
                for stack in STACKS:
                    other_stack = "airgap" if stack == "cloud" else "cloud"
                    expected_ns = "unleash" if stack == "cloud" else "unleash-airgap"
                    bundle = ESO_ROOT / stage / env / stack

                    kust = load_yaml_docs(bundle / "kustomization.yaml")[0]
                    self.assertEqual(kust.get("namespace"), expected_ns)
                    resources = kust.get("resources", [])
                    if stage == "cutover":
                        expected_overlay = (
                            f"../../../../overlays/{env}"
                            if stack == "cloud"
                            else f"../../../../overlays/homelab-{env}-airgap"
                        )
                        self.assertIn(expected_overlay, resources)
                        for res in resources:
                            self.assertNotIn(f"/{other_env}", res)
                            self.assertNotIn(f"-{other_env}-", res)

                    es_docs = load_yaml_docs(bundle / "externalsecrets.yaml")
                    names = {d["metadata"]["name"] for d in es_docs}
                    if stack == "cloud":
                        expected_names = (
                            {
                                "ovtp-identity-oidc-secret-eso-staging",
                                "unleash-dam-bridge-eso-staging",
                            }
                            if stage == "staging"
                            else {
                                "ovtp-identity-oidc-secret",
                                "unleash-dam-bridge",
                            }
                        )
                    else:
                        expected_names = (
                            {
                                "ovtp-identity-oidc-secret-eso-staging",
                                "unleash-dam-bridge-eso-staging",
                                "ovtp-local-llm-client-tls-eso-staging",
                            }
                            if stage == "staging"
                            else {
                                "ovtp-identity-oidc-secret",
                                "unleash-dam-bridge",
                                "ovtp-local-llm-client-tls",
                            }
                        )
                    self.assertEqual(names, expected_names, f"Unexpected ExternalSecrets in {bundle}")

                    for es in es_docs:
                        self.assertEqual(es["apiVersion"], "external-secrets.io/v1")
                        self.assertEqual(es["kind"], "ExternalSecret")
                        self.assertEqual(es["metadata"]["namespace"], expected_ns)
                        self.assertEqual(
                            es["metadata"]["labels"]["ovtp.io/openbao-stage"], expected_stage_label
                        )
                        self.assertEqual(es["metadata"]["labels"]["ovtp.io/openbao-wave"], "v2")
                        spec = es["spec"]
                        self.assertEqual(spec["refreshInterval"], expected_refresh)
                        self.assertEqual(
                            spec["secretStoreRef"],
                            {"kind": "SecretStore", "name": "openbao-unleash"},
                        )
                        target = spec["target"]
                        self.assertEqual(target["name"], es["metadata"]["name"])
                        self.assertEqual(target["creationPolicy"], expected_creation)
                        self.assertEqual(target["deletionPolicy"], "Retain")

                        extracts = spec["dataFrom"]
                        self.assertEqual(len(extracts), 1)
                        kv_key = extracts[0]["extract"]["key"]
                        self.assertTrue(
                            kv_key.startswith(f"ovpt/{env}/unleash/{stack}/"),
                            f"Unexpected KV key {kv_key!r} in {bundle}",
                        )
                        self.assertNotIn(f"ovpt/{other_env}/", kv_key)
                        self.assertNotIn(f"/{other_stack}/", kv_key)
                        keys_by_env[env].add(kv_key)
                        keys_by_stack[stack].add(kv_key)

                    if stage == "cutover" and stack == "cloud":
                        opt_doc = load_yaml_docs(bundle / "externalsecret-llm-providers.yaml")[0]
                        self.assertEqual(opt_doc["metadata"]["name"], "unleash-llm-providers")
                        self.assertEqual(opt_doc["metadata"]["namespace"], "unleash")
                        self.assertEqual(opt_doc["spec"]["target"]["name"], "unleash-llm-providers")
                        self.assertEqual(opt_doc["spec"]["target"]["creationPolicy"], "Owner")
                        self.assertEqual(opt_doc["spec"]["target"]["deletionPolicy"], "Retain")
                        opt_key = opt_doc["spec"]["dataFrom"][0]["extract"]["key"]
                        self.assertEqual(opt_key, f"ovpt/{env}/unleash/cloud/llm-providers")

        self.assertTrue(keys_by_env["dev"].isdisjoint(keys_by_env["qa"]))
        self.assertTrue(keys_by_stack["cloud"].isdisjoint(keys_by_stack["airgap"]))

    def test_airgap_arb2_invariant_and_local_llm_exclusivity(self) -> None:
        airgap_files: list[Path] = []
        for stage in STAGES:
            for env in ENVS:
                airgap_files.extend(sorted((ESO_ROOT / stage / env / "airgap").rglob("*")))
        for env in ENVS:
            airgap_files.extend(
                sorted((OVERLAYS_ROOT / f"homelab-{env}-airgap").rglob("*"))
            )
        airgap_files = [p for p in airgap_files if p.is_file()]
        self.assertGreaterEqual(len(airgap_files), 20)

        for path in airgap_files:
            lower_text = path.read_text(encoding="utf-8").lower()
            for token in ARB2_FORBIDDEN_TOKENS:
                self.assertNotIn(
                    token,
                    lower_text,
                    f"ARB-2 violation: forbidden token {token!r} found in airgap file {path.relative_to(REPO_ROOT)}",
                )

        # local-llm mTLS secret MUST appear ONLY in airgap, NEVER in cloud.
        for stage in STAGES:
            for env in ENVS:
                cloud_dir = ESO_ROOT / stage / env / "cloud"
                for path in sorted(cloud_dir.rglob("*.yaml")):
                    text = path.read_text(encoding="utf-8")
                    self.assertNotIn(
                        "ovtp-local-llm-client-tls",
                        text,
                        f"Airgap-only secret leaked into cloud manifest {path.relative_to(REPO_ROOT)}",
                    )
                    self.assertNotIn(
                        "local-llm-tls",
                        text,
                        f"Airgap-only KV/volume reference leaked into cloud manifest {path.relative_to(REPO_ROOT)}",
                    )
                airgap_es = (ESO_ROOT / stage / env / "airgap" / "externalsecrets.yaml").read_text(
                    encoding="utf-8"
                )
                self.assertIn("ovtp-local-llm-client-tls", airgap_es)
                self.assertIn(f"ovpt/{env}/unleash/airgap/local-llm-tls", airgap_es)

    def test_cutover_hot_reload_patch_isolation_and_pod_security(self) -> None:
        for env in ENVS:
            for stack in STACKS:
                expected_ns = "unleash" if stack == "cloud" else "unleash-airgap"
                patch_path = ESO_ROOT / "cutover" / env / stack / "patch-deployment-hot-reload.yaml"
                docs = load_yaml_docs(patch_path)
                self.assertEqual(len(docs), 1)
                dep = docs[0]
                self.assertEqual(dep["kind"], "Deployment")
                self.assertEqual(dep["metadata"]["name"], "unleash")
                self.assertEqual(dep["metadata"]["namespace"], expected_ns)

                pod_spec = dep["spec"]["template"]["spec"]
                self.assertIs(pod_spec.get("automountServiceAccountToken"), False)

                deleted_inits = {
                    c["name"]
                    for c in pod_spec.get("initContainers", [])
                    if c.get("$patch") == "delete"
                }
                self.assertIn("init-unleash-web-secrets", deleted_inits)
                self.assertIn("init-unleashd-dam-bridge", deleted_inits)
                if stack == "airgap":
                    self.assertIn("init-unleashd-llm-tls", deleted_inits)

                web = _container_by_name(dep, "unleash-web")
                daemon = _container_by_name(dep, "unleashd")

                # unleash-web mounts OIDC secret directly + OIDC_CLIENT_SECRET_FILE, NEVER DAM/LLM TLS.
                web_env = _env_map(web)
                self.assertEqual(
                    web_env.get("OIDC_CLIENT_SECRET_FILE"),
                    "/run/secrets/oidc/OIDC_CLIENT_SECRET",
                )
                web_mounts = [m for m in web.get("volumeMounts", []) if m.get("$patch") != "delete"]
                web_mount_by_path = {m["mountPath"]: m for m in web_mounts}
                self.assertIn("/run/secrets/oidc", web_mount_by_path)
                self.assertEqual(web_mount_by_path["/run/secrets/oidc"]["name"], "oidc-secret-src")
                self.assertIs(web_mount_by_path["/run/secrets/oidc"].get("readOnly"), True)
                self.assertNotIn("subPath", web_mount_by_path["/run/secrets/oidc"])
                for m in web_mounts:
                    self.assertNotIn("dam-bridge", m["name"])
                    self.assertNotIn("dam-bridge", m["mountPath"])
                    self.assertNotIn("llm-tls", m["name"])
                    self.assertNotIn("llm-tls", m["mountPath"])

                # unleashd mounts DAM bridge (and local-llm TLS in airgap) directly, NEVER OIDC.
                daemon_env = _env_map(daemon)
                self.assertNotIn("OIDC_CLIENT_SECRET_FILE", daemon_env)
                daemon_mounts = [
                    m for m in daemon.get("volumeMounts", []) if m.get("$patch") != "delete"
                ]
                daemon_mount_by_path = {m["mountPath"]: m for m in daemon_mounts}
                self.assertIn("/run/unleashd/dam-bridge", daemon_mount_by_path)
                self.assertEqual(
                    daemon_mount_by_path["/run/unleashd/dam-bridge"]["name"], "dam-bridge-src"
                )
                self.assertIs(daemon_mount_by_path["/run/unleashd/dam-bridge"].get("readOnly"), True)
                self.assertNotIn("subPath", daemon_mount_by_path["/run/unleashd/dam-bridge"])
                if stack == "airgap":
                    self.assertIn("/run/unleashd/llm-tls", daemon_mount_by_path)
                    self.assertEqual(
                        daemon_mount_by_path["/run/unleashd/llm-tls"]["name"], "local-llm-tls-src"
                    )
                    self.assertIs(
                        daemon_mount_by_path["/run/unleashd/llm-tls"].get("readOnly"), True
                    )
                    self.assertNotIn("subPath", daemon_mount_by_path["/run/unleashd/llm-tls"])
                else:
                    self.assertNotIn("/run/unleashd/llm-tls", daemon_mount_by_path)
                for m in daemon_mounts:
                    self.assertNotIn("oidc", m["name"])
                    self.assertNotIn("oidc", m["mountPath"])

                # Secret volumes use defaultMode 288 (0440) and delete stale RAM copies.
                vols = {v["name"]: v for v in pod_spec.get("volumes", [])}
                self.assertEqual(vols["unleash-web-secret-ram"].get("$patch"), "delete")
                self.assertEqual(vols["unleashd-dam-bridge-ram"].get("$patch"), "delete")
                self.assertEqual(
                    vols["oidc-secret-src"]["secret"]["secretName"],
                    "ovtp-identity-oidc-secret",
                )
                self.assertEqual(vols["oidc-secret-src"]["secret"]["defaultMode"], 288)
                self.assertEqual(
                    vols["dam-bridge-src"]["secret"]["secretName"],
                    "unleash-dam-bridge",
                )
                self.assertEqual(vols["dam-bridge-src"]["secret"]["defaultMode"], 288)
                if stack == "airgap":
                    self.assertEqual(vols["unleashd-llm-tls-ram"].get("$patch"), "delete")
                    self.assertEqual(
                        vols["local-llm-tls-src"]["secret"]["secretName"],
                        "ovtp-local-llm-client-tls",
                    )
                    self.assertEqual(vols["local-llm-tls-src"]["secret"]["defaultMode"], 288)
                else:
                    self.assertNotIn("local-llm-tls-src", vols)

        # Base PodSecurity restricted + SA automount + QA immutable digests remain intact.
        base_dep = load_yaml_docs(BASE_ROOT / "deployment.yaml")[0]
        base_sa = load_yaml_docs(BASE_ROOT / "serviceaccount.yaml")[0]
        self.assertIs(base_sa.get("automountServiceAccountToken"), False)
        base_pod_spec = base_dep["spec"]["template"]["spec"]
        self.assertIs(base_pod_spec.get("automountServiceAccountToken"), False)
        self.assertIs(base_pod_spec["securityContext"].get("runAsNonRoot"), True)
        self.assertEqual(base_pod_spec["securityContext"]["seccompProfile"]["type"], "RuntimeDefault")
        for c in base_pod_spec["containers"]:
            sc = c["securityContext"]
            self.assertIs(sc.get("allowPrivilegeEscalation"), False)
            self.assertIs(sc.get("readOnlyRootFilesystem"), True)
            self.assertEqual(sc["capabilities"]["drop"], ["ALL"])

        for qa_overlay in ("qa", "homelab-qa-airgap"):
            kust = load_yaml_docs(OVERLAYS_ROOT / qa_overlay / "kustomization.yaml")[0]
            imgs = kust.get("images", [])
            self.assertTrue(imgs, f"QA overlay {qa_overlay} must pin immutable image digest")
            for img in imgs:
                self.assertEqual(img.get("newName"), "docker.io/dolicorp/unleash")
                self.assertRegex(img.get("digest", ""), r"^sha256:[0-9a-f]{64}$")

    def test_no_insecure_tls_raw_secrets_or_personal_paths(self) -> None:
        yaml_files = sorted(ESO_ROOT.rglob("*.yaml"))
        for path in yaml_files:
            text = path.read_text(encoding="utf-8")
            rel = path.relative_to(REPO_ROOT)
            self.assertNotIn(
                "insecureSkipVerify",
                text,
                f"Forbidden insecureSkipVerify in {rel}",
            )
            self.assertNotIn(
                "insecure-skip-tls-verify",
                text,
                f"Forbidden insecure-skip-tls-verify in {rel}",
            )

        files_to_scan = [*yaml_files, REPO_ROOT / "deploy" / "k8s" / "README.md"]
        for path in files_to_scan:
            text = path.read_text(encoding="utf-8")
            rel = path.relative_to(REPO_ROOT)
            for pat in PERSONAL_PATH_PATTERNS:
                self.assertIsNone(
                    pat.search(text),
                    f"Personal path pattern {pat.pattern!r} found in {rel}",
                )
            for pat in RAW_SECRET_PATTERNS:
                self.assertIsNone(
                    pat.search(text),
                    f"Raw secret pattern {pat.pattern!r} found in {rel}",
                )


if __name__ == "__main__":
    unittest.main()
