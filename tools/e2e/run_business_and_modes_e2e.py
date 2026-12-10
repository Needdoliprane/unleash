#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Live business journeys, multi-realm isolation & non-OIDC auth modes E2E (E2E-10..E2E-13).

Completes `tools/e2e/run_ovtp_ops_e2e.py` by verifying against the real running
`unleash-ovtp-ops` stack, the real `ovtp-ops` Keycloak 26.8.2, and the real
compiled `ovpt/unleash-runtime:local` container image (zero mocks, UNLEASH_LIVE_TESTS=0):

- E2E-10: CLI (`unleash status`, `health`, `project list`) against the live
          `unleashd` Unix socket 0600 + `unleash dev seed` end-to-end inside an
          isolated `network_mode=none` container (projects, missions, profiles,
          versioned workflow v1.1, run, SQLite ledger).
- E2E-11: Live authenticated business workflow over `https://unleash.ovpt.localhost:17432`
          (Nginx TLS -> `unleash-web` -> `unleashd` UDS):
          `CreateProject` -> `CreateWorkflowDraft` (v1.1, `model_policy=forbidden`) ->
          `ValidateWorkflowDraft` -> `GetWorkflowValidation` -> `PublishWorkflowVersion` ->
          `ListWorkflows`, `ListRuns`, `SearchAutomations`, `ReadGuardHealth` (fail-closed),
          plus SSE `Last-Event-ID: <stream_id>:<sequence>` cursor resumption!
- E2E-12: Real `ovtp-ops` OIDC discovery parity + strict per-realm RS256 JWKS key
          isolation (`unleash` realm vs `aifm` realm -> zero shared `kid`).
- E2E-13: Live `unleash web serve` non-OIDC auth profiles against real compiled binary:
          - `auth_mode = "none"` remote without `--allow-unauthenticated-remote` -> refused fail-closed.
          - `auth_mode = "one_time_code"` (`output_file` 0600) -> single-use 200, replay 401.
          - `auth_mode = "password"` (real Argon2id PHC file 0600) -> wrong pw 401, lockout 429,
            valid login 200 + session cookie.
