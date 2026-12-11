#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Démonstration guidée de bout en bout et workflows multi-niveaux (`make demo`, `make demo-workflow`)."""

from __future__ import annotations

import argparse
import json
import os
import sys
import tempfile
import time
import uuid
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from unleash_ipc import (  # noqa: E402
    DaemonSession,
    UnleashCli,
    delete_os_secret,
    store_os_secret,
)


def _obs_step(step_id: str, label: str, op_id: str = "demo.data.observe") -> dict[str, Any]:
    return {
        "id": step_id,
        "kind": "action",
        "operation": {"id": op_id, "version": 1},
        "contract_profile": {"id": "demo.contract.observe", "version": 1},
        "scope_key": "implementation",
        "inputs": {"label": {"source": "literal", "value": label}},
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never",
    }


def _wrap_v1_2(workflow_id: str, name: str, description: str, body: dict[str, Any], max_steps: int = 32) -> dict[str, Any]:
    root_id = body["id"]
    return {
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": workflow_id,
        "version": 1,
        "name": name,
        "description": description,
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": max_steps,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 4,
        },
        "body": body,
        "completion": {
            "success_when": {
                "op": "eq",
                "path": f"/results/{root_id}/status",
                "value": "succeeded",
            }
        },
    }


def build_workflow_for_level(level: str, workflow_id: str | None = None) -> tuple[str, dict[str, Any]]:
    norm = level.strip().lower()
    suffix = uuid.uuid4().hex[:6]
    if norm == "simple":
        wf_id = workflow_id or f"wf_demo_simple_{suffix}"
        body = {
            "id": "seq_root",
            "kind": "sequence",
            "steps": [
                _obs_step("collect", "Collecter le contexte du projet"),
                _obs_step("summarize", "Synthetiser l'observation"),
                _obs_step("verify", "Verifier la conformite finale"),
            ],
        }
        return wf_id, _wrap_v1_2(wf_id, "Demo Simple (3 etapes)", "Workflow lineaire de prise en main", body, max_steps=10)

    if norm == "intermediate":
        wf_id = workflow_id or f"wf_demo_intermediate_{suffix}"
        body = {
            "id": "seq_root",
            "kind": "sequence",
            "steps": [
                _obs_step("ingest", "Lecture des métriques initiales"),
                {
                    "id": "route_branch",
                    "kind": "choice",
                    "cases": [
                        {
                            "when": {"op": "eq", "path": "/results/ingest/status", "value": "succeeded"},
                            "then": _obs_step("audit_deep", "Audit approfondi déclenché"),
                        }
                    ],
                    "otherwise": _obs_step("standard_check", "Contrôle standard sans écart"),
                },
                _obs_step("seal", "Clôture avec reçu durable"),
            ],
        }
        return wf_id, _wrap_v1_2(wf_id, "Demo Intermediaire (Choice)", "Branchement conditionnel et observation", body, max_steps=16)

    if norm == "complete":
        wf_id = workflow_id or f"wf_demo_complete_{suffix}"
        body = {
            "id": "seq_root",
            "kind": "sequence",
            "steps": [
                _obs_step("prepare", "Préparation périmètre et contrat"),
                {
                    "id": "fanout_checks",
                    "kind": "parallel",
                    "join": "all",
                    "branches": [
                        _obs_step("check_security", "Audit sécurité & secrets"),
                        _obs_step("check_contracts", "Validation schémas v1.2"),
                    ],
                },
                {
                    "id": "batch_items",
                    "kind": "for_each",
                    "items": {"source": "path", "path": "/input/lots"},
                    "max_items": 5,
                    "batch_size": 2,
                    "body": _obs_step("process_item", "Traitement borné par item"),
                },
                _obs_step("final_report", "Émission du rapport consolidé"),
            ],
        }
        return wf_id, _wrap_v1_2(wf_id, "Demo Complet (Parallel + ForEach)", "Orchestration multi-branches et lots", body, max_steps=24)

    if norm == "complex":
        wf_id = workflow_id or f"wf_demo_complex_{suffix}"
        steps: list[dict[str, Any]] = [
            _obs_step("preflight", "Contrôle initial du parc"),
            {
                "id": "multi_domain_parallel",
                "kind": "parallel",
                "join": "all",
                "branches": [
                    {
                        "id": "branch_finops",
                        "kind": "sequence",
                        "steps": [
                            _obs_step("finops_collect", "Collecte budgets"),
                            _obs_step("finops_check", "Vérification seuils"),
                        ],
                    },
                    {
                        "id": "branch_sec",
                        "kind": "sequence",
                        "steps": [
                            _obs_step("sec_policies", "Lecture politiques actives"),
                            _obs_step("sec_guard", "Audit garde-fous"),
                        ],
                    },
                    {
                        "id": "branch_ops",
                        "kind": "sequence",
                        "steps": [
                            _obs_step("ops_health", "Santé endpoints"),
                            _obs_step("ops_backup", "État sauvegardes"),
                        ],
                    },
                ],
            },
            {
                "id": "escalation_choice",
                "kind": "choice",
                "cases": [
                    {
                        "when": {"op": "eq", "path": "/results/preflight/status", "value": "succeeded"},
                        "then": _obs_step("escalate_high", "Validation approfondie post-preflight"),
                    }
                ],
                "otherwise": _obs_step("standard_publish", "Publication rapport standard"),
            },
        ]
        for i in range(1, 5):
            steps.append(_obs_step(f"post_verify_{i}", f"Vérification post-exécution #{i}"))
        body = {"id": "seq_root", "kind": "sequence", "steps": steps}
        return wf_id, _wrap_v1_2(wf_id, "Demo Complexe Multi-Domaines", "Orchestration parallèle multi-domaines", body, max_steps=36)

    raise ValueError(f"Niveau inconnu '{level}' (attendu : simple | intermediate | complete | complex)")


