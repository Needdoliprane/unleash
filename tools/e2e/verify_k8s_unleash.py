#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""End-to-end verification suite for OVPT Unleash on Kubernetes (DEV / QA).

Verifies live traffic (zero mocks, strict TLS against the cluster CA only) for
`unleash.<env>.k8s.home.arpa` connected to the mutualized Keycloak 26.8.2 realm
`https://sso.<env>.k8s.home.arpa/realms/unleash`:

  1. K8s resources & isolation (`INV-032`, `INV-052`, PodSecurity):
     - Pod `unleash` Running, 2/2 containers Ready (`unleashd`, `unleash-web`), 0 restarts,
       `automountServiceAccountToken: false`, immutable `@sha256:` imageID.
     - `Certificate/unleash-web-tls` Ready with exact DNS SAN.
     - `PVC/unleash-data` Bound on `truenas-nfs-<env>`.
     - `unleashd`: 0 listening TCP/TCP6 sockets owned by its processes, private UDS
       `/run/unleash-rdv/rdv/daemon.sock` mode `0600`, zero OIDC secret mounts/env,
       local non-NFS FS on `/var/lib/unleash` (`REQ-CORE-001`) + TrueNAS NFS on `/var/lib/unleash-persist`.
     - `unleash-web`: zero access/mount to `unleash-data`/`unleash-local` (`/var/lib/unleash*`).
  2. HTTP -> HTTPS 301 permanent redirect on port 80.
  3. Security headers on `GET /api/v1/auth/status` (single occurrence each:
     `Strict-Transport-Security`, strict `Content-Security-Policy`,
     `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`,
     `Cross-Origin-Opener-Policy: same-origin`, `X-Frame-Options: DENY`;
     absent `X-Powered-By` and absent `Set-Cookie` on unauthenticated status) + 401 guard.
  4. Static SPA assets served cleanly on `GET /` (200 HTML with `<div id="root">`).
  5. Full real OIDC Authorization Code + PKCE S256 login flow as `unleash-operator`:
     - `HttpOnly; Secure; SameSite=Strict; Path=/` opaque `__Host-unleash_session` cookie.
     - `GET /api/v1/auth/status` returns `authenticated: true` with zero OIDC tokens exposed.
     - Replayed OIDC callback rejected (401).
  6. Negative RBAC fail-closed test with `unleash-viewer` (no `unleash-operator` role):
     strictly refused (403), zero session cookie, API stays unauthorized (401).
  7. Authenticated API, SQLite/NFS persistence & CSRF/Origin hardening:
     - CSRF/Origin rejections: missing CSRF (403), bad CSRF (403), foreign Origin (403),
       cross-site `Sec-Fetch-Site` (403).
     - `ListProjects` -> `CreateProject` -> `GetProject` -> `ListProjects` round-trip over
       UDS `0600` to `unleashd` + non-empty SQLite DB persisted on TrueNAS NFS.
  8. Real SSE stream `GET /api/v1/events`: `text/event-stream`, prompt non-buffered delivery
     (`snapshot_loaded` + live event on mutation), clean disconnect without crashing `unleashd`.
  9. Real OIDC logout (`POST /api/v1/auth/logout`) + Keycloak `end_session_url` (zero
     `id_token_hint`) + immediate rejection of the old session cookie (`authenticated: false` / 401).
 10. Zero secret / password / cookie / OAuth code canary leakage across pod container logs.
 11. Optional `--env qa --compare-dev`:
     - Exact same running `imageID` digest (`@sha256:...`) between DEV and QA pods.
     - Distinct cluster CAs, distinct leaf TLS certificates, cross-CA TLS rejection, distinct OIDC secrets.
     - Zero cross-env session leakage: live DEV session cookie rejected on QA.
