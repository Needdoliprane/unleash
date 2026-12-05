#!/usr/bin/env python3
"""Verify agent links and reassignment through public IPC and Chromium.

The terminal case owns only its new fixture mission, agents and expiring
loopback-free PTYs. The run case uses the isolated native catalogue prepared
by gui_agent_link_catalogue. Replays always use the retained preparation.
"""
import json
from datetime import datetime, timedelta, timezone
from pathlib import Path
import re
import uuid

from playwright.sync_api import expect

from browser_runtime import ARTIFACTS, PROJECT, query, submit
from journey_agents import reveal_agent
from journey_profiles_reports import choose_project
from journey_terminal_bundle import wait_for


INSPECTOR = "hierarchy-inspector"


def new_id():
    return str(uuid.uuid4())


def evidence_path(path):
    resolved = Path(path).resolve()
    if not resolved.is_relative_to(ARTIFACTS):
        raise ValueError(f"Evidence path outside the configured root: {resolved}")
    return resolved


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")


def new_preparation(socket, out, project, kind):
    path = evidence_path(Path(out) / "preparation.json")
    state = {
        "kind": kind,
        "project_id": project,
        "authority_generation": query(socket, "GetDaemonStatus")["authority_generation"],
        "operations": [],
    }
    # An interrupted mutation may have succeeded. Require a fresh path for a
    # new fixture and preserve the original preparations and receipts.
    with path.open("x") as stream:
        json.dump(state, stream, indent=2)
    return path, state


def perform(socket, path, state, operation, aggregate, revision, payload):
    exchange = {
        "operation": operation,
        "aggregate": aggregate,
        "revision": revision,
        "payload": payload,
    }
    state["operations"].append(exchange)
    write_json(path, state)
    result = submit(socket, operation, aggregate, revision, payload, state["project_id"])
    exchange["receipt"] = result["receipt"]
    write_json(path, state)
    assert exchange["receipt"]["state"] in {"accepted", "completed"}, exchange
    return exchange["receipt"]


def get_role(socket, project, version_id):
    role = query(socket, "GetRoleVersion", project, {"registry_version_id": version_id})
    assert role["version_id"] == version_id, role
    return role


def policy_caption(role):
    ref = role["model_policy"]["policy_ref"]
    return f"{ref['id']} v{ref['version']}"


def agent_links(socket, project, agent_id):
    return query(socket, "DiscoverTerminals", project, {
        "agent_id": agent_id,
        "page_size": 50,
    })["items"]


