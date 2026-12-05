#!/usr/bin/env python3
"""Exercise expiry and re-acquisition of a single owned, still-running QA PTY.

Use the audit's `artifacts/replay/agent_terminal_beta_fixture.py prepare`
and pass its preparation.json as the browser journey's `prepared` option.
The same preparer can verify retirement with `retire --observe-only`.
The optional `verify_tui` uses the audit's read-only TUI witness at expiry.
"""

import json
from pathlib import Path
import time
import uuid

from playwright.sync_api import expect

from browser_runtime import ARTIFACTS, BENCH, RUNTIME, command, query
from journey_agent_links import agent_links
from journey_profiles_reports import choose_project
from journey_terminal_bundle import GEOMETRY, wait_for


EFFECTS = r"""
import json
from pathlib import Path
import sqlite3
import sys
import time

root, terminal, pid, *commands = sys.argv[1:]
db = sqlite3.connect(f"file:{root}/2/data/unleash-authority.db?mode=ro", uri=True)
db.row_factory = sqlite3.Row
db.execute("BEGIN")
session = db.execute(
    "SELECT process_id,lease_id,input_seq,control_revision,state FROM terminal_sessions WHERE terminal_id=?",
    (terminal,),
).fetchone()
lease_rows = db.execute(
    "SELECT t.lease_id,t.fence,t.state,t.daemon_epoch,t.owner_id,t.ttl_ms,t.expires_at_ms,t.boot_identity "
    "FROM resource_leases t JOIN resource_leases cur ON cur.lease_id = ? "
    "AND t.authority_generation = cur.authority_generation "
    "AND t.resource_kind = cur.resource_kind AND t.resource_key = cur.resource_key ORDER BY t.fence",
    (session["lease_id"],),
)
process = Path(f"/proc/{int(pid)}/stat")
identity = None
if process.is_file():
    fields = process.read_text().rsplit(")", 1)[1].split()
    identity = {"state": fields[0], "start_ticks": int(fields[19]),
                "boot_identity": Path("/proc/sys/kernel/random/boot_id").read_text().strip()}
result = {
    "now_ms": time.time_ns() // 1000000,
    "pty_child_identity": identity,
    "session": dict(session),
    "leases": [dict(row) for row in lease_rows],
    "control_effects": [
        dict(row) for row in db.execute(
            "SELECT command_id,previous_lease_id,next_lease_id,next_fence,state,dispatch_id,observation_object_hash "
            "FROM terminal_control_intents WHERE terminal_id=? ORDER BY next_fence", (terminal,)
        )
    ],
    "input_effects": [
        dict(row) for row in db.execute(
            "SELECT command_id,lease_id,resource_fence,input_seq,state,dispatch_id,observation_object_hash "
            "FROM terminal_input_intents WHERE terminal_id=? ORDER BY input_seq", (terminal,)
        )
    ],
    "receipts": {
        cmd: [dict(row) for row in db.execute(
            "SELECT command_type,state,receipt_id,first_event_seq,last_event_seq FROM command_receipts "
            "WHERE command_id=? AND aggregate_id=?", (cmd,terminal)
        )] for cmd in commands
    },
}
print(json.dumps(result))
"""


def read_ledger(terminal, pid, *commands):
    """Observe this owned QA terminal with a read-only SQLite transaction."""
    args = ["docker", "exec", BENCH, "python3", "-B", "-c", EFFECTS, RUNTIME, terminal, str(pid), *commands]
    return json.loads(command(args).stdout)


def control_lease(observation):
    wanted = observation["session"]["lease_id"]
    lease, = [row for row in observation["leases"] if row["lease_id"] == wanted]
    return lease


def same_child(before, after):
    return (
        after and before["boot_identity"] == after["boot_identity"]
        and before["start_ticks"] == after["start_ticks"]
        and after["state"] not in {"Z", "X"}
    )


