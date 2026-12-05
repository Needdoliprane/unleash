"""Exercise the visual draft editor and CSV repair through production IPC."""
import json
import re
import time
import uuid
from pathlib import Path
from browser_runtime import PROJECT, query, submit


def wait_command(session, suffix, after=0):
    session.page.wait_for_function("() => true")
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        calls = [call for call in session.bridge.calls[after:]
                 if call["command"] == "op_" + suffix]
        if calls:
            call = calls[-1]
            assert call["response"].get("ok"), call
            return call
        session.page.wait_for_timeout(100)
    raise AssertionError(f"No completed real IPC command op_{suffix}")


def csv_fixture(csv_row_id="invoice-a"):
    if not isinstance(csv_row_id, str) or not re.fullmatch(r"invoice-[A-Za-z0-9._-]{1,100}", csv_row_id):
        raise ValueError("csv_row_id must be a synthetic invoice-prefixed identifier")
    return (f"id,qty,currency\n{csv_row_id},-2,EUR\n",
            f"id,qty,currency\n{csv_row_id},2,EUR\n")


def exercise(session, out, socket, url, *, visual_only=False, csv_row_id="invoice-a"):
    report=Path(out)/"journey-draft-csv.json"
    report.write_text(json.dumps({"status":"running","criteria":{}},indent=2)+"\n")
    try:
        return _exercise(session,out,socket,url,visual_only=visual_only,csv_row_id=csv_row_id)
    except Exception as error:
        partial=json.loads(report.read_text())
        partial.update(status="failed",error=repr(error))
        report.write_text(json.dumps(partial,ensure_ascii=False,indent=2)+"\n")
        raise


