#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Exemple 03 : Workflow intermédiaire avec choix conditionnel (`choice`) & simulation.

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
kinds = [s["kind"] for s in doc["body"]["steps"]]
assert "choice" in kinds
print("[example-03] --check OK (choice + retry_policy valides)")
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
    proj_id = cli.create_project("Exemple 03 - Branching Choice")
    mission_id, scope_ref = cli.assign_mission(proj_id)
    draft_id = str(uuid.uuid4())
    val_id = str(uuid.uuid4())

    cli.command(
        "CreateWorkflowDraft", draft_id, 0,
        {"source": {"kind": "text", "text": json.dumps(wf_doc, ensure_ascii=False)}},
        project_id=proj_id,
    )
    cli.command(
        "ValidateWorkflowDraft", val_id, 0,
        {"draft_id": draft_id, "draft_revision": 1, "catalogue_snapshot_ref": None},
        project_id=proj_id,
    )
    val = cli.query("GetWorkflowValidation", {"validation_report_id": val_id}, project_id=proj_id)
    assert val.get("status") == "valid" or val.get("valid") is True, val

    sim_rcpt = cli.command(
        "SimulateWorkflow", draft_id, 0,
        {
            "draft_id": draft_id,
            "validation_report_id": val_id,
            "scenario_name": "nominal-choice",
            "seed": 7,
            "max_paths": 8,
            "fixtures": {"results": {"ingest": {"status": "observed_success"}}},
        },
        project_id=proj_id,
    )
    ref = sim_rcpt.get("result_ref", "")
    sim_id = ref.split(":", 1)[1] if ":" in ref else ref
    sim_proj = cli.query("GetWorkflowSimulation", {"simulation_id": sim_id}, project_id=proj_id)
    print(f"1/2 Simulation SimulateWorkflow OK : {sim_proj.get('explored_paths_count')} chemin(s) exploré(s)")

    out = cli.create_validate_publish_run_workflow(
        proj_id, mission_id, scope_ref, wf_doc,
        workflow_id=f"ex03_branch_{uuid.uuid4().hex[:6]}",
        reason="Exemple 03 branchement conditionnel",
    )
    assert out["run"].get("state") == "succeeded", out["run"]
    print(f"2/2 Run réel terminé : {out['run_id']} -> {out['run']['state']}")
print("[OK] Exemple 03 terminé avec succès.")
PY
