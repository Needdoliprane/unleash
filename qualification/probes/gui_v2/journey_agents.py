#!/usr/bin/env python3
"""Exercise the Agents UI through the real GUI bridge and daemon.

The preparation manifest records resources created with public operations by the
runtime owner. Every creation below is submitted from Chromium.
"""
import argparse
import json
from pathlib import Path
import time
import re
import uuid
from playwright.sync_api import expect

from browser_runtime import CONFIG, ARTIFACTS, BrowserSession, PROJECT, query, serve, submit

SETUP = Path(CONFIG.get("agents_setup", ARTIFACTS / "agents-role-preparation.json"))


def choose(page, label, reference):
    field = page.get_by_role("combobox", name=label, exact=True)
    field.fill(reference)
    field.press("ArrowDown")
    page.get_by_role("option").first.click()


def reveal_agent(page, agent_id):
    """Reveal the exact ID in a bounded graph and put keyboard focus on its node."""
    field = page.get_by_role("combobox", name="Rechercher un agent", exact=True)
    if field.count():
        field.fill(agent_id)
        field.press("ArrowDown")
        page.locator(f'[role="option"][data-key="{agent_id}"]').click()
    node = page.locator(f'[data-agent-id="{agent_id}"]')
    expect(node).to_be_visible()
    node.focus()
    expect(node).to_be_focused()


