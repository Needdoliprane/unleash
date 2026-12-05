"""One GUI-authored workflow through publication, controls and native readbacks."""

from datetime import datetime, timedelta
import json
from pathlib import Path
import re
import uuid

from playwright.sync_api import expect

from browser_runtime import BENCH, BIN, PROJECT, command, query, submit
from journey_draft_csv import wait_command
from journey_run import TUI_SOURCE, wait_running_worker
from mission_picker_qa import select_exact_mission


INTENT = "Valider et simuler un flux local contenant des données synthétiques"
PRODUCER = "observe_local_flow"
CONSUMER = "observe_linked_flow"
SOURCE_PATH = f"/results/{PRODUCER}/outputs"
OBSERVATION_COUNT = 128


def graph_node(graph, path):
    return graph.locator(f'[data-workflow-node="{path}"]')


def reachable_topology(graph):
    """Use the labels exposed to keyboard users. Each label is unique in this fixture."""
    topology = graph.evaluate("""el => ({
      nodes: [...el.querySelectorAll('[data-workflow-node]')].map(node => ({
        path: node.dataset.workflowNode, title: node.querySelector('strong').textContent,
      })),
      links: [...el.querySelectorAll('.workflow-graph-link')].map(link => link.getAttribute('aria-label')),
    })""")
    labels = {node["title"] for node in topology["nodes"]}
    assert len(labels) == len(topology["nodes"]), topology
    entry = next(node["title"] for node in topology["nodes"] if node["path"] == "input")
    assert any(node["path"] == "output" for node in topology["nodes"]), topology
    adjacency = {label: set() for label in labels}
    for link in topology["links"]:
        origin, target = link.rsplit(" · ", 1)[0].split(" → ", 1)
        assert origin in labels and target in labels, link
        adjacency[origin].add(target)
    reached = set()
    pending = [entry]
    while pending:
        label = pending.pop()
        if label not in reached:
            reached.add(label)
            pending.extend(adjacency[label] - reached)
    assert reached == labels, {"unreachable": sorted(labels - reached), "topology": topology}
    return topology


def choose_option(picker, key, *, search=None):
    picker.fill(search or key)
    picker.press("ArrowDown")
    picker.page.locator(f'[role="option"][data-key="{key}"]').click()


def open_data_link(graph, session, capture):
    source_label = graph_node(graph, "/body/steps/0").locator("strong").inner_text()
    consumer_label = graph_node(graph, "/body/steps/1").locator("strong").inner_text()
    endpoints = f"{source_label} → {consumer_label}"
    link = graph.get_by_role("button", name=f"{endpoints} · Données", exact=True)
    expect(link).to_have_count(1)
    links = graph.locator(".workflow-graph-link").evaluate_all("""(groups, endpoints) =>
      groups.filter(group => group.getAttribute('aria-label').startsWith(endpoints + ' · '))
        .map(group => {
          const path = group.querySelector('.workflow-graph-link-line');
          const style = getComputedStyle(path);
          const label = group.querySelector('.workflow-graph-link-label');
          const background = group.querySelector('.workflow-graph-link-label-background');
          return {label: group.getAttribute('aria-label'), kind: group.dataset.edgeKind,
                  d: path.getAttribute('d'), stroke: style.stroke, dash: style.strokeDasharray,
                  marker: path.getAttribute('marker-end'),
                  label_fill: label && getComputedStyle(label).fill,
                  label_background: background && getComputedStyle(background).fill};
        })""", endpoints)
    assert len(links) == 2 and len({row["d"] for row in links}) == 2, links
    assert {row["kind"] for row in links} == {"data", "control"}, links
    assert all(row["marker"] for row in links), links
    link.scroll_into_view_if_needed()
    session.capture_viewport(capture + "-rest")
    prior_link = link.locator("xpath=preceding-sibling::*[@role='button'][1]")
    prior_link.focus()
    prior_link.press("Tab")
    expect(link).to_be_focused()
    session.capture_viewport(capture + "-keyboard-focus")
    focused_style = link.evaluate("""el => {
      const style = getComputedStyle(el);
      const line = getComputedStyle(el.querySelector('.workflow-graph-link-line'));
      return {focus_visible: el.matches(':focus-visible'), stroke: line.stroke,
              stroke_width: line.strokeWidth, outline_style: style.outlineStyle,
              outline_color: style.outlineColor, outline_width: style.outlineWidth};
    }""")
    link.press("Enter")
    edge = graph.get_by_test_id("workflow-graph-inspector")
    expect(edge).to_contain_text(SOURCE_PATH)
    edge.scroll_into_view_if_needed()
    session.capture_viewport(capture + "-keyboard-detail")
    session.page.keyboard.press("Escape")
    expect(edge).to_have_count(0)
    expect(link).to_be_focused()
    canvas = graph.locator(".workflow-graph-canvas").evaluate("""el => ({
      background: getComputedStyle(el).backgroundColor,
      theme: el.closest('.app-shell')?.dataset.theme,
    })""")
    return {"links": links, "selected_path": SOURCE_PATH, "tab_reached_data_link": True,
            "keyboard_focus_restored": True,
            "focused_style": focused_style, "canvas_style": canvas}


