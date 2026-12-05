#!/usr/bin/env python3
"""Exercise public workspace adoption, indexing and registry preview through Chromium."""
import json
import re
import time
from pathlib import Path

from playwright.sync_api import expect
from browser_runtime import BENCH, PROJECT, RUNTIME, command, query, submit


def rows(value, *keys):
    if isinstance(value, list):
        return value
    for key in keys:
        if isinstance(value.get(key), list):
            return value[key]
    return []


def fill_custom(page, label, value):
    field = page.get_by_role("combobox", name=label, exact=True)
    field.fill(value)
    field.press("Escape")


def exercise(session, out, socket, url):
    page = session.page
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    suffix = str(time.time_ns())
    root = f"{RUNTIME}/knowledge-workspace-{suffix}"
    second = f"{root}-second"
    missing = f"{root}-missing"
    setup = "from pathlib import Path; import sys; [Path(p).mkdir(parents=True) for p in sys.argv[1:]]; [Path(p, 'README.md').write_text('Connaissance V2 — parcours public vérifié\\n') for p in sys.argv[1:]]"
    command(["docker", "exec", BENCH, "python3", "-c", setup, root, second])
    before_project = query(socket, "GetProject", PROJECT)
    proof = {"project": PROJECT, "roots": [root, second], "before_revision": before_project["revision"], "criteria": {}}

    session.tab("workspaces")
    page.locator("#space-panel-workspaces").get_by_role("button", name="Ajouter un espace de travail", exact=True).click()
    form = page.get_by_role("region", name="Ajouter un espace de travail", exact=True)
    expect(form).to_be_visible()
    fill_custom(page, "Chemin du dossier", missing)
    form.get_by_role("button", name="Enregistrer cet espace", exact=True).click()
    feedback = page.get_by_test_id("workspace-add-feedback")
    expect(feedback).to_contain_text(re.compile(r"refus|InvalidArgument|NotFound|introuvable|inaccessible", re.I))
    assert query(socket, "GetProject", PROJECT)["revision"] == before_project["revision"]
    expect(page.get_by_role("combobox", name="Chemin du dossier", exact=True)).to_have_value(missing)
    session.capture("workspace-invalid-path")
    proof["criteria"]["invalid_path_rejected_without_project_mutation"] = True

    fill_custom(page, "Chemin du dossier", root)
    form.get_by_role("button", name="Enregistrer cet espace", exact=True).click()
    expect(page.get_by_role("combobox", name="Espace de travail", exact=True)).to_have_value(Path(root).name)
    first_project = query(socket, "GetProject", PROJECT)
    spaces = rows(query(socket, "ListWorkspaces", PROJECT, {"page_size": 200}), "items", "workspaces")
    first_workspace = next(item for item in spaces if item["root_path"] == root)
    assert first_workspace["status"] == "active"
    exact_workspace = query(socket, "GetWorkspace", PROJECT, {"workspace_id": first_workspace["workspace_id"]})
    assert exact_workspace["root_path"] == root
    assert first_project["revision"] == before_project["revision"] + 1
    for field in ["name", "description", "weight", "primary_root_path", "repositories", "settings_json"]:
        assert first_project[field] == before_project[field], field
    assert all(item in first_project["sources"] for item in before_project["sources"])
    assert any(item["path_or_uri"] == root for item in first_project["sources"])
    expect(page.get_by_role("combobox", name="Espace de travail", exact=True)).to_have_value(Path(root).name)
    session.capture("workspace-registered-selected")
    proof["criteria"]["workspace_public_adoption_and_exact_reselection"] = True
    proof["first_workspace"] = exact_workspace
    if form.is_visible():
        form.get_by_role("button", name="Fermer", exact=True).click()

    page.locator("#space-panel-workspaces").get_by_role("button", name="Ajouter un espace de travail", exact=True).click()
    fill_custom(page, "Chemin du dossier", second)
    form.get_by_role("button", name="Enregistrer cet espace", exact=True).click()
    expect(page.get_by_role("combobox", name="Espace de travail", exact=True)).to_have_value(Path(second).name)
    second_project = query(socket, "GetProject", PROJECT)
    assert all(item in second_project["sources"] for item in first_project["sources"])
    assert any(item["path_or_uri"] == second for item in second_project["sources"])
    expect(page.get_by_role("combobox", name="Espace de travail", exact=True)).to_have_value(Path(second).name)
    if form.is_visible():
        form.get_by_role("button", name="Fermer", exact=True).click()
    proof["criteria"]["second_workspace_preserves_first_and_project_settings"] = True

    session.tab("knowledge")
    before_index = query(socket, "SearchKnowledge", PROJECT, {"query": ""})
    build = page.get_by_role("button", name=re.compile(r"^(Construire|Reconstruire) l’index$"))
    expect(build).to_be_visible()
    build.click()
    expect(page.get_by_test_id("knowledge-index-feedback")).to_contain_text(re.compile(r"acceptée|Termin|completed", re.I))
    after_index = query(socket, "SearchKnowledge", PROJECT, {"query": ""})
    assert after_index.get("index_generation_id")
    assert after_index["index_generation_id"] != before_index.get("index_generation_id")
    fill_custom(page, "Rechercher dans la connaissance", Path(root).name)
    expect(page.locator(".knowledge-page .catalog-list strong").filter(has_text=Path(root).name).first).to_be_visible()
    found = query(socket, "SearchKnowledge", PROJECT, {"query": Path(root).name})
    assert any(item["entry_id"] == first_workspace["workspace_id"] for item in found["items"])
    session.capture("knowledge-index-built-and-real-search")
    proof["criteria"]["rebuild_creates_generation_and_real_search_finds_workspace"] = True
    proof["index"] = {"before": before_index.get("index_generation_id"), "after": after_index["index_generation_id"], "search": found}

    session.tab("skills")
    page.get_by_text("Nouvelle compétence", exact=True).click()
    skill_id = f"skill.refonte.v2.{suffix}"
    fill_custom(page, "Nom de la compétence", skill_id)
    instructions = "Relire le document et citer les passages à vérifier."
    page.get_by_role("textbox", name="Consignes", exact=True).fill(instructions)
    page.get_by_role("button", name="Créer le brouillon", exact=True).click()
    card = page.locator("li.exploration-card").filter(has_text=skill_id)
    expect(card).to_be_visible()
    card.get_by_role("button", name="Voir les consignes et le contrat", exact=True).click()
    expect(card.get_by_text(instructions, exact=True)).to_be_visible()
    session.capture("skill-draft-real-preview")
    proof["criteria"]["skill_draft_created_and_document_retrieved"] = True
    proof["skill_id"] = skill_id

    session.tab("connectors")
    page.get_by_text("Ajouter un compte", exact=True).click()
    page.get_by_text("Options d’authentification", exact=True).click()
    scopes = page.get_by_role("combobox", name="Ajouter une autorisation connue", exact=True)
    scopes.evaluate("element => element.scrollIntoView({block: 'center'})")
    scopes.click()
    scopes.press("ArrowDown")
    page.get_by_role("option", name="Lire les fichiers Drive", exact=True).click()
    expect(page.get_by_role("list", name="Autorisations demandées").get_by_text("Lire les fichiers Drive", exact=True)).to_be_visible()
    assert not any(call.get("command") == "op_connect_account" for call in session.bridge.calls)
    session.capture("connector-permission-before-any-authorization")
    proof["criteria"]["declared_scope_selectable_without_starting_oauth"] = True

    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    (out / "result.json").write_text(json.dumps(proof, ensure_ascii=False, indent=2) + "\n")
    return proof


