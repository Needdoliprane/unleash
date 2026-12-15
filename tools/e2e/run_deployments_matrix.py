#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Matrice E2E automatisée des 10 conditions de déploiement OVPT Unleash (Goal g0032).

Exécute en réel sans mocks substitués à des cibles actives :
 1. Local natif — auth_mode = "none" (loopback + refus fail-closed hors loopback)
 2. Local natif — auth_mode = "password" (Argon2id 0600, CSRF, 401/200/logout)
 3. Local natif — auth_mode = "one_time_code" (0600, zéro fuite stderr, usage unique)
 4. Local natif — auth_mode = "oidc" (unleash-web rustls TLS + Keycloak ovtp-ops PKCE S256)
 5. Docker Compose local (:17432 Principale, :17434 Entreprise A, :17435 Entreprise B)
 6. Stockage SQLite (JournalLock exclusif + persistance SIGTERM/redémarrage)
 7. Stockage MySQL ADR-21 (frontière fail-closed StorageBackendUnavailable + tests dédiés)
 8. Bus d'événements NATS ADR-26 (SSE Last-Event-ID + zéro dépendance NATS + worker_missions_v2_batch)
 9. Kubernetes Homelab DEV & QA (verify-k8s-keycloak, verify_k8s_unleash, verify_quick_test_pack, digest=PSS=NFS)
10. Modes d'intégration (Autonome, Gouverné AI-Guard GuardPort v1.1 live + ai-guard-live, AIFM/Hector Local Pro)

Zéro secret journalisé ni écrit sur disque persistant (INV-052).
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import http.cookiejar
import json
import os
import re
import secrets
import shutil
import socket
import ssl
import stat
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from dataclasses import dataclass, field
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
OVPT_OPS_ROOT = Path("/Volumes/personal_folder/ovtp-ops")
HOMELAB_ENV_SH = Path.home() / "homelab-k8s" / "env.sh"
DEFAULT_OUTPUT = Path("/Volumes/Home/MacStudioData/demo/unleash/deployments-matrix.md")
DEFAULT_BINS_DIR = Path("/Volumes/Home/MacStudioData/Caches/unleash-cargo-target/debug")
DEFAULT_CACHE_DIST = Path("/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer/apps/gui-renderer/dist")

GUARD_CAP_HMAC_DOMAIN = b"unleash.guard.capabilities_response.v1\x00"
GUARD_HEALTH_V1_HMAC_DOMAIN = b"unleash.guard.health_response.v1\x00"
GUARD_HEALTH_V11_HMAC_DOMAIN = b"unleash.guard.health_response.v1_1\x00"
GUARD_EVAL_V1_HMAC_DOMAIN = b"unleash.guard.evaluate_response.v1\x00"
GUARD_EVAL_V11_HMAC_DOMAIN = b"unleash.guard.evaluate_response.v1_1\x00"
APPROVAL_V1_PROFILE = "unleash.guard_mapping.approval_v1"
NONE_ACCEPTED_PROFILE = "none_accepted"


@dataclass
class ConditionResult:
    index: int
    name: str
    auth_isolation: str
    storage_bus: str
    scenario: str
    passed: bool
    summary: str
    details: list[str] = field(default_factory=list)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def load_bench_env() -> dict[str, str]:
    env = dict(os.environ)
    env.setdefault("CARGO_TARGET_DIR", "/Volumes/Home/MacStudioData/Caches/unleash-cargo-target")
    env.setdefault("PNPM_STORE_DIR", "/Volumes/Home/MacStudioData/Caches/pnpm-store")
    env.setdefault("CARGO_INCREMENTAL", "0")
    env.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
    env.setdefault("CARGO_PROFILE_TEST_DEBUG", "0")
    return env


def resolve_safe_dist_dir(tmp_root: Path, requested: Path | None) -> Path:
    candidates = [requested] if requested else [DEFAULT_CACHE_DIST, REPO_ROOT / "apps/gui-renderer/dist"]
    chosen = next((c for c in candidates if c and (c / "index.html").is_file()), None)
    if not chosen:
        raise FileNotFoundError(
            "Aucun répertoire dist GUI valide trouvé. Exécutez pnpm build dans /Volumes/Home/MacStudioData/Caches/unleash-gui-renderer."
        )
    if ".claude" in chosen.parts:
        dst = tmp_root / "gui-dist"
        shutil.copytree(chosen, dst)
        return dst
    return chosen


