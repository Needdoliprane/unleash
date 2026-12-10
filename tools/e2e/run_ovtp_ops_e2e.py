#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""End-to-end verification suite for the live Unleash stack connected to ovtp-ops.

Tests against the live stack (`https://unleash.ovpt.localhost:17432`) and the live
mutualized Keycloak 26.8.2 (`/Volumes/personal_folder/ovtp-ops`, realm `unleash`):
  1. Unauthenticated SPA + /api/v1/auth/status + strict CSP / single HSTS / nosniff / DENY + 401 guard.
  2. Real OIDC Authorization Code + PKCE S256 login as `unleash-operator` -> `__Host-unleash_session`.
  3. Negative RBAC fail-closed: `unleash-viewer` (no `unleash-operator` role) -> 403, zero cookie.
  4. Negative Cross-Realm isolation: callback / issuer from `ovtp-ops` realm `aifm` strictly rejected.
  5. Negative Invalid CA cert: ephemeral `unleash-web` on `ovtp-identity` with wrong CA fails closed.
  6. Adversarial HTTP hardening: bad Host (421), bad Origin (403), Sec-Fetch-Site cross-site (403),
     missing/bad CSRF (403), forbidden ops (Hello/RecordClaim/RecordObservation/RecordJudgment -> 403),
     unknown op (404), actor_ref injection root & nested (400), consumed OIDC callback replay (401).
  7. Real business journey through `unleash-web` -> `unleashd` SQLite ledger + real-time SSE:
     - Open SSE `/api/v1/events` (`X-Unleash-CSRF`), receive `snapshot_loaded`.
     - Create project via `POST /api/v1/command/CreateProject`, verify live SSE event delivery,
       read back via `POST /api/v1/query/ListProjects` & `GetOverview`.
     - Verify SSE concurrency cap (`max_concurrent_sse_per_session = 8` -> 9th returns 429).
  8. Real OIDC Logout (`POST /api/v1/auth/logout`) -> `Clear-Site-Data`, zero `id_token_hint`,
     follow `end_session_url` on REAL `ovtp-ops` Keycloak 26.8.2 -> clean redirect to
     `https://unleash.ovpt.localhost:17432/`, post-logout session revoked (401).
  9. Zero secret leaks in `unleash-web` and `unleash-proxy` container logs.