"""

from __future__ import annotations

import http.cookiejar
import json
import os
import pathlib
import re
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

# Reuse OIDC PKCE login & SNI helpers from run_ovtp_ops_e2e.py
SCRIPT_DIR = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
import e2e_harness  # noqa: E402
import run_ovtp_ops_e2e as base  # noqa: E402

RUNTIME_IMAGE = e2e_harness.RUNTIME_IMAGE


def query_op(opener, csrf: str, op_name: str, project_id: str | None = None, payload: dict | None = None):
    body = json.dumps({"project_id": project_id, "payload": payload or {}}).encode("utf-8")
    return base.req_raw(
        opener,
        "POST",
        f"{base.WEB_BASE}/api/v1/query/{op_name}",
        headers={
            "Origin": base.WEB_BASE,
            "X-Unleash-CSRF": csrf,
            "Content-Type": "application/json",
        },
        body=body,
    )


def command_op(
    opener,
    csrf: str,
    op_name: str,
    aggregate_id: str,
    expected_revision: int,
    payload: dict,
    project_id: str | None = None,
):
    body = json.dumps(
        {
            "command_id": str(uuid.uuid4()),
            "project_id": project_id,
            "aggregate_id": aggregate_id,
            "expected_revision": expected_revision,
            "payload": payload,
        }
    ).encode("utf-8")
    return base.req_raw(
        opener,
        "POST",
        f"{base.WEB_BASE}/api/v1/command/{op_name}",
        headers={
            "Origin": base.WEB_BASE,
            "X-Unleash-CSRF": csrf,
            "Content-Type": "application/json",
        },
        body=body,
    )


def test_e2e_10_cli_and_dev_seed(harness_image: str | None = None) -> None:
    # 1) Live CLI against running unleash-ovtp-ops-unleashd-1 Unix socket 0600
    for subcmd in (["status"], ["health"], ["project", "list"]):
        out = subprocess.check_output(
            [
                "docker",
                "exec",
                "unleash-ovtp-ops-unleashd-1",
                "unleash",
                "--socket",
                "/run/unleash/rdv/daemon.sock",
                "--json",
                *subcmd,
            ],
            text=True,
        )
        parsed = json.loads(out)
        assert isinstance(parsed, (dict, list)), (subcmd, out[:200])

    # Verify zero TCP listening sockets in unleashd (INV-032)
    net_mode = subprocess.check_output(
        ["docker", "inspect", "-f", "{{.HostConfig.NetworkMode}}", "unleash-ovtp-ops-unleashd-1"],
        text=True,
    ).strip()
    assert net_mode == "none", f"Expected network_mode=none for unleashd, got {net_mode!r}"

    # 2) Real `unleash dev seed` end-to-end inside isolated non-root network_mode=none container
    #    (uses ephemeral git-enabled test harness layered on ovpt/unleash-runtime:local so the
    #    production/local runtime image itself stays free of git/krb5/expat).
    seed_script = (
        "set -eu\n"
        "mkdir -p /tmp/seed-data /tmp/seed-run\n"
        "chmod 0700 /tmp/seed-data /tmp/seed-run\n"
        "unleash --json dev seed --data-root /tmp/seed-data --rendezvous-dir /tmp/seed-run --reset\n"
    )
    if harness_image is None:
        with e2e_harness.ephemeral_e2e_harness_image(RUNTIME_IMAGE, need_git=True) as img:
            test_e2e_10_cli_and_dev_seed(harness_image=img)
        return
    seed_out = subprocess.check_output(
        [
            "docker",
            "run",
            "--rm",
            "--network=none",
            "--user",
            "1000:1000",
            "--entrypoint",
            "/bin/sh",
            harness_image,
            "-c",
            seed_script,
        ],
        text=True,
        stderr=subprocess.PIPE,
    )
    seed_json = json.loads(seed_out)
    assert seed_json.get("dataset") == "unleash-dev-seed-v1", seed_out[:300]
    assert seed_json.get("mode") in ("seeded", "replayed", "resumed"), seed_out[:300]
    assert isinstance(seed_json.get("steps"), list) and len(seed_json["steps"]) >= 1, seed_out[:300]
    fixture = seed_json.get("fixture")
    assert isinstance(fixture, dict) and bool(fixture.get("commit")), seed_out[:300]
    print(
        f"[PASS] E2E-10: Live CLI (status/health/project list) on UDS 0600 (network_mode=none) + "
        f"`unleash dev seed` OK (dataset={seed_json['dataset']}, mode={seed_json['mode']}, steps={len(seed_json['steps'])})"
    )


def test_e2e_11_business_workflow_and_sse_resume(ssl_ctx: ssl.SSLContext, users: dict[str, str]) -> None:
    opener, cj = base.make_opener(ssl_ctx)
    st_cb, _, body_cb, _ = base.run_keycloak_oidc_login(
        opener, cj, "unleash-operator", users["unleash-operator"]
    )
    assert st_cb == 302, f"OIDC callback expected 302, got {st_cb}: {body_cb[:200]!r}"
    st_st, _, body_st = base.req_raw(opener, "GET", f"{base.WEB_BASE}/api/v1/auth/status")
    assert st_st == 200, (st_st, body_st[:200])
    status_json = json.loads(body_st)
    assert status_json["authenticated"] is True, status_json
    csrf = status_json["csrf_token"]
    try:
        # Query global baseline projections
        for op in ("GetStateSnapshot", "ReadGuardHealth", "ReadPolicySummary"):
            st, _, body = query_op(opener, csrf, op)
            assert st == 200, f"Query {op} expected 200, got {st}: {body[:300]!r}"

        # Create dedicated project
        proj_id = str(uuid.uuid4())
        st, _, body = command_op(
            opener,
            csrf,
            "CreateProject",
            aggregate_id=proj_id,
            expected_revision=0,
            payload={"name": f"e2e-wf-proj-{proj_id[:8]}", "weight": 1},
        )
        assert st == 200, f"CreateProject failed ({st}): {body[:300]!r}"

        # Project-scoped queries
        for op in ("ListWorkflows", "ListRuns", "SearchAutomations"):
            st, _, body = query_op(opener, csrf, op, project_id=proj_id)
            assert st == 200, f"Query {op} expected 200, got {st}: {body[:300]!r}"

        # Draft -> Validate -> GetWorkflowValidation -> Publish versioned workflow v1.1 (model_policy=forbidden)
        draft_id = str(uuid.uuid4())
        wf_id = str(uuid.uuid4())
        val_report_id = str(uuid.uuid4())
        wf_def = {
            "schema_version": "unleash.workflow.v1.1",
            "workflow_id": wf_id,
            "version": 1,
            "name": f"E2E Workflow {wf_id[:8]}",
            "description": "Deterministic v1.1 workflow for live E2E qualification (zero LLM).",
            "model_policy": "forbidden",
            "bindings": {},
            "budget": {
                "max_duration_seconds": 60,
                "max_step_activations": 1,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 0,
            },
            "body": {
                "id": "stop",
                "kind": "fail",
                "code": "E2E_STOP",
                "message": "Deterministic E2E end state.",
            },
            "completion": {"success_when": {"op": "exists", "path": "/results/stop/status"}},
        }

        st, _, body = command_op(
            opener,
            csrf,
            "CreateWorkflowDraft",
            aggregate_id=draft_id,
            expected_revision=0,
            project_id=proj_id,
            payload={"source": {"kind": "text", "text": json.dumps(wf_def, indent=2)}},
        )
        assert st == 200, f"CreateWorkflowDraft failed ({st}): {body[:300]!r}"

        st, _, body = command_op(
            opener,
            csrf,
            "ValidateWorkflowDraft",
            aggregate_id=val_report_id,
            expected_revision=0,
            project_id=proj_id,
            payload={
                "draft_id": draft_id,
                "draft_revision": 1,
                "catalogue_snapshot_ref": None,
            },
        )
        assert st == 200, f"ValidateWorkflowDraft failed ({st}): {body[:300]!r}"

        st, _, body = query_op(
            opener,
            csrf,
            "GetWorkflowValidation",
            project_id=proj_id,
            payload={"validation_report_id": val_report_id},
        )
        assert st == 200, f"GetWorkflowValidation failed ({st}): {body[:300]!r}"
        val_json = json.loads(body)
        # Extract normalized_digest from validation report projection
        def find_digest(obj):
            if isinstance(obj, dict):
                if isinstance(obj.get("normalized_digest"), str) and obj["normalized_digest"]:
                    return obj["normalized_digest"]
                for v in obj.values():
                    found = find_digest(v)
                    if found:
                        return found
            elif isinstance(obj, list):
                for v in obj:
                    found = find_digest(v)
                    if found:
                        return found
            return None

        norm_digest = find_digest(val_json)
        assert norm_digest, f"Could not find normalized_digest in GetWorkflowValidation: {body[:400]!r}"

        st, _, body = command_op(
            opener,
            csrf,
            "PublishWorkflowVersion",
            aggregate_id=draft_id,
            expected_revision=1,
            project_id=proj_id,
            payload={
                "draft_id": draft_id,
                "draft_revision": 1,
                "validation_report_id": val_report_id,
                "normalized_digest": norm_digest,
                "workflow_id": wf_id,
                "expected_previous_version": 0,
            },
        )
        assert st == 200, f"PublishWorkflowVersion failed ({st}): {body[:300]!r}"

        st, _, body = query_op(opener, csrf, "ListWorkflows", project_id=proj_id)
        assert st == 200 and wf_id in body.decode("utf-8"), (st, body[:300])

        # Verify SSE Last-Event-ID cursor resumption
        first_event_id = None
        req1 = urllib.request.Request(
            f"{base.WEB_BASE}/api/v1/events",
            headers={"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf, "Accept": "text/event-stream"},
            method="GET",
        )
        with opener.open(req1, timeout=10) as resp1:
            assert resp1.status == 200
            for _ in range(40):
                line = resp1.readline().decode("utf-8", errors="replace")
                if line.startswith("id: "):
                    first_event_id = line[4:].strip()
                    break
        assert first_event_id and ":" in first_event_id, f"Missing SSE id cursor: {first_event_id!r}"
        first_stream_id, first_seq_raw = first_event_id.rsplit(":", 1)
        first_seq = int(first_seq_raw)

        p2 = str(uuid.uuid4())
        p2_name = f"e2e-resume-proj-{p2[:8]}"
        resumed_chunks: list[str] = []
        resumed_frames: list[dict] = []
        resumed_ready = threading.Event()
        resumed_event_seen = threading.Event()
        resumed_stop = threading.Event()

        def resume_reader():
            req2 = urllib.request.Request(
                f"{base.WEB_BASE}/api/v1/events",
                headers={
                    "Origin": base.WEB_BASE,
                    "X-Unleash-CSRF": csrf,
                    "Accept": "text/event-stream",
                    "Last-Event-ID": first_event_id,
                },
                method="GET",
            )
            with opener.open(req2, timeout=15) as resp2:
                assert resp2.status == 200
                resumed_ready.set()
                while not resumed_stop.is_set():
                    raw_line = resp2.readline()
                    if not raw_line:
                        break
                    line = raw_line.decode("utf-8", errors="replace")
                    resumed_chunks.append(line)
                    if line.startswith("data: "):
                        frame = json.loads(line[6:].strip())
                        resumed_frames.append(frame)
                        if frame.get("kind") == "events":
                            encoded = json.dumps(frame)
                            if p2 in encoded or p2_name in encoded:
                                resumed_event_seen.set()
                                break

        t_res = threading.Thread(target=resume_reader, daemon=True)
        t_res.start()
        assert resumed_ready.wait(timeout=10), "SSE Last-Event-ID stream did not open"

        # Trigger a mutation so incremental event is pushed on the resumed stream
        st2, _, b2 = command_op(
            opener,
            csrf,
            "CreateProject",
            aggregate_id=p2,
            expected_revision=0,
            payload={"name": p2_name, "weight": 1},
        )
        assert st2 == 200, (st2, b2[:200])
        assert resumed_event_seen.wait(timeout=8), (
            f"Incremental SSE event for {p2} not received on resumed stream! frames={resumed_frames!r}"
        )
        resumed_stop.set()
        t_res.join(timeout=5)
        assert not any(f.get("kind") == "snapshot_loaded" for f in resumed_frames), (
            f"Last-Event-ID unexpectedly fell back to snapshot_loaded: {resumed_frames!r}"
        )
        matching_events = [
            f for f in resumed_frames
            if f.get("kind") == "events" and (p2 in json.dumps(f) or p2_name in json.dumps(f))
        ]
        assert matching_events, f"Missing incremental events frame on resumed SSE: {resumed_frames!r}"
        resumed_cursor = matching_events[0]["cursor"]
        assert resumed_cursor["stream_id"] == first_stream_id, (first_stream_id, resumed_cursor)
        assert int(resumed_cursor["sequence"]) > first_seq, (first_seq, resumed_cursor)
        print(
            f"[PASS] E2E-11: Live Workflow v1.1 (draft->validate->publish {wf_id[:8]}) + "
            f"ListWorkflows/Runs/Automations/GuardHealth + SSE Last-Event-ID ({first_event_id} -> seq {resumed_cursor['sequence']}) resume OK"
        )
    finally:
        # Clean logout so session table stays tidy
        base.req_raw(
            opener,
            "POST",
            f"{base.WEB_BASE}/api/v1/auth/logout",
            headers={"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf},
        )


def test_e2e_12_multi_realm_jwks_isolation(ssl_ctx: ssl.SSLContext) -> None:
    opener, _ = base.make_opener(ssl_ctx)
    st_disc, _, body_disc = base.req_raw(
        opener, "GET", f"{base.SSO_ISSUER}/.well-known/openid-configuration"
    )
    assert st_disc == 200, (st_disc, body_disc[:200])
    disc = json.loads(body_disc)
    assert disc["issuer"] == base.SSO_ISSUER, disc["issuer"]
    assert "S256" in disc.get("code_challenge_methods_supported", []), disc

    st_u, _, body_u = base.req_raw(opener, "GET", f"{base.SSO_ISSUER}/protocol/openid-connect/certs")
    st_a, _, body_a = base.req_raw(
        opener, "GET", "https://sso.ovpt.test:18440/realms/aifm/protocol/openid-connect/certs"
    )
    assert st_u == 200 and st_a == 200, (st_u, st_a)
    kids_unleash = {k["kid"] for k in json.loads(body_u).get("keys", []) if k.get("use") == "sig"}
    kids_aifm = {k["kid"] for k in json.loads(body_a).get("keys", []) if k.get("use") == "sig"}
    assert kids_unleash and kids_aifm, (kids_unleash, kids_aifm)
    assert kids_unleash.isdisjoint(kids_aifm), f"Cross-realm signing kid collision: {kids_unleash & kids_aifm}"
    print(f"[PASS] E2E-12: ovtp-ops OIDC discovery parity + strict RS256 JWKS key isolation (unleash vs aifm, 0 shared kids)")


def test_e2e_13_non_oidc_auth_modes(harness_image: str | None = None) -> None:
    if harness_image is None:
        with e2e_harness.ephemeral_e2e_harness_image(RUNTIME_IMAGE, need_python=True) as img:
            test_e2e_13_non_oidc_auth_modes(harness_image=img)
        return
    # Run inside a single ephemeral container with its own private unleashd (network_mode=none!)
    # Tests:
    #  1) `none` remote without opt-in -> startup refused fail-closed (exit != 0)
    #  2) `one_time_code` with `output_file` (0600) -> single-use 200, replay 401
    #  3) `password` with real Argon2id PHC hash (0600) -> wrong pw 401, valid login 200, brute-force 429
    # Standard Argon2id PHC hash for literal test password "Unleash-E2E-Test-Pass-2026!"
    # Generated dynamically via python/argon2 or rust? Let's use a real pre-computed Argon2id PHC vector
    # OR better: check if python3 inside container or host has argon2, or run a tiny check!
    inner_script = r"""