def exercise_git(session, out, socket, url):
    page = session.page
    root = f"{RUNTIME}/workspace-fixture"
    repo_id = "v2-workspace-repo"
    project = query(socket, "GetProject", PROJECT)
    payload = {key: project[key] for key in ["name", "description", "weight", "primary_root_path", "sources", "repositories", "settings_json"]}
    repositories = payload["repositories"]
    if not any(item["repo_id"] == repo_id for item in repositories):
        payload["repositories"] = [*repositories, {"repo_id": repo_id, "root_path": root, "default_branch": "main"}]
        receipt = submit(socket, "ReviseProject", PROJECT, project["revision"], payload, PROJECT)
        assert receipt["receipt"]["state"] in ["accepted", "completed"], receipt
    page.reload()
    session.wait_view()
    if page.locator(".app-shell").get_attribute("data-theme") != session.theme:
        page.get_by_test_id("theme-toggle").click()
    assert page.locator(".app-shell").get_attribute("data-theme") == session.theme
    session.tab("workspaces")
    page.locator("#space-panel-workspaces").get_by_role("button", name="Ajouter un espace de travail", exact=True).click()
    form = page.get_by_role("region", name="Ajouter un espace de travail", exact=True)
    fill_custom(page, "Chemin du dossier", root)
    form.get_by_role("button", name="Enregistrer cet espace", exact=True).click()
    expect(page.get_by_role("combobox", name="Espace de travail", exact=True)).to_have_value(Path(root).name)
    spaces = rows(query(socket, "ListWorkspaces", PROJECT, {"page_size": 200}), "items", "workspaces")
    workspace = next(item for item in spaces if item["root_path"] == root)
    assert workspace["repo_id"] == repo_id, workspace
    expect(page.get_by_role("combobox", name="Espace de travail", exact=True)).to_have_value("workspace-fixture")
    if form.is_visible():
        form.get_by_role("button", name="Fermer", exact=True).click()
    host = page.get_by_test_id("codemirror-diff-host")
    expect(host).to_be_visible()
    expect(host).to_contain_text("Modification suivie pour vérifier le diff depuis la GUI.")
    diff_calls = [call for call in session.bridge.calls if call.get("command") == "op_get_workspace_diff"]
    assert diff_calls, session.bridge.calls
    assert all(call["input"]["payload"]["repo_id"] == repo_id for call in diff_calls[-1:]), diff_calls[-1]
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth + 1"), "Le diff déborde horizontalement de la fenêtre"
    session.capture("workspace-real-git-diff-visible")
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    return {"criteria": {"public_repo_declaration": True, "public_workspace_adoption_repo_link": True, "topbar_exact_workspace": True, "codemirror_real_tracked_diff_visible": True}, "workspace": workspace, "diff_calls": diff_calls}