"""

from __future__ import annotations

import argparse
import html
import http.client
import http.cookiejar
import json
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
from pathlib import Path

WEB_HOST = "unleash.ovpt.localhost"
WEB_PORT = 17432
WEB_BASE = f"https://{WEB_HOST}:{WEB_PORT}"
SSO_HOST = "sso.ovpt.test"
SSO_PORT = 18440
SSO_ISSUER = f"https://{SSO_HOST}:{SSO_PORT}/realms/unleash"
DEFAULT_OVTP_OPS = Path("/Volumes/personal_folder/ovtp-ops")
DEFAULT_PROXY_CERT = Path("/tmp/unleash-e2e-certs/proxy.crt")


class SniLoopbackHTTPSConnection(http.client.HTTPSConnection):
    """Connect to 127.0.0.1 for sso.ovpt.test while enforcing strict TLS SNI + cert hostname check."""

    def connect(self) -> None:
        connect_host = "127.0.0.1" if self.host == SSO_HOST else self.host
        raw_sock = socket.create_connection((connect_host, self.port), self.timeout)
        self.sock = self._context.wrap_socket(raw_sock, server_hostname=self.host)


class SniLoopbackHTTPSHandler(urllib.request.HTTPSHandler):
    def __init__(self, context: ssl.SSLContext) -> None:
        super().__init__(context=context)

    def https_open(self, req: urllib.request.Request):
        return self.do_open(SniLoopbackHTTPSConnection, req, context=self._context)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def make_opener(ssl_ctx: ssl.SSLContext):
    jar = http.cookiejar.CookieJar()
    opener = urllib.request.build_opener(
        SniLoopbackHTTPSHandler(ssl_ctx),
        urllib.request.HTTPCookieProcessor(jar),
        NoRedirect(),
    )
    return opener, jar


def req_raw(opener, method: str, url: str, headers: dict[str, str] | None = None, body: bytes | None = None):
    req = urllib.request.Request(url, data=body, headers=headers or {}, method=method)
    try:
        resp = opener.open(req, timeout=15)
        return resp.status, resp.headers, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, e.headers, e.read()


def run_keycloak_oidc_login(opener, jar, username: str, password: str):
    st, hdrs, body = req_raw(opener, "GET", f"{WEB_BASE}/api/v1/auth/oidc/login")
    assert st == 302, f"oidc/login expected 302, got {st}: {body[:200]!r}"
    auth_url = hdrs.get("Location")
    assert auth_url and auth_url.startswith(f"{SSO_ISSUER}/protocol/openid-connect/auth"), auth_url
    qs = urllib.parse.parse_qs(urllib.parse.urlparse(auth_url).query)
    assert qs.get("code_challenge_method") == ["S256"], qs
    assert qs.get("client_id") == ["unleash-web"], qs
    assert qs.get("redirect_uri") == [f"{WEB_BASE}/api/v1/auth/oidc/callback"], qs
    assert any(c.name == "__Secure-unleash_oidc_tx" for c in jar), [c.name for c in jar]

    st, hdrs, body = req_raw(opener, "GET", auth_url)
    assert st == 200, f"Keycloak auth form expected 200, got {st}: {body[:200]!r}"
    html_text = body.decode("utf-8", errors="replace")
    m = re.search(r'<form[^>]*id="kc-form-login"[^>]*action="([^"]+)"', html_text)
    if not m:
        m = re.search(r'action="([^"]*login-actions/authenticate[^"]*)"', html_text)
    assert m, "Keycloak login form action not found"
    action_url = html.unescape(m.group(1))
    assert action_url.startswith(f"{SSO_ISSUER}/login-actions/authenticate"), action_url

    form_data = urllib.parse.urlencode({"username": username, "password": password}).encode("utf-8")
    st, hdrs, body = req_raw(
        opener,
        "POST",
        action_url,
        headers={"Content-Type": "application/x-www-form-urlencoded"},
        body=form_data,
    )
    assert st == 302, f"Keycloak authenticate expected 302, got {st}"
    callback_url = hdrs.get("Location")
    assert callback_url and callback_url.startswith(f"{WEB_BASE}/api/v1/auth/oidc/callback"), callback_url

    st, hdrs, body = req_raw(opener, "GET", callback_url)
    return st, hdrs, body, callback_url


def test_invalid_ca_fails_closed(proxy_cert: Path) -> None:
    """Verify unleash-web on ovtp-identity with a WRONG CA cert refuses TLS to Keycloak."""
    wrong_ca = proxy_cert.read_bytes()
    bad_toml = f"""[web]
listen_addr = "127.0.0.1:17499"
public_origin = "{WEB_BASE}"
dist_dir = "/usr/share/unleash-web/dist"
auth_mode = "oidc"
trusted_proxies = ["127.0.0.1/32"]

[web.auth.oidc]
issuer_url = "{SSO_ISSUER}"
client_id = "unleash-web"
client_secret_file = "/tmp/priv/dummy_secret"
ca_cert_file = "/tmp/priv/wrong_ca.crt"
scopes = ["openid", "profile", "email"]
allowed_roles = ["unleash-operator"]
"""
    script = r"""
