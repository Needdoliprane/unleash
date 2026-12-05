"""Exercise workflow controls through Chromium, the real daemon, CLI and TUI."""
import inspect
from terminal_screen import terminal_lines

import json
from pathlib import Path
import uuid

from playwright.sync_api import expect

from browser_runtime import BENCH, BIN, PROJECT, command, query, submit

RUN_CONTROL_LABELS = ("Mettre en pause", "Reprendre l’exécution", "Annuler l’exécution")
BASELINE_RUN_CONTROL_LABELS = ("Pause Run", "Reprendre Run", "Annuler Run")

TUI_SOURCE = 'import fcntl,json,os,pty,re,select,struct,subprocess,sys,termios,time\n__TERMINAL_SCREEN_SOURCE__\ndef inspect(socket, run_id, expected, version):\n    master, slave = pty.openpty()\n    raw = bytearray()\n    child = None\n    size = (45, 170)\n    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", *size, 0, 0))\n\n    def screen():\n        return "\\n".join(terminal_lines(raw.decode("utf-8", "replace"), size[1], size[0]))\n\n    def wait(match):\n        deadline = time.monotonic() + 4\n        while time.monotonic() < deadline and child.poll() is None:\n            current = screen()\n            if match(current):\n                return current\n            if select.select([master], [], [], 0.05)[0]:\n                raw.extend(os.read(master, 65536))\n        visible = "\\n".join(line for line in screen().splitlines() if line)\n        raise RuntimeError(visible[:2200])\n\n    try:\n        child = subprocess.Popen(\n            ["__UNLEASH_CLI_FROM_RUNTIME_MANIFEST__", "--socket", socket, "tui"],\n            stdin=slave, stdout=slave, stderr=slave, start_new_session=True,\n            env={**os.environ, "TERM": "xterm-256color"},\n        )\n        os.close(slave)\n        slave = None\n        wait(lambda screen: "Vue d’ensemble" in screen or "Vue d\'ensemble" in screen or "Projets" in screen)\n        os.write(master, b"5")\n        current = wait(lambda screen: "Choisir un projet" in screen and \'__PROJECT_ID__\' in screen)\n\n        def contents(frame):\n            return (line.removeprefix("│").removesuffix("│").strip()\n                    for line in frame.splitlines())\n\n        def selected(frame, value):\n            return any(line.startswith("> ") and value in line for line in contents(frame))\n\n        if not selected(current, \'__PROJECT_ID__\'):\n            os.write(master, b"j")\n            wait(lambda frame: selected(frame, \'__PROJECT_ID__\'))\n        os.write(master, b"\\r")\n\n        def rows(frame):\n            return [(match[1], match[2]) for line in contents(frame) if\n                    (match := re.match(r"^(> )?([0-9a-f-]{36}) [·|] ", line))]\n\n        current = wait(lambda frame: any(value == run_id for _, value in rows(frame)))\n        run_rows = rows(current)\n        cursor = next(index for index, (marker, _) in enumerate(run_rows) if marker)\n        target = next(index for index, (_, value) in enumerate(run_rows) if value == run_id)\n        for index in range(cursor, target, 1 if cursor <= target else -1):\n            step = 1 if index < target else -1\n            os.write(master, b"j" if step == 1 else b"k")\n            next_run = run_rows[index + step][1]\n            wait(lambda frame: selected(frame, next_run))\n        os.write(master, b"\\r")\n        final = wait(lambda frame: "Run : " + run_id in frame and\n                     expected + " · mission" in frame and\n                     "Version engagée : " + version in frame)\n        os.write(master, b"q")\n        child.wait(timeout=4)\n        print(json.dumps({"socket":socket,"run_id":run_id,"expected":expected,"version":version,\n            "state_read":True,"exit":child.returncode,"screen":final},ensure_ascii=False))\n        return 0 if child.returncode == 0 else 1\n    finally:\n        if child is not None and child.poll() is None:\n            child.terminate()\n            try:\n                child.wait(timeout=3)\n            except subprocess.TimeoutExpired:\n                child.kill()\n                child.wait()\n        os.close(master)\n        if slave is not None:\n            os.close(slave)\nraise SystemExit(inspect(*sys.argv[1:]))\n'.replace("__TERMINAL_SCREEN_SOURCE__", inspect.getsource(terminal_lines)).replace("__PROJECT_ID__", PROJECT)