def open_terminal(session, socket, project, process_run):
    page = session.page
    choose_project(page, socket, project)
    session.tab("activity")
    assert page.evaluate("() => [innerWidth, document.documentElement.dataset.uiScale]") == [320, "200"]
    assert page.locator(".app-shell").get_attribute("data-theme") == "dark"
    combo = page.get_by_role("combobox", name="Session", exact=True)
    toggle = page.get_by_role("button", name="Afficher les choix Session", exact=True)
    toggle.evaluate("el => el.scrollIntoView({block:'center', inline:'nearest', behavior:'instant'})")
    if combo.get_attribute("aria-expanded") != "true":
        toggle.click()
    option = page.get_by_role("option").and_(page.locator(f'[data-key="{process_run}"]'))
    expect(option).to_be_visible()
    option.click()
    panel = page.locator(".terminal-output-panel:visible")
    expect(panel).to_contain_text(process_run)
    return page, panel.locator(".terminal-emulator")


def exercise(session, out, socket, prepared, verify_tui=False):
    assert socket == f"{RUNTIME}/2/rdv/daemon.sock"
    source = Path(prepared).resolve(strict=True)
    assert source.is_relative_to(ARTIFACTS)
    fixture = json.loads(source.read_text())
    assert fixture["kind"] == "terminal_tui_beta" and fixture["status"] == "ready"
    project = str(uuid.UUID(fixture["project_id"]))
    terminal_id = str(uuid.UUID(fixture["terminal_id"]))
    process_id = str(uuid.UUID(fixture["process"]["process_id"]))
    process_run = str(uuid.UUID(fixture["process"]["process_run_uuid"]))
    child_pid = fixture["process"]["pid"]
    expected_input, expected_echo = fixture["terminal_input"], fixture["terminal_response"]
    assert expected_input == f"ovpt-beta-{terminal_id[:8]}"
    assert expected_echo == f"Réponse Beta {terminal_id[:8]} · reçue"
    status = query(socket, "GetDaemonStatus")
    assert status["authority_generation"] == fixture["authority_generation"]

    def process():
        return query(socket, "GetProcess", project, {"process_id": process_id})

    def assert_live(value):
        assert value["state"] == "live" and value["pid"] == child_pid, value
        assert value["process_run_uuid"] == process_run and value["terminal_id"] == terminal_id, value
        assert value["authority_generation"] == status["authority_generation"], value

    def discovery(projection):
        terminals = agent_links(socket, project, fixture["agent_id"])
        row, = [item for item in terminals if item["terminal_id"] == terminal_id]
        assert row["mission_id"] == fixture["mission_id"] and row["process_id"] == process_id, row
        assert row["process_run_uuid"] == process_run, row
        assert row.get("lease_id") == projection.get("lease_id"), row
        assert row["resource_fence"] == projection["resource_fence"] and row["control_revision"] == projection["control_revision"]
        return row

    def log():
        return query(socket, "ReadTerminalLog", project, {
            "terminal_id": terminal_id, "after_offset": 0, "max_bytes": 4096,
        })

    def acquisition(receipt):
        return query(socket, "GetCommandReceipt", project, {
            "command_id": receipt["command_id"], "result_ref": receipt["result_ref"],
        })

    result = {"status": "preflight", "fixture": str(source.relative_to(ARTIFACTS)),
              "terminal_id": terminal_id, "process_run_uuid": process_run, "process_id": process_id,
              "runtime_status": status}
    path = Path(out) / "terminal-reacquisition.json"

    def record(stage, **facts):
        result.update(status=stage, **facts)
        path.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n")

    def read_call(operation, exclude=None):
        def completed():
            values = [row for row in session.bridge.calls if row["command"] == "op_" + operation
                      and row["input"]["command_id"] != exclude]
            assert len(values) <= 1, (operation, values)
            return values[0] if values else None
        row = wait_for(completed, f"No response for {operation}")
        assert row["input"]["project_id"] == project, row
        payload = row["input"]["payload"]
        assert payload["terminal_id"] == terminal_id and payload["process_run_uuid"] == process_run, payload
        return row

    original = process()
    assert_live(original)
    assert original["lease_id"] == fixture["process"]["lease_id"]
    assert original["control_revision"] == 0 and original["next_input_seq"] == 1, original
    initial = read_ledger(terminal_id, child_pid)
    original_lease = control_lease(initial)
    original_identity = initial["pty_child_identity"]
    assert original_identity and original_identity["state"] not in {"Z", "X"}, initial
    assert original_lease["state"] == "held" and original_lease["fence"] == original["resource_fence"]
    assert original_lease["daemon_epoch"] == status["daemon_epoch"]
    assert 0 < original_lease["expires_at_ms"] - initial["now_ms"] <= original_lease["ttl_ms"] <= 120000
    assert not initial["control_effects"] and not initial["input_effects"], initial
    allocation, = fixture["operations"]
    assert allocation["operation"] == "AcquireTerminal"
    initial_acquisition = acquisition(allocation["receipt"])
    assert initial_acquisition["process_run_uuid"] == process_run
    assert initial_acquisition["lease_id"] == original_lease["lease_id"]
    assert initial_acquisition["fence"] == original_lease["fence"]
    assert initial_acquisition["lease_expires_at"] == original_lease["expires_at_ms"]
    initial_discovery = discovery(original)
    initial_log = log()
    assert fixture["witness"] in initial_log["text"] and expected_echo not in initial_log["text"]
    record("live_before_expiry", process_before=original, ledger_before=initial, log_before=initial_log,
           initial_acquisition=initial_acquisition, discovery_before=initial_discovery)

    page, host = open_terminal(session, socket, project, process_run)
    command_input = page.get_by_test_id("terminals-pty-input")
    expect(command_input).to_be_enabled()
    command_input.scroll_into_view_if_needed()
    session.capture_viewport("terminal-before-lease-expiry")
    host.scroll_into_view_if_needed()
    page.wait_for_function(
        "() => !!document.querySelector('.terminal-emulator .xterm-rows')?.textContent?.trim()"
    )
    checkpoint = read_ledger(terminal_id, child_pid)
    delay = max(0, original_lease["expires_at_ms"] - checkpoint["now_ms"]) / 1000
    assert delay <= original_lease["ttl_ms"] / 1000
    deadline = time.monotonic() + delay + 0.15
    while (interval := deadline - time.monotonic()) > 0:
        page.wait_for_timeout(min(500, interval * 1000))
    expired = read_ledger(terminal_id, child_pid)
    def expired_projection():
        value = process()
        assert_live(value)
        return value if value.get("lease_id") is None else None

    expired_process = wait_for(expired_projection, "GetProcess still projects an active lease past its deadline")
    assert expired["now_ms"] >= original_lease["expires_at_ms"], expired
    assert same_child(original_identity, expired["pty_child_identity"]), expired
    assert control_lease(expired) == original_lease and expired["session"] == initial["session"], expired
    assert expired_process["control_revision"] == original["control_revision"]
    assert expired_process["resource_fence"] == original["resource_fence"]
    expired_discovery = discovery(expired_process)
    assert log() == initial_log
    expect(command_input).to_be_disabled()
    control_required = page.get_by_text("Contrôle terminal : requis", exact=True)
    expect(control_required).to_be_visible()
    expect(page.get_by_text("Prenez le contrôle pour écrire dans ce terminal.", exact=True)).to_be_visible()
    control_required.scroll_into_view_if_needed()
    session.capture_viewport("terminal-expired-control-required")
    control = page.get_by_role("button", name="Prendre le contrôle", exact=True)
    expect(control).to_be_enabled()
    control.focus()
    session.capture_viewport("terminal-expired-same-child")
    record("expiry_observed", ledger_expired=expired, process_expired=expired_process,
           discovery_expired=expired_discovery, old_expires_at_ms=original_lease["expires_at_ms"])
    if verify_tui:
        from terminal_expiry_tui_readback import review_expired
        tui = review_expired(socket, source, Path(out) / "tui-expired")
        record("native_tui_expiry_observed", tui_expiry=tui)
    record("acquire_intent")
    control.press("Enter")
    acquire = read_call("acquire_terminal")
    record("acquire_response", acquire_exchange=acquire)
    assert acquire["response"]["ok"] and acquire["input"]["expected_revision"] == original["control_revision"], acquire
    acquire_id = acquire["input"]["command_id"]

    def reacquired():
        value = process()
        assert_live(value)
        return value if value["control_revision"] == original["control_revision"] + 1 else None

    renewed = wait_for(reacquired, "AcquireTerminal did not advance control of the same process")
    granted = read_ledger(terminal_id, child_pid, acquire_id)
    fresh_lease = control_lease(granted)
    assert renewed["lease_id"] == fresh_lease["lease_id"] != original_lease["lease_id"]
    assert fresh_lease["fence"] == renewed["resource_fence"] > original_lease["fence"]
    assert fresh_lease["state"] == "held" and original_lease["expires_at_ms"] < fresh_lease["expires_at_ms"]
    assert fresh_lease["owner_id"] == original_lease["owner_id"]
    assert fresh_lease["boot_identity"] == original_lease["boot_identity"]
    assert fresh_lease["daemon_epoch"] == original_lease["daemon_epoch"]
    assert renewed["next_input_seq"] == original["next_input_seq"] == 1
    assert same_child(original_identity, granted["pty_child_identity"]), granted
    observed_transfer, = granted["control_effects"]
    assert observed_transfer["command_id"] == acquire_id and observed_transfer["state"] == "observed"
    assert observed_transfer["next_lease_id"] == fresh_lease["lease_id"]
    assert observed_transfer["previous_lease_id"] == original_lease["lease_id"]
    assert observed_transfer["next_fence"] == fresh_lease["fence"] and observed_transfer["dispatch_id"]
    assert observed_transfer["observation_object_hash"], observed_transfer
    assert granted["receipts"][acquire_id][0]["receipt_id"] == acquire["response"]["value"]["receipt_id"]
    qualified = acquisition(acquire["response"]["value"])
    assert qualified["reused"] and qualified["terminal_id"] == terminal_id, qualified
    assert qualified["process_run_uuid"] == process_run and qualified["lease_id"] == fresh_lease["lease_id"]
    assert qualified["fence"] == fresh_lease["fence"] and qualified["daemon_epoch"] == status["daemon_epoch"]
    assert qualified["lease_expires_at"] == fresh_lease["expires_at_ms"]
    assert qualified["control_revision"] == renewed["control_revision"]
    renewed_discovery = discovery(renewed)
    assert not granted["input_effects"] and log() == initial_log, granted
    expect(command_input).to_be_enabled()
    command_input.scroll_into_view_if_needed()
    record("new_controller_observed", process_granted=renewed, ledger_granted=granted,
           acquisition=qualified, discovery_granted=renewed_discovery)
    session.capture_viewport("terminal-control-reacquired")

    # A separate inert canary on this fixture checks the old lease at the new revision.
    negative_id = str(uuid.uuid4())
    canary = "expired-fence-canary"
    negative = {
        "project_id": project, "aggregate_id": terminal_id,
        "expected_revision": renewed["control_revision"], "command_id": negative_id,
        "payload": {
            "terminal_id": terminal_id, "process_run_uuid": process_run,
            "lease_id": original["lease_id"], "fence": original["resource_fence"],
            "input_seq": renewed["next_input_seq"], "payload_bytes": list(f"{canary}\n".encode()),
        },
    }
    record("old_fence_intent", old_fence_request=negative)
    refused = session.bridge.call("op_send_terminal_input", negative)
    record("old_fence_response", old_fence_response=refused)
    assert not refused["ok"] and refused["error"]["code"] == "StaleFence", refused
    after_refusal = read_ledger(terminal_id, child_pid, negative_id)
    assert not after_refusal["receipts"][negative_id] and not after_refusal["input_effects"], after_refusal
    assert after_refusal["leases"] == granted["leases"] and log() == initial_log, after_refusal
    record("old_fence_refused", ledger_after_refusal=after_refusal)

    command_input.fill(expected_input)
    record("gui_input_intent", input_verbatim=expected_input, expected_echo=expected_echo)
    command_input.press("Enter")
    accepted = read_call("send_terminal_input", exclude=negative_id)
    record("gui_input_response", gui_input_exchange=accepted)
    assert accepted["response"]["ok"], accepted
    sent = accepted["input"]["payload"]
    assert accepted["input"]["expected_revision"] == renewed["control_revision"], accepted
    assert sent["lease_id"] == renewed["lease_id"] and sent["fence"] == renewed["resource_fence"], sent
    assert sent["input_seq"] == renewed["next_input_seq"], sent
    assert bytes(sent["payload_bytes"]).decode() == expected_input + "\n", sent

    def application_output():
        value = log()
        return value if expected_echo in value["text"] else None

    observed_log = wait_for(application_output, "The child did not acknowledge the input")
    assert observed_log["text"].count(expected_echo) == 1 and canary not in observed_log["text"], observed_log

    def observed_input_effect():
        value = read_ledger(terminal_id, child_pid, negative_id, accepted["input"]["command_id"])
        effects = value["input_effects"]
        assert len(effects) <= 1, effects
        return value if effects and effects[0]["state"] == "observed" else None

    after_input = wait_for(observed_input_effect, "No durable observation of the exact GUI input")
    applied, = after_input["input_effects"]
    assert applied["command_id"] == accepted["input"]["command_id"], applied
    assert applied["dispatch_id"] and applied["observation_object_hash"], applied
    assert applied["lease_id"] == renewed["lease_id"] and applied["resource_fence"] == renewed["resource_fence"]
    assert after_input["session"]["input_seq"] == sent["input_seq"], after_input
    record("gui_echo_observed", log_after_input=observed_log, ledger_after_input=after_input)
    host.scroll_into_view_if_needed()
    page.wait_for_function(
        r"""answer => document.querySelector('.terminal-emulator .xterm-rows')?.textContent
            .replace(/\s/gu, '').includes(answer.replace(/\s/gu, ''))""",
        arg=expected_echo,
    )
    measure = page.evaluate(GEOMETRY)
    assert measure["fontSize"] == 30 and measure["documentWidth"] == measure["viewportWidth"] == 320, measure
    assert not any(measure[key] for key in ("overlapRows", "clippedGlyphs", "overlappingGlyphs")), measure
    accented = sum(g["char"] in "Ééêè" for row in measure["measurements"] for g in row["glyphs"])
    assert accented, measure
    session.capture_viewport("terminal-new-fence-echo-320-dark-200")
    disclosure = page.get_by_text("Sortie en texte", exact=True)
    disclosure.focus()
    disclosure.press("Enter")
    expect(page.get_by_label("Journal textuel borné du terminal")).to_contain_text(expected_echo)
    session.capture_viewport("terminal-new-fence-text-equivalent")

    stop = page.get_by_role("button", name="Arrêter le processus", exact=True)
    expect(stop).to_be_enabled()
    stop.focus()
    record("stop_intent", geometry=measure, accented_glyphs=accented)
    stop.press("Enter")
    stopped = read_call("stop_process")
    record("stop_response", stop_exchange=stopped)
    assert stopped["response"]["ok"], stopped

    def retired():
        value = process()
        return value if value["state"] == "exited" else None

    terminal = wait_for(retired, "No exited state observed for this exact PTY")
    assert terminal["process_run_uuid"] == process_run and terminal["terminal_id"] == terminal_id
    assert terminal.get("lease_id") is None and log()["text"] == observed_log["text"]

    def capacity_released():
        rows = query(socket, "SearchEvents", project, {
            "aggregate_id": terminal_id, "event_type": "TerminalCapacityReleased", "page_size": 20,
        })["items"]
        return next((row for row in rows if row["payload"]["process_run_uuid"] == process_run), None)

    release = wait_for(capacity_released, "No capacity release observed for the retired QA PTY")
    expect(page.get_by_role("status", name="État de la session", exact=True)).to_contain_text("Terminé")
    expect(stop).to_be_disabled()
    expect(command_input).to_be_disabled()
    session.capture_viewport("terminal-reacquired-and-exited-320-dark-200")
    final = read_ledger(terminal_id, child_pid)
    assert final["pty_child_identity"] is None and final["session"]["state"] == "exited", final
    assert all(lease["state"] in {"released", "revoked"} for lease in final["leases"]), final
    latest = query(socket, "GetDaemonStatus")
    keys = ("authority_generation", "daemon_instance_id", "daemon_epoch", "stream_id", "mode", "started_at_ms")
    assert all(latest[key] == status[key] for key in keys), latest
    assert len([row for row in session.bridge.calls if "command_id" in row["input"]]) == 4
    record("passed", process_after=terminal, last_capacity_release=release,
           ledger_final=final, runtime_after=latest)
    return result