def prepare_terminal_fixture(socket, out, project, role_id):
    path, state = new_preparation(socket, out, project, "terminal_reassignment")
    project_state = query(socket, "GetProject", project)
    assert project_state["primary_root_path"].startswith(str(Path(socket).parent.parent) + "/")
    configured = query(socket, "ReadSettings", payload={"scope_kind": "user", "scope_id": "default"})
    runtime = configured["extra_typed"]["terminal_runtime"]
    assert any(profile["profile_id"] == "terminal-v2" for profile in runtime["profiles"]), runtime
    assert runtime["max_ptys"] >= 2, runtime
    roles = query(socket, "SearchRoles", project, {"query": role_id, "status": "published"})["items"]
    exact = [role for role in roles if role["id"] == role_id]
    assert len(exact) == 1, exact
    role = get_role(socket, project, exact[0]["version_id"])
    policy = policy_caption(role)
    negative = query(socket, "ListAgents", project, {"page_size": 1})["items"][0]["agent_id"]

    missions = {}
    for side in ("Alpha", "Beta"):
        mission = new_id()
        perform(socket, path, state, "AssignMission", mission, 0, {
            "completion_policy": "human",
            "state": "active",
            "scopes": {"implementation": {"kind": "project", "revision": project_state["revision"]}},
        })
        missions[side] = {"id": mission}
    agent = new_id()
    created = perform(socket, path, state, "CreateAgent", agent, 0, {
        "mode": "bootstrap_project_leader",
        "level": "N+2",
        "role_binding_ref": role["version_id"],
        "objective": "Vérifier la réaffectation et les liens de mission",
    })
    perform(socket, path, state, "RequestAgentReassignment", agent, created["new_revision"], {
        "destination_mission_id": missions["Alpha"]["id"],
        "drain_policy": "safe_point",
        "reason": "Affectation initiale de la fixture Agents",
    })
    before = query(socket, "GetAgent", project, {"agent_id": agent})
    assert before["role_version_id"] == role["version_id"], before

    for side, mission in missions.items():
        terminal_id = new_id()
        purpose = f"agents-v2-{side.lower()}-{terminal_id[:8]}"
        witness = f"OVPT Agents {side} {terminal_id[:8]}"
        script = "import sys,time; print(sys.argv[1], flush=True); time.sleep(120)"
        receipt = perform(socket, path, state, "AcquireTerminal", terminal_id, 0, {
            "mission_id": mission["id"],
            "invocation_id": None,
            "purpose_key": purpose,
            "reuse_policy": "reuse_compatible",
            "scope_id": project,
            "scope_revision": project_state["revision"],
            "worktree_id": None,
            "cwd": ".",
            "program": "/usr/bin/python3",
            "arguments": ["-u", "-c", script, witness],
            "environment_profile_id": "terminal-v2",
            "pty": {"rows": 24, "cols": 80},
            "readiness": {"kind": "process_started", "timeout_ms": 10000},
        })
        mission.update({
            "terminal_id": terminal_id,
            "purpose": purpose,
            "witness": witness,
            "acquisition_receipt_id": receipt["receipt_id"],
        })
        write_json(path, state)

    alpha_id = missions["Alpha"]["terminal_id"]
    beta_id = missions["Beta"]["terminal_id"]

    def live_terminals():
        rows = query(socket, "DiscoverTerminals", project, {"page_size": 200})["items"]
        witnessed = [row for row in rows if row["terminal_id"] in {alpha_id, beta_id}]
        if len(witnessed) == 2 and all(row["state"] in {"ready", "busy", "detached"} for row in witnessed):
            return witnessed
        return None

    own_terminals = wait_for(live_terminals, "Les deux PTY de recette n’ont pas été observés")
    assert all(row.get("owner_agent_id") is None for row in own_terminals), own_terminals
    state.update(agent_id=agent, negative_agent_id=negative, before=before, role=role,
                 policy_caption=policy, missions=missions, terminals=own_terminals)
    write_json(path, state)
    return state


def select_agent(session, socket, project, agent_id):
    choose_project(session.page, socket, project)
    session.tab("agents")
    expect(session.page.locator("[data-agent-id]").first).to_be_visible()
    reveal_agent(session.page, agent_id)
    session.page.locator(f'[data-agent-id="{agent_id}"]').click()
    inspector = session.page.get_by_test_id(INSPECTOR)
    expect(inspector).to_be_visible()
    return inspector


def open_terminal(session, socket, project, inspector, mission, capture_name):
    page = session.page
    row = inspector.get_by_role("listitem").filter(has_text=mission["purpose"])
    expect(row).to_have_count(1)
    expect(row.get_by_text("Terminal de la mission", exact=False)).to_be_visible()
    bridge_offset = len(session.bridge.calls)
    row.get_by_role("button", name="Ouvrir ce terminal", exact=True).click()
    expect(page.locator("#space-panel-activity")).to_be_visible()
    expect(page.locator(".terminal-emulator .xterm-rows")).to_contain_text(mission["witness"])
    calls = [
        call for call in session.bridge.calls[bridge_offset:]
        if call["command"] == "op_read_terminal_log" and call["response"].get("ok")
    ]
    match = next(
        call for call in calls
        if call["input"]["project_id"] == project
        and call["input"]["payload"]["terminal_id"] == mission["terminal_id"]
    )
    log = query(socket, "ReadTerminalLog", project, {
        "terminal_id": mission["terminal_id"], "after_offset": 0, "max_bytes": 4096,
    })
    assert mission["witness"] in log["text"], log
    session.capture(capture_name)
    return {"terminal_id": mission["terminal_id"], "log_request": match["input"], "witness": mission["witness"]}