def prepare(socket, count=200, *, expected_result="succeeded", record_command=None,
            selection_reason="Recette V2, démarrage pause reprise annulation"):
    def submit_preparation(name, aggregate_id, revision, payload):
        if record_command is not None:
            record_command(name, aggregate_id, None)
        receipt = submit(socket, name, aggregate_id, revision, payload, PROJECT)
        if record_command is not None:
            record_command(name, aggregate_id, receipt)
        return receipt

    draft, report, run = [str(uuid.uuid4()) for _ in range(3)]
    workflow = "audit.v2.controls." + draft
    steps = [{"id": f"observe_{i}", "kind": "action",
              "operation": {"id": "demo.data.observe", "version": 1},
              "contract_profile": {"id": "demo.contract.observe", "version": 1},
              "scope_key": "implementation", "inputs": {}, "timeout_seconds": 5,
              "max_attempts": 1, "retry_policy": "never"} for i in range(count)]
    document = {"schema_version": "unleash.workflow.v1.2", "workflow_id": workflow,
                "version": 1, "name": "Contrôles du workflow V2",
                "description": "Observations locales synthétiques pour la recette interactive.",
                "model_policy": "forbidden", "bindings": {},
                "budget": {"max_duration_seconds": 60, "max_step_activations": count + 1,
                           "max_llm_calls": 0, "max_output_tokens": 0,
                           "max_cost_microusd": 0, "max_agent_executions": 0,
                           "max_concurrent_action_executions": 1},
                "body": {"id": "controls", "kind": "sequence", "steps": steps},
                "completion": {"success_when": {"op": "eq", "path": "/results/controls/status",
                                               "value": expected_result}}}
    receipts = [submit_preparation("CreateWorkflowDraft", draft, 0,
                                   {"source": {"kind": "text", "text": json.dumps(document)}})]
    receipts.append(submit_preparation("ValidateWorkflowDraft", report, 0,
                                       {"draft_id": draft, "draft_revision": 1,
                                        "catalogue_snapshot_ref": None}))
    validation = query(socket, "GetWorkflowValidation", PROJECT, {"validation_report_id": report})
    assert validation["status"] == "valid", validation
    digest = validation["normalized_digest"]
    receipts.append(submit_preparation("PublishWorkflowVersion", draft, 1,
                                       {"draft_id": draft, "draft_revision": 1, "validation_report_id": report,
                                        "normalized_digest": digest, "workflow_id": workflow,
                                        "expected_previous_version": 0}))
    project = query(socket, "GetProject", PROJECT, {})
    mission = str(uuid.uuid4())
    receipts.append(submit_preparation("AssignMission", mission, 0,
                                       {"completion_policy": "mechanical", "state": "active",
                                        "scopes": {"implementation": {"kind": "project", "revision": project["revision"]}}}))
    mission_snapshot = query(socket, "GetMission", PROJECT, {"mission_id": mission})
    assignment_events = query(socket, "SearchEvents", PROJECT,
                              {"aggregate_id": mission, "event_type": "MissionAssigned", "page_size": 5})
    assignment = next(event for event in assignment_events["items"]
                      if event["aggregate_revision"] == mission_snapshot["revision"] and event["project_id"] == PROJECT)
    scope_ref = assignment["payload"]["scope_ref"]
    receipts.append(submit_preparation("CreateRun", run, 0,
                                       {"mission_id": mission,
                                        "source": {"kind": "workflow_version", "id": workflow,
                                                   "version": 1, "digest": digest},
                                        "purpose": "operational", "predecessor_run_id": None,
                                        "selection_reason": selection_reason,
                                        "scope_ref": scope_ref}))
    return run, document, receipts


def invalid_structure(session, socket, document):
    draft = str(uuid.uuid4())
    invalid = {**document, "workflow_id": "audit.v2.invalid." + draft,
               "name": "Structure à corriger",
               "budget": {**document["budget"], "max_step_activations": 258},
               "body": {"id": "invalid_sequence", "kind": "sequence",
                        "steps": [{**document["body"]["steps"][0], "id": f"invalid_{i}"} for i in range(257)]}}
    created = submit(socket, "CreateWorkflowDraft", draft, 0,
                     {"source": {"kind": "text", "text": json.dumps(invalid)}}, PROJECT)
    page = session.page
    page.get_by_role("button", name="Brouillons & Validation", exact=True).click()
    selector = page.get_by_role("combobox", name="Ouvrir un brouillon enregistré", exact=True)
    selector.fill(draft)
    page.get_by_role("option").first.click()
    page.get_by_role("button", name="Continuer vers la vérification", exact=True).click()
    page.get_by_role("button", name="Valider brouillon", exact=True).click()
    report = page.get_by_test_id("workflow-validation-report")
    expect(report).to_contain_text("Invalide (publication bloquée)")
    report.get_by_text("Détail technique du diagnostic", exact=True).click()
    expect(report).to_contain_text("InvalidStructure")
    expect(report).to_contain_text("/body/steps")
    expect(page.get_by_role("button", name="Publier version", exact=True)).to_be_disabled()
    validation_call = [entry for entry in session.bridge.calls if entry["command"] == "op_validate_workflow_draft"][-1]
    result = query(socket, "GetWorkflowValidation", PROJECT,
                   {"validation_report_id": validation_call["input"]["aggregate_id"]})
    assert result["status"] == "invalid", result
    assert any(item["code"] == "InvalidStructure" and item["pointer"] == "/body/steps"
               for item in result["diagnostics"]), result
    session.capture("invalid-structure-diagnostic")
    return {"draft_id": draft, "create_receipt": created, "report": result}


def exercise(session, out, socket, url, *, french_control_labels=True):
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    run_id, document, receipts = prepare(socket)
    try:
        return exercise_prepared(
            session, out, socket, url, run_id, document, receipts,
            french_control_labels=french_control_labels,
        )
    except Exception:
        try:
            current = query(socket, "GetRun", PROJECT, {"run_id": run_id})
            if current["state"] in {"running", "paused", "blocked"}:
                receipt = submit(socket, "CancelRun", run_id, current["revision"],
                                 {"reason": "Clôture du run de recette après échec"}, PROJECT)
                (out / "failure-cleanup.json").write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n")
        except Exception as cleanup_error:
            (out / "cleanup-failure.json").write_text(json.dumps({"error": str(cleanup_error)}, ensure_ascii=False) + "\n")
        raise