def exercise_published_role(session, out, socket, url):
    page = session.page
    session.tab("skills")
    card = page.locator("li.exploration-card").filter(has_text="role.qa-v2.agents.coordination").filter(has_text="Publié")
    expect(card).to_be_visible()
    card.get_by_role("button", name="Voir le rôle et ses autorisations", exact=True).click()
    card.get_by_role("button", name="Créer l’aperçu local", exact=True).click()
    preview = card.locator(".exploration-contract")
    expect(preview.get_by_role("heading", name="Autorisations demandées", exact=True)).to_be_visible()
    expect(preview.get_by_role("heading", name="Contrat de résultat", exact=True)).to_be_visible()
    expect(preview.get_by_role("heading", name="Consignes", exact=True)).to_be_visible()
    artifact_reads = [call for call in session.bridge.calls if call["command"] == "op_read_artifact"]
    assert artifact_reads
    session.capture("role-published-real-contract-permissions")
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    return {"fixture_dependency": "role.qa-v2.agents.coordination published by hierarchy public journey", "criteria": {"published_role_export_explicit": True, "exact_artifact_read": True, "readable_contract_permissions_and_instructions": True}, "artifact_reads": artifact_reads}


def exercise_connector(session, out, socket, url):
    page = session.page
    session.tab("connectors")
    page.get_by_text("Ajouter un compte", exact=True).click()
    page.get_by_text("Options d’authentification", exact=True).click()
    field = page.get_by_role("combobox", name="Ajouter une autorisation connue", exact=True)
    field.evaluate("element => element.scrollIntoView({block: 'center'})")
    field.click()
    field.press("ArrowDown")
    page.get_by_role("option", name="Lire les fichiers Drive", exact=True).click()
    expect(page.get_by_role("list", name="Autorisations demandées").get_by_text("Lire les fichiers Drive", exact=True)).to_be_visible()
    assert not any(call["command"] == "op_connect_account" for call in session.bridge.calls)
    session.capture("connector-permission-real-pointer-no-oauth")
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    return {"criteria": {"permission_selected_by_pointer": True, "no_oauth_started": True}, "authentication_journey_executed": False}


