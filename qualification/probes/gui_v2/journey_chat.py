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


def select_profile(session, socket, project, profile_id):
    page = session.page
    rows = query(socket, "ListProviderProfiles", project, {"limit": 100, "after_profile_id": None})["profiles"]
    profile = next(row for row in rows if row["profile_id"] == profile_id)
    page.get_by_role("button", name="Choisir un modèle", exact=False).first.click()
    dialog = page.get_by_role("dialog", name="Choisir un modèle", exact=True)
    field = dialog.get_by_role("combobox", name="Profil de modèle", exact=True)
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


def exercise(session, out, socket, profile_id="00000000-0000-4000-8000-000000000221", project=PROJECT, qualify=True, cancel=True):
    page = session.page
    choose_project(page, socket, project)
    session.tab("chat")
    if page.locator(".chat-transcript").count():
        new_question(page)
    profile, dialog = select_profile(session, socket, project, profile_id)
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
    page.keyboard.press("Escape")
    composer = page.get_by_role("textbox", name="Votre question", exact=True)
    composer.fill("Donne deux idées pour organiser ce projet.")
    composer.press("Shift+Enter")
    composer.press("@")
    references = page.get_by_role("dialog", name="Ajouter une référence", exact=True)
    expect(references).to_be_visible()
    reference = references.get_by_role("combobox", name="Rechercher une référence", exact=True)
    reference.fill("devseed-alpha")
    page.get_by_role("option").filter(has_text="devseed-alpha").first.click()
    expect(references).not_to_be_visible()
    expect(composer).to_have_value("Donne deux idées pour organiser ce projet.\n")
    composer.press("Enter")
    page.locator(".chat-thread").wait_for()
    sent = last_sent(session)
    envelope = sent["input"]
    conversation_id = envelope["aggregate_id"]
    assert envelope["payload"]["assistant_request"]["profile_id"] == profile_id
    assert envelope["payload"]["assistant_request"]["profile_version"] == profile["profile_version"]
    assert any(item["kind"] == "project" and item["id"] == project for item in envelope["payload"]["attachments"])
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
        session.tab("chat")
        new_question(page)
        _, dialog = select_profile(session, socket, project, profile_id)
        dialog.get_by_text("Options de réponse", exact=True).click()
        dialog.get_by_role("spinbutton", name="Longueur maximale de réponse (jetons)", exact=True).fill("4096")
        page.keyboard.press("Escape")
        composer = page.get_by_role("textbox", name="Votre question", exact=True)
        composer.fill("Compte chaque nombre de 1 à 10000, sans t’arrêter et sans résumer. Écris tous les nombres, un par ligne.")
        composer.press("Enter")
        page.locator(".chat-thread").wait_for()
        cancelled_call = last_sent(session)
        cancel_id = cancelled_call["input"]["aggregate_id"]
        expect(page.get_by_role("button", name="Arrêter", exact=True)).to_be_enabled(timeout=15000)
        session.capture("chat-generation-before-stop")
        page.get_by_role("button", name="Arrêter", exact=True).click()
        cancel_detail, cancelled_turn, observed = wait_turn(session, socket, project, cancel_id, {"cancelled", "failed", "outcome_unknown", "succeeded"}, timeout=30)
        assert cancelled_turn["state"] == "cancelled", cancelled_turn
        expect(page.get_by_text("Génération arrêtée", exact=True)).to_be_visible(timeout=15000)
        session.capture("chat-generation-stopped")
        page.get_by_role("button", name="Réessayer", exact=True).click()
        expect(composer).to_have_value("Compte chaque nombre de 1 à 10000, sans t’arrêter et sans résumer. Écris tous les nombres, un par ligne.")
        cancellation = {"conversation": cancel_detail, "states": observed, "send_call": cancelled_call}
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    result = {"profile": profile, "qualification": qualification, "conversation": detail, "observed_states": seen, "send_call": sent, "restored": after_reload, "cancellation": cancellation, "pageerrors": session.errors, "console_errors": session.console_errors}
    write_result(out, "chat-result.json", result)
    return result


def exercise_refusal(session, out, socket, profile_id, project=PROJECT, expected_reason=None):
    page = session.page
    choose_project(page, socket, project)
    session.tab("chat")
    if page.locator(".chat-transcript").count():
        new_question(page)
    profile, _ = select_profile(session, socket, project, profile_id)
    page.keyboard.press("Escape")
    composer = page.get_by_role("textbox", name="Votre question", exact=True)
    question = "Cette demande doit être refusée avant tout appel de modèle."
    composer.fill(question)
    composer.press("Enter")
    expect(page.get_by_text("Le message a été refusé.", exact=True)).to_be_visible(timeout=15000)
    expect(composer).to_have_value(question)
    expect(page.locator('.chat-message[data-assistant="true"]')).to_have_count(0)
    sent = last_sent(session)
    assert sent["response"]["ok"] is False, sent
    error = sent["response"]["error"]
    if expected_reason:
        assert expected_reason in json.dumps(error), error
    session.capture("chat-model-refused")
    result = {"profile": profile, "send_call": sent, "error": error, "draft_preserved": composer.input_value() == question, "pageerrors": session.errors, "console_errors": session.console_errors}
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