def wait_running_worker(socket, run_id, timeout=10):
    """Observe an admitted replay worker before the caller may cancel; query only."""
    import time
    deadline = time.monotonic() + timeout
    while True:
        snapshot = query(socket, "GetRun", PROJECT, {"run_id": run_id})
        assert snapshot["state"] == "running", snapshot
        if any(worker.get("state") == "running" for worker in snapshot.get("replay_workers", [])):
            return snapshot
        if time.monotonic() >= deadline:
            raise AssertionError({"reason":"No running replay worker observed before Cancel", "snapshot":snapshot})
        time.sleep(.025)


def exercise_prepared(
    session, out, socket, url, run_id, document, receipts, previous=None,
    include_invalid_structure=True, invalid_evidence_ref=None, capture_running_before_pause=True,
    require_running_worker_before_cancel=False, *, french_control_labels=True,
):
    page = session.page
    session.tab("workflows")
    page.get_by_role("button", name="Exécutions", exact=True).click()
    project = page.get_by_role("combobox", name="Projet actif", exact=True)
    if project.input_value() != "devseed-alpha":
        project.fill("devseed-alpha")
        page.get_by_role("option", name="devseed-alpha", exact=True).click()
    lookup = page.get_by_text("Ouvrir par identifiant", exact=True)
    lookup.click()
    page.get_by_role("textbox", name="Identifiant du run", exact=True).fill(run_id)
    page.get_by_role("button", name="Consulter le run", exact=True).click()
    detail = page.locator("section.workflow-run-detail")
    expect(detail.get_by_test_id("workflow-run-state")).to_have_text("Préparé" if previous is None else "Annulé")
    export = detail.get_by_role("button", name="Créer un export local et afficher les étapes", exact=True)
    if export.count():
        export.click()
    expect(detail.locator("[data-workflow-node='/body']")).to_be_visible()
    assert detail.locator(".workflow-graph-canvas").count() == 1
    evidence = [{"state": "prepared", "snapshot": query(socket, "GetRun", PROJECT, {"run_id": run_id}),
                 "canvas_count": detail.locator(".workflow-graph-canvas").count()}]
    if previous is not None:
        evidence = previous
    else:
        session.capture("run-prepared-unified")

    def check_state(expected, label):
        expect(detail.get_by_test_id("workflow-run-state")).to_have_text(label)
        observed = query(socket, "GetRun", PROJECT, {"run_id": run_id})
        assert observed["state"] == expected, observed
        assert detail.locator(".workflow-graph-canvas").count() == 1
        evidence.append({"state": expected, "snapshot": observed,
                         "canvas_count": detail.locator(".workflow-graph-canvas").count()})
        return observed

    confirmation = {"status": "not_repeated", "reason": "Readback of existing controls"}
    if previous is None:
        pause_label, resume_label, cancel_label = (
            RUN_CONTROL_LABELS if french_control_labels else BASELINE_RUN_CONTROL_LABELS
        )
        detail.get_by_role("button", name="Démarrer le run", exact=True).click()
        check_state("running", "En cours")
        if capture_running_before_pause:
            expect(detail.locator("[data-workflow-node='/body/steps/0']")).to_have_attribute("data-state", "observed_success", timeout=5000)
            session.capture("run-running-live-overlay")
        detail.get_by_role("button", name=pause_label, exact=True).click()
        check_state("paused", "En pause")
        session.capture("run-paused-unified")
        detail.get_by_role("button", name=resume_label, exact=True).click()
        check_state("running", "En cours")
        if require_running_worker_before_cancel:
            admitted = wait_running_worker(socket, run_id)
            evidence.append({"state":"worker_running_before_cancel", "snapshot":admitted})
        detail.get_by_role("button", name=cancel_label, exact=True).click()
        feedback = detail.get_by_test_id("run-control-feedback")
        expect(feedback).to_be_visible()
        expect(feedback).to_contain_text("L’état effectif est affiché dans le détail de l’exécution.")
        cancellation = next(call for call in reversed(session.bridge.calls)
                            if call["command"] == "op_cancel_run"
                            and call["input"]["aggregate_id"] == run_id
                            and call["response"].get("ok"))
        receipt = cancellation["response"]["value"]
        messages = {
            "accepted": "Demande d’annulation acceptée. L’état effectif est affiché dans le détail de l’exécution.",
            "completed": "Demande d’annulation traitée. L’état effectif est affiché dans le détail de l’exécution.",
        }
        assert receipt["state"] in messages, receipt
        expect(feedback).to_contain_text(messages[receipt["state"]])
        visible_feedback = feedback.inner_text()
        assert all(value not in visible_feedback for value in
                   ("CancelRun", run_id, receipt["command_id"], receipt["receipt_id"], "rév ", "révision")), visible_feedback
        final = check_state("cancelled", "Annulé")
        confirmation = {"status": "passed", "receipt_state": receipt["state"],
                        "receipt_revision": receipt["new_revision"],
                        "public_message": messages[receipt["state"]],
                        "visible_feedback": visible_feedback,
                        "observed_run_state": final["state"],
                        "observed_run_revision": final["revision"]}
    else:
        final = check_state("cancelled", "Annulé")
    session.capture("run-cancelled-unified")
    assert final.get("steps_coverage", {}).get("status") == "complete", final
    assert final.get("steps"), "The exercised workflow must have real step observations"
    # States are compared using the immutable AST node identifiers from GetRun.steps.
    for step in final.get("steps", []):
        if step["definition_node_id"] == "controls":
            expect(detail.locator("[data-workflow-node='/body']")).to_have_attribute("data-state", step["state"])
    actions_by_node = {}
    for action in final.get("replay_actions", []):
        outputs = action.get("outputs")
        if action.get("action_type") == "demo.data.observe" and isinstance(outputs, dict) and "mutation_count" in outputs:
            assert outputs["mutation_count"] == 0, {"pure_observation_claims_mutation": action}
        assert action.get("definition_node_id"), action
        actions_by_node.setdefault(action["definition_node_id"], []).append(action)
    assert actions_by_node, "The run must contain at least one observed action"
    node_assertions = []
    for index, node in enumerate(document["body"]["steps"]):
        observed = actions_by_node.get(node["id"], [])
        rendered = detail.locator(f"[data-workflow-node='/body/steps/{index}']")
        if observed:
            states = {item["state"] for item in observed}
            state = next(iter(states)) if len(states) == 1 else "multiple"
            expect(rendered).to_have_attribute("data-state", state)
            node_assertions.append({"node_id": node["id"], "state": state, "action_ids": [item["action_id"] for item in observed]})
        else:
            assert rendered.get_attribute("data-state") is None
    page.get_by_role("textbox", name="Identifiant du run", exact=True).fill("0de5eed0-0000-4000-8000-000000000023")
    page.get_by_role("button", name="Consulter le run", exact=True).click()
    terminal = detail.locator("[data-workflow-node='/body']")
    export = detail.get_by_role("button", name="Créer un export local et afficher les étapes", exact=True)
    terminal.or_(export).first.wait_for(state="visible")
    if export.count() and export.is_visible():
        export.click()
    expect(terminal).to_be_visible()
    expect(detail.get_by_role("button", name="Stop → Résultat attendu · Arrêt déclaré", exact=True)).to_have_count(1)
    assert detail.locator(".workflow-graph-canvas").count() == 1
    assert detail.locator("[data-workflow-node]").count() == 3
    session.capture("f03-terminal-connected")
    tui = command(["docker", "exec", BENCH, "python3", "-B", "-c", TUI_SOURCE.replace("__UNLEASH_CLI_FROM_RUNTIME_MANIFEST__", str(BIN) + "/unleash"),
                   socket, run_id, "cancelled", final["workflow_version_id"]], timeout=30)
    tui_observed = json.loads(tui.stdout)
    assert tui_observed["state_read"], tui_observed
    assert tui_observed["exit"] == 0, tui_observed
    invalid_report = invalid_structure(session, socket, document) if include_invalid_structure else {"status": "not_repeated", "evidence_ref": invalid_evidence_ref}
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    result = {"status": "passed", "criteria": ["public_draft_validation_publication_preparation",
              "gui_start_pause_resume_cancel", "single_graph", "cli_gui_state_agreement",
              "exact_step_state_overlay", "f03_terminal_connected", "invalid_structure_diagnostic_and_publication_blocked", "tui_read_cancelled", "zero_pageerror"], "run_id": run_id,
              "receipts": receipts, "observations": evidence,
              "document": document, "invalid_structure": invalid_report, "node_assertions": node_assertions,
              "run_control_confirmation": confirmation, "tui": tui_observed}
    if previous is None:
        result["criteria"].append("public_confirmation_receipt_separated_from_observed_run_state")
    if not include_invalid_structure:
        result["criteria"].remove("invalid_structure_diagnostic_and_publication_blocked")
    (out / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    return result


def complete_previous(session, out, socket, url, previous):
    previous = Path(previous)
    calls = json.loads((previous / "exchanges.json").read_text())["calls"]
    snapshots = [item["response"]["value"]["result"] for item in calls if item["command"] == "op_get_run" and item["response"].get("ok")]
    run_id = snapshots[-1]["run_id"]
    snapshots = [item for item in snapshots if item["run_id"] == run_id]
    evidence = []
    for snapshot in snapshots:
        if not evidence or evidence[-1]["state"] != snapshot["state"]:
            evidence.append({"state": snapshot["state"], "snapshot": snapshot, "source_replay": str(previous)})
    assert [item["state"] for item in evidence] == ["prepared", "running", "paused", "running", "cancelled"], evidence
    draft = [item["response"]["value"]["result"] for item in calls if item["command"] == "op_get_workflow_draft"][-1]
    document = json.loads(draft["text"])
    receipts = [item for item in calls if item["command"] in {"op_start_run", "op_pause_run", "op_resume_run", "op_cancel_run"}]
    assert all(item["response"].get("ok") for item in receipts), receipts
    result = exercise_prepared(session, out, socket, url, run_id, document, receipts, previous=evidence)
    result["controls_replay"] = str(previous)
    (Path(out) / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    return result


def exercise_readback(session, socket, run_id):
    from browser_measure import measure
    page = session.page
    session.tab("workflows")
    page.get_by_role("button", name="Exécutions", exact=True).click()
    project = page.get_by_role("combobox", name="Projet actif", exact=True)
    if project.input_value() != "devseed-alpha":
        project.fill("devseed-alpha")
        page.get_by_role("option", name="devseed-alpha", exact=True).click()
    page.get_by_text("Ouvrir par identifiant", exact=True).click()
    page.get_by_role("textbox", name="Identifiant du run", exact=True).fill(run_id)
    page.get_by_role("button", name="Consulter le run", exact=True).click()
    detail = page.locator("section.workflow-run-detail")
    expected = query(socket, "GetRun", PROJECT, {"run_id": run_id})
    assert expected["state"] == "cancelled", expected
    expect(detail.get_by_test_id("workflow-run-state")).to_have_text("Annulé")
    expect(detail.locator("[data-workflow-node='/body']")).to_be_visible()
    assert detail.locator(".workflow-graph-canvas").count() == 1
    page.get_by_text("Plan engagé relu", exact=True).click()
    detail.get_by_role("button", name="Ajuster à la vue", exact=True).click()
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    fit_geometry = detail.locator(".workflow-graph-canvas").evaluate("""canvas => { const b=canvas.getBoundingClientRect(); return {scrollLeft:canvas.scrollLeft, scrollTop:canvas.scrollTop, canvas:[b.x,b.y,b.width,b.height], visible:[...canvas.querySelectorAll('[data-workflow-node]')].flatMap(node => { const a=node.getBoundingClientRect(); return a.right>b.left&&a.left<b.right&&a.bottom>b.top&&a.top<b.bottom ? [{id:node.dataset.workflowNode,rect:[a.x,a.y,a.width,a.height]}] : []; })}; }""")
    assert fit_geometry["visible"], fit_geometry
    expect(detail.get_by_role("status")).to_contain_text("Vue partielle")
    expect(detail.get_by_role("button", name="Réinitialiser la vue du graphe", exact=True)).to_have_text("20 %")
    session.capture("run-detail-fit")
    fitted = measure(page)
    target_id = fit_geometry["visible"][0]["id"]
    target = detail.locator(f"[data-workflow-node='{target_id}']")
    target.click()
    expect(target).to_have_attribute("aria-pressed", "true")
    expect(detail.get_by_test_id("workflow-graph-inspector")).to_be_visible()
    session.capture("run-detail-fit-selected")
    detail.get_by_test_id("workflow-graph-inspector").get_by_role("button", name="Fermer le détail du graphe", exact=True).click()
    detail.get_by_role("button", name="Réinitialiser la vue du graphe", exact=True).click()
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    first = detail.locator("[data-workflow-node='/body']")
    first.focus()
    first.press("ArrowRight")
    focus_geometry = page.evaluate("""() => { const node=document.activeElement, canvas=node.closest('.workflow-graph-canvas'), a=node.getBoundingClientRect(), b=canvas.getBoundingClientRect(); return {id:node.dataset.workflowNode, node:[a.x,a.y,a.width,a.height], canvas:[b.x,b.y,b.width,b.height], scrollLeft:canvas.scrollLeft, visible:a.right>b.left&&a.left<b.right&&a.bottom>b.top&&a.top<b.bottom}; }""")
    assert focus_geometry["visible"], focus_geometry
    page.keyboard.press("Enter")
    session.capture("run-detail-inspector")
    inspected = measure(page)
    journal_captions = None
    if session.width == 768 and session.scale == 100:
        page.get_by_role("button", name="Journal", exact=True).click()
        expect(page.get_by_role("heading", name="Journal du projet", exact=True)).to_be_visible()
        page.locator(".workflow-timeline-caption").first.wait_for(state="visible")
        journal_captions = page.locator(".workflow-timeline-caption").all_text_contents()
        assert journal_captions, "The journal must contain real events"
        forbidden = ["Skill Draft Created", "Bundle Exported", "Source Snapshot Captured", "Index Generation Published", "Report Snapshot Created"]
        assert not any(raw in label for raw in forbidden for label in journal_captions), journal_captions
        session.capture("workflow-journal-french")
    small_fit = None
    if session.width == 1440 and session.scale == 100:
        page.get_by_role("textbox", name="Identifiant du run", exact=True).fill("0de5eed0-0000-4000-8000-000000000023")
        page.get_by_role("button", name="Consulter le run", exact=True).click()
        expect(detail.locator("[data-workflow-node]")).to_have_count(3)
        detail.get_by_role("button", name="Ajuster à la vue", exact=True).click()
        page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
        small_fit = detail.locator(".workflow-graph-canvas").evaluate("""canvas => { const b=canvas.getBoundingClientRect(); return {items:[...canvas.querySelectorAll('[data-workflow-node],.workflow-graph-link-line')].map(node=> { const a=node.getBoundingClientRect(); return {kind:node.dataset.workflowNode??'edge',rect:[a.x,a.y,a.width,a.height],contained:a.left>=b.left-1&&a.right<=b.right+1&&a.top>=b.top-1&&a.bottom<=b.bottom+1}; })}; }""")
        assert len(small_fit["items"]) == 5 and all(item["contained"] for item in small_fit["items"]), small_fit
        session.capture("small-graph-fit-complete")
    return {"status": "passed" if fitted["scrollWidth"] <= fitted["innerWidth"] + 1 and inspected["scrollWidth"] <= inspected["innerWidth"] + 1 and not fitted["contrastFailures"] and not inspected["contrastFailures"] and not session.errors and not session.console_errors else "failed",
            "run_id": run_id, "state": expected["state"], "focus_geometry": focus_geometry, "fit_geometry": fit_geometry, "small_fit": small_fit, "journal_captions": journal_captions, "fit": fitted, "inspected": inspected,
            "pageerrors": session.errors, "console_errors": session.console_errors}


def matrix_readbacks(browser, url, socket, out, run_id):
    from browser_runtime import BrowserSession
    out = Path(out)
    rows = []
    for width in [320, 390, 768, 1440]:
        for theme in ["light", "dark"]:
            for scale in [100, 200]:
                case = out / f"{width}-{theme}-{scale}"
                try:
                    with BrowserSession(browser, url, socket, case, width=width, theme=theme, scale=scale) as session:
                        try:
                            result = exercise_readback(session, socket, run_id)
                        except Exception:
                            session.capture("failure")
                            raise
                except Exception as error:
                    result = {"status": "failed", "error": str(error)}
                rows.append({"width": width, "theme": theme, "scale": scale, **result})
                case.mkdir(parents=True, exist_ok=True)
                (case / "result.json").write_text(json.dumps(rows[-1], ensure_ascii=False, indent=2) + "\n")
    report = {"status": "passed" if all(row["status"] == "passed" for row in rows) else "failed", "rows": rows}
    (out / "matrix.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    return report

GRAPH_LABEL_MEASURE = r"""() => {
 const rgba = value => { const n=value.match(/[\d.]+/g)?.map(Number); return value.startsWith('rgb')&&n?.length>=3 ? [n[0],n[1],n[2],n[3]??1] : null; };
 const luminance = c => c.slice(0,3).map(v=>v/255).map(v=>v<=.04045?v/12.92:((v+.055)/1.055)**2.4).reduce((sum,v,i)=>sum+v*[.2126,.7152,.0722][i],0);
 const edges=[...document.querySelectorAll('.workflow-graph-link')];
 const rows=[...document.querySelectorAll('.workflow-graph-link-label')].map((text,index) => {
   const group=text.closest('.workflow-graph-link-label-group'), edge=text.closest('.workflow-graph-link');
   const bg=group?.querySelector('.workflow-graph-link-label-background'), s=getComputedStyle(text), m=edge?.getScreenCTM();
   const size=parseFloat(s.fontSize)*Math.hypot(m?.a??0,m?.b??0);
   const visible=s.visibility!=='hidden'&&s.display!=='none'&&!!text.getClientRects().length&&(!text.checkVisibility||text.checkVisibility({visibilityProperty:true,opacityProperty:true}));
   const row={index,label:text.textContent.trim(),named:!!edge?.getAttribute('aria-label')&&edge?.getAttribute('tabindex')==='0',painted:visible,effectiveFontSize:Math.round(size*1000)/1000,failures:[]};
   if(!visible) { row.intentionalOverview=group?.dataset.readable==='false'&&size<9; if(!row.intentionalOverview)row.failures.push('unexpectedly_hidden'); return row; }
   if(size<9-.0001)row.failures.push('unreadably_small');
   const fg=rgba(s.fill), background=bg?rgba(getComputedStyle(bg).fill):null;
   row.foreground=fg; row.background=background;
   let compositing=true;
   for(let p=text;p;p=p.parentElement) {const c=getComputedStyle(p); if(Number(c.opacity)!==1||c.filter!=='none'||c.mixBlendMode!=='normal')compositing=false;}
   const bgs=bg?getComputedStyle(bg):null;
   row.backdropPainted=!!bg&&bgs.display!=='none'&&bgs.visibility!=='hidden'&&!!bg.getClientRects().length&&(!bg.checkVisibility||bg.checkVisibility({visibilityProperty:true,opacityProperty:true}));
   row.opaque=row.backdropPainted&&!!background&&background[3]===1&&Number(bgs?.fillOpacity)===1&&Number(bgs?.opacity)===1&&bgs.filter==='none'&&bgs.mixBlendMode==='normal'&&compositing;
   if(!row.opaque)row.failures.push('nonopaque_or_unresolved_backdrop');
   if(!fg||fg[3]!==1||Number(s.fillOpacity)!==1)row.failures.push('nonopaque_or_unresolved_text');
   if(fg&&background) {const a=luminance(fg),b=luminance(background);row.contrast=Math.round(((Math.max(a,b)+.05)/(Math.min(a,b)+.05))*1000)/1000;if(row.contrast<4.5)row.failures.push('text_contrast_below_4_5');}
   const t=text.getBBox(), b=bg?.getBBox();
   row.glyphBox=[t.x,t.y,t.width,t.height];
   row.backdropBox=b?[b.x,b.y,b.width,b.height]:null;
   row.padding=b?[t.x-b.x,t.y-b.y,b.x+b.width-t.x-t.width,b.y+b.height-t.y-t.height]:null;
   row.covered=!!b&&row.padding.every(v=>v>=-.01)&&!!(bg.compareDocumentPosition(text)&Node.DOCUMENT_POSITION_FOLLOWING);
   if(!row.covered)row.failures.push('backdrop_does_not_cover_text_before_paint');
   const r=text.getBoundingClientRect(), canvas=text.closest('.workflow-graph-canvas').getBoundingClientRect(), x=r.x+r.width/2,y=r.y+r.height/2;
   row.sampleable=x>=0&&x<innerWidth&&y>=0&&y<innerHeight&&x>=canvas.left&&x<canvas.right&&y>=canvas.top&&y<canvas.bottom;
   if(row.sampleable) {const hit=document.elementFromPoint(x,y);row.unoccluded=hit?.closest('.workflow-graph-link')===edge;if(!row.unoccluded)row.failures.push('label_occluded_at_glyph_center');}
   return row;
 });
 const painted=rows.filter(r=>r.painted), failures=rows.filter(r=>r.failures.length||!r.named), groups=new Map();
 for(const row of painted) {const key=JSON.stringify([row.foreground,row.background,row.effectiveFontSize]);const value=groups.get(key)??{foreground:row.foreground,background:row.background,effectiveFontSize:row.effectiveFontSize,count:0,minContrast:Infinity,minPadding:Infinity};value.count++;value.minContrast=Math.min(value.minContrast,row.contrast??0);value.minPadding=Math.min(value.minPadding,...(row.padding??[-1]));groups.set(key,value);}
 const sampleIndices=[...new Set([0,1,rows.length-1,...failures.map(r=>r.index)])];
 return {status:failures.length?'failed':'passed',labelCount:rows.length,edgeCount:edges.length,namedEdges:rows.filter(r=>r.named).length,paintedLabels:painted.length,intentionallyHiddenLabels:rows.filter(r=>r.intentionalOverview).length,fullyCoveredLabels:painted.filter(r=>r.covered).length,opaqueBackdrops:painted.filter(r=>r.opaque).length,viewportSamples:painted.filter(r=>r.sampleable).length,minPaintedContrast:painted.length?Math.min(...painted.map(r=>r.contrast??0)):null,minPaintedFontSize:painted.length?Math.min(...painted.map(r=>r.effectiveFontSize)):null,paintGroups:[...groups.values()],failures,samples:sampleIndices.filter(i=>i>=0).map(i=>rows[i]),coverage:'Real Chromium computed SVG fill/fill-opacity/ancestor compositing, native glyph/backdrop getBBox, screen CTM and viewport glyph-center hit test. 4.5:1 required conservatively at all sizes. Offscreen canvas labels are measured in their local paint coordinates; viewport clipping is not page overflow. At <9 rendered CSS px visual labels are intentionally suppressed; named keyboard links, tooltip and inspector are tested separately. Raster antialiasing and full glyph pixel occlusion are not sampled.'};
}"""


def measure_graph_labels(page):
    return page.evaluate(GRAPH_LABEL_MEASURE)


def graph_label_counterexamples(page):
    text = page.locator(".workflow-graph-link-label").first
    backdrop = page.locator(".workflow-graph-link-label-background").first
    original_text = text.get_attribute("style")
    original_background = backdrop.get_attribute("style")
    original_width = backdrop.get_attribute("width")
    trials = []
    def restore():
        for locator, value in [(text, original_text), (backdrop, original_background)]:
            if value is None:
                locator.evaluate("el=>el.removeAttribute('style')")
            else:
                locator.evaluate("(el,value)=>el.setAttribute('style',value)", value)
        backdrop.evaluate("(el,value)=>el.setAttribute('width',value)", original_width)
    try:
        cases = [
            ("same_colour", lambda: text.evaluate("el=>el.style.setProperty('fill',getComputedStyle(el.previousElementSibling).fill,'important')"), "text_contrast_below_4_5"),
            ("absent_paint", lambda: backdrop.evaluate("el=>el.style.setProperty('display','none','important')"), "nonopaque_or_unresolved_backdrop"),
            ("transparent_support", lambda: backdrop.evaluate("el=>el.style.setProperty('fill-opacity','0','important')"), "nonopaque_or_unresolved_backdrop"),
            ("insufficient_coverage", lambda: backdrop.evaluate("el=>el.setAttribute('width','1')"), "backdrop_does_not_cover_text_before_paint"),
            ("miniature_text", lambda: text.evaluate("el=>el.style.setProperty('font-size','1px','important')"), "unreadably_small"),
        ]
        for name, change, reason in cases:
            restore()
            change()
            page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
            changed = text.evaluate("el=>({style:el.getAttribute('style'),fill:getComputedStyle(el).fill,previous:el.previousElementSibling?.outerHTML})")
            result = measure_graph_labels(page)
            assert result["status"] == "failed" and any(reason in row["failures"] for row in result["failures"]), (name, changed, result)
            trials.append({"name": name, "expected_failure": reason, "rejected": True, "failures": result["failures"]})
    finally:
        restore()
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    restored = measure_graph_labels(page)
    assert restored["status"] == "passed", restored
    return {"negative_trials": trials, "positive_restored": restored}


def graph_label_case(session, socket, run_id, expected_labels=202):
    page = session.page
    session.tab("workflows")
    page.get_by_role("button", name="Exécutions", exact=True).click()
    project = page.get_by_role("combobox", name="Projet actif", exact=True)
    if project.input_value() != "devseed-alpha":
        project.fill("devseed-alpha")
        page.get_by_role("option", name="devseed-alpha", exact=True).click()
    page.get_by_text("Ouvrir par identifiant", exact=True).click()
    page.get_by_role("textbox", name="Identifiant du run", exact=True).fill(run_id)
    page.get_by_role("button", name="Consulter le run", exact=True).click()
    detail = page.locator("section.workflow-run-detail")
    expect(detail.locator(".workflow-graph-link-label")).to_have_count(expected_labels)
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    first = detail.locator(".workflow-graph-link").first
    first.focus()
    first.evaluate("el=>el.scrollIntoView({block:'nearest',inline:'nearest'})")
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    first_label = first.locator(".workflow-graph-link-label").text_content().strip()
    baseline = measure_graph_labels(page)
    assert baseline["status"] == "passed" and baseline["labelCount"] == expected_labels and baseline["paintedLabels"] == expected_labels, baseline
    session.capture("labels-native-scale")
    witnesses = graph_label_counterexamples(page) if session.width == 1440 else None
    detail.get_by_role("button", name="Réduire le graphe", exact=True).click()
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    medium = measure_graph_labels(page)
    assert medium["status"] == "passed", medium
    if session.scale == 200:
        assert medium["paintedLabels"] == expected_labels, medium
    else:
        assert medium["intentionallyHiddenLabels"] == expected_labels, medium
    if expected_labels == 202:
        detail.get_by_role("button", name="Ajuster à la vue", exact=True).click()
    else:
        for _ in range(3):
            detail.get_by_role("button", name="Réduire le graphe", exact=True).click()
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    overview = measure_graph_labels(page)
    assert overview["status"] == "passed" and overview["intentionallyHiddenLabels"] == expected_labels and overview["namedEdges"] == expected_labels, overview
    first.focus()
    first.evaluate("el=>el.scrollIntoView({block:'nearest',inline:'nearest'})")
    expect(detail.get_by_role("tooltip")).to_have_text(first_label)
    # Horizontal SVG paths have zero-height geometry, so locator.hover cannot
    # target their bbox. Move the real pointer to the painted path midpoint.
    hover_point = first.locator(".workflow-graph-link-target").evaluate("""el => {
      const p=el.getPointAtLength(el.getTotalLength()/2).matrixTransform(el.getScreenCTM());
      return {x:p.x,y:p.y};
    }""")
    page.mouse.move(hover_point["x"], hover_point["y"])
    assert first.evaluate("(el,p)=>el.contains(document.elementFromPoint(p.x,p.y))", hover_point), hover_point
    expect(detail.get_by_role("tooltip")).to_have_text(first_label)
    first.press("Enter")
    inspector = detail.get_by_test_id("workflow-graph-inspector")
    expect(inspector.get_by_role("heading", name=first_label, exact=True)).to_be_visible()
    from browser_measure import measure
    accessible = measure(page)
    assert not accessible["contrastFailures"], accessible["contrastFailures"]
    session.capture("labels-overview-keyboard-inspector")
    inspector.get_by_role("button", name="Fermer le détail du graphe", exact=True).click()
    detail.get_by_role("button", name="Réinitialiser la vue du graphe", exact=True).click()
    for _ in range(5):
        detail.get_by_role("button", name="Agrandir le graphe", exact=True).click()
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    enlarged = measure_graph_labels(page)
    assert enlarged["status"] == "passed" and enlarged["paintedLabels"] == expected_labels, enlarged
    assert not session.errors and not session.console_errors, (session.errors, session.console_errors)
    return {"status": "passed", "run_id": run_id, "native": baseline, "zoom_80": medium, "overview_20": overview, "enlarged_200": enlarged, "counterexamples": witnesses, "accessible_inspection": {"textContrastFailures": accessible["contrastFailures"], "skipped": accessible["contrastSkipped"], "focus": accessible["focusIndicator"]}}


def graph_label_matrix(browser, url, socket, out, run_id):
    from browser_runtime import BrowserSession
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    rows = []
    for width in [320, 390, 768, 1440]:
        for theme in ["light", "dark"]:
            for scale in [100, 200]:
                folder = out / f"{width}-{theme}-{scale}"
                try:
                    with BrowserSession(browser, url, socket, folder, width=width, theme=theme, scale=scale) as session:
                        try:
                            result = graph_label_case(session, socket, run_id)
                        except Exception:
                            session.capture("failure")
                            raise
                except Exception as error:
                    result = {"status": "failed", "error": str(error)}
                row = {"width": width, "theme": theme, "scale": scale, **result}
                rows.append(row)
                folder.mkdir(parents=True, exist_ok=True)
                (folder / "result.json").write_text(json.dumps(row, ensure_ascii=False, indent=2) + "\n")
    report = {"status": "passed" if all(row["status"] == "passed" for row in rows) else "failed", "rows": rows}
    (out / "labels-matrix.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    return report
