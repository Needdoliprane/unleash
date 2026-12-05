"""Read-only representative path through Chromium, GuiAppState and the daemon."""
from browser_runtime import query

def exercise(session, out, socket, url):
    status = query(socket, "GetDaemonStatus")
    session.tab("reports")
    session.page.get_by_role("heading", name="Rapports", exact=True).wait_for()
    session.capture("reports-read-only")
    session.tab("settings")
    session.page.get_by_role("heading", name="Paramètres", exact=True).wait_for()
    session.capture("settings-read-only")
    mutations = [call for call in session.bridge.calls if
        "aggregate_id" in call["input"] and "expected_revision" in call["input"]]
    assert not mutations, mutations
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    return {"read_only": True, "daemon_instance_id": status["daemon_instance_id"],
            "business_commands": len(mutations), "native_calls": len(session.bridge.calls)}