def exercise_knowledge_scope(session, out, socket, url):
    page = session.page
    spaces = rows(query(socket, "ListWorkspaces", PROJECT, {"page_size": 200}), "items", "workspaces")
    workspace = next(item for item in spaces if not item.get("repo_id") and item["status"] == "active")
    project = query(socket, "GetProject", PROJECT)
    assert project["repositories"]
    session.tab("workspaces")
    card = page.locator("li.exploration-card").filter(has=page.get_by_text(Path(workspace["root_path"]).name, exact=True))
    card.get_by_role("button", name="Utiliser cet espace", exact=True).click()
    expect(page.get_by_role("combobox", name="Espace de travail", exact=True)).to_have_value(Path(workspace["root_path"]).name)
    session.tab("knowledge")
    expect(page.get_by_text("Aucun dépôt Git dans la sélection actuelle.", exact=True)).to_be_visible()
    assert page.get_by_text("Aucun dépôt Git lié à ce projet.", exact=True).count() == 0
    session.capture("knowledge-scope-keeps-project-and-workspace-distinct")
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    return {"criteria": {"project_has_declared_repository": True, "selected_workspace_has_no_repository": True, "knowledge_describes_only_current_selection": True}, "workspace": workspace, "project_repositories": project["repositories"]}


def exercise_index(session, out, socket, url, project_id=PROJECT, workspace_id=None, expected_generation=None):
    """Rebuild and search an already adopted workspace, without creating data."""
    page = session.page
    out = Path(out)
    project_before = query(socket, "GetProject", project_id)
    spaces_before = rows(query(socket, "ListWorkspaces", project_id, {"page_size": 200}), "items", "workspaces")
    candidates = [item for item in spaces_before if item["status"] == "active"
                  and (item["workspace_id"] == workspace_id if workspace_id
                       else Path(item["root_path"]).name == "workspace-documents")]
    assert len(candidates) == 1, "Un espace existant exact doit être fourni, sans adoption implicite"
    workspace = query(socket, "GetWorkspace", project_id, {"workspace_id": candidates[0]["workspace_id"]})
    assert workspace["project_id"] == project_id and workspace["status"] == "active"
    needle = Path(workspace["root_path"]).name

    # Select through the same public UI controls as a user. No fixture projection.
    project_field = page.get_by_role("combobox", name="Projet actif", exact=True)
    project_field.fill(project_before["name"])
    project_field.press("ArrowDown")
    project_field.press("Enter")
    expect(project_field).to_have_value(project_before["name"])
    session.tab("workspaces")
    card = page.locator("li.exploration-card").filter(has=page.get_by_text(needle, exact=True))
    expect(card).to_be_visible()
    choose = card.get_by_role("button", name="Utiliser cet espace", exact=True)
    if choose.count():
        choose.click()
    expect(page.get_by_role("combobox", name="Espace de travail", exact=True)).to_have_value(needle)
    session.tab("knowledge")

    before_index = query(socket, "SearchKnowledge", project_id, {"query": needle})
    call_start = len(session.bridge.calls)
    receipt = None
    if expected_generation is None:
        build = page.locator(".knowledge-page").get_by_role("button", name=re.compile(r"^(Construire|Reconstruire) l’index$"))
        expect(build).to_be_visible()
        build.click()
        expect(page.get_by_test_id("knowledge-index-feedback")).to_contain_text(re.compile(r"Terminée", re.I))
    after_index = query(socket, "SearchKnowledge", project_id, {"query": needle})
    generation = after_index.get("index_generation_id")
    assert after_index["coverage_status"] == "complete" and after_index["freshness_status"] == "fresh"
    if expected_generation is None:
        assert generation and generation != before_index.get("index_generation_id")
        rebuild = [call for call in session.bridge.calls[call_start:] if call["command"] == "op_rebuild_index"]
        assert len(rebuild) == 1, "La preuve doit correspondre à un seul clic de reconstruction"
        rebuild_call = rebuild[0]
        assert rebuild_call["input"]["project_id"] == project_id
        assert rebuild_call["input"]["payload"]["scope"] == "project"
        receipt = rebuild_call["response"]["value"]
        assert rebuild_call["response"]["ok"] and receipt["state"] == "completed"
        assert receipt["result_ref"] == f"index-generation:{generation}"
        assert receipt["command_id"] == rebuild_call["input"]["command_id"]
    else:
        assert generation == before_index.get("index_generation_id") == expected_generation
        assert not any(call["command"] == "op_rebuild_index" for call in session.bridge.calls), "La relecture ne doit pas reconstruire"

    search_start = len(session.bridge.calls)
    fill_custom(page, "Rechercher dans la connaissance", needle)
    expect(page.locator(".knowledge-page .catalog-list strong").filter(has_text=workspace["root_path"]).first).to_be_visible()
    deadline = time.monotonic() + 10
    ui_search = None
    while time.monotonic() < deadline:
        ui_search = next((call for call in reversed(session.bridge.calls[search_start:])
                          if call["command"] == "op_search_knowledge"
                          and call["input"].get("project_id") == project_id
                          and call["input"].get("payload", {}).get("query") == needle
                          and call["response"].get("ok")), None)
        if ui_search:
            break
        page.wait_for_timeout(50)
    assert ui_search, "La recherche saisie dans Chromium doit atteindre le daemon"
    ui_result = ui_search["response"]["value"]["result"]
    assert ui_result["index_generation_id"] == generation
    for result in (after_index, ui_result):
        exact = [item for item in result["items"] if item["entry_id"] == workspace["workspace_id"]]
        assert len(exact) == 1 and exact[0]["title"] == workspace["root_path"]
        assert exact[0]["provenance"]["source_kind"] == "workspace"
        assert exact[0]["provenance"]["access_scope"] == f"project:{project_id}"

    assert query(socket, "GetProject", project_id) == project_before, "La reconstruction ne doit pas réviser le projet"
    assert query(socket, "GetWorkspace", project_id, {"workspace_id": workspace["workspace_id"]}) == workspace
    spaces_after = rows(query(socket, "ListWorkspaces", project_id, {"page_size": 200}), "items", "workspaces")
    assert spaces_after == spaces_before, "Aucun espace ne doit être créé ou modifié par ce parcours"
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    session.capture("knowledge-index-rebuilt-existing-workspace" if expected_generation is None else "knowledge-index-existing-generation-readback")
    proof = {"criteria": {"existing_project_and_workspace_selected": True,
              "ui_search_reaches_daemon_and_returns_exact_workspace": True,
              "project_and_workspaces_unchanged": True, "zero_js_and_console_errors": True},
             "project_id": project_id, "project_revision": project_before["revision"],
             "workspace": workspace, "search_text": needle,
             "generation_before": before_index.get("index_generation_id"), "generation_after": generation,
             "rebuild_executed": expected_generation is None,
             "rebuild_receipt": receipt, "api_search": after_index, "ui_search": ui_result}
    if expected_generation is None:
        proof["criteria"].update(single_ui_rebuild_completed=True, new_generation_observed_via_api=True)
    else:
        proof["criteria"]["persisted_generation_verified_without_rebuild"] = True
    (out / "index-proof.json").write_text(json.dumps(proof, ensure_ascii=False, indent=2) + "\n")
    return proof
