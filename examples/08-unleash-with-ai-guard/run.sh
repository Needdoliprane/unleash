#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Exemple 08 : Scénario complet GuardPort v1.1 (allow, deny, approval_v1, kill-switch).

set -eu

EX_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$EX_DIR/../.." && pwd)
export REPO_ROOT

if [ -f "$REPO_ROOT/tools/make/common.sh" ]; then
    . "$REPO_ROOT/tools/make/common.sh"
fi

if [ "${1:-}" = "--check" ]; then
    python3 - "$EX_DIR/guard-config.json" "$REPO_ROOT/tools/make/guard_mock.py" <<'PY'
import json, sys
from pathlib import Path
cfg = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))["config"]
assert cfg["guard_mode"] == "guard_required"
assert cfg["guard_mapping_profile"] == "unleash.guard_mapping.approval_v1"
assert Path(sys.argv[2]).exists()
print("[example-08] --check OK (guard-config.json GuardPort v1.1 valide)")
PY
    exit 0
fi

python3 - "$REPO_ROOT" "$EX_DIR/guard-config.json" <<'PY'
import json, os, sys, time, uuid
from pathlib import Path

repo = Path(sys.argv[1])
cfg_template = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
sys.path.insert(0, str(repo / "tools" / "make"))
from guard_mock import LocalGuardServer  # noqa: E402
from unleash_ipc import (  # noqa: E402
    DaemonSession,
    delete_macos_keychain_secret,
    store_macos_keychain_secret,
)

opaque_ref = f"os-secret:unleash/guard-mtls-{uuid.uuid4().hex[:8]}"