def edit_canvas(session, require_catalogue):
    page = session.page
    graph = page.locator(".visual-workflow-editor .workflow-graph")
    inspector = page.get_by_role("dialog", name="Configurer l’étape")

    # Keep the intent-produced observer and its provenance. This synthetic run has
    # no document input, verifier or renderer asset, so observe two local nodes.
    for index in (2, 1):
        graph_node(graph, f"/body/steps/{index}").click()
        inspector.get_by_role("button", name="Supprimer l’étape", exact=True).click()

    graph_node(graph, "/body/steps/0").click()
    inspector.get_by_role("combobox", name="Source de input_payload", exact=True).select_option(
        label="Valeur fournie"
    )
    inspector.get_by_role("textbox", name="Valeur de input_payload", exact=True).fill("Échantillon local")
    inspector.get_by_role("button", name="Insérer une étape après", exact=True).click()
    page.get_by_role("button", name=re.compile(r"^Action\b")).click()
    graph_node(graph, "/body/steps/1").click()
    inspector.get_by_role("textbox", name="Identifiant de l’étape", exact=True).fill(CONSUMER)
    operation = inspector.get_by_role("combobox", name="Opération de l’action", exact=True)
    catalogue_witness = None
    if require_catalogue:
        operation.fill("Demo data observe")
        operation.press("ArrowDown")
        option = page.locator('[role="option"][data-key="demo.data.observe@1"]')
        expect(option).to_contain_text("Exécution locale qualifiée")
        catalogue_witness = option.inner_text()
        option.click()
    else:
        operation.fill("demo.data.observe")
    inspector.get_by_role("textbox", name="Contrat de l’action", exact=True).fill("demo.contract.observe")
    inspector.get_by_role("textbox", name="Périmètre de l’étape", exact=True).fill("local.validation")
    inspector.get_by_role("textbox", name="Nom de la nouvelle entrée", exact=True).fill("produced")
    inspector.get_by_role("button", name="Ajouter l’entrée", exact=True).click()
    inspector.get_by_role("combobox", name="Source de produced", exact=True).select_option(
        label="Donnée du workflow"
    )
    reference = inspector.get_by_role("combobox", name="Donnée pour produced", exact=True)
    source_label = graph_node(graph, "/body/steps/0").locator("strong").inner_text()
    choose_option(reference, SOURCE_PATH, search=f"Sortie de {source_label}")
    session.capture_viewport("draft-linked-inspector")
    inspector.get_by_role("button", name="Fermer la configuration", exact=True).click()

    return {"topology": reachable_topology(graph), "catalogue_option": catalogue_witness,
            "data_link": open_data_link(graph, session, "draft-data-link")}


