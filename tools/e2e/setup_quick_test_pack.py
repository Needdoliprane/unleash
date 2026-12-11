#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Stage and start the local multi-tenant Unleash Docker Compose stacks
(Principal :17432 + Entreprise A :17434 + Entreprise B :17435) and idempotently
seed realistic projects + ADR-28 provider profiles across Local, K8s DEV, and K8s QA.

Invariants enforced:
- INV-032: 1 `unleashd` authority (`network_mode: none`, UDS 0600, dedicated ledger) per org.
- INV-052: Zero secret/password/token/cookie ever printed or written to Git/config.
- Uses opaque SecretRef via BeginSecretImport -> SetSecretReference -> SetProviderProfile
  for cloud profiles (zero raw secret material).
"""

from __future__ import annotations

import argparse
import hashlib
import html
import http.client
import http.cookiejar
import io
import json
import os
import re
import socket
import ssl
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path
from typing import Any

E2E_DIR = Path(__file__).resolve().parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from stage_ovtp_ops_stack import (  # noqa: E402
    NGINX_IMAGE,
    PROJECT_NAME as PRINCIPAL_PROJECT,
    RUNTIME_IMAGE,
    run,
)

TENANTS_PROJECT = "unleash-ovtp-ops-tenants"
DEFAULT_OVTP_OPS = Path("/Volumes/personal_folder/ovtp-ops")
DEFAULT_CERT_EXPORT = Path("/tmp/unleash-e2e-certs/proxy.crt")
SEED_UUID_NS = uuid.UUID("a29b4510-8e4c-4c32-9b19-10c3e7d50001")

ALL_LOCAL_CONTAINERS = (
    "unleash-ovtp-ops-unleashd-1",
    "unleash-ovtp-ops-unleash-web-1",
    "unleash-ovtp-ops-unleash-proxy-1",
    "unleash-ovtp-ops-tenants-unleashd-a-1",
    "unleash-ovtp-ops-tenants-unleash-web-a-1",
    "unleash-ovtp-ops-tenants-unleash-proxy-a-1",
    "unleash-ovtp-ops-tenants-unleashd-b-1",
    "unleash-ovtp-ops-tenants-unleash-web-b-1",
    "unleash-ovtp-ops-tenants-unleash-proxy-b-1",
)

NETWORK_NONE_CONTAINERS = (
    "unleash-ovtp-ops-unleashd-1",
    "unleash-ovtp-ops-tenants-unleashd-a-1",
    "unleash-ovtp-ops-tenants-unleashd-b-1",
)


def deterministic_uuid(key: str) -> str:
    return str(uuid.uuid5(SEED_UUID_NS, key))


def generate_multi_san_leaf_cert(export_path: Path) -> tuple[bytes, bytes, str]:
    with tempfile.TemporaryDirectory(prefix="unleash-multi-san-tls.") as tmp:
        key_path = Path(tmp) / "tls.key"
        crt_path = Path(tmp) / "tls.crt"
        run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "14",
                "-keyout",
                str(key_path),
                "-out",
                str(crt_path),
                "-subj",
                "/CN=unleash.ovpt.localhost",
                "-addext",
                "subjectAltName=DNS:unleash.ovpt.localhost,DNS:unleash-a.ovpt.localhost,DNS:unleash-b.ovpt.localhost,DNS:localhost,IP:127.0.0.1",
            ],
            capture=True,
        )
        crt_bytes = crt_path.read_bytes()
        key_bytes = key_path.read_bytes()
    export_path.parent.mkdir(parents=True, exist_ok=True)
    export_path.write_bytes(crt_bytes)
    os.chmod(export_path, 0o644)
    fp = hashlib.sha256(crt_bytes).hexdigest()[:16]
    return crt_bytes, key_bytes, fp


def stage_and_start_local_stacks(
    repo: Path,
    ovtp_ops: Path,
    cert_export: Path,
    *,
    reset_data: bool,
) -> None:
    secret_src = ovtp_ops / ".state" / "clients" / "unleash" / "unleash_oidc_client_secret"
    if not secret_src.is_file():
        raise SystemExit(f"Missing local OIDC client secret file: {secret_src}")
    secret_bytes = secret_src.read_bytes().strip()

    crt_bytes, key_bytes, fp = generate_multi_san_leaf_cert(cert_export)
    print(f"[stack] Multi-SAN TLS leaf cert staged (sha256={fp}...) -> {cert_export}", flush=True)

    # Stage all 18 Docker volumes across Principal + Entreprise A + Entreprise B in a single
    # isolated container (`--network none`), preserving SQLite data unless `--reset-data`.
    mounts = {
        "p_data": f"{PRINCIPAL_PROJECT}_unleash_data",
        "p_rdv": f"{PRINCIPAL_PROJECT}_unleash_rdv",
        "p_wc": f"{PRINCIPAL_PROJECT}_unleash_web_config",
        "p_ws": f"{PRINCIPAL_PROJECT}_unleash_web_secrets",
        "p_pc": f"{PRINCIPAL_PROJECT}_unleash_proxy_config",
        "p_pt": f"{PRINCIPAL_PROJECT}_unleash_proxy_tls",
        "a_data": f"{TENANTS_PROJECT}_unleash_a_data",
        "a_rdv": f"{TENANTS_PROJECT}_unleash_a_rdv",
        "a_wc": f"{TENANTS_PROJECT}_unleash_a_web_config",
        "a_ws": f"{TENANTS_PROJECT}_unleash_a_web_secrets",
        "a_pc": f"{TENANTS_PROJECT}_unleash_a_proxy_config",
        "a_pt": f"{TENANTS_PROJECT}_unleash_a_proxy_tls",
        "b_data": f"{TENANTS_PROJECT}_unleash_b_data",
        "b_rdv": f"{TENANTS_PROJECT}_unleash_b_rdv",
        "b_wc": f"{TENANTS_PROJECT}_unleash_b_web_config",
        "b_ws": f"{TENANTS_PROJECT}_unleash_b_web_secrets",
        "b_pc": f"{TENANTS_PROJECT}_unleash_b_proxy_config",
        "b_pt": f"{TENANTS_PROJECT}_unleash_b_proxy_tls",
    }
    tar_files: dict[str, tuple[bytes, int, int, int]] = {
        "p_wc/unleash-web.toml": ((repo / "deploy" / "web" / "unleash-web.ovtp-ops.example.toml").read_bytes(), 0o444, 1000, 1000),
        "p_ws/unleash_oidc_client_secret": (secret_bytes, 0o400, 1000, 1000),
        "p_pc/unleash-ovtp-ops.conf": ((repo / "deploy" / "web" / "nginx-ovtp-ops.conf").read_bytes(), 0o444, 101, 101),
        "p_pt/tls.crt": (crt_bytes, 0o444, 101, 101),
        "p_pt/tls.key": (key_bytes, 0o400, 101, 101),
        "a_wc/unleash-web.toml": ((repo / "deploy" / "web" / "unleash-web.ovtp-ops-a.toml").read_bytes(), 0o444, 1000, 1000),
        "a_ws/unleash_oidc_client_secret": (secret_bytes, 0o400, 1000, 1000),
        "a_pc/unleash-ovtp-ops-a.conf": ((repo / "deploy" / "web" / "nginx-ovtp-ops-a.conf").read_bytes(), 0o444, 101, 101),
        "a_pt/tls.crt": (crt_bytes, 0o444, 101, 101),
        "a_pt/tls.key": (key_bytes, 0o400, 101, 101),
        "b_wc/unleash-web.toml": ((repo / "deploy" / "web" / "unleash-web.ovtp-ops-b.toml").read_bytes(), 0o444, 1000, 1000),
        "b_ws/unleash_oidc_client_secret": (secret_bytes, 0o400, 1000, 1000),
        "b_pc/unleash-ovtp-ops-b.conf": ((repo / "deploy" / "web" / "nginx-ovtp-ops-b.conf").read_bytes(), 0o444, 101, 101),
        "b_pt/tls.crt": (crt_bytes, 0o444, 101, 101),
        "b_pt/tls.key": (key_bytes, 0o400, 101, 101),
    }
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tf:
        for rel, (data, mode, uid, gid) in tar_files.items():
            info = tarfile.TarInfo(name=rel)
            info.size = len(data)
            info.mode = mode
            info.uid = uid
            info.gid = gid
            info.mtime = 0
            tf.addfile(info, io.BytesIO(data))

    reset_flag = "1" if reset_data else "0"
    stage_script = f"""set -eu