def _resolve_live_provider_from_env() -> tuple[str, dict[str, Any], str] | None:
    openai_key = os.environ.get("OPENAI_API_KEY", "").strip()
    if openai_key:
        model = os.environ.get("UNLEASH_DEMO_OPENAI_MODEL", "gpt-6-luna")
        return (
            "OpenAI",
            {
                "provider_kind": "openai",
                "dialect": {"kind": "openai_responses", "version": 1},
                "endpoint": "https://api.openai.com/v1",
                "model": model,
                "input_micros": 150000,
                "output_micros": 600000,
            },
            openai_key,
        )
    anthropic_key = os.environ.get("ANTHROPIC_API_KEY", "").strip()
    if anthropic_key:
        model = os.environ.get("UNLEASH_DEMO_ANTHROPIC_MODEL", "claude-haiku-5-5")
        return (
            "Anthropic",
            {
                "provider_kind": "anthropic",
                "dialect": {"kind": "anthropic_messages", "version": 1},
                "endpoint": "https://api.anthropic.com/v1",
                "model": model,
                "input_micros": 800000,
                "output_micros": 4000000,
            },
            anthropic_key,
        )
    google_key = os.environ.get("GOOGLE_API_KEY", "").strip()
    if google_key:
        model = os.environ.get("UNLEASH_DEMO_GOOGLE_MODEL", "gemini-2.5-flash")
        return (
            "Google Gemini",
            {
                "provider_kind": "google_gemini",
                "dialect": {"kind": "google_gemini_native", "version": 1},
                "endpoint": "https://generativelanguage.googleapis.com",
                "model": model,
                "input_micros": 150000,
                "output_micros": 600000,
            },
            google_key,
        )
    return None