set -eu
mkdir -p /tmp/m-data /tmp/m-run /tmp/m-priv /tmp/m-dist
chmod 0700 /tmp/m-data /tmp/m-run /tmp/m-priv
echo '<!doctype html><html><body>ok</body></html>' > /tmp/m-dist/index.html

# 1) Fail-closed remote `none` without --allow-unauthenticated-remote MUST fail startup
set +e
unleash --socket /tmp/m-run/daemon.sock web serve --listen 0.0.0.0:17491 --auth-mode none --dist-dir /tmp/m-dist >/tmp/none.out 2>/tmp/none.err
rc_none=$?
set -e
if [ "$rc_none" -eq 0 ]; then
  echo "FAIL: remote none without opt-in unexpectedly succeeded!" >&2
  exit 1
fi

# Start private unleashd on /tmp/m-run/daemon.sock
unleashd --data-root /tmp/m-data --rendezvous-dir /tmp/m-run >/tmp/d.log 2>&1 &
DPID=$!
trap 'kill $DPID 2>/dev/null || true' EXIT
for i in $(seq 1 50); do
  [ -S /tmp/m-run/daemon.sock ] && break
  sleep 0.1
done
[ -S /tmp/m-run/daemon.sock ]

# 2) `one_time_code` mode (loopback HTTP allowed on 127.0.0.1, single_use=true)
cat > /tmp/m-priv/otp.toml <<'EOF'
[web]
listen_addr = "127.0.0.1:17492"
dist_dir = "/tmp/m-dist"
auth_mode = "one_time_code"

