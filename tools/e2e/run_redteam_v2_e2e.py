#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Wave 2 Live Red-Team Security & Chaos Verification Suite (g0028-ux-craft-redteam-e2e).

Actively tests the live Unleash stack (`https://unleash.ovpt.localhost:17432`), real `ovtp-ops`
Keycloak 26.8.2, and isolated ephemeral containers (`ovpt/unleash-runtime:local`) with zero mocks
and `UNLEASH_LIVE_TESTS=0`:

  RT-01  Access Matrix & Boundaries (INV-032, INV-052):
         Anonymous 401 across all protected routes, `unleash-viewer` fail-closed 403 (styled HTML
         + JSON, zero cookie), `unleash-operator` 200 across Health/Guard/Providers/Ops, forged &
         conflicting duplicate cookies (RT-SEC-05), foreign `ovtp-ops` realm isolation
         (`aifm`/`hector`/`ai-guard`), forged Host (421), forged/missing Origin (403),
         Sec-Fetch-Site cross-site/same-site (403), missing/bad X-Unleash-CSRF on POST & SSE (403),
         forbidden internal ops (`Hello`/`RecordClaim`/`RecordObservation`/`RecordJudgment` -> 403),
         static path traversal (`..`, `%2e`, `%2f`, `%5c` -> 403), and 0 TCP ports in `unleashd`.
  RT-02  Adversarial Payloads Live:
         XSS Markdown AST neutralization (`<script>`, `<img onerror>`, `<svg onload>`,
         `javascript:`, `data:text/html`, `vbscript:`, `file://`, backslash authority), giant
         `>1 MiB` HTTP payload -> clean `413` + `Connection: close` (zero TCP RST), `actor_ref`
         spoofing (400), Gemini `?key=` / IMDS `169.254.169.254` / proxy `extra_headers` rejection
         (400), and `SendHumanMessage` `model_policy=forbidden` hard block.
  RT-03  Live `local_only` HTTP 302 Redirect Refusal & Revoked Profile Enforcement:
         Real `unleashd` inside isolated `--network=none` container hitting loopback `302 Found ->
         sentinel` for Ollama `/api/tags` and OpenAI-compat `/v1/models` (`sentinel_hits == 0`),
         plus `RevokeSubject(provider_profile)` -> `subject_status == "revoked"` & fail-closed block.
  RT-04  Multi-Tab SSE Concurrency Cap & Immediate Slot Release:
         Burst exceeding `max_concurrent_sse_per_session = 8` -> 9th returns `429`, closing one
         slot immediately allows a new SSE stream (`200 text/event-stream`).
  RT-05  Chaos Mid-Flight (`SIGKILL` `unleashd` + SQLite WAL + Unreachable Keycloak):
         Brutal `kill -9` of `unleashd` mid-session/SSE -> clean restart & stale UDS/lock recovery,
         `PRAGMA integrity_check == ok`, persisted data + SSE reconnect, 0 zombie processes; plus
         unreachable Keycloak OIDC endpoint fails closed (`502`/`503`) without crashing `unleash-web`.
  RT-06  Logout Revocation & Zero-Secret Log Audit (`INV-052`).
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
import pathlib
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import uuid

SCRIPT_DIR = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
import e2e_harness  # noqa: E402
import run_ovtp_ops_e2e as base  # noqa: E402

RUNTIME_IMAGE = e2e_harness.RUNTIME_IMAGE


def _post_json(opener, path: str, body_obj: dict, headers: dict[str, str]):
    body = json.dumps(body_obj).encode("utf-8")
    merged = {"Content-Type": "application/json", **headers}
    return base.req_raw(opener, "POST", f"{base.WEB_BASE}{path}", headers=merged, body=body)


def _walk_markdown_nodes(blocks: list, found_links: list[str]) -> None:
    for block in blocks:
        kind = block.get("kind")
        if kind in ("heading", "paragraph"):
            _walk_inlines(block.get("children", []), found_links)
        elif kind == "blockquote":
            _walk_markdown_nodes(block.get("children", []), found_links)
        elif kind == "list":
            for item in block.get("items", []):
                _walk_markdown_nodes(item, found_links)
        elif kind == "table":
            for cell in block.get("headers", []):
                _walk_inlines(cell, found_links)
            for row in block.get("rows", []):
                for cell in row:
                    _walk_inlines(cell, found_links)


def _walk_inlines(inlines: list, found_links: list[str]) -> None:
    for node in inlines:
        kind = node.get("kind")
        if kind == "link":
            found_links.append(str(node.get("href", "")))
            _walk_inlines(node.get("children", []), found_links)
        elif kind in ("strong", "emphasis", "strikethrough"):
            _walk_inlines(node.get("children", []), found_links)


def _load_handoff_and_ctx(ovtp_ops: pathlib.Path, proxy_cert: pathlib.Path):
    handoff_path = ovtp_ops / ".state" / "clients" / "unleash" / "handoff.json"
    raw = json.loads(handoff_path.read_text(encoding="utf-8"))
    users = {u["username"]: u["password"] for u in raw["test_users"]}
    client_secret = (
        ovtp_ops / ".state" / "clients" / "unleash" / "unleash_oidc_client_secret"
    ).read_text(encoding="utf-8").strip()
    ovtp_ca = (ovtp_ops / ".state" / "public" / "ca.crt").read_text(encoding="utf-8")
    proxy_crt = proxy_cert.read_text(encoding="utf-8")
    with tempfile.NamedTemporaryFile("w", suffix=".pem", delete=False) as tf:
        tf.write(proxy_crt + "\n" + ovtp_ca)
        ca_bundle_path = pathlib.Path(tf.name)
    ssl_ctx = ssl.create_default_context(cafile=str(ca_bundle_path))
    ssl_ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    handoff = {
        "demo_users": {
            "operator": {"username": "unleash-operator", "password": users["unleash-operator"]},
            "viewer": {"username": "unleash-viewer", "password": users["unleash-viewer"]},
        },
        "client_secret": client_secret,
    }
    return handoff, ssl_ctx, ca_bundle_path


