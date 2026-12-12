#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Smoke test rapide (< 30s) : santé daemon + web, statut, projet, workflow et sauvegarde."""

from __future__ import annotations

import os
import sys
import time
import uuid
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from demo import build_workflow_for_level  # noqa: E402
from unleash_ipc import DaemonSession, check_web_status, resolve_socket_path  # noqa: E402


def main() -> int:
    t0 = time.monotonic()
    web_port = int(os.environ.get("WEB_PORT", "7432"))

    # Vérifie si le serveur Web est joignable quand le daemon cible existe déjà.
    web_checked = False
    if resolve_socket_path() is not None:
        try:
            auth = check_web_status(web_port)
            print(f"[test-quick] 1/5 Web /api/v1/auth/status -> HTTP 200 (auth_mode={auth.get('auth_mode')})")
            web_checked = True
        except Exception:
            print(f"[test-quick] 1/5 Web sur :{web_port} non démarré (mode daemon autonome CLI vérifié)")

    if not web_checked:
        print("[test-quick] 1/5 Contrôle transport daemon (hors Web si arrêté)")

    with DaemonSession() as cli:
        h = cli.health()
        st = cli.status()
        print(
            f"[test-quick] 2/5 Santé daemon : {h.get('status', 'ok')} (authority={st.get('authority_generation')})"
        )

        proj_id = cli.create_project(f"SmokeQuick-{uuid.uuid4().hex[:6]}")
        mission_id, scope_ref = cli.assign_mission(proj_id)
        print(f"[test-quick] 3/5 Projet & mission créés ({proj_id} / {mission_id})")

        _, wf_doc = build_workflow_for_level("simple")
        draft_id = str(uuid.uuid4())
        val_id = str(uuid.uuid4())
        cli.command(
            "CreateWorkflowDraft",
            draft_id,
            0,
            {"source": {"kind": "text", "text": __import__("json").dumps(wf_doc)}},
            project_id=proj_id,
        )
        cli.command(
            "ValidateWorkflowDraft",
            val_id,
            0,
            {"draft_id": draft_id, "draft_revision": 1, "catalogue_snapshot_ref": None},
            project_id=proj_id,
        )
        val = cli.query("GetWorkflowValidation", {"validation_report_id": val_id}, project_id=proj_id)
        if val.get("status") != "valid" and val.get("valid") is not True:
            raise RuntimeError(f"Validation échouée: {val}")
        sim_rcpt = cli.command(
            "SimulateWorkflow",
            draft_id,
            0,
            {
                "draft_id": draft_id,
                "validation_report_id": val_id,
                "scenario_name": "smoke-dry-run",
                "seed": 42,
                "max_paths": 8,
                "fixtures": {},
            },
            project_id=proj_id,
        )
        ref = sim_rcpt.get("result_ref") or ""
        sim_id = ref.split(":", 1)[1] if ":" in ref else ref
        if not sim_id:
            raise RuntimeError(f"SimulateWorkflow n'a retourné aucun simulation_id : {sim_rcpt}")
        sim_proj = cli.query("GetWorkflowSimulation", {"simulation_id": sim_id}, project_id=proj_id)
        sim_status = sim_proj.get("result_status")
        sim_paths = sim_proj.get("explored_paths_count")
        sim_trace = sim_proj.get("trace")
        if sim_status not in ("completed", "succeeded") or not isinstance(sim_paths, int) or sim_paths < 1:
            raise RuntimeError(
                f"CDX-UNL-027: simulation invalide ou incomplète : status={sim_status!r}, paths={sim_paths!r}, proj={sim_proj}"
            )
        if not isinstance(sim_trace, dict) or not sim_trace.get("steps"):
            raise RuntimeError(f"CDX-UNL-027: trace de simulation absente ou vide : {sim_proj}")
        print(
            f"[test-quick] 4/5 Workflow validé + dry-run OK (simulation={sim_id}, status={sim_status}, paths={sim_paths})"
        )

        backup_id = str(uuid.uuid4())
        cli.run_json("backup", "request", "--backup-id", backup_id)
        manifest = None
        for _ in range(40):
            manifest = cli.query("GetBackupManifest", {"backup_id": backup_id})
            if manifest.get("state") == "completed":
                break
            time.sleep(0.1)
        if not manifest or manifest.get("state") != "completed":
            raise RuntimeError(f"Sauvegarde non terminée dans le délai imparti: {manifest}")
        print(f"[test-quick] 5/5 Sauvegarde RequestBackup -> completed ({backup_id})")

    dt = time.monotonic() - t0
    print(f"\n[OK] test-quick validé en {dt:.2f}s (< 30s).")
    if dt >= 30.0:
        raise RuntimeError(f"test-quick a dépassé 30s ({dt:.2f}s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