def exercise_reassignment(
    session, out, socket, project=PROJECT, role_id="role.qa-v2.agents.chat-forbidden", prepared=None,
):
    """Prepare a fresh disposable case, or continue an untouched preparation."""
    if prepared:
        state = json.loads(evidence_path(prepared).read_text())
        assert state["project_id"] == project and state["kind"] == "terminal_reassignment"
    else:
        state = prepare_terminal_fixture(socket, out, project, role_id)
    generation = query(socket, "GetDaemonStatus")["authority_generation"]
    assert generation == state["authority_generation"], generation
    agent_id = state["agent_id"]
    before = query(socket, "GetAgent", project, {"agent_id": agent_id})
    assert before["revision"] == state["before"]["revision"], "Affectation déjà modifiée"
    alpha = state["missions"]["Alpha"]
    beta = state["missions"]["Beta"]
    before_links = agent_links(socket, project, agent_id)
    assert [row["terminal_id"] for row in before_links] == [alpha["terminal_id"]], before_links
    no_links = agent_links(socket, project, state["negative_agent_id"])
    assert not {alpha["terminal_id"], beta["terminal_id"]}.intersection(
        row["terminal_id"] for row in no_links
    ), no_links

    page = session.page
    negative_id = state["negative_agent_id"]

    def unrelated_terminal_reply(response):
        if not response.url.endswith("/.unleash-qa-ipc") or response.request.method != "POST":
            return False
        frame = response.request.post_data_json
        return (frame["command"] == "op_discover_terminals"
                and frame.get("input", {}).get("payload", {}).get("agent_id") == negative_id)

    with page.expect_response(unrelated_terminal_reply) as observation:
        negative = select_agent(session, socket, project, negative_id)
    assert observation.value.json()["ok"], "Lecture négative des terminaux en échec"
    expect(negative.get_by_text(alpha["purpose"], exact=True)).to_have_count(0)
    expect(negative.get_by_text(beta["purpose"], exact=True)).to_have_count(0)
    session.capture("no-unrelated-terminal")

    inspector = select_agent(session, socket, project, agent_id)
    expect(inspector.get_by_text(state["policy_caption"], exact=True)).to_be_visible()
    expect(inspector.get_by_text(beta["purpose"], exact=True)).to_have_count(0)
    session.capture("agent-before-reassignment")
    first = open_terminal(session, socket, project, inspector, alpha, "mission-alpha-terminal")

    inspector = select_agent(session, socket, project, agent_id)
    inspector.get_by_text("Préparer une réaffectation", exact=True).click()
    field = inspector.get_by_role("combobox", name="Mission de destination", exact=True)
    field.fill(beta["id"])
    field.press("ArrowDown")
    page.locator(f'[role="option"][data-key="{beta["id"]}"]').click()
    offset = len(session.bridge.calls)
    inspector.get_by_role("button", name="Réaffecter au point sûr", exact=True).click()
    expect(inspector.get_by_text(beta["purpose"], exact=True)).to_be_visible()
    expect(inspector.get_by_text(alpha["purpose"], exact=True)).to_have_count(0)
    expect(inspector.get_by_text(state["policy_caption"], exact=True)).to_be_visible()
    expect(inspector.get_by_text(before["role_version_id"], exact=True)).to_be_visible()
    commands = [
        call for call in session.bridge.calls[offset:]
        if call["command"] == "op_request_agent_reassignment"
    ]
    assert len(commands) == 1 and commands[0]["response"].get("ok"), commands
    command = commands[0]
    assert command["input"]["aggregate_id"] == agent_id, command
    assert command["input"]["project_id"] == project, command
    assert command["input"]["expected_revision"] == before["revision"], command
    assert command["input"]["payload"]["destination_mission_id"] == beta["id"], command
    assert command["input"]["payload"]["drain_policy"] == "safe_point", command
    after = query(socket, "GetAgent", project, {"agent_id": agent_id})
    assert after["revision"] == before["revision"] + 1 and after["role_version_id"] == before["role_version_id"], after
    assert after["project_id"] == project and after["organization_parent_id"] == before["organization_parent_id"], after
    after_role = get_role(socket, project, after["role_version_id"])
    assert after_role["model_policy"] == state["role"]["model_policy"], after_role
    events = query(socket, "SearchEvents", project, {
        "aggregate_id": agent_id, "event_type": "AgentReassignmentRequested", "page_size": 50,
    })["items"]
    by_mission = {event["payload"]["target_mission_id"]: event for event in events}
    latest = by_mission[beta["id"]]
    assert latest["aggregate_revision"] == after["revision"], latest
    assert latest["payload"]["assignment_epoch"] > by_mission[alpha["id"]]["payload"]["assignment_epoch"], events
    after_links = agent_links(socket, project, agent_id)
    assert [row["terminal_id"] for row in after_links] == [beta["terminal_id"]], after_links
    session.capture("agent-after-reassignment")
    second = open_terminal(session, socket, project, inspector, beta, "mission-beta-terminal")
    assert not session.errors and not session.console_errors
    return {
        "status": "passed", "agent_id": agent_id, "negative_agent_id": state["negative_agent_id"],
        "role_version_id": after["role_version_id"], "model_policy": after_role["model_policy"],
        "before": before, "after": after, "reassignment": command, "events": by_mission,
        "before_links": before_links, "after_links": after_links,
        "terminal_a": first, "terminal_b": second,
    }


