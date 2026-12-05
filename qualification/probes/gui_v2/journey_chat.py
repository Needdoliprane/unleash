#!/usr/bin/env python3
"""Exercise the chat UI through the real Rust GUI bridge and daemon.

Profile and policy setup belong to the runtime owner. This journey consumes
their exact IDs and never invents model results or authorizations.
"""

import json
from pathlib import Path
import time

from playwright.sync_api import expect

from browser_runtime import PROJECT, query
from journey_profiles_reports import choose_project


def write_result(out, name, data):
    target = Path(out)
    target.mkdir(parents=True, exist_ok=True)
    (target / name).write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n")


def select_profile(session, socket, project, profile_id, expect_default=False):
    page = session.page
    rows = query(socket, "ListProviderProfiles", project, {"limit": 100, "after_profile_id": None})["profiles"]
    profile = next(row for row in rows if row["profile_id"] == profile_id)
    page.get_by_role("button", name="Choisir un modèle", exact=False).first.click()
    dialog = page.get_by_role("dialog", name="Choisir un modèle", exact=True)
    field = dialog.get_by_role("combobox", name="Profil de modèle", exact=True)
    if expect_default:
        expect(field).to_have_value(profile["model"])
        return profile, dialog
    field.click()
    page.get_by_role("button", name="Afficher les choix Profil de modèle", exact=True).click()
    options = page.get_by_role("option")
    options.first.wait_for()
    key = profile["profile_version_ref"]
    matches = [options.nth(index) for index in range(options.count()) if options.nth(index).get_attribute("data-key") == key]
    if matches:
        assert len(matches) == 1
        matches[0].click()
    else:
        candidate = page.get_by_role("option").filter(has_text=profile["model"])
        expect(candidate).to_have_count(1)
        candidate.click()
    expect(field).to_have_value(profile["model"])
    return profile, dialog


def last_sent(session):
    calls = [call for call in session.bridge.calls if call["command"] == "op_send_human_message"]
    assert calls, "No chat command reached the Rust GUI bridge"
    return calls[-1]


def wait_turn(session, socket, project, conversation_id, states, timeout=100):
    deadline = time.monotonic() + timeout
    seen = []
    while time.monotonic() < deadline:
        detail = query(socket, "GetConversation", project, {"conversation_id": conversation_id, "page_size": 100})
        turns = detail.get("assistant_turns", [])
        if turns:
            turn = turns[-1]
            if not seen or seen[-1] != turn["state"]:
                seen.append(turn["state"])
            if turn["state"] in states:
                return detail, turn, seen
        session.page.wait_for_timeout(150)
    raise AssertionError(f"Turn failed to reach {states} within {timeout}s, observed {seen}")


def new_question(page):
    page.get_by_role("button", name="Nouvelle question", exact=True).click()
    expect(page.get_by_role("heading", name="Poser une question", exact=True)).to_be_visible()