def exercise(session, out, socket, url):
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    if not SETUP.is_file():
        raise RuntimeError(f"Public-operation Agents preparation is missing: {SETUP}")
    setup = json.loads(SETUP.read_text())
    project = setup.get("project_id", PROJECT)
    page = session.page
    session.tab("agents")
    page.get_by_role("heading",name="Agents",exact=True).wait_for()
    page.locator(".hierarchy-empty-organization, .hierarchy-node").first.wait_for()
    session.capture("agents-before")
    created = []
    results = []
    parent = None
    owner = None
    progress_path = out / "agents-progress.json"
    progress = json.loads(progress_path.read_text()) if progress_path.exists() else []
    previous_path = out / "exchanges.json"
    previous_calls = json.loads(previous_path.read_text()).get("calls", []) if previous_path.exists() else []
    for call in previous_calls:
        if call["command"].endswith("create_agent") and call.get("response", {}).get("ok") and not any(item["input"]["aggregate_id"] == call["input"]["aggregate_id"] for item in progress):
            progress.append(call)
    progress_path.write_text(json.dumps(progress, ensure_ascii=False, indent=2))
    mission_setup_path = out / "mission-preparation.json"
    if mission_setup_path.exists():
        mission_setup = json.loads(mission_setup_path.read_text())
    else:
        current_project = next(item for item in query(socket,"ListProjects",None,{}) if item["project_id"] == project)
        mission_id = str(uuid.uuid4())
        payload = {"completion_policy":"human","state":"active","scopes":{"implementation":{"kind":"project","revision":current_project["revision"]}}}
        receipt = submit(socket,"AssignMission",mission_id,0,payload,project)
        mission_setup = {"project_id":project,"project_revision":current_project["revision"],"mission_id":mission_id,"payload":payload,"response":receipt}
        mission_setup_path.write_text(json.dumps(mission_setup,ensure_ascii=False,indent=2))
    mission = query(socket,"GetMission",project,{"mission_id":mission_setup["mission_id"]})
    missions = query(socket,"ListMissions",project,{"page_size":100})["items"]
    mission_events = query(socket,"SearchEvents",project,{"aggregate_id":mission["mission_id"],"page_size":100})["items"]
    retained_scope = next(event["payload"]["scope_ref"] for event in mission_events if event["event_type"]=="MissionAssigned" and "scope_ref" in event["payload"])
    for level in ("N+2", "N+1", "N"):
        recovered = next((call for call in progress if call["input"]["payload"]["level"] == level), None)
        if recovered:
            agent_id = recovered["input"]["aggregate_id"]
            actual = query(socket, "GetAgent", project, {"agent_id":agent_id})
            assert actual.get("organization_parent_id") == parent, actual
            assert actual.get("role_version_id") == setup["roles"][level]["version_id"], actual
            reveal_agent(page, agent_id)
            expect(page.locator(f'[data-agent-id="{agent_id}"]')).to_have_attribute("data-agent-level", level)
            created.append(agent_id)
            results.append({"level":level,"agent_id":agent_id,"parent_agent_id":parent,"command":recovered,"observed":actual,"recovered_browser_receipt":True})
            parent = agent_id
            owner = owner or agent_id
            continue
        button = page.get_by_role("button", name="Ajouter un agent", exact=True)
        if button.is_visible():
            button.click()
        if page.get_by_role("combobox", name="Mission", exact=True).count():
            choose(page, "Mission", mission["mission_id"])
        page.get_by_role("button", name="Déléguer un mandat", exact=True).click()
        form = page.get_by_role("form", name="Déléguer une mission à un agent")
        form.locator("select").select_option(level)
        if parent:
            choose(page, "Agent de rattachement", parent)
            choose(page, "Responsable du mandat", owner)
        choose(page, "Rôle publié", setup["roles"][level]["version_id"])
        form.get_by_label("Résultat attendu", exact=True).fill(f"Vérifier le parcours Agents {level}")
        if parent:
            form.get_by_role("combobox", name="Périmètre autorisé", exact=True).fill(retained_scope)
        before = len(session.bridge.calls)
        form.get_by_role("button", name=f"Créer l’agent de niveau {level}", exact=True).click()
        page.get_by_test_id("agents-command-feedback").get_by_text(re.compile("Action (acceptée|terminée)"), exact=True).wait_for()
        commands = [call for call in session.bridge.calls[before:] if call["command"].endswith("create_agent")]
        assert len(commands) == 1, commands
        call = commands[0]
        assert call["response"]["ok"], call
        progress.append(call)
        progress_path.write_text(json.dumps(progress, ensure_ascii=False, indent=2))
        agent_id = call["input"]["aggregate_id"]
        actual = query(socket, "GetAgent", project, {"agent_id":agent_id})
        assert actual["agent_id"] == agent_id, actual
        assert actual.get("organization_parent_id") == parent, actual
        assert actual.get("role_version_id") == setup["roles"][level]["version_id"], actual
        node = page.locator(f'[data-agent-id="{agent_id}"]')
        reveal_agent(page, agent_id)
        node.wait_for(state="visible")
        assert node.get_attribute("data-agent-level") == level
        created.append(agent_id)
        results.append({"level":level, "agent_id":agent_id, "parent_agent_id":parent,
                        "command":call, "observed":actual})
        parent = agent_id
        owner = owner or agent_id

    # A node marks the events referring to it, and an event marks every related node.
    node = page.locator(f'[data-agent-id="{created[-1]}"]')
    node.click()
    inspector = page.get_by_test_id("hierarchy-inspector")
    inspector.wait_for(state="visible")
    related = page.locator('.hierarchy-event[data-related="true"]')
    assert related.count() > 0, "No real AgentCreated event linked to selected agent"
    event_id = related.first.get_attribute("data-event-id")
    related.first.click()
    assert node.get_attribute("aria-pressed") == "true"
    page.get_by_role("button", name="Fermer le détail", exact=True).click()
    assert page.locator(f'[data-event-id="{event_id}"]').evaluate("(el) => el === document.activeElement")
    node.focus()
    node.press("Home")
    assert page.locator("[data-agent-id]").first.evaluate("(el) => el === document.activeElement")
    page.locator("[data-agent-id]").first.press("End")
    assert page.locator("[data-agent-id]").last.evaluate("(el) => el === document.activeElement")
    session.capture("agents-connected-three-levels")
    node.click()
    access=page.get_by_role("region",name="Accès de cet agent",exact=True)
    access.wait_for(state="visible")
    access.get_by_role("textbox",name="Motif de la modification d’accès",exact=True).fill("Vérification V2 de la suspension réversible")
    access.get_by_role("button",name="Suspendre cet agent",exact=True).click()
    access.get_by_text("Suspendu · Ce projet",exact=True).wait_for()
    suspended=query(socket,"GetAgent",project,{"agent_id":created[-1]})
    assert suspended["governance"]["status"]=="suspended",suspended
    expect(node).to_have_attribute("data-state", "suspended")
    access.get_by_role("button",name="Reprendre cet agent",exact=True).click()
    access.get_by_text("Actif · Ce projet",exact=True).wait_for()
    resumed=query(socket,"GetAgent",project,{"agent_id":created[-1]})
    assert resumed["governance"]["status"]=="active",resumed
    assert resumed["governance"]["revision"]>suspended["governance"]["revision"]
    session.capture("agents-access-resumed")
    access.get_by_role("textbox",name="Motif de la modification d’accès",exact=True).fill("Fin de vie de l’agent synthétique QA V2")
    access.get_by_text("Révoquer l’accès de cet agent",exact=True).click()
    access.get_by_role("button",name="Confirmer la révocation de cet agent",exact=True).click()
    access.get_by_text("Révoqué · Ce projet",exact=True).wait_for()
    revoked=query(socket,"GetAgent",project,{"agent_id":created[-1]})
    assert revoked["governance"]["status"]=="revoked",revoked
    expect(node).to_have_attribute("data-state", "revoked")
    session.capture("agents-access-revoked")

    assert not session.errors, session.errors
    receipt = {"status":"passed", "resources":results, "governance":{"suspended":suspended,"resumed":resumed,"revoked":revoked},
               "criteria":{"three_level_creation":"satisfied",
                           "bidirectional_event_selection":"satisfied",
                           "keyboard_bounds_and_focus_restore":"satisfied",
                           "suspend_resume_revoke_exact_subject_revision":"satisfied"},
               "pageerrors":session.errors, "console_errors":session.console_errors}
    (out/"agents-result.json").write_text(json.dumps(receipt, ensure_ascii=False, indent=2)+"\n")
    return receipt


