"""Prepared GUI-only resume qualification; run creation is opt-in under runtime lease."""

import json
import re
import time
from pathlib import Path
from browser_runtime import PROJECT, query
from journey_draft_csv import wait_command
from mission_picker_qa import require_exact_option, select_exact_mission

FORBIDDEN = {
    "op_import_automation_data",
    "op_validate_automation_data",
    "op_create_automation_draft",
    "op_publish_automation_version",
    "op_assign_mission",
    "op_apply_guided_setup",
}


def assert_validation_binding(revision, report, version_id, mode, policy):
    assert isinstance(report, dict)
    assert revision.get("validation_report_id")
    assert report["schema_version"] == 1
    assert report["evaluation_report_id"] == revision["validation_report_id"]
    assert report["subject_kind"] == "automation_data_revision"
    assert report["subject_id"] == revision["data_revision_id"]
    assert (
        report["result"] == "valid" and report["judge_policy"] == "deterministic.csv.v1"
    )
    assert re.fullmatch(r"sha256:[0-9a-f]{64}", report["content_hash"])
    assert isinstance(report["created_at_ms"], int) and report["created_at_ms"] >= 0
    binding = report["validated_binding"]
    assert isinstance(binding, dict) and binding["schema_version"] == 1
    assert binding["automation_version_id"] == version_id
    assert binding["automation_mode"] == mode and binding["model_policy"] == policy


def mutations(session):
    return [
        call for call in session.bridge.calls if "command_id" in call.get("input", {})
    ]


def catalog_has_version(calls, entry_id, entry_version):
    return any(
        call["command"] == "op_search_automations"
        and call["response"].get("ok")
        and any(
            item.get("automation_id") == entry_id
            and item.get("version") == entry_version
            and item.get("status") == "published"
            for item in call["response"]["value"]["result"].get("items", [])
        )
        for call in calls
    )