def exercise_visible_agent_count(session, socket, prepared):
    """Reopen the retained strategic agent and verify the live graph count."""
    state = json.loads(evidence_path(prepared).read_text())
    assert state["kind"] == "terminal_reassignment", state["kind"]
    generation = query(socket, "GetDaemonStatus")["authority_generation"]
    assert generation == state["authority_generation"], generation
    project = state["project_id"]
    agent_id = state["agent_id"]
    page = session.page
    choose_project(page, socket, project)
    session.tab("agents")
    count = page.locator(".hierarchy-graph-footer > span")
    expect(count).to_have_text(re.compile(r"^\d+ agents affichés sur \d+$"))
    plural = count.inner_text()
    session.capture("agents-count-plural")
    select_agent(session, socket, project, agent_id)
    expect(count).to_have_text(re.compile(r"^1 agent affiché sur \d+$"))
    singular = count.inner_text()
    assert not any("command_id" in call["input"] for call in session.bridge.calls)
    assert not session.errors and not session.console_errors
    session.capture("agent-count-singular")
    return {"status": "passed", "agent_id": agent_id, "before_search": plural, "after_search": singular}


def prepare_run_fixture(socket, out, catalogue):
    seed = json.loads(evidence_path(catalogue).read_text())
    assert seed["kind"] == "gui_agent_link_native_catalogue", seed["kind"]
    assert seed["catalogue_origin"] == "testkit_preloaded", seed["catalogue_origin"]
    project = seed["project_id"]
    path, state = new_preparation(socket, out, project, "native_invocation_run")
    document = seed["workflow_document"]
    digest = seed["normalized_digest"]
    workflow = document["workflow_id"]
    draft, report, mission, run, agent, profile = (new_id() for _ in range(6))
    run_source = {"kind": "workflow_version", "id": workflow, "version": document["version"], "digest": digest}
    created = perform(socket, path, state, "CreateWorkflowDraft", draft, 0, {
        "source": {"kind": "text", "text": json.dumps(document)},
    })
    draft_revision = created["new_revision"]
    perform(socket, path, state, "ValidateWorkflowDraft", report, 0, {
        "draft_id": draft, "draft_revision": draft_revision, "catalogue_snapshot_ref": None,
    })
    validation = query(socket, "GetWorkflowValidation", project, {"validation_report_id": report})
    assert validation["status"] == "valid" and validation["normalized_digest"] == digest, validation
    published = perform(socket, path, state, "PublishWorkflowVersion", draft, draft_revision, {
        "draft_id": draft, "draft_revision": draft_revision, "validation_report_id": report,
        "normalized_digest": digest, "workflow_id": workflow, "expected_previous_version": 0,
    })
    revision = query(socket, "GetProject", project)["revision"]
    mandate = perform(socket, path, state, "AssignMission", mission, 0, {
        "completion_policy": "mechanical",
        "scopes": {"implementation": {"kind": "project", "revision": revision}},
    })
    scope_ref = mandate["result_ref"].removeprefix("mission-scope:")
    assert scope_ref.startswith("sha256:"), scope_ref
    prepared = perform(socket, path, state, "CreateRun", run, 0, {
        "mission_id": mission, "source": run_source, "purpose": "operational",
        "predecessor_run_id": None, "selection_reason": "Vérifier le lien invocation vers run",
        "scope_ref": scope_ref,
    })
    perform(socket, path, state, "StartRun", run, prepared["new_revision"], {})
    nodes = query(socket, "SearchEvents", project, {
        "event_type": "NodeActivated", "aggregate_id": run, "page_size": 10,
    })["items"]
    task = next(event["payload"]["task_id"] for event in nodes if event["payload"]["state"] == "ready")
    perform(socket, path, state, "CreateAgent", agent, 0, {
        "mission_id": mission, "mission_revision": mandate["new_revision"],
        "task_id": task, "task_revision": 1,
    })
    perform(socket, path, state, "SetProviderProfile", profile, 0, {
        "provider_kind": "lmstudio", "dialect": {"kind": "openai_chat_completions", "version": 1},
        "endpoint": "http://127.0.0.1:9/v1", "model": "workflow-native-fixture",
        "locality": "local_only", "server_management": "user_managed",
        "auth": {"kind": "none"}, "pricing": {"kind": "none_local"},
        "limits": {
            "max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 1000,
            "load_timeout_ms": 180000, "first_token_timeout_ms": 60000,
            "generation_timeout_ms": 300000,
        },
        "declared_capabilities": ["text"],
    })
    configuration = query(socket, "GetProviderProfile", project, {"profile_id": profile, "profile_version": 1})
    reference = {"profile_id": profile, "profile_version": 1, "digest": configuration["configuration_digest"]}
    scope = {"kind": "project", "owner_id": project}
    skill = next(entry for entry in seed["catalogue"] if entry["entry_kind"] == "skill")
    settings = query(socket, "ReadSettings", project, {"scope_kind": "project", "scope_id": project})
    perform(socket, path, state, "SetSettings", project, settings["revision"], {
        "scope_kind": "project",
        "scope_id": project,
        "patch": {
            "model_selection_binding": {
                "operation": "upsert", "configuration_scope": scope,
                "skill_ref": {
                    "skill_id": skill["entry_id"], "skill_version": skill["version"], "skill_scope": scope,
                },
                "preferred_profile_ref": reference,
            },
            "model_policy_version": {
                "operation": "publish", "policy_id": seed["model_policy_id"],
                "allowed_profiles": [reference], "allowed_capabilities": [], "fallback_profiles": [],
                "limits": {
                    "max_llm_calls": 0, "max_output_tokens": 0, "max_cost_microusd": 0,
                    "max_duration_seconds": 60,
                },
            },
        },
    })
    assignment = perform(socket, path, state, "AssignTask", task, 1, {"agent_id": agent})
    invocation = assignment["result_ref"].removeprefix("invocation:")
    uuid.UUID(invocation)
    state.update(
        agent_id=agent, run_id=run, mission_id=mission, invocation_id=invocation,
        workflow_version_id=published["result_ref"].removeprefix("workflow-version:"),
        catalogue=seed["catalogue"], catalogue_origin=seed["catalogue_origin"],
        model_policy_id=seed["model_policy_id"], model_call_limit=0,
    )
    write_json(path, state)
    return state


