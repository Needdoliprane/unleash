#!/usr/bin/env python3
"""Regression: effective text scale and finalized configurations on the real daemon."""

import json
import re
from pathlib import Path
from playwright.sync_api import expect
from browser_measure import measure


def exercise(session, out, socket, url):
    del socket, url
    out = Path(out)
    session.tab("overview")
    p = session.page
    reading = p.evaluate(
        """() => ({rootFont:parseFloat(getComputedStyle(document.documentElement).fontSize),resume:[...document.querySelectorAll('.overview-resume-row')].map(e=>({font:parseFloat(getComputedStyle(e).fontSize),text:e.innerText})),review:document.querySelector('[aria-label="Tâches et approbations en attente"]')?.innerText})"""
    )
    assert reading["resume"], "Real daemon must contain work to resume"
    assert all(r["font"] >= reading["rootFont"] for r in reading["resume"]), reading
    pending = p.get_by_role(
        "region", name="Tâches et approbations en attente", exact=True
    )
    assert "applied" not in pending.inner_text()
    activity_labels = p.locator(".hierarchy-event strong").all_text_contents()
    assert "Événement du projet" not in activity_labels, activity_labels
    session.capture("overview")
    summary = p.locator("summary").filter(has_text="Configurations appliquées")
    if summary.count():
        summary.click()
        expect(
            p.get_by_role("button", name="Consulter", exact=True).first
        ).to_be_visible()
        assert p.get_by_role("button", name="Consulter", exact=True).count() > 0
        session.capture("applied-configurations")
    geometry = measure(p)
    assert not geometry["overflow"], geometry["overflow"]
    assert not geometry["contrastFailures"], geometry["contrastFailures"]
    assert not session.errors and not session.console_errors
    result = {
        "status": "passed",
        "reading": reading,
        "activity_labels": activity_labels,
        "geometry": geometry,
        "pageerrors": session.errors,
        "console_errors": session.console_errors,
    }
    (out / "dashboard-review.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n"
    )
    return result



def _team_activity_metrics(page):
    return page.evaluate(
        """() => {
            const heading = [...document.querySelectorAll('h4')]
                .find(el => el.textContent.trim() === 'Activité récente');
            const team = document.querySelector('[data-testid="overview-organization"]');
            const nodes = [...document.querySelectorAll('[data-agent-id]')];
            return {
                viewportWidth: innerWidth, viewportHeight: innerHeight,
                rootFont: parseFloat(getComputedStyle(document.documentElement).fontSize),
                pageHeight: Math.max(document.documentElement.scrollHeight, document.body.scrollHeight),
                activityY: heading ? heading.getBoundingClientRect().top + scrollY : null,
                organizationPresent: !!team, organizationOpen: team ? team.open : null,
                visibleAgentIds: nodes.filter(el => el.checkVisibility())
                    .map(el => el.dataset.agentId),
                summaryText: team?.querySelector(':scope > summary')?.innerText ?? null,
            };
        }"""
    )


