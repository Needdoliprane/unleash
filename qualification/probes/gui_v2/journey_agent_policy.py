#!/usr/bin/env python3
"""Verify the exact role policy on a retained agent, using real read-only IPC."""

import uuid

from playwright.sync_api import expect

from browser_runtime import PROJECT, query
from journey_agents import reveal_agent
from journey_profiles_reports import choose_project


def exercise(session, socket, agent_id, project=PROJECT, before=False):
    agent_id = str(uuid.UUID(agent_id))
    project = str(uuid.UUID(project))
    subject = query(socket, "GetAgent", project, {"agent_id": agent_id})
    assert subject["agent_id"] == agent_id and subject["project_id"] == project, subject
    version_id = subject["role_version_id"]
    role = query(socket, "GetRoleVersion", project, {"registry_version_id": version_id})
    assert role["version_id"] == version_id and role["entry_kind"] == "role", role
    assert role["status"] in ("published", "deprecated"), role
    assert (role["scope_kind"], role["namespace"]) in (
        ("project", project),
        ("global", "global"),
    ), role
    reference = role.get("model_policy", {}).get("policy_ref")
    if not before:
        assert reference and reference["version"] > 0, role
    policy_text = f"{reference['id']} v{reference['version']}" if reference else None

    page = session.page
    choose_project(page, socket, project)
    session.tab("agents")
    reveal_agent(page, agent_id)
    card = page.locator(f'[data-agent-id="{agent_id}"]')
    inspector = page.get_by_test_id("hierarchy-inspector")
    if inspector.is_visible():
        inspector.get_by_role("button", name="Fermer le détail", exact=True).click()
    assert card.get_attribute("aria-pressed") == "false"

    def role_reads():
        return [
            call
            for call in session.bridge.calls
            if call["command"] == "op_get_role_version"
            and call["input"].get("project_id") == project
            and call["input"]["payload"].get("registry_version_id") == version_id
        ]

    if before:
        expect(card).not_to_contain_text("Politique modèle")
    else:
        label = f"Politique modèle · {policy_text}"
        expect(card.get_by_text(label, exact=True)).to_be_visible()
        expect(card).to_have_accessible_description(label)
    card.scroll_into_view_if_needed()
    session.capture_viewport("agent-card")
    before_open = len(role_reads())

    card.press("Enter")
    expect(inspector).to_be_visible()
    expect(inspector.get_by_text(version_id, exact=True)).to_be_visible()
    if before:
        expect(inspector.get_by_text("Politique modèle du rôle", exact=True)).to_have_count(0)
    else:
        expect(inspector.get_by_text("Politique modèle du rôle", exact=True)).to_be_visible()
        expect(inspector.get_by_text(policy_text, exact=True)).to_be_visible()
        assert role_reads(), "Le navigateur doit lire la version exacte du rôle"
        assert len(role_reads()) == before_open, "L’inspecteur peut partager la lecture de la carte"
        observed = role_reads()[-1]["response"]["value"]["result"]
        assert observed["version_id"] == version_id, observed
        assert observed["model_policy"] == role["model_policy"], observed

    geometry = page.evaluate(
        """(id) => {
          const card = document.querySelector(`[data-agent-id="${id}"]`);
          const inspector = document.querySelector('[data-testid="hierarchy-inspector"]');
          const documentRoot = document.documentElement;
          return {
            viewport: documentRoot.clientWidth, page: documentRoot.scrollWidth,
            card: card.clientWidth, card_content: card.scrollWidth,
            inspector: inspector.clientWidth, inspector_content: inspector.scrollWidth,
          };
        }""",
        agent_id,
    )
    assert geometry["page"] <= geometry["viewport"] + 1, geometry
    assert geometry["card_content"] <= geometry["card"] + 1, geometry
    assert geometry["inspector_content"] <= geometry["inspector"] + 1, geometry
    session.capture("agent-inspector")
    inspector.get_by_role("button", name="Fermer le détail", exact=True).press("Escape")
    expect(inspector).to_have_count(0)
    expect(card).to_be_focused()
    assert all("command_id" not in call["input"] for call in session.bridge.calls)
    assert not session.errors and not session.console_errors
    return {
        "status": "passed",
        "read_only": True,
        "baseline": before,
        "agent_id": agent_id,
        "agent_revision": subject["revision"],
        "role_version_id": version_id,
        "role_content_hash": role["content_hash"],
        "role_model_policy": role.get("model_policy"),
        "role_reads": len(role_reads()),
        "geometry": geometry,
    }
