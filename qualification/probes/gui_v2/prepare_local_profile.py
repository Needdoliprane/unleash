#!/usr/bin/env python3
"""Replay the exact real-model profile and bounded grants after an official seed reset."""
import argparse
import json
from pathlib import Path
import time
import uuid
from urllib.parse import urlsplit
from browser_runtime import CONFIG as QA_CONFIG, ARTIFACTS, PROJECT, RUNTIME, query, submit

PROFILE = QA_CONFIG.get("model_profile_id", "00000000-0000-4000-8000-000000000221")
CONFIG = {
    "provider_kind": "ollama", "dialect": {"kind": "ollama_chat", "version": 1},
    "endpoint": QA_CONFIG.get("model_endpoint"), "model": QA_CONFIG.get("model_name"),
    "locality": "local_only", "server_management": "user_managed", "auth": {"kind": "none"},
    "declared_capabilities": ["text"],
    "limits": {"max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 30000,
               "load_timeout_ms": 10000, "first_token_timeout_ms": 10000,
               "generation_timeout_ms": 30000},
    "pricing": {"kind": "none_local"},
}

def limits(phase):
    generation = phase == "generation_probe"
    return {"timeout_ms": 30000, "max_calls": 1 if generation else 0,
            "max_output_tokens": 64 if generation else 0, "max_cost_usd_micros": 0}

def save(path, value):
    if not path.resolve().is_relative_to(ARTIFACTS):
        raise ValueError("Model receipt must remain in evidence_root")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")

def setup(args):
    required = ("model_endpoint", "model_name", "principal_id", "model_isolation_mode")
    if any(not QA_CONFIG.get(key) for key in required):
        raise ValueError("Explicit local model endpoint/name, OS principal and approved isolation mode are required")
    endpoint = urlsplit(CONFIG["endpoint"])
    if endpoint.username or endpoint.password or endpoint.path not in ("","/") or endpoint.query or endpoint.fragment:
        raise ValueError("Use a credential-free Ollama origin, without /api/chat or other route")
    if args.out.exists():
        raise RuntimeError("receipt exists; reconcile instead of replaying")
    status = query(args.socket, "GetDaemonStatus")
    profiles = query(args.socket, "ListProviderProfiles", PROJECT, {})["profiles"]
    if any(item["profile_id"] == PROFILE for item in profiles):
        raise RuntimeError("profile already exists; preserve owner and inspect its receipt")
    state = {"authority_generation": status["authority_generation"], "profile_id": PROFILE,
             "profile_version": 1, "project_id": PROJECT, "calls": [],
             "purpose": "real local peer, zero cloud", "state": "preparing"}
    def execute(name, aggregate, revision, payload):
        call = {"operation": name, "aggregate_id": aggregate, "expected_revision": revision,
                "payload": payload, "state": "intent"}
        state["calls"].append(call)
        save(args.out, state)
        result = submit(args.socket, name, aggregate, revision, payload, PROJECT)
        call.update({"state": "accepted", "receipt": result})
        save(args.out, state)
        return result["receipt"]
    save(args.out, state)
    execute("SetProviderProfile", PROFILE, 0, CONFIG)
    state["mandates"] = {}
    for phase in ["inventory", "generation_probe"]:
        policy = query(args.socket, "ReadPolicySummary", PROJECT, {})
        revision = (policy.get("project_policy") or {}).get("revision", 0)
        grant = {
            "kind": "issue", "principal_id": QA_CONFIG["principal_id"], "profile_id": PROFILE,
            "profile_version": 1, "phase": phase, "locality": "local_only",
            "capability_set": ["text"] if phase == "generation_probe" else [],
            "limits": limits(phase), "expires_at_ms": int(time.time() * 1000) + 3600000,
        }
        payload = {
            "scope_kind": "project", "scope_id": PROJECT, "isolation_mode": QA_CONFIG["model_isolation_mode"],
            "policy_version": "gui-v2-real-ollama-" + phase,
            "reason": f"Qualification locale du seul profil {CONFIG['model']}; aucune destination cloud",
            "provider_probe_mandate": grant,
        }
        result = execute("SetPolicy", PROJECT, revision, payload)
        state["mandates"][phase] = result["receipt_id"]
    state["policy_after"] = query(args.socket, "ReadPolicySummary", PROJECT, {})
    state["projection"] = query(args.socket, "GetProviderProfile", PROJECT,
                                {"profile_id": PROFILE, "profile_version": 1})
    state["state"] = "configured"
    save(args.out, state)
    return state

def probe(args):
    if args.out.exists():
        raise RuntimeError("receipt exists; reconcile instead of issuing another probe")
    setup = json.loads(args.setup.read_text())
    status = query(args.socket, "GetDaemonStatus")
    if status["authority_generation"] != setup["authority_generation"]:
        raise RuntimeError("authority generation changed; grants require public replay")
    if setup["profile_id"] != PROFILE or setup["project_id"] != PROJECT:
        raise RuntimeError("Model receipt does not match configured profile/project")
    phase = args.phase
    payload = {
        "profile_id": PROFILE, "profile_version": setup["profile_version"], "phase": phase,
        "locality": "local_only", "capability_set": ["text"] if phase == "generation_probe" else [],
        "limits": limits(phase), "mandate_ref": setup["mandates"][phase],
    }
    probe_id = str(uuid.uuid4())
    state = {"authority_generation": status["authority_generation"], "probe_id": probe_id,
             "payload": payload, "state": "intent"}
    save(args.out, state)
    state["receipt"] = submit(args.socket, "TestProviderProfile", probe_id, 0, payload, PROJECT)
    state["state"] = "accepted"
    save(args.out, state)
    end = time.monotonic() + 40
    while time.monotonic() < end:
        projection = query(args.socket, "GetProviderProfile", PROJECT,
                           {"profile_id": PROFILE, "profile_version": setup["profile_version"]})
        state["projection"] = projection
        outcome = projection.get("latest_probe_outcome") or {}
        if outcome.get("probe_id") == probe_id and outcome.get("state") in [
                "ended", "failed", "cancelled"]:
            state["state"] = "observed"
            break
        if any(o.get("probe_id") == probe_id for o in projection.get("observations", [])):
            state["state"] = "observed"
            break
        time.sleep(.2)
    save(args.out, state)
    return state

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", required=True)
    sub = parser.add_subparsers(dest="action", required=True)
    prepare = sub.add_parser("setup")
    prepare.add_argument("--out", type=Path, required=True)
    test = sub.add_parser("probe")
    test.add_argument("--setup", type=Path, required=True)
    test.add_argument("--out", type=Path, required=True)
    test.add_argument("--phase", choices=["inventory", "generation_probe"], default="generation_probe")
    args = parser.parse_args()
    print(json.dumps(globals()[args.action](args), ensure_ascii=False, indent=2))

if __name__ == "__main__":
    main()