def exercise_team_activity(
    session, out, socket, url, project=None, enforce=True, baseline=None,
    inspect_agents_page=True,
):
    """Optional V2-38 read-only path. enforce=False records the C5 baseline.

    This is distinct from exercise: it never weakens the existing dashboard test.
    A zero-agent case runs only when the chosen real project actually has none.
    No creation, run, model, approval or other business command is clicked.
    """
    from browser_runtime import PROJECT, query
    from journey_profiles_reports import choose_project

    del url
    out = Path(out)
    project = project or PROJECT
    page = session.page
    choose_project(page, socket, project)
    session.tab("overview")
    page.get_by_role("heading", name="Vue d’ensemble", exact=True).wait_for()
    public = query(socket, "ListAgents", project, {"page_size": 100})
    public_items = public["items"]
    public_ids = sorted(item["agent_id"] for item in public_items)
    public_projection = {
        "project_id": project, "ids": public_ids,
        "loaded_count": len(public_ids), "next_cursor": public.get("next_cursor"),
    }
    team = page.get_by_test_id("overview-organization")
    if public_ids:
        if enforce:
            expect(team).to_have_count(1)
        else:
            page.locator("[data-agent-id]").first.wait_for(state="visible")
    else:
        expect(page.get_by_role("button", name="Ajouter un agent", exact=True)).to_be_visible()
        expect(team).to_have_count(0)

    timeline = page.get_by_role("region", name="Activité récente", exact=True)
    expect(timeline).to_be_visible()
    expect(page.get_by_test_id("overview-daemon-counters").locator(":scope > div")).to_have_count(4)
    initial = _team_activity_metrics(page)
    session.capture("overview-team-initial")
    keyboard = {"status": "not_run", "reason": "baseline or real empty project"}
    opened = None
    if enforce and public_ids:
        assert not initial["organizationOpen"], initial
        assert not initial["visibleAgentIds"], initial
        summary = team.locator(":scope > summary")
        level_labels = {"n_plus2": "N+2", "n_plus1": "N+1", "n": "N"}
        public_levels = [level_labels[item["level"]] for item in public_items]
        level_counts = {level: public_levels.count(level) for level in ("N+2", "N+1", "N")}
        agent_noun = "agent chargé" if len(public_ids) == 1 else "agents chargés"
        expected_summary = (f"{len(public_ids)} {agent_noun} · N+2 : {level_counts['N+2']} · "
                            f"N+1 : {level_counts['N+1']} · N : {level_counts['N']}")
        summary_text = " ".join(summary.inner_text().split())
        assert summary_text == expected_summary, (summary_text, expected_summary)
        expect(summary).to_have_accessible_name(summary_text)
        # Enter native summary through the actual Tab order, then one action per toggle.
        summary.focus()
        summary.press("Shift+Tab")
        page.keyboard.press("Tab")
        expect(summary).to_be_focused()
        summary.press("Enter")
        expect(team).to_have_attribute("open", "")
        expect(summary).to_be_focused()
        expect(team.locator("[data-agent-id]").first).to_be_visible()
        opened = _team_activity_metrics(page)
        session.capture("overview-team-open")
        # Select a real visible node with the keyboard, then hide its trigger.
        node = team.locator("[data-agent-id]").first
        node_id = node.get_attribute("data-agent-id")
        node.focus()
        node.press("Enter")
        inspector = page.get_by_test_id("hierarchy-inspector")
        expect(inspector).to_be_visible()
        summary.focus()
        summary.press("Enter")
        expect(team).not_to_have_attribute("open", "")
        expect(summary).to_be_focused()
        expect(node).to_be_hidden()
        close = inspector.get_by_role("button", name="Fermer le détail", exact=True)
        close.focus()
        close.press("Enter")
        expect(inspector).to_have_count(0)
        expect(summary).to_be_focused()
        closed = _team_activity_metrics(page)
        assert not closed["visibleAgentIds"], closed
        assert closed["activityY"] < opened["activityY"], (closed, opened)
        keyboard = {"status": "passed", "open_keys": ["Enter"], "close_keys": ["Enter"],
                    "tab_entry": True, "focus_retained": True, "closed": closed,
                    "inspected_agent_id": node_id, "hidden_node_after_fold": True,
                    "inspector_close_keys": ["Enter"], "focus_restored_to_summary": True,
                    "accessible_summary": summary_text}
        session.capture("overview-team-closed")

    labels = timeline.locator(".hierarchy-event strong").all_text_contents()
    activity = {"loaded_labels": labels, "status": "no_loaded_event"}
    if labels:
        first = timeline.locator(".hierarchy-event").first
        first.scroll_into_view_if_needed()
        expect(first).to_be_in_viewport()
        assert first.inner_text().strip(), "Recent event has no readable label"
        activity.update({"status": "visible", "first_text": first.inner_text(),
                         "first_box": first.bounding_box()})
        session.capture("overview-activity-viewport")
    geometry = measure(page)
    assert not geometry["overflow"], geometry["overflow"]
    comparison = None
    if baseline:
        previous = json.loads(Path(baseline).read_text())
        previous = previous.get("observation", previous)
        assert previous["public_agents"] == public_projection, "Agent fixture differs from baseline"
        before = previous["initial"]
        for key in ("viewportWidth", "viewportHeight", "rootFont"):
            assert before[key] == initial[key], (key, before[key], initial[key])
        comparison = {"page_height_delta": initial["pageHeight"] - before["pageHeight"],
                      "activity_y_delta": initial["activityY"] - before["activityY"]}
        if enforce and public_ids and not before["organizationPresent"]:
            assert comparison["page_height_delta"] < 0, comparison
            assert comparison["activity_y_delta"] < 0, comparison

    agents_page = {"status": "not_run"}
    if inspect_agents_page:
        session.tab("agents")
        page.get_by_role("heading", name="Agents", exact=True).wait_for()
        expect(page.get_by_test_id("overview-organization")).to_have_count(0)
        if public_ids:
            expect(page.locator("[data-agent-id]").first).to_be_visible()
            agents_page = {"status": "visible", "visible_node_count": page.locator("[data-agent-id]").count()}
        else:
            empty = page.locator(".hierarchy-empty-organization")
            expect(empty).to_be_visible()
            for level in ("N+2", "N+1", "N"):
                expect(empty.get_by_role("button", name=f"Ajouter un agent · {level}", exact=True)).to_be_visible()
            agents_page = {"status": "empty_three_level_ctas_visible", "clicked": False}
        session.capture("agents-full-page")

    # Exercise existing read-only destinations in this same context, without extra captures.
    destinations = []
    session.tab("overview")
    page.get_by_role("button", name=re.compile(r"^Voir projets ·")).click()
    expect(page.get_by_role("region", name="Tous les projets", exact=True)).to_be_visible()
    destinations.append({"kpi": "projects", "region": "Tous les projets", "visible": True})
    page.get_by_role("button", name=re.compile(r"^Voir objectifs actifs ·")).click()
    expect(page.get_by_role("checkbox", name="Objectifs actifs uniquement", exact=True)).to_be_checked()
    destinations.append({"kpi": "active_goals", "active_filter_checked": True})
    page.get_by_role("button", name=re.compile(r"^Voir missions actives ·")).click()
    expect(page.locator("#space-panel-conversations")).to_be_visible()
    session.wait_view()
    expect(page.get_by_role("checkbox", name="Missions actives uniquement", exact=True)).to_be_checked()
    destinations.append({"kpi": "active_missions", "panel": "conversations", "active_filter_checked": True})
    session.tab("overview")
    page.get_by_role("button", name=re.compile(r"^Voir exécutions non terminées ·")).click()
    expect(page.locator("#space-panel-workflows")).to_be_visible()
    session.wait_view()
    expect(page.get_by_role("checkbox", name="Exécutions non terminées", exact=True)).to_be_checked()
    destinations.append({"kpi": "unfinished_runs", "panel": "workflows", "active_filter_checked": True})
    session.tab("overview")
    timeline = page.get_by_role("region", name="Activité récente", exact=True)
    links = timeline.get_by_role("button", name=re.compile(r"^Ouvrir l’élément ·"))
    related_navigation = {"available_count": links.count(), "status": "not_available"}
    if links.count():
        link = links.first
        label = link.get_attribute("aria-label")
        # Navigation actions are siblings of the event inspector button.
        event_id = link.locator("xpath=..").locator(".hierarchy-event").get_attribute("data-event-id")
        link.click()
        session.wait_view()
        page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
        panels = page.locator('[id^="space-panel-"]').evaluate_all(
            "elements => elements.filter(el => el.checkVisibility()).map(el => el.id)"
        )
        assert panels, "Related-event navigation has no visible destination panel"
        related_navigation.update({"status": "opened", "label": label,
                                   "event_id": event_id, "destination_panels": panels})

    # GUI command envelopes carry command_id; query/subscription calls do not.
    commands = [call for call in session.bridge.calls if "command_id" in call.get("input", {})]
    assert not commands, commands
    assert not session.errors and not session.console_errors
    result = {"status": "passed", "mode": "enforced" if enforce else "baseline_observation",
              "public_agents": public_projection, "initial": initial, "opened": opened,
              "keyboard": keyboard, "activity": activity, "geometry": geometry,
              "comparison": comparison, "agents_page": agents_page,
              "destinations": destinations, "related_navigation": related_navigation,
              "business_commands": commands, "pageerrors": session.errors,
              "console_errors": session.console_errors,
              "limits": ["Counts describe the real loaded public page, not an invented total.",
                         "No zero-agent scenario is claimed for a populated selected project.",
                         "Event-triggered graph expansion is outside this keyboard-summary path."]}
    (out / "dashboard-team-review.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    return result
