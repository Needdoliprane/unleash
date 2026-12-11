#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Exemple 05 : Cycle complet F019 (Import CSV -> Validation -> Évaluation -> Publication -> Rejeu mécanique).

set -eu

EX_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$EX_DIR/../.." && pwd)
export REPO_ROOT

if [ -f "$REPO_ROOT/tools/make/common.sh" ]; then
    . "$REPO_ROOT/tools/make/common.sh"
fi

if [ "${1:-}" = "--check" ]; then
    python3 - "$EX_DIR/automation-draft.json" "$EX_DIR/data/rows.csv" <<'PY'
import csv, json, sys
draft = json.load(open(sys.argv[1], encoding="utf-8"))
assert draft["template_id"] == "template.replay-rows"
with open(sys.argv[2], encoding="utf-8", newline="") as f:
    rows = list(csv.DictReader(f))
assert len(rows) >= 2 and "id" in rows[0]
print(f"[example-05] --check OK (template.replay-rows + {len(rows)} lignes CSV)")
PY
    exit 0
fi

python3 - "$REPO_ROOT" "$EX_DIR" <<'PY'
import json, shutil, sys, tempfile, time, uuid
from pathlib import Path

repo = Path(sys.argv[1])
ex_dir = Path(sys.argv[2])
sys.path.insert(0, str(repo / "tools" / "make"))
from unleash_ipc import DaemonSession  # noqa: E402

draft_doc = json.loads((ex_dir / "automation-draft.json").read_text(encoding="utf-8"))

