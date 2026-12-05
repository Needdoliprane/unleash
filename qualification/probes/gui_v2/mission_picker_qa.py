"""Exact identity oracle for mission selection; no product state or mutation."""


def require_exact_option(options, mission_id):
    matches = [option for option in options if option.get("key") == mission_id]
    if len(matches) != 1:
        raise AssertionError(f"Expected exactly one option for {mission_id}, got {len(matches)}")
    return matches[0]


def select_exact_mission(session, mission_id):
    page = session.page
    picker = page.get_by_role("combobox", name="Mission", exact=True)
    picker.fill(mission_id)
    picker.press("ArrowDown")
    option = page.locator(f'[role="option"][data-key="{mission_id}"]')
    option.wait_for(state="visible")
    options = page.locator('[role="option"]').evaluate_all(
        "els => els.map(el=>({key:el.dataset.key,text:el.innerText}))"
    )
    require_exact_option(options, mission_id)
    boundary = len(session.bridge.calls)
    option.click()
    page.get_by_text("Périmètre de la mission repris", exact=True).wait_for()
    reads = [call for call in session.bridge.calls[boundary:]
             if call["command"] == "op_search_events"
             and call["input"].get("payload", {}).get("aggregate_id") == mission_id
             and call["response"].get("ok")]
    assert reads, session.bridge.calls[boundary:]
    events = reads[-1]["response"]["value"]["result"]["items"]
    event = next(event for event in events
                 if event["aggregate_id"] == mission_id
                 and event["event_type"] == "MissionAssigned")
    assert event["payload"]["scope_ref"].startswith("sha256:")
    return {"mission_id": mission_id, "options": options,
            "selected_scope": event["payload"]["scope_ref"],
            "selected_event": event, "picker_value": picker.input_value()}
