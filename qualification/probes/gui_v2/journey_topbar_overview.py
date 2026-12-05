#!/usr/bin/env python3
"""Exercise context switches and overview links against the production daemon."""
import json
import re
from pathlib import Path

from playwright.sync_api import expect
from browser_runtime import query


def rows(value, *keys):
    if isinstance(value, list):
        return value
    for key in keys:
        if isinstance(value.get(key), list):
            return value[key]
    return []


def choose(page, label, name):
    field = page.get_by_role("combobox", name=label, exact=True)
    page.evaluate("""() => {window.__contextClicks=0; if(!window.__contextClickListener){document.addEventListener('click',()=>window.__contextClicks++,true);window.__contextClickListener=true;}}""")
    field.locator("xpath=ancestor::*[contains(concat(' ',normalize-space(@class),' '),' smart-field ')][1]").get_by_role("button", name=re.compile("Afficher les choix")).click()
    page.get_by_role("listbox").wait_for(state="visible")
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    page.get_by_role("option", name=re.compile(r"^" + re.escape(name) + r"(?:$|\s)")).get_by_text(name, exact=True).click()
    clicks = page.evaluate("window.__contextClicks")
    assert clicks == 2, {"label":label,"choice":name,"clicks":clicks}
    expect(field).to_have_value(name)
    return clicks


def exercise(session, out, socket, url):
    page = session.page
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    projects = rows(query(socket, "ListProjects"), "projects", "items")
    assert len(projects) >= 2, "Two seeded projects are required for an actual context switch"
    alpha = next((p for p in projects if p.get("name") == "devseed-alpha"), projects[0])
    beta = next(p for p in projects if p["project_id"] != alpha["project_id"])
    session.tab("knowledge")
    choose(page, "Projet actif", beta["name"])
    expect(page.locator("#space-panel-knowledge")).to_be_visible()
    expect(page.get_by_role("combobox", name="Projet actif", exact=True)).to_have_value(beta["name"])
    session.capture("project-switched-same-view")
    choose(page, "Projet actif", alpha["name"])
    expect(page.locator("#space-panel-knowledge")).to_be_visible()

    spaces = rows(query(socket, "ListWorkspaces", alpha["project_id"], {"page_size": 200}), "items", "workspaces")
    assert len(spaces) >= 2, "Two real registered workspaces are required"
    with_repo = next((w for w in spaces if w.get("repo_id")), spaces[0])
    directory = next(w for w in spaces if w["workspace_id"] != with_repo["workspace_id"])
    selected_workspaces = [with_repo, directory]
    for index, workspace in enumerate(selected_workspaces):
        exact = query(socket, "GetWorkspace", alpha["project_id"], {"workspace_id":workspace["workspace_id"]})
        assert exact["root_path"] == workspace["root_path"]
        name = Path(workspace["root_path"]).name
        choose(page, "Espace de travail", name)
        expect(page.locator("#space-panel-knowledge")).to_be_visible()
        session.capture(f"workspace-{index+1}-switched-same-view")
    knowledge_calls = [{"command":c["command"],"input":c["input"]} for c in session.bridge.calls if c["command"] in ["op_search_knowledge","op_list_worktrees"]]
    assert any(c["command"] == "op_search_knowledge" and c["input"].get("project_id") == beta["project_id"] for c in knowledge_calls)
    assert any(c["command"] == "op_list_worktrees" and c["input"].get("project_id") == alpha["project_id"] and c["input"].get("payload",{}).get("repo_id") == with_repo.get("repo_id") for c in knowledge_calls)

    session.tab("chat")
    composer = page.get_by_role("textbox", name="Votre question", exact=True)
    expect(composer).to_be_visible()
    marker = "Brouillon de contexte TopBar — aucun envoi"
    composer.fill(marker)
    for workspace in selected_workspaces:
        choose(page, "Espace de travail", Path(workspace["root_path"]).name)
        expect(page.locator("#space-panel-chat")).to_be_visible()
        expect(composer).to_have_value(marker)
    choose(page, "Projet actif", beta["name"])
    expect(page.locator("#space-panel-chat")).to_be_visible()
    expect(composer).to_have_value("")
    choose(page, "Projet actif", alpha["name"])
    expect(composer).to_have_value(marker)
    session.capture("chat-project-draft-restored")
    composer.fill("")

    session.tab("overview")
    cards = page.get_by_test_id("overview-daemon-counters")
    expect(cards).to_be_visible()
    refresh = page.get_by_role("button", name=re.compile(r"^Actualiser"))
    assert refresh.count() == 1, "The overview has exactly one refresh control"
    expect(cards.get_by_role("button")).to_have_count(4)
    cards.get_by_role("button", name=re.compile(r"Voir projets")).click()
    expect(page.get_by_role("region", name="Tous les projets", exact=True)).to_be_visible()
    session.capture("projects-from-overview")
    cards.get_by_role("button", name=re.compile(r"Voir objectifs actifs")).click()
    expect(page.get_by_role("checkbox", name="Objectifs actifs uniquement", exact=True)).to_be_checked()
    cards.get_by_role("button", name=re.compile(r"Voir missions actives")).click()
    expect(page.locator("#space-panel-conversations")).to_be_visible()
    expect(page.get_by_role("checkbox", name="Missions actives uniquement", exact=True)).to_be_checked()
    session.capture("active-missions-from-overview")
    session.tab("overview")
    page.get_by_test_id("overview-daemon-counters").get_by_role("button", name=re.compile(r"Voir exécutions non terminées")).click()
    expect(page.locator("#space-panel-workflows")).to_be_visible()
    expect(page.get_by_role("checkbox", name=re.compile("non termin"))).to_be_checked()
    session.capture("active-runs-from-overview")

    # The hidden legacy destination stays reachable through the real command palette.
    page.keyboard.press("Control+k")
    palette = page.get_by_role("dialog", name="Palette de commandes OVPT Unleash")
    expect(palette).to_be_visible()
    palette.get_by_role("button", name="Automatisations", exact=True).click()
    expect(page.locator("#space-panel-automations")).to_be_visible()
    expect(page.get_by_role("button", name="Automatisations", exact=True)).to_have_attribute("aria-pressed", "true")
    assert page.locator("#space-tab-automations").count() == 0
    session.capture("automation-route-preserved")

    page.get_by_role("button", name="Ajouter un espace de travail", exact=True).click()
    expect(page.locator("#space-panel-workspaces")).to_be_visible()
    session.capture("create-workspace-from-context")
    result = {
        "status": "passed",
        "project_ids": [alpha["project_id"], beta["project_id"]],
        "workspace_ids": [w["workspace_id"] for w in selected_workspaces],
        "selection_clicks_each": 2,
        "knowledge_context_queries": knowledge_calls,
        "chat_draft_project_scoped_workspace_preserved": True,
        "chat_workspace_scope": "Composer remains project scoped; no workspace authorization or send invented",
        "project_and_workspace_keep_current_view": True,
        "kpi_destinations": ["projects", "active_goals", "active_missions", "non_terminal_runs"],
        "overview_refresh_controls": 1,
        "automation_palette_route": True,
        "pageerrors": session.errors,
        "console_errors": session.console_errors,
    }
    assert not session.errors
    assert not session.console_errors
    (out / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    return result