with tempfile.TemporaryDirectory(prefix="ul-ex05-") as ws_str, DaemonSession() as cli:
    ws_dir = Path(ws_str)
    (ws_dir / "data").mkdir(parents=True, exist_ok=True)
    shutil.copy2(ex_dir / "data" / "rows.csv", ws_dir / "data" / "rows.csv")

    proj_id = cli.create_project("Exemple 05 - Automation F019")
    cli.command(
        "ReviseProject",
        proj_id,
        1,
        {
            "name": "Exemple 05 - Automation F019",
            "description": "Espace de démonstration automatisation CSV",
            "weight": 1,
            "primary_root_path": str(ws_dir),
            "sources": [],
            "repositories": [],
            "settings_json": {},
        },
        project_id=proj_id,
    )
    mission_id, scope_ref = cli.assign_mission(proj_id, project_revision=2)

    imp_id = str(uuid.uuid4())
    imp_rcpt = cli.command(
        "ImportAutomationData",
        imp_id,
        0,
        {
            "source": {"kind": "project_file", "path": "data/rows.csv"},
            "parser_profile": "rfc4180",
            "max_rows": 100,
        },
        project_id=proj_id,
    )
    dr_ref = imp_rcpt.get("result_ref", "")
    dr_id = dr_ref.split("automation-data:", 1)[1]
    print(f"1/6 CSV importé (révision immuable) : {dr_id}")

    intent_id = str(uuid.uuid4())
    intent_rcpt = cli.command(
        "DeclareWorkIntent",
        intent_id,
        0,
        {
            "category": "technical_resource",
            "objective": "Exemple 05 replay CSV déterministe",
            "mission_id": None,
            "constraints": [],
            "deadline_at": None,
        },
        project_id=proj_id,
    )
    disc_id_agg = str(uuid.uuid4())
    disc_rcpt = cli.command(
        "DiscoverResources",
        disc_id_agg,
        0,
        {
            "intent_id": intent_id,
            "intent_revision": intent_rcpt["new_revision"],
            "resource_kinds": ["technical_resource"],
            "query": "example 05 replay",
            "scope": {
                "project_id": proj_id,
                "repo_ids": [],
                "source_binding_ids": [],
                "registry_scopes": ["project"],
            },
            "consumer_context_ref": None,
            "include_unmerged": False,
            "required_freshness": "current",
            "limit": 20,
        },
        project_id=proj_id,
    )
    disc_receipt = cli.query(
        "GetCommandReceipt",
        {"command_id": disc_rcpt["command_id"], "result_ref": disc_rcpt["result_ref"]},
        project_id=proj_id,
    )
    dec_rcpt = cli.command(
        "RecordDiscoveryDecision",
        str(uuid.uuid4()),
        0,
        {
            "intent_id": intent_id,
            "intent_revision": intent_rcpt["new_revision"],
            "query_ids": [disc_receipt["query_id"]],
            "purpose": "pre_creation",
            "decision": "create",
            "strategy": "new",
            "candidate_ids": [],
            "justification": "Nouveau brouillon d'automatisation Exemple 05",
            "target_resource_id": None,
            "target_version_ref": None,
            "supersedes_receipt_id": None,
            "creation_use_id": None,
            "expected_catalog_revision": disc_receipt["catalog_revision"],
        },
        project_id=proj_id,
    )
    discovery_receipt_id = dec_rcpt["result_ref"]

    draft_id = str(uuid.uuid4())
    cli.command(
        "CreateAutomationDraft",
        draft_id,
        0,
        {
            "entry_id": f"ex05.replay.{uuid.uuid4().hex[:6]}",
            "origin_kind": "manual",
            "discovery_receipt_id": discovery_receipt_id,
            "supported_modes": ["replay"],
            "content": json.dumps(draft_doc),
        },
        project_id=proj_id,
    )
    val_rcpt = cli.command(
        "ValidateAutomationDraft",
        draft_id,
        1,
        {"draft_id": draft_id, "draft_revision": 1},
        project_id=proj_id,
    )
    vr_id = val_rcpt["result_ref"].split("evaluation-report:", 1)[1]
    print(f"2/6 Brouillon validé                : {draft_id} (rapport {vr_id})")

    eval_rcpt = cli.command(
        "EvaluateAutomationDraft",
        draft_id,
        2,
        {
            "draft_id": draft_id,
            "template_id": "template.replay-rows",
            "draft_revision": 2,
            "data_revision_id": dr_id,
            "automation_mode": "replay",
            "model_policy": "forbidden",
            "target": "fixture",
            "target_ref": "fixture://example-05",
            "dry_run": True,
            "explicit_real_target_confirmed": False,
            "oracles": ["schema", "bounds", "dry_run", "data_revision"],
            "budget_micros": 0,
            "seed": 1,
        },
        project_id=proj_id,
    )
    eval_id = eval_rcpt["result_ref"].split("automation-evaluation:", 1)[1]
    print(f"3/6 Évaluation dry-run OK           : {eval_id} (model_policy=forbidden)")

    pub_rcpt = cli.command(
        "PublishAutomationVersion",
        draft_id,
        2,
        {
            "draft_id": draft_id,
            "draft_revision": 2,
            "validation_report_id": vr_id,
            "evaluation_id": eval_id,
            "expected_previous_version": 0,
            "release_notes": "Exemple 05 F019",
        },
        project_id=proj_id,
    )
    av_id = pub_rcpt["result_ref"].split("automation-version:", 1)[1]
    av_proj = cli.query("GetAutomationVersion", {"automation_version_id": av_id}, project_id=proj_id)
    av_digest = av_proj["content_hash"]
    print(f"4/6 Version publiée immuable        : {av_id} (digest={av_digest})")

    run_id = str(uuid.uuid4())
    create_rcpt = cli.command(
        "CreateRun",
        run_id,
        0,
        {
            "mission_id": mission_id,
            "scope_ref": scope_ref,
            "source": {
                "kind": "automation_version",
                "id": av_id,
                "version": 1,
                "digest": av_digest,
                "automation_mode": "replay",
                "data_revision_ref": dr_id,
            },
            "purpose": "operational",
            "selection_reason": "Exemple 05 exécution mécanique F019",
        },
        project_id=proj_id,
    )
    start_rev = int(create_rcpt.get("new_revision", 1))
    cli.command("StartRun", run_id, start_rev, {}, project_id=proj_id)

    run_state = {}
    deadline = time.monotonic() + 30.0
    while time.monotonic() < deadline:
        run_state = cli.query("GetRun", {"run_id": run_id}, project_id=proj_id)
        if run_state.get("state") in {"succeeded", "failed", "cancelled", "stopped"}:
            break
        time.sleep(0.15)
    assert run_state.get("state") == "succeeded", run_state
    print(f"5/6 Rejeu mécanique terminé         : {run_id} -> {run_state['state']}")

    # 6/6 Vérification réelle du wrapper non interactif cron/systemd (run_scheduled_cli.sh, Q-21 V1).
    import os, subprocess
    sched_env = os.environ.copy()
    sched_env["UNLEASH_BIN"] = str(cli.unleash_bin)
    sched_env["UNLEASH_SOCKET_PATH"] = str(cli.socket_path)
    sched_proc = subprocess.run(
        [
            "sh",
            str(ex_dir / "run_scheduled_cli.sh"),
            proj_id,
            mission_id,
            av_id,
            av_digest,
            dr_id,
            json.dumps(scope_ref),
        ],
        env=sched_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    assert sched_proc.returncode == 0, f"run_scheduled_cli.sh échoué: {sched_proc.stderr}"
    sched_out = json.loads(sched_proc.stdout)
    sched_run_id = sched_out["receipt"]["aggregate_id"]
    sched_state = {}
    deadline2 = time.monotonic() + 30.0
    while time.monotonic() < deadline2:
        sched_state = cli.query("GetRun", {"run_id": sched_run_id}, project_id=proj_id)
        if sched_state.get("state") in {"succeeded", "failed", "cancelled", "stopped"}:
            break
        time.sleep(0.15)
    assert sched_state.get("state") == "succeeded", sched_state
    print(f"6/6 Déclenchement cron Q-21 validé  : run_scheduled_cli.sh -> {sched_run_id} ({sched_state['state']})")
print("[OK] Exemple 05 terminé avec succès.")
PY
