#!/usr/bin/env python3
"""Exercise a long history and retry a durable failed turn via the real GUI bridge."""

import argparse
import json
import re
import uuid
from pathlib import Path

from playwright.sync_api import expect

from browser_runtime import ARTIFACTS, PROJECT, query, submit
from journey_chat import select_profile, wait_turn, write_result
from journey_profiles_reports import choose_project
from peer_counters import counters

QUESTION = "Combien font 2 + 2 ? Réponds uniquement par le nombre."
MESSAGE_COUNT = 43


def conversation(socket, project, thread_id):
    detail = query(socket, "GetConversation", project, {"conversation_id": thread_id, "page_size": 100})
    assert detail["conversation"]["project_id"] == project
    assert detail["conversation"]["conversation_id"] == thread_id
    assert not detail.get("next_cursor"), detail["conversation"]
    return detail


def seed(socket, out, thread_id, project=PROJECT):
    """Create one isolated synthetic thread with the public mutation and known revisions."""
    thread_id = str(uuid.UUID(thread_id))
    if not out.resolve().is_relative_to(ARTIFACTS):
        raise ValueError("Fixture receipt must remain under the owned evidence directory")
    title = "Recettefil" + thread_id.replace("-", "")[:12]
    journal = {"conversation_id": thread_id, "project_id": project, "title": title, "receipts": []}
    out.mkdir(parents=True, exist_ok=True)
    if (out / "seed.json").exists():
        raise FileExistsError("An existing investigation requires reconciliation before further mutations")
    write_result(out, "seed.json", journal)
    for index in range(MESSAGE_COUNT):
        body = title if index == 0 else f"{title} · Note {index + 1:02d}"
        payload = {"audience": "project", "body": body, "conversation_id": thread_id}
        receipt = submit(socket, "SendHumanMessage", thread_id, index, payload, project)["receipt"]
        journal["receipts"].append({"body": body, "receipt": receipt})
        write_result(out, "seed.json", journal)
        assert receipt["aggregate_id"] == thread_id and receipt["new_revision"] == index + 1, receipt
        assert receipt["state"] == "completed", receipt
    detail = conversation(socket, project, thread_id)
    assert [message["body"] for message in detail["messages"]] == [
        message["body"] for message in journal["receipts"]
    ]
    assert not detail.get("assistant_turns"), detail["conversation"]
    journal["conversation"] = detail
    write_result(out, "seed.json", journal)
    return journal


def message(page, item):
    return page.locator(".chat-message[data-message-id=" + json.dumps(item["message_id"]) + "]")


def open_thread(session, socket, project, detail):
    page = session.page
    choose_project(page, socket, project)
    session.tab("chat")
    title = detail["conversation"]["title"]
    search = page.get_by_role("searchbox", name="Rechercher une conversation", exact=True)
    if not search.is_visible():
        page.get_by_role("button", name="Historique", exact=True).click()
    search.fill(title.split()[0])
    row = page.locator(".chat-history-row").filter(has=page.get_by_text(title, exact=True))
    expect(row).to_have_count(1)
    row.click()
    expect(row).to_have_attribute("aria-pressed", "true")
    expect(page.get_by_role("heading", name=title, exact=True)).to_be_visible()
    return page.get_by_role("group", name="Messages de la conversation", exact=True)


def observe_before(session, socket, conversation_id, project=PROJECT):
    """Capture the missing long-thread tail against the original renderer."""
    detail = conversation(socket, project, conversation_id)
    assert len(detail["messages"]) == MESSAGE_COUNT, detail["conversation"]
    transcript = open_thread(session, socket, project, detail)
    page = session.page
    oldest, newest = detail["messages"][0], detail["messages"][-1]
    expect(transcript.locator("article")).to_have_count(40)
    expect(message(page, oldest)).to_be_visible()
    expect(message(page, newest)).to_have_count(0)
    session.capture_viewport("chat-long-before-first-page")
    next_page = page.get_by_role("button", name="Suite des messages", exact=True)
    next_page.scroll_into_view_if_needed()
    expect(next_page).to_be_in_viewport()
    session.capture_viewport("chat-long-before-old-pagination")
    return {
        "conversation_id": conversation_id,
        "opened_message_count": 40,
        "persisted_message_count": MESSAGE_COUNT,
        "missing_last_message": newest,
    }