def exercise(session, out, socket, profile_id="00000000-0000-4000-8000-000000000221", project=PROJECT, qualify=True, cancel=False, use_default=False, question="Donne deux idées pour organiser ce projet.", max_output_tokens=None):
    page = session.page
    choose_project(page, socket, project)
    session.tab("chat")
    if page.locator(".chat-transcript").count():
        new_question(page)
    profile, dialog = select_profile(session, socket, project, profile_id, expect_default=use_default)
    qualification = None
    if qualify:
        button = dialog.get_by_role("button", name="Qualifier ce modèle", exact=True)
        expect(button).to_be_enabled()
        before = len([call for call in session.bridge.calls if call["command"] == "op_test_provider_profile"])
        button.click()
        deadline = time.monotonic() + 40
        while time.monotonic() < deadline:
            detail = query(socket, "GetProviderProfile", project, {"profile_id": profile_id, "profile_version": profile["profile_version"]})
            latest = detail.get("latest_probe_outcome")
            calls = [call for call in session.bridge.calls if call["command"] == "op_test_provider_profile"]
            if len(calls) > before and latest:
                probe_id = calls[-1]["input"]["aggregate_id"]
                if latest["probe_id"] == probe_id and latest["outcome"] != "pending":
                    assert latest["outcome"] == "succeeded", latest
                    qualification = detail
                    break
            page.wait_for_timeout(100)
        else:
            raise AssertionError("No observed inventory outcome for the UI qualification command")
        expect(dialog.get_by_text("Sonde réussie", exact=True)).to_be_visible()
        session.capture("chat-model-qualified")
    if max_output_tokens is not None:
        dialog.get_by_text("Options de réponse", exact=True).click()
        dialog.get_by_role("spinbutton", name="Longueur maximale de réponse (jetons)", exact=True).fill(str(max_output_tokens))
    page.keyboard.press("Escape")
    composer = page.get_by_role("textbox", name="Votre question", exact=True)
    composer.fill(question)
    composer.press("Shift+Enter")
    composer.press("@")
    references = page.get_by_role("dialog", name="Ajouter une référence", exact=True)
    expect(references).to_be_visible()
    reference = references.get_by_role("combobox", name="Rechercher une référence", exact=True)
    reference.fill("devseed-alpha")
    page.get_by_role("option").filter(has_text="devseed-alpha").first.click()
    expect(references).not_to_be_visible()
    expect(composer).to_have_value(question + "\n")
    composer.press("Enter")
    page.locator(".chat-thread").wait_for()
    sent = last_sent(session)
    envelope = sent["input"]
    conversation_id = envelope["aggregate_id"]
    assert envelope["payload"]["assistant_request"]["profile_id"] == profile_id
    assert envelope["payload"]["assistant_request"]["profile_version"] == profile["profile_version"]
    if max_output_tokens is not None:
        assert envelope["payload"]["assistant_request"].get("max_output_tokens", 512) == max_output_tokens
    assert any(item["kind"] == "project" and item["id"] == project for item in envelope["payload"]["attachments"])
    import hashlib
    write_result(out, "chat-pre-generation-checks.json", {"classification": "real UI gestures verified before generation outcome", "default_selected_without_manual_choice": use_default, "profile": profile, "qualification": qualification, "shift_enter_and_project_reference_verified": True, "send_call": sent, "script_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest()})
    detail, turn, seen = wait_turn(session, socket, project, conversation_id, {"succeeded", "failed", "outcome_unknown"})
    assert turn["state"] == "succeeded", turn
    assert turn["profile_id"] == profile_id and turn["profile_version"] == profile["profile_version"]
    assert turn["model_id"] == profile["model"] and turn["observed_locality"] in ("local", "local_only")
    assert turn["invocation_id"] and turn.get("attempt_id"), turn
    answer = next(message for message in detail["messages"] if message["message_id"] == turn["response_message_id"])
    assert answer["author"] == "assistant" and answer["body"].strip(), answer
    article = page.locator(".chat-message[data-message-id=" + json.dumps(answer["message_id"]) + "]")
    expect(article).to_be_visible(timeout=15000)
    expect(article.get_by_label("Provenance de la réponse", exact=True)).to_be_visible()
    human_selector = ".chat-message[data-message-id=" + json.dumps(turn["message_id"]) + "]"
    expect(page.locator(human_selector).get_by_text("Vous", exact=True)).to_be_visible()
    expect(page.locator(human_selector)).to_have_attribute("data-mine", "true")
    expect(article.locator(".chat-markdown")).to_be_visible()
    article.get_by_role("button", name="Copier la réponse", exact=True).click()
    expect(article.get_by_text("Copié", exact=True)).to_be_visible()
    session.capture("chat-assistant-real")
    page.reload(wait_until="domcontentloaded")
    page.wait_for_function("() => document.body.innerText.includes('Connexion locale · connecté')")
    session.tab("chat")
    restored = page.locator(".chat-message[data-message-id=" + json.dumps(answer["message_id"]) + "]")
    expect(restored).to_be_visible(timeout=15000)
    after_reload = query(socket, "GetConversation", project, {"conversation_id": conversation_id, "page_size": 100})
    assert next(item["body"] for item in after_reload["messages"] if item["message_id"] == answer["message_id"]) == answer["body"]
    expect(restored.get_by_label("Provenance de la réponse", exact=True)).to_be_visible()
    expect(page.locator(human_selector).get_by_text("Vous", exact=True)).to_be_visible()
    expect(page.locator(human_selector)).to_have_attribute("data-mine", "true")
    session.capture("chat-restored-with-provenance")
    before_transform = len([call for call in session.bridge.calls if call["command"] in ("op_create_workflow_draft", "op_draft_workflow_from_intent")])
    restored.get_by_role("button", name="Transformer en workflow", exact=True).click()
    target = page.get_by_role("textbox", name="Que voulez-vous automatiser ?", exact=True)
    expect(target).to_have_value(answer["body"])
    after_transform = len([call for call in session.bridge.calls if call["command"] in ("op_create_workflow_draft", "op_draft_workflow_from_intent")])
    assert before_transform == after_transform, "Transform navigation issued an implicit mutation"
    session.capture("chat-to-workflow-intent")
    cancellation = None
    if cancel:
        cancellation = exercise_cancellation(session, out, socket, profile_id=profile_id, project=project)
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    result = {"profile": profile, "default_selected_without_manual_choice": use_default, "qualification": qualification, "conversation": detail, "observed_states": seen, "send_call": sent, "restored": after_reload, "cancellation": cancellation, "pageerrors": session.errors, "console_errors": session.console_errors}
    write_result(out, "chat-result.json", result)
    return result



def open_conversation(session, socket, project, conversation_id):
    page = session.page
    detail = query(socket, "GetConversation", project, {"conversation_id": conversation_id, "page_size": 100})
    title = detail["conversation"]["title"]
    search = page.get_by_role("searchbox", name="Rechercher une conversation", exact=True)
    if not search.is_visible():
        page.get_by_role("button", name="Historique", exact=True).click()
    import re
    search.fill(" ".join(re.findall(r"\w+", title)[:1]))
    row = page.locator(".chat-history-row").filter(has_text=title)
    expect(row.first).to_be_visible()
    first_message = detail["messages"][0]["message_id"] if detail["messages"] else None
    for index in range(row.count()):
        row.nth(index).click()
        try:
            if first_message:
                expect(page.locator(".chat-message[data-message-id=" + json.dumps(first_message) + "]")).to_be_visible(timeout=2000)
            expect(page.get_by_role("heading", name=title, exact=True)).to_be_visible()
            return detail
        except AssertionError:
            continue
    raise AssertionError(f"Exact conversation {conversation_id} not found among matching history titles")

def exercise_refusal(session, out, socket, profile_id, project=PROJECT, expected_reason=None, conversation_id=None, rejection_stage="command"):
    page = session.page
    choose_project(page, socket, project)
    session.tab("chat")
    before_detail = None
    if conversation_id:
        before_detail = open_conversation(session, socket, project, conversation_id)
    elif page.locator(".chat-transcript").count():
        new_question(page)
    profile, _ = select_profile(session, socket, project, profile_id)
    page.keyboard.press("Escape")
    composer = page.get_by_role("textbox", name="Votre question", exact=True)
    question = "Cette demande doit être refusée avant tout appel de modèle."
    composer.fill(question)
    from peer_counters import counters
    peer_before = counters()
    composer.press("Enter")
    detail = None
    turn = None
    if rejection_stage == "command":
        expect(page.get_by_text("Le message a été refusé.", exact=True)).to_be_visible(timeout=15000)
        expect(composer).to_have_value(question)
        sent = last_sent(session)
        assert sent["response"]["ok"] is False, sent
        error = sent["response"]["error"]
        if expected_reason:
            assert expected_reason in json.dumps(error), error
        if before_detail:
            detail = query(socket, "GetConversation", project, {"conversation_id": conversation_id, "page_size": 100})
            assert [(m["message_id"], m["body"]) for m in detail["messages"]] == [(m["message_id"], m["body"]) for m in before_detail["messages"]]
            assert detail.get("assistant_turns", []) == before_detail.get("assistant_turns", [])
    else:
        assert rejection_stage == "turn"
        expect(page.get_by_text("La réponse n’a pas pu être produite", exact=True)).to_be_visible(timeout=20000)
        sent = last_sent(session)
        assert sent["response"]["ok"] is True, sent
        conversation_id = sent["input"]["aggregate_id"]
        detail, turn, _ = wait_turn(session, socket, project, conversation_id, {"failed", "outcome_unknown", "succeeded"})
        assert turn["state"] == "failed", turn
        assert not turn.get("response_message_id"), turn
        error = turn.get("reason")
        if expected_reason:
            assert expected_reason in json.dumps(turn), turn
        expect(composer).to_have_value("")
        sends_before_retry = len([call for call in session.bridge.calls if call["command"] == "op_send_human_message"])
        page.get_by_role("button", name="Réessayer", exact=True).click()
        expect(composer).to_have_value(question)
        assert len([call for call in session.bridge.calls if call["command"] == "op_send_human_message"]) == sends_before_retry
    expect(page.locator('.chat-message[data-assistant="true"]')).to_have_count(0)
    peer_after = counters()
    assert peer_after["pid"] == peer_before["pid"] and peer_after["proc_start_ticks"] == peer_before["proc_start_ticks"]
    assert peer_after["completed_api_chat_requests"] == peer_before["completed_api_chat_requests"]
    session.capture("chat-model-refused")
    result = {"profile": profile, "real_peer_before": peer_before, "real_peer_after": peer_after, "send_call": sent, "error": error, "conversation_id": conversation_id, "rejection_stage": rejection_stage, "retry_prepares_draft_without_submit": rejection_stage == "turn", "conversation": detail, "turn": turn, "draft_preserved": composer.input_value() == question, "pageerrors": session.errors, "console_errors": session.console_errors}
    assert not session.errors, session.errors
    write_result(out, "chat-refusal-result.json", result)
    return result


def inspect_model_layout(session, out, socket, profile_id="00000000-0000-4000-8000-000000000221", project=PROJECT):
    """Read-only responsive review of the production composer and model popup."""
    from browser_measure import measure

    choose_project(session.page, socket, project)
    session.tab("chat")
    session.capture("chat-composer")
    profile, dialog = select_profile(session, socket, project, profile_id)
    expect(dialog).to_be_visible()
    expect(dialog.get_by_role("button", name="Qualifier ce modèle", exact=True)).to_be_visible()
    deadline = time.monotonic() + 3
    while True:
        bounds = dialog.bounding_box()
        viewport_height = session.page.evaluate("window.innerHeight")
        if bounds["y"] >= 0 and bounds["y"] + bounds["height"] <= viewport_height + 2:
            break
        if time.monotonic() > deadline:
            raise AssertionError(bounds)
        session.page.wait_for_timeout(100)
    session.capture("chat-model")
    options = dialog.get_by_text("Options de réponse", exact=True)
    options.focus()
    options.press("Enter")
    limit = dialog.get_by_role("spinbutton", name="Longueur maximale de réponse (jetons)", exact=True)
    limit.focus()
    expect(limit).to_be_focused()
    expect(limit).to_be_visible()
    session.capture("chat-model-keyboard-options")
    metrics = measure(session.page)
    assert metrics["scrollWidth"] <= metrics["innerWidth"], metrics
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    return {"profile": profile, "measure": metrics}


def exercise_cancellation(session, out, socket, profile_id="00000000-0000-4000-8000-000000000221", project=PROJECT, max_output_tokens=4096):
    """Last exclusive model journey: stop a real running invocation."""
    page = session.page
    choose_project(page, socket, project)
    session.tab("chat")
    new_question(page)
    _, dialog = select_profile(session, socket, project, profile_id)
    dialog.get_by_text("Options de réponse", exact=True).click()
    dialog.get_by_role("spinbutton", name="Longueur maximale de réponse (jetons)", exact=True).fill(str(max_output_tokens))
    page.keyboard.press("Escape")
    composer = page.get_by_role("textbox", name="Votre question", exact=True)
    composer.fill("Compte chaque nombre de 1 à 10000, sans t’arrêter et sans résumer. Écris tous les nombres, un par ligne.")
    composer.press("Enter")
    page.locator(".chat-thread").wait_for()
    cancelled_call = last_sent(session)
    cancel_id = cancelled_call["input"]["aggregate_id"]
    stop_button = page.get_by_role("button", name="Arrêter", exact=True)
    expect(stop_button).to_be_enabled(timeout=15000)
    # A full-page screenshot can outlast an in-flight reply on a warm local model.
    stop_control = stop_button.evaluate("(button) => ({label: button.textContent.trim(), enabled: !button.disabled})")
    _, running_turn, before_stop_states = wait_turn(session, socket, project, cancel_id, {"running"}, timeout=30)
    assert running_turn["state"] == "running"
    from browser_runtime import observe_chat_dispatch
    dispatch = None
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        dispatch = observe_chat_dispatch(socket, cancel_id)
        if dispatch:
            break
        page.wait_for_timeout(50)
    assert dispatch, "No durable dispatch was observed before stop"
    stop_button.click()
    cancel_detail, cancelled_turn, observed = wait_turn(session, socket, project, cancel_id, {"cancelled", "failed", "outcome_unknown", "succeeded"}, timeout=30)
    assert cancelled_turn["state"] == "outcome_unknown", cancelled_turn
    assert cancelled_turn.get("response_message_id") is None, cancelled_turn
    expect(page.get_by_text("Résultat de génération inconnu", exact=True)).to_be_visible(timeout=15000)
    expect(page.get_by_role("button", name="Réessayer", exact=True)).to_have_count(0)
    session.capture("chat-generation-interrupted-unknown")
    sends_before = len([call for call in session.bridge.calls if call["command"] == "op_send_human_message"])
    page.reload(wait_until="domcontentloaded")
    page.wait_for_function("() => document.body.innerText.includes('Connexion locale · connecté')")
    session.tab("chat")
    expect(page.get_by_text("Résultat de génération inconnu", exact=True)).to_be_visible(timeout=15000)
    page.wait_for_timeout(1200)
    assert len([call for call in session.bridge.calls if call["command"] == "op_send_human_message"]) == sends_before
    restored = query(socket, "GetConversation", project, {"conversation_id": cancel_id, "page_size": 100})
    assert restored["assistant_turns"][-1]["state"] == "outcome_unknown"
    assert restored["assistant_turns"][-1]["attempt_id"] == cancelled_turn["attempt_id"]
    session.capture("chat-generation-unknown-restored")
    stop_calls = [call for call in session.bridge.calls if call["command"] == "op_request_interruption"]
    assert len(stop_calls) == 1, stop_calls
    assert stop_calls[0]["input"]["aggregate_id"] == cancelled_turn["invocation_id"]
    cancellation = {"conversation": cancel_detail, "states": observed, "send_call": cancelled_call, "interruption_call": stop_calls[0], "before_stop_states": before_stop_states, "stop_control_before_dispatch_check": stop_control, "durable_dispatch_before_stop": dispatch, "restored": restored}
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    write_result(out, "chat-cancellation-result.json", cancellation)
    return cancellation


def exercise_forbidden_contract(session, out, socket, conversation_id, profile_id="00000000-0000-4000-8000-000000000221", project=PROJECT):
    """Contract test through the public native GUI operation, without UI fabrication."""
    import uuid

    choose_project(session.page, socket, project)
    session.tab("chat")
    before = open_conversation(session, socket, project, conversation_id)
    profile = next(row for row in query(socket, "ListProviderProfiles", project, {"limit": 100, "after_profile_id": None})["profiles"] if row["profile_id"] == profile_id)
    command_id = str(uuid.uuid4())
    envelope = {"command_id": command_id, "aggregate_id": conversation_id, "project_id": project, "expected_revision": before["conversation"]["revision"], "payload": {"body": "Le contrat forbidden doit refuser tout appel modèle.", "audience": "project", "assistant_request": {"profile_id": profile_id, "profile_version": profile["profile_version"], "model_policy": "forbidden"}}}
    from peer_counters import counters
    peer_before = counters()
    result = session.page.evaluate("""async input => {
      try { return {ok:true,value:await window.__TAURI_INTERNALS__.invoke('op_send_human_message',{input})}; }
      catch(error) { return {ok:false,error}; }
    }""", envelope)
    assert result["ok"] is False, result
    assert "forbidden" in json.dumps(result, ensure_ascii=False).lower(), result
    after = query(socket, "GetConversation", project, {"conversation_id": conversation_id, "page_size": 100})
    assert [(m["message_id"], m["body"]) for m in after["messages"]] == [(m["message_id"], m["body"]) for m in before["messages"]], (before, after)
    assert after.get("assistant_turns", []) == before.get("assistant_turns", []), (before, after)
    peer_after = counters()
    assert peer_after["pid"] == peer_before["pid"] and peer_after["proc_start_ticks"] == peer_before["proc_start_ticks"]
    assert peer_after["completed_api_chat_requests"] == peer_before["completed_api_chat_requests"]
    session.capture("chat-contract-forbidden-existing-thread")
    observation = {"classification": "public GUI operation contract test; not a composer gesture or fabricated feedback", "real_peer_before": peer_before, "real_peer_after": peer_after, "command": envelope, "response": result, "conversation_before": before, "conversation_after": after, "pageerrors": session.errors, "console_errors": session.console_errors}
    write_result(out, "chat-forbidden-contract-result.json", observation)
    return observation


def review_restored_attribution(session, out, socket, conversation_id, project=PROJECT, expand_provenance=False):
    """Read the existing real conversation twice; never trigger inference."""
    page = session.page
    choose_project(page, socket, project)
    session.tab("chat")
    detail = open_conversation(session, socket, project, conversation_id)
    status = query(socket, "GetDaemonStatus", None, {})
    operator_uid = status["owner_uid"]
    assert isinstance(operator_uid, int)
    principal = f"uid:{operator_uid}"
    own = next(item for item in detail["messages"] if item["author"] == principal)
    selector = ".chat-message[data-message-id=" + json.dumps(own["message_id"]) + "]"
    article = page.locator(selector)
    expect(article.get_by_text("Vous", exact=True)).to_be_visible()
    expect(article).to_have_attribute("data-mine", "true")
    session.capture("chat-owner-before-reload")
    page.reload(wait_until="domcontentloaded")
    page.wait_for_function("() => document.body.innerText.includes('Connexion locale · connecté')")
    session.tab("chat")
    article = page.locator(selector)
    expect(article.get_by_text("Vous", exact=True)).to_be_visible(timeout=15000)
    expect(article).to_have_attribute("data-mine", "true")
    session.capture("chat-owner-after-reload")
    expanded_turn = None
    if expand_provenance:
        expanded_turn = next(turn for turn in detail["assistant_turns"] if turn["state"] == "succeeded" and turn.get("response_message_id"))
        response = page.locator(".chat-message[data-message-id=" + json.dumps(expanded_turn["response_message_id"]) + "]")
        provenance = response.get_by_label("Provenance de la réponse", exact=True)
        provenance.get_by_text("Provenance complète", exact=True).click()
        expect(provenance.get_by_text(expanded_turn["invocation_id"], exact=True)).to_be_visible()
        expect(provenance.get_by_text(expanded_turn["attempt_id"], exact=True)).to_be_visible()
        assert expanded_turn["profile_id"] in provenance.inner_text()
        assert "version " + str(expanded_turn["profile_version"]) in provenance.inner_text()
        session.capture("chat-provenance-expanded-after-reload")
    assert not [call for call in session.bridge.calls if call["command"] == "op_send_human_message"]
    observation = {"conversation_id": conversation_id, "message_id": own["message_id"], "author": own["author"], "operator_uid": operator_uid, "source": "authenticated local daemon GetDaemonStatus.owner_uid", "before_after_label": "Vous", "before_after_data_mine": True, "expanded_provenance_turn": expanded_turn, "inference_triggered": False}
    write_result(out, "chat-restored-attribution-result.json", observation)
    return observation


def review_provenance_accessibility(session, out, socket, conversation_id, project=PROJECT):
    from browser_measure import contrast_text, measure
    detail = review_restored_attribution(session, out, socket, conversation_id, project, True)
    turn = detail["expanded_provenance_turn"]
    selector = ".chat-message[data-message-id=" + json.dumps(turn["response_message_id"]) + "] .chat-provenance details"
    panel = session.page.locator(selector)
    shell = session.page.locator(".app-shell")
    if shell.get_attribute("data-theme") != session.theme:
        session.page.get_by_test_id("theme-toggle").click()
    assert shell.get_attribute("data-theme") == session.theme
    summary = panel.locator("summary")
    summary.focus()
    session.page.keyboard.press("Enter")
    assert panel.get_attribute("open") is None
    session.page.keyboard.press("Enter")
    assert panel.get_attribute("open") is not None
    expect(summary).to_be_focused()
    keyboard_measure = measure(session.page)
    panel.scroll_into_view_if_needed()
    session.capture("chat-provenance-200-full")
    value_captures = []
    for index, value in enumerate(panel.locator("dd").all()):
        value.scroll_into_view_if_needed()
        session.capture(f"chat-provenance-value-{index + 1}")
        session.page.screenshot(path=str(out / f"chat-provenance-viewport-value-{index + 1}.png"), full_page=False)
        value_captures.append({"text":value.inner_text(),"screenshot":f"chat-provenance-value-{index + 1}.png"})
    session.page.context.grant_permissions(["clipboard-read", "clipboard-write"])
    summary.focus()
    session.page.keyboard.press("Meta+a")
    selected = session.page.evaluate("() => window.getSelection().toString()")
    session.page.keyboard.press("Meta+c")
    clipboard = session.page.evaluate("() => navigator.clipboard.readText()")
    expected_values = [value.inner_text() for value in panel.locator("dd").all()]
    for value in expected_values:
        assert value in selected, (value,selected)
        assert value in clipboard, (value,clipboard)
    session.page.keyboard.press("ArrowRight")
    session.page.evaluate("() => window.getSelection().removeAllRanges()")
    keyboard_copy = {"method":"Keyboard Enter collapses/reopens native details; Meta+A then Meta+C copies rendered page text including complete provenance values. Browser clipboard read-back, no per-value copy control claimed.","expected_values":expected_values,"all_values_in_selection":True,"all_values_in_clipboard":True,"clipboard_length":len(clipboard),"focus_measure":keyboard_measure.get("focusIndicator")}

    panel.screenshot(path=str(out / "chat-provenance-panel.png"))
    contrast = contrast_text(session.page, selector + " dd", minimum=4.5)
    geometry = panel.locator("dd").evaluate_all("els => els.map(el => ({text:el.textContent,scrollWidth:el.scrollWidth,clientWidth:el.clientWidth,rect:el.getBoundingClientRect().toJSON(),overflow:getComputedStyle(el).overflow,textOverflow:getComputedStyle(el).textOverflow}))")
    assert contrast["samples"] and all(sample["passed"] for sample in contrast["samples"]), contrast
    assert not contrast["skipped"], contrast
    assert all(value["scrollWidth"] <= value["clientWidth"] and value["rect"]["x"] >= 0 and value["rect"]["right"] <= session.width for value in geometry), geometry
    assert not [call for call in session.bridge.calls if call["command"] == "op_send_human_message"]
    observation = {"restored":detail,"contrast":contrast,"values":geometry,"measure":measure(session.page),"copy_buttons":panel.get_by_role("button").all_text_contents(),"keyboard_copy":keyboard_copy,"value_captures":value_captures,"inference_triggered":False}
    write_result(out,"chat-provenance-accessibility.json",observation)
    return observation