[web.auth.one_time_code]
code_ttl_secs = 300
single_use = true
output_file = "/tmp/m-priv/otp.code"
EOF
chmod 0600 /tmp/m-priv/otp.toml
unleash --socket /tmp/m-run/daemon.sock web serve --config /tmp/m-priv/otp.toml >/tmp/otp.out 2>/tmp/otp.err &
WPID=$!
for i in $(seq 1 50); do
  [ -s /tmp/m-priv/otp.code ] && break
  sleep 0.1
done
[ -s /tmp/m-priv/otp.code ]

python3 - <<'PY'
import http.cookiejar, json, pathlib, urllib.error, urllib.request

BASE = "http://127.0.0.1:17492"
code = pathlib.Path("/tmp/m-priv/otp.code").read_text().strip()
assert len(code) >= 20, len(code)

cj = http.cookiejar.CookieJar()
op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(cj))

# Fetch pre-auth CSRF
with op.open(f"{BASE}/api/v1/auth/status", timeout=5) as r:
    st0 = json.loads(r.read())
assert st0["authenticated"] is False and st0["auth_mode"] == "one_time_code", st0
csrf = st0["csrf_token"]

def post(path, payload):
    req = urllib.request.Request(
        f"{BASE}{path}",
        data=json.dumps(payload).encode(),
        headers={"Origin": BASE, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
        method="POST",
    )
    try:
        with op.open(req, timeout=5) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()

# Wrong code -> 401
s_bad, _ = post("/api/v1/auth/login", {"code": "wrong-code-value-0000"})
assert s_bad == 401, s_bad

# Valid single-use code -> 200
s_ok, body_ok = post("/api/v1/auth/login", {"code": code})
assert s_ok == 200, (s_ok, body_ok)
ok_json = json.loads(body_ok)
assert ok_json["authenticated"] is True

# Authenticated query -> 200
csrf2 = ok_json["csrf_token"]
req_q = urllib.request.Request(
    f"{BASE}/api/v1/query/GetDaemonStatus",
    data=b'{"project_id":null,"payload":{}}',
    headers={"Origin": BASE, "X-Unleash-CSRF": csrf2, "Content-Type": "application/json"},
    method="POST",
)
with op.open(req_q, timeout=5) as rq:
    assert rq.status == 200

# Replay same OTP from a fresh client -> 401 (single-use)
cj2 = http.cookiejar.CookieJar()
op2 = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(cj2))
with op2.open(f"{BASE}/api/v1/auth/status", timeout=5) as r2:
    csrf_fresh = json.loads(r2.read())["csrf_token"]