"""

from __future__ import annotations

import argparse
import hashlib
import html
import http.client
import http.cookiejar
import json
import os
import re
import socket
import ssl
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path
from typing import Any

DEFAULT_HOMELAB_DIR = Path(os.environ.get("HOMELAB_DIR", str(Path.home() / "homelab-k8s")))
DEFAULT_OVTP_OPS_DIR = Path("/Volumes/personal_folder/ovtp-ops")

ENV_DEFAULTS: dict[str, dict[str, str]] = {
    "dev": {
        "web_host": "unleash.dev.k8s.home.arpa",
        "sso_host": "sso.dev.k8s.home.arpa",
        "default_ip": "192.168.1.215",
        "storage_class": "truenas-nfs-dev",
        "ca_rel": "config/dev/ca/homelab-dev-ca.crt",
    },
    "qa": {
        "web_host": "unleash.qa.k8s.home.arpa",
        "sso_host": "sso.qa.k8s.home.arpa",
        "default_ip": "192.168.1.230",
        "storage_class": "truenas-nfs-qa",
        "ca_rel": "config/qa/ca/homelab-qa-ca.crt",
    },
}

SHA256_DIGEST_RE = re.compile(r"@(sha256:[0-9a-f]{64})\b")


def sanitize_url(url: str | None) -> str:
    """Strip query/fragment from a URL before including it in diagnostic messages."""
    if not url:
        return "<none>"
    parsed = urllib.parse.urlsplit(url)
    return urllib.parse.urlunsplit((parsed.scheme, parsed.netloc, parsed.path, "", ""))


def cookie_attributes_only(raw_set_cookie: str) -> str:
    """Return Set-Cookie attributes without the cookie value (never leak tokens)."""
    parts = [p.strip() for p in raw_set_cookie.split(";")]
    if not parts:
        return ""
    name = parts[0].split("=", 1)[0].strip()
    attrs = "; ".join(parts[1:])
    return f"{name}=<REDACTED>; {attrs}" if attrs else f"{name}=<REDACTED>"


def make_strict_ssl_context(ca_file: Path) -> ssl.SSLContext:
    """Build a strict TLS SSLContext pinned to the cluster CA (never disables verification)."""
    assert ca_file.is_file(), f"Missing cluster CA file: {ca_file}"
    ctx = ssl.create_default_context(cafile=str(ca_file))
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.check_hostname = True
    ctx.verify_mode = ssl.CERT_REQUIRED
    return ctx


def resolve_target_ip(hostname: str, explicit_ip: str | None, default_ip: str) -> str:
    """Use explicit --ip if provided, else host resolution (/etc/hosts), else cluster LB IP."""
    if explicit_ip:
        return explicit_ip
    try:
        infos = socket.getaddrinfo(hostname, 443, type=socket.SOCK_STREAM)
        if infos:
            return str(infos[0][4][0])
    except OSError:
        pass
    return default_ip


class SniHTTPSHandler(urllib.request.HTTPSHandler):
    """Connects to mapped cluster LB IP while preserving strict TLS SNI + hostname verification."""

    def __init__(self, context: ssl.SSLContext, host_ip_map: dict[str, str]) -> None:
        super().__init__(context=context)
        self._host_ip_map = dict(host_ip_map)

    def https_open(self, req: urllib.request.Request):
        host_ip_map = self._host_ip_map

        class _BoundSniHTTPSConnection(http.client.HTTPSConnection):
            def connect(self) -> None:
                connect_host = host_ip_map.get(self.host, self.host)
                raw_sock = socket.create_connection((connect_host, self.port), self.timeout)
                self.sock = self._context.wrap_socket(raw_sock, server_hostname=self.host)

        return self.do_open(_BoundSniHTTPSConnection, req, context=self._context)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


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
    timeout: int = 20,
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


def kubectl(
    homelab_dir: Path,
    env: str,
    *args: str,
    check: bool = True,
) -> subprocess.CompletedProcess[str]:
    kube_env = dict(os.environ)
    bin_dir = homelab_dir / "bin"
    kubectl_bin = str(bin_dir / "kubectl") if (bin_dir / "kubectl").is_file() else "kubectl"
    if bin_dir.is_dir():
        kube_env["PATH"] = f"{bin_dir}:{kube_env.get('PATH', '')}"
    kubeconfig = homelab_dir / "credentials" / "kubeconfig"
    if kubeconfig.is_file():
        kube_env["KUBECONFIG"] = str(kubeconfig)
    return subprocess.run(
        [kubectl_bin, "--context", env, *args],
        env=kube_env,
        capture_output=True,
        text=True,
        check=check,
    )


def load_handoff_in_memory(ovtp_ops_dir: Path, env: str) -> tuple[dict[str, str], str | None]:
    """Load test user passwords and optional OIDC client secret strictly in memory."""
    client_dir = ovtp_ops_dir / ".state" / f"k8s-{env}" / "clients" / "unleash"
    handoff_path = client_dir / "handoff.json"
    assert handoff_path.is_file(), f"Missing ovtp-ops handoff file for env={env}: {handoff_path}"
    data = json.loads(handoff_path.read_text(encoding="utf-8"))
    users: dict[str, str] = {}
    for entry in data.get("test_users", []):
        uname = entry.get("username")
        pwd = entry.get("password")
        if isinstance(uname, str) and isinstance(pwd, str) and pwd:
            users[uname] = pwd
    assert "unleash-operator" in users, f"Missing unleash-operator in {handoff_path}"
    assert "unleash-viewer" in users, f"Missing unleash-viewer in {handoff_path}"

    secret_file = client_dir / "unleash_oidc_client_secret"
    client_secret: str | None = None
    if secret_file.is_file():
        val = secret_file.read_text(encoding="utf-8").strip()
        if val:
            client_secret = val
    return users, client_secret


def extract_sha256_digest(image_id: str) -> str:
    m = SHA256_DIGEST_RE.search(image_id or "")
    assert m, f"Container imageID missing immutable @sha256 digest: {image_id!r}"
    return m.group(1)


def get_active_unleash_pod(homelab_dir: Path, env: str) -> dict[str, Any]:
    res = kubectl(
        homelab_dir,
        env,
        "-n",
        "unleash",
        "get",
        "pods",
        "-l",
        "app.kubernetes.io/name=unleash",
        "-o",
        "json",
    )
    items = json.loads(res.stdout).get("items", [])
    active = [p for p in items if p.get("status", {}).get("phase") not in ("Succeeded", "Failed")]
    assert len(active) == 1, f"[{env}] Expected exactly 1 active unleash pod, found {len(active)}"
    return active[0]


def get_pod_container_digests(homelab_dir: Path, env: str) -> tuple[str, dict[str, str]]:
    pod = get_active_unleash_pod(homelab_dir, env)
    pod_name = pod["metadata"]["name"]
    digests: dict[str, str] = {}
    for st in pod.get("status", {}).get("containerStatuses", []):
        digests[st["name"]] = extract_sha256_digest(st.get("imageID", ""))
    assert "unleashd" in digests and "unleash-web" in digests, (
        f"[{env}] Expected unleashd and unleash-web containerStatuses, got {sorted(digests)}"
    )
    return pod_name, digests


def fetch_leaf_cert_sha256(connect_ip: str, hostname: str, ssl_ctx: ssl.SSLContext) -> str:
    ssl_ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    with socket.create_connection((connect_ip, 443), timeout=15) as raw_sock:
        with ssl_ctx.wrap_socket(raw_sock, server_hostname=hostname) as tls_sock:
            der = tls_sock.getpeercert(binary_form=True)
            assert der, f"No peer certificate received from {hostname}"
            return hashlib.sha256(der).hexdigest()


def parse_listening_tcp_inodes(proc_net_text: str) -> list[tuple[int, str]]:
    """Return list of (port, inode) for all TCP sockets in state 0A (LISTEN)."""
    listening: list[tuple[int, str]] = []
    lines = proc_net_text.strip().splitlines()
    for line in lines[1:]:
        cols = line.split()
        if len(cols) < 10:
            continue
        state = cols[3].upper()
        if state != "0A":
            continue
        local_addr = cols[1]
        inode = cols[9]
        if ":" in local_addr:
            port_hex = local_addr.rsplit(":", 1)[1]
            port = int(port_hex, 16)
        else:
            port = -1
        listening.append((port, inode))
    return listening


def verify_k8s_resources_and_isolation(homelab_dir: Path, env: str) -> tuple[str, dict[str, str]]:
    """Check 01: Pod Ready (2/2, 0 restarts), Cert Ready, PVC Bound, INV-032 & INV-052 isolation."""
    cfg = ENV_DEFAULTS[env]
    pod = get_active_unleash_pod(homelab_dir, env)
    pod_name = pod["metadata"]["name"]
    phase = pod.get("status", {}).get("phase")
    assert phase == "Running", f"[{env}] Pod {pod_name} phase={phase}, expected Running"

    pod_spec = pod.get("spec", {})
    assert pod_spec.get("automountServiceAccountToken") is False, (
        f"[{env}] Pod {pod_name} must set automountServiceAccountToken=false"
    )

    c_statuses = {s["name"]: s for s in pod.get("status", {}).get("containerStatuses", [])}
    assert set(c_statuses.keys()) == {"unleashd", "unleash-web"}, (
        f"[{env}] Pod {pod_name} expected 2 containers (unleashd, unleash-web), got {sorted(c_statuses)}"
    )
    digests: dict[str, str] = {}
    for cname, st in c_statuses.items():
        assert st.get("ready") is True, f"[{env}] Container {cname} in {pod_name} is not Ready"
        assert st.get("restartCount", -1) == 0, (
            f"[{env}] Container {cname} in {pod_name} has restartCount={st.get('restartCount')}"
        )
        assert "running" in (st.get("state") or {}), f"[{env}] Container {cname} not in running state"
        digests[cname] = extract_sha256_digest(st.get("imageID", ""))

    # Certificate/unleash-web-tls Ready
    cert = json.loads(
        kubectl(homelab_dir, env, "-n", "unleash", "get", "certificate", "unleash-web-tls", "-o", "json").stdout
    )
    ready_conds = [c for c in cert.get("status", {}).get("conditions", []) if c.get("type") == "Ready"]
    assert ready_conds and ready_conds[0].get("status") == "True", (
        f"[{env}] Certificate/unleash-web-tls is not Ready"
    )
    dns_names = cert.get("spec", {}).get("dnsNames", [])
    assert cfg["web_host"] in dns_names, (
        f"[{env}] Certificate/unleash-web-tls missing DNS SAN {cfg['web_host']}: {dns_names}"
    )

    # PVC/unleash-data Bound
    pvc = json.loads(
        kubectl(homelab_dir, env, "-n", "unleash", "get", "pvc", "unleash-data", "-o", "json").stdout
    )
    assert pvc.get("status", {}).get("phase") == "Bound", (
        f"[{env}] PVC/unleash-data phase={pvc.get('status', {}).get('phase')}, expected Bound"
    )
    assert pvc.get("spec", {}).get("storageClassName") == cfg["storage_class"], (
        f"[{env}] PVC/unleash-data storageClassName={pvc.get('spec', {}).get('storageClassName')!r}, "
        f"expected {cfg['storage_class']!r}"
    )

    # Spec-level isolation (INV-032 & INV-052)
    containers_by_name = {c["name"]: c for c in pod_spec.get("containers", [])}
    unleashd_spec = containers_by_name["unleashd"]
    web_spec = containers_by_name["unleash-web"]

    assert not unleashd_spec.get("ports"), f"[{env}] INV-032: unleashd must declare zero ports"
    for vm in unleashd_spec.get("volumeMounts", []):
        vname = (vm.get("name") or "").lower()
        mpath = (vm.get("mountPath") or "").lower()
        assert "secret" not in vname and "oidc" not in vname, (
            f"[{env}] INV-052: unleashd must not mount OIDC secret volume {vm.get('name')!r}"
        )
        assert "secret" not in mpath and "oidc" not in mpath, (
            f"[{env}] INV-052: unleashd must not mount OIDC secret path {vm.get('mountPath')!r}"
        )
    for ev in unleashd_spec.get("env", []):
        ename = (ev.get("name") or "").upper()
        assert "OIDC_CLIENT_SECRET" not in ename, f"[{env}] INV-052: unleashd env must not expose OIDC secret"
        sec_ref = (ev.get("valueFrom") or {}).get("secretKeyRef")
        assert sec_ref is None, f"[{env}] INV-052: unleashd env must not reference Kubernetes Secret"
    assert not unleashd_spec.get("envFrom"), f"[{env}] INV-052: unleashd must not use envFrom"

    for vm in web_spec.get("volumeMounts", []):
        vname = vm.get("name") or ""
        mpath = vm.get("mountPath") or ""
        assert vname not in ("unleash-data", "unleash-local"), (
            f"[{env}] unleash-web must NEVER mount {vname}"
        )
        assert not mpath.startswith("/var/lib/unleash"), (
            f"[{env}] unleash-web must NEVER mount {mpath}"
        )

    # Runtime verification inside unleashd (100% distroless native CLI, M299 Lot B2):
    # UDS 0600, 0 listening TCP sockets owned by unleashd, zero OIDC secret paths,
    # local non-NFS FS on /var/lib/unleash (REQ-CORE-001), and TrueNAS NFS on /var/lib/unleash-persist.
    exec_d = kubectl(
        homelab_dir,
        env,
        "-n",
        "unleash",
        "exec",
        pod_name,
        "-c",
        "unleashd",
        "--",
        "/usr/local/bin/unleash",
        "--json",
        "runtime",
        "inspect-runtime",
        "--check-mode",
        "/run/unleash-rdv/rdv/daemon.sock:0600",
        "--stat",
        "/run/unleash-rdv/rdv/daemon.sock",
        "--assert-absent",
        "/run/unleash/secrets",
        "--assert-absent",
        "/var/run/oidc-secret-src",
    )
    rt_d = json.loads(exec_d.stdout)
    assert rt_d.get("status") == "ok", f"[{env}] unleashd inspect-runtime failed: {rt_d!r}"

    sock_stat = (rt_d.get("stats") or {}).get("/run/unleash-rdv/rdv/daemon.sock") or {}
    sock_mode = str(sock_stat.get("mode_octal") or "").lstrip("0")
    assert sock_stat.get("exists") is True and sock_stat.get("is_socket") is True and sock_mode == "600", (
        f"[{env}] INV-032: expected /run/unleash-rdv/rdv/daemon.sock mode 0600 socket, got {sock_stat!r}"
    )

    absent_verified = set(rt_d.get("absent_verified") or [])
    for forbidden_secret_path in ("/run/unleash/secrets", "/var/run/oidc-secret-src"):
        assert forbidden_secret_path in absent_verified, (
            f"[{env}] INV-052: {forbidden_secret_path} absence not verified inside unleashd ({rt_d!r})"
        )

    mounts = rt_d.get("mounts") or []
    local_mounts = [m for m in mounts if m.get("mountpoint") == "/var/lib/unleash"]
    assert local_mounts, f"[{env}] REQ-CORE-001: missing local volume mount on /var/lib/unleash"
    local_fstype = str(local_mounts[-1].get("fstype") or "").lower()
    assert local_fstype and not any(bad in local_fstype for bad in ("nfs", "fuse", "cifs", "smb", "9p")), (
        f"[{env}] REQ-CORE-001: /var/lib/unleash must be a local non-NFS FS, got {local_fstype!r}"
    )

    persist_mounts = [m for m in mounts if m.get("mountpoint") == "/var/lib/unleash-persist"]
    assert persist_mounts, f"[{env}] Missing TrueNAS NFS PVC mount on /var/lib/unleash-persist"
    persist_fstype = str(persist_mounts[-1].get("fstype") or "")
    assert "nfs" in persist_fstype.lower(), (
        f"[{env}] Expected NFS mount on /var/lib/unleash-persist, got {persist_mounts[-1]!r}"
    )

    # In a Kubernetes Pod, unleashd and unleash-web share the same network namespace (/proc/net/tcp).
    # Only unleash-web's declared port (7432) may listen in the Pod netns; unleashd itself opens
    # zero TCP sockets (INV-032) and listens exclusively on UDS /run/unleash-rdv/rdv/daemon.sock.
    pod_tcp_listeners = rt_d.get("listening_tcp") or []
    unexpected_tcp = [
        entry for entry in pod_tcp_listeners if int(entry.get("port") or 0) != 7432
    ]
    assert not unexpected_tcp, (
        f"[{env}] INV-032 VIOLATION: unexpected listening TCP sockets in pod netns: {unexpected_tcp}"
    )

    # Runtime verification inside unleash-web (100% distroless): neither /var/lib/unleash nor
    # /var/lib/unleash-persist may exist.
    exec_w = kubectl(
        homelab_dir,
        env,
        "-n",
        "unleash",
        "exec",
        pod_name,
        "-c",
        "unleash-web",
        "--",
        "/usr/local/bin/unleash",
        "--json",
        "runtime",
        "inspect-runtime",
        "--assert-absent",
        "/var/lib/unleash",
        "--assert-absent",
        "/var/lib/unleash-persist",
    )
    rt_w = json.loads(exec_w.stdout)
    absent_w = set(rt_w.get("absent_verified") or [])
    assert rt_w.get("status") == "ok" and {"/var/lib/unleash", "/var/lib/unleash-persist"} <= absent_w, (
        f"[{env}] unleash-web must not have /var/lib/unleash or /var/lib/unleash-persist mounted: {rt_w!r}"
    )

    print(
        f"  [PASS] Check 01 (K8s): pod={pod_name} 2/2 Ready 0 restarts, Cert Ready, PVC Bound "
        f"({cfg['storage_class']}), REQ-CORE-001 (local {local_fstype} /var/lib/unleash + "
        f"{persist_fstype} /var/lib/unleash-persist), INV-032 (unleashd 0 TCP sockets, UDS 0600), "
        "INV-052 (secret/data isolation)"
    )
    return pod_name, digests


def verify_http_redirect(target_ip: str, web_host: str) -> None:
    """Check 02: HTTP -> HTTPS 301 permanent redirect on port 80."""
    conn = http.client.HTTPConnection(target_ip, 80, timeout=15)
    try:
        conn.request("GET", "/", headers={"Host": web_host})
        resp = conn.getresponse()
        resp.read()
        loc = resp.getheader("Location") or ""
        assert resp.status == 301, f"HTTP port 80 expected 301 redirect, got {resp.status}"
        assert loc.startswith(f"https://{web_host}"), (
            f"HTTP port 80 redirect Location expected https://{web_host}..., got {sanitize_url(loc)}"
        )
    finally:
        conn.close()
    print(f"  [PASS] Check 02 (HTTP->HTTPS): port 80 returned 301 -> {sanitize_url(loc)}")


def assert_single_header(hdrs: Any, name: str) -> str:
    vals = hdrs.get_all(name) or []
    assert len(vals) == 1, f"Expected single {name} header, got count={len(vals)}"
    return str(vals[0])


def verify_security_headers_and_spa(opener: urllib.request.OpenerDirector, web_base: str) -> None:
    """Checks 03 & 04: Security headers on /api/v1/auth/status, 401 guard, and SPA GET /."""
    st, hdrs, body = req_raw(opener, "GET", f"{web_base}/api/v1/auth/status")
    assert st == 200, f"GET /api/v1/auth/status expected 200, got {st}"

    hsts = assert_single_header(hdrs, "Strict-Transport-Security")
    assert "max-age=31536000" in hsts and "includesubdomains" in hsts.lower(), (
        f"Weak Strict-Transport-Security header: {hsts!r}"
    )
    csp = assert_single_header(hdrs, "Content-Security-Policy")
    for required_dir in ("default-src 'self'", "frame-ancestors 'none'", "object-src 'none'", "script-src 'self'"):
        assert required_dir in csp, f"CSP missing directive {required_dir!r}: {csp!r}"
    nosniff = assert_single_header(hdrs, "X-Content-Type-Options")
    assert nosniff.lower() == "nosniff", f"Unexpected X-Content-Type-Options: {nosniff!r}"
    refpol = assert_single_header(hdrs, "Referrer-Policy")
    assert refpol.lower() == "no-referrer", f"Unexpected Referrer-Policy: {refpol!r}"
    coop = assert_single_header(hdrs, "Cross-Origin-Opener-Policy")
    assert coop.lower() == "same-origin", f"Unexpected Cross-Origin-Opener-Policy: {coop!r}"
    xfo = assert_single_header(hdrs, "X-Frame-Options")
    assert xfo.upper() == "DENY", f"Unexpected X-Frame-Options: {xfo!r}"

    assert not (hdrs.get_all("X-Powered-By") or []), "X-Powered-By header must be absent"
    assert not (hdrs.get_all("Set-Cookie") or []), (
        "Unauthenticated GET /api/v1/auth/status must NOT emit Set-Cookie"
    )

    status_doc = json.loads(body.decode("utf-8"))
    assert status_doc.get("auth_mode") == "oidc", f"Expected auth_mode=oidc, got {status_doc.get('auth_mode')!r}"
    assert status_doc.get("authenticated") is False, "Unauthenticated status must report authenticated=false"
    assert status_doc.get("remote_mode") is True, "Expected remote_mode=true"

    st_401, _, _ = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers={
            "Origin": web_base,
            "Sec-Fetch-Site": "same-origin",
            "Content-Type": "application/json",
        },
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_401 == 401, f"Unauthenticated POST /api/v1/query/ListProjects expected 401, got {st_401}"
    print(
        "  [PASS] Check 03 (Security headers): single HSTS/CSP/nosniff/no-referrer/COOP/DENY, "
        "no X-Powered-By, no Set-Cookie on unauth status, 401 guard active"
    )

    # Check 04: Static SPA assets on GET /
    st_spa, hdrs_spa, body_spa = req_raw(opener, "GET", f"{web_base}/")
    assert st_spa == 200, f"GET / expected 200, got {st_spa}"
    ctype = (hdrs_spa.get("Content-Type") or "").lower()
    assert "text/html" in ctype, f"GET / expected text/html Content-Type, got {ctype!r}"
    html_lower = body_spa.decode("utf-8", errors="replace").lower()
    assert "<!doctype html>" in html_lower and '<div id="root">' in html_lower, (
        "GET / response does not look like the Unleash SPA HTML shell"
    )
    assert_single_header(hdrs_spa, "Strict-Transport-Security")
    assert_single_header(hdrs_spa, "Content-Security-Policy")
    print(f"  [PASS] Check 04 (SPA): GET / returned 200 text/html ({len(body_spa)} bytes)")


def run_keycloak_oidc_login(
    opener: urllib.request.OpenerDirector,
    jar: http.cookiejar.CookieJar,
    web_base: str,
    sso_issuer: str,
    username: str,
    password: str,
) -> tuple[int, Any, bytes, str, str | None]:
    """Execute full real OIDC Authorization Code + PKCE S256 login flow against Keycloak."""
    st, hdrs, _ = req_raw(opener, "GET", f"{web_base}/api/v1/auth/oidc/login")
    assert st == 302, f"GET /api/v1/auth/oidc/login expected 302, got {st}"
    auth_url = hdrs.get("Location") or ""
    assert auth_url.startswith(f"{sso_issuer}/protocol/openid-connect/auth"), (
        f"Unexpected OIDC auth redirect: {sanitize_url(auth_url)}"
    )

    qs = urllib.parse.parse_qs(urllib.parse.urlparse(auth_url).query)
    assert qs.get("response_type") == ["code"], "OIDC auth URL missing response_type=code"
    assert qs.get("code_challenge_method") == ["S256"], "OIDC auth URL missing PKCE S256"
    assert qs.get("code_challenge") and qs["code_challenge"][0], "OIDC auth URL missing code_challenge"
    assert qs.get("client_id") == ["unleash-web"], "OIDC auth URL unexpected client_id"
    assert qs.get("redirect_uri") == [f"{web_base}/api/v1/auth/oidc/callback"], (
        "OIDC auth URL unexpected redirect_uri"
    )
    assert qs.get("state") and qs.get("nonce"), "OIDC auth URL missing state or nonce"

    tx_set_cookies = [
        sc for sc in (hdrs.get_all("Set-Cookie") or []) if sc.startswith("__Host-unleash_oidc_tx=")
    ]
    assert tx_set_cookies, "OIDC login did not set __Host-unleash_oidc_tx cookie"
    tx_attrs = cookie_attributes_only(tx_set_cookies[0]).lower()
    assert "httponly" in tx_attrs and "secure" in tx_attrs and "samesite=lax" in tx_attrs, (
        f"OIDC tx cookie missing required attributes: {cookie_attributes_only(tx_set_cookies[0])}"
    )
    assert any(c.name == "__Host-unleash_oidc_tx" for c in jar), (
        "CookieJar missing __Host-unleash_oidc_tx"
    )

    # Fetch real Keycloak login form
    st_kc, _, body_kc = req_raw(opener, "GET", auth_url)
    assert st_kc == 200, f"Keycloak login page expected 200, got {st_kc}"
    html_text = body_kc.decode("utf-8", errors="replace")
    m = re.search(r'<form[^>]*id="kc-form-login"[^>]*action="([^"]+)"', html_text)
    if not m:
        m = re.search(r'action="([^"]*login-actions/authenticate[^"]*)"', html_text)
    assert m, "Keycloak login form action URL not found in HTML response"
    action_url = html.unescape(m.group(1))
    assert action_url.startswith(f"{sso_issuer}/login-actions/authenticate"), (
        f"Unexpected Keycloak form action: {sanitize_url(action_url)}"
    )

    # Submit user credentials to Keycloak
    form_data = urllib.parse.urlencode({"username": username, "password": password}).encode("utf-8")
    st_post, hdrs_post, _ = req_raw(
        opener,
        "POST",
        action_url,
        headers={"Content-Type": "application/x-www-form-urlencoded"},
        body=form_data,
    )
    assert st_post == 302, f"Keycloak login POST for {username} expected 302, got {st_post}"
    callback_url = hdrs_post.get("Location") or ""
    assert callback_url.startswith(f"{web_base}/api/v1/auth/oidc/callback"), (
        f"Keycloak login redirect expected callback URL, got {sanitize_url(callback_url)}"
    )
    cb_qs = urllib.parse.parse_qs(urllib.parse.urlparse(callback_url).query)
    oauth_code = cb_qs.get("code", [None])[0]

    # Complete callback against unleash-web
    st_cb, hdrs_cb, body_cb = req_raw(opener, "GET", callback_url)
    return st_cb, hdrs_cb, body_cb, callback_url, oauth_code


def verify_operator_oidc_login(
    opener: urllib.request.OpenerDirector,
    jar: http.cookiejar.CookieJar,
    web_base: str,
    web_host: str,
    sso_issuer: str,
    password: str,
) -> tuple[str, str, str | None]:
    """Check 05: Real OIDC PKCE S256 login as unleash-operator + opaque cookie + replay guard."""
    st_cb, hdrs_cb, _, callback_url, oauth_code = run_keycloak_oidc_login(
        opener, jar, web_base, sso_issuer, "unleash-operator", password
    )
    assert st_cb == 302 and hdrs_cb.get("Location") == "/", (
        f"OIDC callback expected 302 Location=/, got status={st_cb} location={sanitize_url(hdrs_cb.get('Location'))}"
    )

    # Validate raw Set-Cookie flags without ever printing the cookie value
    raw_session_headers = [
        sc
        for sc in (hdrs_cb.get_all("Set-Cookie") or [])
        if sc.startswith("__Host-unleash_session=") and "Max-Age=0" not in sc
    ]
    assert len(raw_session_headers) == 1, (
        f"Expected exactly 1 __Host-unleash_session Set-Cookie header, got {len(raw_session_headers)}"
    )
    attrs_safe = cookie_attributes_only(raw_session_headers[0])
    attrs_lower = attrs_safe.lower()
    for required_attr in ("httponly", "secure", "samesite=strict", "path=/"):
        assert required_attr in attrs_lower, (
            f"Session Set-Cookie missing {required_attr}: {attrs_safe}"
        )

    session_cookie = next((c for c in jar if c.name == "__Host-unleash_session"), None)
    assert session_cookie is not None and session_cookie.secure, (
        "CookieJar missing secure __Host-unleash_session cookie"
    )
    session_token = session_cookie.value or ""
    assert len(session_token) >= 24, "Session cookie token unexpectedly short"
    assert not session_token.startswith("eyJ") and session_token.count(".") < 2, (
        "Session cookie must be opaque, NEVER a JWT!"
    )

    # Confirm authenticated /api/v1/auth/status and zero OIDC tokens leaked to browser
    st_auth, _, body_auth = req_raw(opener, "GET", f"{web_base}/api/v1/auth/status")
    assert st_auth == 200, f"Authenticated /api/v1/auth/status expected 200, got {st_auth}"
    body_text = body_auth.decode("utf-8")
    for forbidden_marker in ("access_token", "id_token", "refresh_token", "eyJhbGci"):
        assert forbidden_marker not in body_text, (
            f"OIDC token marker {forbidden_marker!r} leaked in /api/v1/auth/status response!"
        )
    for c in jar:
        if c.domain.lstrip(".") == web_host:
            cval = c.value or ""
            assert not cval.startswith("eyJ"), (
                f"Cookie {c.name} for {web_host} appears to expose a JWT!"
            )

    status_auth = json.loads(body_text)
    assert status_auth.get("authenticated") is True, "Expected authenticated=true after OIDC login"
    assert status_auth.get("auth_mode") == "oidc", "Expected auth_mode=oidc"
    actor_label = status_auth.get("actor_label") or ""
    assert actor_label.startswith("oidc:"), f"Expected actor_label starting with oidc:, got {actor_label!r}"
    csrf_token = status_auth.get("csrf_token") or ""
    assert len(csrf_token) >= 32, "Missing or weak csrf_token in authenticated /api/v1/auth/status"

    # Replaying the already-consumed OIDC callback must be rejected (401)
    st_replay, _, _ = req_raw(opener, "GET", callback_url)
    assert st_replay == 401, f"Replayed OIDC callback expected 401, got {st_replay}"

    print(
        f"  [PASS] Check 05 (OIDC login): PKCE S256 OK (actor={actor_label}, opaque "
        "__Host-unleash_session HttpOnly/Secure/SameSite=Strict, 0 OIDC tokens exposed, replay->401)"
    )
    return session_token, csrf_token, oauth_code


def verify_viewer_rbac_refused(
    ssl_ctx: ssl.SSLContext,
    host_ip_map: dict[str, str],
    web_base: str,
    sso_issuer: str,
    viewer_password: str,
) -> None:
    """Check 06: Negative RBAC fail-closed test for unleash-viewer (missing unleash-operator role)."""
    viewer_opener, viewer_jar = make_opener(ssl_ctx, host_ip_map)
    st_cb, hdrs_cb, _, _, _ = run_keycloak_oidc_login(
        viewer_opener, viewer_jar, web_base, sso_issuer, "unleash-viewer", viewer_password
    )
    assert st_cb == 403, f"unleash-viewer callback expected 403 Forbidden, got {st_cb}"
    issued_sessions = [
        sc
        for sc in (hdrs_cb.get_all("Set-Cookie") or [])
        if sc.startswith("__Host-unleash_session=") and "Max-Age=0" not in sc
    ]
    assert not issued_sessions, "unleash-viewer must NOT receive a session cookie"
    assert not any(c.name == "__Host-unleash_session" for c in viewer_jar), (
        "unleash-viewer CookieJar must NOT contain __Host-unleash_session"
    )

    st_s, _, body_s = req_raw(viewer_opener, "GET", f"{web_base}/api/v1/auth/status")
    assert st_s == 200 and json.loads(body_s.decode("utf-8")).get("authenticated") is False, (
        "unleash-viewer must remain unauthenticated"
    )
    st_api, _, _ = req_raw(
        viewer_opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers={
            "Origin": web_base,
            "Sec-Fetch-Site": "same-origin",
            "Content-Type": "application/json",
        },
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_api == 401, f"unleash-viewer API call expected 401, got {st_api}"
    print("  [PASS] Check 06 (RBAC negative): unleash-viewer refused (403, zero session cookie, API 401)")


def snapshot_witness(
    root: Path, env: str, project: str, before: list[str] | None = None
) -> dict[str, str]:
    """Observe a named project through IPC and verify its witness inside the published NFS snapshot."""
    pod = get_active_unleash_pod(root, env)
    name, uid = pod["metadata"]["name"], pod["metadata"]["uid"]
    if before and uid == before[0]:
        raise RuntimeError("Pod UID unchanged")
    status = pod["status"]
    if (
        pod["metadata"].get("deletionTimestamp")
        or status.get("phase") != "Running"
        or not any(
            c["type"] == "Ready" and c["status"] == "True"
            for c in status.get("conditions", [])
        )
    ):
        raise RuntimeError("Pod not ready")
    if not any(
        c["name"] == "init-unleashd-dirs"
        and c["state"].get("terminated", {}).get("exitCode") == 0
        for c in status.get("initContainerStatuses", [])
    ):
        raise RuntimeError("No successful snapshot init")

    prefix = ("--request-timeout=10s", "-n", "unleash", "exec", name, "-c", "unleashd", "--")
    cli = (
        *prefix,
        "/usr/local/bin/unleash",
        "--socket",
        "/run/unleash-rdv/rdv/daemon.sock",
        "--timeout-ms",
        "3000",
        "--json",
    )
    state = json.loads(kubectl(root, env, *cli, "status").stdout)
    response = json.loads(kubectl(root, env, *cli, "project", "show", project).stdout)
    row = response["result"]
    if row["project_id"] != project or state["stream_id"] != response["watermark"]["stream_id"]:
        raise RuntimeError("Unexpected project or stream in witness")
    inspect_persist_cmd = (
        *prefix,
        "/usr/local/bin/unleash",
        "--json",
        "runtime",
        "inspect-persist",
        "--persist-dir",
        "/var/lib/unleash-persist",
        "--require-nfs",
        "--expect-needle",
        project,
        "--require-needle",
    )
    deadline = time.monotonic() + 75
    while True:
        probe_res = kubectl(root, env, *inspect_persist_cmd, check=False)
        if probe_res.returncode == 0 and probe_res.stdout.strip():
            persist_doc = json.loads(probe_res.stdout)
            if (
                persist_doc.get("status") == "ok"
                and (persist_doc.get("mount") or {}).get("is_nfs") is True
                and persist_doc.get("db_exists") is True
                and int(persist_doc.get("db_size_bytes") or 0) > 0
                and persist_doc.get("needle_found") is True
            ):
                break
        if time.monotonic() >= deadline:
            raise RuntimeError("Missing NFS snapshot witness")
        time.sleep(2)
    if get_active_unleash_pod(root, env)["metadata"]["uid"] != uid:
        raise RuntimeError("Pod UID changed during observation")
    fields = [
        env,
        before[0] if before else uid,
        state["authority_generation"],
        state["stream_id"],
        project,
        row["name"],
        row["created_at_ms"],
    ]
    digest = hashlib.sha256(json.dumps(fields).encode()).hexdigest()
    if before and digest != before[1]:
        raise RuntimeError("Restored witness differs from original")
    return {"project_id": project, "pod_uid": uid, "digest": digest}


def verify_api_csrf_and_persistence(
    homelab_dir: Path,
    env: str,
    pod_name: str,
    opener: urllib.request.OpenerDirector,
    web_base: str,
    csrf_token: str,
) -> str:
    """Check 07: CSRF/Origin rejection + ListProjects/CreateProject/GetProject + NFS SQLite."""
    auth_headers = {
        "Origin": web_base,
        "Sec-Fetch-Site": "same-origin",
        "X-Unleash-CSRF": csrf_token,
        "Content-Type": "application/json",
    }

    # Negative CSRF & Origin checks
    st_no_csrf, _, _ = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers={
            "Origin": web_base,
            "Sec-Fetch-Site": "same-origin",
            "Content-Type": "application/json",
        },
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_no_csrf == 403, f"Missing X-Unleash-CSRF expected 403, got {st_no_csrf}"

    st_bad_csrf, _, _ = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers={**auth_headers, "X-Unleash-CSRF": "forged-csrf-token-invalid"},
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_bad_csrf == 403, f"Forged X-Unleash-CSRF expected 403, got {st_bad_csrf}"

    st_foreign_origin, _, _ = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers={**auth_headers, "Origin": "https://evil.example.com"},
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_foreign_origin == 403, f"Foreign Origin expected 403, got {st_foreign_origin}"

    st_cross_site, _, _ = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers={**auth_headers, "Sec-Fetch-Site": "cross-site"},
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_cross_site == 403, f"Sec-Fetch-Site: cross-site expected 403, got {st_cross_site}"

    # Positive ListProjects -> CreateProject -> GetProject -> ListProjects
    st_lp0, _, body_lp0 = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers=auth_headers,
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_lp0 == 200 and "result" in json.loads(body_lp0.decode("utf-8")), (
        f"ListProjects expected 200 with result, got {st_lp0}"
    )

    proj_id = str(uuid.uuid4())
    cmd_id = str(uuid.uuid4())
    proj_name = f"k8s-e2e-{env}-{proj_id[:8]}"
    create_body = json.dumps(
        {
            "command_id": cmd_id,
            "project_id": None,
            "aggregate_id": proj_id,
            "expected_revision": 0,
            "payload": {"name": proj_name, "weight": 1},
        }
    ).encode("utf-8")
    st_cp, _, body_cp = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/command/CreateProject",
        headers=auth_headers,
        body=create_body,
    )
    assert st_cp == 200, f"CreateProject expected 200, got {st_cp}: {body_cp[:200]!r}"

    get_body = json.dumps({"project_id": proj_id, "payload": {}}).encode("utf-8")
    st_gp, _, body_gp = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/GetProject",
        headers=auth_headers,
        body=get_body,
    )
    assert st_gp == 200, f"GetProject expected 200, got {st_gp}: {body_gp[:200]!r}"
    gp_doc = json.loads(body_gp.decode("utf-8"))
    gp_serialized = json.dumps(gp_doc.get("result", {}))
    assert proj_name in gp_serialized and proj_id in gp_serialized, (
        f"GetProject result did not return created project {proj_name} ({proj_id[:8]})"
    )

    st_lp1, _, body_lp1 = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers=auth_headers,
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_lp1 == 200 and proj_name in body_lp1.decode("utf-8"), (
        f"ListProjects did not include created project {proj_name}"
    )

    # Confirm non-empty SQLite database file on local FS (/var/lib/unleash/data) AND
    # durable atomic snapshot on TrueNAS NFS (/var/lib/unleash-persist/current/COMPLETE.json)
    # using 100% distroless native CLI (`unleash runtime inspect-runtime` & `inspect-persist`).
    db_probe = kubectl(
        homelab_dir,
        env,
        "-n",
        "unleash",
        "exec",
        pod_name,
        "-c",
        "unleashd",
        "--",
        "/usr/local/bin/unleash",
        "--json",
        "runtime",
        "inspect-runtime",
        "--list-dir",
        "/var/lib/unleash/data",
        "--max-depth",
        "3",
    )
    db_rt = json.loads(db_probe.stdout)
    data_listing = (db_rt.get("dir_listings") or {}).get("/var/lib/unleash/data") or {}
    db_files = [
        str(entry.get("path"))
        for entry in (data_listing.get("entries") or [])
        if entry.get("type") == "file"
        and int(entry.get("size_bytes") or 0) > 0
        and (str(entry.get("path") or "").endswith(".db") or ".sqlite" in str(entry.get("path") or ""))
    ]
    assert db_files, f"[{env}] No non-empty SQLite DB file found under /var/lib/unleash/data ({data_listing!r})"

    # Wait up to 15s for periodic hot snapshot on NFS PVC (/var/lib/unleash-persist/current).
    nfs_marker: dict[str, Any] | None = None
    deadline = time.monotonic() + 15.0
    while time.monotonic() < deadline:
        nfs_probe = kubectl(
            homelab_dir,
            env,
            "-n",
            "unleash",
            "exec",
            pod_name,
            "-c",
            "unleashd",
            "--",
            "/usr/local/bin/unleash",
            "--json",
            "runtime",
            "inspect-persist",
            "--persist-dir",
            "/var/lib/unleash-persist",
            "--require-nfs",
            "--require-complete",
            check=False,
        )
        if nfs_probe.returncode == 0 and nfs_probe.stdout.strip():
            persist_doc = json.loads(nfs_probe.stdout.strip())
            cand = persist_doc.get("complete_json")
            if (
                persist_doc.get("current_is_symlink") is True
                and persist_doc.get("db_exists") is True
                and int(persist_doc.get("db_size_bytes") or 0) > 0
                and isinstance(cand, dict)
                and int(cand.get("db_bytes") or 0) > 0
                and len(str(cand.get("db_sha256") or "")) == 64
            ):
                nfs_marker = cand
                break
        time.sleep(1.0)
    assert nfs_marker is not None, (
        f"[{env}] AUD-UNL-019: missing atomic NFS snapshot /var/lib/unleash-persist/current/COMPLETE.json"
    )
    # Give the next publication a chance to run. This delay cannot prove its contents.
    time.sleep(4.0)
    nfs_probe_after = kubectl(
        homelab_dir,
        env,
        "-n",
        "unleash",
        "exec",
        pod_name,
        "-c",
        "unleashd",
        "--",
        "/usr/local/bin/unleash",
        "--json",
        "runtime",
        "inspect-persist",
        "--persist-dir",
        "/var/lib/unleash-persist",
        "--require-nfs",
        "--require-complete",
    )
    persist_after = json.loads(nfs_probe_after.stdout.strip())
    nfs_marker_after = persist_after.get("complete_json") or {}
    assert int(nfs_marker_after.get("db_bytes") or 0) > 0
    assert persist_after.get("db_sha256_matches") is not False, (
        f"[{env}] AUD-UNL-019: NFS snapshot SHA-256 mismatch: {persist_after!r}"
    )

    print(
        f"  [PASS] Check 07 (API/CSRF/SQLite/NFS): CSRF/Origin/SFS rejections (403), "
        f"ListProjects->CreateProject({proj_name})->GetProject OK, "
        f"local DB ({db_files[0]}) + atomic NFS snapshot ({nfs_marker_after.get('generation_name')}, "
        f"{nfs_marker_after.get('db_bytes')} B)"
    )
    return proj_id


def verify_healthz_and_hard_kill_persistence(
    homelab_dir: Path,
    env: str,
    pod_name: str,
    ssl_ctx: ssl.SSLContext,
    host_ip_map: dict[str, str],
    web_base: str,
    web_host: str,
    sso_issuer: str,
    operator_password: str,
    proj_id: str,
) -> str:
    """Check 10b (AUD-UNL-003/019/020): Real /api/v1/healthz RPC probe + SIGKILL pod delete persistence."""
    probe_opener, _ = make_opener(ssl_ctx, host_ip_map)
    st_hz, hdrs_hz, body_hz = req_raw(probe_opener, "GET", f"{web_base}/api/v1/healthz")
    assert st_hz == 200, f"[{env}] GET /api/v1/healthz expected 200, got {st_hz}: {body_hz[:200]!r}"
    assert "set-cookie" not in hdrs_hz, f"[{env}] /api/v1/healthz must not emit Set-Cookie"
    hz_doc = json.loads(body_hz.decode("utf-8"))
    assert hz_doc.get("status") == "ok" and hz_doc.get("daemon") == "reachable", (
        f"[{env}] Unexpected /api/v1/healthz payload: {hz_doc!r}"
    )

    # Confirm live pod uses real RPC probes (unleash ... status + /api/v1/healthz), not `test -S`.
    pod_json = json.loads(
        kubectl(homelab_dir, env, "-n", "unleash", "get", "pod", pod_name, "-o", "json").stdout
    )
    containers_by_name = {c["name"]: c for c in pod_json["spec"]["containers"]}
    d_liveness = containers_by_name["unleashd"]["livenessProbe"]["exec"]["command"]
    assert "status" in d_liveness and "/usr/local/bin/unleash" in d_liveness, (
        f"[{env}] AUD-UNL-020: unleashd livenessProbe must run RPC status, got {d_liveness!r}"
    )
    w_liveness = containers_by_name["unleash-web"]["livenessProbe"]["httpGet"]["path"]
    assert w_liveness == "/api/v1/healthz", (
        f"[{env}] AUD-UNL-020: unleash-web livenessProbe must hit /api/v1/healthz, got {w_liveness!r}"
    )

    # Hard SIGKILL (--force --grace-period=0) simulating sudden node/pod loss (AUD-UNL-003 / AUD-UNL-019).
    kubectl(
        homelab_dir,
        env,
        "-n",
        "unleash",
        "delete",
        "pod",
        pod_name,
        "--grace-period=0",
        "--force",
    )

    # Wait for replacement pod to reach 2/2 Ready.
    new_pod_name = ""
    deadline = time.monotonic() + 180.0
    while time.monotonic() < deadline:
        pods_doc = json.loads(
            kubectl(
                homelab_dir,
                env,
                "-n",
                "unleash",
                "get",
                "pods",
                "-l",
                "app.kubernetes.io/name=unleash",
                "-o",
                "json",
            ).stdout
        )
        for item in pods_doc.get("items", []):
            cand_name = item["metadata"]["name"]
            if cand_name == pod_name:
                continue
            statuses = item.get("status", {}).get("containerStatuses", [])
            if (
                item.get("status", {}).get("phase") == "Running"
                and len(statuses) == 2
                and all(cs.get("ready") is True for cs in statuses)
            ):
                new_pod_name = cand_name
                break
        if new_pod_name:
            break
        time.sleep(2.0)
    assert new_pod_name, f"[{env}] Replacement unleash pod did not become 2/2 Ready after hard kill"

    # Verify the project returned by the replacement. Its location and journal position are separate observations.
    post_opener, post_jar = make_opener(ssl_ctx, host_ip_map)
    _, post_csrf, _ = verify_operator_oidc_login(
        post_opener, post_jar, web_base, web_host, sso_issuer, operator_password
    )
    get_body = json.dumps({"project_id": proj_id, "payload": {}}).encode("utf-8")
    st_gp, _, body_gp = req_raw(
        post_opener,
        "POST",
        f"{web_base}/api/v1/query/GetProject",
        headers={
            "Origin": web_base,
            "Sec-Fetch-Site": "same-origin",
            "X-Unleash-CSRF": post_csrf,
            "Content-Type": "application/json",
        },
        body=get_body,
    )
    if st_gp != 200:
        raise RuntimeError(f"[{env}] GetProject after replacement returned HTTP {st_gp}")
    response = json.loads(body_gp)
    row = response.get("result") if isinstance(response, dict) else None
    if (
        not isinstance(row, dict)
        or row.get("project_id") != proj_id
        or row.get("name") != f"k8s-e2e-{env}-{proj_id[:8]}"
    ):
        raise RuntimeError(f"[{env}] Restored project does not match the created fixture")
    # Cleanly log out post-kill verification session.
    req_raw(
        post_opener,
        "POST",
        f"{web_base}/api/v1/auth/logout",
        headers={
            "Origin": web_base,
            "Sec-Fetch-Site": "same-origin",
            "X-Unleash-CSRF": post_csrf,
        },
    )
    print(
        f"  [PASS] Check 10b (AUD-UNL-003/019/020 Hard-Kill & RPC Probes): "
        f"/api/v1/healthz 200 OK, RPC probes active, project ID and name confirmed for {proj_id[:8]}, "
        f"journal position not measured after "
        f"`kubectl delete pod --force --grace-period=0` ({pod_name} -> {new_pod_name})"
    )
    return new_pod_name


def verify_sse_stream(
    homelab_dir: Path,
    env: str,
    pod_name: str,
    opener: urllib.request.OpenerDirector,
    web_base: str,
    csrf_token: str,
) -> None:
    """Check 08: Real SSE /api/v1/events (text/event-stream, non-buffered delivery, clean disconnect)."""
    sse_chunks: list[str] = []
    sse_error: list[BaseException] = []
    sse_snapshot = threading.Event()
    sse_live_event = threading.Event()
    sse_stop = threading.Event()
    resp_holder: list[Any] = []
    t0 = time.monotonic()
    first_event_ms: list[float] = []
    sse_proj_id = str(uuid.uuid4())
    sse_proj_name = f"k8s-sse-{env}-{sse_proj_id[:8]}"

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
                assert resp_s.status == 200, f"SSE expected 200, got {resp_s.status}"
                ctype = (resp_s.headers.get("Content-Type") or "").lower()
                assert "text/event-stream" in ctype, f"SSE unexpected Content-Type: {ctype!r}"
                buf = ""
                while not sse_stop.is_set():
                    raw = resp_s.read1(2048)
                    if not raw:
                        break
                    chunk = raw.decode("utf-8", errors="replace")
                    sse_chunks.append(chunk)
                    buf += chunk
                    if not sse_snapshot.is_set() and (
                        "snapshot_loaded" in buf.lower() or "snapshotloaded" in buf.lower()
                    ):
                        first_event_ms.append((time.monotonic() - t0) * 1000.0)
                        sse_snapshot.set()
                    if sse_proj_name in buf or sse_proj_id in buf:
                        sse_live_event.set()
                        break
        except BaseException as exc:
            if not sse_stop.is_set():
                sse_error.append(exc)

    t_sse = threading.Thread(target=_reader, daemon=True)
    t_sse.start()
    try:
        assert sse_snapshot.wait(timeout=10), (
            f"SSE did not deliver snapshot_loaded promptly (errors={sse_error!r})"
        )
        # Mutate daemon while SSE is open to verify real-time non-buffered push across Traefik
        create_body = json.dumps(
            {
                "command_id": str(uuid.uuid4()),
                "project_id": None,
                "aggregate_id": sse_proj_id,
                "expected_revision": 0,
                "payload": {"name": sse_proj_name, "weight": 1},
            }
        ).encode("utf-8")
        st_cp, _, _ = req_raw(
            opener,
            "POST",
            f"{web_base}/api/v1/command/CreateProject",
            headers={
                "Origin": web_base,
                "Sec-Fetch-Site": "same-origin",
                "X-Unleash-CSRF": csrf_token,
                "Content-Type": "application/json",
            },
            body=create_body,
        )
        assert st_cp == 200, f"SSE trigger CreateProject expected 200, got {st_cp}"
        sse_live_event.wait(timeout=6)
    finally:
        sse_stop.set()
        for r in resp_holder:
            try:
                r.close()
            except Exception:
                pass
        t_sse.join(timeout=5)

    assert not sse_error, f"SSE reader raised unexpected error: {sse_error[0]!r}"
    assert sse_live_event.is_set(), (
        "CDX-UNL-026: SSE stream received snapshot but did NOT observe live CreateProject event within timeout"
    )
    joined = "".join(sse_chunks)
    assert "id: " in joined and "data: " in joined, "SSE stream missing id:/data: framing"

    # Confirm unleashd & unleash-web remain healthy with 0 restarts after clean SSE disconnect
    st_ds, _, body_ds = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/GetDaemonStatus",
        headers={
            "Origin": web_base,
            "Sec-Fetch-Site": "same-origin",
            "X-Unleash-CSRF": csrf_token,
            "Content-Type": "application/json",
        },
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_ds == 200 and "result" in json.loads(body_ds.decode("utf-8")), (
        f"Post-SSE GetDaemonStatus failed: HTTP {st_ds}"
    )

    pod_after = json.loads(
        kubectl(homelab_dir, env, "-n", "unleash", "get", "pod", pod_name, "-o", "json").stdout
    )
    for cs in pod_after.get("status", {}).get("containerStatuses", []):
        assert cs.get("ready") is True and cs.get("restartCount", -1) == 0, (
            f"Container {cs.get('name')} unhealthy after SSE disconnect: "
            f"ready={cs.get('ready')} restarts={cs.get('restartCount')}"
        )

    latency_str = f"{first_event_ms[0]:.0f}ms" if first_event_ms else "ok"
    print(
        f"  [PASS] Check 08 (SSE): text/event-stream snapshot_loaded in {latency_str}, "
        f"live_event={sse_live_event.is_set()}, clean disconnect & 0 restarts"
    )


def verify_logout_and_revocation(
    ssl_ctx: ssl.SSLContext,
    host_ip_map: dict[str, str],
    opener: urllib.request.OpenerDirector,
    web_base: str,
    sso_issuer: str,
    old_session_token: str,
    old_csrf_token: str,
) -> None:
    """Check 09: Real OIDC logout + Keycloak end_session + immediate old cookie rejection."""
    st_lo, hdrs_lo, body_lo = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/auth/logout",
        headers={
            "Origin": web_base,
            "Sec-Fetch-Site": "same-origin",
            "X-Unleash-CSRF": old_csrf_token,
        },
    )
    assert st_lo == 200, f"POST /api/v1/auth/logout expected 200, got {st_lo}"
    csd = hdrs_lo.get("Clear-Site-Data") or ""
    assert "cookies" in csd.lower(), f"Logout response missing Clear-Site-Data cookies: {csd!r}"

    lo_doc = json.loads(body_lo.decode("utf-8"))
    end_url = lo_doc.get("end_session_url") or ""
    assert end_url.startswith(f"{sso_issuer}/protocol/openid-connect/logout"), (
        f"Unexpected logout end_session_url: {sanitize_url(end_url)}"
    )
    assert "client_id=unleash-web" in end_url, "end_session_url missing client_id=unleash-web"
    assert "id_token_hint" not in end_url, "end_session_url must NEVER expose id_token_hint!"

    st_kc_lo, hdrs_kc_lo, _ = req_raw(opener, "GET", end_url)
    assert st_kc_lo in (200, 302), f"Keycloak end_session_endpoint returned HTTP {st_kc_lo}"
    if st_kc_lo == 302:
        lo_loc = hdrs_kc_lo.get("Location") or ""
        assert lo_loc.startswith(web_base), (
            f"Unexpected Keycloak post-logout redirect: {sanitize_url(lo_loc)}"
        )

    # Explicitly replay the saved old session cookie on a fresh opener (bypassing cleared CookieJar)
    replay_opener, _ = make_opener(ssl_ctx, host_ip_map)
    old_cookie_hdr = f"__Host-unleash_session={old_session_token}"

    st_status_old, _, body_status_old = req_raw(
        replay_opener,
        "GET",
        f"{web_base}/api/v1/auth/status",
        headers={"Cookie": old_cookie_hdr},
    )
    assert st_status_old == 200, f"Post-logout /auth/status expected 200, got {st_status_old}"
    assert json.loads(body_status_old.decode("utf-8")).get("authenticated") is False, (
        "Revoked session cookie was still accepted as authenticated=true!"
    )

    st_api_old, _, _ = req_raw(
        replay_opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers={
            "Cookie": old_cookie_hdr,
            "Origin": web_base,
            "Sec-Fetch-Site": "same-origin",
            "X-Unleash-CSRF": old_csrf_token,
            "Content-Type": "application/json",
        },
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_api_old == 401, f"Revoked session cookie API call expected 401, got {st_api_old}"
    print(
        f"  [PASS] Check 09 (Logout): Clear-Site-Data OK, zero id_token_hint, Keycloak HTTP {st_kc_lo}, "
        "old session cookie immediately rejected (authenticated=false / 401)"
    )


def verify_zero_secret_logs(
    homelab_dir: Path,
    env: str,
    pod_name: str,
    canaries: dict[str, str],
) -> None:
    """Check 10: Confirm zero secret/password/cookie/OAuth code leakage across container logs."""
    pod_doc = json.loads(
        kubectl(homelab_dir, env, "-n", "unleash", "get", "pod", pod_name, "-o", "json").stdout
    )
    spec = pod_doc.get("spec", {})
    containers = [c["name"] for c in spec.get("initContainers", [])] + [
        c["name"] for c in spec.get("containers", [])
    ]
    assert "unleashd" in containers and "unleash-web" in containers, (
        f"[{env}] Expected unleashd and unleash-web in pod containers, got {containers}"
    )
    oauth_query_re = re.compile(r"[?&]code=")
    for cname in containers:
        res = kubectl(
            homelab_dir, env, "-n", "unleash", "logs", pod_name, "-c", cname, check=False
        )
        assert res.returncode == 0, f"[{env}] Failed to fetch logs for container '{cname}': rc={res.returncode}"
        logs = (res.stdout or "") + "\n" + (res.stderr or "")
        assert not oauth_query_re.search(logs), (
            f"[{env}] SECRET LEAK DETECTED: OAuth callback query 'code=' appeared in container '{cname}' logs!"
        )
        for label, value in canaries.items():
            if not value:
                continue
            assert value not in logs, (
                f"[{env}] SECRET LEAK DETECTED: canary '{label}' appeared in container '{cname}' logs!"
            )
    print(
        f"  [PASS] Check 10 (Logs): zero secret/password/cookie/OAuth canaries across "
        f"{', '.join(containers)} logs"
    )


def verify_compare_dev(
    homelab_dir: Path,
    ovtp_ops_dir: Path,
    qa_digests: dict[str, str],
    qa_ssl_ctx: ssl.SSLContext,
    qa_ip: str,
    qa_host_ip_map: dict[str, str],
) -> None:
    """Check 11 (--env qa --compare-dev): Image digest parity, distinct PKI, zero cross-env session."""
    dev_cfg = ENV_DEFAULTS["dev"]
    qa_cfg = ENV_DEFAULTS["qa"]
    dev_web_host = dev_cfg["web_host"]
    dev_sso_host = dev_cfg["sso_host"]
    dev_web_base = f"https://{dev_web_host}"
    dev_sso_issuer = f"https://{dev_sso_host}/realms/unleash"
    qa_web_host = qa_cfg["web_host"]
    qa_web_base = f"https://{qa_web_host}"

    # 1. Exact running imageID digest parity DEV == QA
    dev_pod_name, dev_digests = get_pod_container_digests(homelab_dir, "dev")
    all_digests = {
        dev_digests["unleashd"],
        dev_digests["unleash-web"],
        qa_digests["unleashd"],
        qa_digests["unleash-web"],
    }
    assert len(all_digests) == 1, (
        f"Image digest mismatch between DEV ({dev_digests}) and QA ({qa_digests})!"
    )
    shared_digest = next(iter(all_digests))

    # 2. Distinct CAs, distinct leaf TLS certs, cross-CA TLS rejection, distinct OIDC secrets
    dev_ca_file = homelab_dir / dev_cfg["ca_rel"]
    qa_ca_file = homelab_dir / qa_cfg["ca_rel"]
    dev_ca_sha = hashlib.sha256(dev_ca_file.read_bytes()).hexdigest()
    qa_ca_sha = hashlib.sha256(qa_ca_file.read_bytes()).hexdigest()
    assert dev_ca_sha != qa_ca_sha, "DEV and QA cluster CAs must be distinct!"

    dev_ssl_ctx = make_strict_ssl_context(dev_ca_file)
    dev_ip = resolve_target_ip(dev_web_host, None, dev_cfg["default_ip"])

    dev_leaf_sha = fetch_leaf_cert_sha256(dev_ip, dev_web_host, dev_ssl_ctx)
    qa_leaf_sha = fetch_leaf_cert_sha256(qa_ip, qa_web_host, qa_ssl_ctx)
    assert dev_leaf_sha != qa_leaf_sha, "DEV and QA leaf TLS certificates must be distinct!"

    # Negative cross-CA TLS check: DEV CA must reject QA TLS certificate
    cross_ca_rejected = False
    try:
        fetch_leaf_cert_sha256(qa_ip, qa_web_host, dev_ssl_ctx)
    except ssl.SSLCertVerificationError:
        cross_ca_rejected = True
    assert cross_ca_rejected, "QA TLS certificate was unexpectedly accepted by DEV CA!"

    dev_users, dev_client_secret = load_handoff_in_memory(ovtp_ops_dir, "dev")
    _, qa_client_secret = load_handoff_in_memory(ovtp_ops_dir, "qa")
    if dev_client_secret and qa_client_secret:
        h_dev = hashlib.sha256(dev_client_secret.encode("utf-8")).hexdigest()
        h_qa = hashlib.sha256(qa_client_secret.encode("utf-8")).hexdigest()
        assert h_dev != h_qa, "OIDC client secret collision between DEV and QA!"

    # 3. Cross-env session isolation: obtain a LIVE DEV session cookie and prove QA rejects it
    dev_sso_ip = resolve_target_ip(dev_sso_host, None, dev_cfg["default_ip"])
    dev_host_ip_map = {dev_web_host: dev_ip, dev_sso_host: dev_sso_ip}
    dev_opener, dev_jar = make_opener(dev_ssl_ctx, dev_host_ip_map)
    dev_session_token = ""
    dev_csrf_token = ""
    try:
        st_cb, _, _, _, _ = run_keycloak_oidc_login(
            dev_opener,
            dev_jar,
            dev_web_base,
            dev_sso_issuer,
            "unleash-operator",
            dev_users["unleash-operator"],
        )
        assert st_cb == 302, f"DEV cross-env login expected 302, got {st_cb}"
        dev_cookie = next((c for c in dev_jar if c.name == "__Host-unleash_session"), None)
        assert dev_cookie is not None and dev_cookie.value, "DEV login missing session cookie"
        dev_session_token = dev_cookie.value

        st_ds, _, body_ds = req_raw(dev_opener, "GET", f"{dev_web_base}/api/v1/auth/status")
        assert st_ds == 200
        ds_doc = json.loads(body_ds.decode("utf-8"))
        assert ds_doc.get("authenticated") is True, "DEV session should be active before cross-env test"
        dev_csrf_token = ds_doc.get("csrf_token") or ""

        # Replay active DEV session cookie against QA -> MUST be rejected!
        qa_probe_opener, _ = make_opener(qa_ssl_ctx, qa_host_ip_map)
        dev_cookie_hdr = f"__Host-unleash_session={dev_session_token}"

        st_qa_status, _, body_qa_status = req_raw(
            qa_probe_opener,
            "GET",
            f"{qa_web_base}/api/v1/auth/status",
            headers={"Cookie": dev_cookie_hdr},
        )
        assert st_qa_status == 200, f"QA /auth/status with DEV cookie expected 200, got {st_qa_status}"
        assert json.loads(body_qa_status.decode("utf-8")).get("authenticated") is False, (
            "CROSS-ENV LEAK: active DEV session cookie was accepted on QA!"
        )

        st_qa_api, _, _ = req_raw(
            qa_probe_opener,
            "POST",
            f"{qa_web_base}/api/v1/query/ListProjects",
            headers={
                "Cookie": dev_cookie_hdr,
                "Origin": qa_web_base,
                "Sec-Fetch-Site": "same-origin",
                "X-Unleash-CSRF": dev_csrf_token,
                "Content-Type": "application/json",
            },
            body=b'{"project_id":null,"payload":{}}',
        )
        assert st_qa_api == 401, (
            f"CROSS-ENV LEAK: QA API expected 401 for DEV session cookie, got {st_qa_api}"
        )
    finally:
        if dev_csrf_token:
            try:
                req_raw(
                    dev_opener,
                    "POST",
                    f"{dev_web_base}/api/v1/auth/logout",
                    headers={
                        "Origin": dev_web_base,
                        "Sec-Fetch-Site": "same-origin",
                        "X-Unleash-CSRF": dev_csrf_token,
                    },
                )
            except Exception:
                pass

    print(
        f"  [PASS] Check 11 (--compare-dev): identical imageID digest ({shared_digest}, "
        f"dev_pod={dev_pod_name}), distinct CAs & leaf TLS certs (cross-CA rejected), "
        "active DEV session cookie strictly rejected on QA (authenticated=false / 401)"
    )


def verify_environment(
    env: str,
    explicit_ip: str | None,
    compare_dev: bool,
    homelab_dir: Path,
    ovtp_ops_dir: Path,
    expected_digest: str | None = None,
) -> int:
    if compare_dev and env != "qa":
        raise SystemExit("--compare-dev is only supported with --env qa")

    cfg = ENV_DEFAULTS[env]
    web_host = cfg["web_host"]
    sso_host = cfg["sso_host"]
    web_base = f"https://{web_host}"
    sso_issuer = f"https://{sso_host}/realms/unleash"
    ca_file = homelab_dir / cfg["ca_rel"]

    target_ip = resolve_target_ip(web_host, explicit_ip, cfg["default_ip"])
    sso_ip = resolve_target_ip(sso_host, explicit_ip, cfg["default_ip"])
    host_ip_map = {web_host: target_ip, sso_host: sso_ip}

    print(
        f"=== Verifying K8s Unleash env={env} ({web_base} -> {target_ip}, "
        f"OIDC {sso_issuer} -> {sso_ip}) ==="
    )

    ssl_ctx = make_strict_ssl_context(ca_file)
    users, client_secret = load_handoff_in_memory(ovtp_ops_dir, env)

    # Check 01: K8s resources & isolation
    pod_name, digests = verify_k8s_resources_and_isolation(homelab_dir, env)
    if expected_digest:
        norm_expected = (
            expected_digest
            if expected_digest.startswith("sha256:")
            else f"sha256:{expected_digest}"
        )
        running_digests = set(digests.values())
        assert running_digests == {norm_expected}, (
            f"CDX-UNL-026: running pod imageID digests {digests} do not match "
            f"--expected-digest {norm_expected}"
        )
        print(f"  [PASS] Check 01b (Expected digest): pod serves exact digest {norm_expected}")

    # Check 02: HTTP -> HTTPS 301 redirect
    verify_http_redirect(target_ip, web_host)

    # Checks 03 & 04: Security headers + SPA
    opener, jar = make_opener(ssl_ctx, host_ip_map)
    verify_security_headers_and_spa(opener, web_base)

    # Check 05: Real OIDC PKCE S256 login (unleash-operator)
    session_token, csrf_token, oauth_code = verify_operator_oidc_login(
        opener, jar, web_base, web_host, sso_issuer, users["unleash-operator"]
    )

    # Check 06: Negative RBAC fail-closed (unleash-viewer)
    verify_viewer_rbac_refused(ssl_ctx, host_ip_map, web_base, sso_issuer, users["unleash-viewer"])

    # Check 07: Authenticated API + SQLite/NFS persistence + CSRF/Origin rejections
    created_proj_id = verify_api_csrf_and_persistence(
        homelab_dir, env, pod_name, opener, web_base, csrf_token
    )

    # Check 08: Real SSE stream + clean disconnect
    verify_sse_stream(homelab_dir, env, pod_name, opener, web_base, csrf_token)

    # Check 09: Real OIDC logout + immediate old cookie rejection
    verify_logout_and_revocation(
        ssl_ctx, host_ip_map, opener, web_base, sso_issuer, session_token, csrf_token
    )

    # Check 10: Zero secret/password/cookie canary leakage in pod logs
    canaries: dict[str, str] = {
        "operator_password": users["unleash-operator"],
        "viewer_password": users["unleash-viewer"],
        "session_cookie": session_token,
        "csrf_token": csrf_token,
        "oidc_secret_env": "OIDC_CLIENT_SECRET=",
        "client_secret_param": "client_secret=",
    }
    if client_secret:
        canaries["oidc_client_secret"] = client_secret
    if oauth_code:
        canaries["oauth_code_value"] = oauth_code
    verify_zero_secret_logs(homelab_dir, env, pod_name, canaries)

    # Check 10b (AUD-UNL-003/019/020): Real /api/v1/healthz + hard SIGKILL pod delete persistence
    verify_healthz_and_hard_kill_persistence(
        homelab_dir,
        env,
        pod_name,
        ssl_ctx,
        host_ip_map,
        web_base,
        web_host,
        sso_issuer,
        users["unleash-operator"],
        created_proj_id,
    )

    # Check 11: Optional --compare-dev on QA
    if compare_dev:
        verify_compare_dev(homelab_dir, ovtp_ops_dir, digests, ssl_ctx, target_ip, host_ip_map)

    total = 11 if compare_dev else 10
    print(f"=== ALL {total} K8S UNLEASH E2E CHECKS PASSED (env={env}) ===")
    return 0


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--env",
        required=True,
        choices=("dev", "qa"),
        help="Target Kubernetes environment (dev or qa).",
    )
    parser.add_argument(
        "--ip",
        default=None,
        help="Optional explicit Traefik LB IP override (defaults to /etc/hosts or 192.168.1.215/230).",
    )
    parser.add_argument(
        "--compare-dev",
        action="store_true",
        help="With --env qa: verify identical imageID digest vs DEV, distinct PKI, and zero cross-env session leakage.",
    )
    parser.add_argument(
        "--homelab-dir",
        type=Path,
        default=DEFAULT_HOMELAB_DIR,
        help="Path to ~/homelab-k8s directory containing bin/kubectl, credentials/kubeconfig, and cluster CAs.",
    )
    parser.add_argument(
        "--ovtp-ops-dir",
        type=Path,
        default=DEFAULT_OVTP_OPS_DIR,
        help="Path to ovtp-ops directory containing .state/k8s-<env>/clients/unleash/handoff.json.",
    )
    parser.add_argument(
        "--expected-digest",
        default=None,
        help="Optional exact OCI digest (sha256:...) required on all running pod containers (CDX-UNL-026).",
    )
    parser.add_argument(
        "--snapshot-project",
        type=uuid.UUID,
        help="Observe an existing snapshot witness via IPC only (REQ-PERSIST-010).",
    )
    parser.add_argument(
        "--after-pod-loss",
        nargs=2,
        metavar=("OLD_UID", "DIGEST"),
        help="Compare the replacement Pod against a prior --snapshot-project receipt.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    if args.after_pod_loss and not args.snapshot_project:
        parser.error("--after-pod-loss requires --snapshot-project")
    if args.snapshot_project:
        if args.compare_dev or args.ip:
            parser.error("--snapshot-project is independent of the web checks")
        print(
            json.dumps(
                snapshot_witness(
                    args.homelab_dir,
                    args.env,
                    str(args.snapshot_project),
                    args.after_pod_loss,
                )
            )
        )
        return 0
    return verify_environment(
        env=args.env,
        explicit_ip=args.ip,
        compare_dev=args.compare_dev,
        homelab_dir=args.homelab_dir,
        ovtp_ops_dir=args.ovtp_ops_dir,
        expected_digest=args.expected_digest,
    )


if __name__ == "__main__":
    sys.exit(main())