def chat_sends(session):
    return [call for call in session.bridge.calls if call["command"] == "op_send_human_message"]


def local_profile(socket, project, profile_id):
    catalog = query(socket, "ListProviderProfiles", project, {"limit": 100})
    row = next(item for item in catalog["profiles"] if item["profile_id"] == profile_id)
    assert row["provider_kind"] == "ollama" and row["data_locality"] == "local_only", row
    profile = query(socket, "GetProviderProfile", project, {
        "profile_id": profile_id, "profile_version": row["profile_version"],
    })
    assert profile["profile_id"] == profile_id and profile["profile_version"] == row["profile_version"], profile
    return profile


def same_peer(before, after, completed_requests):
    for key in ("pid", "proc_start_ticks", "executable_sha256"):
        assert before[key] == after[key], (before, after)
    delta = after["completed_api_chat_requests"] - before["completed_api_chat_requests"]
    assert delta == completed_requests, (before, after)


def reveal_history(session, socket, conversation_id, project):
    page = session.page
    seeded = conversation(socket, project, conversation_id)
    message_count = len(seeded["messages"])
    assert 40 < message_count <= 80, seeded["conversation"]
    transcript = open_thread(session, socket, project, seeded)
    oldest, newest = seeded["messages"][0], seeded["messages"][-1]
    expect(message(page, newest)).to_be_in_viewport()
    expect(message(page, oldest)).to_have_count(0)
    expect(transcript.locator("article")).to_have_count(40)
    session.capture_viewport("chat-long-after-tail-on-open")
    page.get_by_role("button", name="Afficher les messages précédents", exact=True).click()
    expect(transcript).to_be_focused()
    expect(message(page, oldest)).to_be_in_viewport()
    expect(transcript.locator("article")).to_have_count(message_count)
    shown_ids = transcript.locator("article").evaluate_all(
        "articles => articles.map(article => article.dataset.messageId)"
    )
    assert shown_ids == [item["message_id"] for item in seeded["messages"]], shown_ids
    session.capture_viewport("chat-long-after-earlier-messages")
    return seeded, transcript, shown_ids


def reload_thread(session):
    page = session.page
    page.reload(wait_until="domcontentloaded")
    page.wait_for_function("() => document.body.innerText.includes('Connexion locale · connecté')")
    session.tab("chat")


def observe_after(session, socket, conversation_id, project=PROJECT):
    """Verify navigation on the fixed bundle without dispatching a request."""
    seeded, transcript, shown_ids = reveal_history(session, socket, conversation_id, project)
    reload_thread(session)
    expect(message(session.page, seeded["messages"][-1])).to_be_in_viewport()
    expect(message(session.page, seeded["messages"][0])).to_have_count(0)
    expect(transcript.locator("article")).to_have_count(40)
    assert not chat_sends(session)
    width = session.page.evaluate("({viewport: innerWidth, content: document.documentElement.scrollWidth})")
    assert width["content"] <= width["viewport"], width
    session.capture_viewport("chat-long-after-readonly-reload")
    return {"conversation_id": conversation_id, "initial_ids_in_order": shown_ids, "width": width}