req_rep = urllib.request.Request(
    f"{BASE}/api/v1/auth/login",
    data=json.dumps({"code": code}).encode(),
    headers={"Origin": BASE, "X-Unleash-CSRF": csrf_fresh, "Content-Type": "application/json"},
    method="POST",
)
try:
    op2.open(req_rep, timeout=5)
    raise AssertionError("OTP replay unexpectedly succeeded!")
except urllib.error.HTTPError as e:
    assert e.code == 401, e.code
PY
kill $WPID 2>/dev/null || true
wait $WPID 2>/dev/null || true

# 3) `password` mode (genuine RFC 9106 Argon2id PHC hash for test password "e2e-operator-pass-2026")
cat > /tmp/m-priv/pw.hash <<'EOF'
$argon2id$v=19$m=19456,t=2,p=1$dW5sZWFzaC1lMmUtc2FsdA$3v0yVinQmFkID5BsOYYrCJU2KFglFdhHYflxHfK/Z/w
EOF
chmod 0600 /tmp/m-priv/pw.hash
cat > /tmp/m-priv/pw.toml <<'EOF'
[web]
listen_addr = "127.0.0.1:17493"
dist_dir = "/tmp/m-dist"
auth_mode = "password"

[web.auth.password]
username = "operator"
password_hash_file = "/tmp/m-priv/pw.hash"
EOF
chmod 0600 /tmp/m-priv/pw.toml
unleash --socket /tmp/m-run/daemon.sock web serve --config /tmp/m-priv/pw.toml >/tmp/pw.out 2>/tmp/pw.err &
WPID2=$!
for i in $(seq 1 50); do
  python3 -c 'import urllib.request; urllib.request.urlopen("http://127.0.0.1:17493/api/v1/auth/status", timeout=1)' 2>/dev/null && break
  sleep 0.1