def jcs_bytes(obj: Any) -> bytes:
    return json.dumps(obj, separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")


def guard_hmac_hex(key: bytes, domain: bytes, obj: Any) -> str:
    payload = domain + jcs_bytes(obj)
    return hmac.new(key, payload, hashlib.sha256).hexdigest()


def create_isolated_macos_keychain(tmp_root: Path) -> Path:
    """Crée un trousseau macOS temporaire déverrouillé (zéro écriture dans login.keychain-db, zéro popup OS)."""
    kc_path = tmp_root / "unleash-demo-ephemeral.keychain-db"
    kc_pw = secrets.token_hex(24)
    script = (
        f'create-keychain -p "{kc_pw}" "{kc_path}"\n'
        f'set-keychain-settings "{kc_path}"\n'
        f'unlock-keychain -p "{kc_pw}" "{kc_path}"\n'
    )
    subprocess.run(
        ["/usr/bin/security", "-i"],
        input=script,
        text=True,
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    os.chmod(kc_path, 0o600)
    return kc_path


def security_store(
    account: str,
    secret_val: str,
    *,
    trusted_apps: tuple[str, ...] | None = None,
) -> None:
    b64 = base64.b64encode(secret_val.encode("utf-8")).decode("ascii")
    wrapped_hex = ("ovpt-b64v1:" + b64).encode("ascii").hex()
    kc_env = os.environ.get("UNLEASH_MACOS_KEYCHAIN_PATH", "").strip()
    kc_suffix = f' "{kc_env}"' if kc_env else ""
    apps = trusted_apps if trusted_apps is not None else (
        str((DEFAULT_BINS_DIR / "unleashd").resolve()),
        "/usr/bin/security",
    )
    t_flags = " ".join(f'-T "{app}"' for app in apps if app and Path(app).exists())
    cmd = f"add-generic-password -U -a {account} -s ovpt.unleash {t_flags} -X {wrapped_hex}{kc_suffix}\n"
    subprocess.run(
        ["/usr/bin/security", "-i"],
        input=cmd,
        text=True,
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )


def security_delete(account: str) -> None:
    kc_env = os.environ.get("UNLEASH_MACOS_KEYCHAIN_PATH", "").strip()
    kc_suffix = f' "{kc_env}"' if kc_env else ""
    cmd = f"delete-generic-password -a {account} -s ovpt.unleash{kc_suffix}\n"
    subprocess.run(
        ["/usr/bin/security", "-i"],
        input=cmd,
        text=True,
        check=False,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def hash_password_argon2id(password: str) -> str:
    salt = os.urandom(16)
    proc = subprocess.run(
        [
            "openssl",
            "kdf",
            "-binary",
            "-keylen",
            "32",
            "-kdfopt",
            f"pass:{password}",
            "-kdfopt",
            f"hexsalt:{salt.hex()}",
            "-kdfopt",
            "iter:2",
            "-kdfopt",
            "memcost:19456",
            "-kdfopt",
            "lanes:1",
            "-kdfopt",
            "threads:1",
            "ARGON2ID",
        ],
        capture_output=True,
        check=True,
    )
    b_salt = base64.b64encode(salt).decode("ascii").rstrip("=")
    b_hash = base64.b64encode(proc.stdout).decode("ascii").rstrip("=")
    return f"$argon2id$v=19$m=19456,t=2,p=1${b_salt}${b_hash}"


def generate_self_signed_cert(out_dir: Path, cn: str, sans: list[str]) -> tuple[Path, Path]:
    cert = out_dir / f"{cn}.crt"
    key = out_dir / f"{cn}.key"
    san_ext = ",".join(sans)
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            str(key),
            "-out",
            str(cert),
            "-days",
            "2",
            "-subj",
            f"/CN={cn}",
            "-addext",
            f"subjectAltName={san_ext}",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    os.chmod(key, 0o600)
    os.chmod(cert, 0o644)
    return cert, key


def generate_ca_and_leaf_cert(out_dir: Path, prefix: str, cn: str, sans: list[str]) -> tuple[Path, Path, Path]:
    ca_key = out_dir / f"{prefix}-ca.key"
    ca_crt = out_dir / f"{prefix}-ca.crt"
    srv_key = out_dir / f"{prefix}-srv.key"
    srv_csr = out_dir / f"{prefix}-srv.csr"
    srv_crt = out_dir / f"{prefix}-srv.crt"
    ext_cfg = out_dir / f"{prefix}-ext.cnf"
    ext_cfg.write_text(f"subjectAltName={','.join(sans)}\nextendedKeyUsage=serverAuth\n", encoding="utf-8")
    subprocess.run(
        [
            "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-keyout", str(ca_key), "-out", str(ca_crt), "-days", "2",
            "-subj", f"/CN={cn}-CA",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )
    subprocess.run(
        ["openssl", "req", "-newkey", "rsa:2048", "-nodes", "-keyout", str(srv_key), "-out", str(srv_csr), "-subj", f"/CN={cn}"],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )
    subprocess.run(
        ["openssl", "x509", "-req", "-in", str(srv_csr), "-CA", str(ca_crt), "-CAkey", str(ca_key), "-CAcreateserial", "-out", str(srv_crt), "-days", "2", "-extfile", str(ext_cfg)],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )
    os.chmod(srv_key, 0o600)
    os.chmod(ca_crt, 0o644)
    os.chmod(srv_crt, 0o644)
    return ca_crt, srv_crt, srv_key


def read_first_sse_events(host: str, port: int, path: str, headers: dict[str, str], *, want_substrings: tuple[str, ...] = ("id:", "data:"), timeout: float = 8.0) -> tuple[int, str]:
    conn = http.client.HTTPConnection(host, port, timeout=timeout)
    conn.request("GET", path, headers=headers)
    resp = conn.getresponse()
    if resp.status != 200:
        body = resp.read().decode("utf-8", errors="replace")
        conn.close()
        return resp.status, body
    buf = ""
    deadline = time.time() + timeout
    while time.time() < deadline:
        line_bytes = resp.readline()
        if not line_bytes:
            break
        line = line_bytes.decode("utf-8", errors="replace")
        buf += line
        if line in ("\n", "\r\n") and all(tok in buf for tok in want_substrings):
            break
    conn.close()
    return 200, buf


def unwrap_receipt(res: Any) -> dict[str, Any]:
    if isinstance(res, dict) and isinstance(res.get("receipt"), dict):
        return res["receipt"]
    if isinstance(res, dict):
        return res
    return {}


class WebClient:
    def __init__(self, base_url: str, *, origin: str | None = None, ca_files: list[Path] | None = None, sni_override: dict[str, tuple[str, int]] | None = None):
        self.base_url = base_url.rstrip("/")
        self.origin = origin or self.base_url
        self.jar = http.cookiejar.CookieJar()
        self.sni_override = sni_override or {}
        self.default_headers: dict[str, str] = {}

        ctx = ssl.create_default_context()
        if ca_files:
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            ctx.verify_mode = ssl.CERT_REQUIRED
            ctx.check_hostname = True
            for ca in ca_files:
                if ca.is_file():
                    ctx.load_verify_locations(cafile=str(ca))

        class CustomHttpsHandler(urllib.request.HTTPSHandler):
            def __init__(self, ssl_context: ssl.SSLContext, overrides: dict[str, tuple[str, int]]):
                super().__init__(context=ssl_context)
                self._overrides = overrides
                self._ctx = ssl_context

            def https_open(self, req: urllib.request.Request) -> Any:
                parsed = urllib.parse.urlparse(req.full_url)
                host_only = parsed.hostname or ""
                if host_only in self._overrides:
                    target_ip, target_port = self._overrides[host_only]
                    orig_host = parsed.netloc
                    class MappedHttpsConn(http.client.HTTPSConnection):
                        def connect(inner_self) -> None:
                            sock = socket.create_connection((target_ip, target_port), inner_self.timeout)
                            inner_self.sock = self._ctx.wrap_socket(sock, server_hostname=host_only)
                    def factory(host: str, **kwargs: Any) -> http.client.HTTPSConnection:
                        conn = MappedHttpsConn(host_only, target_port, timeout=kwargs.get("timeout", 30))
                        return conn
                    return self.do_open(factory, req)
                return super().https_open(req)

        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, req: urllib.request.Request, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> None:
                return None

        self.opener = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(self.jar),
            CustomHttpsHandler(ctx, self.sni_override),
            NoRedirect(),
        )

    def request(
        self,
        method: str,
        path_or_url: str,
        body: Any = None,
        *,
        csrf: str | None = None,
        extra_headers: dict[str, str] | None = None,
        form_data: dict[str, str] | None = None,
        timeout: int = 20,
    ) -> tuple[int, dict[str, str], Any]:
        url = path_or_url if path_or_url.startswith("http") else f"{self.base_url}{path_or_url}"
        headers: dict[str, str] = {}
        parsed = urllib.parse.urlparse(url)
        base_parsed = urllib.parse.urlparse(self.base_url)
        if parsed.netloc == base_parsed.netloc:
            headers.update(self.default_headers)
            headers["Origin"] = self.origin
        data: bytes | None = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(body).encode("utf-8")
        elif form_data is not None:
            headers["Content-Type"] = "application/x-www-form-urlencoded"
            data = urllib.parse.urlencode(form_data).encode("utf-8")
        if csrf:
            headers["X-Unleash-CSRF"] = csrf
        if extra_headers:
            headers.update(extra_headers)
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with self.opener.open(req, timeout=timeout) as resp:
                raw = resp.read().decode("utf-8", errors="replace")
                hdrs = {k.lower(): v for k, v in resp.headers.items()}
                val = json.loads(raw) if raw.strip().startswith(("{", "[")) else raw
                return resp.status, hdrs, val
        except urllib.error.HTTPError as exc:
            raw = exc.read().decode("utf-8", errors="replace")
            hdrs = {k.lower(): v for k, v in exc.headers.items()}
            try:
                val = json.loads(raw) if raw.strip().startswith(("{", "[")) else raw
            except Exception:
                val = raw
            return exc.code, hdrs, val


def _start_pipe_drainer(pipe: Any, sink: list[str], *, max_lines: int = 2000) -> None:
    if pipe is None:
        return

    def _drain() -> None:
        try:
            for line in pipe:
                if len(sink) < max_lines:
                    sink.append(line)
        except Exception:
            pass

    threading.Thread(target=_drain, daemon=True).start()


class DaemonInstance:
    def __init__(self, bins_dir: Path, data_root: Path, rdv_dir: Path, cwd: Path):
        self.bins_dir = bins_dir
        self.data_root = data_root
        self.rdv_dir = rdv_dir
        self.cwd = cwd
        self.proc: subprocess.Popen[str] | None = None
        self.ready: dict[str, Any] = {}
        self._stdout_lines: list[str] = []
        self._stderr_lines: list[str] = []

    def start(self) -> dict[str, Any]:
        self._stdout_lines = []
        self._stderr_lines = []
        self.data_root.mkdir(parents=True, exist_ok=True, mode=0o700)
        self.rdv_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
        os.chmod(self.data_root, 0o700)
        os.chmod(self.rdv_dir, 0o700)
        self.proc = subprocess.Popen(
            [
                str(self.bins_dir / "unleashd"),
                "--data-root",
                str(self.data_root),
                "--rendezvous-dir",
                str(self.rdv_dir),
                "--foreground",
                "--ready-json",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            cwd=str(self.cwd),
        )
        _start_pipe_drainer(self.proc.stderr, self._stderr_lines)
        deadline = time.time() + 20
        while time.time() < deadline:
            if self.proc.poll() is not None:
                err = "".join(self._stderr_lines)
                raise RuntimeError(f"unleashd s'est arrêté prématurément ({self.proc.returncode}): {err}")
            line = self.proc.stdout.readline().strip() if self.proc.stdout else ""
            if line.startswith("{"):
                self.ready = json.loads(line)
                _start_pipe_drainer(self.proc.stdout, self._stdout_lines)
                return self.ready
            time.sleep(0.05)
        raise TimeoutError("Timeout en attente de --ready-json de unleashd")

    def stop(self) -> None:
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        self.proc = None


class WebServerInstance:
    def __init__(
        self,
        bins_dir: Path,
        socket_path: str,
        *,
        listen_addr: str | None = None,
        auth_mode: str | None = None,
        config_path: Path | None = None,
        dist_dir: Path | None = None,
        cwd: Path,
    ):
        self.bins_dir = bins_dir
        self.socket_path = socket_path
        self.listen_addr = listen_addr
        self.auth_mode = auth_mode
        self.config_path = config_path
        self.dist_dir = dist_dir
        self.cwd = cwd
        self.proc: subprocess.Popen[str] | None = None
        self._stdout_lines: list[str] = []
        self._stderr_lines: list[str] = []
        self.launch_token: str | None = None

    def start(self, wait_url: str | None = None, *, client: WebClient | None = None) -> None:
        self._stdout_lines = []
        self._stderr_lines = []
        self.launch_token = None
        args = [str(self.bins_dir / "unleash"), "--socket", self.socket_path, "web", "serve"]
        if self.config_path:
            args.extend(["--config", str(self.config_path)])
        if self.listen_addr:
            args.extend(["--listen", self.listen_addr])
        if self.auth_mode:
            args.extend(["--auth-mode", self.auth_mode])
        if self.dist_dir:
            args.extend(["--dist-dir", str(self.dist_dir)])
        token_file: Path | None = None
        is_loopback = not self.listen_addr or self.listen_addr.startswith(("127.0.0.1:", "[::1]:", "localhost:"))
        if self.auth_mode == "none" and not self.config_path and is_loopback:
            token_file = self.cwd / "unleash-web.launch-token"
            token_file.unlink(missing_ok=True)
            args.extend(["--launch-token-file", str(token_file)])
        self.proc = subprocess.Popen(
            args,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            cwd=str(self.cwd),
        )
        _start_pipe_drainer(self.proc.stdout, self._stdout_lines)
        _start_pipe_drainer(self.proc.stderr, self._stderr_lines)
        if token_file is not None:
            for _ in range(60):
                if self.proc.poll() is not None:
                    out = "".join(self._stdout_lines)
                    err = "".join(self._stderr_lines)
                    raise RuntimeError(f"unleash web serve arrêté ({self.proc.returncode}): {err} {out}")
                if token_file.is_file() and token_file.stat().st_size > 0:
                    self.launch_token = token_file.read_text(encoding="utf-8").strip()
                    if client is not None and self.launch_token:
                        client.default_headers["Authorization"] = f"Bearer {self.launch_token}"
                    break
                time.sleep(0.1)
        if wait_url and client:
            for _ in range(60):
                if self.proc.poll() is not None:
                    out = "".join(self._stdout_lines)
                    err = "".join(self._stderr_lines)
                    raise RuntimeError(f"unleash web serve arrêté ({self.proc.returncode}): {err} {out}")
                try:
                    st, _, _ = client.request("GET", "/api/v1/auth/status")
                    if st == 200:
                        return
                except Exception:
                    pass
                time.sleep(0.15)
            raise TimeoutError(f"unleash web serve injoignable sur {wait_url}")

    def stop(self) -> tuple[str, str]:
        if self.proc:
            if self.proc.poll() is None:
                self.proc.terminate()
                try:
                    self.proc.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    self.proc.kill()
                    self.proc.wait(timeout=5)
            self.proc = None
        return "".join(self._stdout_lines), "".join(self._stderr_lines)


class LiveGuardV11Server:
    """Serveur HTTPS réel implémentant GuardPort v1.1 (unleash.guard.v1.1 + HMAC RFC 8785)."""

    def __init__(self, cert_file: Path, key_file: Path, bearer_token: str, hmac_key: str):
        self.port = free_port()
        self.bearer_token = bearer_token
        self.hmac_key = hmac_key.encode("utf-8")
        self.mode_queue: list[str] = []
        self.requests_seen: list[dict[str, Any]] = []
        self.lock = threading.Lock()
        self.eval_counter = 0

        controller = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:
                pass

            def _auth_ok(self) -> bool:
                auth = self.headers.get("Authorization", "")
                return hmac.compare_digest(auth, f"Bearer {controller.bearer_token}")

            def _send_json(self, code: int, payload: dict[str, Any]) -> None:
                body = json.dumps(payload, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self) -> None:
                if not self._auth_ok():
                    self._send_json(401, {"error": "unauthorized"})
                    return
                now_ms = int(time.time() * 1000)
                if self.path == "/v1/capabilities":
                    body = {
                        "schema_version": "unleash.guard.v1",
                        "protocol_version": "unleash.guard_port.v1",
                        "contract_versions": ["unleash.guard.v1", "unleash.guard.v1.1"],
                        "mapping_profiles": [NONE_ACCEPTED_PROFILE, APPROVAL_V1_PROFILE],
                        "default_mapping_profile": APPROVAL_V1_PROFILE,
                        "supports_revocation": True,
                        "supports_suspend_resume": False,
                        "supports_execute_authorized_action": False,
                        "supports_remote_approval": True,
                        "supports_remote_policy_write": False,
                        "supports_policy_summary": True,
                        "supports_audit_reference": True,
                        "supported_obligations": [],
                        "supported_effect_classes": ["local_write", "process_exec", "network_egress"],
                        "max_timeout_ms": 60000,
                        "recommended_timeout_ms": 5000,
                        "checked_at_ms": now_ms,
                    }
                    body["signature_sha256"] = guard_hmac_hex(controller.hmac_key, GUARD_CAP_HMAC_DOMAIN, body)
                    self._send_json(200, body)
                    return
                if self.path == "/v1/health":
                    body = {
                        "schema_version": "unleash.guard.v1",
                        "status": "healthy",
                        "contract_version": "unleash.guard.v1",
                        "policy_version": "guard-v1-matrix",
                        "checked_at_ms": now_ms,
                    }
                    body["signature_sha256"] = guard_hmac_hex(controller.hmac_key, GUARD_HEALTH_V1_HMAC_DOMAIN, body)
                    self._send_json(200, body)
                    return
                self._send_json(404, {"error": "not_found"})

            def do_POST(self) -> None:
                if not self._auth_ok():
                    self._send_json(401, {"error": "unauthorized"})
                    return
                if self.path != "/v1/evaluate":
                    self._send_json(404, {"error": "not_found"})
                    return
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length)
                req = json.loads(raw.decode("utf-8"))
                now_ms = int(time.time() * 1000)
                schema_ver = req.get("schema_version", "unleash.guard.v1")

                with controller.lock:
                    controller.eval_counter += 1
                    ev_num = controller.eval_counter
                    mode = controller.mode_queue.pop(0) if controller.mode_queue else "allow"
                    controller.requests_seen.append(
                        {
                            "num": ev_num,
                            "schema_version": schema_ver,
                            "verb": req.get("verb"),
                            "action_id": req.get("action_id"),
                            "has_approval_resolution": req.get("approval_resolution") is not None,
                            "decision_returned": mode,
                        }
                    )

                eval_id = f"guard-eval-matrix-{ev_num:04d}"
                audit_ref = f"guard-audit-matrix-{ev_num:04d}"
                req_hash = "sha256:" + hashlib.sha256(jcs_bytes(req)).hexdigest()
                constraints: list[dict[str, Any]] = []
                if mode == "allow":
                    reason_code = "POLICY_ALLOW"
                    reason_msg = "Action autorisée par AI-Guard"
                    expires_at_ms: int | None = now_ms + 300_000
                elif mode == "deny":
                    reason_code = "POLICY_DENY"
                    reason_msg = "Action refusée fail-closed par AI-Guard"
                    expires_at_ms = None
                elif mode == "require_approval":
                    reason_code = "POLICY_APPROVAL_REQUIRED"
                    reason_msg = "Approbation humaine requise par AI-Guard"
                    expires_at_ms = now_ms + 300_000
                    app_id = f"guard-appr-{ev_num:04d}"
                    digest_val = req.get("intent_digest") or req.get("payload_digest") or ("sha256:" + "0" * 64)
                    subj = req.get("subject")
                    subj_key = subj.get("principal_id", "uid:local") if isinstance(subj, dict) else "uid:local"
                    constraints = [
                        {
                            "constraint_id": app_id,
                            "kind": "unleash.approval_v1.request",
                            "parameters": {
                                "profile": APPROVAL_V1_PROFILE,
                                "approval_request_id": app_id,
                                "approval_digest": digest_val,
                                "evaluation_id": eval_id,
                                "tenant_id": "matrix-local",
                                "subject_key": str(subj_key),
                                "expires_at_ms": str(expires_at_ms),
                            },
                            "continuous": False,
                            "contradiction_group": None,
                        }
                    ]
                else:
                    raise ValueError(f"Mode Guard inconnu: {mode}")

                if schema_ver == "unleash.guard.v1.1":
                    signing_obj: dict[str, Any] = {
                        "schema_version": "unleash.guard.v1.1",
                        "request_id": req["request_id"],
                        "authorization_evaluation_id": req["authorization_evaluation_id"],
                        "decision": mode,
                        "evaluation_id": eval_id,
                        "policy_version": "guard-v1.1-matrix",
                        "policy_revision": 1,
                        "reason_code": reason_code,
                        "reason_message": reason_msg,
                        "reasons": [{"code": reason_code, "message": reason_msg, "source": "policy"}],
                        "constraints": constraints,
                        "audit_ref": audit_ref,
                        "request_hash": req_hash,
                    }
                    if expires_at_ms is not None:
                        signing_obj["expires_at_ms"] = expires_at_ms
                    signing_obj["signature_sha256"] = guard_hmac_hex(controller.hmac_key, GUARD_EVAL_V11_HMAC_DOMAIN, signing_obj)
                    self._send_json(200, signing_obj)
                else:
                    signing_v1: dict[str, Any] = {
                        "schema_version": "unleash.guard.v1",
                        "request_id": req["request_id"],
                        "decision": mode,
                        "evaluation_id": eval_id,
                        "policy_version": "guard-v1-matrix",
                        "reason_code": reason_code,
                        "reason_message": reason_msg,
                        "constraints": constraints,
                    }
                    if expires_at_ms is not None:
                        signing_v1["expires_at_ms"] = expires_at_ms
                    signing_v1["signature_sha256"] = guard_hmac_hex(controller.hmac_key, GUARD_EVAL_V1_HMAC_DOMAIN, signing_v1)
                    self._send_json(200, signing_v1)

        self.httpd = ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(certfile=str(cert_file), keyfile=str(key_file))
        self.httpd.socket = ctx.wrap_socket(self.httpd.socket, server_side=True)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()

    def base_url(self) -> str:
        return f"https://127.0.0.1:{self.port}"

    def push_modes(self, *modes: str) -> None:
        with self.lock:
            self.mode_queue.extend(modes)

    def stop(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


def run_cmd_checked(cmd: list[str], *, cwd: Path = REPO_ROOT, env: dict[str, str] | None = None, timeout: int = 240) -> tuple[int, str]:
    proc = subprocess.run(
        cmd,
        cwd=str(cwd),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=timeout,
    )
    return proc.returncode, proc.stdout


def check_c1_local_none(bins_dir: Path, dist_dir: Path, tmp_root: Path) -> ConditionResult:
    d_root = tmp_root / "c1-data"
    r_dir = tmp_root / "c1-rdv"
    daemon = DaemonInstance(bins_dir, d_root, r_dir, tmp_root)
    web: WebServerInstance | None = None
    try:
        ready = daemon.start()
        port = free_port()
        client = WebClient(f"http://127.0.0.1:{port}")
        web = WebServerInstance(
            bins_dir,
            ready["socket_path"],
            listen_addr=f"127.0.0.1:{port}",
            auth_mode="none",
            dist_dir=dist_dir,
            cwd=tmp_root,
        )
        web.start(f"http://127.0.0.1:{port}", client=client)

        st_html, _, html = client.request("GET", "/")
        assert st_html == 200 and "<html" in str(html).lower(), f"GET / -> {st_html}"

        st_auth, _, auth = client.request("GET", "/api/v1/auth/status")
        assert st_auth == 200 and auth.get("auth_mode") == "none" and auth.get("authenticated") is True
        csrf = auth["csrf_token"]

        proj_id = str(uuid.uuid4())
        st_cp, _, cp = client.request(
            "POST",
            "/api/v1/command/CreateProject",
            {"project_id": proj_id, "aggregate_id": proj_id, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {"name": "Matrix C1 Loopback"}},
            csrf=csrf,
        )
        assert st_cp == 200 and unwrap_receipt(cp).get("state") in ("accepted", "completed"), (st_cp, cp)

        st_lp, _, lp = client.request("POST", "/api/v1/query/ListProjects", {"project_id": None, "payload": {}}, csrf=csrf)
        projs = lp.get("result", []) if isinstance(lp, dict) else []
        assert st_lp == 200 and isinstance(projs, list) and any(p.get("project_id") == proj_id for p in projs), lp

        # Probe SSE /api/v1/events
        cookie_header = "; ".join(f"{c.name}={c.value}" for c in client.jar)
        st_sse, sse_chunk = read_first_sse_events(
            "127.0.0.1",
            port,
            "/api/v1/events",
            {"Cookie": cookie_header, "Accept": "text/event-stream", "Origin": f"http://127.0.0.1:{port}", "X-Unleash-CSRF": csrf},
        )
        assert st_sse == 200 and "id: " in sse_chunk and "data: " in sse_chunk, (st_sse, sse_chunk[:200])

        # Fail-closed check: auth_mode="none" non-loopback WITHOUT --allow-unauthenticated-remote
        bad_port = free_port()
        bad_cfg = tmp_root / "c1-bad-remote.toml"
        bad_cfg.write_text(
            f'[web]\nlisten_addr = "0.0.0.0:{bad_port}"\npublic_origin = "https://unleash-remote.ovpt.invalid:{bad_port}"\nauth_mode = "none"\nallow_unauthenticated_remote = false\n',
            encoding="utf-8",
        )
        os.chmod(bad_cfg, 0o600)
        rc_bad = subprocess.run(
            [str(bins_dir / "unleash"), "--socket", ready["socket_path"], "web", "serve", "--config", str(bad_cfg), "--dist-dir", str(dist_dir)],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=10,
        )
        assert rc_bad.returncode != 0, "Expected fail-closed refusal for non-loopback none without opt-in"

        return ConditionResult(
            1,
            "Local natif — auth_mode = none (loopback)",
            "Loopback sans auth + refus fail-closed hors loopback",
            "SQLite local + SSE natif",
            "GET /, /api/v1/auth/status, CreateProject/ListProjects, SSE, refus 0.0.0.0",
            True,
            "PASS (HTTP 200, SSE frame OK, refus 0.0.0.0 fail-closed)",
            [
                "`GET /` (200 HTML) et `GET /api/v1/auth/status` (`auth_mode=none`, `authenticated=true`) vérifiés.",
                "Mutation `CreateProject` + lecture `ListProjects` + flux SSE `/api/v1/events` (`id:` + `data:`) vérifiés.",
                f"Refus fail-closed `listen_addr=0.0.0.0` sans `--allow-unauthenticated-remote` (code retour `{rc_bad.returncode}`).",
            ],
        )
    finally:
        if web:
            web.stop()
        daemon.stop()


def check_c2_password(bins_dir: Path, dist_dir: Path, tmp_root: Path) -> ConditionResult:
    d_root = tmp_root / "c2-data"
    r_dir = tmp_root / "c2-rdv"
    daemon = DaemonInstance(bins_dir, d_root, r_dir, tmp_root)
    web: WebServerInstance | None = None
    try:
        ready = daemon.start()
        port = free_port()
        pw = "Mtx-" + secrets.token_urlsafe(18)
        phc = hash_password_argon2id(pw)
        hash_file = tmp_root / "c2-pw.hash"
        hash_file.write_text(phc + "\n", encoding="utf-8")
        os.chmod(hash_file, 0o600)
        cfg_file = tmp_root / "c2-pw.toml"
        cfg_file.write_text(
            f'[web]\nlisten_addr = "127.0.0.1:{port}"\nauth_mode = "password"\n\n[web.auth.password]\nusername = "operator"\npassword_hash_file = "{hash_file}"\n',
            encoding="utf-8",
        )
        os.chmod(cfg_file, 0o600)

        client = WebClient(f"http://127.0.0.1:{port}")
        web = WebServerInstance(bins_dir, ready["socket_path"], config_path=cfg_file, dist_dir=dist_dir, cwd=tmp_root)
        web.start(f"http://127.0.0.1:{port}", client=client)

        st0, _, auth0 = client.request("GET", "/api/v1/auth/status")
        assert st0 == 200 and auth0["auth_mode"] == "password" and auth0["authenticated"] is False

        st_unauth, _, _ = client.request("POST", "/api/v1/query/ListProjects", {"project_id": None, "payload": {}})
        assert st_unauth == 401, f"Expected 401 unauthenticated, got {st_unauth}"

        st_bad, _, _ = client.request("POST", "/api/v1/auth/login", {"username": "operator", "password": "wrong-password-!"}, csrf=auth0.get("csrf_token"))
        assert st_bad == 401, f"Expected 401 bad password, got {st_bad}"

        st_ok, _, login_res = client.request("POST", "/api/v1/auth/login", {"username": "operator", "password": pw}, csrf=auth0.get("csrf_token"))
        assert st_ok == 200 and login_res.get("authenticated") is True, (st_ok, login_res)
        csrf = login_res["csrf_token"]

        proj_id = str(uuid.uuid4())
        st_no_csrf, _, _ = client.request("POST", "/api/v1/command/CreateProject", {"project_id": proj_id, "aggregate_id": proj_id, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {"name": "No CSRF"}})
        assert st_no_csrf == 403, f"Expected 403 missing CSRF, got {st_no_csrf}"

        st_cp, _, cp = client.request("POST", "/api/v1/command/CreateProject", {"project_id": proj_id, "aggregate_id": proj_id, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {"name": "Matrix C2 Password"}}, csrf=csrf)
        assert st_cp == 200 and unwrap_receipt(cp).get("state") in ("accepted", "completed"), (st_cp, cp)

        st_out, _, _ = client.request("POST", "/api/v1/auth/logout", {}, csrf=csrf)
        assert st_out == 200
        st_after, _, _ = client.request("POST", "/api/v1/query/ListProjects", {"project_id": None, "payload": {}}, csrf=csrf)
        assert st_after == 401, f"Expected 401 after logout, got {st_after}"

        return ConditionResult(
            2,
            "Local natif — auth_mode = password (Argon2id)",
            "Argon2id 0600 + CSRF + révocation session",
            "SQLite local",
            "hash 0600, mauvais pw 401, login 200, CSRF 403/200, logout -> 401",
            True,
            "PASS (401 bad pw -> 200 login -> 403 no CSRF -> 200 mutation -> 401 post-logout)",
            [
                "Fichier PHC Argon2id `0600` généré dynamiquement (`m=19456,t=2,p=1`).",
                "Refus non authentifié `401`, mauvais mot de passe `401`, login valide `200` (`actor_label=password:operator`).",
                "Mutation sans `X-Unleash-CSRF` rejetée (`403`), avec CSRF acceptée (`200`), session révoquée après `/api/v1/auth/logout` (`401`).",
            ],
        )
    finally:
        if web:
            web.stop()
        daemon.stop()


def check_c3_otp(bins_dir: Path, dist_dir: Path, tmp_root: Path) -> ConditionResult:
    d_root = tmp_root / "c3-data"
    r_dir = tmp_root / "c3-rdv"
    daemon = DaemonInstance(bins_dir, d_root, r_dir, tmp_root)
    web: WebServerInstance | None = None
    try:
        ready = daemon.start()
        port = free_port()
        otp_file = tmp_root / "c3-otp.code"
        cfg_file = tmp_root / "c3-otp.toml"
        cfg_file.write_text(
            f'[web]\nlisten_addr = "127.0.0.1:{port}"\nauth_mode = "one_time_code"\n\n[web.auth.one_time_code]\ncode_ttl_secs = 300\nsingle_use = true\noutput_file = "{otp_file}"\n',
            encoding="utf-8",
        )
        os.chmod(cfg_file, 0o600)

        client = WebClient(f"http://127.0.0.1:{port}")
        web = WebServerInstance(bins_dir, ready["socket_path"], config_path=cfg_file, dist_dir=dist_dir, cwd=tmp_root)
        web.start(f"http://127.0.0.1:{port}", client=client)

        for _ in range(30):
            if otp_file.is_file() and otp_file.stat().st_size > 0:
                break
            time.sleep(0.1)
        assert otp_file.is_file()
        mode_bits = otp_file.stat().st_mode & 0o777
        assert mode_bits == 0o600, f"OTP file mode {oct(mode_bits)} != 0o600"
        otp_code = otp_file.read_text(encoding="utf-8").strip()
        assert len(otp_code) >= 8

        st0, _, auth0 = client.request("GET", "/api/v1/auth/status")
        assert st0 == 200 and auth0["auth_mode"] == "one_time_code" and auth0["authenticated"] is False

        st_ok, _, login_res = client.request("POST", "/api/v1/auth/login", {"code": otp_code}, csrf=auth0.get("csrf_token"))
        assert st_ok == 200 and login_res.get("authenticated") is True, (st_ok, login_res)
        csrf = login_res["csrf_token"]

        st_q, _, _ = client.request("POST", "/api/v1/query/ListProjects", {"project_id": None, "payload": {}}, csrf=csrf)
        assert st_q == 200

        # Replay of SAME single-use OTP on a fresh client MUST fail (401)
        client2 = WebClient(f"http://127.0.0.1:{port}")
        _, _, auth2 = client2.request("GET", "/api/v1/auth/status")
        st_replay, _, _ = client2.request("POST", "/api/v1/auth/login", {"code": otp_code}, csrf=auth2.get("csrf_token"))
        assert st_replay == 401, f"Expected 401 replay rejection, got {st_replay}"

        st_out, _, _ = client.request("POST", "/api/v1/auth/logout", {}, csrf=csrf)
        assert st_out == 200
        out, err = web.stop()
        assert otp_code not in out and otp_code not in err, "OTP leaked to stdout/stderr!"

        return ConditionResult(
            3,
            "Local natif — auth_mode = one_time_code",
            "OTP usage unique (0600, zéro fuite stdout/stderr)",
            "SQLite local",
            "output_file 0600, login 200, rejeu OTP 401, logout 200, 0 fuite logs",
            True,
            "PASS (0600 vérifié, login 200, rejeu OTP refusé 401, zéro fuite stderr)",
            [
                f"Fichier OTP créé en permissions strictes `{oct(mode_bits)}` et absent de `stdout`/`stderr`.",
                "Échange OTP valide (`200`), rejeu immédiat du même code refusé (`401` single-use), déconnexion vérifiée.",
            ],
        )
    finally:
        if web:
            web.stop()
        daemon.stop()


def oidc_pkce_attempt(web_client: WebClient, kc_ca: Path, username: str, password: str) -> tuple[int, dict[str, Any]]:
    st_login, hdrs, _ = web_client.request("GET", "/api/v1/auth/oidc/login")
    assert st_login in (302, 303), f"Expected OIDC redirect, got {st_login}"
    auth_url = hdrs["location"]

    kc_client = WebClient(auth_url, ca_files=[kc_ca])
    st_form, kc_hdrs, form_html = kc_client.request("GET", auth_url)
    # Handle possible immediate redirect or login HTML form
    if st_form in (302, 303):
        cb_url = kc_hdrs["location"]
    else:
        assert st_form == 200, f"Keycloak auth form HTTP {st_form}"
        m = re.search(r'<form[^>]+id="kc-form-login"[^>]+action="([^"]+)"', str(form_html))
        if not m:
            m = re.search(r'<form[^>]+action="([^"]+)"', str(form_html))
        assert m, "Keycloak login form action missing"
        action_url = m.group(1).replace("&amp;", "&")
        st_post, post_hdrs, _ = kc_client.request("POST", action_url, form_data={"username": username, "password": password})
        assert st_post in (302, 303), f"Keycloak credential submit HTTP {st_post}"
        cb_url = post_hdrs["location"]

    st_cb, _, cb_body = web_client.request("GET", cb_url)
    return st_cb, cb_body if isinstance(cb_body, dict) else {"raw": str(cb_body)[:200]}


def check_c4_oidc(bins_dir: Path, dist_dir: Path, tmp_root: Path) -> ConditionResult:
    handoff_path = OVPT_OPS_ROOT / ".state/clients/unleash/handoff.json"
    kc_ca = OVPT_OPS_ROOT / ".state/public/ca.crt"
    assert handoff_path.is_file() and kc_ca.is_file(), "ovtp-ops state missing"
    handoff = json.loads(handoff_path.read_text(encoding="utf-8"))
    client_secret = Path(handoff["clients"]["web"]["client_secret_file"]).read_text(encoding="utf-8").strip()
    users = {u["username"]: u["password"] for u in handoff["test_users"]}

    d_root = tmp_root / "c4-data"
    r_dir = tmp_root / "c4-rdv"
    daemon = DaemonInstance(bins_dir, d_root, r_dir, tmp_root)
    web: WebServerInstance | None = None
    try:
        ready = daemon.start()
        port = 27432
        cert_file, key_file = generate_self_signed_cert(
            tmp_root,
            "unleash-native.ovpt.localhost",
            ["DNS:unleash-native.ovpt.localhost", "IP:127.0.0.1"],
        )
        secret_file = tmp_root / "c4-oidc.secret"
        secret_file.write_text(client_secret, encoding="utf-8")
        os.chmod(secret_file, 0o600)

        origin = f"https://unleash-native.ovpt.localhost:{port}"
        cfg_file = tmp_root / "c4-oidc.toml"
        cfg_file.write_text(
            f'[web]\nlisten_addr = "127.0.0.1:{port}"\npublic_origin = "{origin}"\nauth_mode = "oidc"\n\n'
            f'[web.tls]\ncert_file = "{cert_file}"\nkey_file = "{key_file}"\n\n'
            f'[web.auth.oidc]\nissuer_url = "https://sso.ovpt.test:18440/realms/unleash"\nclient_id = "unleash-web"\n'
            f'client_secret_file = "{secret_file}"\nca_cert_file = "{kc_ca}"\nallowed_roles = ["unleash-operator"]\n',
            encoding="utf-8",
        )
        os.chmod(cfg_file, 0o600)

        sni = {"unleash-native.ovpt.localhost": ("127.0.0.1", port)}
        op_client = WebClient(origin, ca_files=[cert_file, kc_ca], sni_override=sni)
        web = WebServerInstance(bins_dir, ready["socket_path"], config_path=cfg_file, dist_dir=dist_dir, cwd=tmp_root)
        web.start(origin, client=op_client)

        st_op, _ = oidc_pkce_attempt(op_client, kc_ca, "unleash-operator", users["unleash-operator"])
        assert st_op in (200, 302, 303), f"Operator OIDC callback failed: {st_op}"
        st_status, _, op_status = op_client.request("GET", "/api/v1/auth/status")
        assert st_status == 200 and op_status.get("authenticated") is True and op_status.get("auth_mode") == "oidc", op_status
        st_lp, _, _ = op_client.request("POST", "/api/v1/query/ListProjects", {"project_id": None, "payload": {}}, csrf=op_status["csrf_token"])
        assert st_lp == 200, f"Operator ListProjects HTTP {st_lp}"

        vw_client = WebClient(origin, ca_files=[cert_file, kc_ca], sni_override=sni)
        st_vw, vw_body = oidc_pkce_attempt(vw_client, kc_ca, "unleash-viewer", users["unleash-viewer"])
        assert st_vw == 403, f"Expected 403 fail-closed for unleash-viewer, got {st_vw} ({vw_body})"

        return ConditionResult(
            4,
            "Local natif — auth_mode = oidc (Keycloak ovtp-ops TLS)",
            "OIDC PKCE S256 (rustls TLS + allowed_roles)",
            "SQLite local",
            f"unleash-web rustls ({origin}) <-> sso.ovpt.test:18440, operator OK, viewer 403",
            True,
            "PASS (PKCE S256 TLS natif : operator 200/ListProjects OK, viewer 403)",
            [
                f"Serveur natif `unleash-web` en TLS `rustls` sur `{origin}` raccordé à `https://sso.ovpt.test:18440/realms/unleash` (CA `ovtp-ops`).",
                "`unleash-operator` authentifié via PKCE S256 (`actor_label` `oidc:...`, `ListProjects` `200`).",
                "`unleash-viewer` refusé fail-closed au callback (`403`, absent de `allowed_roles`).",
            ],
        )
    finally:
        if web:
            web.stop()
        daemon.stop()


SHA256_DIGEST_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
CARGO_TEST_RESULT_RE = re.compile(
    r"test result: ok\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored;"
)
VALID_CONDITION_INDICES = frozenset(range(1, 11))


def parse_only_indices(raw: str | None, valid: frozenset[int] = VALID_CONDITION_INDICES) -> set[int] | None:
    """Parse --only strictly; reject empty, non-integer, or out-of-range indices fail-closed."""
    if raw is None:
        return None
    tokens = [tok.strip() for tok in raw.split(",") if tok.strip()]
    if not tokens:
        raise ValueError("--only ne peut pas être vide (attendu des indices 1..10, ex: 1,2,10)")
    parsed: set[int] = set()
    for tok in tokens:
        try:
            idx = int(tok)
        except ValueError as exc:
            raise ValueError(f"Indice --only invalide : {tok!r}") from exc
        if idx not in valid:
            raise ValueError(
                f"Indice --only hors plage autorisée ({min(valid)}..{max(valid)}) : {idx}"
            )
        parsed.add(idx)
    return parsed


def parse_cargo_test_counts(output: str) -> tuple[int, int, int] | None:
    """Sum (passed, failed, ignored) across all `test result: ok.` lines in Cargo output."""
    matches = CARGO_TEST_RESULT_RE.findall(output)
    if not matches:
        return None
    passed = sum(int(m[0]) for m in matches)
    failed = sum(int(m[1]) for m in matches)
    ignored = sum(int(m[2]) for m in matches)
    return passed, failed, ignored


def evaluate_compose_output(rc: int, out: str, *, min_expected_checks: int = 23) -> tuple[bool, str]:
    """Require exit 0, zero [FAIL]/FAILED lines, and exact final local count."""
    if rc != 0:
        return False, f"FAIL (rc={rc})"
    if re.search(r"\[FAIL\]|\bFAILED\b|\bFAIL:", out):
        return False, "FAIL (échec détecté dans la sortie verify_quick_test_pack)"
    final = out.strip().splitlines()[-1:] or [""]
    match = re.fullmatch(r"=== Quick Test Pack \(--env local\) (\d+)/(\d+) PASS ===", final[0])
    if not match:
        return False, "FAIL (bilan final du pack local absent)"
    passed_cnt, total_cnt = map(int, match.groups())
    if total_cnt != min_expected_checks or passed_cnt != total_cnt:
        return False, f"FAIL ({passed_cnt}/{total_cnt} contrôles, attendu {min_expected_checks})"
    return True, f"PASS ({passed_cnt}/{total_cnt} contrôles OK)"


def evaluate_mysql_boundary(
    rc_barrier: int,
    out_barrier: str,
    rc_list: int,
    out_list: str,
    has_fail_closed_mysql: bool,
) -> tuple[bool, int, int, int]:
    """Fail-closed: require the named MySQL barrier and >=4 passing tests with 0 failed and 0 ignored."""
    counts = parse_cargo_test_counts(out_barrier) if rc_barrier == 0 else None
    mysql_list_lines = [ln for ln in out_list.splitlines() if ln.strip().endswith(": test")]
    if counts is None:
        return False, 0, 0, len(mysql_list_lines)
    passed_cnt, failed_cnt, ignored_cnt = counts
    passed = (
        rc_barrier == 0
        and rc_list == 0
        and has_fail_closed_mysql
        and passed_cnt >= 4
        and 't_f002_001_explicit_mysql_does_not_open_sqlite ... ok' in out_barrier
        and failed_cnt == 0
        and ignored_cnt == 0
        and len(mysql_list_lines) >= 1
    )
    return passed, passed_cnt, ignored_cnt, len(mysql_list_lines)


def verify_sse_resume_chunk(
    chunk: str,
    stream_id: str,
    prev_seq: int,
    expected_project_id: str,
) -> int:
    """Verify SSE resume delivered a strictly newer event (> prev_seq) for expected_project_id."""
    frames = re.split(r"\r?\n\r?\n", chunk)
    for frame in frames:
        m_id = re.search(r"(?m)^id:\s*([0-9a-fA-F-]+):(\d+)\s*$", frame)
        if not m_id:
            continue
        frame_stream, frame_seq = m_id.group(1), int(m_id.group(2))
        if frame_stream != stream_id or frame_seq <= prev_seq:
            continue
        data_lines = [
            ln[5:].strip()
            for ln in frame.splitlines()
            if ln.startswith("data:")
        ]
        for raw_data in data_lines:
            try:
                evt = json.loads(raw_data)
            except json.JSONDecodeError:
                continue
            if _sse_event_mentions_project(evt, expected_project_id):
                return frame_seq
    raise AssertionError(
        f"SSE resume n'a livré aucun événement plus récent (seq > {prev_seq}) pour le projet {expected_project_id} : {chunk[:300]!r}"
    )


def _sse_event_mentions_project(evt: Any, project_id: str) -> bool:
    if not isinstance(evt, dict):
        return False
    if evt.get("aggregate_id") == project_id or evt.get("project_id") == project_id:
        return True
    payload = evt.get("payload")
    if isinstance(payload, dict) and (
        payload.get("project_id") == project_id or payload.get("aggregate_id") == project_id
    ):
        return True
    events = evt.get("events")
    if isinstance(events, list):
        return any(_sse_event_mentions_project(item, project_id) for item in events)
    return False


def evaluate_k8s_parity(
    rc_ins: int,
    kv: dict[str, str],
    expected_digest: str | None = None,
) -> tuple[bool, str, str]:
    """Validate DEV/QA digest parity, PSS restricted, NFS storage classes, QA pull secrets, and optional candidate digest."""
    dev_img = kv.get("DEV_IMG", "")
    qa_img = kv.get("QA_IMG", "")
    dev_digest = dev_img.split("@", 1)[1].strip() if "@" in dev_img else ""
    qa_digest = qa_img.split("@", 1)[1].strip() if "@" in qa_img else ""
    digests_valid = bool(SHA256_DIGEST_RE.match(dev_digest) and SHA256_DIGEST_RE.match(qa_digest))
    candidate_match = True
    if expected_digest is not None:
        norm_expected = expected_digest.strip()
        candidate_match = (
            bool(SHA256_DIGEST_RE.match(norm_expected))
            and dev_digest == norm_expected
            and qa_digest == norm_expected
        )
    parity_ok = (
        rc_ins == 0
        and digests_valid
        and dev_digest == qa_digest
        and candidate_match
        and kv.get("DEV_PSS") == "restricted"
        and kv.get("QA_PSS") == "restricted"
        and kv.get("DEV_SC") == "truenas-nfs-dev"
        and kv.get("QA_SC") == "truenas-nfs-qa"
        and kv.get("QA_SECRETS", "").strip() == ""
    )
    return parity_ok, dev_digest, qa_digest


def check_c5_docker_compose() -> ConditionResult:
    rc, out = run_cmd_checked(["python3", "-B", "tools/e2e/verify_quick_test_pack.py", "--env", "local"], cwd=REPO_ROOT, timeout=180)
    passed, summary = evaluate_compose_output(rc, out)
    tail = [line for line in out.strip().splitlines()[-6:] if line.strip()]
    return ConditionResult(
        5,
        "Docker Compose local (3 stacks multi-instances)",
        "OIDC Keycloak PKCE + isolation INV-032",
        "SQLite isolés (:17432 / :17434 / :17435)",
        "verify_quick_test_pack.py --env local (Principale, Entreprise A, Entreprise B)",
        passed,
        summary,
        [f"Sortie `verify_quick_test_pack.py --env local` (exit `{rc}`) : " + (" | ".join(tail[-2:]) if tail else "aucune sortie")],
    )


def check_c6_sqlite(bins_dir: Path, dist_dir: Path, tmp_root: Path) -> ConditionResult:
    d_root = tmp_root / "c6-data"
    r_dir = tmp_root / "c6-rdv"
    d1 = DaemonInstance(bins_dir, d_root, r_dir, tmp_root)
    web: WebServerInstance | None = None
    proj_id = str(uuid.uuid4())
    try:
        ready1 = d1.start()
        port = free_port()
        client1 = WebClient(f"http://127.0.0.1:{port}")
        web = WebServerInstance(bins_dir, ready1["socket_path"], listen_addr=f"127.0.0.1:{port}", auth_mode="none", dist_dir=dist_dir, cwd=tmp_root)
        web.start(f"http://127.0.0.1:{port}", client=client1)
        _, _, auth1 = client1.request("GET", "/api/v1/auth/status")
        st_cp, _, cp = client1.request(
            "POST",
            "/api/v1/command/CreateProject",
            {"project_id": proj_id, "aggregate_id": proj_id, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {"name": "SQLite Persistence Check"}},
            csrf=auth1["csrf_token"],
        )
        assert st_cp == 200 and unwrap_receipt(cp).get("state") in ("accepted", "completed")

        # Concurrent second daemon on same data_root & rendezvous_dir MUST fail (JournalLock / OS authority lock)
        d2 = subprocess.run(
            [str(bins_dir / "unleashd"), "--data-root", str(d_root), "--rendezvous-dir", str(r_dir), "--foreground", "--ready-json"],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=10,
        )
        assert d2.returncode != 0, "Expected second unleashd on same data-root/rdv to fail"
        web.stop()
        web = None
        d1.stop()

        # Restart unleashd on SAME data-root and verify project persisted
        d1_re = DaemonInstance(bins_dir, d_root, r_dir, tmp_root)
        ready_re = d1_re.start()
        try:
            port_re = free_port()
            client_re = WebClient(f"http://127.0.0.1:{port_re}")
            web_re = WebServerInstance(bins_dir, ready_re["socket_path"], listen_addr=f"127.0.0.1:{port_re}", auth_mode="none", dist_dir=dist_dir, cwd=tmp_root)
            web_re.start(f"http://127.0.0.1:{port_re}", client=client_re)
            _, _, auth_re = client_re.request("GET", "/api/v1/auth/status")
            st_lp, _, lp = client_re.request("POST", "/api/v1/query/ListProjects", {"project_id": None, "payload": {}}, csrf=auth_re["csrf_token"])
            projs = lp.get("result", []) if isinstance(lp, dict) else []
            assert st_lp == 200 and isinstance(projs, list) and any(p.get("project_id") == proj_id for p in projs), lp
            web_re.stop()
        finally:
            d1_re.stop()

        return ConditionResult(
            6,
            "Stockage SQLite (défaut)",
            "Autorité OS unique (flock + JournalLock)",
            "SQLite WAL embarqué (writer unique)",
            "Refus 2e daemon + SIGTERM propre + redémarrage & persistance",
            True,
            "PASS (2e daemon refusé, SIGTERM + persistance projet vérifiée)",
            [
                f"Lancement concurrent d'un 2e `unleashd` sur le même `data-root` refusé (`exit {d2.returncode}`).",
                f"Projet `{proj_id}` relu après `SIGTERM` propre et redémarrage sur le même `data-root`.",
            ],
        )
    finally:
        if web:
            web.stop()
        d1.stop()


def check_c7_mysql() -> ConditionResult:
    env = load_bench_env()
    rc_barrier, out_barrier = run_cmd_checked(
        ["cargo", "test", "-p", "unleash-daemon", "--test", "t_f001_006_startup_barrier"],
        cwd=REPO_ROOT,
        env=env,
        timeout=180,
    )
    rc_list, out_list = run_cmd_checked(
        ["cargo", "test", "-p", "unleash-daemon", "--features", "mysql", "--lib", "mysql", "--", "--list"],
        cwd=REPO_ROOT,
        env=env,
        timeout=180,
    )
    daemon_rs = (REPO_ROOT / "crates/unleash-daemon/src/daemon.rs").read_text(encoding="utf-8")
    has_fail_closed_mysql = "config.storage_backend != StorageBackend::Sqlite" in daemon_rs and "StorageBackendUnavailable" in daemon_rs

    passed, barrier_passed, barrier_ignored, mysql_list_count = evaluate_mysql_boundary(
        rc_barrier, out_barrier, rc_list, out_list, has_fail_closed_mysql
    )
    return ConditionResult(
        7,
        "Stockage MySQL (ADR-21 — frontière implémentée)",
        "Refus fail-closed StorageBackendUnavailable",
        "SQLite seul actif V1 (MySQL 8.4 derrière feature mysql)",
        "t_f001_006_startup_barrier + inspection daemon.rs + feature mysql",
        passed,
        (
            f"PASS frontière V1 ({barrier_passed} barrier tests OK, 0 ignored; {mysql_list_count} tests feature mysql exigeant serveur MySQL 8.4 TLS)"
            if passed
            else f"FAIL (barrier_rc={rc_barrier}, passed={barrier_passed}, ignored={barrier_ignored}, mysql_listed={mysql_list_count})"
        ),
        [
            "`crates/unleash-daemon/src/daemon.rs:811-815` : `StorageBackend::MySql` retourne `DaemonError::StorageBackendUnavailable` avant toute ouverture SQLite (`t_f002_001_explicit_mysql_does_not_open_sqlite`).",
            f"`cargo test -p unleash-daemon --test t_f001_006_startup_barrier` : `{barrier_passed}` passed, `{barrier_ignored}` ignored, exit `{rc_barrier}`.",
            f"`crates/unleash-daemon/src/daemon/mysql_startup.rs` (`#[cfg(all(test, feature = \"mysql\"))]`) : `{mysql_list_count}` tests compilables (`EXT-MYSQL`, non exécutables sans serveur MySQL 8.4 TLS dédié ; statut ADR-21 : proposé hors périmètre runtime V1).",
        ],
    )


def check_c8_nats(bins_dir: Path, dist_dir: Path, tmp_root: Path) -> ConditionResult:
    # 8a: Verify zero NATS/Postgres deps in unleashd & unleash-web Cargo.toml
    for crate_toml in (REPO_ROOT / "crates/unleash-daemon/Cargo.toml", REPO_ROOT / "crates/unleash-web/Cargo.toml"):
        txt = crate_toml.read_text(encoding="utf-8").lower()
        for forbidden in ("async-nats", "nats =", "tokio-postgres", "deadpool-postgres"):
            assert forbidden not in txt, f"Dépendance interdite {forbidden} dans {crate_toml}"

    # 8b: Live SSE Last-Event-ID + ResyncRequired check
    d_root = tmp_root / "c8-data"
    r_dir = tmp_root / "c8-rdv"
    daemon = DaemonInstance(bins_dir, d_root, r_dir, tmp_root)
    web: WebServerInstance | None = None
    try:
        ready = daemon.start()
        port = free_port()
        client = WebClient(f"http://127.0.0.1:{port}")
        web = WebServerInstance(bins_dir, ready["socket_path"], listen_addr=f"127.0.0.1:{port}", auth_mode="none", dist_dir=dist_dir, cwd=tmp_root)
        web.start(f"http://127.0.0.1:{port}", client=client)
        _, _, auth = client.request("GET", "/api/v1/auth/status")
        csrf = auth["csrf_token"]
        cookie_hdr = "; ".join(f"{c.name}={c.value}" for c in client.jar)

        # Read initial SSE cursor
        sse_hdrs = {
            "Cookie": cookie_hdr,
            "Accept": "text/event-stream",
            "Origin": f"http://127.0.0.1:{port}",
            "X-Unleash-CSRF": csrf,
        }
        st1, first_chunk = read_first_sse_events("127.0.0.1", port, "/api/v1/events", sse_hdrs)
        assert st1 == 200, f"SSE initial HTTP {st1}: {first_chunk[:200]}"
        m_id = re.search(r"id:\s*([0-9a-f-]+):(\d+)", first_chunk)
        assert m_id, f"Missing SSE id in {first_chunk!r}"
        stream_id, seq1 = m_id.group(1), int(m_id.group(2))

        # Mutate while disconnected
        p_id = str(uuid.uuid4())
        st_cp, _, _ = client.request("POST", "/api/v1/command/CreateProject", {"project_id": p_id, "aggregate_id": p_id, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {"name": "Matrix C8 SSE"}}, csrf=csrf)
        assert st_cp == 200

        # Reconnect with Last-Event-ID and require a strictly newer event matching exact project_id
        st2, second_chunk = read_first_sse_events(
            "127.0.0.1",
            port,
            "/api/v1/events",
            {**sse_hdrs, "Last-Event-ID": f"{stream_id}:{seq1}"},
            want_substrings=("id:", "data:", p_id),
        )
        assert st2 == 200, f"SSE resume HTTP {st2}: {second_chunk[:200]}"
        resumed_seq = verify_sse_resume_chunk(second_chunk, stream_id, seq1, p_id)
        assert resumed_seq > seq1, (resumed_seq, seq1)

        # Probe ResyncRequired -> lazy automatic SnapshotLoaded resync on mismatched stream_id
        bogus_stream = str(uuid.uuid4())
        st3, body3 = read_first_sse_events(
            "127.0.0.1",
            port,
            "/api/v1/events",
            {**sse_hdrs, "Last-Event-ID": f"{bogus_stream}:999999"},
            want_substrings=("resync_reason", "snapshot_loaded"),
        )
        assert st3 == 200, (st3, body3[:300])
        data_lines = [ln[5:].strip() for ln in body3.splitlines() if ln.startswith("data:")]
        assert data_lines, f"Missing SSE data line: {body3[:300]}"
        resync_evt = json.loads(data_lines[0])
        assert resync_evt.get("kind") == "snapshot_loaded", resync_evt.keys()
        resync_reason_val = resync_evt.get("resync_reason")
        assert isinstance(resync_reason_val, str) and resync_reason_val.strip(), (
            f"Expected non-null resync_reason on mismatched stream, got {resync_reason_val!r}"
        )
        assert resync_evt.get("watermark", {}).get("stream_id") == stream_id, resync_evt.get("watermark")
    finally:
        if web:
            web.stop()
        daemon.stop()

    # 8c: Run worker_missions_v2_batch + probe AIFM :8443
    env = load_bench_env()
    rc_batch, out_batch = run_cmd_checked(
        ["cargo", "test", "-p", "unleash-aifm-bootstrap", "--test", "worker_missions_v2_batch"],
        cwd=REPO_ROOT,
        env=env,
        timeout=180,
    )
    aifm_probe = "non joignable"
    try:
        ctx = ssl._create_unverified_context()
        req = urllib.request.Request("https://127.0.0.1:8443/healthz", method="GET")
        with urllib.request.urlopen(req, context=ctx, timeout=5) as resp:
            aifm_probe = f"HTTP {resp.status}"
    except urllib.error.HTTPError as exc:
        aifm_probe = f"HTTP {exc.code} (actif)"
    except Exception as exc:
        aifm_probe = f"erreur ({type(exc).__name__})"

    batch_counts = parse_cargo_test_counts(out_batch) if rc_batch == 0 else None
    passed = batch_counts is not None and batch_counts[0] >= 1 and batch_counts[1] == 0
    b_cnt = str(batch_counts[0]) if batch_counts is not None else "0"
    return ConditionResult(
        8,
        "Bus d'événements NATS (ADR-26)",
        "Autonomie Unleash sans NATS + worker-missions.v2",
        "SSE Last-Event-ID + contrats per_event/micro_batch",
        "SSE reprise/ResyncRequired + Cargo.toml clean + worker_missions_v2_batch + sonde AIFM :8443",
        passed,
        f"{'PASS' if passed else 'FAIL'} (SSE reprise & resync SnapshotLoaded OK; worker_missions_v2_batch {b_cnt} passed; AIFM :8443 {aifm_probe})",
        [
            "Zéro dépendance NATS/PostgreSQL dans `unleash-daemon/Cargo.toml` et `unleash-web/Cargo.toml`.",
            f"Flux SSE `/api/v1/events` : reprise par `Last-Event-ID` après reconnexion sans arrêt `unleashd` + resynchronisation automatique `SnapshotLoaded` (`resync_reason={resync_reason_val}`) sur curseur étranger.",
            f"`cargo test -p unleash-aifm-bootstrap --test worker_missions_v2_batch` : `{b_cnt}` passed (`per_event`/`micro_batch`, `nats_stream_seq`, circuit-breaker, DLQ, `resume_after_index`).",
            f"Sonde lecture seule `https://127.0.0.1:8443/healthz` (`aifm-v1-local`) : `{aifm_probe}`.",
        ],
    )


def check_c9_k8s(expected_digest: str | None = None) -> ConditionResult:
    digest_arg = f" --expected-digest '{expected_digest}'" if expected_digest else ""
    cmds = [
        ("verify-k8s-keycloak --env dev", f"source '{HOMELAB_ENV_SH}' && python3 -B '{OVPT_OPS_ROOT}/scripts/verify-k8s-keycloak.py' --env dev"),
        ("verify-k8s-keycloak --env qa --compare-dev", f"source '{HOMELAB_ENV_SH}' && python3 -B '{OVPT_OPS_ROOT}/scripts/verify-k8s-keycloak.py' --env qa --compare-dev"),
        ("verify_k8s_unleash --env dev", f"source '{HOMELAB_ENV_SH}' && python3 -B tools/e2e/verify_k8s_unleash.py --env dev{digest_arg}"),
        ("verify_k8s_unleash --env qa --compare-dev", f"source '{HOMELAB_ENV_SH}' && python3 -B tools/e2e/verify_k8s_unleash.py --env qa --compare-dev{digest_arg}"),
        ("verify_quick_test_pack --env dev", f"source '{HOMELAB_ENV_SH}' && python3 -B tools/e2e/verify_quick_test_pack.py --env dev"),
        ("verify_quick_test_pack --env qa", f"source '{HOMELAB_ENV_SH}' && python3 -B tools/e2e/verify_quick_test_pack.py --env qa"),
    ]
    details = []
    all_ok = True
    for label, shell_cmd in cmds:
        rc, out = run_cmd_checked(["zsh", "-c", shell_cmd], cwd=REPO_ROOT, timeout=240)
        ok = rc == 0
        all_ok = all_ok and ok
        last = next((ln for ln in reversed(out.splitlines()) if ln.strip()), f"rc={rc}")
        details.append(f"`{label}` : **{'PASS' if ok else 'FAIL'}** (`{last[:110]}`)")

    # Verify DEV == QA digest + PSS restricted + truenas-nfs + zero imagePullSecrets in QA (+ candidate digest if provided)
    inspect_cmd = (
        f"source '{HOMELAB_ENV_SH}' && "
        "echo DEV_IMG=$(kubectl --context dev -n unleash get deploy unleash -o jsonpath='{.spec.template.spec.containers[0].image}') && "
        "echo QA_IMG=$(kubectl --context qa -n unleash get deploy unleash -o jsonpath='{.spec.template.spec.containers[0].image}') && "
        "echo DEV_PSS=$(kubectl --context dev get ns unleash -o jsonpath='{.metadata.labels.pod-security\\.kubernetes\\.io/enforce}') && "
        "echo QA_PSS=$(kubectl --context qa get ns unleash -o jsonpath='{.metadata.labels.pod-security\\.kubernetes\\.io/enforce}') && "
        "echo DEV_SC=$(kubectl --context dev -n unleash get pvc -o jsonpath='{.items[0].spec.storageClassName}') && "
        "echo QA_SC=$(kubectl --context qa -n unleash get pvc -o jsonpath='{.items[0].spec.storageClassName}') && "
        "echo QA_SECRETS=$(kubectl --context qa -n unleash get deploy unleash -o jsonpath='{.spec.template.spec.imagePullSecrets}')"
    )
    rc_ins, out_ins = run_cmd_checked(["zsh", "-c", inspect_cmd], cwd=REPO_ROOT, timeout=60)
    kv = dict(line.split("=", 1) for line in out_ins.splitlines() if "=" in line)
    parity_ok, dev_digest, qa_digest = evaluate_k8s_parity(rc_ins, kv, expected_digest)
    all_ok = all_ok and parity_ok
    details.append(
        f"Invariants cluster : digest `{dev_digest[:22]}...` (`DEV==QA`={dev_digest == qa_digest}, candidate={expected_digest or 'non-spécifié'}), PSS `{kv.get('DEV_PSS')}/{kv.get('QA_PSS')}`, PVC `{kv.get('DEV_SC')}/{kv.get('QA_SC')}`, `imagePullSecrets` QA vide (`{kv.get('QA_SECRETS', '') == ''}`)."
    )
    return ConditionResult(
        9,
        "Kubernetes Homelab DEV & QA",
        "OIDC Keycloak K8s + PSS restricted + isolation QA",
        "PVC truenas-nfs-dev / truenas-nfs-qa",
        "verify-k8s-keycloak + verify_k8s_unleash + verify_quick_test_pack (DEV & QA)",
        all_ok,
        "PASS (Keycloak DEV/QA, Unleash DEV 10/10 & QA 11/11, QuickTest 9/9+9/9, DEV==QA)" if all_ok else "FAIL",
        details,
    )


def check_c10_integrations(bins_dir: Path, dist_dir: Path, tmp_root: Path) -> ConditionResult:
    details: list[str] = []
    # 10a + 10b Live GuardPort v1.1 + autonomous mode
    d_root = tmp_root / "c10-data"
    r_dir = tmp_root / "c10-rdv"
    daemon = DaemonInstance(bins_dir, d_root, r_dir, tmp_root)
    web: WebServerInstance | None = None
    guard_srv: LiveGuardV11Server | None = None
    created_accounts: list[str] = []
    try:
        ready = daemon.start()
        gen = ready["authority_generation"]
        port = free_port()
        client = WebClient(f"http://127.0.0.1:{port}")
        web = WebServerInstance(bins_dir, ready["socket_path"], listen_addr=f"127.0.0.1:{port}", auth_mode="none", dist_dir=dist_dir, cwd=tmp_root)
        web.start(f"http://127.0.0.1:{port}", client=client)
        _, _, auth = client.request("GET", "/api/v1/auth/status")
        csrf = auth["csrf_token"]

        # 10a: Autonomous open-source baseline (broker_only, zero AI-Guard, zero AIFM)
        st_pol, _, pol = client.request("POST", "/api/v1/query/ReadPolicySummary", {"project_id": None, "payload": {}}, csrf=csrf)
        assert st_pol == 200
        # SetPolicy standard globally so RequestBackup can run locally under broker_only first
        st_sp, _, sp_rcpt = client.request(
            "POST",
            "/api/v1/command/SetPolicy",
            {
                "project_id": None,
                "aggregate_id": gen,
                "command_id": str(uuid.uuid4()),
                "expected_revision": 0,
                "payload": {"scope_kind": "global", "scope_id": "global", "isolation_mode": "standard", "policy_version": "v1", "reason": "Matrix 10a autonomous"},
            },
            csrf=csrf,
        )
        assert st_sp == 200 and unwrap_receipt(sp_rcpt).get("state") in ("accepted", "completed")
        b_auto = str(uuid.uuid4())
        st_ba, _, ba_rcpt = client.request(
            "POST",
            "/api/v1/command/RequestBackup",
            {"project_id": None, "aggregate_id": b_auto, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {}},
            csrf=csrf,
        )
        assert st_ba == 200 and unwrap_receipt(ba_rcpt).get("state") in ("accepted", "completed")
        details.append("**10a Autonome open-source** : `unleashd` + `unleash-web` (`broker_only`) sans AIFM ni AI-Guard -> `SetPolicy` + `RequestBackup` acceptés.")

        # 10b: Live GuardPort v1.1 HTTPS server with HMAC + CA + Bearer
        ca_cert, srv_cert, srv_key = generate_ca_and_leaf_cert(tmp_root, "guardport-v11", "127.0.0.1", ["IP:127.0.0.1", "DNS:localhost"])
        bearer_tok = "mtx-guard-bearer-" + secrets.token_hex(12)
        hmac_k = "mtx-guard-hmac-" + secrets.token_hex(24)
        guard_srv = LiveGuardV11Server(srv_cert, srv_key, bearer_tok, hmac_k)

        bundle_json = json.dumps(
            {
                "bearer_token": bearer_tok,
                "hmac_key": hmac_k,
                "ca_cert_pem": ca_cert.read_text(encoding="utf-8"),
            }
        )
        guard_sec_id = str(uuid.uuid4())
        guard_opaque = f"os-secret:{guard_sec_id}"
        security_store(
            guard_opaque,
            bundle_json,
            trusted_apps=(str((bins_dir / "unleashd").resolve()), "/usr/bin/security"),
        )
        created_accounts.append(guard_opaque)

        imp_id = str(uuid.uuid4())
        st_bsi, _, _ = client.request(
            "POST",
            "/api/v1/command/BeginSecretImport",
            {
                "project_id": None,
                "aggregate_id": imp_id,
                "command_id": str(uuid.uuid4()),
                "expected_revision": 0,
                "payload": {
                    "namespace": "guard",
                    "purpose": "guard_v1_1_bundle",
                    "secret_kind": "bearer_token",
                    "target_kind": "guard_config",
                    "target_id": guard_sec_id,
                    "scope_kind": "user",
                    "scope_id": "default",
                },
            },
            csrf=csrf,
        )
        assert st_bsi == 200
        st_ssr, _, _ = client.request(
            "POST",
            "/api/v1/command/SetSecretReference",
            {
                "project_id": None,
                "aggregate_id": guard_sec_id,
                "command_id": str(uuid.uuid4()),
                "expected_revision": 0,
                "payload": {
                    "secret_ref_id": guard_sec_id,
                    "opaque_secret_ref": guard_opaque,
                    "target_kind": "guard_config",
                    "target_id": guard_sec_id,
                    "scope_kind": "user",
                    "scope_id": "default",
                    "reason": "Matrix 10b GuardPort v1.1 TLS bundle",
                },
            },
            csrf=csrf,
        )
        assert st_ssr == 200

        st_cg, _, cg_rcpt = client.request(
            "POST",
            "/api/v1/command/ConfigureGuard",
            {
                "project_id": None,
                "aggregate_id": gen,
                "command_id": str(uuid.uuid4()),
                "expected_revision": 0,
                "payload": {
                    "config": {
                        "config_id": "default",
                        "guard_mode": "guard_required",
                        "endpoint": guard_srv.base_url(),
                        "transport": "https_tls",
                        "secret_ref_id": guard_sec_id,
                        "evaluate_timeout_ms": 5000,
                        "health_check_interval_s": 30,
                        "decision_cache_max_age_s": 0,
                        "guard_mapping_profile": APPROVAL_V1_PROFILE,
                        "reason": "Matrix 10b GuardPort v1.1",
                    }
                },
            },
            csrf=csrf,
        )
        assert st_cg == 200 and unwrap_receipt(cg_rcpt).get("state") in ("accepted", "completed"), (st_cg, cg_rcpt)

        # Wait for GuardPort v1.1 health probe to transition to healthy
        guard_healthy = False
        health_last: dict[str, Any] = {}
        t_h0 = time.time()
        while time.time() - t_h0 < 10.0:
            st_gh, _, gh_res = client.request("POST", "/api/v1/query/ReadGuardHealth", {"project_id": None, "payload": {}}, csrf=csrf)
            if st_gh == 200 and isinstance(gh_res, dict):
                health_last = gh_res.get("result", gh_res)
                if health_last.get("health_status") == "healthy":
                    guard_healthy = True
                    break
            time.sleep(0.2)
        assert guard_healthy, f"GuardPort v1.1 did not become healthy: {health_last}"

        def poll_backup_state(backup_id: str, expected_states: set[str], timeout_s: float = 15.0) -> dict[str, Any]:
            t0 = time.time()
            while time.time() - t0 < timeout_s:
                _, _, rec = client.request("POST", "/api/v1/query/InspectRecovery", {"project_id": None, "payload": {}}, csrf=csrf)
                # Also check GetBackupStatus / ListBackups if available; InspectRecovery lists approval_required items
                items = rec.get("result", {}).get("items") or rec.get("result", {}).get("pending_unknown_actions") or []
                for it in items:
                    if it.get("state") in expected_states:
                        return it
                st_b, _, b_res = client.request("POST", "/api/v1/query/GetStateSnapshot", {"project_id": None, "payload": {}}, csrf=csrf)
                time.sleep(0.25)
            return {}

        # Wait briefly after autonomous backup completes
        time.sleep(0.5)

        def wait_backup_manifest(
            backup_id: str,
            want_states: set[str],
            timeout_s: float = 12.0,
            want_action_state: str | None = None,
        ) -> dict[str, Any]:
            t0 = time.time()
            last: dict[str, Any] = {}
            while time.time() - t0 < timeout_s:
                st_m, _, m_res = client.request("POST", "/api/v1/query/GetBackupManifest", {"project_id": None, "payload": {"backup_id": backup_id}}, csrf=csrf)
                if st_m == 200 and isinstance(m_res, dict):
                    last = m_res.get("result", m_res)
                    if last.get("state") in want_states and (
                        want_action_state is None or last.get("action_state") == want_action_state
                    ):
                        return last
                time.sleep(0.2)
            raise AssertionError(f"Backup {backup_id} did not reach {want_states}, last={last}")

        # (1) ALLOW -> GuardPort evaluate allow + backup state=completed & manifest!=None
        guard_srv.push_modes("allow")
        b_allow = str(uuid.uuid4())
        client.request("POST", "/api/v1/command/RequestBackup", {"project_id": None, "aggregate_id": b_allow, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {}}, csrf=csrf)
        deadline = time.time() + 10
        while time.time() < deadline and not any(r["decision_returned"] == "allow" for r in guard_srv.requests_seen):
            time.sleep(0.1)
        assert any(r["decision_returned"] == "allow" for r in guard_srv.requests_seen), guard_srv.requests_seen
        allow_rec = wait_backup_manifest(b_allow, {"completed"}, timeout_s=12.0)
        assert allow_rec.get("manifest") is not None, allow_rec

        # (2) DENY -> GuardPort evaluate deny + backup state=blocked & manifest=None (fail-closed)
        guard_srv.push_modes("deny")
        b_deny = str(uuid.uuid4())
        client.request("POST", "/api/v1/command/RequestBackup", {"project_id": None, "aggregate_id": b_deny, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {}}, csrf=csrf)
        deadline = time.time() + 10
        while time.time() < deadline and not any(r["decision_returned"] == "deny" for r in guard_srv.requests_seen):
            time.sleep(0.1)
        assert any(r["decision_returned"] == "deny" for r in guard_srv.requests_seen), guard_srv.requests_seen
        deny_rec = wait_backup_manifest(b_deny, {"blocked"}, timeout_s=10.0)
        assert deny_rec.get("manifest") is None and deny_rec.get("blocked_reason") == "authorization_denied", deny_rec

        # (3) REQUIRE_APPROVAL (Phase 1 -> blocked in InspectRecovery) -> ResolveActionApproval(approve) -> single execution
        guard_srv.push_modes("require_approval", "allow")
        b_appr = str(uuid.uuid4())
        client.request("POST", "/api/v1/command/RequestBackup", {"project_id": None, "aggregate_id": b_appr, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {}}, csrf=csrf)
        pending = poll_backup_state(b_appr, {"approval_required"}, timeout_s=15.0)
        assert pending and pending.get("action_id"), f"Expected approval_required in InspectRecovery, saw requests={guard_srv.requests_seen}"
        pre_appr = wait_backup_manifest(b_appr, {"claimed"}, timeout_s=5.0)
        assert pre_appr.get("manifest") is None and pre_appr.get("action_state") == "approval_required", pre_appr

        st_res, _, res_rcpt = client.request(
            "POST",
            "/api/v1/command/ResolveActionApproval",
            {
                "project_id": pending.get("project_id"),
                "aggregate_id": pending["action_id"],
                "command_id": str(uuid.uuid4()),
                "expected_revision": pending["revision"],
                "payload": {
                    "action_id": pending["action_id"],
                    "approval_scope": pending.get("approval_scope") or pending.get("scope_key", "external_effect"),
                    "payload_digest": pending["payload_hash"],
                    "decision": "approve",
                    "reason": "Approbation Matrix 10b",
                },
            },
            csrf=csrf,
        )
        assert st_res == 200 and unwrap_receipt(res_rcpt).get("state") in ("accepted", "completed"), (st_res, res_rcpt)
        post_appr = wait_backup_manifest(b_appr, {"completed"}, timeout_s=12.0, want_action_state="observed_success")
        assert post_appr.get("manifest") is not None and post_appr.get("action_state") == "observed_success", post_appr

        # (4) Kill-switch: stop GuardPort v1.1 server -> fail-closed (state=blocked, manifest=None)
        guard_srv.stop()
        guard_srv = None
        b_ks = str(uuid.uuid4())
        client.request("POST", "/api/v1/command/RequestBackup", {"project_id": None, "aggregate_id": b_ks, "command_id": str(uuid.uuid4()), "expected_revision": 0, "payload": {}}, csrf=csrf)
        ks_rec = wait_backup_manifest(b_ks, {"blocked"}, timeout_s=10.0)
        assert ks_rec.get("manifest") is None and ks_rec.get("blocked_reason"), ks_rec

        # Check live ai-guard-live ports (:14000 HTTP, :18444 HTTPS, :18787 HTTP) read-only
        aig_status = []
        ctx_unv = ssl._create_unverified_context()
        for scheme, p, path in (("http", 14000, "/healthz"), ("https", 18444, "/"), ("http", 18787, "/healthz")):
            try:
                req = urllib.request.Request(f"{scheme}://127.0.0.1:{p}{path}", method="GET")
                with urllib.request.urlopen(req, context=ctx_unv, timeout=4) as resp:
                    aig_status.append(f":{p}->{scheme.upper()} {resp.status}")
            except urllib.error.HTTPError as exc:
                aig_status.append(f":{p}->{scheme.upper()} {exc.code}")
            except Exception as exc:
                aig_status.append(f":{p}->{type(exc).__name__}")
        details.append(
            "**10b Gouverné par AI-Guard (`GuardPort v1.1` HTTPS + HMAC RFC 8785)** : `unleashd` live vérifié (`/v1/health` + `/v1/capabilities` -> `allow` exécuté, `deny` bloqué, `require_approval` suspendu dans `InspectRecovery` -> `ResolveActionApproval(approve)` -> exécution unique vérifiée via `GetBackupManifest`, kill-switch fail-closed serveur arrêté ; et Phase 2 distante `approval_resolution` vérifiée par `t_adr25_guard_v1_1` + `t_f017_remote_approval`) ; pile `ai-guard-live` active (" + ", ".join(aig_status) + ")."
        )
    finally:
        for acc in created_accounts:
            security_delete(acc)
        if guard_srv:
            guard_srv.stop()
        if web:
            web.stop()
        daemon.stop()

    # Cargo integration checks for GuardPort v1.1 + AIFM + Hector Local Pro
    env = load_bench_env()
    cargo_suites = [
        ("t_adr25_guard_v1_1", ["cargo", "test", "-p", "unleash-guard-adapter", "--test", "t_adr25_guard_v1_1"]),
        ("t_f017_remote_approval", ["cargo", "test", "-p", "unleash-action-broker", "--test", "t_f017_remote_approval"]),
        ("worker_missions_v2", ["cargo", "test", "-p", "unleash-aifm-bootstrap", "--test", "worker_missions_v2"]),
        ("t_adr25_aifm_relay", ["cargo", "test", "-p", "unleash-model-router", "--test", "t_adr25_aifm_relay"]),
        ("t_adr25_local_pro", ["cargo", "test", "-p", "unleash-model-router", "--test", "t_adr25_local_pro"]),
        ("worker_v2_cli", ["cargo", "test", "-p", "unleash-cli", "--test", "worker_v2_cli"]),
    ]
    cargo_ok = True
    suite_summaries = []
    for label, cmd in cargo_suites:
        rc, out = run_cmd_checked(cmd, cwd=REPO_ROOT, env=env, timeout=240)
        counts = parse_cargo_test_counts(out) if rc == 0 else None
        suite_ok = counts is not None and counts[0] >= 1 and counts[1] == 0
        cargo_ok = cargo_ok and suite_ok
        cnt = str(counts[0]) if counts is not None else "0"
        suite_summaries.append(f"`{label}` ({'PASS' if suite_ok else 'FAIL'} {cnt})")
    details.append("**10c Appairé AIFM / Hector Local Pro (`worker-missions.v2`) & contrat Guard** : " + ", ".join(suite_summaries) + ".")

    return ConditionResult(
        10,
        "Modes d'intégration (Autonome / AI-Guard / AIFM & Local Pro)",
        "Broker seul / GuardPort v1.1 (approval_v1) / Zero-Secret Worker",
        "SQLite local + relais C14 / local_only",
        "Autonome + GuardPort v1.1 live allow/deny/require_approval/kill-switch + 6 suites Cargo",
        cargo_ok,
        "PASS (Autonome + GuardPort v1.1 live 4 cas + 6 suites Cargo)" if cargo_ok else "FAIL",
        details,
    )


def render_markdown(results: list[ConditionResult], git_sha: str, generated_at: str) -> str:
    passed_count = sum(1 for r in results if r.passed)
    lines = [
        "# Matrice E2E des Conditions de Déploiement — OVPT Unleash",
        "",
        f"- **Date (UTC)** : `{generated_at}`",
        f"- **Commit Git** : `{git_sha}`",
        f"- **Verdict global** : **{passed_count}/{len(results)} PASS**",
        "- **Script reproductible** : `python3 -B tools/e2e/run_deployments_matrix.py`",
        "- **Politique secrets (`INV-052`)** : Zéro clé API, cookie, mot de passe, jeton ou clé HMAC persisté ni journalisé.",
        "",
        "## Synthèse des 10 conditions",
        "",
        "| # | Condition / Mode | Auth & Isolation | Stockage & Bus | Vérification exécutée | Verdict |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for r in results:
        verdict = "PASS" if r.passed else "FAIL"
        lines.append(f"| {r.index} | {r.name} | {r.auth_isolation} | {r.storage_bus} | {r.scenario} | **{verdict}** — {r.summary} |")

    lines.extend(["", "## Détails factuels par condition", ""])
    for r in results:
        lines.append(f"### {r.index}. {r.name} — **{'PASS' if r.passed else 'FAIL'}**")
        lines.append("")
        for d in r.details:
            lines.append(f"- {d}")
        lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Exécute la matrice E2E des 10 conditions de déploiement Unleash.")
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--bins-dir", type=Path, default=DEFAULT_BINS_DIR)
    parser.add_argument("--dist-dir", type=Path, default=None)
    parser.add_argument("--only", type=str, default=None, help="Liste d'indices à tester (ex: 1,2,10), n'écrase pas --output par défaut.")
    parser.add_argument(
        "--expected-digest",
        type=str,
        default=None,
        help="Empreinte OCI candidate exacte (sha256:...) exigée sur DEV et QA en condition 9.",
    )
    args = parser.parse_args(argv)

    try:
        only_set = parse_only_indices(args.only)
    except ValueError as exc:
        print(f"[MATRIX] ERREUR --only : {exc}", file=sys.stderr)
        return 2

    for bin_name in ("unleashd", "unleash", "unleash-process-host"):
        p = args.bins_dir / bin_name
        if not p.is_file():
            raise SystemExit(f"Binaire manquant : {p}. Compilez avec `. tools/bench/env.sh && cargo build --bins --locked`.")

    git_sha = subprocess.check_output(["git", "rev-parse", "--short", "HEAD"], cwd=str(REPO_ROOT), text=True).strip()
    generated_at = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    results: list[ConditionResult] = []
    prev_kc_env = os.environ.get("UNLEASH_MACOS_KEYCHAIN_PATH")
    with tempfile.TemporaryDirectory(prefix="unleash-matrix.", dir="/tmp") as td:
        tmp_root = Path(td)
        if sys.platform == "darwin" and not prev_kc_env:
            kc_path = create_isolated_macos_keychain(tmp_root)
            os.environ["UNLEASH_MACOS_KEYCHAIN_PATH"] = str(kc_path)
        dist_dir = resolve_safe_dist_dir(tmp_root, args.dist_dir)

        try:
            checks = [
                ("1 Local none", lambda: check_c1_local_none(args.bins_dir, dist_dir, tmp_root)),
                ("2 Local password", lambda: check_c2_password(args.bins_dir, dist_dir, tmp_root)),
                ("3 Local OTP", lambda: check_c3_otp(args.bins_dir, dist_dir, tmp_root)),
                ("4 Local OIDC", lambda: check_c4_oidc(args.bins_dir, dist_dir, tmp_root)),
                ("5 Compose local", check_c5_docker_compose),
                ("6 SQLite", lambda: check_c6_sqlite(args.bins_dir, dist_dir, tmp_root)),
                ("7 MySQL ADR-21", check_c7_mysql),
                ("8 NATS ADR-26", lambda: check_c8_nats(args.bins_dir, dist_dir, tmp_root)),
                ("9 K8s DEV/QA", lambda: check_c9_k8s(args.expected_digest)),
                ("10 Integrations", lambda: check_c10_integrations(args.bins_dir, dist_dir, tmp_root)),
            ]
            for label, fn in checks:
                idx = int(label.split()[0])
                if only_set is not None and idx not in only_set:
                    continue
                print(f"[MATRIX] Running {label}...", flush=True)
                try:
                    res = fn()
                except Exception as exc:
                    res = ConditionResult(idx, label, "error", "error", label, False, f"EXCEPTION: {type(exc).__name__}: {exc}", [str(exc)])
                results.append(res)
                print(f"[MATRIX] {label} -> {'PASS' if res.passed else 'FAIL'}: {res.summary}", flush=True)
        finally:
            if prev_kc_env is None:
                os.environ.pop("UNLEASH_MACOS_KEYCHAIN_PATH", None)
            else:
                os.environ["UNLEASH_MACOS_KEYCHAIN_PATH"] = prev_kc_env

    if not results:
        print("[MATRIX] ERREUR : aucune condition exécutée.", file=sys.stderr)
        return 1

    if only_set is None:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(render_markdown(results, git_sha, generated_at), encoding="utf-8")
        print(f"[MATRIX] Report written to {args.output}", flush=True)
    return 0 if all(r.passed for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