set -eu
umask 077
mkdir -p /tmp/priv
chmod 0700 /tmp/priv
printf '%s' "dummy-non-secret-ca-probe" > /tmp/priv/dummy_secret
chmod 0600 /tmp/priv/dummy_secret
printf '%s' "$CA_B64" | base64 -d > /tmp/priv/wrong_ca.crt
chmod 0644 /tmp/priv/wrong_ca.crt
printf '%s' "$TOML_B64" | base64 -d > /tmp/priv/bad.toml
/usr/local/bin/unleash --socket /run/unleash/rdv/daemon.sock web serve --config /tmp/priv/bad.toml >/tmp/web.log 2>&1 &
WPID=$!
trap 'kill -TERM "$WPID" 2>/dev/null || true' EXIT
i=0
while [ "$i" -lt 40 ]; do
  if exec 3<>/dev/tcp/127.0.0.1/17499 2>/dev/null; then
    break
  fi
  sleep 0.1
  i=$((i + 1))
done
printf 'GET /api/v1/auth/oidc/login HTTP/1.1\r\nHost: unleash.ovpt.localhost:17432\r\nX-Forwarded-Proto: https\r\nConnection: close\r\n\r\n' >&3
read -r status_line <&3 || status_line=""
exec 3<&- 3>&-
status_code="$(printf '%s' "$status_line" | awk '{print $2}')"
case "$status_code" in
  401|500|502|503)
    echo "INVALID_CA_REJECTED_HTTP=${status_code}"
    ;;
  *)
    echo "UNEXPECTED_STATUS=${status_code} (${status_line})" >&2
    exit 1
    ;;
