#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Exemple 02 : Workflow linéaire simple unleash.workflow.v1.2.

set -eu

EX_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$EX_DIR/../.." && pwd)
export REPO_ROOT

if [ -f "$REPO_ROOT/tools/make/common.sh" ]; then
    . "$REPO_ROOT/tools/make/common.sh"
fi

if [ "${1:-}" = "--check" ]; then
    python3 - "$EX_DIR/workflow.json" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
assert doc["schema_version"] == "unleash.workflow.v1.2"
assert doc["body"]["kind"] == "sequence" and len(doc["body"]["steps"]) == 3
print("[example-02] --check OK (workflow.json v1.2 valide)")
PY
    exit 0
fi

python3 - "$REPO_ROOT" "$EX_DIR/workflow.json" <<'PY'
import json, sys, uuid
from pathlib import Path

repo = Path(sys.argv[1])
sys.path.insert(0, str(repo / "tools" / "make"))
from unleash_ipc import DaemonSession  # noqa: E402

wf_doc = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))

with DaemonSession() as cli:
    proj_id = cli.create_project("Exemple 02 - Workflow Simple")
    mission_id, scope_ref = cli.assign_mission(proj_id)
    out = cli.create_validate_publish_run_workflow(
        proj_id, mission_id, scope_ref, wf_doc,
        workflow_id=f"ex02_simple_{uuid.uuid4().hex[:6]}",
        reason="Exemple 02 linéaire",
    )
    state = out["run"].get("state")
    assert state == "succeeded", f"Échec inattendu: {out['run']}"
    actions = out["run"].get("replay_actions") or out["run"].get("steps", [])
    print(f"Workflow publié : {out['workflow_id']} (digest={out['normalized_digest']})")
    print(f"Run exécuté     : {out['run_id']} -> {state} ({len(actions)} étapes observées)")
print("[OK] Exemple 02 terminé avec succès.")
PY
