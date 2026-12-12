#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Exemple 04 : Workflow complet multi-étapes (parallel + choice + for_each) & profils.

set -eu

EX_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$EX_DIR/../.." && pwd)
export REPO_ROOT

if [ -f "$REPO_ROOT/tools/make/common.sh" ]; then
    . "$REPO_ROOT/tools/make/common.sh"
fi

if [ "${1:-}" = "--check" ]; then
    python3 - "$EX_DIR/workflow.json" "$EX_DIR/provider-profile.json" <<'PY'
import json, sys
wf = json.load(open(sys.argv[1], encoding="utf-8"))
prof = json.load(open(sys.argv[2], encoding="utf-8"))
kinds = {s["kind"] for s in wf["body"]["steps"]}
assert {"parallel", "choice", "for_each"}.issubset(kinds), kinds
assert prof["provider_kind"] == "ollama" and prof["auth"]["kind"] == "none"
print("[example-04] --check OK (parallel + choice + for_each + provider-profile.json valides)")
PY
    exit 0
fi

python3 - "$REPO_ROOT" "$EX_DIR/workflow.json" "$EX_DIR/provider-profile.json" <<'PY'
import json, os, sys, uuid
from pathlib import Path

repo = Path(sys.argv[1])
sys.path.insert(0, str(repo / "tools" / "make"))
from unleash_ipc import DaemonSession  # noqa: E402
from demo import _try_optional_live_llm  # noqa: E402

wf_doc = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
prof_doc = json.loads(Path(sys.argv[3]).read_text(encoding="utf-8"))

with DaemonSession() as cli:
    proj_id = cli.create_project("Exemple 04 - Workflow Complet")
    mission_id, scope_ref = cli.assign_mission(proj_id)

    cli.command(
        "SetPolicy",
        proj_id,
        0,
        {
            "scope_kind": "project",
            "scope_id": proj_id,
            "isolation_mode": "standard",
            "policy_version": "1",
            "reason": "Politique standard Exemple 04",
        },
        project_id=proj_id,
    )
    print("1/4 Politique sécurité projet enregistrée (isolation_mode=standard)")

    profile_id = str(uuid.uuid4())
    cli.command("SetProviderProfile", profile_id, 0, prof_doc, project_id=proj_id)
    print(f"2/4 Profil modèle local enregistré : {profile_id} ({prof_doc['provider_kind']}/{prof_doc['model']})")

    out = cli.create_validate_publish_run_workflow(
        proj_id, mission_id, scope_ref, wf_doc,
        workflow_id=f"ex04_complete_{uuid.uuid4().hex[:6]}",
        reason="Exemple 04 parallel+choice+for_each",
        inputs={"lots": [{"lot": "lot-01"}, {"lot": "lot-02"}, {"lot": "lot-03"}]},
    )
    assert out["run"].get("state") == "succeeded", out["run"]
    cursors = out["run"].get("for_each_cursors") or []
    assert cursors and cursors[0].get("item_count") == 3 and cursors[0].get("next_index") == 3, cursors
    actions = out["run"].get("replay_actions") or []
    assert len(actions) >= 3, f"CDX-UNL-023: attendu >= 3 actions for_each, reçu {len(actions)}"
    print(f"3/4 Workflow complet exécuté : {out['run_id']} -> {out['run']['state']} ({len(actions)} actions, 3 lots traités)")

    _try_optional_live_llm(cli, proj_id)
print("[OK] Exemple 04 terminé avec succès.")
PY