def exercise_layout(session, socket, resources, project=PROJECT):
    """Read the retained hierarchy after the mutating journey has revoked its worker."""
    from journey_profiles_reports import choose_project
    prepared = json.loads(Path(resources).read_text())["resources"]
    worker = next(item["agent_id"] for item in prepared if item["level"] == "N")
    page = session.page
    choose_project(page, socket, project)
    session.tab("agents")
    expect(page.locator("[data-agent-id]")).to_have_count(3)
    session.capture("agents-three-levels")
    page.locator(f'[data-agent-id="{worker}"]').click()
    expect(page.get_by_test_id("hierarchy-inspector")).to_be_visible()
    expect(page.get_by_role("region", name="Accès de cet agent", exact=True)).to_be_visible()
    measure = page.evaluate("""() => ({
      viewport: innerWidth, document: document.documentElement.scrollWidth,
      nodes: [...document.querySelectorAll('.hierarchy-node')].map(el => ({
        id: el.dataset.agentId, width: el.clientWidth, contentWidth: el.scrollWidth,
        height: el.clientHeight, contentHeight: el.scrollHeight
      }))
    })""")
    assert measure["document"] <= measure["viewport"] + 1, measure
    assert all(node["contentWidth"] <= node["width"] + 1 and node["contentHeight"] <= node["height"] + 1 for node in measure["nodes"]), measure
    assert not session.errors, session.errors
    session.capture("agents-inspector")
    assert not session.console_errors, session.console_errors
    return {"status":"passed","read_only":True,"measure":measure,
            "pageerrors":session.errors,"console_errors":session.console_errors}