def exercise(session, out, socket, conversation_id, profile_id=None, project=PROJECT):
    """Reopen, reveal history, add one new message and reload the exact same thread."""
    page = session.page
    seeded, transcript, shown_ids = reveal_history(session, socket, conversation_id, project)
    assert len(seeded["messages"]) == MESSAGE_COUNT and not seeded.get("assistant_turns"), seeded
    oldest = seeded["messages"][0]

    proof = {"conversation_id": conversation_id, "initial_ids_in_order": shown_ids}
    if profile_id is None:
        body = "Note de qualification ajoutée pendant la consultation"
        receipt = submit(
            socket, "SendHumanMessage", conversation_id, seeded["conversation"]["revision"],
            {"audience": "project", "body": body}, project,
        )["receipt"]
        page.get_by_role("button", name="Actualiser", exact=True).click()
        expect(transcript.get_by_text(body, exact=True)).to_be_visible()
        latest = conversation(socket, project, conversation_id)
        added = latest["messages"][-1]
        assert added["body"] == body and not latest.get("assistant_turns"), latest["conversation"]
        assert not chat_sends(session), "The observer did not submit the synthetic note"
        proof.update({"transport": "cli_fixture_without_model", "receipt": receipt})
    else:
        profile = local_profile(socket, project, profile_id)
        selected, _ = select_profile(session, socket, project, profile_id)
        assert selected["profile_version"] == profile["profile_version"], selected
        page.keyboard.press("Escape")
        composer = page.get_by_role("textbox", name="Votre question", exact=True)
        composer.fill(QUESTION)
        expect(page.get_by_role("button", name="Envoyer", exact=True)).to_be_enabled()
        peer_before = counters()
        write_result(out, "chat-long-intent.json", {
            "conversation_id": conversation_id,
            "project_id": project,
            "conversation_revision": seeded["conversation"]["revision"],
            "question_verbatim": QUESTION,
            "profile": selected,
            "peer_before": peer_before,
            "expected_completed_requests": 1,
        })
        composer.press("Enter")
        expect(composer).to_have_value("", timeout=15000)
        sends = chat_sends(session)
        assert len(sends) == 1, sends
        send = sends[0]
        write_result(out, "chat-long-send-receipt.json", send)
        assert send["response"]["ok"] is True, send
        assert send["input"]["aggregate_id"] == conversation_id, send
        request = send["input"]["payload"]["assistant_request"]
        assert (request["profile_id"], request["profile_version"]) == (
            profile_id, profile["profile_version"]
        ), request
        expect(transcript.get_by_text(QUESTION, exact=True)).to_be_visible(timeout=15000)
        latest, turn, states = wait_turn(session, socket, project, conversation_id, {
            "succeeded", "failed", "cancelled", "outcome_unknown"
        })
        proof.update({
            "transport": "real_local_ollama",
            "profile": selected,
            "question_verbatim": QUESTION,
            "send": send,
            "observed_states": states,
            "turn": turn,
            "peer_before": peer_before,
        })
        write_result(out, "chat-long-observed-turn.json", proof)
        assert turn["state"] == "succeeded", turn
        assert turn["observed_locality"] in ("local", "local_only") and turn["attempt_id"], turn
        added = next(item for item in latest["messages"] if item["message_id"] == turn["response_message_id"])
        assert added["author"] == "assistant", added
        human = next(item for item in latest["messages"] if item["message_id"] == turn["message_id"])
        assert human["body"] == QUESTION, human
        expect(message(page, added)).to_be_in_viewport(timeout=15000)
        expect(message(page, added).get_by_label("Provenance de la réponse")).to_be_visible()
        peer_after = counters()
        same_peer(peer_before, peer_after, 1)
        proof.update({
            "answer_verbatim": added["body"],
            "answer_exactly_four": added["body"].strip() == "4",
            "peer_after_one_answer": peer_after,
        })
        write_result(out, "chat-long-observed-turn.json", proof)
        session.capture_viewport("chat-long-after-real-answer")

    count_before_reload = len(chat_sends(session))
    reload_thread(session)
    expect(message(page, added)).to_be_in_viewport(timeout=15000)
    expect(message(page, oldest)).to_have_count(0)
    expect(transcript.locator("article")).to_have_count(40)
    assert len(chat_sends(session)) == count_before_reload, "Reload submitted a new message"
    restored = conversation(socket, project, conversation_id)
    assert latest["messages"] == restored["messages"], restored["conversation"]
    assert latest.get("assistant_turns") == restored.get("assistant_turns"), restored["conversation"]
    if profile_id is not None:
        expect(message(page, added).get_by_label("Provenance de la réponse")).to_be_visible()
        proof["peer_after_reload"] = counters()
        same_peer(proof["peer_before"], proof["peer_after_reload"], 1)
    session.capture_viewport("chat-long-after-reload")
    proof["conversation_after_reload"] = restored
    write_result(out, "chat-long-result.json", proof)
    return proof