esac
"""
    import base64

    proc = subprocess.run(
        [
            "docker",
            "run",
            "--rm",
            "--network",
            "ovtp-identity",
            "--user",
            "1000:1000",
            "--read-only",
            "--tmpfs",
            "/tmp:size=16m,mode=1777",
            "-v",
            "unleash-ovtp-ops_unleash_rdv:/run/unleash",
            "-e",
            f"CA_B64={base64.b64encode(wrong_ca).decode()}",
            "-e",
            f"TOML_B64={base64.b64encode(bad_toml.encode()).decode()}",
            "--entrypoint",
            "/bin/bash",
            "ovpt/unleash-runtime:local",
            "-c",
            script,
        ],
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert proc.returncode == 0 and "INVALID_CA_REJECTED_HTTP=" in proc.stdout, (
        f"invalid CA probe failed (rc={proc.returncode}): stdout={proc.stdout!r} stderr={proc.stderr!r}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ovtp-ops", type=Path, default=DEFAULT_OVTP_OPS)
    parser.add_argument("--proxy-cert", type=Path, default=DEFAULT_PROXY_CERT)
    args = parser.parse_args()

    handoff = json.loads((args.ovtp_ops / ".state" / "clients" / "unleash" / "handoff.json").read_text())
    users = {u["username"]: u["password"] for u in handoff["test_users"]}
    client_secret = (args.ovtp_ops / ".state" / "clients" / "unleash" / "unleash_oidc_client_secret").read_text().strip()
    ovtp_ca = (args.ovtp_ops / ".state" / "public" / "ca.crt").read_text()
    proxy_crt = args.proxy_cert.read_text()

    with tempfile.NamedTemporaryFile("w", suffix=".pem", delete=False) as tf:
        tf.write(proxy_crt + "\n" + ovtp_ca)
        ca_bundle_path = Path(tf.name)

    try:
        ssl_ctx = ssl.create_default_context(cafile=str(ca_bundle_path))
        opener, jar = make_opener(ssl_ctx)

        # E2E-01: Unauthenticated SPA + status + single HSTS + strict CSP + 401 guard
        st_spa, hdrs_spa, body_spa = req_raw(opener, "GET", f"{WEB_BASE}/")
        assert st_spa == 200 and b'<div id="root">' in body_spa, (st_spa, body_spa[:120])
        hsts_vals = hdrs_spa.get_all("Strict-Transport-Security") or []
        assert len(hsts_vals) == 1, f"expected single HSTS header, got {hsts_vals}"
        csp = hdrs_spa.get("Content-Security-Policy") or ""
        assert "default-src 'self'" in csp and "frame-ancestors 'none'" in csp, csp
        assert (hdrs_spa.get("X-Content-Type-Options") or "").lower() == "nosniff"
        assert (hdrs_spa.get("X-Frame-Options") or "").upper() == "DENY"

        st, _, body = req_raw(opener, "GET", f"{WEB_BASE}/api/v1/auth/status")
        assert st == 200
        status_unauth = json.loads(body)
        assert status_unauth["auth_mode"] == "oidc" and status_unauth["authenticated"] is False
        assert status_unauth["remote_mode"] is True

        st_401, _, _ = req_raw(
            opener,
            "POST",
            f"{WEB_BASE}/api/v1/query/GetDaemonStatus",
            headers={"Origin": WEB_BASE, "Content-Type": "application/json"},
            body=b'{"project_id":null,"payload":{}}',
        )
        assert st_401 == 401, f"expected 401 unauth, got {st_401}"
        print("[PASS] E2E-01: SPA + strict CSP + single HSTS + /auth/status + 401 unauth guard")

        # E2E-02: Real OIDC PKCE S256 login as `unleash-operator` against ovtp-ops Keycloak 26.8.2
        st, hdrs, body, op_callback_url = run_keycloak_oidc_login(
            opener, jar, "unleash-operator", users["unleash-operator"]
        )
        assert st == 302 and hdrs.get("Location") == "/", (st, hdrs.get("Location"), body[:200])
        session_cookie = next((c for c in jar if c.name == "__Host-unleash_session"), None)
        assert session_cookie is not None and session_cookie.secure, [c.name for c in jar]
        assert not session_cookie.value.startswith("eyJ"), "opaque session token must NOT be a JWT!"

        st, _, body = req_raw(opener, "GET", f"{WEB_BASE}/api/v1/auth/status")
        assert st == 200
        status_auth = json.loads(body)
        assert status_auth["authenticated"] is True and status_auth["auth_mode"] == "oidc"
        assert "oidc:" in (status_auth.get("actor_label") or "")
        assert "access_token" not in body.decode() and "id_token" not in body.decode()
        csrf = status_auth["csrf_token"]
        assert csrf and len(csrf) >= 32
        print(f"[PASS] E2E-02: Real ovtp-ops OIDC PKCE S256 login OK (actor={status_auth['actor_label']}, opaque __Host-unleash_session)")

        # E2E-03: Negative RBAC fail-closed: `unleash-viewer` (no `unleash-operator` role) -> 403
        viewer_opener, viewer_jar = make_opener(ssl_ctx)
        st_v, _, body_v, _ = run_keycloak_oidc_login(
            viewer_opener, viewer_jar, "unleash-viewer", users["unleash-viewer"]
        )
        assert st_v == 403, f"unleash-viewer expected 403, got {st_v}: {body_v[:200]!r}"
        assert not any(c.name == "__Host-unleash_session" for c in viewer_jar), "viewer must NOT get cookie!"
        print("[PASS] E2E-03: Negative RBAC fail-closed (`unleash-viewer` -> 403 Forbidden, zero cookie)")

        # E2E-04: Cross-realm isolation (realm `aifm` issuer / callback rejected by realm `unleash`)
        aifm_opener, aifm_jar = make_opener(ssl_ctx)
        st_disc, _, body_disc = req_raw(aifm_opener, "GET", f"https://{SSO_HOST}:{SSO_PORT}/realms/aifm/.well-known/openid-configuration")
        assert st_disc == 200 and json.loads(body_disc)["issuer"] == f"https://{SSO_HOST}:{SSO_PORT}/realms/aifm"
        # Start a valid unleash-web transaction, then supply cross-realm `iss=aifm` on callback
        st_s, hdrs_s, _ = req_raw(aifm_opener, "GET", f"{WEB_BASE}/api/v1/auth/oidc/login")
        assert st_s == 302
        state_val = urllib.parse.parse_qs(urllib.parse.urlparse(hdrs_s["Location"]).query)["state"][0]
        cross_cb = (
            f"{WEB_BASE}/api/v1/auth/oidc/callback?"
            + urllib.parse.urlencode(
                {
                    "state": state_val,
                    "code": "cross-realm-aifm-forged-code",
                    "iss": f"https://{SSO_HOST}:{SSO_PORT}/realms/aifm",
                }
            )
        )
        st_cross, _, _ = req_raw(aifm_opener, "GET", cross_cb)
        assert st_cross == 401, f"cross-realm callback expected 401, got {st_cross}"
        assert not any(c.name == "__Host-unleash_session" for c in aifm_jar)
        print("[PASS] E2E-04: Cross-realm isolation (`aifm` issuer/code rejected 401, zero cookie)")

        # E2E-05: Invalid CA cert fails closed on `ovtp-identity`
        test_invalid_ca_fails_closed(args.proxy_cert)
        print("[PASS] E2E-05: Invalid CA cert fails closed against https://sso.ovpt.test:18440/realms/unleash")

        # E2E-06: Adversarial HTTP hardening (Host 421, Origin 403, Sec-Fetch-Site 403, CSRF 403,
        #         forbidden ops 403, unknown op 404, actor_ref 400, callback replay 401)
        # 6a. Bad Host via Nginx -> 421
        conn_h = http.client.HTTPSConnection("127.0.0.1", WEB_PORT, context=ssl_ctx, timeout=10)
        conn_h.request("GET", "/api/v1/auth/status", headers={"Host": "evil.example.com"})
        r_h = conn_h.getresponse()
        assert r_h.status == 421, f"bad Host expected 421, got {r_h.status}"
        conn_h.close()

        # 6b. Bad Origin -> 403
        st_o, _, _ = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/query/GetDaemonStatus",
            headers={"Origin": "https://evil.example.com", "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
            body=b'{"project_id":null,"payload":{}}',
        )
        assert st_o == 403, f"bad Origin expected 403, got {st_o}"

        # 6c. Sec-Fetch-Site: cross-site -> 403
        st_sfs, _, _ = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/query/GetDaemonStatus",
            headers={"Origin": WEB_BASE, "Sec-Fetch-Site": "cross-site", "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
            body=b'{"project_id":null,"payload":{}}',
        )
        assert st_sfs == 403, f"cross-site Sec-Fetch-Site expected 403, got {st_sfs}"

        # 6d. Missing/bad CSRF -> 403
        st_csrf, _, _ = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/query/GetDaemonStatus",
            headers={"Origin": WEB_BASE, "X-Unleash-CSRF": "forged-csrf-token", "Content-Type": "application/json"},
            body=b'{"project_id":null,"payload":{}}',
        )
        assert st_csrf == 403, f"bad CSRF expected 403, got {st_csrf}"

        # 6e. 4 forbidden operations -> 403
        for op in ("Hello", "RecordClaim", "RecordObservation", "RecordJudgment"):
            st_f, _, _ = req_raw(
                opener, "POST", f"{WEB_BASE}/api/v1/query/{op}",
                headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
                body=b'{"project_id":null,"payload":{}}',
            )
            assert st_f == 403, f"forbidden op {op} expected 403, got {st_f}"

        # 6f. Unknown op -> 404
        st_u, _, _ = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/query/TotallyUnknownOp",
            headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
            body=b'{"project_id":null,"payload":{}}',
        )
        assert st_u == 404, f"unknown op expected 404, got {st_u}"

        # 6g. Nested actor_ref injection -> 400
        st_ar, _, _ = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/query/GetDaemonStatus",
            headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
            body=b'{"project_id":null,"payload":{"nested":{"actor_ref":"spoof:root"}}}',
        )
        assert st_ar == 400, f"nested actor_ref expected 400, got {st_ar}"

        # 6h. Replay consumed callback -> 401
        st_rep, _, _ = req_raw(opener, "GET", op_callback_url)
        assert st_rep == 401, f"replayed OIDC callback expected 401, got {st_rep}"
        print("[PASS] E2E-06: Adversarial HTTP hardening (Host 421, Origin/SFS/CSRF/4-ops 403, unknown 404, nested actor_ref 400, replay 401)")

        # E2E-07: Real business journey + real-time SSE + SSE concurrency cap
        st_ds, _, body_ds = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/query/GetDaemonStatus",
            headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
            body=b'{"project_id":null,"payload":{}}',
        )
        assert st_ds == 200 and "result" in json.loads(body_ds), (st_ds, body_ds[:200])

        # Open real-time SSE stream in background thread while we mutate daemon via CreateProject
        proj_id = str(uuid.uuid4())
        proj_name = f"e2e-ovtp-project-{proj_id[:8]}"
        sse_events: list[str] = []
        sse_frames: list[dict] = []
        sse_ready = threading.Event()
        sse_project_seen = threading.Event()
        sse_stop = threading.Event()

        def sse_reader():
            req_s = urllib.request.Request(
                f"{WEB_BASE}/api/v1/events",
                headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Accept": "text/event-stream"},
                method="GET",
            )
            with opener.open(req_s, timeout=15) as resp_s:
                assert resp_s.status == 200
                assert "text/event-stream" in (resp_s.headers.get("Content-Type") or "")
                while not sse_stop.is_set():
                    raw_line = resp_s.readline()
                    if not raw_line:
                        break
                    line = raw_line.decode("utf-8", errors="replace")
                    sse_events.append(line)
                    if line.startswith("data: "):
                        frame = json.loads(line[6:].strip())
                        sse_frames.append(frame)
                        kind = frame.get("kind")
                        if kind == "snapshot_loaded":
                            sse_ready.set()
                        elif kind == "events":
                            encoded = json.dumps(frame)
                            if proj_id in encoded or proj_name in encoded:
                                sse_project_seen.set()
                                break

        t_sse = threading.Thread(target=sse_reader, daemon=True)
        t_sse.start()
        assert sse_ready.wait(timeout=10), f"SSE snapshot_loaded not received: {''.join(sse_events)[:300]}"

        # Create real project through unleash-web -> unleashd SQLite ledger
        cmd_id = str(uuid.uuid4())
        create_payload = json.dumps(
            {
                "command_id": cmd_id,
                "project_id": None,
                "aggregate_id": proj_id,
                "expected_revision": 0,
                "payload": {"name": proj_name, "weight": 1},
            }
        ).encode("utf-8")
        st_cp, _, body_cp = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/command/CreateProject",
            headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
            body=create_payload,
        )
        assert st_cp == 200, f"CreateProject expected 200, got {st_cp}: {body_cp[:300]!r}"

        # Read back via ListProjects
        st_lp, _, body_lp = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/query/ListProjects",
            headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
            body=b'{"project_id":null,"payload":{}}',
        )
        assert st_lp == 200 and proj_name in body_lp.decode("utf-8"), (st_lp, body_lp[:300])

        assert sse_project_seen.wait(timeout=8), (
            f"CreateProject incremental SSE event for {proj_id} not delivered! frames={sse_frames!r}"
        )
        sse_stop.set()
        t_sse.join(timeout=5)
        joined_sse = "".join(sse_events)
        assert "id: " in joined_sse and "data: " in joined_sse, joined_sse[:400]
        snap_frame = next((f for f in sse_frames if f.get("kind") == "snapshot_loaded"), None)
        assert snap_frame is not None, sse_frames
        init_seq = int(snap_frame["watermark"]["sequence"])
        ev_frames = [
            f for f in sse_frames
            if f.get("kind") == "events" and (proj_id in json.dumps(f) or proj_name in json.dumps(f))
        ]
        assert ev_frames, f"Missing incremental events frame for {proj_id}: {sse_frames!r}"
        assert int(ev_frames[0]["cursor"]["sequence"]) > init_seq, (init_seq, ev_frames[0]["cursor"])

        # SSE concurrency cap check (max_concurrent_sse_per_session = 8 -> 9th gets 429)
        open_streams = []
        try:
            for _ in range(8):
                r_cap = urllib.request.Request(
                    f"{WEB_BASE}/api/v1/events",
                    headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Accept": "text/event-stream"},
                    method="GET",
                )
                resp_cap = opener.open(r_cap, timeout=10)
                assert resp_cap.status == 200
                open_streams.append(resp_cap)
            st_9th, _, _ = req_raw(
                opener, "GET", f"{WEB_BASE}/api/v1/events",
                headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Accept": "text/event-stream"},
            )
            assert st_9th == 429, f"9th concurrent SSE stream expected 429, got {st_9th}"
        finally:
            for s in open_streams:
                try:
                    s.close()
                except Exception:
                    pass
        print(f"[PASS] E2E-07: Real CreateProject ({proj_id[:8]}) -> SQLite ledger + ListProjects + live SSE + 9th SSE 429 cap")

        # E2E-08: Real OIDC Logout against ovtp-ops Keycloak 26.8.2 (`post.logout.redirect.uris` exact check!)
        st_lo, hdrs_lo, body_lo = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/auth/logout",
            headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf},
        )
        assert st_lo == 200, (st_lo, body_lo)
        assert "cookies" in (hdrs_lo.get("Clear-Site-Data") or "")
        lo_json = json.loads(body_lo)
        end_url = lo_json.get("end_session_url") or ""
        assert end_url.startswith(f"{SSO_ISSUER}/protocol/openid-connect/logout"), end_url
        assert "client_id=unleash-web" in end_url, end_url
        assert "id_token_hint" not in end_url, "id_token_hint must NEVER be exposed to browser!"

        st_kc_lo, hdrs_kc_lo, body_kc_lo = req_raw(opener, "GET", end_url)
        assert st_kc_lo in (200, 302), (
            f"ovtp-ops Keycloak end_session_endpoint rejected end_session_url ({st_kc_lo})! "
            f"url={end_url} body={body_kc_lo[:300]!r}"
        )
        if st_kc_lo == 302:
            lo_loc = hdrs_kc_lo.get("Location") or ""
            assert lo_loc.startswith(WEB_BASE), f"unexpected post-logout redirect: {lo_loc}"

        # Post-logout session revoked (401)
        st_post, _, _ = req_raw(
            opener, "POST", f"{WEB_BASE}/api/v1/query/GetDaemonStatus",
            headers={"Origin": WEB_BASE, "X-Unleash-CSRF": csrf, "Content-Type": "application/json"},
            body=b'{"project_id":null,"payload":{}}',
        )
        assert st_post == 401, f"post-logout query expected 401, got {st_post}"
        print(f"[PASS] E2E-08: Real ovtp-ops OIDC logout OK (zero id_token_hint, Keycloak HTTP {st_kc_lo}, session revoked 401)")

        # E2E-09: Zero secret leakage in container logs (unleashd, unleash-web, unleash-proxy)
        for cname in (
            "unleash-ovtp-ops-unleashd-1",
            "unleash-ovtp-ops-unleash-web-1",
            "unleash-ovtp-ops-unleash-proxy-1",
        ):
            logs = subprocess.check_output(["docker", "logs", cname], stderr=subprocess.STDOUT, text=True)
            for forbidden in (client_secret, users["unleash-operator"], users["unleash-viewer"], "code="):
                assert forbidden not in logs, f"Secret/OAuth leak detected in {cname} logs!"
        print("[PASS] E2E-09: Zero secrets or OAuth codes in unleashd / unleash-web / unleash-proxy logs")

        print("=== ALL 9 LIVE E2E CHECKS ON ovtp-ops STACK PASSED ===")
        return 0
    finally:
        ca_bundle_path.unlink(missing_ok=True)


if __name__ == "__main__":
    sys.exit(main())