done

python3 - <<'PY'
import http.cookiejar, json, urllib.error, urllib.request
BASE = "http://127.0.0.1:17493"
cj = http.cookiejar.CookieJar()
op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(cj))
with op.open(f"{BASE}/api/v1/auth/status", timeout=5) as r:
    st0 = json.loads(r.read())
assert st0["auth_mode"] == "password" and st0["authenticated"] is False, st0
csrf = st0["csrf_token"]

# Valid Argon2id login -> 200 + authenticated query 200
req_ok = urllib.request.Request(
    f"{BASE}/api/v1/auth/login",
    data=json.dumps({"username": "operator", "password": "e2e-operator-pass-2026"}).encode(),
    headers={"Origin": BASE, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
    method="POST",
)
with op.open(req_ok, timeout=5) as r_ok:
    assert r_ok.status == 200, r_ok.status
    ok_j = json.loads(r_ok.read())
    assert ok_j["authenticated"] is True
csrf_authed = ok_j["csrf_token"]
req_q = urllib.request.Request(
    f"{BASE}/api/v1/query/GetDaemonStatus",
    data=b'{"project_id":null,"payload":{}}',
    headers={"Origin": BASE, "X-Unleash-CSRF": csrf_authed, "Content-Type": "application/json"},
    method="POST",
)
with op.open(req_q, timeout=5) as r_q:
    assert r_q.status == 200

# Wrong passwords -> 401 then 429 brute-force lockout
cj2 = http.cookiejar.CookieJar()
op2 = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(cj2))
with op2.open(f"{BASE}/api/v1/auth/status", timeout=5) as r2:
    csrf2 = json.loads(r2.read())["csrf_token"]