def exercise(
    session,
    out,
    socket,
    url,
    *,
    data_revision_id,
    automation_version_id,
    mission_id,
    entry_id,
    entry_version,
    automation_digest,
    expected_summary,
    automation_mode="replay",
    model_policy="forbidden",
    create_run=False,
    verify_version_label=False,
):
    assert type(create_run) is bool, "create_run must be an explicit JSON boolean"
    assert isinstance(expected_summary, dict) and expected_summary
    assert isinstance(entry_version, int) and entry_version > 0
    out = Path(out)
    page = session.page
    result = {"status": "running", "create_run_requested": create_run, "cases": {}}

    def persist():
        (out / "csv-gui-resume.json").write_text(
            json.dumps(result, ensure_ascii=False, indent=2) + "\n"
        )

    persist()
    session.tab("automations")
    page.get_by_text(
        "Préparer les données CSV et évaluer une automatisation", exact=True
    ).click()
    deadline = time.monotonic() + 10
    while not catalog_has_version(session.bridge.calls, entry_id, entry_version):
        assert time.monotonic() < deadline, (
            "Exact published version absent from public catalog"
        )
        page.wait_for_timeout(50)
    session.wait_view()
    version = page.get_by_role("combobox", name="Version à examiner", exact=True)
    # At narrow widths, place the field in view before opening the popover.
    # Otherwise the first navigation key also scrolls the off-screen anchor.
    version.evaluate("el => el.scrollIntoView({block:'center', inline:'nearest', behavior:'instant'})")
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    version.click()
    page.keyboard.press("ArrowDown")
    page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
    option = page.locator(f'[role="option"][data-key="{entry_id}@{entry_version}"]')
    option.wait_for(state="visible")
    require_exact_option(
        page.locator('[role="option"]').evaluate_all(
            "els=>els.map(e=>({key:e.dataset.key,text:e.innerText}))"
        ),
        entry_id + "@" + str(entry_version),
    )
    exact_key = f"{entry_id}@{entry_version}"
    option_id = option.get_attribute("id")
    assert option_id, exact_key
    for _ in range(page.locator('[role="option"]').count() + 1):
        if version.get_attribute("aria-activedescendant") == option_id:
            break
        page.keyboard.press("ArrowDown")
    assert version.get_attribute("aria-activedescendant") == option_id, exact_key
    page.keyboard.press("Enter")
    deadline = time.monotonic() + 10
    while True:
        selected = [
            call for call in session.bridge.calls
            if call["command"] == "op_get_automation_version"
            and call["input"].get("payload") == {"entry_id": entry_id, "version": entry_version}
            and call["response"].get("ok")
        ]
        if selected:
            projection = selected[-1]["response"]["value"]["result"]
            assert projection["automation_version_id"] == automation_version_id
            assert projection["content_hash"] == automation_digest
            break
        assert time.monotonic() < deadline, "No read of the version selected with the keyboard"
        page.wait_for_timeout(50)
    result["cases"]["catalog_keyboard"] = {
        "status": "satisfied",
        "method": "ArrowDown and Enter",
        "option": exact_key,
        "projection": projection,
    }
    if verify_version_label:
        summary = page.locator(".csv-version-picker > .smart-field-description")
        summary.wait_for(state="attached")
        label = f"{version.input_value()} · Version {entry_version}"
        assert summary.text_content() == label, label
        version.evaluate("el => el.blur()")
        input_fit = version.evaluate("""el => {
            const style = getComputedStyle(el);
            const canvas = document.createElement('canvas').getContext('2d');
            canvas.font = `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
            const padding = parseFloat(style.paddingLeft) + parseFloat(style.paddingRight);
            const letterSpacing = parseFloat(style.letterSpacing) || 0;
            return {
                textWidth: canvas.measureText(el.value).width + Math.max(0, el.value.length - 1) * letterSpacing,
                availableWidth: el.clientWidth - padding,
                textOverflow: style.textOverflow,
                clientWidth: el.clientWidth,
                scrollWidth: el.scrollWidth,
            };
        }""")
        input_fit["full_value_fits"] = input_fit["textWidth"] <= input_fit["availableWidth"] + 1
        width = page.viewport_size["width"]
        details = {"label": label, "width": width, "input_fit": input_fit}
        if width < 768:
            summary.wait_for(state="visible")
            summary.scroll_into_view_if_needed()
            geometry = summary.evaluate("""el => {
                const range = document.createRange();
                range.selectNodeContents(el);
                const box = el.getBoundingClientRect();
                return {
                    clientWidth: el.clientWidth,
                    scrollWidth: el.scrollWidth,
                    fragments: [...range.getClientRects()].map(rect => ({
                        width: rect.width,
                        leftClearance: rect.left - box.left,
                        rightClearance: box.right - rect.right,
                    })),
                };
            }""")
            assert 0 < geometry["clientWidth"] and geometry["scrollWidth"] <= geometry["clientWidth"] + 1
            assert geometry["fragments"] and all(
                item["width"] > 0 and item["leftClearance"] >= -1 and item["rightClearance"] >= -1
                for item in geometry["fragments"]
            ), geometry
            details["geometry"] = geometry
        else:
            summary.wait_for(state="hidden")
            assert input_fit["full_value_fits"], input_fit
            details["summary_hidden"] = True
            version.scroll_into_view_if_needed()
        session.capture_viewport("resume-catalog-version-selected")
        result["cases"]["version_label"] = {"status": "satisfied", **details}
    persist()
    page.get_by_text("Reprendre une révision CSV enregistrée", exact=True).click()
    ref = page.get_by_role(
        "textbox", name="Référence de révision CSV enregistrée", exact=True
    )
    read = page.get_by_role("button", name="Relire et vérifier la révision", exact=True)

    # Public negative: missing identity never authorizes preparation or emits a command.
    ref.fill("dr-" + "0" * 64)
    read.click()
    error = page.get_by_test_id("csv-restore-error")
    error.wait_for()
    assert not page.get_by_test_id("csv-restored-revision").count()
    assert not page.get_by_text("Préparer une exécution", exact=True).count()
    assert not mutations(session)
    result["cases"]["unknown_revision"] = {
        "status": "satisfied",
        "error": error.inner_text(),
    }
    session.capture("resume-unknown-revision-refused")
    persist()

    # Durable positive read: no repeat import or validation command.
    ref.fill(data_revision_id)
    read.click()
    restored = page.get_by_test_id("csv-restored-revision")
    restored.wait_for()
    assert not mutations(session)
    reads = [
        call
        for call in session.bridge.calls
        if call["command"] == "op_get_automation_data_revision"
        and call["input"]["payload"].get("data_revision_id") == data_revision_id
        and call["response"].get("ok")
    ]
    assert reads
    (out / "csv-validation-envelope.json").write_text(
        json.dumps(reads[-1]["response"]["value"], ensure_ascii=False, indent=2) + "\n"
    )
    revision = reads[-1]["response"]["value"]["result"]
    assert (
        revision["data_revision_id"] == data_revision_id
        and revision["row_count"] == expected_summary["left_row_count"]
    )
    assert revision.get("validation_report_id")
    report = revision.get("validation_report")
    assert_validation_binding(
        revision, report, automation_version_id, automation_mode, model_policy
    )
    assert not any(
        call["command"] == "op_get_evaluation_report" for call in session.bridge.calls
    )
    details = page.get_by_text("Détails de la révision", exact=True)
    details.click()
    details.press("Tab")
    reference = page.get_by_role(
        "textbox", name="Référence de la révision CSV", exact=True
    )
    assert reference.input_value() == data_revision_id
    reference_control = reference.evaluate(
        "el => ({readonly:el.readOnly, focused:el===document.activeElement, "
        "start:el.selectionStart, end:el.selectionEnd, value:el.value})"
    )
    assert reference_control["readonly"] and reference_control["focused"]
    assert reference_control["start"] == 0
    assert reference_control["end"] == len(data_revision_id)
    session.capture("resume-exact-reference-keyboard-selected")
    details.click()
    result["cases"]["durable_read"] = {
        "status": "satisfied",
        "revision": revision,
        "validation_report": report,
        "reference_control": reference_control,
        "ui": restored.inner_text(),
    }
    session.capture("resume-durable-revision-verified")
    persist()

    # Public negative: local editor divergence must not reuse the sealed proof.
    editor = page.get_by_role("textbox", name="Contenu CSV à éditer", exact=True)
    pristine = editor.input_value()
    editor.fill(pristine + "\n")
    assert not page.get_by_test_id("csv-restored-revision").count()
    assert not page.get_by_text("Préparer une exécution", exact=True).count()
    reads_before = len(session.bridge.calls)
    read.click()
    error.wait_for()
    assert "Le brouillon CSV a été modifié" in error.inner_text()
    assert not any(
        c["command"] == "op_get_automation_data_revision"
        for c in session.bridge.calls[reads_before:]
    )
    assert not mutations(session)
    result["cases"]["dirty_editor"] = {
        "status": "satisfied",
        "error": error.inner_text(),
    }
    session.capture("resume-dirty-editor-refused")
    editor.fill(pristine)
    read.click()
    restored.wait_for()
    persist()

    if not create_run:
        result["status"] = "passed_read_only"
        persist()
        return result

    # Exactly one intentional GUI creation, only when runner explicitly passes true.
    page.get_by_text("Préparer une exécution", exact=True).click()
    selection = select_exact_mission(session, mission_id)
    assert selection["selected_event"]["aggregate_revision"] == 1
    session.capture("resume-exact-mission-before-create")
    boundary = len(session.bridge.calls)
    (out / "gui-create-intent.json").write_text(
        json.dumps(
            {
                "data": data_revision_id,
                "automation": automation_version_id,
                "mission": mission_id,
                "selection": selection,
                "submission_policy": "one GUI submit; reconcile exact run on unknown; never automatically retry",
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n"
    )
    page.get_by_role("button", name="Préparer l’exécution", exact=True).click()
    created = wait_command(session, "create_run", boundary)
    (out / "gui-create-response.json").write_text(json.dumps(created, indent=2) + "\n")
    run_id = created["input"]["aggregate_id"]
    payload = created["input"]["payload"]
    assert (
        payload["mission_id"] == mission_id
        and payload["scope_ref"] == selection["selected_scope"]
    )
    assert (
        payload["source"]["kind"] == "automation_version"
        and payload["source"]["id"] == automation_version_id
    )
    assert (
        payload["source"]["version"] == entry_version
        and payload["source"]["automation_mode"] == automation_mode
        and payload["source"]["data_revision_ref"] == data_revision_id
    )
    assert payload["source"]["digest"] == automation_digest
    prepared = query(socket, "GetRun", PROJECT, {"run_id": run_id})
    assert prepared["automation"]["data_revision_id"] == data_revision_id
    result["cases"]["gui_prepared"] = {
        "status": "satisfied",
        "run": prepared,
        "submission": created,
        "selection": selection,
    }
    persist()
    page.get_by_role("button", name="Consulter le run créé", exact=True).click()
    session.capture("resume-gui-created-run")
    boundary = len(session.bridge.calls)
    page.get_by_role("button", name="Démarrer le run", exact=True).click()
    started = wait_command(session, "start_run", boundary)
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        terminal = query(socket, "GetRun", PROJECT, {"run_id": run_id})
        (out / "latest-run.json").write_text(json.dumps(terminal, indent=2) + "\n")
        if terminal["state"] in ("succeeded", "failed", "blocked", "cancelled"):
            break
        page.wait_for_timeout(250)
    assert terminal["state"] == "succeeded", terminal
    assert terminal["plan"] == prepared["plan"]
    assert (
        terminal["automation"]["data_revision_id"] == data_revision_id
        and terminal["automation"]["automation_version_id"] == automation_version_id
    )
    reports = [
        action["outputs"]
        for action in terminal.get("replay_actions", [])
        if action.get("action_type") == "demo.data.reconcile"
        and action.get("state") == "observed_success"
    ]
    assert len(reports) == 1
    report = reports[0]
    assert (
        report["data_revision_id"] == data_revision_id
        and report["report_complete"]
        and report["all_matched"] is False
        and report["mutation_count"] == 0
    )
    for key, expected in expected_summary.items():
        assert report["summary"].get(key) == expected, (key, report["summary"])
    page.get_by_role("button", name="Actualiser le run", exact=True).click()
    page.get_by_test_id("csv-run-report").wait_for()
    session.capture("resume-gui-run-result")
    assert not any(call["command"] in FORBIDDEN for call in mutations(session))
    assert sum(call["command"] == "op_create_run" for call in mutations(session)) == 1
    assert sum(call["command"] == "op_start_run" for call in mutations(session)) == 1
    assert not session.errors and not session.console_errors
    result["cases"]["gui_execution"] = {
        "status": "satisfied",
        "run": terminal,
        "outputs": report,
        "start": started,
    }
    result["status"] = "passed"
    persist()
    return result
