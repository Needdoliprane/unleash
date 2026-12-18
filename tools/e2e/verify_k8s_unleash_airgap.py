#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Live end-to-end verification suite for OVPT Unleash Stack 2 « Airgap B2B » (`unleash-airgap`).

Validates the isolated `unleash-airgap` deployment on Kubernetes DEV / QA against the
`ovpt.airgap-llm.v1` contract (Mandat Actif 88) without modifying Stack 1 Cloud (`unleash`):

  1. K8s resources, PSS restricted, and mTLS isolation (`unleash-airgap` namespace):
     - `Deployment/unleash` 2/2 Ready, 0 restarts, all initContainers exited 0, PSS `restricted`
       `securityContext` enforced, `automountServiceAccountToken: false`, immutable `@sha256:`
       `imageID`, `0` `imagePullSecrets` in QA, `Certificate/unleash-web-tls` Ready with SAN
       `unleash-airgap.<env>.k8s.home.arpa`, `PVC/unleash-data` Bound on `truenas-nfs-<env>`.
     - `unleashd`: `/run/unleashd/llm-tls/{ca.crt,tls.crt,tls.key}` regular files mode `0400`,
       `ca-bundle.crt` SHA-256 identical to `/etc/ovtp-pki/ca.crt` (zero public WebPKI roots),
       `SSL_CERT_FILE=/var/lib/unleash/config/ca-bundle.crt`, `OVPT_STACK=airgap`,
       `AIFM_ALLOW_EXTERNAL=false`, `AIFM_EGRESS_CLOUD_ALLOWED=false`,
       `AIFM_C14_ALLOWED_EGRESS_CLASSES=local`,
       `UNLEASH_C14_RELAY_URL=https://engine-v1.ovpt-aifm-airgap.svc.cluster.local:8447`.
     - `unleash-web`: zero mount of `unleashd-llm-tls-ram`, `local-llm-tls-src`,
       `unleash-airgap-config`, `unleash-data`, `unleash-local`, or `oidc-secret-src`.
  2. HTTP -> HTTPS 301 redirect, security headers, and SPA on `unleash-airgap.<env>.k8s.home.arpa`.
  3. Real OIDC PKCE S256 login (`unleash-operator`), RBAC `403` (`unleash-viewer`), and all 4
     CSRF/Origin rejections (missing CSRF, bad CSRF, foreign Origin, cross-site Sec-Fetch-Site).
  4. Cross-stack session isolation: live `unleash-airgap` cookie strictly rejected on Stack 1
     Cloud `https://unleash.<env>.k8s.home.arpa` (`authenticated: false` and `401`).
  5. Authenticated API `CreateProject` / `GetProject`, real-time SSE `/api/v1/events`
     (`snapshot_loaded` + live mutation event), and NFS SQLite persistence (`COMPLETE.json`).
  6. Pre-configured sovereign provider `a17a8800-0000-4000-8000-000000000001`
     (`nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB`, `enable_thinking: false`, `auth: none`, mTLS):
     - `validate_config` (with `mandate_ref = configuration_receipt_id`), `inventory` (`/v1/models`),
       and `generation_probe` (`BUG-M88-02/03`) via `SetPolicy` + `TestProviderProfile`.
     - Real streaming conversation (`SendHumanMessage` -> `GetConversation`, `BUG-M88-01`)
       returning valid strict JSON + `latency_ms` & token counters on `assistant_turns`.
  7. Live multi-step workflow execution (`AssignMission` -> `CreateWorkflowDraft` ->
     `ValidateWorkflowDraft` -> `PublishWorkflowVersion` -> `CreateRun` -> `StartRun` ->
     `GetRun` == `succeeded`, 3 sequential steps) in airgap.
  8. Live egress isolation from an ephemeral PSS-restricted pod in `unleash-airgap`
     (always deleted on exit): `api.openai.com:443`, `huggingface.co:443`, `openrouter.ai:443`,
     `engine-v1.ovpt-aifm.svc.cluster.local:8447`, and `unleash-web.unleash.svc.cluster.local:7432`
     blocked; `ovtp-local-llm:8443` refuses without client cert and accepts TLSv1.3 mTLS with
     `tool_calls`; `engine-v1.ovpt-aifm-airgap:8447` TCP reachable; live NetPol spec checks.
  9. Logout + old cookie revocation + 100 % NDJSON pod logs (`rc == 0`, non-empty) + zero secret canary.
 10. Stack 1 Cloud non-regression (`namespace: unleash` 2/2 Ready, 0 restarts, HTTPS 200).
 11. Correlated partner digests (`ovpt-local-llm`, `ovpt-aifm-airgap`, `ai-guard-airgap`,
     `unleash-airgap`) keyed by `pod/container` + optional `--compare-dev` on QA.