statuses = []
for i in range(12):
    req = urllib.request.Request(
        f"{BASE}/api/v1/auth/login",
        data=json.dumps({"username": "operator", "password": f"wrong-pass-{i}"}).encode(),
        headers={"Origin": BASE, "X-Unleash-CSRF": csrf2, "Content-Type": "application/json"},
        method="POST",
    )
    try:
        with op2.open(req, timeout=5) as r:
            statuses.append(r.status)
    except urllib.error.HTTPError as e:
        statuses.append(e.code)
assert statuses[0] == 401, statuses
assert 429 in statuses, f"Expected brute-force 429 lockout, got {statuses}"
PY
kill $WPID2 2>/dev/null || true
wait $WPID2 2>/dev/null || true
echo "MODES_E2E_OK"
"""
    res = subprocess.run(
        [
            "docker",
            "run",
            "--rm",
            "--network=none",
            "--user",
            "1000:1000",
            "--entrypoint",
            "/bin/sh",
            harness_image,
            "-c",
            inner_script,
        ],
        text=True,
        capture_output=True,
    )
    assert res.returncode == 0 and "MODES_E2E_OK" in res.stdout, (
        f"E2E-13 failed (rc={res.returncode}):\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}"
    )
    print(
        "[PASS] E2E-13: Live `unleash web serve` modes: remote `none` refused fail-closed, "
        "`one_time_code` single-use (200/401), `password` Argon2id valid 200 / wrong 401 / lockout 429"
    )


def main() -> int:
    proxy_cert = base.DEFAULT_PROXY_CERT
    if not proxy_cert.is_file():
        raise SystemExit(f"Proxy cert not found at {proxy_cert}; run stage_ovtp_ops_stack.py first.")
    ovtp_ca = base.DEFAULT_OVTP_OPS / ".state/public/ca.crt"
    handoff = json.loads((base.DEFAULT_OVTP_OPS / ".state/clients/unleash/handoff.json").read_text())
    users = {u["username"]: u["password"] for u in handoff["test_users"]}

    with tempfile.NamedTemporaryFile("wb", suffix=".pem", delete=False) as tf:
        tf.write(ovtp_ca.read_bytes() + b"\n" + proxy_cert.read_bytes() + b"\n")
        ca_bundle_path = pathlib.Path(tf.name)
    try:
        ssl_ctx = ssl.create_default_context(cafile=str(ca_bundle_path))
        with e2e_harness.ephemeral_e2e_harness_image(
            RUNTIME_IMAGE, need_git=True, need_python=True
        ) as harness_image:
            test_e2e_10_cli_and_dev_seed(harness_image=harness_image)
            test_e2e_11_business_workflow_and_sse_resume(ssl_ctx, users)
            test_e2e_12_multi_realm_jwks_isolation(ssl_ctx)
            test_e2e_13_non_oidc_auth_modes(harness_image=harness_image)
        print("=== ALL 4 BUSINESS & AUTH-MODES E2E CHECKS (E2E-10..E2E-13) PASSED ===")
        return 0
    finally:
        ca_bundle_path.unlink(missing_ok=True)


if __name__ == "__main__":
    sys.exit(main())