def _try_optional_live_llm(cli: UnleashCli, project_id: str) -> None:
    resolved = _resolve_live_provider_from_env()
    if resolved is None:
        print(
            "4/4 Mode déterministe sans clé API "
            "(OPENAI_API_KEY / ANTHROPIC_API_KEY / GOOGLE_API_KEY non définis en RAM)."
        )
        return

    provider_label, spec, api_key = resolved
    acct = f"unleash-demo-{uuid.uuid4().hex[:8]}"
    opaque_ref = f"os-secret:unleash/{acct}"
    if not store_os_secret(opaque_ref, api_key):
        print("4/4 Trousseau OS natif indisponible — étape LLM live ignorée.")
        return

    profile_id = str(uuid.uuid4())
    try:
        rs = cli.query("ReadSettings", {"scope_kind": "user", "scope_id": "default"})
        if not (rs.get("extra_typed") or {}).get("budget_account"):
            cli.command(
                "SetSettings",
                cli.authority_generation(),
                int(rs.get("revision", 0)),
                {
                    "scope_kind": "user",
                    "scope_id": "default",
                    "patch": {
                        "budget_account": {
                            "scope_type": "global",
                            "scope_id": "global",
                            "currency": "USD",
                            "limit_micros": 1000000,
                        }
                    },
                },
            )
        prs = cli.query("ReadSettings", {"scope_kind": "project", "scope_id": project_id}, project_id=project_id)
        if not (prs.get("extra_typed") or {}).get("budget_account"):
            cli.command(
                "SetSettings",
                project_id,
                int(prs.get("revision", 0)),
                {
                    "scope_kind": "project",
                    "scope_id": project_id,
                    "patch": {
                        "budget_account": {
                            "scope_type": "project",
                            "scope_id": project_id,
                            "currency": "USD",
                            "limit_micros": 1000000,
                        }
                    },
                },
                project_id=project_id,
            )
        cli.command(
            "BeginSecretImport",
            str(uuid.uuid4()),
            0,
            {
                "namespace": "provider",
                "purpose": "api_key",
                "secret_kind": "api_key",
                "target_kind": "provider_profile",
                "target_id": profile_id,
                "scope_kind": "project",
                "scope_id": project_id,
            },
            project_id=project_id,
        )
        cli.command(
            "SetSecretReference",
            str(uuid.uuid4()),
            0,
            {
                "secret_ref_id": acct,
                "opaque_secret_ref": opaque_ref,
                "target_kind": "provider_profile",
                "target_id": profile_id,
                "scope_kind": "project",
                "scope_id": project_id,
                "reason": "Démo live éphémère clé en RAM",
            },
            project_id=project_id,
        )
        prof_payload = {
            "provider_kind": spec["provider_kind"],
            "dialect": spec["dialect"],
            "endpoint": spec["endpoint"],
            "model": spec["model"],
            "locality": "approved_remote",
            "placement_class": "external_cloud",
            "server_management": "user_managed",
            "auth": {"kind": "secret_ref", "secret_ref": opaque_ref},
            "limits": {
                "max_inflight": 2,
                "connect_timeout_ms": 5000,
                "queue_timeout_ms": 2000,
                "load_timeout_ms": 10000,
                "first_token_timeout_ms": 20000,
                "generation_timeout_ms": 30000,
            },
            "declared_capabilities": ["text"],
            "pricing": {
                "kind": "user_declared",
                "entry": {
                    "currency": "USD",
                    "input_micros_per_million": spec["input_micros"],
                    "cached_input_micros_per_million": None,
                    "cache_write_micros_per_million": None,
                    "output_micros_per_million": spec["output_micros"],
                    "observed_at_ms": 1700000000000,
                    "valid_until_ms": 4102444800000,
                    "source_url": None,
                },
                "stale_policy": "block",
            },
        }
        with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False) as tf:
            json.dump(prof_payload, tf)
            tf_path = tf.name
        try:
            set_out = cli.run_json(
                "provider",
                "set",
                "--profile-id",
                profile_id,
                "--project-id",
                project_id,
                "--file",
                tf_path,
                "--expected-revision",
                "0",
            )
            cfg_rcpt_id = str(set_out.get("receipt", set_out)["receipt_id"])
            cli.run_json(
                "provider",
                "validate",
                "--profile-id",
                profile_id,
                "--project-id",
                project_id,
                "--profile-version",
                "1",
                "--probe-id",
                str(uuid.uuid4()),
                "--configuration-receipt-id",
                cfg_rcpt_id,
            )
        finally:
            try:
                os.unlink(tf_path)
            except OSError:
                pass
        conv_id = str(uuid.uuid4())
        cli.run_json(
            "conversation",
            "send",
            "--conversation-id",
            conv_id,
            "--project-id",
            project_id,
            "--expected-revision",
            "0",
            "--body",
            "Réponds en une phrase courte en français : confirme que la démo Unleash fonctionne.",
            "--profile-id",
            profile_id,
            "--profile-version",
            "1",
            "--max-output-tokens",
            "512",
        )
        reply_state = "accepted"
        deadline = time.monotonic() + 25.0
        assistant_preview = ""
        view: dict[str, Any] = {}
        while time.monotonic() < deadline:
            view = cli.query("GetConversation", {"conversation_id": conv_id}, project_id=project_id)
            turns = view.get("assistant_turns") or []
            if turns:
                reply_state = str(turns[0].get("state", reply_state))
                if reply_state in {"succeeded", "failed", "cancelled"}:
                    msgs = [m for m in (view.get("messages") or []) if m.get("author") == "assistant"]
                    if msgs:
                        assistant_preview = str(msgs[-1].get("body", "")).strip().replace("\n", " ")[:120]
                    break
            time.sleep(0.25)
        if reply_state != "succeeded":
            raise RuntimeError(f"Tour LLM live {provider_label} non réussi (state={reply_state}, view={view})")
        print(f"4/4 Tour LLM live réussi ({provider_label} {prof_payload['model']}) : conversation {conv_id} -> {reply_state}")
        if assistant_preview:
            print(f"    Réponse IA : {assistant_preview}")
    finally:
        delete_os_secret(opaque_ref)