RESET_DATA="{reset_flag}"
for d in p_data a_data b_data; do
  if [ "$RESET_DATA" = "1" ]; then
    rm -rf "/v/$d"/* "/v/$d"/.[!.]* "/v/$d"/..?* 2>/dev/null || true
  fi
  mkdir -p "/v/$d/data" "/v/$d/home" "/v/$d/config" "/v/$d/state"
  chown -R 1000:1000 "/v/$d"
  chmod 0700 "/v/$d" "/v/$d/data" "/v/$d/home" "/v/$d/config" "/v/$d/state"
done
for r in p_rdv a_rdv b_rdv; do
  if [ "$RESET_DATA" = "1" ]; then
    rm -rf "/v/$r"/* "/v/$r"/.[!.]* "/v/$r"/..?* 2>/dev/null || true
  fi
  mkdir -p "/v/$r/rdv"
  chown 1000:1000 "/v/$r" "/v/$r/rdv"
  chmod 0700 "/v/$r" "/v/$r/rdv"
done
for s in p_wc p_ws p_pc p_pt a_wc a_ws a_pc a_pt b_wc b_ws b_pc b_pt; do
  rm -rf "/v/$s"/* "/v/$s"/.[!.]* "/v/$s"/..?* 2>/dev/null || true
done
tar -xf - -C /v
for s in p_wc a_wc b_wc; do
  chown -R 1000:1000 "/v/$s"
  chmod 0755 "/v/$s"
  chmod 0444 "/v/$s"/*
done
for s in p_ws a_ws b_ws; do
  chown -R 1000:1000 "/v/$s"
  chmod 0700 "/v/$s"
  chmod 0400 "/v/$s"/*
done
for s in p_pc a_pc b_pc; do
  chown -R 101:101 "/v/$s"
  chmod 0755 "/v/$s"
  chmod 0444 "/v/$s"/*
done
for s in p_pt a_pt b_pt; do
  chown -R 101:101 "/v/$s"
  chmod 0700 "/v/$s"
  chmod 0444 "/v/$s/tls.crt"
  chmod 0400 "/v/$s/tls.key"
done
"""
    stage_cmd = ["docker", "run", "--rm", "-i", "--network", "none", "--user", "0:0"]
    for slot, vol in mounts.items():
        stage_cmd.extend(["-v", f"{vol}:/v/{slot}"])
    stage_cmd.extend(["--entrypoint", "/bin/sh", RUNTIME_IMAGE, "-c", stage_script])
    run(stage_cmd, input_bytes=buf.getvalue())
    print("[stack] Staged all 18 POSIX volumes in single container: OK", flush=True)

    compose_main = repo / "deploy" / "web" / "compose.ovtp-ops.yaml"
    compose_tenants = repo / "deploy" / "web" / "compose.ovtp-ops.tenants.yaml"
    run(["docker", "compose", "-f", str(compose_main), "config", "--quiet"])
    run(["docker", "compose", "-f", str(compose_tenants), "config", "--quiet"])

    run(
        [
            "docker",
            "run",
            "--rm",
            "--network",
            "none",
            "--add-host",
            "unleash-web-a:127.0.0.1",
            "--add-host",
            "unleash-web-b:127.0.0.1",
            "--user",
            "101:101",
            "--read-only",
            "--tmpfs",
            "/tmp:size=16m,mode=1777",
            "-v",
            f"{TENANTS_PROJECT}_unleash_a_proxy_config:/etc/nginx/unleash-a:ro",
            "-v",
            f"{TENANTS_PROJECT}_unleash_a_proxy_tls:/etc/nginx/tls-a:ro",
            "-v",
            f"{TENANTS_PROJECT}_unleash_b_proxy_config:/etc/nginx/unleash-b:ro",
            "-v",
            f"{TENANTS_PROJECT}_unleash_b_proxy_tls:/etc/nginx/tls-b:ro",
            NGINX_IMAGE,
            "/bin/sh",
            "-ec",
            "sed 's|/etc/nginx/unleash/|/etc/nginx/unleash-a/|g; s|/etc/nginx/tls/|/etc/nginx/tls-a/|g' /etc/nginx/unleash-a/unleash-ovtp-ops-a.conf > /tmp/a.conf && nginx -t -c /tmp/a.conf && "
            "sed 's|/etc/nginx/unleash/|/etc/nginx/unleash-b/|g; s|/etc/nginx/tls/|/etc/nginx/tls-b/|g' /etc/nginx/unleash-b/unleash-ovtp-ops-b.conf > /tmp/b.conf && nginx -t -c /tmp/b.conf",
        ]
    )
    print("[stack] Compose configs & native nginx -t (A & B): OK", flush=True)

    # Start / recreate all services in principal & tenants so healthchecks, SAN certs,
    # and UDS sockets bind cleanly while preserving SQLite ledgers (unless --reset-data).
    run(
        [
            "docker",
            "compose",
            "-f",
            str(compose_main),
            "up",
            "-d",
            "--wait",
            "--force-recreate",
        ]
    )
    run(["docker", "compose", "-f", str(compose_tenants), "up", "-d", "--wait", "--force-recreate"])

    # Verify 9/9 containers Up (healthy) and network_mode: none on all 3 daemons
    inspected = run(["docker", "inspect", *ALL_LOCAL_CONTAINERS], capture=True)
    docs = json.loads(inspected.stdout.decode("utf-8"))
    assert len(docs) == 9, f"Expected 9 inspected containers, got {len(docs)}"
    by_name = {d["Name"].lstrip("/"): d for d in docs}
    for cname in ALL_LOCAL_CONTAINERS:
        info = by_name[cname]
        status = info["State"]["Status"]
        health = (info["State"].get("Health") or {}).get("Status")
        assert status == "running" and health == "healthy", (
            f"Container {cname} unhealthy: status={status!r}, health={health!r}"
        )
    for dname in NETWORK_NONE_CONTAINERS:
        net_mode = by_name[dname]["HostConfig"]["NetworkMode"]
        assert net_mode == "none", f"INV-032 violation: {dname} NetworkMode={net_mode!r} != 'none'"
    print("[stack] 9/9 Unleash local containers Up (healthy), 3/3 daemons network_mode=none (INV-032): OK", flush=True)


class SniHTTPSHandler(urllib.request.HTTPSHandler):
    def __init__(self, context: ssl.SSLContext, host_ip_map: dict[str, str]) -> None:
        super().__init__(context=context)
        self._host_ip_map = dict(host_ip_map)

    def https_open(self, req: urllib.request.Request):
        host_ip_map = self._host_ip_map

        class _Bound(http.client.HTTPSConnection):
            def connect(self) -> None:
                target = host_ip_map.get(self.host, self.host)
                raw = socket.create_connection((target, self.port), self.timeout)
                self.sock = self._context.wrap_socket(raw, server_hostname=self.host)

        return self.do_open(_Bound, req, context=self._context)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def make_strict_ssl_context(*pem_files: Path) -> ssl.SSLContext:
    chunks: list[str] = []
    for p in pem_files:
        assert p.is_file(), f"Missing PEM certificate file: {p}"
        chunks.append(p.read_text(encoding="utf-8"))
    ctx = ssl.create_default_context(cadata="\n".join(chunks))
    ctx.check_hostname = True
    ctx.verify_mode = ssl.CERT_REQUIRED
    return ctx


def make_opener(ssl_ctx: ssl.SSLContext, host_ip_map: dict[str, str]):
    jar = http.cookiejar.CookieJar()
    opener = urllib.request.build_opener(
        SniHTTPSHandler(ssl_ctx, host_ip_map),
        urllib.request.HTTPCookieProcessor(jar),
        NoRedirect(),
    )
    return opener, jar


def req_raw(
    opener: urllib.request.OpenerDirector,
    method: str,
    url: str,
    headers: dict[str, str] | None = None,
    body: bytes | None = None,
    timeout: int = 25,
) -> tuple[int, Any, bytes]:
    req = urllib.request.Request(url, data=body, headers=headers or {}, method=method)
    try:
        with opener.open(req, timeout=timeout) as resp:
            return resp.status, resp.headers, resp.read()
    except urllib.error.HTTPError as exc:
        try:
            err_body = exc.read()
        finally:
            exc.close()
        return exc.code, exc.headers, err_body


def oidc_login(
    ssl_ctx: ssl.SSLContext,
    host_ip_map: dict[str, str],
    web_base: str,
    sso_issuer: str,
    username: str,
    password: str,
) -> tuple[urllib.request.OpenerDirector, dict[str, str]]:
    opener, _jar = make_opener(ssl_ctx, host_ip_map)
    st, hdrs, _ = req_raw(opener, "GET", f"{web_base}/api/v1/auth/oidc/login")
    assert st == 302, f"{web_base} /oidc/login expected 302, got {st}"
    auth_url = hdrs.get("Location") or ""
    assert auth_url.startswith(f"{sso_issuer}/protocol/openid-connect/auth")

    st_kc, _, body_kc = req_raw(opener, "GET", auth_url)
    assert st_kc == 200, f"Keycloak login form expected 200, got {st_kc}"
    html_text = body_kc.decode("utf-8", errors="replace")
    m = re.search(r'<form[^>]*id="kc-form-login"[^>]*action="([^"]+)"', html_text)
    if not m:
        m = re.search(r'action="([^"]*login-actions/authenticate[^"]*)"', html_text)
    assert m, "Keycloak login action URL not found"
    action_url = html.unescape(m.group(1))

    form = urllib.parse.urlencode({"username": username, "password": password}).encode("utf-8")
    st_post, hdrs_post, _ = req_raw(
        opener,
        "POST",
        action_url,
        headers={"Content-Type": "application/x-www-form-urlencoded"},
        body=form,
    )
    assert st_post == 302, f"Keycloak login failed for {username}: HTTP {st_post}"
    cb_url = hdrs_post.get("Location") or ""
    assert cb_url.startswith(f"{web_base}/api/v1/auth/oidc/callback")

    st_cb, _, _ = req_raw(opener, "GET", cb_url)
    assert st_cb == 302, f"OIDC callback failed for {username} at {web_base}: HTTP {st_cb}"

    st_s, _, body_s = req_raw(opener, "GET", f"{web_base}/api/v1/auth/status")
    assert st_s == 200
    status_doc = json.loads(body_s.decode("utf-8"))
    assert status_doc.get("authenticated") is True and status_doc.get("csrf_token"), (
        f"Expected authenticated session with csrf_token at {web_base}"
    )
    auth_headers = {
        "Origin": web_base,
        "Sec-Fetch-Site": "same-origin",
        "X-Unleash-CSRF": str(status_doc["csrf_token"]),
        "Content-Type": "application/json",
    }
    return opener, auth_headers


def oidc_logout(opener: urllib.request.OpenerDirector, web_base: str, auth_headers: dict[str, str]) -> None:
    st, _, _ = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/auth/logout",
        headers=auth_headers,
        body=b"{}",
    )
    assert st == 200, f"Logout failed at {web_base}: HTTP {st}"


def verify_local_https_ready(ovtp_ops: Path, cert_export: Path) -> None:
    ssl_ctx = make_strict_ssl_context(ovtp_ops / ".state" / "public" / "ca.crt", cert_export)
    host_ip_map = {
        "unleash.ovpt.localhost": "127.0.0.1",
        "unleash-a.ovpt.localhost": "127.0.0.1",
        "unleash-b.ovpt.localhost": "127.0.0.1",
        "sso.ovpt.test": "127.0.0.1",
    }
    opener, _ = make_opener(ssl_ctx, host_ip_map)
    for base in (
        "https://unleash.ovpt.localhost:17432",
        "https://unleash-a.ovpt.localhost:17434",
        "https://unleash-b.ovpt.localhost:17435",
    ):
        st_root, _, body_root = req_raw(opener, "GET", f"{base}/")
        assert st_root == 200 and "<!doctype html>" in body_root.decode("utf-8", errors="replace").lower(), (
            f"GET {base}/ expected 200 SPA HTML, got {st_root}"
        )
        st_status, _, body_status = req_raw(opener, "GET", f"{base}/api/v1/auth/status")
        assert st_status == 200 and json.loads(body_status.decode("utf-8")).get("auth_mode") == "oidc", (
            f"GET {base}/api/v1/auth/status expected 200 oidc, got {st_status}"
        )
    print("[stack] Verified HTTPS 200 on GET / and GET /api/v1/auth/status for :17432, :17434, :17435")


def query_op(
    opener: urllib.request.OpenerDirector,
    web_base: str,
    auth_headers: dict[str, str],
    op_name: str,
    payload: dict[str, Any] | None = None,
) -> Any:
    st, _, raw = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/{op_name}",
        headers=auth_headers,
        body=json.dumps({"project_id": None, "payload": payload or {}}).encode("utf-8"),
    )
    assert st == 200, f"Query {op_name} at {web_base} failed HTTP {st}: {raw[:240]!r}"
    return json.loads(raw.decode("utf-8")).get("result")


def command_op(
    opener: urllib.request.OpenerDirector,
    web_base: str,
    auth_headers: dict[str, str],
    op_name: str,
    *,
    aggregate_id: str,
    expected_revision: int,
    payload: dict[str, Any],
) -> dict[str, Any]:
    body = json.dumps(
        {
            "command_id": str(uuid.uuid4()),
            "project_id": None,
            "aggregate_id": aggregate_id,
            "expected_revision": expected_revision,
            "payload": payload,
        }
    ).encode("utf-8")
    st, _, raw = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/command/{op_name}",
        headers=auth_headers,
        body=body,
    )
    assert st == 200, f"Command {op_name} at {web_base} failed HTTP {st}: {raw[:320]!r}"
    return json.loads(raw.decode("utf-8"))


def build_adr28_profiles(scope_tag: str, org_slug: str, label_suffix: str) -> list[tuple[str, str, dict[str, Any]]]:
    now_ms = int(time.time() * 1000)
    gemini_label = f"Google Gemini (Cloud){label_suffix}"
    ollama_label = f"Ollama Local (Loopback){label_suffix}"
    vllm_label = f"vLLM Auto-Heberge (Prive){label_suffix}"

    return [
        (
            f"{scope_tag}:profile:gemini",
            gemini_label,
            {
                "provider_kind": "google_gemini",
                "dialect": {"kind": "google_gemini_native", "version": 1},
                "endpoint": "https://generativelanguage.googleapis.com/v1beta",
                "model": "gemini-2.5-flash",
                "locality": "approved_remote",
                "placement_class": "external_cloud",
                "server_management": "user_managed",
                "auth": {
                    "kind": "secret_ref",
                    "secret_ref": f"vault://unleash-demo/{org_slug}/google-gemini-api-key",
                },
                "limits": {
                    "max_inflight": 2,
                    "connect_timeout_ms": 5000,
                    "queue_timeout_ms": 2000,
                    "load_timeout_ms": 30000,
                    "first_token_timeout_ms": 30000,
                    "generation_timeout_ms": 120000,
                },
                "declared_capabilities": ["text"],
                "pricing": {
                    "kind": "user_declared",
                    "stale_policy": "warn",
                    "entry": {
                        "currency": "USD",
                        "input_micros_per_million": 150000,
                        "cached_input_micros_per_million": 37500,
                        "cache_write_micros_per_million": None,
                        "output_micros_per_million": 600000,
                        "observed_at_ms": now_ms - 60_000,
                        "valid_until_ms": now_ms + 90 * 86_400_000,
                        "source_url": None,
                    },
                },
                "extra_headers": {"X-Unleash-Profile-Label": gemini_label},
            },
        ),
        (
            f"{scope_tag}:profile:ollama",
            ollama_label,
            {
                "provider_kind": "ollama",
                "dialect": {"kind": "ollama_chat", "version": 1},
                "endpoint": "http://127.0.0.1:11434",
                "model": "qwen2.5-coder:7b",
                "locality": "local_only",
                "placement_class": "local_loopback",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": {
                    "max_inflight": 1,
                    "connect_timeout_ms": 2000,
                    "queue_timeout_ms": 1000,
                    "load_timeout_ms": 180000,
                    "first_token_timeout_ms": 60000,
                    "generation_timeout_ms": 300000,
                },
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"},
                "extra_headers": {"X-Unleash-Profile-Label": ollama_label},
            },
        ),
        (
            f"{scope_tag}:profile:vllm",
            vllm_label,
            {
                "provider_kind": "vllm",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": f"https://vllm.{org_slug}.internal:8443/v1",
                "model": "qwen2.5-32b-instruct",
                "locality": "approved_remote",
                "placement_class": "self_hosted_private",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": {
                    "max_inflight": 2,
                    "connect_timeout_ms": 5000,
                    "queue_timeout_ms": 2000,
                    "load_timeout_ms": 120000,
                    "first_token_timeout_ms": 60000,
                    "generation_timeout_ms": 300000,
                },
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"},
                "extra_headers": {"X-Unleash-Profile-Label": vllm_label},
            },
        ),
    ]


def seed_instance(
    *,
    label: str,
    scope_tag: str,
    web_base: str,
    sso_issuer: str,
    handoff_path: Path,
    username: str,
    ssl_ctx: ssl.SSLContext,
    host_ip_map: dict[str, str],
    projects: list[tuple[str, int]],
    profiles: list[tuple[str, str, dict[str, Any]]],
) -> None:
    data = json.loads(handoff_path.read_text(encoding="utf-8"))
    users = {u["username"]: u["password"] for u in data.get("test_users", []) if u.get("username") and u.get("password")}
    if username not in users:
        raise SystemExit(f"User {username!r} missing from {handoff_path}")

    opener, auth_headers = oidc_login(ssl_ctx, host_ip_map, web_base, sso_issuer, username, users[username])
    try:
        raw_projects = query_op(opener, web_base, auth_headers, "ListProjects")
        if isinstance(raw_projects, list):
            proj_items = raw_projects
        elif isinstance(raw_projects, dict):
            proj_items = raw_projects.get("projects") or raw_projects.get("items") or []
        else:
            proj_items = []
        existing_project_names = {p.get("name") for p in proj_items if isinstance(p, dict)}

        created_projects = 0
        for pname, weight in projects:
            if pname in existing_project_names:
                continue
            pid = deterministic_uuid(f"{scope_tag}:project:{pname}")
            command_op(
                opener,
                web_base,
                auth_headers,
                "CreateProject",
                aggregate_id=pid,
                expected_revision=0,
                payload={"name": pname, "weight": weight},
            )
            created_projects += 1

        raw_profiles = query_op(opener, web_base, auth_headers, "ListProviderProfiles")
        existing_profiles = (raw_profiles or {}).get("profiles") or []
        existing_labels = {
            (p.get("extra_headers") or {}).get("X-Unleash-Profile-Label")
            for p in existing_profiles
            if isinstance(p, dict) and p.get("subject_status") is None
        }
        existing_tuples = {
            (p.get("provider_kind"), p.get("endpoint"), p.get("model"))
            for p in existing_profiles
            if isinstance(p, dict) and p.get("subject_status") is None
        }

        created_profiles = 0
        for key, plabel, payload in profiles:
            ptup = (payload["provider_kind"], payload["endpoint"], payload["model"])
            if plabel in existing_labels or ptup in existing_tuples:
                continue
            prof_id = deterministic_uuid(key)
            if (payload.get("auth") or {}).get("kind") == "secret_ref":
                opaque_ref = payload["auth"]["secret_ref"]
                import_id = deterministic_uuid(f"{key}:import")
                secret_ref_id = deterministic_uuid(f"{key}:secret_ref")
                command_op(
                    opener,
                    web_base,
                    auth_headers,
                    "BeginSecretImport",
                    aggregate_id=import_id,
                    expected_revision=0,
                    payload={
                        "namespace": "provider",
                        "purpose": "api_key",
                        "secret_kind": "api_key",
                        "target_kind": "provider_profile",
                        "target_id": prof_id,
                        "scope_kind": "user",
                        "scope_id": "default",
                        "client_kind": "cli",
                    },
                )
                command_op(
                    opener,
                    web_base,
                    auth_headers,
                    "SetSecretReference",
                    aggregate_id=secret_ref_id,
                    expected_revision=0,
                    payload={
                        "secret_ref_id": secret_ref_id,
                        "opaque_secret_ref": opaque_ref,
                        "target_kind": "provider_profile",
                        "target_id": prof_id,
                        "scope_kind": "user",
                        "scope_id": "default",
                        "reason": "Demo ADR-28 opaque reference without plaintext secret",
                    },
                )
            command_op(
                opener,
                web_base,
                auth_headers,
                "SetProviderProfile",
                aggregate_id=prof_id,
                expected_revision=0,
                payload=payload,
            )
            created_profiles += 1

        print(
            f"[seed] {label}: total_projects>={len(projects)} (created={created_projects}), "
            f"total_profiles>={len(profiles)} (created={created_profiles}) OK"
        )
    finally:
        oidc_logout(opener, web_base, auth_headers)


def seed_all(ovtp_ops: Path, cert_export: Path, envs: list[str]) -> None:
    if "local" in envs:
        local_ssl = make_strict_ssl_context(ovtp_ops / ".state" / "public" / "ca.crt", cert_export)
        local_map = {
            "unleash.ovpt.localhost": "127.0.0.1",
            "unleash-a.ovpt.localhost": "127.0.0.1",
            "unleash-b.ovpt.localhost": "127.0.0.1",
            "sso.ovpt.test": "127.0.0.1",
        }
        local_handoff = ovtp_ops / ".state" / "clients" / "unleash" / "handoff.json"
        seed_instance(
            label="local:principal(:17432)",
            scope_tag="local-principal",
            web_base="https://unleash.ovpt.localhost:17432",
            sso_issuer="https://sso.ovpt.test:18440/realms/unleash",
            handoff_path=local_handoff,
            username="admin",
            ssl_ctx=local_ssl,
            host_ip_map=local_map,
            projects=[
                ("[Individuel] Espace Personnel Unleash", 2),
                ("[Plateforme] Supervision Globale", 3),
            ],
            profiles=build_adr28_profiles("local-principal", "unleash", ""),
        )
        seed_instance(
            label="local:entreprise-a(:17434)",
            scope_tag="local-ent-a",
            web_base="https://unleash-a.ovpt.localhost:17434",
            sso_issuer="https://sso.ovpt.test:18440/realms/unleash",
            handoff_path=local_handoff,
            username="admin-entreprise-a",
            ssl_ctx=local_ssl,
            host_ip_map=local_map,
            projects=[
                ("[Entreprise A] Astérive — Plateforme Industrielle", 3),
                ("[Entreprise A] Astérive — Veille R&D", 2),
            ],
            profiles=build_adr28_profiles("local-ent-a", "asterive", " - Asterive"),
        )
        seed_instance(
            label="local:entreprise-b(:17435)",
            scope_tag="local-ent-b",
            web_base="https://unleash-b.ovpt.localhost:17435",
            sso_issuer="https://sso.ovpt.test:18440/realms/unleash",
            handoff_path=local_handoff,
            username="admin-entreprise-b",
            ssl_ctx=local_ssl,
            host_ip_map=local_map,
            projects=[
                ("[Entreprise B] Béryl — Audit Conformité", 3),
                ("[Entreprise B] Béryl — Conseil Clients", 2),
            ],
            profiles=build_adr28_profiles("local-ent-b", "beryl", " - Beryl"),
        )

    homelab_dir = Path.home() / "homelab-k8s"
    for env_name, lb_ip in (("dev", "192.168.1.215"), ("qa", "192.168.1.230")):
        if env_name not in envs:
            continue
        ca_file = homelab_dir / "config" / env_name / "ca" / f"homelab-{env_name}-ca.crt"
        k8s_ssl = make_strict_ssl_context(ca_file)
        k8s_map = {
            f"unleash.{env_name}.k8s.home.arpa": lb_ip,
            f"sso.{env_name}.k8s.home.arpa": lb_ip,
        }
        k8s_handoff = ovtp_ops / ".state" / f"k8s-{env_name}" / "clients" / "unleash" / "handoff.json"
        seed_instance(
            label=f"k8s:{env_name}",
            scope_tag=f"k8s-{env_name}",
            web_base=f"https://unleash.{env_name}.k8s.home.arpa",
            sso_issuer=f"https://sso.{env_name}.k8s.home.arpa/realms/unleash",
            handoff_path=k8s_handoff,
            username="admin",
            ssl_ctx=k8s_ssl,
            host_ip_map=k8s_map,
            projects=[
                ("[Unleash] Supervision Plateforme", 3),
                ("[Entreprise A] Astérive — Démonstration", 2),
                ("[Entreprise B] Béryl — Démonstration", 2),
            ],
            profiles=build_adr28_profiles(f"k8s-{env_name}", f"unleash-{env_name}", ""),
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--ovtp-ops", type=Path, default=DEFAULT_OVTP_OPS)
    parser.add_argument("--cert-export", type=Path, default=DEFAULT_CERT_EXPORT)
    parser.add_argument("--reset-data", action="store_true")
    parser.add_argument("--skip-stack", action="store_true")
    parser.add_argument("--skip-seed", action="store_true")
    parser.add_argument("--envs", nargs="+", choices=("local", "dev", "qa"), default=["local", "dev", "qa"])
    args = parser.parse_args()

    repo = args.repo_root.resolve()
    if not args.skip_stack:
        stage_and_start_local_stacks(repo, args.ovtp_ops, args.cert_export, reset_data=args.reset_data)
        verify_local_https_ready(args.ovtp_ops, args.cert_export)

    if not args.skip_seed:
        seed_all(args.ovtp_ops, args.cert_export, list(args.envs))

    print("=== Quick Test Pack setup & seeding complete (zero secrets printed) ===")
    return 0


if __name__ == "__main__":
    sys.exit(main())