with LocalGuardServer(require_client_cert=True) as srv:
    stored = store_macos_keychain_secret(opaque_ref, srv.guard_secret_json())
    if not stored:
        # Si aucun trousseau OS natif n'est actif (ex. Linux headless CI), vérifie le serveur GuardPort seul.
        import ssl, urllib.request
        ctx = ssl.create_default_context(cafile=str(srv.certs["ca_crt"]))
        ctx.load_cert_chain(certfile=str(srv.certs["cli_crt"]), keyfile=str(srv.certs["cli_key"]))
        with urllib.request.urlopen(f"{srv.endpoint}/v1/health", context=ctx, timeout=3) as r:
            h = json.loads(r.read().decode("utf-8"))
            assert h["status"] == "healthy"
        print("[example-08] Trousseau OS natif absent sur cet hôte — serveur GuardPort v1.1 mTLS vérifié en direct.")
        raise SystemExit(0)

    try:
        with DaemonSession(force_ephemeral=True) as cli:
            auth_gen = cli.authority_generation()
            sref_id = str(uuid.uuid4())
            cli.command(
                "SetSecretReference",
                sref_id,
                0,
                {
                    "secret_ref_id": sref_id,
                    "opaque_secret_ref": opaque_ref,
                    "target_kind": "ai_guard",
                    "target_id": "default",
                    "scope_kind": "user",
                    "scope_id": "default",
                    "reason": "Identité mTLS + clé HMAC GuardPort v1.1",
                },
            )

            cfg = dict(cfg_template["config"])
            cfg["endpoint"] = srv.endpoint
            cfg["secret_ref_id"] = sref_id
            cli.command("ConfigureGuard", auth_gen, 0, {"config": cfg})

            # 1. Attente ReadGuardHealth == healthy
            deadline = time.monotonic() + 10.0
            health = {}
            while time.monotonic() < deadline:
                health = cli.query("ReadGuardHealth", {})
                if health.get("health_status") == "healthy":
                    break
                time.sleep(0.1)
            assert health.get("health_status") == "healthy", f"ReadGuardHealth non healthy: {health}"
            print(f"1/5 GuardPort v1.1 sain via mTLS : endpoint={srv.endpoint}, mapping={cfg['guard_mapping_profile']}")

            # 2. Cas ALLOW -> sauvegarde exécutée immédiatement
            srv.set_mode("allow")
            b_allow = str(uuid.uuid4())
            cli.run_json("backup", "request", "--backup-id", b_allow)
            m_allow = {}
            for _ in range(40):
                m_allow = cli.query("GetBackupManifest", {"backup_id": b_allow})
                if m_allow.get("state") == "completed":
                    break
                time.sleep(0.1)
            assert m_allow.get("state") == "completed", m_allow
            print(f"2/5 Décision ALLOW            : backup {b_allow} -> completed")

            # 3. Cas DENY -> blocage fail-closed
            srv.set_mode("deny")
            b_deny = str(uuid.uuid4())
            cli.run_json("backup", "request", "--backup-id", b_deny)
            m_deny = {}
            for _ in range(40):
                m_deny = cli.query("GetBackupManifest", {"backup_id": b_deny})
                if m_deny.get("state") in {"failed", "denied", "rejected"} or m_deny.get("action_state") in {"denied", "failed"}:
                    break
                time.sleep(0.1)
            assert m_deny.get("state") != "completed", f"Action DENY ne doit pas aboutir: {m_deny}"
            print(f"3/5 Décision DENY             : backup {b_deny} refusé (state={m_deny.get('state')}, action_state={m_deny.get('action_state')})")

            # 4. Cas REQUIRE_APPROVAL (approval_v1) -> approbation humaine -> completed
            srv.set_mode("require_approval")
            b_apr = str(uuid.uuid4())
            cli.run_json("backup", "request", "--backup-id", b_apr)

            target_item = None
            for _ in range(60):
                m_apr = cli.query("GetBackupManifest", {"backup_id": b_apr})
                rec = cli.query("InspectRecovery", {})
                items = rec.get("items") or rec.get("pending_unknown_actions") or []
                for it in items:
                    if it.get("state") == "approval_required":
                        target_item = it
                        break
                if m_apr.get("state") == "claimed" and m_apr.get("action_state") == "approval_required" and target_item:
                    break
                time.sleep(0.1)
            assert target_item is not None, "Action approval_required non observée dans InspectRecovery"

            srv.set_mode("allow")
            aid = target_item["action_id"]
            scope = target_item.get("approval_scope") or target_item["scope_key"]
            phash = target_item["payload_hash"]
            arev = int(target_item["revision"])

            cli.command(
                "ResolveActionApproval",
                aid,
                arev,
                {
                    "action_id": aid,
                    "approval_scope": scope,
                    "payload_digest": phash,
                    "decision": "approve",
                    "reason": "Approbation opérateur Exemple 08",
                },
            )
            m_done = {}
            for _ in range(60):
                m_done = cli.query("GetBackupManifest", {"backup_id": b_apr})
                if m_done.get("state") == "completed" and m_done.get("action_state") == "observed_success":
                    break
                time.sleep(0.1)
            assert m_done.get("state") == "completed" and m_done.get("action_state") == "observed_success", m_done
            print(f"4/5 Décision REQUIRE_APPROVAL : action {aid} approuvée -> backup {b_apr} observed_success")

            # 5. Kill-switch : révocation immédiate du secret GuardPort
            cli.command(
                "RevokeSecretReference",
                sref_id,
                1,
                {
                    "secret_ref_id": sref_id,
                    "revocation": "local_only",
                    "reason": "Kill-switch démonstration Exemple 08",
                },
            )
            b_revoked = str(uuid.uuid4())
            cli.run_json("backup", "request", "--backup-id", b_revoked)
            m_rev = {}
            for _ in range(30):
                m_rev = cli.query("GetBackupManifest", {"backup_id": b_revoked})
                if m_rev.get("state") in {"failed", "denied", "unknown_outcome"} or m_rev.get("action_state") in {"failed", "denied"}:
                    break
                time.sleep(0.1)
            assert m_rev.get("state") != "completed", f"Après révocation, une action Guard ne doit pas aboutir: {m_rev}"
            print(f"5/5 Kill-switch RevokeSecretReference vérifié : action post-révocation bloquée (state={m_rev.get('state')}).")
    finally:
        delete_macos_keychain_secret(opaque_ref)

print("[OK] Exemple 08 terminé avec succès.")
PY
