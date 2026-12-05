#!/usr/bin/env python3
"""Verify that a genuine agent event brings its subject into the current graph."""

import argparse
import json
from pathlib import Path

from playwright.sync_api import expect

from browser_runtime import ARTIFACTS, PROJECT, query, runtime_evidence, submit
from journey_agents import reveal_agent
from journey_profiles_reports import choose_project


def prepare(socket, out, original, agent_id):
    source = json.loads(Path(original).read_text())
    witnessed = next(row["observed"] for row in source["resources"] if row["agent_id"] == agent_id)
    assert source["status"] == "passed" and witnessed["project_id"] == PROJECT
    before = query(socket, "GetAgent", PROJECT, {"agent_id": agent_id})
    assert before["agent_id"] == agent_id and before["project_id"] == PROJECT
    assert before["role_version_id"] == witnessed["role_version_id"]
    assert before["governance"]["status"] == "active" and before["state"] == "dormant", before
    assert not query(socket, "ListInvocations", PROJECT, {"agent_id": agent_id, "page_size": 1})["items"]
    out.mkdir(parents=True, exist_ok=False)
    evidence = {"subject": before, "source": str(original), "commands": [], "runtime": runtime_evidence(socket)}

    def store():
        (out / "preparation.json").write_text(json.dumps(evidence, ensure_ascii=False, indent=2) + "\n")

    def change(operation, subject, expected):
        authority = subject["governance"]
        assert authority["scope_kind"] == "project" and authority["scope_id"] == PROJECT
        payload = {
            "subject_kind": "agent", "subject_id": agent_id,
            "scope_kind": "project", "scope_id": PROJECT,
            "reason": "Qualification V2 de la frise sur un agent QA",
        }
        entry = {"operation": operation, "expected_revision": authority["revision"], "payload": payload}
        evidence["commands"].append(entry)
        store()
        entry["response"] = submit(socket, operation, agent_id, authority["revision"], payload, PROJECT)
        store()
        receipt = entry["response"]["receipt"]
        assert receipt["state"] == "completed", receipt
        observed = query(socket, "GetAgent", PROJECT, {"agent_id": agent_id})
        entry["observed"] = observed
        store()
        assert observed["agent_id"] == agent_id and observed["governance"]["status"] == expected
        assert observed["governance"]["guard_propagation_state"] == "local_only"
        assert observed["governance"]["revision"] > authority["revision"]
        return receipt, observed

    _, suspended = change("SuspendSubject", before, "suspended")
    resume_receipt, restored = change("ResumeSubject", suspended, "active")
    assert restored["role_version_id"] == before["role_version_id"]
    events = query(socket, "GetActivitySnapshot", PROJECT, {"limit": 6})["recent_events"]
    event = next(
        row for row in events
        if row["event_type"] == "SubjectResumed" and row["command_id"] == resume_receipt["command_id"]
    )
    assert event["payload"]["subject_kind"] == "agent" and event["payload"]["subject_id"] == agent_id
    evidence["event"] = event
    evidence["status"] = "passed"
    store()


def exercise(session, socket, preparation, before=False):
    setup = json.loads(Path(preparation).read_text())
    assert setup["status"] == "passed"
    agent_id, project = setup["subject"]["agent_id"], setup["subject"]["project_id"]
    event = setup["event"]
    restored = setup["commands"][-1]["observed"]
    assert restored["governance"]["status"] == "active"
    agent_before = query(socket, "GetAgent", project, {"agent_id": agent_id})
    assert agent_before == restored, (restored, agent_before)
    snapshot = query(socket, "GetActivitySnapshot", project, {"limit": 6})
    observed_event = next((row for row in snapshot["recent_events"] if row["event_id"] == event["event_id"]), None)
    assert observed_event == event, event["event_id"]
    page = session.page
    choose_project(page, socket, project)
    session.tab("agents")
    graph = page.get_by_test_id("agent-hierarchy-graph")
    other = graph.locator(f'[data-agent-level="N+2"]:not([data-agent-id="{agent_id}"])').first
    expect(other).to_be_visible()
    focused_id = other.get_attribute("data-agent-id")
    reveal_agent(page, focused_id)
    inspector = page.get_by_test_id("hierarchy-inspector")
    if inspector.is_visible():
        inspector.get_by_role("button", name="Fermer le détail", exact=True).click()
    chooser = page.get_by_role("combobox", name="Rechercher un agent", exact=True)
    filter_text = chooser.input_value()
    node = graph.locator(f'[data-agent-id="{agent_id}"]')
    expect(node).to_have_count(0)
    timeline_event = page.locator(f'[data-event-id="{event["event_id"]}"]')
    expect(timeline_event).to_contain_text("Accès rétabli")
    session.capture("before-event-click")
    timeline_event.click()
    expect(timeline_event).to_have_attribute("aria-pressed", "true")
    expect(inspector).to_be_visible()
    if before:
        expect(node).to_have_count(0)
    else:
        expect(node).to_be_visible()
        expect(node).to_have_attribute("aria-pressed", "true")
        expect(inspector.get_by_text("Agent lié", exact=False)).to_be_visible()
    expect(chooser).to_have_value(filter_text)
    session.capture("event-selected")
    inspector.get_by_role("button", name="Fermer le détail", exact=True).press("Escape")
    expect(timeline_event).to_be_focused()
    expect(node).to_have_count(0)
    expect(chooser).to_have_value(filter_text)
    assert all("command_id" not in call["input"] for call in session.bridge.calls)
    agent_after = query(socket, "GetAgent", project, {"agent_id": agent_id})
    assert agent_after == agent_before, (agent_before, agent_after)
    return {
        "status": "passed", "baseline": before, "subject": agent_id, "event_id": event["event_id"],
        "event_sequence": event["sequence"], "focused_agent": focused_id, "graph_filter": filter_text,
        "agent_visible_on_event_click": not before, "focus_restored": True,
        "agent_state": agent_after["state"], "governance": agent_after["governance"],
        "role_version_id": agent_after["role_version_id"], "project_id": project,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", required=True)
    parser.add_argument("--original", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--agent-id", required=True)
    args = parser.parse_args()
    assert args.out.resolve().is_relative_to(ARTIFACTS)
    prepare(args.socket, args.out, args.original, args.agent_id)