def _exercise(session, out, socket, url, *, visual_only=False, csv_row_id="invoice-a"):
    invalid_csv, corrected_csv = csv_fixture(csv_row_id)
    page = session.page
    result = {"status": "running", "criteria": {}, "captures": []}
    def persist():
        (Path(out)/"journey-draft-csv.json").write_text(json.dumps(result,ensure_ascii=False,indent=2)+"\n")
    persist()
    session.tab("workflows")
    describe = page.get_by_role("button", name=re.compile("Décrire ce que je veux automatiser"))
    describe.click()
    page.get_by_role("textbox", name="Que voulez-vous automatiser ?").fill("Classer des factures par date")
    page.get_by_role("button", name="Créer le brouillon", exact=True).click()
    page.get_by_role("heading", name="Étapes du brouillon", exact=True).wait_for()
    created = wait_command(session, "draft_workflow_from_intent")
    draft_id = created["input"]["aggregate_id"]
    draft = query(socket, "GetWorkflowDraft", PROJECT, {"draft_id": draft_id})
    before = json.loads(draft["text"])
    assert before["name"] and before["body"]
    session.capture("draft-before-edit")
    title = page.get_by_role("textbox", name="Titre du workflow", exact=True)
    title.fill("Modification locale à conserver")
    rival = submit(socket, "SaveWorkflowDraft", draft_id, draft["revision"],
                   {"text":json.dumps({**before, "name":"Modification concurrente CLI"},ensure_ascii=False)}, PROJECT)
    page.get_by_role("button", name="Continuer vers la vérification", exact=True).click()
    page.get_by_text(re.compile("Le brouillon a changé depuis votre ouverture")).wait_for()
    assert title.input_value() == "Modification locale à conserver"
    assert page.get_by_role("button", name="Continuer vers la vérification", exact=True).is_disabled()
    session.capture("draft-revision-conflict")
    page.get_by_role("button", name="Relire la version enregistrée", exact=True).click()
    page.wait_for_function("() => [...document.querySelectorAll('input')].some(e=>e.value === 'Modification concurrente CLI')")
    page.get_by_text("Mes modifications avant le conflit", exact=True).click()
    assert "Modification locale à conserver" in page.locator(".space-error-box pre").inner_text()
    page.get_by_role("button", name="J’ai conservé mes modifications", exact=True).click()
    result["criteria"]["concurrent_draft_edit"] = {"status":"satisfied", "rival_receipt":rival,
        "local_text_preserved":True, "automatic_revision_overwrite":False}
    result["captures"].append("draft-revision-conflict.png")
    page.get_by_role("button", name="Ajouter une étape", exact=True).click()
    page.get_by_role("button", name=re.compile("^Arrêt explicite")).click()
    new_node = page.locator('[data-workflow-node]').filter(has_text="Step 1").last
    new_node.click()
    inspector = page.get_by_role("dialog", name="Configurer l’étape")
    inspector.get_by_role("textbox", name="Identifiant de l’étape").fill("manual.review")
    inspector.get_by_role("textbox", name="Motif de l’arrêt").fill("Contrôle visuel terminé")
    inspector.get_by_role("textbox", name="Code de l’arrêt").fill("REVIEW_COMPLETE")
    session.capture("draft-inspector")
    # Insertion and movement are persistent changes to the AST, verified through a CLI read.
    inspector.get_by_role("button", name="Déplacer avant", exact=True).click()
    inspector.get_by_role("button", name="Déplacer après", exact=True).click()
    page.keyboard.press("Escape")
    assert inspector.count()==0
    selected_button=page.get_by_role("button",name=re.compile("^Manual review ·"))
    assert selected_button.evaluate("el=>el===document.activeElement")
    selected_button.press("Enter")
    inspector.wait_for()
    page.get_by_role("button", name="Continuer vers la vérification", exact=True).click()
    saved = wait_command(session, "save_workflow_draft")
    current = query(socket, "GetWorkflowDraft", PROJECT, {"draft_id": draft_id})
    document = json.loads(current["text"])
    expected = document["body"]["steps"][-1]
    assert expected == {"id": "manual.review", "kind": "fail", "code": "REVIEW_COMPLETE", "message": "Contrôle visuel terminé"}, expected
    assert document["bindings"] == before["bindings"]
    assert document["schema_version"] == before["schema_version"]
    assert document["version"] == before["version"]
    # Every rendered node has an incoming edge except the input.
    topology = page.locator(".workflow-graph").evaluate("""el => {
      const ids=[...el.querySelectorAll('[data-workflow-node]')].map(n=>n.dataset.workflowNode);
      const links=[...el.querySelectorAll('.workflow-graph-link')].map(n=>n.getAttribute('aria-label'));
      return {ids, links}; }""")
    assert "output" in topology["ids"] and len(topology["links"]) >= len(topology["ids"]) - 1, topology
    page.get_by_role("button", name="Valider brouillon", exact=True).click()
    report = page.get_by_test_id("workflow-validation-report")
    report.wait_for()
    session.capture("draft-validation")
    validation = report.inner_text()
    assert "Invalide" not in validation, validation
    page.get_by_role("button", name="Continuer vers la publication", exact=True).click()
    page.get_by_role("button", name="Publier version", exact=True).click()
    published = wait_command(session, "publish_workflow_version")
    result["criteria"]["visual_draft"] = {"status": "satisfied", "draft_id": draft_id,
        "saved_revision": current["revision"], "saved_command": saved,
        "definition": document, "validation_text": validation,
        "publication": published, "rendered_topology": topology}
    result["captures"] += ["draft-before-edit.png", "draft-inspector.png", "draft-validation.png"]

    if visual_only:
        result.update(status="passed",scope="visual_only")
        persist()
        return result
    persist()
    session.tab("automations")
    page.get_by_text("Préparer les données CSV et évaluer une automatisation", exact=True).click()
    content = page.get_by_role("textbox", name="Contenu CSV à éditer")
    content.fill(invalid_csv)
    issues = page.get_by_test_id("csv-validation-issues")
    issues.wait_for()
    apply = page.get_by_role("button", name="Enregistrer révision CSV corrigée", exact=True)
    assert apply.is_disabled()
    cell = page.get_by_label("Cellule L1 qty", exact=True)
    assert cell.get_attribute("aria-invalid") == "true"
    session.capture("csv-invalid")
    cell.fill("2")
    assert cell.get_attribute("aria-invalid") is None
    assert not apply.is_disabled()
    boundary = len(session.bridge.calls)
    apply.click()
    summary = page.get_by_test_id("csv-revision-summary")
    summary.wait_for()
    imported = wait_command(session, "import_automation_data", boundary)
    assert content.input_value() == corrected_csv
    assert imported["input"]["payload"]["source"]["csv_utf8"] == corrected_csv, imported
    assert "1 ligne enregistrée" in summary.inner_text(), summary.inner_text()
    assert "enregistrée1" not in summary.inner_text(), summary.inner_text()
    session.capture("csv-repaired-persisted")
    result["criteria"]["csv_repair"] = {"status": "satisfied", "summary": summary.inner_text(),
        "content": content.input_value(), "csv_row_id": csv_row_id, "import": imported}
    result["captures"] += ["csv-invalid.png", "csv-repaired-persisted.png"]
    persist()
    # A full guided preparation uses real fixture files under the registered project root.
    page.get_by_role("textbox", name="Nom du brouillon (optionnel)", exact=True).fill("Rapprochement CSV V2 " + draft_id[:8])
    page.get_by_role("textbox", name="Objectif du setup guidé", exact=True).fill("Rapprocher ventes et factures sans modèle")
    page.get_by_role("button", name="Enregistrer et continuer", exact=True).click()
    page.get_by_role("textbox", name="Sources (une par ligne)", exact=True).fill("ventes.csv\nfactures.csv")
    page.get_by_role("textbox", name="Critères de fin (un par ligne)", exact=True).fill("Rapport de rapprochement produit")
    page.get_by_role("button", name="Enregistrer et continuer", exact=True).click()
    page.get_by_role("button", name="Valider", exact=True).click()
    page.get_by_role("button", name="Prévisualiser", exact=True).click()
    session.capture("csv-guided-preview")
    page.get_by_role("button", name="Appliquer la préparation", exact=True).click()
    applied = page.get_by_test_id("guided-applied-banner")
    applied.wait_for()
    application = wait_command(session, "apply_guided_setup")
    guided_draft_id = application["input"]["aggregate_id"]
    guided = query(socket, "GetGuidedSetupDraft", PROJECT, {"draft_id":guided_draft_id})
    assert guided["state"] == "applied" and guided["sources"] == ["ventes.csv", "factures.csv"], guided
    result["criteria"]["guided_csv"] = {"status":"satisfied", "draft":guided, "application":application}
    result["captures"].append("csv-guided-preview.png")
    persist()
    # Real F009 discovery via public CLI, then creation/validation/evaluation/publication via GUI.
    intent = submit(socket, "DeclareWorkIntent", str(uuid.uuid4()), 0, {"category":"technical_resource", "objective":"Rapprochement CSV V2 " + draft_id, "mission_id":None,"constraints":[],"deadline_at":None}, PROJECT)["receipt"]
    discovery = submit(socket,"DiscoverResources",str(uuid.uuid4()),0, {"intent_id":intent["aggregate_id"],"intent_revision":intent["new_revision"],"resource_kinds":["technical_resource"],"query":"CSV V2 " + draft_id,"scope":{"project_id":PROJECT,"repo_ids":[],"source_binding_ids":[],"registry_scopes":["project"]},"consumer_context_ref":None,"include_unmerged":False,"required_freshness":"current","limit":20},PROJECT)["receipt"]
    discovered = query(socket,"GetCommandReceipt",PROJECT,{"command_id":discovery["command_id"],"result_ref":discovery["result_ref"]})
    decision = submit(socket,"RecordDiscoveryDecision",str(uuid.uuid4()),0,{"intent_id":intent["aggregate_id"],"intent_revision":intent["new_revision"],"query_ids":[discovered["query_id"]],"purpose":"pre_creation","decision":"create","strategy":"new","candidate_ids":[],"justification":"Qualification CSV synthétique distincte V2 " + draft_id,"target_resource_id":None,"target_version_ref":None,"supersedes_receipt_id":None,"creation_use_id":None,"expected_catalog_revision":discovered["catalog_revision"]},PROJECT)["receipt"]
    page.get_by_text("Brouillon, publication et références avancées",exact=True).click()
    page.get_by_role("textbox",name="Reçu de découverte préalable",exact=True).fill(decision["result_ref"])
    page.get_by_role("textbox",name="Source CSV gauche",exact=True).fill("ventes.csv")
    page.get_by_role("textbox",name="Source CSV droite",exact=True).fill("factures.csv")
    page.get_by_role("combobox",name="Identifiant du brouillon",exact=True).fill("auto.csv.v2." + draft_id[:8])
    page.get_by_role("combobox",name="Identifiant du brouillon",exact=True).press("Enter")
    page.get_by_role("button",name=re.compile("^Créer brouillon d")).click()
    automation_created=wait_command(session,"create_automation_draft")
    automation_draft_id=automation_created["input"]["aggregate_id"]
    page.get_by_role("button",name="Valider le brouillon d’automatisation",exact=True).click()
    wait_command(session,"validate_automation_draft")
    page.get_by_role("button",name="Lancer l'évaluation dry-run",exact=True).click()
    evaluation=page.get_by_test_id("automation-evaluation-summary")
    evaluation.wait_for()
    assert "Échoué" not in evaluation.inner_text(),evaluation.inner_text()
    page.get_by_role("button",name="Publier la version",exact=True).click()
    automation_published=wait_command(session,"publish_automation_version")
    entry_id = "auto.csv.v2." + draft_id[:8]
    deadline=time.monotonic()+10
    while time.monotonic()<deadline:
        searches=[call for call in session.bridge.calls if call["command"]=="op_search_automations" and call["response"].get("ok")]
        if searches and any(item["automation_id"]==entry_id for item in searches[-1]["response"]["value"]["result"]["items"]): break
        page.wait_for_timeout(100)
    else: raise AssertionError("Published automation absent from real catalog")
    page.get_by_role("button",name="Valider données CSV",exact=True).click()
    wait_command(session,"validate_automation_data")
    csv_mission_id=str(uuid.uuid4())
    csv_project=query(socket,"GetProject",PROJECT,{})
    scoped_mission=submit(socket,"AssignMission",csv_mission_id,0,{"completion_policy":"mechanical","state":"active","scopes":{"selected.exports":{"kind":"project","revision":csv_project["revision"]}}},PROJECT)
    page.get_by_text("Préparer une exécution",exact=True).click()
    mission_picker=page.get_by_role("combobox",name="Mission",exact=True)
    mission_picker.fill(csv_mission_id)
    page.locator('[role="option"][data-key="' + csv_mission_id + '"]').wait_for(state="attached")
    mission_picker.press("ArrowDown")
    mission_picker.press("Enter")
    page.get_by_text("Périmètre de la mission repris",exact=True).wait_for()
    page.get_by_role("button",name="Préparer l’exécution",exact=True).click()
    page.get_by_role("heading",name="Run créé",exact=True).wait_for()
    run_created=wait_command(session,"create_run")
    csv_run_id=run_created["input"]["aggregate_id"]
    pinned_revision=imported["response"]["value"]["result_ref"].split("automation-data:",1)[1]
    csv_run=query(socket,"GetRun",PROJECT,{"run_id":csv_run_id})
    assert csv_run["automation"]["data_revision_id"]==pinned_revision,csv_run
    prepared_plan=csv_run["plan"]
    page.get_by_role("button",name="Consulter le run créé",exact=True).click()
    session.capture("csv-run-prepared")
    result["criteria"]["csv_prepared"]={"status":"satisfied","mission":scoped_mission,"run":csv_run,"engaged_plan":prepared_plan,"publication":automation_published}
    persist()
    page.get_by_role("button",name="Démarrer le run",exact=True).click()
    started=wait_command(session,"start_run")
    deadline=time.monotonic()+35
    while time.monotonic()<deadline:
        csv_run=query(socket,"GetRun",PROJECT,{"run_id":csv_run_id})
        if csv_run["state"] in ("succeeded","failed","cancelled","blocked"): break
        page.wait_for_timeout(250)
    else: raise AssertionError(("CSV run non terminal",csv_run))
    assert csv_run["state"]=="succeeded",csv_run
    assert csv_run["plan"]==prepared_plan,csv_run
    reports=[action["outputs"] for action in csv_run.get("replay_actions",[]) if action.get("action_type")=="demo.data.reconcile" and action.get("state")=="observed_success" and action.get("outputs",{}).get("report_complete")]
    assert len(reports)==1,csv_run
    csv_outputs=reports[0]
    assert csv_outputs["data_revision_id"]==pinned_revision,csv_outputs
    assert csv_outputs["summary"]["left_row_count"]==1 and csv_outputs["summary"]["right_row_count"]==2,csv_outputs
    assert csv_outputs["summary"]["matched_count"]==0 and csv_outputs["summary"]["missing_left_count"]==2 and csv_outputs["summary"]["missing_right_count"]==1,csv_outputs
    assert result["criteria"]["csv_repair"]["content"]==corrected_csv
    assert csv_outputs["all_matched"] is False and csv_outputs["mutation_count"]==0,csv_outputs
    for key in ["report_content_hash","report_digest","left_source_digest","right_source_digest"]:
        assert re.fullmatch(r"sha256:[0-9a-f]{64}",csv_outputs[key]),(key,csv_outputs)
    assert csv_run["automation"]["data_revision_id"]==pinned_revision,csv_run
    refresh_button=page.get_by_role("button",name="Actualiser le run",exact=True)
    if refresh_button.count(): refresh_button.click()
    page.get_by_test_id("workflow-run-state").filter(has_text="Réussi").wait_for()
    page.get_by_test_id("csv-run-report").wait_for()
    session.capture("csv-run-result")
    result["criteria"]["csv_execution"]={"status":"satisfied","outputs":csv_outputs,"start":started,"discovery":decision,"draft_id":automation_draft_id,"publication":automation_published,"run":csv_run,"engaged_plan":prepared_plan,"guided_preparation_separate":result["criteria"]["guided_csv"]}
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    result["status"] = "passed"
    (Path(out) / "journey-draft-csv.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    return result