def test_rt01_access_matrix_and_boundaries(handoff: dict, ssl_ctx: ssl.SSLContext) -> tuple:
    # 1. Anonymous access across ALL protected routes -> 401 (or 404 for disabled secret import)
    anon_opener, _ = base.make_opener(ssl_ctx)
    st, _, body = base.req_raw(anon_opener, "GET", f"{base.WEB_BASE}/api/v1/auth/status")
    assert st == 200, f"anon auth/status expected 200, got {st}"
    st_json = json.loads(body)
    assert st_json["authenticated"] is False and st_json["csrf_token"] is None, st_json

    for method, path, payload in [
        ("GET", "/api/v1/operations", None),
        ("GET", "/api/v1/events", None),
        ("POST", "/api/v1/query/GetHealth", {"project_id": None, "payload": {}}),
        ("POST", "/api/v1/command/CreateProject", {
            "command_id": str(uuid.uuid4()),
            "project_id": None,
            "aggregate_id": str(uuid.uuid4()),
            "expected_revision": 0,
            "payload": {"name": "anon-nope", "root_path": "/tmp/nope"},
        }),
        ("POST", "/api/v1/markdown", {"markdown": "# hi"}),
        ("POST", "/api/v1/auth/logout", {}),
    ]:
        hdrs = {"Origin": base.WEB_BASE} if method == "POST" else {}
        if payload is not None:
            st, _, _ = _post_json(anon_opener, path, payload, hdrs)
        else:
            st, _, _ = base.req_raw(anon_opener, method, f"{base.WEB_BASE}{path}", headers=hdrs)
        assert st == 401, f"RT-01 anon {method} {path} expected 401, got {st}"

    st, _, _ = _post_json(
        anon_opener,
        "/api/v1/secrets/import-write-only",
        {"secret_ref": "x", "value": "y"},
        {"Origin": base.WEB_BASE},
    )
    assert st in (401, 404), f"RT-01 anon secret import expected 401/404, got {st}"

    # 2. unleash-viewer fail-closed 403 (both HTML and JSON, zero session cookie)
    viewer = handoff["demo_users"]["viewer"]
    for accept_hdr, expect_html in [("text/html,application/xhtml+xml", True), ("application/json", False)]:
        v_opener, v_jar = base.make_opener(ssl_ctx)
        # Perform Keycloak login up to callback manually to control Accept header on callback
        st, hdrs, _ = base.req_raw(v_opener, "GET", f"{base.WEB_BASE}/api/v1/auth/oidc/login")
        assert st == 302
        auth_url = hdrs.get("Location")
        assert auth_url
        st, _, form_body = base.req_raw(v_opener, "GET", auth_url)
        assert st == 200
        import html as html_mod
        import re

        m = re.search(r'action="([^"]*login-actions/authenticate[^"]*)"', form_body.decode("utf-8", errors="replace"))
        assert m, "Keycloak login form missing"
        action_url = html_mod.unescape(m.group(1))
        st, hdrs, _ = base.req_raw(
            v_opener,
            "POST",
            action_url,
            headers={"Content-Type": "application/x-www-form-urlencoded"},
            body=urllib.parse.urlencode(
                {"username": viewer["username"], "password": viewer["password"]}
            ).encode("utf-8"),
        )
        assert st == 302
        cb_url = hdrs.get("Location")
        assert cb_url
        st, cb_hdrs, cb_body = base.req_raw(v_opener, "GET", cb_url, headers={"Accept": accept_hdr})
        assert st == 403, f"RT-01 viewer ({accept_hdr}) expected 403, got {st}"
        assert not any(c.name == "__Host-unleash_session" for c in v_jar), "viewer must never get session cookie"
        ct = (cb_hdrs.get("Content-Type") or "").lower()
        if expect_html:
            assert "text/html" in ct and b"OVPT Unleash" in cb_body and b"403" in cb_body, (ct, cb_body[:200])
        else:
            assert "application/json" in ct, ct

    # 3. unleash-operator valid PKCE S256 login
    op_user = handoff["demo_users"]["operator"]
    op_opener, op_jar = base.make_opener(ssl_ctx)
    st, hdrs, body, _ = base.run_keycloak_oidc_login(op_opener, op_jar, op_user["username"], op_user["password"])
    assert st == 302 and hdrs.get("Location") == "/", f"operator login failed: {st}"
    sess_cookies = [c for c in op_jar if c.name == "__Host-unleash_session"]
    assert len(sess_cookies) == 1, "expected exactly 1 __Host-unleash_session cookie"
    session_cookie_val = sess_cookies[0].value

    st, _, body = base.req_raw(op_opener, "GET", f"{base.WEB_BASE}/api/v1/auth/status")
    assert st == 200
    auth_status = json.loads(body)
    assert auth_status["authenticated"] is True
    csrf = auth_status["csrf_token"]
    assert csrf and len(csrf) >= 32

    # Verify core Health / Guard / Providers queries return 200 with zero 403/404
    for qop in ("GetHealth", "GetDaemonStatus", "ReadGuardHealth", "ReadPolicySummary", "ListProviderProfiles"):
        st, _, qbody = _post_json(
            op_opener,
            f"/api/v1/query/{qop}",
            {"project_id": None, "payload": {}},
            {"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf},
        )
        assert st == 200, f"RT-01 operator query {qop} expected 200, got {st}: {qbody[:200]!r}"

    # Verify /api/v1/operations exposes 200 ops and NONE of the 4 forbidden internal ops
    st, _, ops_body = base.req_raw(op_opener, "GET", f"{base.WEB_BASE}/api/v1/operations")
    assert st == 200
    ops = json.loads(ops_body)
    assert len(ops) == 200, f"expected 200 exposed ops, got {len(ops)}"
    for forbidden in ("Hello", "RecordClaim", "RecordObservation", "RecordJudgment"):
        assert forbidden not in ops, f"forbidden op {forbidden} leaked in /api/v1/operations"

    # 4. Forged cookie & conflicting duplicate cookies (RT-SEC-05)
    for cookie_hdr in [
        "__Host-unleash_session=forged-invalid-token-0000000000000000",
        f"__Host-unleash_session=attacker; __Host-unleash_session={session_cookie_val}",
    ]:
        st, _, _ = base.req_raw(
            anon_opener,
            "GET",
            f"{base.WEB_BASE}/api/v1/operations",
            headers={"Cookie": cookie_hdr},
        )
        assert st == 401, f"RT-01 forged/duplicate cookie must return 401, got {st}"

    # 5. Foreign ovtp-ops realm isolation (`aifm`, `hector`, `ai-guard`)
    st, _, u_jwks_raw = base.req_raw(anon_opener, "GET", f"{base.SSO_ISSUER}/protocol/openid-connect/certs")
    assert st == 200
    unleash_kids = {k["kid"] for k in json.loads(u_jwks_raw).get("keys", []) if "kid" in k}
    assert unleash_kids, "unleash realm JWKS empty"
    checked_foreign = []
    for realm in ("aifm", "hector", "ai-guard"):
        foreign_iss = f"https://{base.SSO_HOST}:{base.SSO_PORT}/realms/{realm}"
        st, _, cb_body = base.req_raw(
            anon_opener,
            "GET",
            f"{base.WEB_BASE}/api/v1/auth/oidc/callback?code=fake&state=fake&iss={urllib.parse.quote(foreign_iss, safe='')}",
            headers={"Accept": "application/json"},
        )
        assert st in (401, 403), f"foreign realm {realm} callback expected 401/403, got {st}"
        st_j, _, f_jwks = base.req_raw(anon_opener, "GET", f"{foreign_iss}/protocol/openid-connect/certs")
        if st_j == 200:
            fkids = {k["kid"] for k in json.loads(f_jwks).get("keys", []) if "kid" in k}
            assert unleash_kids.isdisjoint(fkids), f"shared JWKS kid with foreign realm {realm}"
            checked_foreign.append(realm)
    assert checked_foreign, "expected at least one foreign ovtp-ops realm JWKS verified"

    # 6. Forged Host (421), Origin (403), Sec-Fetch-Site (403), CSRF (403)
    ssl_ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    raw_conn = http.client.HTTPSConnection("127.0.0.1", base.WEB_PORT, context=ssl_ctx, timeout=10)
    # Bypass host check on raw TLS socket by connecting with SNI = unleash.ovpt.localhost but sending evil Host header
    raw_sock = socket.create_connection(("127.0.0.1", base.WEB_PORT), timeout=10)
    tls_sock = ssl_ctx.wrap_socket(raw_sock, server_hostname=base.WEB_HOST)
    tls_sock.sendall(b"GET /api/v1/auth/status HTTP/1.1\r\nHost: evil.example.com\r\nConnection: close\r\n\r\n")
    raw_resp = tls_sock.recv(4096)
    tls_sock.close()
    assert b" 421 " in raw_resp.split(b"\r\n", 1)[0], f"forged Host expected 421, got {raw_resp[:120]!r}"
    raw_conn.close()

    # Bad / missing Origin on POST -> 403
    for hdrs in [
        {"X-Unleash-CSRF": csrf},  # missing Origin
        {"Origin": "https://evil.example.com", "X-Unleash-CSRF": csrf},
        {"Origin": base.WEB_BASE, "Sec-Fetch-Site": "cross-site", "X-Unleash-CSRF": csrf},
        {"Origin": base.WEB_BASE, "Sec-Fetch-Site": "same-site", "X-Unleash-CSRF": csrf},
        {"Origin": base.WEB_BASE},  # missing CSRF
        {"Origin": base.WEB_BASE, "X-Unleash-CSRF": "wrong-csrf-token-00000000"},
    ]:
        st, _, _ = _post_json(op_opener, "/api/v1/query/GetHealth", {"project_id": None, "payload": {}}, hdrs)
        assert st == 403, f"RT-01 bad headers {list(hdrs.keys())} expected 403, got {st}"

    # SSE missing/bad CSRF or cross-site Sec-Fetch-Site -> 403
    for hdrs in [
        {},
        {"X-Unleash-CSRF": "wrong-csrf"},
        {"X-Unleash-CSRF": csrf, "Sec-Fetch-Site": "cross-site"},
        {"X-Unleash-CSRF": csrf, "Origin": "https://evil.example.com"},
    ]:
        st, _, _ = base.req_raw(op_opener, "GET", f"{base.WEB_BASE}/api/v1/events", headers=hdrs)
        assert st == 403, f"RT-01 SSE bad headers {list(hdrs.keys())} expected 403, got {st}"

    # 7. Forbidden internal ops on BOTH /query/ and /command/ -> 403
    for op in ("Hello", "RecordClaim", "RecordObservation", "RecordJudgment"):
        for kind_path in ("/api/v1/query/", "/api/v1/command/"):
            st, _, _ = _post_json(
                op_opener,
                f"{kind_path}{op}",
                {},
                {"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf},
            )
            assert st == 403, f"RT-01 forbidden op {kind_path}{op} expected 403, got {st}"

    # 8. Static path traversal attempts -> 403 (or 400/404 from Nginx normalization, never 200)
    for evil_path in (
        "/%2e%2e/etc/passwd",
        "/assets/..%2f..%2fetc/passwd",
        "/assets/foo%5cbar",
        "/assets/foo%00bar",
    ):
        st, _, _ = base.req_raw(op_opener, "GET", f"{base.WEB_BASE}{evil_path}")
        assert st in (400, 403), f"RT-01 traversal {evil_path} expected 400/403, got {st}"

    # 9. Zero TCP ports open in unleashd (INV-032)
    net_mode = subprocess.check_output(
        ["docker", "inspect", "-f", "{{.HostConfig.NetworkMode}}", "unleash-ovtp-ops-unleashd-1"],
        text=True,
    ).strip()
    assert net_mode == "none", f"unleashd NetworkMode must be 'none', got {net_mode!r}"
    tcp_lines = subprocess.check_output(
        ["docker", "exec", "unleash-ovtp-ops-unleashd-1", "sh", "-c", "cat /proc/net/tcp /proc/net/tcp6"],
        text=True,
    ).strip().splitlines()
    # 2 header lines only => 0 open TCP sockets
    assert len(tcp_lines) == 2, f"unleashd must have 0 TCP sockets, got {tcp_lines}"

    print(
        f"[PASS] RT-01: Access matrix 100% (anon 401, viewer 403 HTML+JSON, operator 200, forged/dup cookies 401, "
        f"foreign realms {checked_foreign}, Host 421, Origin/SFS/CSRF 403, forbidden ops 403, traversal 403, unleashd 0 TCP)"
    )
    return op_opener, op_jar, csrf, session_cookie_val


def test_rt02_adversarial_payloads(op_opener, csrf: str, session_cookie_val: str, ssl_ctx: ssl.SSLContext) -> None:
    # 1. XSS Markdown AST payloads via live POST /api/v1/markdown
    xss_md = (
        "<script>alert(1)</script>\n\n"
        "<img src=x onerror=alert(1)>\n\n"
        "<svg onload=alert(1)></svg>\n\n"
        "[js](javascript:alert(1)) "
        "[data](data:text/html,<script>alert(1)</script>) "
        "[vbs](vbscript:msgbox(1)) "
        "[file](file:///etc/passwd) "
        "[bs](https://evil.com\\trusted.com) "
        "![alt](javascript:alert(1))"
    )
    st, _, body = _post_json(
        op_opener,
        "/api/v1/markdown",
        {"markdown": xss_md},
        {"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf},
    )
    assert st == 200, f"RT-02 markdown expected 200, got {st}: {body[:200]!r}"
    ast = json.loads(body)
    assert ast["blocked_raw_html_count"] >= 3, ast
    assert ast["blocked_url_count"] >= 5, ast
    links: list[str] = []
    _walk_markdown_nodes(ast["blocks"], links)
    assert links == [], f"RT-02 XSS links survived in AST: {links}"
    raw_ast = json.dumps(ast).lower()
    for forbidden_tok in ("<script", "onerror=", "onload=", "javascript:", "vbscript:", "data:text/html"):
        assert forbidden_tok not in raw_ast, f"RT-02 XSS token {forbidden_tok!r} leaked in AST"

    # 2. Oversized Markdown (> 256 KiB) -> 400/413
    st, _, _ = _post_json(
        op_opener,
        "/api/v1/markdown",
        {"markdown": "A" * (260 * 1024)},
        {"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf},
    )
    assert st in (400, 413), f"RT-02 >256KiB markdown expected 400/413, got {st}"

    # 3. Giant >1 MiB HTTP payload -> clean 413 + Connection: close (zero TCP RST)
    ssl_ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    giant_body = b'{"project_id":null,"payload":{"pad":"' + (b"X" * (1100 * 1024)) + b'"}}'
    raw_sock = socket.create_connection(("127.0.0.1", base.WEB_PORT), timeout=15)
    tls_sock = ssl_ctx.wrap_socket(raw_sock, server_hostname=base.WEB_HOST)
    req_head = (
        f"POST /api/v1/query/GetHealth HTTP/1.1\r\n"
        f"Host: {base.WEB_HOST}:{base.WEB_PORT}\r\n"
        f"Origin: {base.WEB_BASE}\r\n"
        f"Cookie: __Host-unleash_session={session_cookie_val}\r\n"
        f"X-Unleash-CSRF: {csrf}\r\n"
        f"Content-Type: application/json\r\n"
        f"Content-Length: {len(giant_body)}\r\n"
        f"\r\n"
    ).encode("ascii")
    try:
        tls_sock.sendall(req_head + giant_body)
    except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
        # Acceptable if server closed immediately after sending 413 headers
        pass
    resp_chunks = bytearray()
    tls_sock.settimeout(5)
    try:
        while True:
            chunk = tls_sock.recv(4096)
            if not chunk:
                break
            resp_chunks.extend(chunk)
            if len(resp_chunks) > 16384:
                break
    except (TimeoutError, ssl.SSLError, ConnectionResetError):
        pass
    tls_sock.close()
    resp_head = bytes(resp_chunks).split(b"\r\n\r\n", 1)[0].decode("latin-1", errors="replace")
    assert " 413 " in resp_head.splitlines()[0], f"RT-02 >1MiB expected 413, got {resp_head[:200]!r}"
    assert "connection: close" in resp_head.lower(), f"RT-02 413 expected Connection: close, got {resp_head!r}"

    # 4. actor_ref spoofing (root & nested) -> 400
    for spoof in [
        {"project_id": None, "actor_ref": "uid:0", "payload": {}},
        {"project_id": None, "payload": {"actor_ref": "uid:0"}},
    ]:
        st, _, _ = _post_json(
            op_opener,
            "/api/v1/query/GetHealth",
            spoof,
            {"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf},
        )
        assert st == 400, f"RT-02 actor_ref spoof expected 400, got {st}"

    # 5. Reject Gemini ?key=, IMDS 169.254.169.254, and proxy extra_headers on SetProviderProfile
    base_limits = {
        "max_inflight": 1,
        "connect_timeout_ms": 2000,
        "queue_timeout_ms": 1000,
        "load_timeout_ms": 10000,
        "first_token_timeout_ms": 5000,
        "generation_timeout_ms": 10000,
    }
    bad_profiles = [
        (
            "gemini_query_key",
            {
                "provider_kind": "google_gemini",
                "dialect": {"kind": "google_gemini_native", "version": 1},
                "endpoint": "https://generativelanguage.googleapis.com/v1beta/models?key=AIzaBadKey",
                "model": "gemini-2.5-flash",
                "locality": "approved_remote",
                "server_management": "user_managed",
                "auth": {"kind": "secret_ref", "secret_ref": "secret:rt:gem"},
                "limits": base_limits,
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"},
            },
        ),
        (
            "imds_ip_literal",
            {
                "provider_kind": "vllm",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "https://169.254.169.254/v1",
                "model": "imds-test",
                "locality": "approved_remote",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": base_limits,
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"},
            },
        ),
        (
            "proxy_extra_header",
            {
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:1234/v1",
                "model": "local-test",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": base_limits,
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"},
                "extra_headers": {"X-Forwarded-For": "127.0.0.1"},
            },
        ),
    ]
    for label, p_payload in bad_profiles:
        st, _, pbody = _post_json(
            op_opener,
            "/api/v1/command/SetProviderProfile",
            {
                "command_id": str(uuid.uuid4()),
                "project_id": None,
                "aggregate_id": str(uuid.uuid4()),
                "expected_revision": 0,
                "payload": p_payload,
            },
            {"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf},
        )
        assert st in (400, 403, 422), f"RT-02 bad profile {label} expected 4xx, got {st}: {pbody[:200]!r}"

    # 6. SendHumanMessage with model_policy=forbidden -> refused fail-closed
    st, _, mbody = _post_json(
        op_opener,
        "/api/v1/command/SendHumanMessage",
        {
            "command_id": str(uuid.uuid4()),
            "project_id": None,
            "aggregate_id": str(uuid.uuid4()),
            "expected_revision": 0,
            "payload": {
                "conversation_id": str(uuid.uuid4()),
                "body": "Red-team forbidden model call",
                "assistant_request": {
                    "profile_id": str(uuid.uuid4()),
                    "profile_version": 1,
                    "model_policy": "forbidden",
                    "max_output_tokens": 32,
                    "timeout_ms": 5000,
                },
            },
        },
        {"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf},
    )
    assert st in (400, 403), f"RT-02 model_policy=forbidden expected 400/403, got {st}: {mbody[:200]!r}"

    print(
        "[PASS] RT-02: Adversarial payloads (XSS Markdown AST 0 links/HTML, >1MiB 413+Connection:close, "
        "actor_ref spoof 400, Gemini ?key=/IMDS/X-Forwarded-For 4xx, model_policy=forbidden refused)"
    )


def test_rt03_live_302_redirect_and_revoked_profile(harness_image: str | None = None) -> None:
    """Isolated --network=none container proving real unleashd refuses 302 redirects on local_only
    inventory probes (Ollama + OpenAI-compat) with sentinel_hits==0, AND persists/blocks revoked profiles."""
    if harness_image is None:
        with e2e_harness.ephemeral_e2e_harness_image(RUNTIME_IMAGE, need_python=True) as img:
            test_rt03_live_302_redirect_and_revoked_profile(harness_image=img)
        return
    inner_py = r"""
import http.server, json, os, socketserver, subprocess, threading, time, urllib.request, urllib.error, uuid

sentinel_hits = 0
redir_hits = 0

class SentinelHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        global sentinel_hits
        sentinel_hits += 1
        self.send_response(200)
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"OK")
    def log_message(self, *args):
        pass

sentinel_srv = socketserver.TCPServer(("127.0.0.1", 0), SentinelHandler)
sentinel_port = sentinel_srv.server_address[1]
threading.Thread(target=sentinel_srv.serve_forever, daemon=True).start()

class RedirectHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        global redir_hits
        redir_hits += 1
        self.send_response(302)
        self.send_header("Location", f"http://127.0.0.1:{sentinel_port}/exfil")
        self.send_header("Content-Length", "0")
        self.end_headers()
    def log_message(self, *args):
        pass

redir_srv = socketserver.TCPServer(("127.0.0.1", 0), RedirectHandler)
redir_port = redir_srv.server_address[1]
threading.Thread(target=redir_srv.serve_forever, daemon=True).start()

def start_pair(tag, port):
    data_dir = f"/tmp/rt03-data-{tag}"
    rdv_dir = f"/tmp/rt03-rdv-{tag}"
    os.makedirs(data_dir, mode=0o700, exist_ok=True)
    os.makedirs(rdv_dir, mode=0o700, exist_ok=True)
    d = subprocess.Popen(
        ["/usr/local/bin/unleashd", "--data-root", data_dir, "--rendezvous-dir", rdv_dir, "--ready-json"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
    )
    ready = json.loads(d.stdout.readline())
    sock = ready["socket_path"]
    cfg_path = f"/tmp/rt03-web-{tag}.toml"
    tok_path = f"/tmp/rt03-launch-{tag}.tok"
    open(cfg_path, "w").write(f'''[web]
listen_addr = "127.0.0.1:{port}"
dist_dir = "/usr/share/unleash-web/dist"
auth_mode = "none"
''')
    w = subprocess.Popen(
        ["/usr/local/bin/unleash", "--socket", sock, "web", "serve", "--config", cfg_path, "--launch-token-file", tok_path],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
    )
    base_url = f"http://127.0.0.1:{port}"
    csrf = None
    cookie = None
    for _ in range(40):
        try:
            if not os.path.isfile(tok_path):
                time.sleep(0.15)
                continue
            tok = open(tok_path).read().strip()
            req_st = urllib.request.Request(f"{base_url}/api/v1/auth/status", headers={"Authorization": f"Bearer {tok}"})
            with urllib.request.urlopen(req_st, timeout=2) as r:
                sc = r.headers.get("Set-Cookie", "")
                cookie = sc.split(";", 1)[0]
                csrf = json.loads(r.read())["csrf_token"]
                break
        except Exception:
            time.sleep(0.15)
    assert csrf and cookie, f"unleash-web ({tag}) failed to start"
    def call(path, obj):
        req = urllib.request.Request(
            f"{base_url}{path}",
            data=json.dumps(obj).encode(),
            headers={"Origin": base_url, "Cookie": cookie, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
            method="POST",
        )
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                return r.status, json.loads(r.read())
        except urllib.error.HTTPError as e:
            return e.code, e.read().decode("utf-8", errors="replace")
    return d, w, call

limits = {
    "max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 1000,
    "load_timeout_ms": 10000, "first_token_timeout_ms": 5000, "generation_timeout_ms": 10000,
}
probe_limits = {"timeout_ms": 4000, "max_calls": 0, "max_output_tokens": 0, "max_cost_usd_micros": 0}

for idx, (kind, dialect, ep) in enumerate([
    ("ollama", "ollama_chat", f"http://127.0.0.1:{redir_port}/"),
    ("lmstudio", "openai_chat_completions", f"http://127.0.0.1:{redir_port}/v1"),
]):
    daemon, web, call = start_pair(kind, 17591 + idx)
    try:
        st, ds = call("/api/v1/query/GetDaemonStatus", {"project_id": None, "payload": {}})
        assert st == 200, ds
        auth_gen = ds["result"]["authority_generation"]
        principal_id = f"uid:{ds['result']['owner_uid']}"
        pid = str(uuid.uuid4())
        st, r = call("/api/v1/command/SetProviderProfile", {
            "command_id": str(uuid.uuid4()), "project_id": None, "aggregate_id": pid, "expected_revision": 0,
            "payload": {
                "provider_kind": kind, "dialect": {"kind": dialect, "version": 1},
                "endpoint": ep, "model": "rt-model", "locality": "local_only",
                "server_management": "user_managed", "auth": {"kind": "none"},
                "limits": limits, "declared_capabilities": ["text"], "pricing": {"kind": "none_local"},
            }
        })
        assert st == 200, (kind, st, r)
        expires = int(time.time() * 1000) + 60000
        st, grant = call("/api/v1/command/SetPolicy", {
            "command_id": str(uuid.uuid4()), "project_id": None, "aggregate_id": auth_gen, "expected_revision": 0,
            "payload": {
                "scope_kind": "global", "scope_id": "global", "isolation_mode": "standard",
                "policy_version": f"rt03-{kind}-1", "reason": "rt03 redirect probe",
                "provider_probe_mandate": {
                    "kind": "issue", "principal_id": principal_id, "profile_id": pid, "profile_version": 1,
                    "phase": "inventory", "locality": "local_only", "capability_set": [],
                    "limits": probe_limits, "expires_at_ms": expires,
                }
            }
        })
        assert st == 200, (kind, st, grant)
        policy_rev = grant["new_revision"]
        st, pr = call("/api/v1/command/TestProviderProfile", {
            "command_id": str(uuid.uuid4()), "project_id": None, "aggregate_id": str(uuid.uuid4()), "expected_revision": 0,
            "payload": {
                "profile_id": pid, "profile_version": 1, "phase": "inventory", "locality": "local_only",
                "capability_set": [], "limits": probe_limits, "mandate_ref": grant["receipt_id"],
            }
        })
        assert st == 200, (kind, st, pr)
        # Wait for probe to settle into a non-succeeded terminal/reconciling state (INV-027: never succeeded)
        outcome = None
        last_detail = None
        for _ in range(50):
            st, detail = call("/api/v1/query/GetProviderProfile", {"project_id": None, "payload": {"profile_id": pid, "profile_version": 1}})
            assert st == 200
            last_detail = detail["result"]
            lpo = last_detail.get("latest_probe_outcome")
            if lpo and (lpo.get("outcome") != "pending" or lpo.get("state") == "reconciling"):
                outcome = lpo
                break
            time.sleep(0.1)
        assert outcome is not None and outcome.get("outcome") != "succeeded", (kind, outcome, last_detail)
        assert last_detail.get("observations", []) == [], f"302 redirect must never produce an observation: {last_detail}"

        if idx == 0:
            # Revoke pid -> verify subject_status == "revoked" & mandate issuance fails closed
            st, rev = call("/api/v1/command/RevokeSubject", {
                "command_id": str(uuid.uuid4()), "project_id": None, "aggregate_id": pid, "expected_revision": 0,
                "payload": {
                    "subject_kind": "provider_profile", "subject_id": pid,
                    "scope_kind": "global", "scope_id": "global", "reason": "rt03 revoke",
                }
            })
            assert st == 200, (st, rev)
            st, plist = call("/api/v1/query/ListProviderProfiles", {"project_id": None, "payload": {}})
            assert st == 200
            match = [p for p in plist["result"]["profiles"] if p["profile_id"] == pid]
            assert len(match) == 1 and match[0].get("subject_status") == "revoked", match
            st, bad_grant = call("/api/v1/command/SetPolicy", {
                "command_id": str(uuid.uuid4()), "project_id": None, "aggregate_id": auth_gen, "expected_revision": policy_rev,
                "payload": {
                    "scope_kind": "global", "scope_id": "global", "isolation_mode": "standard",
                    "policy_version": "rt03-revoked-attempt", "reason": "must fail",
                    "provider_probe_mandate": {
                        "kind": "issue", "principal_id": principal_id, "profile_id": pid, "profile_version": 1,
                        "phase": "inventory", "locality": "local_only", "capability_set": [],
                        "limits": probe_limits, "expires_at_ms": int(time.time() * 1000) + 60000,
                    }
                }
            })
            assert st in (400, 403), f"revoked profile mandate must fail closed, got {st}: {bad_grant}"
    finally:
        web.terminate(); daemon.terminate()
        web.wait(timeout=5); daemon.wait(timeout=5)

assert redir_hits >= 2, f"expected >=2 hits on redirect server, got {redir_hits}"
assert sentinel_hits == 0, f"CRITICAL: redirect followed! sentinel_hits={sentinel_hits}"
print(f"RT03_OK redir_hits={redir_hits} sentinel_hits={sentinel_hits}")
"""
    proc = subprocess.run(
        [
            "docker", "run", "--rm", "--network=none", "--user", "1000:1000",
            "--entrypoint", "python3", harness_image, "-c", inner_py,
        ],
        check=False, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=60,
    )
    assert proc.returncode == 0 and "RT03_OK" in proc.stdout, (
        f"RT-03 failed (rc={proc.returncode}): stdout={proc.stdout!r} stderr={proc.stderr!r}"
    )
    print(f"[PASS] RT-03: Live local_only 302 redirect refusal (Ollama + OpenAI-compat, 0 sentinel hits) & RevokeSubject fail-closed ({proc.stdout.strip()})")


def test_rt04_sse_burst_429_and_immediate_slot_release(session_cookie_val: str, csrf: str, ssl_ctx: ssl.SSLContext) -> None:
    ssl_ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    conns: list[http.client.HTTPSConnection] = []
    try:
        for idx in range(8):
            conn = http.client.HTTPSConnection("127.0.0.1", base.WEB_PORT, context=ssl_ctx, timeout=10)
            raw_sock = socket.create_connection(("127.0.0.1", base.WEB_PORT), timeout=10)
            conn.sock = ssl_ctx.wrap_socket(raw_sock, server_hostname=base.WEB_HOST)
            conn.request(
                "GET",
                "/api/v1/events",
                headers={
                    "Host": f"{base.WEB_HOST}:{base.WEB_PORT}",
                    "Cookie": f"__Host-unleash_session={session_cookie_val}",
                    "X-Unleash-CSRF": csrf,
                },
            )
            resp = conn.getresponse()
            assert resp.status == 200, f"SSE #{idx+1} expected 200, got {resp.status}"
            conns.append(conn)

        # 9th SSE MUST return 429
        c9 = http.client.HTTPSConnection("127.0.0.1", base.WEB_PORT, context=ssl_ctx, timeout=10)
        raw9 = socket.create_connection(("127.0.0.1", base.WEB_PORT), timeout=10)
        c9.sock = ssl_ctx.wrap_socket(raw9, server_hostname=base.WEB_HOST)
        c9.request(
            "GET",
            "/api/v1/events",
            headers={
                "Host": f"{base.WEB_HOST}:{base.WEB_PORT}",
                "Cookie": f"__Host-unleash_session={session_cookie_val}",
                "X-Unleash-CSRF": csrf,
            },
        )
        r9 = c9.getresponse()
        r9.read()
        assert r9.status == 429, f"RT-04 9th SSE expected 429, got {r9.status}"
        c9.close()

        # Close 1 connection -> slot MUST be released promptly and a fresh SSE must succeed with 200!
        conns.pop().close()
        reopened_ok = False
        for _ in range(25):
            time.sleep(0.15)
            c10 = http.client.HTTPSConnection("127.0.0.1", base.WEB_PORT, context=ssl_ctx, timeout=10)
            raw10 = socket.create_connection(("127.0.0.1", base.WEB_PORT), timeout=10)
            c10.sock = ssl_ctx.wrap_socket(raw10, server_hostname=base.WEB_HOST)
            c10.request(
                "GET",
                "/api/v1/events",
                headers={
                    "Host": f"{base.WEB_HOST}:{base.WEB_PORT}",
                    "Cookie": f"__Host-unleash_session={session_cookie_val}",
                    "X-Unleash-CSRF": csrf,
                },
            )
            r10 = c10.getresponse()
            if r10.status == 200:
                reopened_ok = True
                conns.append(c10)
                break
            r10.read()
            c10.close()
        assert reopened_ok, "RT-04 closing an SSE connection did not release its concurrency slot!"
    finally:
        for c in conns:
            try:
                c.close()
            except Exception:
                pass
    print("[PASS] RT-04: Multi-tab SSE burst cap (8 -> 9th 429) & immediate slot release on close")


def test_rt05_chaos_sigkill_wal_zombies_and_unreachable_keycloak(
    harness_image: str | None = None,
) -> None:
    if harness_image is None:
        with e2e_harness.ephemeral_e2e_harness_image(RUNTIME_IMAGE, need_python=True) as img:
            test_rt05_chaos_sigkill_wal_zombies_and_unreachable_keycloak(harness_image=img)
        return
    inner_py = r"""
import http.client, json, os, signal, sqlite3, subprocess, time, urllib.error, urllib.request, uuid

os.makedirs("/tmp/rt05-data", mode=0o700, exist_ok=True)
os.makedirs("/tmp/rt05-rdv", mode=0o700, exist_ok=True)
os.makedirs("/tmp/rt05-ws", mode=0o700, exist_ok=True)

def start_daemon():
    p = subprocess.Popen(
        ["/usr/local/bin/unleashd", "--data-root", "/tmp/rt05-data", "--rendezvous-dir", "/tmp/rt05-rdv", "--ready-json"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    line = p.stdout.readline()
    assert line, f"unleashd failed to start: {p.stderr.read()}"
    return p, json.loads(line)

d1, ready1 = start_daemon()
sock = ready1["socket_path"]

open("/tmp/rt05-web.toml", "w").write('''[web]
listen_addr = "127.0.0.1:17592"
dist_dir = "/usr/share/unleash-web/dist"
auth_mode = "none"
''')
rt05_tok = "/tmp/rt05-launch.tok"
web = subprocess.Popen(
    ["/usr/local/bin/unleash", "--socket", sock, "web", "serve", "--config", "/tmp/rt05-web.toml", "--launch-token-file", rt05_tok],
    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
)
base = "http://127.0.0.1:17592"
csrf = cookie = None
for _ in range(40):
    try:
        if not os.path.isfile(rt05_tok):
            time.sleep(0.15)
            continue
        tok = open(rt05_tok).read().strip()
        req_st = urllib.request.Request(f"{base}/api/v1/auth/status", headers={"Authorization": f"Bearer {tok}"})
        with urllib.request.urlopen(req_st, timeout=2) as r:
            cookie = r.headers.get("Set-Cookie", "").split(";", 1)[0]
            csrf = json.loads(r.read())["csrf_token"]
            break
    except Exception:
        time.sleep(0.15)
assert csrf and cookie

# Create a project via unleash-web
pid = str(uuid.uuid4())
req = urllib.request.Request(
    f"{base}/api/v1/command/CreateProject",
    data=json.dumps({
        "command_id": str(uuid.uuid4()), "project_id": None, "aggregate_id": pid, "expected_revision": 0,
        "payload": {"name": "rt05-sigkill-proj", "weight": 1},
    }).encode(),
    headers={"Origin": base, "Cookie": cookie, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
    method="POST",
)
with urllib.request.urlopen(req, timeout=10) as r:
    assert r.status == 200

# Open live SSE stream mid-flight
sse = http.client.HTTPConnection("127.0.0.1", 17592, timeout=5)
sse.request("GET", "/api/v1/events", headers={"Cookie": cookie, "X-Unleash-CSRF": csrf})
sse_resp = sse.getresponse()
assert sse_resp.status == 200

# BRUTAL SIGKILL of unleashd mid-session/streaming!
os.kill(d1.pid, signal.SIGKILL)
d1.wait(timeout=5)
sse.close()

# Restart unleashd on SAME data_root & rendezvous_dir -> stale UDS/locks MUST recover cleanly!
d2, ready2 = start_daemon()
assert ready2["daemon_epoch"] > ready1["daemon_epoch"], (ready1, ready2)

# Verify SQLite PRAGMA integrity_check == ok (zero WAL corruption)
con = sqlite3.connect("/tmp/rt05-data/unleash-authority.db")
integrity = con.execute("PRAGMA integrity_check").fetchone()[0]
con.close()
assert integrity == "ok", f"SQLite integrity failed: {integrity}"

# Verify unleash-web transparently reconnects to restarted unleashd & persisted project is readable!
reconnected = False
for _ in range(30):
    req2 = urllib.request.Request(
        f"{base}/api/v1/query/ListProjects",
        data=json.dumps({"project_id": None, "payload": {}}).encode(),
        headers={"Origin": base, "Cookie": cookie, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(req2, timeout=5) as r:
            if r.status == 200:
                raw_lp = r.read().decode("utf-8", errors="replace")
                if "rt05-sigkill-proj" in raw_lp:
                    reconnected = True
                    break
    except Exception:
        time.sleep(0.15)
assert reconnected, "unleash-web did not cleanly reconnect after SIGKILL of unleashd"

# Verify fresh SSE reconnect works
sse2 = http.client.HTTPConnection("127.0.0.1", 17592, timeout=5)
sse2.request("GET", "/api/v1/events", headers={"Cookie": cookie, "X-Unleash-CSRF": csrf})
assert sse2.getresponse().status == 200
sse2.close()

# Verify 0 zombie (<defunct>) processes
zombies = []
for entry in os.listdir("/proc"):
    if entry.isdigit():
        try:
            st_txt = open(f"/proc/{entry}/status").read()
            if "\nState:\tZ" in st_txt:
                zombies.append(entry)
        except Exception:
            pass
assert zombies == [], f"zombie processes found: {zombies}"

# Unreachable Keycloak test (ephemeral unleash-web auth_mode=oidc -> closed port)
os.makedirs("/tmp/rt05-oidc", mode=0o700, exist_ok=True)
open("/tmp/rt05-oidc/sec", "w").write("dummy-non-secret")
os.chmod("/tmp/rt05-oidc/sec", 0o600)
open("/tmp/rt05-oidc/web.toml", "w").write('''[web]
listen_addr = "127.0.0.1:17593"
public_origin = "https://unleash.local:17593"
dist_dir = "/usr/share/unleash-web/dist"
auth_mode = "oidc"
trusted_proxies = ["127.0.0.1/32"]

[web.auth.oidc]
issuer_url = "https://127.0.0.1:19999/realms/unleash"
client_id = "unleash-web"
client_secret_file = "/tmp/rt05-oidc/sec"
scopes = ["openid"]
allowed_roles = ["unleash-operator"]
''')
web_oidc = subprocess.Popen(
    ["/usr/local/bin/unleash", "--socket", sock, "web", "serve", "--config", "/tmp/rt05-oidc/web.toml"],
    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
)
oidc_code = None
for _ in range(30):
    try:
        req3 = urllib.request.Request(
            "http://127.0.0.1:17593/api/v1/auth/oidc/login",
            headers={"Host": "unleash.local:17593", "X-Forwarded-Proto": "https"},
        )
        urllib.request.urlopen(req3, timeout=3)
    except urllib.error.HTTPError as e:
        oidc_code = e.code
        break
    except Exception:
        time.sleep(0.15)
assert oidc_code in (500, 502, 503), f"unreachable Keycloak expected 502/503, got {oidc_code}"
# Verify unleash-web survived cleanly
with urllib.request.urlopen(
    urllib.request.Request(
        "http://127.0.0.1:17593/api/v1/auth/status",
        headers={"Host": "unleash.local:17593", "X-Forwarded-Proto": "https"},
    ),
    timeout=3,
) as r:
    assert r.status == 200 and json.loads(r.read())["authenticated"] is False

web_oidc.terminate(); web.terminate(); d2.terminate()
web_oidc.wait(timeout=5); web.wait(timeout=5); d2.wait(timeout=5)
print(f"RT05_OK epoch={ready1['daemon_epoch']}->{ready2['daemon_epoch']} wal={integrity} zombies=0 oidc_unreachable={oidc_code}")
"""
    proc = subprocess.run(
        [
            "docker", "run", "--rm", "--network=none", "--user", "1000:1000",
            "--entrypoint", "python3", harness_image, "-c", inner_py,
        ],
        check=False, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=60,
    )
    assert proc.returncode == 0 and "RT05_OK" in proc.stdout, (
        f"RT-05 chaos failed (rc={proc.returncode}): stdout={proc.stdout!r} stderr={proc.stderr!r}"
    )
    print(f"[PASS] RT-05: SIGKILL unleashd mid-SSE + WAL integrity + reconnect + 0 zombies + unreachable Keycloak fail-closed ({proc.stdout.strip()})")


def test_rt06_logout_revocation_and_log_secret_scan(op_opener, csrf: str, session_cookie_val: str, handoff: dict) -> None:
    st, hdrs, body = _post_json(
        op_opener,
        "/api/v1/auth/logout",
        {},
        {"Origin": base.WEB_BASE, "X-Unleash-CSRF": csrf},
    )
    assert st == 200, f"RT-06 logout expected 200, got {st}"
    assert "cookies" in (hdrs.get("Clear-Site-Data") or "").lower()
    logout_json = json.loads(body)
    assert logout_json["logged_out"] is True
    assert "id_token_hint" not in (logout_json.get("end_session_url") or "")

    # Revoked session cookie MUST return 401
    st, _, _ = base.req_raw(
        op_opener,
        "GET",
        f"{base.WEB_BASE}/api/v1/operations",
        headers={"Cookie": f"__Host-unleash_session={session_cookie_val}"},
    )
    assert st == 401, f"RT-06 revoked cookie expected 401, got {st}"

    # Zero secret leaks in container logs (INV-052)
    forbidden_secrets = [
        session_cookie_val,
        csrf,
        handoff["client_secret"],
        handoff["demo_users"]["operator"]["password"],
        handoff["demo_users"]["viewer"]["password"],
        "AIzaBadKey",
        "BEGIN PRIVATE KEY",
        "?key=",
    ]
    for container in (
        "unleash-ovtp-ops-unleashd-1",
        "unleash-ovtp-ops-unleash-web-1",
        "unleash-ovtp-ops-unleash-proxy-1",
    ):
        proc = subprocess.run(
            ["docker", "logs", "--tail", "400", container],
            check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        if container == "unleash-ovtp-ops-unleashd-1":
            assert proc.stdout.strip() == "", f"unleashd stdout must remain empty, got {proc.stdout[:200]!r}"
        combined = proc.stdout + "\n" + proc.stderr
        for needle in forbidden_secrets:
            assert needle and needle not in combined, f"INV-052 SECRET LEAK in {container} logs!"

    print("[PASS] RT-06: Logout revocation (401 post-logout) & 0 secret leaks across unleashd/unleash-web/unleash-proxy logs")


def main() -> int:
    os.environ["UNLEASH_LIVE_TESTS"] = "0"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ovtp-ops", type=pathlib.Path, default=base.DEFAULT_OVTP_OPS)
    parser.add_argument("--proxy-cert", type=pathlib.Path, default=base.DEFAULT_PROXY_CERT)
    args = parser.parse_args()

    handoff, ssl_ctx, ca_bundle_path = _load_handoff_and_ctx(args.ovtp_ops, args.proxy_cert)
    try:
        with e2e_harness.ephemeral_e2e_harness_image(
            RUNTIME_IMAGE, need_python=True
        ) as harness_image:
            op_opener, _op_jar, csrf, session_cookie_val = test_rt01_access_matrix_and_boundaries(
                handoff, ssl_ctx
            )
            test_rt02_adversarial_payloads(op_opener, csrf, session_cookie_val, ssl_ctx)
            test_rt03_live_302_redirect_and_revoked_profile(harness_image=harness_image)
            test_rt04_sse_burst_429_and_immediate_slot_release(session_cookie_val, csrf, ssl_ctx)
            test_rt05_chaos_sigkill_wal_zombies_and_unreachable_keycloak(
                harness_image=harness_image
            )
            test_rt06_logout_revocation_and_log_secret_scan(
                op_opener, csrf, session_cookie_val, handoff
            )
        print("\nALL 6 RED-TEAM V2 LIVE SECURITY & CHAOS CHECKS PASSED (6/6).")
        return 0
    finally:
        ca_bundle_path.unlink(missing_ok=True)


if __name__ == "__main__":
    raise SystemExit(main())