def timing_fixture(document):
    """Lengthen the local work without changing the GUI-authored data dependency."""
    root = document["body"]
    producer, consumer = root["steps"]
    assert producer["id"] == PRODUCER and consumer["id"] == CONSUMER
    assert consumer["inputs"]["produced"] == {"source": "path", "path": SOURCE_PATH}
    assert all(step["operation"] == {"id": "demo.data.observe", "version": 1}
               for step in (producer, consumer))
    observations = [
        {**producer, "id": f"paced_observation_{index:03}", "inputs": {},
         "timeout_seconds": 5, "retry_policy": "never"}
        for index in range(OBSERVATION_COUNT)
    ]
    return {
        **document,
        "budget": {**document["budget"], "max_step_activations": len(observations) + 3,
                   "max_duration_seconds": 90},
        "body": {**root, "steps": [producer, consumer, *observations]},
        "completion": {"success_when": {"op": "eq", "path": f"/results/{root['id']}/status",
                                        "value": "succeeded"}},
    }


def seed_timing_fixture(page, original):
    expert = page.get_by_text("Édition JSON avancée et contrôle des exécutions", exact=True)
    advanced = page.locator("details.workflow-editor")
    if not advanced.evaluate("el => el.open"):
        expert.click()
    editor = advanced.get_by_role("textbox", name=re.compile("Définition JSON AST workflow"))
    document = json.loads(editor.input_value())
    assert document["workflow_id"] == original["workflow_id"]
    assert document["model_policy"] == "forbidden" and document["budget"]["max_llm_calls"] == 0
    original_producer = original["body"]["steps"][0]
    producer = document["body"]["steps"][0]
    assert producer["id"] == original_producer["id"] == PRODUCER
    assert producer["inputs"]["intent_digest"] == original_producer["inputs"]["intent_digest"]
    fixture = timing_fixture(document)
    editor.fill(json.dumps(fixture, ensure_ascii=False))
    expert.click()
    return fixture


def workflow_version_source(published):
    return {"kind": "workflow_version", "id": published["workflow_id"],
            "version": published["version"], "digest": published["content_hash"]}


def check_run_identity(snapshot, run_id, mission_id, published):
    assert snapshot["project_id"] == PROJECT and snapshot["run_id"] == run_id, snapshot
    assert snapshot["mission_id"] == mission_id, snapshot
    assert snapshot["workflow_version_id"] == published["workflow_version_id"], snapshot
    assert snapshot["definition_hash"] == published["content_hash"], snapshot


def run_detail(page):
    # The preparation confirmation also uses the section's class.
    return page.locator("section.workflow-run-detail").filter(has=page.get_by_test_id("workflow-run-state"))


def select_alpha(session):
    session.tab("workflows")
    page = session.page
    project = page.get_by_role("combobox", name="Projet actif", exact=True)
    if project.input_value() != "devseed-alpha":
        project.fill("devseed-alpha")
        page.get_by_role("option", name="devseed-alpha", exact=True).click()


def inspect_tui(socket, run_id, state, version):
    tui = command(["docker", "exec", BENCH, "python3", "-B", "-c",
                   TUI_SOURCE.replace("__UNLEASH_CLI_FROM_RUNTIME_MANIFEST__", str(BIN) + "/unleash"),
                   socket, run_id, state, version], timeout=30)
    observed = json.loads(tui.stdout)
    assert observed["state_read"] and observed["exit"] == 0, observed
    return observed