def run_demo(level: str, full_demo: bool) -> int:
    try:
        wf_id, wf_doc = build_workflow_for_level(level)
    except ValueError as err:
        sys.stderr.write(f"[demo] Erreur : {err}\n")
        return 2

    t0 = time.monotonic()
    with DaemonSession() as cli:
        proj_id = cli.create_project(f"Demo Unleash ({level})")
        print(f"1/4 Projet créé          : {proj_id}")
        mission_id, scope_ref = cli.assign_mission(proj_id)
        print(f"2/4 Mission assignée     : {mission_id} (politique mechanical)")
        out = cli.create_validate_publish_run_workflow(
            proj_id,
            mission_id,
            scope_ref,
            wf_doc,
            workflow_id=wf_id,
            reason=f"make demo ({level})",
        )
        run_state = out["run"].get("state", "unknown")
        print(
            f"3/4 Workflow '{level}'   : validé -> publié ({out['workflow_id']} v1) -> exécuté (run {out['run_id']} : {run_state})"
        )
        if run_state != "succeeded":
            raise RuntimeError(f"Run attendu 'succeeded', obtenu: {out['run']}")
        if full_demo:
            _try_optional_live_llm(cli, proj_id)
        else:
            print("4/4 Mode ciblé terminé (zéro erreur, empreinte RFC 8785 vérifiée).")

    dt = time.monotonic() - t0
    print(f"\n[OK] Démo '{level}' réussie en {dt:.2f}s (digest={out['normalized_digest']}).")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Démo Unleash")
    parser.add_argument("--level", default="simple", help="simple | intermediate | complete | complex")
    parser.add_argument("--full", action="store_true", help="Inclut l'étape conversation/LLM optionnelle")
    args = parser.parse_args()
    return run_demo(args.level, full_demo=args.full)


if __name__ == "__main__":
    raise SystemExit(main())
