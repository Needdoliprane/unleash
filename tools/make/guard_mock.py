#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Serveur GuardPort v1.1 TLS/mTLS + HMAC-SHA256 autonome pour démos et tests locaux."""

from __future__ import annotations

import hashlib
import hmac
import http.server
import json
import os
import secrets
import shutil
import socketserver
import ssl
import subprocess
import tempfile
import threading
import time
from pathlib import Path
from typing import Any


def canonical_json_bytes(obj: Any) -> bytes:
    """Sérialisation RFC 8785 simplifiée (clés triées, sans espace) pour signature HMAC."""
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode("utf-8")


def sign_guard_payload(body: dict[str, Any], domain: str, hmac_key: bytes) -> str:
    payload_copy = {k: v for k, v in body.items() if k != "signature_sha256"}
    canonical = canonical_json_bytes(payload_copy)
    mac = hmac.new(hmac_key, domain.encode("ascii") + b"\x00" + canonical, hashlib.sha256)
    return mac.hexdigest()


class GuardState:
    def __init__(self, hmac_key: bytes) -> None:
        self.lock = threading.Lock()
        self.mode = "require_approval"  # allow | deny | require_approval
        self.hmac_key = hmac_key
        self.seq = 0
        self.history: list[dict[str, Any]] = []


class ThreadingTlsServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def _make_handler(state: GuardState) -> type[http.server.BaseHTTPRequestHandler]:
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt: str, *args: Any) -> None:
            return

        def _send_json(self, code: int, body: dict[str, Any]) -> None:
            raw = json.dumps(body, ensure_ascii=False).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:
            now_ms = int(time.time() * 1000)
            if self.path == "/v1/health":
                req_contract = self.headers.get("X-Unleash-Guard-Contract", "unleash.guard.v1")
                if req_contract == "unleash.guard.v1.1":
                    body: dict[str, Any] = {
                        "schema_version": "unleash.guard.v1.1",
                        "status": "healthy",
                        "contract_version": "unleash.guard.v1.1",
                        "policy_version": "1",
                        "policy_revision": 1,
                        "policy_digest": "sha256:" + ("0" * 64),
                        "capabilities": {
                            "mapping_profiles": ["unleash.guard_mapping.approval_v1"],
                            "default_mapping_profile": "unleash.guard_mapping.approval_v1",
                            "supports_revocation": True,
                            "supports_suspend_resume": False,
                            "supports_execute_authorized_action": False,
                            "supports_remote_approval": True,
                            "supports_remote_policy_write": False,
                            "supports_policy_summary": True,
                            "supports_audit_reference": True,
                            "supported_obligations": [],
                            "supported_effect_classes": ["local_write", "process_exec", "network_egress"],
                        },
                        "checked_at_ms": now_ms,
                    }
                    body["signature_sha256"] = sign_guard_payload(
                        body, "unleash.guard.health_response.v1_1", state.hmac_key
                    )
                else:
                    body = {
                        "schema_version": "unleash.guard.v1",
                        "status": "healthy",
                        "contract_version": "unleash.guard.v1",
                        "policy_version": "1",
                        "checked_at_ms": now_ms,
                    }
                    body["signature_sha256"] = sign_guard_payload(
                        body, "unleash.guard.health_response.v1", state.hmac_key
                    )
                self._send_json(200, body)
                return

            if self.path == "/v1/capabilities":
                body = {
                    "schema_version": "unleash.guard.v1",
                    "protocol_version": "unleash.guard_port.v1",
                    "contract_versions": ["unleash.guard.v1", "unleash.guard.v1.1"],
                    "mapping_profiles": ["unleash.guard_mapping.approval_v1"],
                    "default_mapping_profile": "unleash.guard_mapping.approval_v1",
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
                body["signature_sha256"] = sign_guard_payload(
                    body, "unleash.guard.capabilities_response.v1", state.hmac_key
                )
                self._send_json(200, body)
                return

            self._send_json(404, {"error": "not_found"})

        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            raw_body = self.rfile.read(length) if length > 0 else b"{}"
            req = json.loads(raw_body.decode("utf-8"))
            now_ms = int(time.time() * 1000)

            if self.path == "/v1/evaluate":
                with state.lock:
                    state.seq += 1
                    seq = state.seq
                    mode = state.mode
                    state.history.append({"seq": seq, "mode": mode, "verb": req.get("verb")})

                schema_ver = req.get("schema_version", "unleash.guard.v1.1")
                req_id = req["request_id"]
                intent_digest = req["intent_digest"]
                guard_eval_id = f"guard-eval-{seq}"
                auth_eval_id = req.get("authorization_evaluation_id") or guard_eval_id
                tenant_id = req.get("tenant_id") or "default"
                subj = req.get("subject") or {}
                subject_key = subj.get("canonical_key") or subj.get("principal_id") or "local-user"

                constraints: list[dict[str, Any]] = []
                if mode == "require_approval":
                    decision = "require_approval"
                    reason_code = "POLICY_APPROVAL_REQUIRED"
                    reason_message = "Validation humaine GuardPort v1.1 requise"
                    apr_id = f"apr_demo_{seq}"
                    constraints.append(
                        {
                            "constraint_id": apr_id,
                            "kind": "unleash.approval_v1.request",
                            "parameters": {
                                "profile": "unleash.guard_mapping.approval_v1",
                                "approval_request_id": apr_id,
                                "approval_digest": intent_digest,
                                "evaluation_id": guard_eval_id,
                                "tenant_id": tenant_id,
                                "subject_key": subject_key,
                                "expires_at_ms": str(now_ms + 300000),
                            },
                            "contradiction_group": None,
                            "continuous": False,
                        }
                    )
                elif mode == "deny":
                    decision = "deny"
                    reason_code = "POLICY_DENIED"
                    reason_message = "Action refusée par la politique AI-Guard"
                else:
                    decision = "allow"
                    reason_code = "ALLOW"
                    reason_message = "Action autorisée par AI-Guard"

                if schema_ver == "unleash.guard.v1.1":
                    body: dict[str, Any] = {
                        "schema_version": "unleash.guard.v1.1",
                        "request_id": req_id,
                        "authorization_evaluation_id": auth_eval_id,
                        "decision": decision,
                        "evaluation_id": guard_eval_id,
                        "policy_version": "1",
                        "policy_revision": 1,
                        "reason_code": reason_code,
                        "reason_message": reason_message,
                        "reasons": [{"code": reason_code, "message": reason_message, "source": "policy"}],
                        "expires_at_ms": now_ms + 300000,
                        "constraints": constraints,
                        "audit_ref": f"audit:guard:{seq}",
                        "request_hash": "sha256:" + ("a" * 64),
                    }
                    body["signature_sha256"] = sign_guard_payload(
                        body, "unleash.guard.evaluate_response.v1_1", state.hmac_key
                    )
                else:
                    body = {
                        "schema_version": "unleash.guard.v1",
                        "request_id": req_id,
                        "decision": decision,
                        "evaluation_id": guard_eval_id,
                        "policy_version": "1",
                        "reason_code": reason_code,
                        "reason_message": reason_message,
                        "expires_at_ms": now_ms + 300000,
                        "constraints": constraints,
                    }
                    body["signature_sha256"] = sign_guard_payload(
                        body, "unleash.guard.evaluate_response.v1", state.hmac_key
                    )
                self._send_json(200, body)
                return

            self._send_json(404, {"error": "not_found"})

    return Handler


def generate_mtls_certs(out_dir: Path) -> dict[str, Path]:
    """Génère une CA EC P-256 compacte (< 4 Ko encodée pour trousseau macOS), un cert serveur et un cert client mTLS."""
    ca_key = out_dir / "ca.key"
    ca_crt = out_dir / "ca.crt"
    srv_key = out_dir / "server.key"
    srv_csr = out_dir / "server.csr"
    srv_crt = out_dir / "server.crt"
    srv_ext = out_dir / "server.ext"
    cli_key = out_dir / "client.key"
    cli_csr = out_dir / "client.csr"
    cli_crt = out_dir / "client.crt"
    cli_ext = out_dir / "client.ext"

    subprocess.run(
        [
            "openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-days", "2", "-keyout", str(ca_key), "-out", str(ca_crt),
            "-subj", "/CN=c",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign",
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    srv_ext.write_text(
        "basicConstraints=CA:FALSE\n"
        "keyUsage=critical,digitalSignature,keyEncipherment\n"
        "extendedKeyUsage=serverAuth\n"
        "subjectAltName=IP:127.0.0.1,DNS:localhost\n",
        encoding="utf-8",
    )
    subprocess.run(
        [
            "openssl", "req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-keyout", str(srv_key), "-out", str(srv_csr), "-subj", "/CN=127.0.0.1",
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    subprocess.run(
        [
            "openssl", "x509", "-req", "-in", str(srv_csr), "-CA", str(ca_crt), "-CAkey", str(ca_key),
            "-CAcreateserial", "-out", str(srv_crt), "-days", "2", "-extfile", str(srv_ext),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    cli_ext.write_text(
        "basicConstraints=CA:FALSE\n"
        "keyUsage=critical,digitalSignature\n"
        "extendedKeyUsage=clientAuth\n",
        encoding="utf-8",
    )
    subprocess.run(
        [
            "openssl", "req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-keyout", str(cli_key), "-out", str(cli_csr), "-subj", "/CN=u",
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    subprocess.run(
        [
            "openssl", "x509", "-req", "-in", str(cli_csr), "-CA", str(ca_crt), "-CAkey", str(ca_key),
            "-CAcreateserial", "-out", str(cli_crt), "-days", "2", "-extfile", str(cli_ext),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    return {
        "ca_crt": ca_crt,
        "srv_crt": srv_crt,
        "srv_key": srv_key,
        "cli_crt": cli_crt,
        "cli_key": cli_key,
    }


class LocalGuardServer:
    """Context manager démarrant un serveur GuardPort v1.1 TLS/mTLS + HMAC sur loopback."""

    def __init__(self, require_client_cert: bool = True) -> None:
        self.require_client_cert = require_client_cert
        self.tmpdir = Path(tempfile.mkdtemp(prefix="ug-"))
        self.hmac_key_hex = secrets.token_hex(16)
        self.state = GuardState(self.hmac_key_hex.encode("utf-8"))
        self.certs = generate_mtls_certs(self.tmpdir)
        self.httpd: ThreadingTlsServer | None = None
        self.thread: threading.Thread | None = None
        self.port: int = 0

    def __enter__(self) -> "LocalGuardServer":
        self.httpd = ThreadingTlsServer(("127.0.0.1", 0), _make_handler(self.state))
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        ctx.load_cert_chain(certfile=str(self.certs["srv_crt"]), keyfile=str(self.certs["srv_key"]))
        if self.require_client_cert:
            ctx.load_verify_locations(cafile=str(self.certs["ca_crt"]))
            ctx.verify_mode = ssl.CERT_REQUIRED
        self.httpd.socket = ctx.wrap_socket(self.httpd.socket, server_side=True)
        self.port = int(self.httpd.server_address[1])
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        if self.httpd is not None:
            self.httpd.shutdown()
            self.httpd.server_close()
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    @property
    def endpoint(self) -> str:
        return f"https://127.0.0.1:{self.port}"

    def set_mode(self, mode: str) -> None:
        with self.state.lock:
            self.state.mode = mode

    def guard_secret_json(self) -> str:
        return json.dumps(
            {
                "hmac_key": self.hmac_key_hex,
                "ca_cert_pem": self.certs["ca_crt"].read_text(encoding="utf-8"),
                "client_cert_pem": self.certs["cli_crt"].read_text(encoding="utf-8"),
                "client_key_pem": self.certs["cli_key"].read_text(encoding="utf-8"),
            },
            separators=(",", ":"),
        )