def exercise_run_link(session, out, socket, catalogue=None, prepared=None):
    """Click a native invocation link backed by a real durable workflow."""
    if prepared:
        state = json.loads(evidence_path(prepared).read_text())
        assert state["kind"] == "native_invocation_run", state
    else:
        assert catalogue, "Le reçu de catalogue natif est requis."
        state = prepare_run_fixture(socket, out, catalogue)
    project = state["project_id"]
    generation = query(socket, "GetDaemonStatus")["authority_generation"]
    assert generation == state["authority_generation"], generation
    agent_id = state["agent_id"]
    run_id = state["run_id"]
    invocations = query(socket, "ListInvocations", project, {"agent_id": agent_id, "page_size": 6})
    link = next(row for row in invocations["items"] if row["invocation_id"] == state["invocation_id"])
    assert link["run_id"] == run_id and link["agent_id"] == agent_id, link
    before = query(socket, "GetRun", project, {"run_id": run_id})
    assert before["mission_id"] == state["mission_id"], before
    assert before["workflow_version_id"] == state["workflow_version_id"], before
    agent = query(socket, "GetAgent", project, {"agent_id": agent_id})
    role = get_role(socket, project, agent["role_version_id"])
    declared_policy = role["model_policy"]["policy_ref"]
    assert declared_policy == {"id": state["model_policy_id"], "version": 1}, declared_policy

    inspector = select_agent(session, socket, project, agent_id)
    expect(inspector.get_by_text(policy_caption(role), exact=True)).to_be_visible()
    expect(inspector.get_by_text(role["version_id"], exact=True)).to_be_visible()
    button = inspector.get_by_role("button", name="Ouvrir le run lié", exact=True)
    expect(button).to_have_count(1)
    expect(button).to_be_visible()
    session.capture("invocation-with-run-link")
    bridge_offset = len(session.bridge.calls)
    button.click()
    detail = session.page.get_by_role("region", name="Détail du run", exact=True)
    expect(detail.get_by_test_id("workflow-run-state")).to_be_visible()
    detail.get_by_text("Informations techniques du run", exact=True).click()
    expect(detail.get_by_text(run_id, exact=True)).to_be_visible()
    expect(detail.get_by_text(state["workflow_version_id"], exact=True)).to_be_visible()
    calls = session.bridge.calls[bridge_offset:]
    target = next(call for call in calls
                  if call["command"] == "op_get_run" and call["response"].get("ok")
                  and call["input"]["project_id"] == project
                  and call["input"]["payload"]["run_id"] == run_id)
    session.capture("run-linked-from-agent")

    skill = next(entry for entry in state["catalogue"] if entry["entry_kind"] == "skill")
    native_skill = query(socket, "GetSkillVersion", project, {
        "skill_id": skill["entry_id"], "version": skill["version"],
    })
    assert native_skill["content_hash"] == skill["content_hash"], native_skill
    assert native_skill["status"] == "published" and native_skill["scope_kind"] == "project", native_skill
    session.tab("skills")
    catalogue = session.page.get_by_role("region", name="Catalogue des compétences", exact=True)
    card = catalogue.get_by_role("listitem").filter(
        has=session.page.get_by_text(skill["entry_id"], exact=True),
    ).filter(has_text=f'Version {skill["version"]} ·')
    offset = len(session.bridge.calls)
    card.get_by_role("button", name="Voir les consignes et le contrat", exact=True).click()
    expect(card.get_by_role("button", name="Créer l’aperçu local", exact=True)).to_be_visible()
    skill_request = next(call for call in session.bridge.calls[offset:]
                         if call["command"] == "op_get_skill_version" and call["response"].get("ok")
                         and call["input"]["project_id"] == project
                         and call["input"]["payload"]["registry_version_id"] == native_skill["version_id"])
    assert skill_request["response"]["value"]["result"] == native_skill, skill_request
    session.capture("native-skill-version")

    assert not any("command_id" in call["input"] for call in session.bridge.calls)
    errors = [call for call in session.bridge.calls if not call["response"].get("ok")]
    assert not errors, errors
    assert not session.errors and not session.console_errors
    return {
        "status": "passed", "published_catalogue_preparation": state["catalogue"],
        "catalogue_origin": state["catalogue_origin"], "role": role,
        "invocation": link, "expected_run": before, "browser_request": target["input"],
        "native_skill": native_skill, "skill_browser_request": skill_request["input"],
        "model_call_limit": state["model_call_limit"],
    }


