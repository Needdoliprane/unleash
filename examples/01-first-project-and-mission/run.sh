#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Exemple 01 : Projet -> Mission -> Snapshot -> Reçu durable.

set -eu

EX_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$EX_DIR/../.." && pwd)
export REPO_ROOT

if [ -f "$REPO_ROOT/tools/make/common.sh" ]; then
    . "$REPO_ROOT/tools/make/common.sh"
fi

if [ "${1:-}" = "--check" ]; then
    python3 -c 'import json, sys; json.load(open(sys.argv[1], encoding="utf-8"))' "$EX_DIR/payloads.json"
    echo "[example-01] --check OK (payloads.json valide)"
    exit 0
fi

python3 - "$REPO_ROOT" "$EX_DIR/payloads.json" <<'PY'
import json, sys, uuid
from pathlib import Path

repo = Path(sys.argv[1])
sys.path.insert(0, str(repo / "tools" / "make"))
from unleash_ipc import DaemonSession  # noqa: E402

cfg = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))

with DaemonSession() as cli:
    proj_id = str(uuid.uuid4())
    proj_rcpt = cli.run_json(
        "project", "create",
        "--name", cfg["project_name"],
        "--weight", str(cfg["project_weight"]),
        "--project-id", proj_id,
    )
    print(f"1/4 Projet créé     : {proj_id} (état={proj_rcpt.get('state', 'completed')})")

    mission_id = str(uuid.uuid4())
    m_rcpt = cli.command("AssignMission", mission_id, 0, cfg["mission"], project_id=proj_id)
    print(f"2/4 Mission assignée: {mission_id} (receipt={m_rcpt.get('receipt_id')})")

    snap = cli.run_json("snapshot")
    snap_body = snap.get("snapshot", snap) if isinstance(snap, dict) else {}
    projs = cli.run_json("project", "list")
    if isinstance(projs, dict) and isinstance(projs.get("result"), list):
        proj_items = projs["result"]
    elif isinstance(projs, list):
        proj_items = projs
    else:
        proj_items = projs.get("projects") or projs.get("items") or snap_body.get("projects") or []
    print(f"3/4 Snapshot lu     : daemon_epoch={snap_body.get('daemon', {}).get('daemon_epoch', 'inconnu')}, {len(proj_items)} projet(s) visibles")

    if not any(item.get("project_id") == proj_id for item in snap_body.get("projects", [])):
        raise RuntimeError("Projet absent de l’instantané")
    if not any(
        item.get("mission_id") == mission_id
        and item.get("project_id") == proj_id
        and item.get("state") == "active"
        for item in snap_body.get("missions", [])
    ):
        raise RuntimeError("Mission active absente de l’instantané")
    command_id = m_rcpt.get("command_id")
    if not command_id:
        raise RuntimeError("Commande de mission manquante")
    rec = cli.run_json("receipt", str(command_id))
    rec_body = rec.get("receipt", rec) if isinstance(rec, dict) else {}
    if rec_body.get("command_id") != command_id or rec_body.get("state") != "completed":
        raise RuntimeError("Reçu terminal de mission non confirmé")
    print(f"4/4 Reçu relu       : command_id={command_id} state={rec_body.get('state')}")
print("[OK] Exemple 01 terminé avec succès.")
PY