def open_reference_menu(page):
    page.get_by_role("button", name="Ajouter une référence", exact=True).click()
    dialog = page.get_by_role("dialog", name="Ajouter une référence", exact=True)
    dialog.get_by_role("button", name=re.compile("^Afficher les choix")).click()
    return dialog


def attach_project(page, name):
    dialog = open_reference_menu(page)
    option = page.get_by_role("option", name=re.compile(re.escape(name)))
    expect(option).to_have_count(1)
    option.click()
    expect(dialog).not_to_be_visible()


def alternate_workflow(page, socket, project):
    rows = query(socket, "ListWorkflows", project, {"page_size": 100})["items"]
    workflow = next(row for row in rows if row.get("workflow_version_id"))
    reference = ["workflow_version", workflow["workflow_version_id"], None, workflow.get("digest")]
    key = json.dumps(reference, ensure_ascii=False, separators=(",", ":"))
    dialog = open_reference_menu(page)
    option = page.get_by_role("option").and_(page.locator("[data-key=" + json.dumps(key) + "]"))
    expect(option).to_have_count(1)
    name = option.locator("span").first.inner_text()
    option.click()
    expect(dialog).not_to_be_visible()
    return {"id": reference[1], "label": name}


def prepare_retry_draft(page, socket, project, original_body, restores_reference):
    composer = page.get_by_role("textbox", name="Votre question", exact=True)
    composer.fill("Brouillon différent")
    other = alternate_workflow(page, socket, project)
    references = page.get_by_role("list", name="Références jointes", exact=True)
    displaced = references.get_by_text(other["label"], exact=True)
    expect(displaced).to_be_visible()
    page.get_by_role("button", name="Réessayer", exact=True).click()
    expect(composer).to_have_value(original_body)
    expect(references.get_by_role("listitem")).to_have_count(1)
    if restores_reference:
        expect(composer).to_be_focused()
        expect(displaced).to_have_count(0)
        expect(references.locator("span[title=" + json.dumps(project) + "]")).to_be_visible()
    else:
        expect(displaced).to_be_visible()
    return other


def observe_retry_before(session, socket, conversation_id, project=PROJECT):
    """Reopen the same failed message on the older renderer and record the lost reference."""
    page = session.page
    detail = conversation(socket, project, conversation_id)
    turn, = detail["assistant_turns"]
    assert turn["state"] == "failed", turn
    original = next(item for item in detail["messages"] if item["message_id"] == turn["message_id"])
    assert original["attachments"] == [{"kind": "project", "id": project}], original
    open_thread(session, socket, project, detail)
    other = prepare_retry_draft(page, socket, project, original["body"], restores_reference=False)
    assert not chat_sends(session)
    session.capture_viewport("chat-retry-before-other-reference-kept")
    return {"conversation_id": conversation_id, "stale_draft_reference": other, "original": original}


def observe_retry_after(session, socket, conversation_id, project=PROJECT):
    """Reconcile the same already-refused turn in the corrected renderer without a send."""
    page = session.page
    before = conversation(socket, project, conversation_id)
    turn, = before["assistant_turns"]
    assert turn["state"] == "failed" and turn["reason"] == "inference_locality_unknown", turn
    original = next(item for item in before["messages"] if item["message_id"] == turn["message_id"])
    assert original["attachments"] == [{"kind": "project", "id": project}], original
    assert not turn.get("response_message_id"), turn
    open_thread(session, socket, project, before)
    peer_before = counters()
    other = prepare_retry_draft(page, socket, project, original["body"], restores_reference=True)
    peer_after = counters()
    same_peer(peer_before, peer_after, 0)
    assert not chat_sends(session)
    assert before == conversation(socket, project, conversation_id)
    session.capture_viewport("chat-retry-original-reference")
    return {
        "conversation": before,
        "retry_draft_body": original["body"],
        "retry_draft_reference_id": project,
        "displaced_reference": other,
        "new_sends": 0,
        "peer_before": peer_before,
        "peer_after": peer_after,
    }