def readback_terminal_choices(session, socket, previous, require_observed_time=False):
    """Distinguish two retained PTYs from the same directory without acting on them."""
    retained = json.loads(evidence_path(previous).read_text())
    witness = retained["observation"]
    assert witness["status"] == "passed", witness["status"]
    terminals = [witness["terminal_a"], witness["terminal_b"]]
    project = terminals[0]["log_request"]["project_id"]
    assert all(terminal["log_request"]["project_id"] == project for terminal in terminals)
    authority = retained["runtime_after"]["observed_status"]["authority_generation"]
    assert query(socket, "GetDaemonStatus")["authority_generation"] == authority

    processes = query(socket, "ListProcesses", project, {})["items"]
    by_terminal = {process["terminal_id"]: process for process in processes if process.get("terminal_id")}
    targets = [by_terminal[terminal["terminal_id"]] for terminal in terminals]
    assert targets[0]["cwd_canonical"] == targets[1]["cwd_canonical"], targets
    directory = Path(targets[0]["cwd_canonical"]).name
    log_requests = [terminal["log_request"]["payload"] for terminal in terminals]
    original_logs = [query(socket, "ReadTerminalLog", project, payload)["text"]
                     for payload in log_requests]
    assert all(terminal["witness"] in log for terminal, log in zip(terminals, original_logs))

    page = session.page
    choose_project(page, socket, project)
    session.tab("activity")
    picker = page.get_by_role("combobox", name="Session", exact=True)
    button = page.get_by_role("button", name="Afficher les choix Session", exact=True)

    def open_choices():
        if picker.get_attribute("aria-expanded") != "true":
            button.evaluate("el => el.scrollIntoView({block:'center', inline:'nearest', behavior:'instant'})")
            page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
            button.click()
        expect(page.get_by_role("listbox")).to_be_visible()
        page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")

    open_choices()
    session.capture_viewport("terminal-session-choices")
    labels = []
    for target in targets:
        process_id = str(uuid.UUID(target["process_run_uuid"]))
        option = page.get_by_role("option").and_(page.locator(f'[data-key="{process_id}"]'))
        labels.append(option.locator("span").first.inner_text())
    assert len(set(labels)) == len(targets), {"directory": directory, "labels": labels}

    selected = []
    for index, (terminal, target, label) in enumerate(zip(terminals, targets, labels)):
        base, _, suffix = label.rpartition(" · ")
        terminal_id = uuid.UUID(terminal["terminal_id"])
        assert base == directory and len(suffix) >= 8 and terminal_id.hex.startswith(suffix), label
        open_choices()
        option = page.get_by_role("option", name=label, exact=True)
        expect(option).to_have_count(1)
        expect(option).to_have_attribute("data-key", target["process_run_uuid"])
        option.click()
        expect(picker).to_have_value(label)
        mirror = page.locator("pre[aria-label='Journal textuel borné du terminal']")
        expect(mirror).to_contain_text(terminal["witness"])
        emulator = page.locator(".terminal-emulator")
        # xterm's first paint is deferred when the emulator starts below the viewport.
        emulator.scroll_into_view_if_needed()
        expect(emulator).to_be_in_viewport()
        page.wait_for_function(
            r"""witness => Array.from(
                document.querySelectorAll('.terminal-emulator .xterm-rows > div'),
                row => row.textContent.replace(/\u00a0/g, ' '),
            ).join('').includes(witness)""",
            arg=terminal["witness"],
        )
        observed_time = None
        if require_observed_time:
            assert target["state"] == "exited", target["state"]
            status = page.get_by_role("status", name="État de la session", exact=True)
            expect(status).to_contain_text("Dernier état observé : Terminé")
            milliseconds = target["last_observed_at_ms"]
            instant = datetime(1970, 1, 1, tzinfo=timezone.utc) + timedelta(milliseconds=milliseconds)
            iso = instant.isoformat(timespec="milliseconds").replace("+00:00", "Z")
            timestamp = status.locator("time")
            expect(timestamp).to_be_visible()
            expect(timestamp).to_have_attribute("datetime", iso)
            expect(timestamp).to_have_text(iso.replace("T", " ").removesuffix("Z") + " UTC")
            observed_time = {"last_observed_at_ms": milliseconds, "datetime": iso,
                             "visible_label": timestamp.inner_text()}
        request = next(call["input"] for call in session.bridge.calls
                       if call["command"] == "op_read_terminal_log" and call["response"].get("ok")
                       and call["input"]["project_id"] == project
                       and call["input"]["payload"]["terminal_id"] == str(terminal_id))
        session.capture_viewport(f"terminal-session-{index + 1}")
        selected.append({"label": label, "process_state": target["state"],
                         "last_observed_time": observed_time,
                         "process_run_uuid": target["process_run_uuid"], "terminal_id": str(terminal_id),
                         "log_request": request, "witness": terminal["witness"]})
    assert not any("command_id" in call["input"] for call in session.bridge.calls)
    assert not session.errors and not session.console_errors
    assert [query(socket, "ReadTerminalLog", project, payload)["text"]
            for payload in log_requests] == original_logs
    return {"status": "passed", "project_id": project, "directory": directory,
            "sessions": selected, "logs_unchanged": True}
