#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Orchestrateur 1-commande des démonstrations Playwright OVPT Unleash (Goal g0032).

Prépare un environnement natif isolé (Zéro fuite `INV-052`), injecte en RAM les
clés réelles OpenAI/Anthropic depuis `/Volumes/personal_folder/ai-guard/.env`,
valide un appel LLM réel sur OpenAI (`gpt-4o-mini`) et Anthropic
(`claude-haiku-4-5-20251001`) AVANT tournage, sème un jeu réaliste complet
(projets Git, workflows jusqu'à 22 étapes, agents N+2/N+1, providers ADR-28,
terminaux PTY vivants, GuardPort v1.1 TLS contrôlable, knowledge/skills/rapports),
pré-authentifie les sessions OIDC multi-organisations Demo 10 (`:17434` / `:17435`),
exécute `playwright test -c playwright.demos.config.ts`, génère `INDEX.md` et
exécute un contrôle automatique Zero-Leak sur toutes les sorties.
"""

from __future__ import annotations

import argparse
import hashlib
import hmac
import html
import http.cookiejar
import json
import os
import re
import secrets
import shutil
import sqlite3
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
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

E2E_DIR = Path(__file__).resolve().parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from run_deployments_matrix import (  # noqa: E402
    APPROVAL_V1_PROFILE,
    DEFAULT_BINS_DIR,
    DEFAULT_CACHE_DIST,
    GUARD_CAP_HMAC_DOMAIN,
    GUARD_EVAL_V1_HMAC_DOMAIN,
    GUARD_EVAL_V11_HMAC_DOMAIN,
    GUARD_HEALTH_V1_HMAC_DOMAIN,
    NONE_ACCEPTED_PROFILE,
    OVPT_OPS_ROOT,
    REPO_ROOT,
    DaemonInstance,
    WebClient,
    WebServerInstance,
    free_port,
    generate_ca_and_leaf_cert,
    guard_hmac_hex,
    jcs_bytes,
    load_bench_env,
    security_delete,
    security_store,
)
from setup_quick_test_pack import (  # noqa: E402
    DEFAULT_CERT_EXPORT,
    make_opener,
    make_strict_ssl_context,
    oidc_login,
)
from verify_k8s_unleash import req_raw, run_keycloak_oidc_login  # noqa: E402

AI_GUARD_ENV = Path("/Volumes/personal_folder/ai-guard/.env")
DEMO_OUTPUT_ROOT = Path("/Volumes/Home/MacStudioData/demo/unleash")
CACHE_GUI_ROOT = Path("/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer/apps/gui-renderer")
PNPM_STORE_DIR = Path("/Volumes/Home/MacStudioData/Caches/pnpm-store")
OPENAI_MODEL = "gpt-4o-mini"
ANTHROPIC_MODEL = "claude-haiku-4-5-20251001"
OLLAMA_MODEL = "smollm2:135m"

CATALOGUE_DEMOS = [
    ("01-chat-workspace-real-llm", "01 — Chat Workspace & Vrais LLMs", "01-chat-workspace-real-llm.spec.ts", "Dialogue streaming SSE multi-fournisseurs réel (OpenAI `gpt-4o-mini` + Anthropic `claude-haiku-4-5-20251001`), persistance `F5`, budget et coûts"),
    ("02-workflow-simple-declaration-et-run", "02 — Workflow Simple (Wizard & Run Live)", "02-workflow-simple-declaration-et-run.spec.ts", "Création guidée pas-à-pas via `WorkflowCreationWizard`, validation, lancement live SSE & graphe `WorkflowRunFlowChart`"),
    ("03-workflow-complexe-multi-etapes-et-reprise", "03 — Workflow Complexe 22 Étapes (« Config de l'Enfer ») & Reprise", "03-workflow-complexe-multi-etapes-et-reprise.spec.ts", "Graphe `unleash.workflow.v1.2` 22 étapes (`parallel` / `choice` / `for_each`), assistant IA `AiLogicAssistModal` réel, pause/reprise et exécution"),
    ("04-automations-supervisees-f019", "04 — Automatisations Supervisées & Replay F019", "04-automations-supervisees-f019.spec.ts", "Assistant F019, import/replay déterministe `model_policy=forbidden` (`template.reconcile-csv`), timeline et historique"),
    ("05-agents-hierarchie-et-scheduler", "05 — Hiérarchie d'Agents N+2/N+1/N & Scheduler", "05-agents-hierarchie-et-scheduler.spec.ts", "Hiérarchie d'agents, délégation de mission, quotas, jauge d'admission globale `5/50` et répartition budgétaire"),
    ("06-providers-multi-modeles-et-probes", "06 — Providers Multi-Modèles ADR-28 & Sondes", "06-providers-multi-modeles-et-probes.spec.ts", "Configuration & probes ADR-28 : OpenAI, Anthropic, Ollama local (`local_only` sans repli cloud), LM Studio, comparaison des coûts"),
    ("07-code-diff-et-terminaux", "07 — Code, Diffs Git Worktrees & Terminaux PTY", "07-code-diff-et-terminaux.spec.ts", "Inspection Git Worktree/Diff, contrôle PTY live `unleash-process-host`, persistance `F5` et arrêt propre"),
    ("08-guardport-securite-et-approbation", "08 — Gouvernance AI-Guard GuardPort v1.1 & Approbation", "08-guardport-securite-et-approbation.spec.ts", "Politiques `allow`, `deny` fail-closed, `require_approval` (Phase 1 -> approbation humaine -> Phase 2 unique) et kill-switch `offline`"),
    ("09-browser-automation-et-egress", "09 — Navigation Contrôlée & Egress Fail-Closed", "09-browser-automation-et-egress.spec.ts", "Automatisation navigateur F019 & garde-fous d'egress (domaine local autorisé vs SSRF/externe bloqué fail-closed)"),
    ("10-ledger-audit-et-isolation-web", "10 — Ledger Durable, Isolation Multi-Orgs & RBAC 403", "10-ledger-audit-et-isolation-web.spec.ts", "Rapports & comparaison ledger, isolation réelle `:17434` Entreprise A ↔ `:17435` Entreprise B et refus `403` `unleash-viewer`"),
    ("11-knowledge-studio-et-connecteurs", "11 — Knowledge, Studio Skills/Contrats, Connecteurs & Palette ⌘K", "11-knowledge-studio-et-connecteurs.spec.ts", "Indexation & découverte Knowledge, Connecteurs anti-SSRF, éditeur `SkillDraftEditor`, palette `⌘K` et thème Clair/Sombre"),
]


def load_real_llm_keys() -> dict[str, str]:
    """Charge uniquement OPENAI_API_KEY et ANTHROPIC_API_KEY en RAM (INV-052)."""
    if not AI_GUARD_ENV.is_file():
        raise FileNotFoundError(f"Fichier d'environnement absent : {AI_GUARD_ENV}")
    found: dict[str, str] = {}
    for raw_line in AI_GUARD_ENV.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        k = k.strip()
        if k in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY"):
            val = v.strip().strip('"').strip("'")
            if val:
                found[k] = val
    for req in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY"):
        if req not in found:
            raise RuntimeError(f"Clé requise absente de {AI_GUARD_ENV}: {req}")
    return found


def jcs_sha256_prefixed(obj: Any) -> str:
    raw = json.dumps(obj, separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")
    return "sha256:" + hashlib.sha256(raw).hexdigest()


class DemoGuardV11Server:
    """Serveur HTTPS GuardPort v1.1 contrôlable à chaud (`allow`/`deny`/`require_approval`/`offline`)."""

    def __init__(self, cert_file: Path, key_file: Path, bearer_token: str, hmac_key: str):
        self.port = free_port()
        self.bearer_token = bearer_token
        self.hmac_key = hmac_key.encode("utf-8")
        self.current_mode = "allow"
        self.offline = False
        self.lock = threading.Lock()
        self.eval_counter = 0

        ctrl = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:
                pass

            def _auth_ok(self) -> bool:
                return hmac.compare_digest(self.headers.get("Authorization", ""), f"Bearer {ctrl.bearer_token}")

            def _send_json(self, code: int, payload: dict[str, Any]) -> None:
                body = json.dumps(payload, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self) -> None:
                with ctrl.lock:
                    offline = ctrl.offline
                if offline:
                    self._send_json(503, {"error": "guard_offline_kill_switch"})
                    return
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
                    body["signature_sha256"] = guard_hmac_hex(ctrl.hmac_key, GUARD_CAP_HMAC_DOMAIN, body)
                    self._send_json(200, body)
                    return
                if self.path == "/v1/health":
                    body = {
                        "schema_version": "unleash.guard.v1",
                        "status": "healthy",
                        "contract_version": "unleash.guard.v1",
                        "policy_version": "guard-v1-demo",
                        "checked_at_ms": now_ms,
                    }
                    body["signature_sha256"] = guard_hmac_hex(ctrl.hmac_key, GUARD_HEALTH_V1_HMAC_DOMAIN, body)
                    self._send_json(200, body)
                    return
                self._send_json(404, {"error": "not_found"})

            def do_POST(self) -> None:
                with ctrl.lock:
                    offline = ctrl.offline
                    mode = ctrl.current_mode
                if offline:
                    self._send_json(503, {"error": "guard_offline_kill_switch"})
                    return
                if not self._auth_ok():
                    self._send_json(401, {"error": "unauthorized"})
                    return
                if self.path != "/v1/evaluate":
                    self._send_json(404, {"error": "not_found"})
                    return
                length = int(self.headers.get("Content-Length", "0"))
                req = json.loads(self.rfile.read(length).decode("utf-8"))
                now_ms = int(time.time() * 1000)
                schema_ver = req.get("schema_version", "unleash.guard.v1")
                with ctrl.lock:
                    ctrl.eval_counter += 1
                    ev_num = ctrl.eval_counter

                eval_id = f"guard-eval-demo-{ev_num}"
                req_hash = "sha256:" + hashlib.sha256(jcs_bytes(req)).hexdigest()
                audit_ref = f"guard-audit-demo-{ev_num}"
                constraints: list[dict[str, Any]] = []
                expires_at_ms: int | None = now_ms + 300_000
                if mode == "allow":
                    reason_code, reason_msg = "POLICY_ALLOW", "Action autorisée par la politique GuardPort v1.1"
                elif mode == "deny":
                    reason_code, reason_msg = "POLICY_DENY", "Action refusée fail-closed par la politique GuardPort v1.1"
                    expires_at_ms = None
                elif mode == "require_approval":
                    reason_code, reason_msg = "POLICY_APPROVAL_REQUIRED", "Validation humaine requise avant exécution irréversible"
                    app_id = f"guard-appr-demo-{ev_num:04d}"
                    subj = req.get("subject")
                    subj_key = subj.get("principal_id", "uid:local") if isinstance(subj, dict) else "uid:local"
                    digest_val = req.get("intent_digest") or req.get("payload_digest") or ("sha256:" + "0" * 64)
                    constraints = [
                        {
                            "constraint_id": app_id,
                            "kind": "unleash.approval_v1.request",
                            "parameters": {
                                "profile": APPROVAL_V1_PROFILE,
                                "approval_request_id": app_id,
                                "approval_digest": digest_val,
                                "evaluation_id": eval_id,
                                "tenant_id": "demo-local",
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
                    body = {
                        "schema_version": "unleash.guard.v1.1",
                        "request_id": req["request_id"],
                        "authorization_evaluation_id": req["authorization_evaluation_id"],
                        "decision": mode,
                        "evaluation_id": eval_id,
                        "policy_version": "guard-v1.1-demo",
                        "policy_revision": 1,
                        "reason_code": reason_code,
                        "reason_message": reason_msg,
                        "reasons": [{"code": reason_code, "message": reason_msg, "source": "policy"}],
                        "constraints": constraints,
                        "audit_ref": audit_ref,
                        "request_hash": req_hash,
                    }
                    if expires_at_ms is not None:
                        body["expires_at_ms"] = expires_at_ms
                    body["signature_sha256"] = guard_hmac_hex(ctrl.hmac_key, GUARD_EVAL_V11_HMAC_DOMAIN, body)
                    self._send_json(200, body)
                else:
                    body = {
                        "schema_version": "unleash.guard.v1",
                        "request_id": req["request_id"],
                        "decision": mode,
                        "evaluation_id": eval_id,
                        "policy_version": "guard-v1-demo",
                        "reason_code": reason_code,
                        "reason_message": reason_msg,
                        "constraints": constraints,
                    }
                    if expires_at_ms is not None:
                        body["expires_at_ms"] = expires_at_ms
                    body["signature_sha256"] = guard_hmac_hex(ctrl.hmac_key, GUARD_EVAL_V1_HMAC_DOMAIN, body)
                    self._send_json(200, body)

        self.httpd = ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(certfile=str(cert_file), keyfile=str(key_file))
        self.httpd.socket = ctx.wrap_socket(self.httpd.socket, server_side=True)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def base_url(self) -> str:
        return f"https://127.0.0.1:{self.port}"

    def set_state(self, mode: str) -> dict[str, Any]:
        with self.lock:
            if mode == "offline":
                self.offline = True
            elif mode == "online":
                self.offline = False
                self.current_mode = "allow"
            elif mode in ("allow", "deny", "require_approval"):
                self.offline = False
                self.current_mode = mode
            else:
                raise ValueError(f"Mode Guard invalide: {mode}")
            return {"mode": self.current_mode, "offline": self.offline}

    def stop(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


class LocalEgressServer:
    """Serveur HTTP local de documentation pour la démonstration egress contrôlé (Demo 09)."""

    def __init__(self) -> None:
        self.port = free_port()

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:
                pass

            def do_GET(self) -> None:
                if self.path == "/status.json":
                    body = json.dumps({"service": "ovpt-docs", "status": "ok", "egress": "allowed_loopback"}).encode("utf-8")
                    ctype = "application/json"
                else:
                    body = (
                        "<!doctype html><html lang='fr'><head><meta charset='utf-8'>"
                        "<title>OVPT Architecture & Conformité</title></head>"
                        "<body><h1>OVPT Unleash — Documentation Technique Locale</h1>"
                        "<p>Référentiel local vérifié sous politique d'egress bornée.</p></body></html>"
                    ).encode("utf-8")
                    ctype = "text/html; charset=utf-8"
                self.send_response(200)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        self.httpd = ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def stop(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


class DemoControlServer:
    """API HTTP locale de contrôle des démos (GuardPort mode, PTY spawn, OIDC viewer frais)."""

    def __init__(self, guard: DemoGuardV11Server, spawn_terminal_fn: Any, prepare_viewer_fn: Any = None):
        self.port = free_port()
        self.guard = guard
        self.spawn_terminal_fn = spawn_terminal_fn
        self.prepare_viewer_fn = prepare_viewer_fn

        srv = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:
                pass

            def _send(self, code: int, obj: Any) -> None:
                raw = json.dumps(obj).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self) -> None:
                if self.path == "/mode":
                    with srv.guard.lock:
                        self._send(200, {"mode": srv.guard.current_mode, "offline": srv.guard.offline})
                    return
                self._send(404, {"error": "not_found"})

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length).decode("utf-8")) if length > 0 else {}
                if self.path in ("/mode", "/guard/mode"):
                    try:
                        res = srv.guard.set_state(str(body.get("mode", "allow")))
                        self._send(200, res)
                    except ValueError as exc:
                        self._send(400, {"error": str(exc)})
                    return
                if self.path == "/terminal/spawn":
                    try:
                        tid = srv.spawn_terminal_fn()
                        self._send(200, {"terminal_id": tid})
                    except Exception as exc:
                        self._send(500, {"error": str(exc)})
                    return
                if self.path == "/viewer/prepare":
                    try:
                        if not srv.prepare_viewer_fn:
                            self._send(404, {"error": "viewer_not_configured"})
                            return
                        res = srv.prepare_viewer_fn()
                        self._send(200, res)
                    except Exception as exc:
                        self._send(500, {"error": str(exc)})
                    return
                self._send(404, {"error": "not_found"})

        self.httpd = ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def stop(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


def run_checked(cmd: list[str], *, cwd: Path, env: dict[str, str] | None = None, timeout: int = 300) -> None:
    proc = subprocess.run(cmd, cwd=str(cwd), env=env, capture_output=True, text=True, timeout=timeout)
    if proc.returncode != 0:
        raise RuntimeError(f"Échec commande {' '.join(cmd)} (exit {proc.returncode}):\n{proc.stdout}\n{proc.stderr}")


def sync_and_build_frontend(*, rebuild: bool) -> Path:
    src_gui = REPO_ROOT / "apps" / "gui-renderer"
    CACHE_GUI_ROOT.parent.mkdir(parents=True, exist_ok=True)
    run_checked(
        [
            "rsync",
            "-a",
            "--delete",
            "--exclude",
            "node_modules",
            "--exclude",
            "test-results",
            "--exclude",
            "playwright-report",
            "--exclude",
            "dist",
            f"{src_gui}/",
            f"{CACHE_GUI_ROOT}/",
        ],
        cwd=REPO_ROOT,
    )
    env = load_bench_env()
    env["PNPM_STORE_DIR"] = str(PNPM_STORE_DIR)
    if not (CACHE_GUI_ROOT / "node_modules").is_dir():
        run_checked(["pnpm", "install", "--frozen-lockfile", "--store-dir", str(PNPM_STORE_DIR)], cwd=CACHE_GUI_ROOT, env=env, timeout=300)
    if rebuild or not (DEFAULT_CACHE_DIST / "index.html").is_file():
        run_checked(["pnpm", "build"], cwd=CACHE_GUI_ROOT, env=env, timeout=180)
        run_checked(["rsync", "-a", "--delete", f"{DEFAULT_CACHE_DIST}/", f"{src_gui / 'dist'}/"], cwd=REPO_ROOT)
    return DEFAULT_CACHE_DIST


def cmd_post(client: WebClient, csrf: str, op: str, *, project_id: str | None, aggregate_id: str, expected_revision: int, payload: dict[str, Any]) -> dict[str, Any]:
    st, _, resp = client.request(
        "POST",
        f"/api/v1/command/{op}",
        {
            "project_id": project_id,
            "aggregate_id": aggregate_id,
            "command_id": str(uuid.uuid4()),
            "expected_revision": expected_revision,
            "payload": payload,
        },
        csrf=csrf,
        timeout=30,
    )
    if st != 200:
        raise RuntimeError(f"Commande {op} échouée (HTTP {st}): {resp}")
    if isinstance(resp, dict) and isinstance(resp.get("receipt"), dict):
        return resp["receipt"]
    if isinstance(resp, dict):
        return resp
    raise RuntimeError(f"Réponse {op} inattendue: {resp}")


def query_post(client: WebClient, csrf: str, op: str, *, project_id: str | None = None, payload: dict[str, Any] | None = None) -> Any:
    st, _, resp = client.request(
        "POST",
        f"/api/v1/query/{op}",
        {"project_id": project_id, "payload": payload or {}},
        csrf=csrf,
        timeout=20,
    )
    if st != 200:
        raise RuntimeError(f"Requête {op} échouée (HTTP {st}): {resp}")
    return resp.get("result") if isinstance(resp, dict) else resp


def store_secret_in_keyring(
    client: WebClient,
    csrf: str,
    keyring_accounts: list[str],
    *,
    scope_kind: str,
    scope_id: str,
    target_kind: str,
    target_id: str,
    namespace: str,
    purpose: str,
    secret_kind: str,
    secret_val: str,
) -> tuple[str, str]:
    secret_ref_id = str(uuid.uuid4())
    imp = cmd_post(
        client,
        csrf,
        "BeginSecretImport",
        project_id=None if scope_kind == "user" else scope_id,
        aggregate_id=secret_ref_id,
        expected_revision=0,
        payload={
            "client_kind": "cli",
            "namespace": namespace,
            "purpose": purpose,
            "secret_kind": secret_kind,
            "scope_kind": scope_kind,
            "scope_id": scope_id,
            "target_kind": target_kind,
            "target_id": target_id,
        },
    )
    opaque_ref = f"os-secret:unleash/demo/{secret_ref_id}"
    res_ref = imp.get("result_ref") or ""
    if res_ref.startswith("os-secret:"):
        opaque_ref = res_ref
    security_store(opaque_ref, secret_val)
    keyring_accounts.append(opaque_ref)
    cmd_post(
        client,
        csrf,
        "SetSecretReference",
        project_id=None if scope_kind == "user" else scope_id,
        aggregate_id=secret_ref_id,
        expected_revision=0,
        payload={
            "secret_ref_id": secret_ref_id,
            "opaque_secret_ref": opaque_ref,
            "target_kind": target_kind,
            "target_id": target_id,
            "scope_kind": scope_kind,
            "scope_id": scope_id,
            "reason": "Injection secrète démonstration RAM-only",
        },
    )
    return secret_ref_id, opaque_ref


def create_git_demo_repo(repo_dir: Path, project_label: str) -> None:
    repo_dir.mkdir(parents=True, exist_ok=True)
    src_dir = repo_dir / "src"
    src_dir.mkdir(exist_ok=True)
    (repo_dir / "README.md").write_text(
        f"# {project_label}\n\n"
        "Espace de travail gouverné par OVPT Unleash (`F009` Worktree & `AI-Guard`).\n",
        encoding="utf-8",
    )
    (src_dir / "budget_policy.rs").write_text(
        "// SPDX-License-Identifier: Apache-2.0\n"
        "pub struct BudgetPolicy {\n"
        "    pub max_daily_usd: f64,\n"
        "    pub enforce_local_only_sensitive: bool,\n"
        "}\n\n"
        "pub fn default_policy() -> BudgetPolicy {\n"
        "    BudgetPolicy {\n"
        "        max_daily_usd: 25.0,\n"
        "        enforce_local_only_sensitive: true,\n"
        "    }\n"
        "}\n",
        encoding="utf-8",
    )
    (src_dir / "compliance.json").write_text(
        json.dumps({"tenant": project_label, "guard_profile": "approval_v1", "retention_days": 90}, indent=2) + "\n",
        encoding="utf-8",
    )
    git_env = {**os.environ, "GIT_AUTHOR_NAME": "OVPT Atlas", "GIT_AUTHOR_EMAIL": "atlas@ovpt.local", "GIT_COMMITTER_NAME": "OVPT Atlas", "GIT_COMMITTER_EMAIL": "atlas@ovpt.local"}
    run_checked(["git", "init", "-b", "main"], cwd=repo_dir, env=git_env)
    run_checked(["git", "add", "."], cwd=repo_dir, env=git_env)
    run_checked(["git", "commit", "-m", "chore: initial FinOps & compliance baseline"], cwd=repo_dir, env=git_env)
    run_checked(["git", "checkout", "-b", "feat/budget-guardrails"], cwd=repo_dir, env=git_env)
    # Diff réaliste non commité pour WorkspacesSpace -> GetWorkspaceDiff
    (src_dir / "budget_policy.rs").write_text(
        "// SPDX-License-Identifier: Apache-2.0\n"
        "pub struct BudgetPolicy {\n"
        "    pub max_daily_usd: f64,\n"
        "    pub max_concurrent_runs: u8,\n"
        "    pub enforce_local_only_sensitive: bool,\n"
        "}\n\n"
        "pub fn default_policy() -> BudgetPolicy {\n"
        "    BudgetPolicy {\n"
        "        max_daily_usd: 15.0,\n"
        "        max_concurrent_runs: 5,\n"
        "        enforce_local_only_sensitive: true,\n"
        "    }\n"
        "}\n",
        encoding="utf-8",
    )


def action_node(node_id: str, op_id: str, op_ver: int, label: str) -> dict[str, Any]:
    return {
        "id": node_id,
        "kind": "action",
        "operation": {"id": op_id, "version": op_ver},
        "contract_profile": {"id": "demo.contract.v1", "version": 1},
        "scope_key": "default",
        "inputs": {"label": {"source": "literal", "value": label}},
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never",
    }


def build_simple_workflow_doc() -> dict[str, Any]:
    return {
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "audit_quotidien_budgets",
        "version": 1,
        "name": "Audit Quotidien Budgets FinOps",
        "description": "Réconciliation et synthèse mécanique sans appel modèle.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": 25,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 2,
        },
        "body": {
            "id": "root_seq",
            "kind": "sequence",
            "steps": [
                action_node("collecte_soldes", "demo.data.observe", 1, "Collecte des soldes FinOps"),
                action_node("reconciliation_ecarts", "demo.data.observe", 1, "Contrôle des écarts budgétaires"),
                action_node("rendu_synthese", "demo.data.observe", 1, "Vérification de synthèse auditée"),
            ],
        },
        "completion": {"success_when": {"op": "exists", "path": "/results/rendu_synthese"}},
    }


def build_hell_22_step_workflow_doc() -> dict[str, Any]:
    """Construit un workflow complexe réel de 22+ nœuds (`sequence`, `parallel` 3 branches, `choice`, `for_each`)."""
    branch_a = {
        "id": "branche_finops",
        "kind": "sequence",
        "steps": [
            action_node("step_03_budgets_globaux", "demo.data.observe", 1, "Contrôle plafonds globaux"),
            action_node("step_04_budgets_projets", "demo.data.observe", 1, "Contrôle plafonds projets"),
            action_node("step_05_derive_quotas", "demo.data.observe", 1, "Calcul dérive quotas"),
            action_node("step_06_journal_ecarts", "demo.data.observe", 1, "Journalisation écarts FinOps"),
        ],
    }
    branch_b = {
        "id": "branche_securite",
        "kind": "sequence",
        "steps": [
            action_node("step_07_politique_isolation", "demo.data.observe", 1, "Vérification isolation standard/strict"),
            action_node("step_08_empreintes_secrets", "demo.data.observe", 1, "Contrôle références secrets sans fuite"),
            action_node("step_09_audit_guardport", "demo.data.observe", 1, "Vérification signatures GuardPort v1.1"),
            action_node("step_10_rapport_securite", "demo.data.observe", 1, "Consolidation conformité sécurité"),
        ],
    }
    branch_c = {
        "id": "branche_registres",
        "kind": "sequence",
        "steps": [
            action_node("step_11_inventaire_skills", "demo.data.observe", 1, "Inventaire skills versionnés"),
            action_node("step_12_contrats_roles", "demo.data.observe", 1, "Validation contrats rôles N+2/N+1"),
            action_node("step_13_sources_git", "demo.data.observe", 1, "Cohérence arbres Git worktrees"),
            action_node("step_14_index_knowledge", "demo.data.observe", 1, "État indexation connaissances"),
        ],
    }
    return {
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "pipeline_conformite_enfer_22",
        "version": 1,
        "name": "Pipeline Conformité & Réconciliation Multi-Zones (22 étapes)",
        "description": "Workflow complexe v1.2 de démonstration : séquences, parallélisme 3 branches, branchement conditionnel choice et consolidation finale.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": 80,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 3,
        },
        "body": {
            "id": "root_orchestration",
            "kind": "sequence",
            "steps": [
                action_node("step_01_init_contexte", "demo.data.observe", 1, "Initialisation contexte immuable"),
                action_node("step_02_controle_garde", "demo.data.observe", 1, "Pré-vérification politiques actives"),
                {
                    "id": "par_trois_zones",
                    "kind": "parallel",
                    "join": "all",
                    "branches": [branch_a, branch_b, branch_c],
                },
                {
                    "id": "choix_severite",
                    "kind": "choice",
                    "cases": [
                        {
                            "when": {"op": "exists", "path": "/results/step_02_controle_garde"},
                            "then": {
                                "id": "seq_nominale",
                                "kind": "sequence",
                                "steps": [
                                    action_node("step_15_agregation_croisee", "demo.data.observe", 1, "Agrégation croisée des 3 zones"),
                                    action_node("step_16_controle_integrite", "demo.data.observe", 1, "Contrôle d'intégrité SHA-256"),
                                    action_node("step_17_attestation_ledger", "demo.data.observe", 1, "Attestation ledger"),
                                ],
                            },
                        }
                    ],
                    "otherwise": action_node("step_18_repli_controle", "demo.data.observe", 1, "Branche repli déterministe"),
                },
                action_node("step_19_cloture_audit", "demo.data.observe", 1, "Vérification clôture audit"),
                action_node("step_20_export_archive", "demo.data.observe", 1, "Validation paquet archivable"),
            ],
        },
        "completion": {"success_when": {"op": "exists", "path": "/results/step_20_export_archive"}},
    }


def query_sql_principal(data_root: Path) -> str | None:
    for db in (data_root / "unleash.sqlite", data_root / "ledger.sqlite", data_root / "store.sqlite"):
        if db.is_file():
            con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
            try:
                row = con.execute("SELECT principal_id FROM principals WHERE state='active' LIMIT 1").fetchone()
                if row:
                    return str(row[0])
            finally:
                con.close()
    for db in data_root.glob("*.sqlite"):
        con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
        try:
            row = con.execute("SELECT principal_id FROM principals WHERE state='active' LIMIT 1").fetchone()
            if row:
                return str(row[0])
        except Exception:
            pass
        finally:
            con.close()
    return None


def issue_and_probe_profile(
    client: WebClient,
    csrf: str,
    *,
    principal_id: str | None,
    authority_gen: str,
    policy_rev: int,
    profile_id: str,
    locality: str,
    run_inventory: bool,
    run_generation_probe: bool,
) -> int:
    # 1. Validation locale
    detail = query_post(client, csrf, "GetProviderProfile", payload={"profile_id": profile_id, "profile_version": 1})
    cfg_receipt = str((detail or {}).get("configuration_receipt_id") or "")
    if cfg_receipt:
        cmd_post(
            client,
            csrf,
            "TestProviderProfile",
            project_id=None,
            aggregate_id=str(uuid.uuid4()),
            expected_revision=0,
            payload={
                "profile_id": profile_id,
                "profile_version": 1,
                "phase": "validate_config",
                "capability_set": [],
                "limits": {"timeout_ms": 1000, "max_calls": 0, "max_output_tokens": 0, "max_cost_usd_micros": 0},
                "locality": "local_only",
                "mandate_ref": cfg_receipt,
            },
        )
    if not principal_id:
        return policy_rev

    phases = ["connect"] + (["inventory"] if run_inventory else []) + (["generation_probe"] if run_generation_probe else [])
    expires_ms = int(time.time() * 1000) + 3600_000
    for idx, ph in enumerate(phases, start=1):
        cmd_post(
            client,
            csrf,
            "SetPolicy",
            project_id=None,
            aggregate_id=authority_gen,
            expected_revision=policy_rev,
            payload={
                "scope_kind": "global",
                "scope_id": "global",
                "isolation_mode": "standard",
                "policy_version": f"demo-probe-{idx}",
                "reason": f"Mandat sonde {ph}",
                "provider_probe_mandate": {
                    "kind": "issue",
                    "principal_id": principal_id,
                    "profile_id": profile_id,
                    "profile_version": 1,
                    "phase": ph,
                    "locality": locality,
                    "capability_set": [],
                    "limits": {
                        "timeout_ms": 20000,
                        "max_calls": 1 if ph == "generation_probe" else 0,
                        "max_output_tokens": 64 if ph == "generation_probe" else 0,
                        "max_cost_usd_micros": 25000 if ph == "generation_probe" else 0,
                    },
                    "expires_at_ms": expires_ms,
                },
            },
        )
        policy_rev += 1
        summary = query_post(client, csrf, "ReadPolicySummary", payload={})
        mandates = (summary or {}).get("provider_probe_mandates") or []
        matching = [m for m in mandates if m.get("profile_id") == profile_id and m.get("phase") == ph and m.get("status") == "active"]
        if matching:
            mref = str(matching[-1]["mandate_ref"])
            cmd_post(
                client,
                csrf,
                "TestProviderProfile",
                project_id=None,
                aggregate_id=str(uuid.uuid4()),
                expected_revision=0,
                payload={
                    "profile_id": profile_id,
                    "profile_version": 1,
                    "phase": ph,
                    "capability_set": [],
                    "limits": {
                        "timeout_ms": 20000,
                        "max_calls": 1 if ph == "generation_probe" else 0,
                        "max_output_tokens": 64 if ph == "generation_probe" else 0,
                        "max_cost_usd_micros": 25000 if ph == "generation_probe" else 0,
                    },
                    "locality": locality,
                    "mandate_ref": mref,
                },
            )
            time.sleep(1.0)
    return policy_rev


def verify_live_chat_message(client: WebClient, csrf: str, *, project_id: str, profile_id: str, model_label: str, prompt_text: str) -> str:
    conv_id = str(uuid.uuid4())
    cmd_post(
        client,
        csrf,
        "SendHumanMessage",
        project_id=project_id,
        aggregate_id=conv_id,
        expected_revision=0,
        payload={
            "body": prompt_text,
            "audience": "project",
            "assistant_request": {
                "profile_id": profile_id,
                "profile_version": 1,
                "model_policy": "allowed_bounded",
                "max_output_tokens": 512,
                "timeout_ms": 45000,
            },
        },
    )
    deadline = time.time() + 25
    last_turns_meta: list[dict[str, Any]] = []
    while time.time() < deadline:
        conv = query_post(client, csrf, "GetConversation", project_id=project_id, payload={"conversation_id": conv_id})
        turns = (conv or {}).get("assistant_turns") or []
        msgs = (conv or {}).get("messages") or []
        last_turns_meta = [
            {
                "state": t.get("state"),
                "reason": t.get("reason"),
                "response_message_id": t.get("response_message_id"),
                "latency_ms": t.get("latency_ms"),
            }
            for t in turns
            if isinstance(t, dict)
        ]
        for t in turns:
            if not isinstance(t, dict):
                continue
            st = str(t.get("state") or "").lower()
            if st in ("succeeded", "completed", "answered"):
                resp_id = t.get("response_message_id")
                has_body = any(isinstance(m, dict) and (m.get("message_id") == resp_id or m.get("author") == "assistant") and str(m.get("body") or "").strip() for m in msgs)
                if has_body or resp_id:
                    return conv_id
            if st not in ("queued", "pending", "running", "admitted", "dispatched", "in_progress", ""):
                raise RuntimeError(f"Appel LLM réel {model_label} terminé sans succès: {last_turns_meta}")
        time.sleep(0.75)
    raise TimeoutError(f"Timeout sur la réponse réelle LLM {model_label}; last_turns={last_turns_meta}; msg_count={len(msgs)}")


def export_oidc_storage_state(tmp_root: Path) -> tuple[Path | None, Path | None, Path | None, str | None, Any]:
    handoff_path = OVPT_OPS_ROOT / ".state" / "clients" / "unleash" / "handoff.json"
    ca_path = OVPT_OPS_ROOT / ".state" / "public" / "ca.crt"
    if not handoff_path.is_file() or not ca_path.is_file():
        return None, None, None, None, None

    users = {
        u["username"]: u
        for u in json.loads(handoff_path.read_text(encoding="utf-8")).get("test_users", [])
        if isinstance(u, dict) and u.get("username") and u.get("password")
    }
    ssl_ctx = make_strict_ssl_context(ca_path, DEFAULT_CERT_EXPORT)
    host_ip_map = {
        "unleash.ovpt.localhost": "127.0.0.1",
        "unleash-a.ovpt.localhost": "127.0.0.1",
        "unleash-b.ovpt.localhost": "127.0.0.1",
        "sso.ovpt.test": "127.0.0.1",
    }
    issuer = "https://sso.ovpt.test:18440/realms/unleash"
    base_a = "https://unleash-a.ovpt.localhost:17434"
    base_b = "https://unleash-b.ovpt.localhost:17435"

    def save_jar_state(jar: http.cookiejar.CookieJar, target: Path, same_site: str = "Strict") -> Path:
        cookies = []
        for c in jar:
            cookies.append(
                {
                    "name": c.name,
                    "value": c.value,
                    "domain": c.domain,
                    "path": c.path or "/",
                    "expires": float(c.expires) if c.expires else -1,
                    "httpOnly": True,
                    "secure": True,
                    "sameSite": same_site,
                }
            )
        target.write_text(json.dumps({"cookies": cookies, "origins": []}), encoding="utf-8")
        os.chmod(target, 0o600)
        return target

    def prepare_viewer_fresh() -> dict[str, Any]:
        opener_v, jar_v = make_opener(ssl_ctx, host_ip_map)
        st_l, hdrs_l, _ = req_raw(opener_v, "GET", f"{base_a}/api/v1/auth/oidc/login")
        if st_l != 302:
            raise RuntimeError(f"OIDC login viewer inattendu: HTTP {st_l}")
        auth_url = hdrs_l.get("Location") or ""
        _, _, body_kc = req_raw(opener_v, "GET", auth_url)
        html_text = body_kc.decode("utf-8", errors="replace")
        m = re.search(r'<form[^>]*id="kc-form-login"[^>]*action="([^"]+)"', html_text) or re.search(r'action="([^"]*login-actions/authenticate[^"]*)"', html_text)
        if not m:
            raise RuntimeError("Formulaire Keycloak introuvable pour user5-a")
        action_url = html.unescape(m.group(1))
        form_data = urllib.parse.urlencode({"username": "user5-a", "password": users["user5-a"]["password"]}).encode("utf-8")
        st_p, hdrs_p, _ = req_raw(opener_v, "POST", action_url, headers={"Content-Type": "application/x-www-form-urlencoded"}, body=form_data)
        cb_url = hdrs_p.get("Location") if st_p == 302 else None
        if not cb_url:
            raise RuntimeError(f"Callback OIDC absent pour user5-a (HTTP {st_p})")
        cookies = [
            {
                "name": c.name,
                "value": c.value,
                "domain": c.domain,
                "path": c.path or "/",
                "expires": float(c.expires) if c.expires else -1,
                "httpOnly": True,
                "secure": True,
                "sameSite": "Lax",
            }
            for c in jar_v
        ]
        return {"viewerDeniedUrl": cb_url, "cookies": cookies}

    # Org A session
    opener_a, _ = oidc_login(ssl_ctx, host_ip_map, base_a, issuer, "user1-a", users["user1-a"]["password"])
    jar_a = next(h.cookiejar for h in opener_a.handlers if isinstance(h, urllib.request.HTTPCookieProcessor))
    st_a = save_jar_state(jar_a, tmp_root / "storage-org-a.json", "Strict")

    # Org B session
    opener_b, _ = oidc_login(ssl_ctx, host_ip_map, base_b, issuer, "user1-b", users["user1-b"]["password"])
    jar_b = next(h.cookiejar for h in opener_b.handlers if isinstance(h, urllib.request.HTTPCookieProcessor))
    st_b = save_jar_state(jar_b, tmp_root / "storage-org-b.json", "Strict")

    st_v = tmp_root / "storage-viewer.json"
    fresh_v = prepare_viewer_fresh()
    st_v.write_text(json.dumps({"cookies": fresh_v["cookies"], "origins": []}), encoding="utf-8")
    os.chmod(st_v, 0o600)
    return st_a, st_b, st_v, str(fresh_v["viewerDeniedUrl"]), prepare_viewer_fresh


def scan_zero_leak(secrets_to_check: list[str]) -> None:
    literal_needles = [s for s in secrets_to_check if len(s) >= 8]
    regexes = [
        re.compile(r"\bsk-[0-9A-Za-z_-]{18,}\b"),
        re.compile(r"\bsk-ant-[0-9A-Za-z_-]{16,}\b"),
        re.compile(r"\beyJ[0-9A-Za-z_-]{12,}\.[0-9A-Za-z_-]{12,}\.[0-9A-Za-z_-]{12,}\b"),
    ]
    scanned_files = 0
    for path in sorted(DEMO_OUTPUT_ROOT.rglob("*")):
        if not path.is_file() or path.suffix.lower() not in (".md", ".json", ".txt", ".log"):
            continue
        scanned_files += 1
        txt = path.read_text(encoding="utf-8", errors="replace")
        for needle in literal_needles:
            if needle in txt:
                raise AssertionError(f"FUITE ZERO-LEAK : valeur sensible trouvée dans {path}")
        for pat in regexes:
            if pat.search(txt):
                raise AssertionError(f"FUITE ZERO-LEAK : motif sensible ({pat.pattern}) dans {path}")
    print(f"[PASS] Contrôle Zero-Leak (INV-052) : {scanned_files} fichiers textes audités, 0 fuite détectée.")


def generate_index_md() -> None:
    now_iso = datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")
    rows = []
    for idx, (slug, title, _, promise) in enumerate(CATALOGUE_DEMOS, start=1):
        d = DEMO_OUTPUT_ROOT / slug
        webm = d / "demo.webm"
        mp4 = d / "demo.mp4"
        video = mp4 if mp4.is_file() else webm
        steps = sorted((d / "steps").glob("*.png")) if (d / "steps").is_dir() else []
        status = "**PASS**" if video.is_file() and video.stat().st_size > 50 * 1024 and len(steps) >= 2 else "**MISSING**"
        size_kib = f"{round(video.stat().st_size / 1024)} KiB" if video.is_file() else "0 KiB"
        vname = video.name if video.is_file() else "demo.webm"
        rows.append(
            f"| `{idx:02d}` | [{title}](./{slug}/summary.md) | {promise} | [Vidéo](./{slug}/{vname}) ({size_kib}, {len(steps)} captures) | {status} |"
        )

    lines = [
        "# OVPT Unleash — Catalogue des Démonstrations E2E Playwright",
        "",
        f"- **Date de génération** : `{now_iso}`",
        "- **Format vidéo** : `1440×900`, rythme humain `slowMo=550ms`, halo curseur visuel, zéro écran de login sur les parcours nominaux, zéro secret (`INV-052`).",
        "- **Matrice complète des 10 conditions de déploiement** : [deployments-matrix.md](./deployments-matrix.md)",
        "- **Rejeu complet en 1 commande** : `python3 -B tools/e2e/run_demo_suite.py`",
        "",
        "## Index des 11 Vidéos & Promesses Clientes",
        "",
        "| # | Démonstration & Dossier | Promesse cliente couverte | Médias & Taille | Statut |",
        "| :---: | :--- | :--- | :--- | :---: |",
        *rows,
        "",
    ]
    (DEMO_OUTPUT_ROOT / "INDEX.md").write_text("\n".join(lines), encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description="Exécute la suite complète des démos Playwright Unleash.")
    parser.add_argument("--bins-dir", type=Path, default=DEFAULT_BINS_DIR)
    parser.add_argument("--only", help="Filtre Playwright (-g) pour re-filmer un sous-ensemble (ex: 03-)")
    parser.add_argument("--skip-build", action="store_true", help="Ne relance pas pnpm build si dist existe")
    parser.add_argument("--skip-playwright", action="store_true", help="Prépare et valide l'environnement/seed/LLMs sans lancer Playwright")
    args = parser.parse_args()

    for bin_name in ("unleashd", "unleash", "unleash-process-host"):
        if not (args.bins_dir / bin_name).is_file():
            raise FileNotFoundError(f"Binaire requis manquant : {args.bins_dir / bin_name}")

    DEMO_OUTPUT_ROOT.mkdir(parents=True, exist_ok=True)
    llm_keys = load_real_llm_keys()
    dist_dir = sync_and_build_frontend(rebuild=not args.skip_build)

    tmp_root = Path(tempfile.mkdtemp(prefix="unleash-demos-", dir="/tmp"))
    keyring_accounts: list[str] = []
    daemon: DaemonInstance | None = None
    web: WebServerInstance | None = None
    guard: DemoGuardV11Server | None = None
    egress: LocalEgressServer | None = None
    ctrl: DemoControlServer | None = None

    try:
        ca_crt, leaf_crt, leaf_key = generate_ca_and_leaf_cert(tmp_root, "demo-guard", "127.0.0.1", ["DNS:localhost", "IP:127.0.0.1"])
        bearer_tok = secrets.token_urlsafe(24)
        hmac_tok = secrets.token_urlsafe(24)
        guard = DemoGuardV11Server(leaf_crt, leaf_key, bearer_tok, hmac_tok)
        egress = LocalEgressServer()

        daemon = DaemonInstance(args.bins_dir, tmp_root / "data", tmp_root / "rdv", tmp_root)
        ready = daemon.start()
        sock_path = str(ready["socket_path"])
        auth_gen = str(ready["authority_generation"])

        web_port = free_port()
        base_url = f"http://127.0.0.1:{web_port}"
        client = WebClient(base_url)
        web = WebServerInstance(
            args.bins_dir,
            sock_path,
            listen_addr=f"127.0.0.1:{web_port}",
            auth_mode="none",
            dist_dir=dist_dir,
            cwd=tmp_root,
        )
        web.start(base_url, client=client)

        _, _, auth = client.request("GET", "/api/v1/auth/status")
        csrf = str(auth["csrf_token"])

        # 1. Dépôts Git & Projets
        repo1 = tmp_root / "repos" / "finops-atlas"
        repo2 = tmp_root / "repos" / "conformite-securite"
        create_git_demo_repo(repo1, "OVPT FinOps Atlas")
        create_git_demo_repo(repo2, "Plateforme Conformité & Sécurité")

        p1 = str(uuid.uuid4())
        p2 = str(uuid.uuid4())
        m1 = str(uuid.uuid4())
        cmd_post(client, csrf, "CreateProject", project_id=p1, aggregate_id=p1, expected_revision=0, payload={"name": "OVPT FinOps Atlas", "weight": 3})
        cmd_post(
            client,
            csrf,
            "ReviseProject",
            project_id=p1,
            aggregate_id=p1,
            expected_revision=1,
            payload={
                "name": "OVPT FinOps Atlas",
                "description": "Pilotage FinOps multi-modèles, workflows audités et gouvernance AI-Guard.",
                "weight": 3,
                "primary_root_path": str(repo1.resolve()),
                "sources": [{"kind": "directory", "path_or_uri": str((repo1 / "src").resolve()), "label": "sources", "read_only": False}],
                "repositories": [{"repo_id": "finops-atlas", "root_path": str(repo1.resolve()), "default_branch": "main"}],
                "settings_json": {},
            },
        )
        cmd_post(
            client,
            csrf,
            "AssignMission",
            project_id=p1,
            aggregate_id=m1,
            expected_revision=0,
            payload={"completion_policy": "human", "state": "active", "scopes": {"implementation": {"kind": "project", "revision": 2}}},
        )

        cmd_post(client, csrf, "CreateProject", project_id=p2, aggregate_id=p2, expected_revision=0, payload={"name": "Plateforme Conformité & Sécurité", "weight": 2})
        cmd_post(
            client,
            csrf,
            "ReviseProject",
            project_id=p2,
            aggregate_id=p2,
            expected_revision=1,
            payload={
                "name": "Plateforme Conformité & Sécurité",
                "description": "Audit réglementaire automatisé et isolation stricte.",
                "weight": 2,
                "primary_root_path": str(repo2.resolve()),
                "sources": [{"kind": "directory", "path_or_uri": str((repo2 / "src").resolve()), "label": "conformite", "read_only": False}],
                "repositories": [{"repo_id": "conformite-sec", "root_path": str(repo2.resolve()), "default_branch": "main"}],
                "settings_json": {},
            },
        )

        # 2. Budgets & Terminal Runtime settings
        user_settings = query_post(client, csrf, "ReadSettings", payload={"scope_kind": "user", "scope_id": "default"})
        user_settings_rev = int((user_settings or {}).get("revision") or 0)
        cmd_post(
            client,
            csrf,
            "SetSettings",
            project_id=None,
            aggregate_id=auth_gen,
            expected_revision=user_settings_rev,
            payload={
                "scope_kind": "user",
                "scope_id": "default",
                "patch": {
                    "budget_account": {"scope_type": "global", "scope_id": "global", "currency": "USD", "limit_micros": 25_000_000},
                    "terminal_runtime": {
                        "schema_version": 1,
                        "profiles": [{"profile_id": "demo-term", "version": 1, "variables": {"LANG": "C.UTF-8", "TERM": "xterm-256color"}}],
                        "max_hosts": 4,
                        "max_processes": 4,
                        "max_ptys": 4,
                        "lease_ttl_ms": 300_000,
                    },
                },
            },
        )
        user_settings_rev += 1
        p1_settings = query_post(client, csrf, "ReadSettings", project_id=p1, payload={"scope_kind": "project", "scope_id": p1})
        p1_settings_rev = int((p1_settings or {}).get("revision") or 0)
        cmd_post(
            client,
            csrf,
            "SetSettings",
            project_id=p1,
            aggregate_id=p1,
            expected_revision=p1_settings_rev,
            payload={
                "scope_kind": "project",
                "scope_id": p1,
                "patch": {"budget_account": {"scope_type": "project", "scope_id": p1, "currency": "USD", "limit_micros": 15_000_000}},
            },
        )

        # 3. Politiques initiales & GuardPort v1.1 TLS (mode allow au départ, cache=0s)
        policy_rev = 0
        cmd_post(
            client,
            csrf,
            "SetPolicy",
            project_id=None,
            aggregate_id=auth_gen,
            expected_revision=policy_rev,
            payload={"scope_kind": "global", "scope_id": "global", "isolation_mode": "standard", "policy_version": "demo-1", "reason": "Politique démonstration"},
        )
        policy_rev += 1
        cmd_post(
            client,
            csrf,
            "SetPolicy",
            project_id=p1,
            aggregate_id=p1,
            expected_revision=0,
            payload={"scope_kind": "project", "scope_id": p1, "isolation_mode": "standard", "policy_version": "demo-p1-1", "reason": "Politique projet FinOps Atlas"},
        )

        guard_sec_ref, _ = store_secret_in_keyring(
            client,
            csrf,
            keyring_accounts,
            scope_kind="user",
            scope_id="default",
            target_kind="native_os_prompt",
            target_id=auth_gen,
            namespace="guard",
            purpose="guard_auth",
            secret_kind="bearer_token",
            secret_val=json.dumps({
                "bearer_token": bearer_tok,
                "hmac_key": hmac_tok,
                "ca_cert_pem": ca_crt.read_text(encoding="utf-8"),
            }),
        )
        cmd_post(
            client,
            csrf,
            "ConfigureGuard",
            project_id=None,
            aggregate_id=auth_gen,
            expected_revision=0,
            payload={
                "config": {
                    "config_id": "default",
                    "guard_mode": "guard_required",
                    "endpoint": guard.base_url(),
                    "transport": "https_tls",
                    "secret_ref_id": guard_sec_ref,
                    "evaluate_timeout_ms": 4000,
                    "health_check_interval_s": 5,
                    "decision_cache_max_age_s": 0,
                    "fallback_policy_ref": None,
                    "guard_mapping_profile": APPROVAL_V1_PROFILE,
                    "reason": "Gouvernance GuardPort v1.1 TLS active",
                }
            },
        )
        # Sauvegarde initiale sous mode allow pour peupler BackupsPanel
        b0 = str(uuid.uuid4())
        cmd_post(client, csrf, "RequestBackup", project_id=None, aggregate_id=b0, expected_revision=0, payload={})
        for _ in range(25):
            bm = query_post(client, csrf, "GetBackupManifest", payload={"backup_id": b0})
            if isinstance(bm, dict) and bm.get("state") in ("completed", "validated"):
                break
            time.sleep(0.25)

        # 4. Profils Fournisseurs ADR-28 (OpenAI + Anthropic réels + Ollama local live + LM Studio)
        openai_pid = str(uuid.uuid4())
        anthropic_pid = str(uuid.uuid4())
        ollama_pid = str(uuid.uuid4())
        lmstudio_pid = str(uuid.uuid4())

        _, oai_opaque_ref = store_secret_in_keyring(
            client, csrf, keyring_accounts, scope_kind="user", scope_id="default", target_kind="provider_profile", target_id=openai_pid,
            namespace="provider", purpose="api_key", secret_kind="api_key", secret_val=llm_keys["OPENAI_API_KEY"]
        )
        _, ant_opaque_ref = store_secret_in_keyring(
            client, csrf, keyring_accounts, scope_kind="user", scope_id="default", target_kind="provider_profile", target_id=anthropic_pid,
            namespace="provider", purpose="api_key", secret_kind="api_key", secret_val=llm_keys["ANTHROPIC_API_KEY"]
        )

        now_ms = int(time.time() * 1000)
        valid_until_ms = now_ms + 365 * 86_400_000
        std_limits = {
            "max_inflight": 4,
            "connect_timeout_ms": 10000,
            "queue_timeout_ms": 10000,
            "load_timeout_ms": 15000,
            "first_token_timeout_ms": 20000,
            "generation_timeout_ms": 45000,
        }
        cmd_post(
            client, csrf, "SetProviderProfile", project_id=None, aggregate_id=openai_pid, expected_revision=0,
            payload={
                "provider_kind": "openai",
                "dialect": {"kind": "openai_responses", "version": 1},
                "endpoint": "https://api.openai.com/v1", "model": OPENAI_MODEL,
                "locality": "approved_remote", "server_management": "user_managed",
                "auth": {"kind": "secret_ref", "secret_ref": oai_opaque_ref},
                "limits": std_limits, "declared_capabilities": ["text_generation", "streaming"],
                "pricing": {"kind": "user_import", "entry": {"currency": "USD", "input_micros_per_million": 150000, "cached_input_micros_per_million": None, "cache_write_micros_per_million": None, "output_micros_per_million": 600000, "observed_at_ms": now_ms, "valid_until_ms": valid_until_ms, "source_url": None}, "stale_policy": "warn"},
                "extra_headers": {"X-Unleash-Profile-Label": "OpenAI - GPT-4o mini"},
            },
        )
        cmd_post(
            client, csrf, "SetProviderProfile", project_id=None, aggregate_id=anthropic_pid, expected_revision=0,
            payload={
                "provider_kind": "anthropic",
                "dialect": {"kind": "anthropic_messages", "version": 1},
                "endpoint": "https://api.anthropic.com/v1", "model": ANTHROPIC_MODEL,
                "locality": "approved_remote", "server_management": "user_managed",
                "auth": {"kind": "secret_ref", "secret_ref": ant_opaque_ref},
                "limits": std_limits, "declared_capabilities": ["tools", "reasoning"],
                "pricing": {"kind": "user_declared", "entry": {"currency": "USD", "input_micros_per_million": 800000, "cached_input_micros_per_million": None, "cache_write_micros_per_million": None, "output_micros_per_million": 4000000, "observed_at_ms": now_ms, "valid_until_ms": valid_until_ms, "source_url": None}, "stale_policy": "warn"},
                "extra_headers": {"X-Unleash-Profile-Label": "Anthropic - Claude Haiku 4.5"},
            },
        )
        cmd_post(
            client, csrf, "SetProviderProfile", project_id=None, aggregate_id=ollama_pid, expected_revision=0,
            payload={
                "provider_kind": "ollama",
                "dialect": {"kind": "ollama_chat", "version": 1},
                "endpoint": "http://127.0.0.1:11434/", "model": OLLAMA_MODEL,
                "locality": "local_only", "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": {**std_limits, "max_inflight": 2}, "declared_capabilities": ["text_generation", "streaming"],
                "pricing": {"kind": "none_local"},
                "extra_headers": {"X-Unleash-Profile-Label": "Ollama Local (Loopback)"},
            },
        )
        cmd_post(
            client, csrf, "SetProviderProfile", project_id=None, aggregate_id=lmstudio_pid, expected_revision=0,
            payload={
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:1234/v1", "model": "qwen2.5-coder-7b-instruct",
                "locality": "local_only", "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": {**std_limits, "max_inflight": 2}, "declared_capabilities": ["text_generation"],
                "pricing": {"kind": "none_local"},
                "extra_headers": {"X-Unleash-Profile-Label": "LM Studio Local (Loopback)"},
            },
        )
        cmd_post(
            client, csrf, "SetSettings", project_id=None, aggregate_id=auth_gen, expected_revision=user_settings_rev,
            payload={
                "scope_kind": "user",
                "scope_id": "default",
                "patch": {"chat_default_profile": {"operation": "set", "profile_id": openai_pid, "profile_version": 1}},
            },
        )

        principal_id = query_sql_principal(tmp_root / "data")
        policy_rev = issue_and_probe_profile(client, csrf, principal_id=principal_id, authority_gen=auth_gen, policy_rev=policy_rev, profile_id=openai_pid, locality="approved_remote", run_inventory=True, run_generation_probe=True)
        policy_rev = issue_and_probe_profile(client, csrf, principal_id=principal_id, authority_gen=auth_gen, policy_rev=policy_rev, profile_id=anthropic_pid, locality="approved_remote", run_inventory=False, run_generation_probe=True)
        policy_rev = issue_and_probe_profile(client, csrf, principal_id=principal_id, authority_gen=auth_gen, policy_rev=policy_rev, profile_id=ollama_pid, locality="local_only", run_inventory=True, run_generation_probe=False)

        # 5. Vérification LIVE AVANT tournage sur OpenAI + Anthropic
        print(f"[PREFLIGHT] Vérification appel LLM réel OpenAI ({OPENAI_MODEL})…")
        verify_live_chat_message(
            client, csrf, project_id=p1, profile_id=openai_pid, model_label=OPENAI_MODEL,
            prompt_text="Résume en 2 phrases brèves les bonnes pratiques FinOps sur un orchestrateur local."
        )
        print(f"[PASS] OpenAI ({OPENAI_MODEL}) OK.")
        print(f"[PREFLIGHT] Vérification appel LLM réel Anthropic ({ANTHROPIC_MODEL})…")
        verify_live_chat_message(
            client, csrf, project_id=p1, profile_id=anthropic_pid, model_label=ANTHROPIC_MODEL,
            prompt_text="Cite en 2 puces pourquoi la séparation N+2/N+1/N renforce l'auditabilité."
        )
        print(f"[PASS] Anthropic ({ANTHROPIC_MODEL}) OK.")

        # 6. Workflows (Simple + Complexe 22 étapes) + Run initial
        published_digests: dict[str, str] = {}
        for wf_doc, wf_id in ((build_simple_workflow_doc(), "audit_quotidien_budgets"), (build_hell_22_step_workflow_doc(), "pipeline_conformite_enfer_22")):
            did = str(uuid.uuid4())
            cmd_post(client, csrf, "CreateWorkflowDraft", project_id=p1, aggregate_id=did, expected_revision=0, payload={"source": {"kind": "text", "text": json.dumps(wf_doc, ensure_ascii=False, indent=2)}})
            vid = str(uuid.uuid4())
            cmd_post(client, csrf, "ValidateWorkflowDraft", project_id=p1, aggregate_id=vid, expected_revision=0, payload={"draft_id": did, "draft_revision": 1, "catalogue_snapshot_ref": None})
            vproj = query_post(client, csrf, "GetWorkflowValidation", project_id=p1, payload={"validation_report_id": vid})
            ndigest = (vproj or {}).get("normalized_digest")
            if (vproj or {}).get("status") != "valid" or not ndigest:
                raise RuntimeError(f"Validation workflow {wf_id} invalide: {vproj}")
            cmd_post(client, csrf, "PublishWorkflowVersion", project_id=p1, aggregate_id=did, expected_revision=1, payload={"draft_id": did, "draft_revision": 1, "validation_report_id": vid, "normalized_digest": ndigest, "workflow_id": wf_id, "expected_previous_version": 0})
            published_digests[wf_id] = str(ndigest)

        # Lancer un run sur le workflow simple pour peupler Overview / Timeline / Reports
        ev_res = query_post(client, csrf, "SearchEvents", project_id=p1, payload={"aggregate_id": m1, "event_type": "MissionAssigned", "page_size": 5}) or {}
        scope_ref = next(
            (
                str((ev.get("payload") or {}).get("scope_ref"))
                for ev in (ev_res.get("items") or [])
                if isinstance(ev, dict) and ev.get("event_type") == "MissionAssigned" and (ev.get("payload") or {}).get("scope_ref")
            ),
            None,
        )
        if not scope_ref:
            raise RuntimeError(f"Impossible de trouver scope_ref dans SearchEvents MissionAssigned: {ev_res}")
        rid0 = str(uuid.uuid4())
        cmd_post(
            client,
            csrf,
            "CreateRun",
            project_id=p1,
            aggregate_id=rid0,
            expected_revision=0,
            payload={
                "mission_id": m1,
                "source": {"kind": "workflow_version", "id": "audit_quotidien_budgets", "version": 1, "digest": published_digests["audit_quotidien_budgets"]},
                "purpose": "operational",
                "predecessor_run_id": None,
                "selection_reason": "Exécution initiale de référence FinOps Atlas",
                "scope_ref": scope_ref,
            },
        )
        cmd_post(client, csrf, "StartRun", project_id=p1, aggregate_id=rid0, expected_revision=1, payload={})
        time.sleep(2.0)

        # 7. Knowledge, Discovery, Skill, Role, Report Snapshots (2 pour comparer)
        cmd_post(client, csrf, "RebuildIndex", project_id=p1, aggregate_id=p1, expected_revision=0, payload={})
        intent_id = str(uuid.uuid4())
        cmd_post(client, csrf, "DeclareWorkIntent", project_id=p1, aggregate_id=intent_id, expected_revision=0, payload={"category": "technical_resource", "objective": "Analyser les dérives budgétaires et vérifier les garde-fous", "mission_id": None, "constraints": ["zero_secret_leak", "deterministic_audit"], "deadline_at": None})
        q_id = str(uuid.uuid4())
        q_rec = cmd_post(client, csrf, "DiscoverResources", project_id=p1, aggregate_id=q_id, expected_revision=0, payload={"intent_id": intent_id, "intent_revision": 1, "resource_kinds": ["technical_resource"], "query": "finops audit", "scope": {"project_id": p1, "repo_ids": [], "source_binding_ids": [], "registry_scopes": ["project"]}, "consumer_context_ref": None, "include_unmerged": False, "required_freshness": "current_or_explicitly_partial", "limit": 20})
        q_page = query_post(client, csrf, "GetCommandReceipt", project_id=p1, payload={"command_id": q_rec["command_id"], "result_ref": q_rec.get("result_ref") or f"discovery-query:{q_id}"})
        cat_rev = int(q_page["catalog_revision"])
        dec_id = str(uuid.uuid4())
        rec_dec = cmd_post(client, csrf, "RecordDiscoveryDecision", project_id=p1, aggregate_id=dec_id, expected_revision=0, payload={"intent_id": intent_id, "intent_revision": 1, "query_ids": [q_id], "purpose": "pre_creation", "decision": "create", "strategy": "new", "candidate_ids": [], "justification": "Aucune ressource technique existante ne couvre le contrôle croisé GuardPort.", "target_resource_id": None, "target_version_ref": None, "supersedes_receipt_id": None, "creation_use_id": None, "expected_catalog_revision": cat_rev})
        disc_receipt_id = str(rec_dec.get("result_ref") or dec_id)

        skill_did = str(uuid.uuid4())
        skill_content = "---\nname: controle-finops-guardport\nversion: 1.0.0\ndescription: Audite les dépenses et valide la conformité GuardPort v1.1\n---\n\n## Protocole\n1. Lire les métriques d'exécution.\n2. Vérifier la cohérence des plafonds.\n3. Émettre une observation factuelle sans secret.\n"
        r_sk_cr = cmd_post(client, csrf, "CreateSkillDraft", project_id=p1, aggregate_id=skill_did, expected_revision=0, payload={"skill_id": "controle-finops-guardport", "scope_kind": "project", "scope_owner_key": p1, "content": skill_content, "discovery_receipt_id": disc_receipt_id})
        r_sk_val = cmd_post(client, csrf, "ValidateSkill", project_id=p1, aggregate_id=skill_did, expected_revision=int(r_sk_cr.get("new_revision") or 1), payload={"draft_id": skill_did})
        r_sk_pub = cmd_post(client, csrf, "PublishSkillVersion", project_id=p1, aggregate_id=skill_did, expected_revision=int(r_sk_val.get("new_revision") or 1), payload={"draft_id": skill_did, "artifact_id": "controle-finops-guardport", "discovery_receipt_id": disc_receipt_id})
        skill_ver_id = str(r_sk_pub.get("result_ref") or f"skill:project:{p1}:controle-finops-guardport@1").removeprefix("registry-version:")

        role_did = str(uuid.uuid4())
        r_rl_cr = cmd_post(client, csrf, "CreateRoleDraft", project_id=p1, aggregate_id=role_did, expected_revision=0, payload={"role_id": "auditeur-finops", "scope_kind": "project", "scope_owner_key": p1, "skills": [skill_ver_id], "content": "Rôle d'audit FinOps gouverné N+1.", "discovery_receipt_id": disc_receipt_id})
        r_rl_val = cmd_post(client, csrf, "ValidateRole", project_id=p1, aggregate_id=role_did, expected_revision=int(r_rl_cr.get("new_revision") or 1), payload={"draft_id": role_did})
        cmd_post(client, csrf, "PublishRoleVersion", project_id=p1, aggregate_id=role_did, expected_revision=int(r_rl_val.get("new_revision") or 1), payload={"draft_id": role_did, "artifact_id": "auditeur-finops", "discovery_receipt_id": disc_receipt_id})

        # Deux instantanés de rapport pour permettre CompareReports dans Demo 10
        cmd_post(client, csrf, "CreateReportSnapshot", project_id=p1, aggregate_id=str(uuid.uuid4()), expected_revision=0, payload={"scope": "project"})
        cmd_post(client, csrf, "CreateReportSnapshot", project_id=p1, aggregate_id=str(uuid.uuid4()), expected_revision=0, payload={"scope": "project"})

        # 8. Spawn d'un terminal PTY vivant via AcquireTerminal
        def spawn_live_pty() -> str:
            tid = str(uuid.uuid4())
            cmd_post(
                client,
                csrf,
                "AcquireTerminal",
                project_id=p1,
                aggregate_id=tid,
                expected_revision=0,
                payload={
                    "mission_id": m1,
                    "invocation_id": None,
                    "purpose_key": "demo-shell",
                    "reuse_policy": "reuse_compatible",
                    "scope_id": p1,
                    "scope_revision": 2,
                    "worktree_id": None,
                    "cwd": ".",
                    "program": "/bin/sh",
                    "arguments": ["-i"],
                    "environment_profile_id": "demo-term",
                    "pty": {"rows": 24, "cols": 100},
                    "readiness": {"kind": "process_started", "timeout_ms": 5000},
                },
            )
            for _ in range(30):
                procs = query_post(client, csrf, "ListProcesses", project_id=p1, payload={}) or {}
                items = procs.get("processes") or procs.get("items") or []
                if any(isinstance(it, dict) and it.get("terminal_id") == tid and str(it.get("state")).lower() in ("running", "active", "ready") for it in items):
                    return tid
                time.sleep(0.25)
            return tid

        spawn_live_pty()
        # 9. Pre-auth OIDC Demo 10 (:17434 / :17435)
        st_a, st_b, st_v, viewer_url, prepare_viewer_fn = export_oidc_storage_state(tmp_root)
        ctrl = DemoControlServer(guard, spawn_live_pty, prepare_viewer_fn)

        manifest = {
            "baseUrl": base_url,
            "secondaryUrlA": "https://unleash-a.ovpt.localhost:17434",
            "secondaryUrlB": "https://unleash-b.ovpt.localhost:17435",
            "guardControlUrl": ctrl.base_url(),
            "demoControlUrl": ctrl.base_url(),
            "egressDemoUrl": egress.base_url(),
            "ollamaEndpoint": "http://127.0.0.1:11434/",
            "projectName": "OVPT FinOps Atlas",
            "secondProjectName": "Plateforme Conformité & Sécurité",
            "workspacePath": str(repo1.resolve()),
            "openaiProfileRef": openai_pid,
            "openaiModel": OPENAI_MODEL,
            "anthropicProfileRef": anthropic_pid,
            "anthropicModel": ANTHROPIC_MODEL,
            "ollamaModel": OLLAMA_MODEL,
            "authMode": "none",
        }
        if st_a:
            manifest["secondaryStorageA"] = str(st_a)
        if st_b:
            manifest["secondaryStorageB"] = str(st_b)
        if st_v and viewer_url:
            manifest["viewerStorageState"] = str(st_v)
            manifest["viewerDeniedUrl"] = viewer_url

        manifest_path = tmp_root / "demo-manifest.json"
        manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"[SEED OK] Environnement de démo prêt sur {base_url}.")

        if args.skip_playwright:
            print("[SKIP] --skip-playwright actif, arrêt après preflight et seed.")
            return 0

        pw_env = load_bench_env()
        pw_env["PNPM_STORE_DIR"] = str(PNPM_STORE_DIR)
        pw_env["UNLEASH_DEMO_BASE_URL"] = base_url
        pw_env["UNLEASH_DEMO_MANIFEST"] = str(manifest_path)
        pw_env["UNLEASH_DEMO_OUTPUT_DIR"] = str(DEMO_OUTPUT_ROOT)
        pw_env["UNLEASH_DEMO_TMP_DIR"] = str(tmp_root / "pw-results")
        pw_env["UNLEASH_DEMO_SLOW_MO"] = "550"

        pw_cmd = ["pnpm", "exec", "playwright", "test", "-c", "playwright.demos.config.ts"]
        if args.only:
            pw_cmd.extend(["-g", args.only])
        run_checked(pw_cmd, cwd=CACHE_GUI_ROOT, env=pw_env, timeout=1800)

        generate_index_md()
        scan_zero_leak([llm_keys["OPENAI_API_KEY"], llm_keys["ANTHROPIC_API_KEY"], bearer_tok, hmac_tok])
        print(f"[PASS] Suite démos Playwright terminée -> {DEMO_OUTPUT_ROOT / 'INDEX.md'}")
        return 0
    finally:
        if ctrl:
            ctrl.stop()
        if web:
            web.stop()
        if daemon:
            daemon.stop()
        if guard:
            guard.stop()
        if egress:
            egress.stop()
        for acc in keyring_accounts:
            security_delete(acc)
        shutil.rmtree(tmp_root, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