def exercise_retry(session, out, socket, profile_id, project=PROJECT):
    """A refused local turn prepares the original text and reference without resubmitting."""
    page = session.page
    project_name = choose_project(page, socket, project)
    session.tab("chat")
    profile = local_profile(socket, project, profile_id)
    selected, _ = select_profile(session, socket, project, profile_id)
    assert selected["profile_version"] == profile["profile_version"], selected
    page.keyboard.press("Escape")
    question = "Une question de recette avec référence, suspendue avant la génération."
    composer = page.get_by_role("textbox", name="Votre question", exact=True)
    composer.fill(question)
    attach_project(page, project_name)
    peer_before = counters()
    composer.press("Enter")
    failed = page.get_by_role("region", name="État de la réponse IA", exact=True)
    expect(failed.get_by_text("La réponse n’a pas pu être produite", exact=True)).to_be_visible(timeout=20000)
    sends = chat_sends(session)
    assert len(sends) == 1 and sends[0]["response"]["ok"] is True, sends
    request = sends[0]["input"]
    assert request["payload"]["attachments"] == [{"kind": "project", "id": project}], request
    assert request["payload"]["assistant_request"]["profile_id"] == profile_id, request
    thread_id = request["aggregate_id"]
    detail = conversation(socket, project, thread_id)
    assert len(detail["messages"]) == 1 and detail["messages"][0]["body"] == question, detail
    turn, = detail["assistant_turns"]
    assert turn["state"] == "failed" and turn["reason"] == "inference_locality_unknown", turn
    assert not turn.get("response_message_id"), turn
    peer_after_refusal = counters()
    same_peer(peer_before, peer_after_refusal, 0)
    write_result(out, "chat-retry-refusal.json", {
        "conversation": detail,
        "send": sends[0],
        "peer_before": peer_before,
        "peer_after": peer_after_refusal,
    })
    other = prepare_retry_draft(page, socket, project, question, restores_reference=True)
    session.capture_viewport("chat-retry-original-reference")
    same_peer(peer_before, counters(), 0)
    assert len(chat_sends(session)) == 1, "Preparing the retry submitted a new message"
    assert detail == conversation(socket, project, thread_id), "Preparing the retry mutated the ledger"
    proof = {
        "conversation": detail,
        "retry_draft_body": composer.input_value(),
        "retry_draft_reference_id": project,
        "displaced_reference": other,
        "send_count": 1,
        "peer_before": peer_before,
        "peer_after": counters(),
    }
    write_result(out, "chat-retry-references-result.json", proof)
    return proof


def observe_typed_retry(session, socket, conversation_id, project=PROJECT):
    """Reopen a real failed turn with an exact workflow version and digest in the ledger."""
    page = session.page
    before = conversation(socket, project, conversation_id)
    turn, = before["assistant_turns"]
    assert turn["state"] == "failed" and turn["reason"] == "inference_locality_unknown", turn
    prompt = next(item for item in before["messages"] if item["message_id"] == turn["message_id"])
    reference = next(item for item in prompt["attachments"] if item["kind"] == "workflow_version")
    assert reference["version"] and reference["digest"], reference
    open_thread(session, socket, project, before)
    original_message = message(page, prompt)
    original_message.get_by_text("Références et détails", exact=True).click()
    expect(original_message.get_by_text(reference["id"], exact=True)).to_be_visible()
    expect(original_message.get_by_text(reference["digest"], exact=True)).to_be_visible()
    page.get_by_role("button", name="Réessayer", exact=True).click()
    composer = page.get_by_role("textbox", name="Votre question", exact=True)
    expect(composer).to_have_value(prompt["body"])
    expect(composer).to_be_focused()
    chips = page.get_by_role("list", name="Références jointes", exact=True)
    expect(chips.locator("span[title=" + json.dumps(reference["id"]) + "]")).to_be_visible()
    assert not chat_sends(session)
    assert before == conversation(socket, project, conversation_id)
    session.capture_viewport("chat-retry-exact-workflow-reference")
    return {
        "conversation_id": conversation_id,
        "failed_turn": turn,
        "durable_workflow_reference": reference,
        "draft_restored": composer.input_value(),
        "send_count": 0,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Seed one new long thread through the qualification daemon")
    parser.add_argument("--socket", required=True)
    parser.add_argument("--conversation-id", required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    result = seed(args.socket, args.out, args.conversation_id)
    print(json.dumps({"conversation_id": result["conversation_id"], "messages": len(result["receipts"])}))
