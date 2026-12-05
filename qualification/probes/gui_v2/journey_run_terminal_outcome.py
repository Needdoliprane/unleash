"""Verify a failed final condition after a successful, timed workflow step."""

from datetime import datetime, timedelta
import json
from pathlib import Path

from playwright.sync_api import expect

from browser_runtime import PROJECT, query
from journey_draft_csv import wait_command
from journey_run import prepare
from journey_workflow_continuous import graph_node, run_detail, select_alpha


def read_step_timing(socket, run, step):
    worker, = [worker for worker in run["replay_workers"] if worker["step_id"] == step["step_id"]]
    assert worker["state"] == "ended", worker
    entries = query(socket, "SearchEvents", PROJECT, {
        "aggregate_id": worker["replay_worker_id"], "page_size": 20,
    })["items"]
    matched = []
    for event_type in ("ReplayWorkerStarted", "ReplayWorkerEnded"):
        event, = [event for event in entries
                  if event["event_type"] == event_type and event["payload"]["fence"] == worker["fence"]]
        assert event["project_id"] == PROJECT and event["aggregate_id"] == worker["replay_worker_id"], event
        assert event["payload"]["run_id"] == run["run_id"] and event["payload"]["step_id"] == step["step_id"], event
        matched.append(event)
    started, ended = matched
    assert started["stream_id"] == ended["stream_id"] and started["sequence"] < ended["sequence"]
    assert ended["aggregate_revision"] == worker["revision"], ended
    elapsed = datetime.fromisoformat(ended["occurred_at"]) - datetime.fromisoformat(started["occurred_at"])
    duration_ms = elapsed // timedelta(milliseconds=1)
    assert type(step["duration_ms"]) is int and step["duration_ms"] == duration_ms >= 0, step
    return {"started": started, "ended": ended, "duration_ms": duration_ms}


def exercise(session, out, socket):
    """Run one local action and read the step and terminal event through the daemon."""
    witness = Path(out) / "run-terminal-outcome.json"
    proof = {"status": "running", "commands": []}

    def persist():
        temporary = witness.with_suffix(".json.tmp")
        temporary.write_text(json.dumps(proof, ensure_ascii=False, indent=2) + "\n")
        temporary.replace(witness)

    def record_command(operation, aggregate_id, receipt):
        command = {"operation": operation, "aggregate_id": aggregate_id}
        if receipt is None:
            proof["pending"] = command
        else:
            proof["commands"].append({**command, "receipt": receipt})
            proof.pop("pending")
        persist()

    # Reserve the evidence file before the first command and retain pending identities.
    with witness.open("x") as initial:
        json.dump(proof, initial)

    try:
        run_id, document, _ = prepare(
            socket, count=1, expected_result="failed", record_command=record_command,
            selection_reason="Qualification V2 de la condition finale",
        )
        proof["run_id"] = run_id
        proof["definition"] = document
        assert document["model_policy"] == "forbidden"
        published = query(socket, "GetWorkflowVersion", PROJECT, {
            "workflow_id": document["workflow_id"], "version": document["version"],
        })
        prepared = query(socket, "GetRun", PROJECT, {"run_id": run_id})
        proof["prepared"] = prepared
        persist()
        assert prepared["state"] == "prepared", prepared
        assert prepared["workflow_version_id"] == published["workflow_version_id"], prepared
        assert prepared["definition_hash"] == published["content_hash"], prepared

        page = session.page
        select_alpha(session)
        page.get_by_role("button", name="Exécutions", exact=True).click()
        page.get_by_text("Ouvrir par identifiant", exact=True).click()
        page.get_by_role("textbox", name="Identifiant du run", exact=True).fill(run_id)
        page.get_by_role("button", name="Consulter le run", exact=True).click()
        detail = run_detail(page)
        status = detail.get_by_test_id("workflow-run-state")
        expect(status).to_have_text("Préparé")
        graph = detail.locator(".workflow-graph")
        root = graph_node(graph, "/body")
        expect(root).to_be_visible()
        assert root.get_attribute("data-state") is None
        session.capture_viewport("run-before-final-condition")

        record_command("StartRun", run_id, None)
        boundary = len(session.bridge.calls)
        detail.get_by_role("button", name="Démarrer le run", exact=True).click()
        start = wait_command(session, "start_run", boundary)
        receipt = start["response"]["value"]
        assert start["input"]["aggregate_id"] == run_id and receipt["state"] in ("accepted", "completed"), start
        record_command("StartRun", run_id, receipt)

        expect(status).to_have_text("Échec", timeout=15000)
        run = query(socket, "GetRun", PROJECT, {"run_id": run_id})
        proof["terminal_run"] = run
        persist()
        assert run["run_id"] == run_id and run["project_id"] == PROJECT and run["state"] == "failed", run
        assert run["revision"] >= receipt["new_revision"], run
        assert run["definition_hash"] == prepared["definition_hash"], run
        assert run["workflow_version_id"] == prepared["workflow_version_id"], run
        assert run["steps_coverage"]["status"] == "complete", run
        root_id = document["body"]["id"]
        step, = [step for step in run["steps"] if step["definition_node_id"] == root_id]
        assert step["state"] == "succeeded" and step["step_attempt"] == 1, step
        action, = run["replay_actions"]
        assert action["step_id"] == step["step_id"] and action["state"] == "observed_success", action
        assert action["outputs"]["mutation_count"] == 0, action
        terminal = run["terminal_observation"]
        assert terminal["definition_node_id"] == root_id and terminal["state"] == "failed", terminal
        assert terminal["code"] == "DONE_NOT_MET", terminal
        events = query(socket, "SearchEvents", PROJECT, {
            "aggregate_id": run_id, "event_type": "RunTerminated", "page_size": 5,
        })["items"]
        terminal_event, = [event for event in events if event["event_id"] == terminal["event_id"]]
        assert terminal_event["aggregate_id"] == run_id and terminal_event["project_id"] == PROJECT, terminal_event
        payload = terminal_event["payload"]
        assert payload["definition_node_id"] == root_id and payload["state"] == "failed", terminal_event
        assert payload["code"] == "DONE_NOT_MET" and payload["model_dispatch_count"] == 0, terminal_event
        proof["terminal_event"] = terminal_event
        proof["step_timing"] = read_step_timing(socket, run, step)
        persist()

        expect(graph.locator(".workflow-graph-canvas")).to_have_count(1)
        expect(root).to_have_attribute("data-state", "succeeded")
        expect(root).to_contain_text("Terminé")
        duration = f"{step['duration_ms']} ms"
        expect(root).to_contain_text(duration)
        root.click()
        inspector = graph.get_by_role("complementary", name="Détail du graphe")
        attempts = inspector.get_by_role("list", name="Tentatives observées")
        expect(attempts.get_by_role("listitem")).to_have_count(1)
        expect(attempts).to_contain_text(duration)
        issue = inspector.get_by_role("note")
        expect(issue.get_by_role("heading", name="Issue observée")).to_be_visible()
        expect(issue.get_by_text("En erreur", exact=True)).to_be_visible()
        expect(issue.get_by_text("DONE_NOT_MET", exact=True)).to_be_visible()
        issue.scroll_into_view_if_needed()
        session.capture_viewport("run-final-condition-failed")
        proof["gui"] = {"canvas_count": 1, "step_state": root.get_attribute("data-state"),
                        "run_label": status.inner_text(), "duration": duration,
                        "issue": issue.inner_text()}
        proof["status"] = "passed"
        persist()
        return proof
    except Exception as error:
        proof.update(status="failed", error=repr(error))
        persist()
        raise