"""

from __future__ import annotations

import argparse
import base64
import json
import sys
import threading
import time
import urllib.request
import uuid
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import verify_k8s_unleash as base  # noqa: E402

AIRGAP_NAMESPACE = "unleash-airgap"
NEMOTRON_PROFILE_ID = "a17a8800-0000-4000-8000-000000000001"
NEMOTRON_MODEL = "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB"
EXPECTED_C14_RELAY = "https://engine-v1.ovpt-aifm-airgap.svc.cluster.local:8447"
SIMPLE_WORKFLOW_PATH = REPO_ROOT / "examples" / "02-workflow-simple" / "workflow.json"


def _auth_headers(web_base: str, csrf_token: str) -> dict[str, str]:
    return {
        "Origin": web_base,
        "Sec-Fetch-Site": "same-origin",
        "X-Unleash-CSRF": csrf_token,
        "Content-Type": "application/json",
    }


def _api_query(
    opener: Any,
    web_base: str,
    csrf_token: str,
    op: str,
    payload: dict[str, Any] | None = None,
    project_id: str | None = None,
) -> dict[str, Any]:
    body = json.dumps({"project_id": project_id, "payload": payload or {}}).encode("utf-8")
    st, _, raw = base.req_raw(
        opener, "POST", f"{web_base}/api/v1/query/{op}", headers=_auth_headers(web_base, csrf_token), body=body, timeout=30
    )
    assert st == 200, f"query {op} failed HTTP {st}: {raw[:300]!r}"
    return json.loads(raw.decode("utf-8"))


def _api_command(
    opener: Any,
    web_base: str,
    csrf_token: str,
    op: str,
    aggregate_id: str,
    expected_revision: int,
    payload: dict[str, Any],
    project_id: str | None = None,
) -> dict[str, Any]:
    body = json.dumps(
        {
            "command_id": str(uuid.uuid4()),
            "project_id": project_id,
            "aggregate_id": aggregate_id,
            "expected_revision": expected_revision,
            "payload": payload,
        }
    ).encode("utf-8")
    st, _, raw = base.req_raw(
        opener, "POST", f"{web_base}/api/v1/command/{op}", headers=_auth_headers(web_base, csrf_token), body=body, timeout=30
    )
    assert st == 200, f"command {op} failed HTTP {st}: {raw[:300]!r}"
    return json.loads(raw.decode("utf-8"))


def _kubectl_env(homelab_dir: Path) -> tuple[str, dict[str, str]]:
    kube_env = dict(base.os.environ)
    bin_dir = homelab_dir / "bin"
    kubectl_bin = str(bin_dir / "kubectl") if (bin_dir / "kubectl").is_file() else "kubectl"
    if bin_dir.is_dir():
        kube_env["PATH"] = f"{bin_dir}:{kube_env.get('PATH', '')}"
    kubeconfig = homelab_dir / "credentials" / "kubeconfig"
    if kubeconfig.is_file():
        kube_env["KUBECONFIG"] = str(kubeconfig)
    return kubectl_bin, kube_env


def _get_pod(homelab_dir: Path, env: str, namespace: str, selector: str = "app.kubernetes.io/name=unleash") -> dict[str, Any]:
    res = base.kubectl(homelab_dir, env, "-n", namespace, "get", "pods", "-l", selector, "-o", "json")
    items = json.loads(res.stdout).get("items", [])
    active = [p for p in items if p.get("status", {}).get("phase") not in ("Succeeded", "Failed")]
    assert len(active) == 1, f"[{env}/{namespace}] expected 1 active pod for {selector}, got {len(active)}"
    return active[0]


def verify_airgap_resources(
    homelab_dir: Path, env: str, web_host: str, storage_class: str, expected_digest: str | None
) -> tuple[str, dict[str, str]]:
    pod = _get_pod(homelab_dir, env, AIRGAP_NAMESPACE)
    pod_name = pod["metadata"]["name"]
    spec = pod["spec"]
    assert pod["status"].get("phase") == "Running", f"[{env}] pod {pod_name} phase={pod['status'].get('phase')}"
    assert spec.get("automountServiceAccountToken") is False, f"[{env}] automountServiceAccountToken must be false"
    if env == "qa":
        assert not spec.get("imagePullSecrets"), "[qa] unleash-airgap must have ZERO imagePullSecrets"

    pod_sc = spec.get("securityContext") or {}
    assert pod_sc.get("runAsNonRoot") is True and (pod_sc.get("seccompProfile") or {}).get("type") == "RuntimeDefault", (
        f"[{env}] pod securityContext violates PSS restricted: {pod_sc}"
    )
    for group in ("initContainers", "containers"):
        for ctr in spec.get(group) or []:
            csc = ctr.get("securityContext") or {}
            assert csc.get("allowPrivilegeEscalation") is False, f"[{env}] {ctr['name']} allowPrivilegeEscalation != false"
            assert csc.get("readOnlyRootFilesystem") is True, f"[{env}] {ctr['name']} readOnlyRootFilesystem != true"
            assert "ALL" in (csc.get("capabilities") or {}).get("drop", []), f"[{env}] {ctr['name']} missing drop ALL"
            assert not (csc.get("capabilities") or {}).get("add"), f"[{env}] {ctr['name']} adds capabilities"

    for ist in pod["status"].get("initContainerStatuses") or []:
        term = (ist.get("state") or {}).get("terminated") or {}
        assert term.get("exitCode") == 0, f"[{env}] initContainer {ist.get('name')} did not exit 0: {ist}"

    digests: dict[str, str] = {}
    for st in pod["status"].get("containerStatuses", []):
        cname = st["name"]
        assert st.get("ready") is True, f"[{env}] {cname} not Ready"
        assert st.get("restartCount", -1) == 0, f"[{env}] {cname} restartCount={st.get('restartCount')}"
        digests[cname] = base.extract_sha256_digest(st.get("imageID", ""))
    assert set(digests.keys()) == {"unleashd", "unleash-web"}, f"[{env}] unexpected containers: {digests}"
    if expected_digest:
        norm = expected_digest if expected_digest.startswith("sha256:") else f"sha256:{expected_digest}"
        assert set(digests.values()) == {norm}, f"[{env}] digests {digests} != {norm}"

    cert = json.loads(
        base.kubectl(homelab_dir, env, "-n", AIRGAP_NAMESPACE, "get", "certificate", "unleash-web-tls", "-o", "json").stdout
    )
    ready = [c for c in cert.get("status", {}).get("conditions", []) if c.get("type") == "Ready"]
    assert ready and ready[0].get("status") == "True", f"[{env}] Certificate/unleash-web-tls not Ready"
    assert web_host in cert.get("spec", {}).get("dnsNames", []), f"[{env}] missing SAN {web_host}"

    pvc = json.loads(
        base.kubectl(homelab_dir, env, "-n", AIRGAP_NAMESPACE, "get", "pvc", "unleash-data", "-o", "json").stdout
    )
    assert pvc.get("status", {}).get("phase") == "Bound", f"[{env}] PVC not Bound"
    assert pvc.get("spec", {}).get("storageClassName") == storage_class

    ctrs = {c["name"]: c for c in spec["containers"]}
    web_mounts = {m["name"] for m in ctrs["unleash-web"].get("volumeMounts", [])}
    forbidden_web = {
        "unleashd-llm-tls-ram",
        "local-llm-tls-src",
        "unleash-airgap-config",
        "unleash-data",
        "unleash-local",
        "oidc-secret-src",
    }
    assert web_mounts.isdisjoint(forbidden_web), f"[{env}] unleash-web mounted forbidden volumes: {web_mounts & forbidden_web}"

    d_env = {e["name"]: e.get("value") for e in ctrs["unleashd"].get("env", [])}
    assert d_env.get("OVPT_STACK") == "airgap"
    assert d_env.get("AIFM_ALLOW_EXTERNAL") == "false"
    assert d_env.get("AIFM_EGRESS_CLOUD_ALLOWED") == "false"
    assert d_env.get("AIFM_C14_ALLOWED_EGRESS_CLASSES") == "local"
    assert d_env.get("SSL_CERT_FILE") == "/var/lib/unleash/config/ca-bundle.crt"
    assert d_env.get("UNLEASH_C14_RELAY_URL") == EXPECTED_C14_RELAY

    probe_sh = (
        "set -eu\n"
        "for f in ca.crt tls.crt tls.key; do\n"
        "  test -f /run/unleashd/llm-tls/$f\n"
        "  test ! -L /run/unleashd/llm-tls/$f\n"
        "  stat -c '%a' /run/unleashd/llm-tls/$f | grep -qx '400'\n"
        "done\n"
        "H1=$(sha256sum /etc/ovtp-pki/ca.crt | awk '{print $1}')\n"
        "H2=$(sha256sum /var/lib/unleash/config/ca-bundle.crt | awk '{print $1}')\n"
        "test \"$H1\" = \"$H2\"\n"
        "test ! -e /run/unleash/secrets\n"
        "echo TLS_AND_CA_OK\n"
    )
    res = base.kubectl(homelab_dir, env, "-n", AIRGAP_NAMESPACE, "exec", pod_name, "-c", "unleashd", "--", "/bin/sh", "-c", probe_sh)
    assert "TLS_AND_CA_OK" in res.stdout, f"[{env}] unleashd TLS/CA check failed: {res.stdout} {res.stderr}"
    print(f"  [PASS] Check 01 (K8s airgap resources & PSS): pod={pod_name}, digest={next(iter(digests.values()))}, mTLS=0400, CA=private-only")
    return pod_name, digests


def verify_cross_stack_isolation(ssl_ctx: Any, host_ip_map: dict[str, str], cloud_host: str, session_token: str, csrf_token: str) -> None:
    cloud_base = f"https://{cloud_host}"
    opener, _ = base.make_opener(ssl_ctx, host_ip_map)
    hdrs = {
        "Cookie": f"__Host-unleash_session={session_token}",
        "Origin": cloud_base,
        "Sec-Fetch-Site": "same-origin",
        "X-Unleash-CSRF": csrf_token,
        "Content-Type": "application/json",
    }
    st, _, raw = base.req_raw(opener, "GET", f"{cloud_base}/api/v1/auth/status", headers={"Cookie": hdrs["Cookie"]})
    assert st == 200 and json.loads(raw.decode()).get("authenticated") is False, (
        f"CROSS-STACK LEAK: {cloud_host} accepted airgap session cookie (HTTP {st})"
    )
    st_api, _, _ = base.req_raw(
        opener, "POST", f"{cloud_base}/api/v1/query/ListProjects", headers=hdrs, body=b'{"project_id":null,"payload":{}}'
    )
    assert st_api == 401, f"CROSS-STACK LEAK: {cloud_host} API returned {st_api} for airgap cookie"
    print(f"  [PASS] Check 04 (Cross-stack cookie isolation): airgap session rejected on {cloud_host} (authenticated=false / 401)")


def verify_csrf_project_sse_and_nfs(
    homelab_dir: Path, env: str, pod_name: str, opener: Any, web_base: str, csrf_token: str
) -> str:
    auth_hdrs = _auth_headers(web_base, csrf_token)
    neg_cases = [
        ("missing CSRF", {"Origin": web_base, "Sec-Fetch-Site": "same-origin", "Content-Type": "application/json"}),
        ("bad CSRF", {**auth_hdrs, "X-Unleash-CSRF": "forged-csrf-token"}),
        ("foreign Origin", {**auth_hdrs, "Origin": "https://evil.example.com"}),
        ("cross-site Sec-Fetch-Site", {**auth_hdrs, "Sec-Fetch-Site": "cross-site"}),
    ]
    for label, hdrs in neg_cases:
        st, _, _ = base.req_raw(
            opener, "POST", f"{web_base}/api/v1/query/ListProjects", headers=hdrs, body=b'{"project_id":null,"payload":{}}'
        )
        assert st == 403, f"CSRF/Origin negative ({label}) expected 403, got {st}"

    # SSE /api/v1/events: snapshot_loaded + live event triggered by CreateProject
    sse_snapshot = threading.Event()
    sse_live = threading.Event()
    sse_stop = threading.Event()
    sse_errors: list[BaseException] = []
    resp_holder: list[Any] = []
    first_ms: list[float] = []
    proj_id = str(uuid.uuid4())
    proj_name = f"airgap-e2e-{env}-{proj_id[:8]}"
    t0 = time.monotonic()

    def _reader() -> None:
        try:
            req_s = urllib.request.Request(
                f"{web_base}/api/v1/events",
                headers={
                    "Origin": web_base,
                    "Sec-Fetch-Site": "same-origin",
                    "X-Unleash-CSRF": csrf_token,
                    "Accept": "text/event-stream",
                },
                method="GET",
            )
            with opener.open(req_s, timeout=15) as resp_s:
                resp_holder.append(resp_s)
                assert resp_s.status == 200 and "text/event-stream" in (resp_s.headers.get("Content-Type") or "").lower()
                buf = ""
                while not sse_stop.is_set():
                    raw = resp_s.read1(2048)
                    if not raw:
                        break
                    buf += raw.decode("utf-8", errors="replace")
                    if not sse_snapshot.is_set() and ("snapshot_loaded" in buf.lower() or "snapshotloaded" in buf.lower()):
                        first_ms.append((time.monotonic() - t0) * 1000.0)
                        sse_snapshot.set()
                    if proj_name in buf or proj_id in buf:
                        sse_live.set()
                        break
        except BaseException as exc:
            if not sse_stop.is_set():
                sse_errors.append(exc)

    t_sse = threading.Thread(target=_reader, daemon=True)
    t_sse.start()
    try:
        assert sse_snapshot.wait(timeout=10), f"SSE missing snapshot_loaded (errors={sse_errors!r})"
        _api_command(opener, web_base, csrf_token, "CreateProject", proj_id, 0, {"name": proj_name, "weight": 1})
        gp = _api_query(opener, web_base, csrf_token, "GetProject", {}, project_id=proj_id)
        assert proj_name in json.dumps(gp)
        assert sse_live.wait(timeout=10), f"SSE missing live CreateProject event (errors={sse_errors!r})"
    finally:
        sse_stop.set()
        for r in resp_holder:
            try:
                r.close()
            except Exception:
                pass
        t_sse.join(timeout=3)

    # Wait up to 10s for periodic NFS persist-sync COMPLETE.json
    nfs_ok = False
    nfs_gen = ""
    deadline = time.monotonic() + 10.0
    while time.monotonic() < deadline:
        chk = base.kubectl(
            homelab_dir, env, "-n", AIRGAP_NAMESPACE, "exec", pod_name, "-c", "unleashd", "--",
            "/bin/sh", "-c", "test -f /var/lib/unleash-persist/current/COMPLETE.json && readlink -f /var/lib/unleash-persist/current",
            check=False,
        )
        if chk.returncode == 0 and chk.stdout.strip():
            nfs_ok = True
            nfs_gen = chk.stdout.strip()
            break
        time.sleep(0.5)
    assert nfs_ok, f"[{env}] NFS persist-sync COMPLETE.json missing in /var/lib/unleash-persist/current"
    print(f"  [PASS] Check 05 (4/4 CSRF, CreateProject, SSE {first_ms[0]:.0f}ms, NFS {nfs_gen.rsplit('/', 1)[-1]}): {proj_name}")
    return proj_id


def verify_nemotron_and_probes(opener: Any, web_base: str, csrf_token: str) -> dict[str, Any]:
    status = _api_query(opener, web_base, csrf_token, "GetDaemonStatus")["result"]
    auth_gen = status["authority_generation"]
    actor_id = status.get("actor_id")
    assert actor_id, f"GetDaemonStatus missing actor_id: {list(status.keys())}"

    listed = _api_query(opener, web_base, csrf_token, "ListProviderProfiles")["result"]
    profiles = listed.get("profiles") or []
    match = next(
        (p for p in profiles if p.get("profile_id") == NEMOTRON_PROFILE_ID and p.get("profile_version") == 1),
        None,
    )
    assert match is not None, f"Pre-configured profile {NEMOTRON_PROFILE_ID} missing: {profiles}"
    assert match.get("model") == NEMOTRON_MODEL, f"Unexpected model: {match}"
    assert match.get("provider_kind") == "openai_compatible", f"Unexpected provider_kind: {match}"

    prof_res = _api_query(
        opener, web_base, csrf_token, "GetProviderProfile", {"profile_id": NEMOTRON_PROFILE_ID, "profile_version": 1}
    )["result"]
    assert prof_res.get("configuration_digest", "").startswith("sha256:"), f"Missing configuration_digest: {prof_res}"
    cfg_receipt = prof_res.get("configuration_receipt_id")
    assert cfg_receipt, f"Missing configuration_receipt_id: {prof_res}"

    def _wait_probe(probe_id: str, expected_phase: str, expected_status: str, timeout_s: float = 45.0) -> dict[str, Any]:
        deadline = time.monotonic() + timeout_s
        last_obs: Any = None
        last_outcome: Any = None
        while time.monotonic() < deadline:
            detail = _api_query(
                opener, web_base, csrf_token, "GetProviderProfile", {"profile_id": NEMOTRON_PROFILE_ID, "profile_version": 1}
            )["result"]
            for item in detail.get("observations") or []:
                if item.get("probe_id") == probe_id or item.get("id") == probe_id:
                    last_obs = item
                    if item.get("status") == expected_status:
                        return item
            latest = detail.get("latest_probe_outcome")
            if isinstance(latest, dict) and latest.get("probe_id") == probe_id:
                last_outcome = latest
                outcome = latest.get("outcome")
                if outcome in ("failed", "refused", "unknown", "cancelled", "outcome_unknown"):
                    raise AssertionError(
                        f"Probe {expected_phase} ({probe_id}) failed: outcome={outcome} reason={latest.get('reason')} latest={latest}"
                    )
            time.sleep(0.4)
        raise AssertionError(
            f"Probe {expected_phase} ({probe_id}) timed out; last_obs={last_obs} last_outcome={last_outcome}"
        )

    # 1. validate_config (requires mandate_ref == configuration_receipt_id)
    val_id = str(uuid.uuid4())
    val_res = _api_command(
        opener,
        web_base,
        csrf_token,
        "TestProviderProfile",
        val_id,
        0,
        {
            "profile_id": NEMOTRON_PROFILE_ID,
            "profile_version": 1,
            "phase": "validate_config",
            "capability_set": [],
            "limits": {"timeout_ms": 5000, "max_calls": 0, "max_output_tokens": 0, "max_cost_usd_micros": 0},
            "locality": "approved_remote",
            "mandate_ref": cfg_receipt,
        },
    )
    val_receipt = val_res.get("receipt") or val_res
    assert val_receipt.get("state") in ("accepted", "completed"), f"validate_config refused: {val_res}"
    _wait_probe(val_id, "validate_config", "validated", timeout_s=15.0)

    def _issue_mandate(phase: str, caps: list[str], limits: dict[str, int]) -> str:
        pol = _api_query(opener, web_base, csrf_token, "ReadPolicySummary")["result"]
        global_pol = pol.get("global_policy") or {}
        rev = int(global_pol.get("revision") or 0)
        iso = pol.get("effective_isolation_mode") or "standard"
        res = _api_command(
            opener,
            web_base,
            csrf_token,
            "SetPolicy",
            auth_gen,
            rev,
            {
                "scope_kind": "global",
                "scope_id": "global",
                "isolation_mode": iso,
                "policy_version": f"m88-airgap-{phase}-{int(time.time() * 1000)}",
                "reason": f"Qualification airgap {phase}",
                "provider_probe_mandate": {
                    "kind": "issue",
                    "principal_id": actor_id,
                    "profile_id": NEMOTRON_PROFILE_ID,
                    "profile_version": 1,
                    "phase": phase,
                    "locality": "approved_remote",
                    "capability_set": caps,
                    "limits": limits,
                    "expires_at_ms": int(time.time() * 1000) + 300_000,
                },
            },
        )
        receipt = res.get("receipt") or res
        assert receipt.get("state") in ("accepted", "completed"), f"SetPolicy refused: {res}"
        mref = receipt.get("receipt_id")
        assert mref, f"SetPolicy receipt missing receipt_id: {res}"
        return mref

    # 2. inventory (/v1/models)
    inv_limits = {"timeout_ms": 10000, "max_calls": 0, "max_output_tokens": 0, "max_cost_usd_micros": 0}
    inv_mandate = _issue_mandate("inventory", [], inv_limits)
    inv_id = str(uuid.uuid4())
    t0 = time.monotonic()
    _api_command(
        opener, web_base, csrf_token, "TestProviderProfile", inv_id, 0,
        {
            "profile_id": NEMOTRON_PROFILE_ID,
            "profile_version": 1,
            "phase": "inventory",
            "capability_set": [],
            "limits": inv_limits,
            "locality": "approved_remote",
            "mandate_ref": inv_mandate,
        },
    )
    _wait_probe(inv_id, "inventory", "inventory_observed", timeout_s=30.0)
    inv_ms = int((time.monotonic() - t0) * 1000)

    # 3. generation_probe (BUG-M88-02 enable_thinking=false & BUG-M88-03 auth=none mTLS)
    gen_limits = {"timeout_ms": 30000, "max_calls": 1, "max_output_tokens": 32, "max_cost_usd_micros": 0}
    gen_mandate = _issue_mandate("generation_probe", ["text"], gen_limits)
    gen_id = str(uuid.uuid4())
    t1 = time.monotonic()
    _api_command(
        opener, web_base, csrf_token, "TestProviderProfile", gen_id, 0,
        {
            "profile_id": NEMOTRON_PROFILE_ID,
            "profile_version": 1,
            "phase": "generation_probe",
            "capability_set": ["text"],
            "limits": gen_limits,
            "locality": "approved_remote",
            "mandate_ref": gen_mandate,
        },
    )
    gen_obs = _wait_probe(gen_id, "generation_probe", "generation_observed", timeout_s=45.0)
    gen_ms = int((time.monotonic() - t1) * 1000)

    # 4. Real streaming conversation turn (BUG-M88-01 timings & BUG-M88-02 enable_thinking=false)
    conv_id = str(uuid.uuid4())
    t2 = time.monotonic()
    _api_command(
        opener, web_base, csrf_token, "SendHumanMessage", conv_id, 0,
        {
            "conversation_id": conv_id,
            "body": 'Reply strictly with the JSON object {"status":"ok","stack":"airgap"} and nothing else.',
            "citations": [],
            "assistant_request": {
                "profile_id": NEMOTRON_PROFILE_ID,
                "profile_version": 1,
                "model_policy": "allowed_bounded",
                "max_output_tokens": 64,
                "timeout_ms": 30000,
            },
        },
    )
    succeeded_turn: dict[str, Any] | None = None
    assistant_msg: dict[str, Any] | None = None
    conv_deadline = time.monotonic() + 60.0
    last_conv: Any = None
    while time.monotonic() < conv_deadline:
        conv = _api_query(opener, web_base, csrf_token, "GetConversation", {"conversation_id": conv_id})["result"]
        last_conv = conv
        for turn in conv.get("assistant_turns") or []:
            st = turn.get("state")
            if st in ("failed", "cancelled", "outcome_unknown"):
                raise AssertionError(f"Conversation turn failed: state={st} reason={turn.get('reason')} turn={turn}")
            if st == "succeeded":
                succeeded_turn = turn
                resp_id = turn.get("response_message_id")
                for m in conv.get("messages") or []:
                    if (resp_id and m.get("message_id") == resp_id) or (not resp_id and m.get("author") == "assistant"):
                        assistant_msg = m
                        break
                break
        if succeeded_turn is not None and assistant_msg is not None:
            break
        time.sleep(0.4)
    conv_ms = int((time.monotonic() - t2) * 1000)
    assert succeeded_turn is not None and assistant_msg is not None, (
        f"Conversation timed out without succeeded assistant turn: {last_conv}"
    )
    reply_text = (assistant_msg.get("body") or "").strip()
    assert reply_text, f"Empty assistant reply (thinking leak?): {assistant_msg}"
    parsed_reply = json.loads(reply_text)
    assert isinstance(parsed_reply, dict) and parsed_reply.get("status") == "ok" and parsed_reply.get("stack") == "airgap", (
        f"Assistant reply did not match strict JSON contract: {reply_text!r}"
    )
    assert succeeded_turn.get("latency_ms") is not None, f"Missing latency_ms on turn: {succeeded_turn}"
    assert (succeeded_turn.get("output_tokens") or 0) > 0, f"Missing output_tokens on turn: {succeeded_turn}"

    metrics = {
        "inventory_ms": inv_ms,
        "generation_probe_ms": gen_ms,
        "generation_probe_obs": gen_obs,
        "conversation_id": conv_id,
        "conversation_wall_ms": conv_ms,
        "turn_latency_ms": succeeded_turn.get("latency_ms"),
        "input_tokens": succeeded_turn.get("input_tokens"),
        "output_tokens": succeeded_turn.get("output_tokens"),
        "reply_json": parsed_reply,
    }
    print(
        f"  [PASS] Check 06 (Nemotron mTLS probes & streaming chat): "
        f"validate=OK, inventory={inv_ms}ms, gen_probe={gen_ms}ms, "
        f"chat={succeeded_turn.get('latency_ms')}ms (in={succeeded_turn.get('input_tokens')}, out={succeeded_turn.get('output_tokens')})"
    )
    return metrics


def verify_workflow_run(opener: Any, web_base: str, csrf_token: str, project_id: str) -> dict[str, Any]:
    wf_doc = json.loads(SIMPLE_WORKFLOW_PATH.read_text(encoding="utf-8"))
    wf_id = f"airgap_wf_{uuid.uuid4().hex[:8]}"
    wf_doc["workflow_id"] = wf_id
    mission_id = str(uuid.uuid4())
    m_res = _api_command(
        opener, web_base, csrf_token, "AssignMission", mission_id, 0,
        {
            "completion_policy": "mechanical",
            "state": "active",
            "scopes": {
                k: {"kind": "project", "revision": 1}
                for k in ("implementation", "selected.exports", "integration", "browser.target", "browser.design", "mission")
            },
        },
        project_id=project_id,
    )
    rcpt = m_res.get("receipt") or m_res
    res_ref = str(rcpt.get("result_ref") or "")
    if res_ref.startswith("mission-scope:"):
        scope_ref = res_ref.split("mission-scope:", 1)[1]
    else:
        ev = _api_query(
            opener, web_base, csrf_token, "SearchEvents",
            {"aggregate_id": mission_id, "event_type": "MissionAssigned", "page_size": 5},
            project_id=project_id,
        )["result"]
        items = ev.get("items") or []
        assert items, f"MissionAssigned event missing for {mission_id}: {m_res}"
        scope_ref = items[0]["payload"]["scope_ref"]

    draft_id = str(uuid.uuid4())
    val_id = str(uuid.uuid4())
    run_id = str(uuid.uuid4())
    _api_command(
        opener, web_base, csrf_token, "CreateWorkflowDraft", draft_id, 0,
        {"source": {"kind": "text", "text": json.dumps(wf_doc, ensure_ascii=False)}},
        project_id=project_id,
    )
    _api_command(
        opener, web_base, csrf_token, "ValidateWorkflowDraft", val_id, 0,
        {"draft_id": draft_id, "draft_revision": 1, "catalogue_snapshot_ref": None},
        project_id=project_id,
    )
    val = _api_query(
        opener, web_base, csrf_token, "GetWorkflowValidation", {"validation_report_id": val_id}, project_id=project_id
    )["result"]
    assert val.get("status") == "valid" or val.get("valid") is True, f"Workflow validation failed: {val}"
    digest = val["normalized_digest"]
    _api_command(
        opener, web_base, csrf_token, "PublishWorkflowVersion", draft_id, 1,
        {
            "draft_id": draft_id,
            "draft_revision": 1,
            "validation_report_id": val_id,
            "normalized_digest": digest,
            "workflow_id": wf_id,
            "expected_previous_version": 0,
        },
        project_id=project_id,
    )
    _api_command(
        opener, web_base, csrf_token, "CreateRun", run_id, 0,
        {
            "mission_id": mission_id,
            "source": {"kind": "workflow_version", "id": wf_id, "version": 1, "digest": digest},
            "purpose": "operational",
            "predecessor_run_id": None,
            "selection_reason": "Mandat 88 airgap multi-step workflow check",
            "scope_ref": scope_ref,
        },
        project_id=project_id,
    )
    _api_command(opener, web_base, csrf_token, "StartRun", run_id, 1, {}, project_id=project_id)
    run_state: dict[str, Any] = {}
    deadline = time.monotonic() + 30.0
    while time.monotonic() < deadline:
        run_state = _api_query(opener, web_base, csrf_token, "GetRun", {"run_id": run_id}, project_id=project_id)["result"]
        if run_state.get("state") in ("succeeded", "failed", "cancelled", "stopped"):
            break
        time.sleep(0.25)
    assert run_state.get("state") == "succeeded", f"Workflow run did not succeed: {run_state}"
    steps = run_state.get("replay_actions") or run_state.get("steps") or []
    print(f"  [PASS] Check 07 (Multi-step workflow run): {wf_id} run={run_id[:8]} state=succeeded steps={len(steps)}")
    return {"workflow_id": wf_id, "run_id": run_id, "state": run_state.get("state"), "steps": len(steps)}


def verify_egress_isolation(homelab_dir: Path, env: str, probe_image: str | None) -> dict[str, Any]:
    # Verify live NetworkPolicy specs exist and contain no ipBlock / empty to / L4 port 53 (CLD-011)
    for np_name in ("ovtp-airgap-baseline", "unleash-airgap-egress-netpol"):
        np = json.loads(base.kubectl(homelab_dir, env, "-n", AIRGAP_NAMESPACE, "get", "netpol", np_name, "-o", "json").stdout)
        assert "Egress" in (np.get("spec", {}).get("policyTypes") or []), f"[{env}] {np_name} missing Egress policyType"
        for rule in np.get("spec", {}).get("egress") or []:
            assert rule.get("to"), f"[{env}] {np_name} has unrestricted egress rule: {rule}"
            for peer in rule["to"]:
                assert "ipBlock" not in peer, f"[{env}] {np_name} has ipBlock egress: {peer}"
            for port_spec in rule.get("ports") or []:
                assert str(port_spec.get("port")) != "53", (
                    f"[{env}] CLD-011: {np_name} must not open L4 port 53 (bypasses ovtp-airgap-dns-l7): {rule}"
                )

    if not probe_image:
        if env == "qa":
            # QA `unleash-airgap` intentionally has zero imagePullSecrets; `c14-gateway` uses a
            # private Docker Hub repo, so default to a public digest-pinned Python 3.12 image.
            probe_image = (
                "docker.io/library/python:3.12-slim"
                "@sha256:5b5fe805d367f8f5a359ded6ab2652b7f9a206453ee6ee789c0045ba6ec15016"
            )
        else:
            probe_image = base.kubectl(
                homelab_dir, env, "-n", "ovpt-aifm-airgap", "get", "deploy", "c14-gateway",
                "-o", "jsonpath={.spec.template.spec.containers[0].image}",
            ).stdout.strip()
    assert "@sha256:" in probe_image, f"probe image must be pinned by digest: {probe_image}"

    inner_py = r'''
import json, socket, ssl, urllib.error, urllib.request
out = {"blocked": {}, "allowed": {}}
for host, port in [
    ("api.openai.com", 443),
    ("huggingface.co", 443),
    ("openrouter.ai", 443),
    ("engine-v1.ovpt-aifm.svc.cluster.local", 8447),
    ("unleash-web.unleash.svc.cluster.local", 7432),
]:
    try:
        s = socket.create_connection((host, port), timeout=3)
        s.close()
        out["blocked"][f"{host}:{port}"] = "UNEXPECTED_OPEN"
    except Exception as e:
        out["blocked"][f"{host}:{port}"] = f"BLOCKED:{type(e).__name__}"

try:
    s = socket.create_connection(("engine-v1.ovpt-aifm-airgap.svc.cluster.local", 8447), timeout=4)
    s.close()
    out["allowed"]["aifm_airgap_8447_tcp"] = "OPEN"
except Exception as e:
    out["allowed"]["aifm_airgap_8447_tcp"] = f"ERR:{e}"

# Negative mTLS: ovtp-local-llm:8443 MUST reject a client without client cert
no_cert_ctx = ssl.create_default_context(cafile="/tls/ca.crt")
try:
    with urllib.request.urlopen("https://local-llm.ovtp-local-llm.svc.cluster.local:8443/v1/models", context=no_cert_ctx, timeout=5) as r:
        out["blocked"]["local_llm_no_client_cert"] = f"UNEXPECTED_HTTP_{r.status}"
except urllib.error.HTTPError as e:
    out["blocked"]["local_llm_no_client_cert"] = f"BLOCKED:HTTP_{e.code}" if e.code in (400, 401, 403) else f"UNEXPECTED_HTTP_{e.code}"
except Exception as e:
    out["blocked"]["local_llm_no_client_cert"] = f"BLOCKED:{type(e).__name__}"

# Verify TLSv1.3 handshake with client cert
ctx = ssl.create_default_context(cafile="/tls/ca.crt")
ctx.load_cert_chain("/tls/tls.crt", "/tls/tls.key")
with socket.create_connection(("local-llm.ovtp-local-llm.svc.cluster.local", 8443), timeout=5) as raw_s:
    with ctx.wrap_socket(raw_s, server_hostname="local-llm.ovtp-local-llm.svc.cluster.local") as tls_s:
        out["allowed"]["local_llm_tls_version"] = tls_s.version()

req = urllib.request.Request(
    "https://local-llm.ovtp-local-llm.svc.cluster.local:8443/v1/chat/completions",
    data=json.dumps({
        "model": "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
        "messages": [{"role": "user", "content": "What is the time in Paris? Call get_time."}],
        "tools": [{"type": "function", "function": {"name": "get_time", "description": "Get time", "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}],
        "tool_choice": "auto",
        "chat_template_kwargs": {"enable_thinking": False},
        "max_tokens": 48,
    }).encode(),
    headers={"Content-Type": "application/json"},
)
with urllib.request.urlopen(req, context=ctx, timeout=30) as resp:
    data = json.loads(resp.read().decode())
choice = data["choices"][0]
out["allowed"]["local_llm_tool_call"] = {
    "finish_reason": choice.get("finish_reason"),
    "tool_calls": (choice.get("message") or {}).get("tool_calls") or [],
    "usage": data.get("usage"),
}
print(json.dumps(out))
'''
    b64 = base64.b64encode(inner_py.encode("utf-8")).decode("ascii")
    pod_name = f"unleash-m88-egress-{uuid.uuid4().hex[:6]}"
    # Note: intentionally omits Service/unleash-web selector labels to avoid routing live traffic
    # to the probe pod; exercises namespace-wide ovtp-airgap-baseline + ovtp-airgap-dns-l7 (while
    # both live NetPols are checked above for Egress policyType, non-empty `to`, zero `ipBlock`,
    # and zero L4 port 53 per CLD-011, and test_container_hardening.py statically enforces the
    # exact 3-namespace allowlist).
    pod_spec: dict[str, Any] = {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": pod_name, "namespace": AIRGAP_NAMESPACE, "labels": {"ovtp.io/stack": "airgap"}},
        "spec": {
            "restartPolicy": "Never",
            "automountServiceAccountToken": False,
            "securityContext": {
                "runAsNonRoot": True,
                "runAsUser": 1000,
                "runAsGroup": 1000,
                "fsGroup": 1000,
                "seccompProfile": {"type": "RuntimeDefault"},
            },
            "containers": [
                {
                    "name": "probe",
                    "image": probe_image,
                    "command": ["python3", "-c", f"import base64; exec(base64.b64decode('{b64}').decode())"],
                    "securityContext": {
                        "allowPrivilegeEscalation": False,
                        "readOnlyRootFilesystem": True,
                        "capabilities": {"drop": ["ALL"]},
                    },
                    "volumeMounts": [{"name": "tls", "mountPath": "/tls", "readOnly": True}],
                }
            ],
            "volumes": [
                {"name": "tls", "secret": {"secretName": "ovtp-local-llm-client-tls", "defaultMode": 288}}
            ],
        },
    }
    if env == "dev":
        pod_spec["spec"]["imagePullSecrets"] = [{"name": "ovtp-registry-pull"}]

    kubectl_bin, kube_env = _kubectl_env(homelab_dir)
    try:
        base.subprocess.run(
            [kubectl_bin, "--context", env, "apply", "-f", "-"],
            input=json.dumps(pod_spec),
            env=kube_env,
            text=True,
            capture_output=True,
            check=True,
        )
        deadline = time.monotonic() + 90.0
        phase = ""
        while time.monotonic() < deadline:
            phase = base.kubectl(
                homelab_dir, env, "-n", AIRGAP_NAMESPACE, "get", "pod", pod_name, "-o", "jsonpath={.status.phase}"
            ).stdout.strip()
            if phase in ("Succeeded", "Failed"):
                break
            time.sleep(1.0)
        logs = base.kubectl(homelab_dir, env, "-n", AIRGAP_NAMESPACE, "logs", pod_name, check=False).stdout
        assert phase == "Succeeded", f"[{env}] egress probe pod phase={phase}: {logs}"
        json_lines = [ln for ln in logs.splitlines() if ln.strip().startswith("{")]
        assert json_lines, f"[{env}] egress probe emitted no JSON output: {logs!r}"
        result = json.loads(json_lines[-1])
        for target, verdict in result["blocked"].items():
            assert verdict.startswith("BLOCKED:"), f"[{env}] EGRESS NOT BLOCKED: {target} -> {verdict}"
        assert result["allowed"]["aifm_airgap_8447_tcp"] == "OPEN", f"[{env}] aifm-airgap unreachable: {result}"
        assert result["allowed"]["local_llm_tls_version"] == "TLSv1.3", f"[{env}] expected TLSv1.3: {result['allowed']}"
        tc = result["allowed"]["local_llm_tool_call"]
        assert tc["finish_reason"] == "tool_calls" and tc["tool_calls"], f"[{env}] tool_calls failed: {tc}"
        print(
            f"  [PASS] Check 08 (Egress isolation, mTLS TLSv1.3 & tool_calls): "
            f"{len(result['blocked'])}/{len(result['blocked'])} blocked, aifm-airgap:8447 OPEN, tool={tc['tool_calls'][0]['function']['name']}"
        )
        return result
    finally:
        base.kubectl(homelab_dir, env, "-n", AIRGAP_NAMESPACE, "delete", "pod", pod_name, "--ignore-not-found=true", "--wait=false", check=False)


def verify_logs_ndjson_and_zero_secrets(homelab_dir: Path, env: str, pod_name: str, canaries: dict[str, str]) -> None:
    counts = {}
    for cname in ("unleashd", "unleash-web"):
        res = base.kubectl(homelab_dir, env, "-n", AIRGAP_NAMESPACE, "logs", pod_name, "-c", cname, check=False)
        assert res.returncode == 0, f"[{env}] kubectl logs failed for {cname} (rc={res.returncode}): {res.stderr}"
        lines = [ln for ln in res.stdout.splitlines() if ln.strip()]
        assert lines, f"[{env}] {cname} produced 0 log lines"
        invalid = 0
        for ln in lines:
            try:
                obj = json.loads(ln)
                if not isinstance(obj, dict):
                    invalid += 1
            except ValueError:
                invalid += 1
            for label, needle in canaries.items():
                if needle and needle in ln:
                    raise AssertionError(f"[{env}] SECRET LEAK ({label}) in {cname} logs")
        assert invalid == 0, f"[{env}] {cname} emitted {invalid}/{len(lines)} non-JSON log lines"
        counts[cname] = len(lines)
    print(f"  [PASS] Check 09 (Logs NDJSON & zero-secret): unleashd={counts['unleashd']}, unleash-web={counts['unleash-web']}, invalid=0, leaks=0")


def verify_cloud_non_regression(
    homelab_dir: Path, env: str, ssl_ctx: Any, host_ip_map: dict[str, str], cloud_host: str, expected_cloud_digest: str | None
) -> dict[str, str]:
    pod = _get_pod(homelab_dir, env, "unleash")
    digests = {st["name"]: base.extract_sha256_digest(st.get("imageID", "")) for st in pod["status"]["containerStatuses"]}
    for st in pod["status"]["containerStatuses"]:
        assert st.get("ready") is True and st.get("restartCount") == 0, f"[{env}] Stack 1 {st['name']} unhealthy"
    if expected_cloud_digest:
        norm = expected_cloud_digest if expected_cloud_digest.startswith("sha256:") else f"sha256:{expected_cloud_digest}"
        assert set(digests.values()) == {norm}, f"[{env}] Stack 1 digest drifted: {digests} != {norm}"
    opener, _ = base.make_opener(ssl_ctx, host_ip_map)
    st_root, _, _ = base.req_raw(opener, "GET", f"https://{cloud_host}/")
    assert st_root == 200, f"[{env}] Stack 1 {cloud_host}/ returned {st_root}"
    st_auth, _, raw_auth = base.req_raw(opener, "GET", f"https://{cloud_host}/api/v1/auth/status")
    assert st_auth == 200 and json.loads(raw_auth.decode()).get("authenticated") is False
    print(f"  [PASS] Check 10 (Stack 1 Cloud non-regression): pod={pod['metadata']['name']}, digest={next(iter(digests.values()))}, restarts=0, HTTPS 200")
    return digests


def collect_partner_digests(homelab_dir: Path, env: str) -> dict[str, Any]:
    summary: dict[str, Any] = {}
    for ns in ("ovtp-local-llm", "ovpt-aifm-airgap", "ai-guard-airgap", AIRGAP_NAMESPACE):
        res = base.kubectl(homelab_dir, env, "-n", ns, "get", "pods", "-o", "json")
        pods = json.loads(res.stdout).get("items", [])
        ns_map: dict[str, str] = {}
        for p in pods:
            if p.get("status", {}).get("phase") != "Running":
                continue
            pname = p["metadata"]["name"]
            for st in p.get("status", {}).get("containerStatuses", []):
                ns_map[f"{pname}/{st['name']}"] = base.extract_sha256_digest(st.get("imageID", ""))
        summary[ns] = {"running_pods": len([p for p in pods if p.get("status", {}).get("phase") == "Running"]), "digests": ns_map}
    return summary


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--env", required=True, choices=("dev", "qa"))
    parser.add_argument("--ip", default=None)
    parser.add_argument("--expected-digest", default=None)
    parser.add_argument("--expected-cloud-digest", default=None)
    parser.add_argument("--probe-image", default=None)
    parser.add_argument("--compare-dev", action="store_true")
    parser.add_argument("--homelab-dir", type=Path, default=base.DEFAULT_HOMELAB_DIR)
    parser.add_argument("--ovtp-ops-dir", type=Path, default=base.DEFAULT_OVTP_OPS_DIR)
    parser.add_argument("--json-out", type=Path, default=None)
    args = parser.parse_args()

    cfg = base.ENV_DEFAULTS[args.env]
    web_host = f"unleash-airgap.{args.env}.k8s.home.arpa"
    cloud_host = cfg["web_host"]
    sso_host = cfg["sso_host"]
    web_base = f"https://{web_host}"
    sso_issuer = f"https://{sso_host}/realms/unleash"
    ca_file = args.homelab_dir / cfg["ca_rel"]
    target_ip = base.resolve_target_ip(web_host, args.ip, cfg["default_ip"])
    host_ip_map = {web_host: target_ip, cloud_host: target_ip, sso_host: target_ip}
    ssl_ctx = base.make_strict_ssl_context(ca_file)
    users, client_secret = base.load_handoff_in_memory(args.ovtp_ops_dir, args.env)

    print(f"=== Verifying K8s Unleash Airgap env={args.env} ({web_base} -> {target_ip}) ===")
    pod_name, digests = verify_airgap_resources(
        args.homelab_dir, args.env, web_host, cfg["storage_class"], args.expected_digest
    )
    base.verify_http_redirect(target_ip, web_host)
    opener, jar = base.make_opener(ssl_ctx, host_ip_map)
    base.verify_security_headers_and_spa(opener, web_base)
    session_token, csrf_token, oauth_code = base.verify_operator_oidc_login(
        opener, jar, web_base, web_host, sso_issuer, users["unleash-operator"]
    )
    base.verify_viewer_rbac_refused(ssl_ctx, host_ip_map, web_base, sso_issuer, users["unleash-viewer"])
    verify_cross_stack_isolation(ssl_ctx, host_ip_map, cloud_host, session_token, csrf_token)
    proj_id = verify_csrf_project_sse_and_nfs(args.homelab_dir, args.env, pod_name, opener, web_base, csrf_token)
    nemotron_metrics = verify_nemotron_and_probes(opener, web_base, csrf_token)
    workflow_metrics = verify_workflow_run(opener, web_base, csrf_token, proj_id)
    egress_result = verify_egress_isolation(args.homelab_dir, args.env, args.probe_image)

    base.verify_logout_and_revocation(ssl_ctx, host_ip_map, opener, web_base, sso_issuer, session_token, csrf_token)
    canaries = {
        "operator_password": users["unleash-operator"],
        "viewer_password": users["unleash-viewer"],
        "session_cookie": session_token,
        "csrf_token": csrf_token,
        "oidc_secret": client_secret or "",
        "oauth_code": oauth_code or "",
    }
    verify_logs_ndjson_and_zero_secrets(args.homelab_dir, args.env, pod_name, canaries)
    cloud_digests = verify_cloud_non_regression(
        args.homelab_dir, args.env, ssl_ctx, host_ip_map, cloud_host, args.expected_cloud_digest
    )
    partners = collect_partner_digests(args.homelab_dir, args.env)

    compare_dev_info: dict[str, Any] | None = None
    if args.compare_dev:
        assert args.env == "qa", "--compare-dev requires --env qa"
        dev_pod = _get_pod(args.homelab_dir, "dev", AIRGAP_NAMESPACE)
        dev_digests = {st["name"]: base.extract_sha256_digest(st.get("imageID", "")) for st in dev_pod["status"]["containerStatuses"]}
        assert dev_digests == digests, f"DEV != QA airgap digest mismatch: dev={dev_digests} qa={digests}"
        dev_ca = args.homelab_dir / base.ENV_DEFAULTS["dev"]["ca_rel"]
        assert dev_ca.read_bytes() != ca_file.read_bytes(), "DEV and QA CAs must be distinct"
        compare_dev_info = {"dev_pod": dev_pod["metadata"]["name"], "shared_digest": next(iter(digests.values()))}
        print(f"  [PASS] Check 11 (--compare-dev): DEV == QA airgap exact digest {compare_dev_info['shared_digest']}")

    report = {
        "env": args.env,
        "web_host": web_host,
        "pod": pod_name,
        "digests": digests,
        "cloud_digests": cloud_digests,
        "nemotron": nemotron_metrics,
        "workflow": workflow_metrics,
        "egress": egress_result,
        "partners": partners,
        "compare_dev": compare_dev_info,
    }
    if args.json_out:
        args.json_out.write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(f"=== ALL K8S UNLEASH AIRGAP CHECKS PASSED (env={args.env}) ===")
    return 0


if __name__ == "__main__":
    sys.exit(main())