def load_run_action_events(socket, run_id, action):
    entries = query(socket, "SearchEvents", PROJECT, {"aggregate_id": action["action_id"], "page_size": 20})
    matched = []
    for kind in ("ActionDispatchStarted", "ActionObservedSuccess"):
        event, = [event for event in entries["items"] if event["event_type"] == kind]
        payload = event["payload"]
        assert event["project_id"] == PROJECT and event["aggregate_id"] == action["action_id"], event
        assert payload["run_id"] == run_id and payload["step_id"] == action["step_id"], event
        matched.append(event)
    started, ended = matched
    assert started["stream_id"] == ended["stream_id"] and started["sequence"] < ended["sequence"]
    elapsed = datetime.fromisoformat(ended["occurred_at"]) - datetime.fromisoformat(started["occurred_at"])
    assert elapsed >= timedelta()
    return {"started": started, "ended": ended, "duration_ms": elapsed // timedelta(milliseconds=1)}


def collect_runtime_observation(graph, terminal_snapshot, session, socket, require_durations):
    observations = []
    for index, node_id in enumerate((PRODUCER, CONSUMER)):
        action, = [row for row in terminal_snapshot["replay_actions"] if row["definition_node_id"] == node_id]
        assert action["state"] == "observed_success" and action["outputs"]["mutation_count"] == 0, action
        expect(graph_node(graph, f"/body/steps/{index}")).to_have_attribute("data-state", action["state"])
        observations.append(action)
    action = observations[0]
    producer = graph_node(graph, "/body/steps/0")
    evidence = {"observations": observations, "duration_status": "not_observed"}
    if "duration_ms" in action or require_durations:
        duration = action["duration_ms"]
        assert isinstance(duration, int) and duration >= 0, action
        events = load_run_action_events(socket, terminal_snapshot["run_id"], action)
        assert events["duration_ms"] == duration, events
        text = f"{duration} ms"
        expect(producer).to_contain_text(text)
        producer.click()
        expect(graph.get_by_test_id("workflow-graph-inspector")).to_contain_text(text)
        session.capture_viewport("run-duration-correlated")
        evidence.update(duration_status="observed", duration_text=text, events=events)
    return evidence


def exercise(session, out, socket, *, require_catalogue=True, require_durations=True):
    """Each invocation owns a new evidence directory and never repeats a click."""
    page = session.page
    witness = Path(out) / "workflow-chain.json"
    mission_id = str(uuid.uuid4())
    proof = {"status": "running", "mission_id": mission_id, "operations": {}, "states": [], "tui": []}

    def persist():
        temporary = witness.with_suffix(".json.tmp")
        temporary.write_text(json.dumps(proof, ensure_ascii=False, indent=2) + "\n")
        temporary.replace(witness)

    # Reserve the evidence file before the first mutation. A stopped invocation
    # leaves its last checkpoint and the transport journal for explicit reconciliation.
    with witness.open("x") as initial:
        json.dump(proof, initial)

    def click_command(locator, operation):
        proof["pending"] = operation
        persist()
        boundary = len(session.bridge.calls)
        locator.click()
        call = wait_command(session, operation, boundary)
        proof["operations"][operation] = call
        proof.pop("pending")
        persist()
        receipt = call["response"]["value"]
        assert receipt["state"] in ("accepted", "completed"), call
        assert call["input"]["project_id"] == PROJECT, call
        assert receipt["command_id"] == call["input"]["command_id"], call
        assert receipt["aggregate_id"] == call["input"]["aggregate_id"], call
        return call["input"]["aggregate_id"]

    try:
        select_alpha(session)
        page.get_by_role("button", name=re.compile("Décrire ce que je veux automatiser")).click()
        page.get_by_role("textbox", name="Que voulez-vous automatiser ?", exact=True).fill(INTENT)
        draft_id = click_command(page.get_by_role("button", name="Créer le brouillon", exact=True),
                                 "draft_workflow_from_intent")
        proof["draft_id"] = draft_id
        persist()
        page.get_by_role("heading", name="Étapes du brouillon", exact=True).wait_for()
        initial = query(socket, "GetWorkflowDraft", PROJECT, {"draft_id": draft_id})
        original = json.loads(initial["text"])
        session.capture_viewport("draft-from-intent")
        proof["visual_topology"] = edit_canvas(session, require_catalogue)
        document = seed_timing_fixture(page, original)
        proof["timing_fixture_observations"] = OBSERVATION_COUNT
        saved = click_command(page.get_by_role("button", name="Continuer vers la vérification", exact=True),
                              "save_workflow_draft")
        assert saved == draft_id
        current = query(socket, "GetWorkflowDraft", PROJECT, {"draft_id": draft_id})
        assert current["revision"] > initial["revision"] and json.loads(current["text"]) == document
        proof["saved_revision"] = current["revision"]

        report_id = click_command(page.get_by_role("button", name="Valider brouillon", exact=True),
                                  "validate_workflow_draft")
        report = query(socket, "GetWorkflowValidation", PROJECT, {"validation_report_id": report_id})
        proof["validation"] = report
        persist()
        assert report["status"] == "valid", report
        page.get_by_test_id("workflow-validation-report").wait_for()
        session.capture_viewport("draft-validation")
        page.get_by_role("button", name="Continuer vers la publication", exact=True).click()
        assert click_command(page.get_by_role("button", name="Publier version", exact=True),
                             "publish_workflow_version") == draft_id
        published = query(socket, "GetWorkflowVersion", PROJECT, {
            "workflow_id": document["workflow_id"], "version": document["version"],
        })
        assert published["validation_report_id"] == report_id
        assert published["content_hash"] == report["normalized_digest"], published
        proof["published"] = published

        project_row = query(socket, "GetProject", PROJECT)
        proof["pending"] = "AssignMission"
        persist()
        proof["mission_receipt"] = submit(socket, "AssignMission", mission_id, 0, {
            "completion_policy": "mechanical", "state": "active",
            "scopes": {"local.validation": {"kind": "project", "revision": project_row["revision"]}},
        }, PROJECT)
        proof.pop("pending")
        persist()
        page.get_by_role("button", name="Exécutions", exact=True).click()
        page.get_by_text("Préparer une exécution", exact=True).click()
        pick_version = page.get_by_role("combobox", name="Version publiée", exact=True)
        choose_option(pick_version, published["workflow_version_id"])
        mission = select_exact_mission(session, mission_id)
        page.get_by_role("textbox", name="Motif de sélection", exact=True).fill("Flux synthétique V2")
        session.capture_viewport("run-preparation")
        run_id = click_command(page.get_by_role("button", name="Préparer l’exécution", exact=True),
                               "create_run")
        proof["run_id"] = run_id
        prepared_input = proof["operations"]["create_run"]["input"]["payload"]
        assert prepared_input["source"] == workflow_version_source(published), prepared_input
        assert prepared_input["scope_ref"] == mission["selected_scope"], prepared_input
        assert prepared_input["mission_id"] == mission_id, prepared_input
        persist()
        page.get_by_role("button", name="Consulter le run créé", exact=True).click()
        detail = run_detail(page)
        graph = detail.locator(".workflow-graph")
        expect(graph_node(graph, "/body")).to_be_visible()

        def capture_state(expected, label, name, operation):
            state = detail.get_by_test_id("workflow-run-state")
            expect(state).to_have_text(label, timeout=8000)
            expect(detail.locator(".workflow-graph-canvas")).to_have_count(1)
            snapshot = query(socket, "GetRun", PROJECT, {"run_id": run_id})
            check_run_identity(snapshot, run_id, mission_id, published)
            assert snapshot["state"] == expected, snapshot
            accepted_revision = proof["operations"][operation]["response"]["value"]["new_revision"]
            assert snapshot["revision"] >= accepted_revision, snapshot
            root = [step for step in snapshot["steps"] if step["definition_node_id"] == document["body"]["id"]]
            if root:
                only_root, = root
                expect(graph_node(graph, "/body")).to_have_attribute("data-state", only_root["state"])
            proof["states"].append({"snapshot": snapshot, "gui_state": label, "canvas_count": 1})
            persist()
            state.scroll_into_view_if_needed()
            session.capture_viewport(name)
            return snapshot

        capture_state("prepared", "Préparé", "run-prepared", "create_run")
        proof["tui"].append(inspect_tui(socket, run_id, "prepared", published["workflow_version_id"]))
        persist()
        controls = [
            ("Démarrer le run", "start_run", "running", "En cours", "run-running"),
            ("Pause Run", "pause_run", "paused", "En pause", "run-paused"),
            ("Reprendre Run", "resume_run", "running", "En cours", "run-resumed"),
            ("Annuler Run", "cancel_run", "cancelled", "Annulé", "run-cancelled"),
        ]
        for button, operation, state, label, capture in controls:
            if operation == "cancel_run":
                worker_snapshot = wait_running_worker(socket, run_id)
                check_run_identity(worker_snapshot, run_id, mission_id, published)
                proof["active_worker_before_cancel"] = worker_snapshot
            assert click_command(detail.get_by_role("button", name=button, exact=True), operation) == run_id
            if operation == "start_run":
                expect(graph_node(graph, "/body/steps/0")).to_have_attribute(
                    "data-state", "observed_success", timeout=5000
                )
            final = capture_state(state, label, capture, operation)
            if state in ("paused", "cancelled"):
                proof["tui"].append(inspect_tui(socket, run_id, state, published["workflow_version_id"]))
                persist()

        proof["runtime_overlay"] = collect_runtime_observation(graph, final, session, socket, require_durations)
        assert final["steps_coverage"]["status"] == "complete", final["steps_coverage"]
        # A previously confirmed effect keeps its immutable action ID through Resume.
        paused = next(row["snapshot"] for row in proof["states"] if row["snapshot"]["state"] == "paused")
        retained = {action["provider_idempotency_key"]: action["action_id"]
                    for action in final["replay_actions"] if action["state"] == "observed_success"}
        for action in paused["replay_actions"]:
            if action["state"] == "observed_success":
                assert retained[action["provider_idempotency_key"]] == action["action_id"], action
        assert not session.errors and not session.console_errors, (session.errors, session.console_errors)
        proof["status"] = "passed"
    except Exception as error:
        proof.update(status="failed", error=repr(error))
        raise
    finally:
        persist()
    return {"status": proof["status"], "workflow_version_id": published["workflow_version_id"],
            "run_id": run_id, "witness": witness.name}


def readback(session, socket, *, witness_path, require_durations=True):
    """Reopen the exact completed journey on the requested viewport in read-only mode."""
    known = json.loads(Path(witness_path).read_text())
    run_id = known["run_id"]
    published = known["published"]
    snapshot = query(socket, "GetRun", PROJECT, {"run_id": run_id})
    assert snapshot["state"] == "cancelled", snapshot
    check_run_identity(snapshot, run_id, known["mission_id"], published)
    select_alpha(session)
    page = session.page
    page.get_by_role("button", name="Exécutions", exact=True).click()
    page.get_by_text("Ouvrir par identifiant", exact=True).click()
    page.get_by_role("textbox", name="Identifiant du run", exact=True).fill(run_id)
    page.get_by_role("button", name="Consulter le run", exact=True).click()
    detail = run_detail(page)
    expect(detail.get_by_test_id("workflow-run-state")).to_have_text("Annulé")
    expect(detail.locator(".workflow-graph-canvas")).to_have_count(1)
    graph = detail.locator(".workflow-graph")
    links = open_data_link(graph, session, "published-data-link")
    return {"status": "passed", "source_witness": witness_path, "run_id": run_id,
            "workflow_version_id": published["workflow_version_id"], "data_link": links,
            "overlay": collect_runtime_observation(graph, snapshot, session, socket, require_durations)}


def review_unsaved_draft(session, socket, *, witness_path, require_catalogue=False):
    """Replay canvas edits in memory against a retained draft without saving."""
    known = json.loads(Path(witness_path).read_text())
    draft_id = known["draft_id"]
    request = {"draft_id": draft_id}
    before = query(socket, "GetWorkflowDraft", PROJECT, request)
    select_alpha(session)
    page = session.page
    page.get_by_role("button", name="Brouillons & Validation", exact=True).click()
    drafts = page.get_by_role("combobox", name="Ouvrir un brouillon enregistré", exact=True)
    choose_option(drafts, draft_id)
    page.get_by_role("heading", name="Étapes du brouillon", exact=True).wait_for()
    result = edit_canvas(session, require_catalogue)
    assert query(socket, "GetWorkflowDraft", PROJECT, request) == before
    assert all("receipt_id" not in (call["response"].get("value") or {}) for call in session.bridge.calls)
    return {"status": "passed", "source_witness": witness_path, "draft_id": draft_id,
            "draft_revision": before["revision"], "visual_edit_persisted": False, **result}
