#!/usr/bin/env python3
"""Read the sealed CSV validation through public CLI/TUI; prepare without submitting."""

import argparse
import hashlib
import importlib
import json
import os
import re
from pathlib import Path
import struct
import sys
import termios
import time


def focused_field_value(screen, label):
    match = re.search(r">[ \t]*" + re.escape(label) + r"\*?:[ \t]*([^│|\r\n]*)", screen)
    assert match is not None, f"Focused form field not observed: {label}"
    return match.group(1).rstrip()


def visible_field_value(screen, label, expected):
    visible = focused_field_value(screen, label)
    if visible != expected:
        assert visible.startswith("<") or visible.endswith(">"), (
            label,
            visible,
            expected,
        )
        fragment = visible.removeprefix("<").removesuffix(">")
        assert fragment and fragment in expected, (label, visible, expected)
    return visible


def wait_for_field(
    read_screen,
    pump,
    label,
    expected=None,
    *,
    editing=False,
    timeout=10,
    clock=time.monotonic,
):
    """Drain output until the focused value and actual edit mode are observed."""
    deadline = clock() + timeout
    last = "No frame"
    while True:
        text = read_screen()
        try:
            visible = focused_field_value(text, label)
            active = "SAISIE ACTIVE" in text
            assert active == editing, "Field edit mode has not settled"
            if editing:
                assert visible == "_", "The field is not empty yet"
            else:
                assert "Tab/Haut/Bas: champ" in text, "Form navigation footer absent"
                if expected is not None:
                    visible = visible_field_value(text, label, expected)
            return text, visible
        except AssertionError as error:
            last = str(error)
        assert clock() < deadline, f"Timed out waiting for {label}: {last}"
        pump(0.1)


def clear_key_count(visible):
    """Count only a complete visible value; a clipped value keeps a bounded fallback."""
    if visible.startswith("<") or visible.endswith(">"):
        return 256
    return len(visible)


def csv_panel_lines(screen):
    """Extract the bordered CSV pane, excluding timeline and notifications."""
    lines = screen.splitlines()
    title = "Brouillon Workflow & Données CSV"
    headers = [(i, line) for i, line in enumerate(lines) if title in line]
    assert len(headers) == 1, "Expected the actual Brouillons/CSV pane"
    row, header = headers[0]
    title_start = header.index(title)
    left = max(header.rfind(corner, 0, title_start) for corner in "┌╭┏╔+")
    right_edges = [
        pos
        for corner in "┐╮┓╗+"
        if (pos := header.find(corner, title_start + len(title))) >= 0
    ]
    assert left >= 0 and right_edges, "CSV pane borders must be visible"
    right = min(right_edges)
    body = []
    for line in lines[row + 1 :]:
        assert len(line) > right, "CSV pane capture must retain both borders"
        if line[left] in "└╰┗╚+" and line[right] in "┘╯┛╝+":
            return body
        assert line[left] in "│┃║|" and line[right] in "│┃║|", (
            "CSV pane boundary changed before its bottom border"
        )
        body.append(line[left + 1 : right].rstrip())
    raise AssertionError("CSV pane bottom border not observed")


def compact(text):
    return "".join(text.split())


def main():
    parser = argparse.ArgumentParser()
    for name in ("config", "binary", "socket", "project", "data-revision", "out"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--recipes", default=str(Path(__file__).resolve().parent))
    parser.add_argument("--entry-id", required=True)
    parser.add_argument("--mission", required=True)
    parser.add_argument("--scope-ref", required=True)
    parser.add_argument("--version", required=True, type=int)
    parser.add_argument(
        "--other-project",
        help="Existing authorized project B for the optional read-only A/B/A check",
    )
    args = parser.parse_args()
    os.environ["UNLEASH_GUI_QA_CONFIG"] = args.config
    sys.path.insert(0, args.recipes)
    j = importlib.import_module("journey_cli_tui")
    j.require_runtime_config()
    assert args.binary == f"{j.BIN}/unleash", (
        "Binary must match explicit immutable configuration"
    )
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    data_revision = j.result_value(
        j.cli(
            args.socket,
            args.binary,
            "op",
            "query",
            "GetAutomationDataRevision",
            "--project",
            args.project,
            "--payload",
            "@/dev/stdin",
            input_data=json.dumps({"data_revision_id": args.data_revision}).encode(),
        )
    )
    (out / "data-revision.json").write_text(
        json.dumps(data_revision, ensure_ascii=False, indent=2) + "\n"
    )
    report = data_revision["validation_report"]
    assert isinstance(report, dict) and report["subject_id"] == args.data_revision
    assert (
        report["schema_version"] == 1
        and report["subject_kind"] == "automation_data_revision"
    )
    binding = report["validated_binding"]
    version = j.result_value(
        j.cli(
            args.socket,
            args.binary,
            "op",
            "query",
            "GetAutomationVersion",
            "--project",
            args.project,
            "--payload",
            "@/dev/stdin",
            input_data=json.dumps(
                {"automation_version_id": binding["automation_version_id"]}
            ).encode(),
        )
    )
    assert version["automation_version_id"] == binding["automation_version_id"]
    assert (
        sum(
            mode["automation_mode"] == binding["automation_mode"]
            for mode in version["modes"]
        )
        == 1
    )
    (out / "automation-version.json").write_text(
        json.dumps(version, ensure_ascii=False, indent=2) + "\n"
    )
    version_by_number = j.result_value(
        j.cli(
            args.socket,
            args.binary,
            "op",
            "query",
            "GetAutomationVersion",
            "--project",
            args.project,
            "--payload",
            "@/dev/stdin",
            input_data=json.dumps(
                {"entry_id": args.entry_id, "version": args.version}
            ).encode(),
        )
    )
    (out / "automation-version-by-number.json").write_text(
        json.dumps(version_by_number, ensure_ascii=False, indent=2) + "\n"
    )
    for key in ("automation_version_id", "registry_version_id", "content_hash"):
        assert version_by_number[key] == version[key], (
            f"Published numeric version differs: {key}"
        )
    mission = j.result_value(
        j.cli(
            args.socket,
            args.binary,
            "op",
            "query",
            "GetMission",
            "--project",
            args.project,
            "--payload",
            "@/dev/stdin",
            input_data=json.dumps({"mission_id": args.mission}).encode(),
        )
    )
    (out / "mission.json").write_text(
        json.dumps(mission, ensure_ascii=False, indent=2) + "\n"
    )
    assert (
        mission["mission_id"] == args.mission and mission["project_id"] == args.project
    )
    assert isinstance(mission["revision"], int) and mission["revision"] > 0
    project = j.result_value(
        j.cli(args.socket, args.binary, "project", "show", args.project)
    )
    assert project["project_id"] == args.project and project["name"]
    (out / "project.json").write_text(
        json.dumps(project, ensure_ascii=False, indent=2) + "\n"
    )
    other_project = None
    if args.other_project:
        assert args.other_project != args.project, "Project B must differ from A"
        other_project = j.result_value(
            j.cli(args.socket, args.binary, "project", "show", args.other_project)
        )
        assert (
            other_project["project_id"] == args.other_project and other_project["name"]
        )
        (out / "other-project.json").write_text(
            json.dumps(other_project, ensure_ascii=False, indent=2) + "\n"
        )
    master, slave = j.pty.openpty()
    j.tty.setraw(slave)
    j.fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 180, 0, 0))
    remote = 'import fcntl,termios,struct,os,sys; fcntl.ioctl(0,termios.TIOCSWINSZ,struct.pack("HHHH",50,180,0,0)); os.execv(sys.argv[1],sys.argv[1:])'
    proc = j.subprocess.Popen(
        j.PREFIX
        + [
            "-it",
            "-e",
            "TERM=xterm-256color",
            j.CONTAINER,
            "python3",
            "-c",
            remote,
            args.binary,
            "--socket",
            args.socket,
            "tui",
        ],
        stdin=slave,
        stdout=slave,
        stderr=slave,
        start_new_session=True,
        env={**os.environ, "PATH": j.PATH},
    )
    os.close(slave)
    data = bytearray()

    def send(keys, seconds=0.4):
        os.write(master, keys)
        data.extend(j.read_screen(master, proc, seconds))

    def screen(name):
        text = "\n".join(j.terminal_lines(data.decode("utf-8", "strict"), 180, 50))
        (out / (name + ".json")).write_text(
            json.dumps({"screen": text}, ensure_ascii=False, indent=2) + "\n"
        )
        return text

    observed_fields = []
    project_switch = None

    def current_screen():
        return "\n".join(j.terminal_lines(data.decode("utf-8", "strict"), 180, 50))

    def pump(seconds):
        data.extend(j.read_screen(master, proc, seconds))

    def observe_field(key, label, typed):
        try:
            text, visible = wait_for_field(current_screen, pump, label, typed)
        except AssertionError:
            screen("prepared-field-" + key + "-timeout")
            raise
        (out / ("prepared-field-" + key + ".json")).write_text(
            json.dumps({"screen": text}, ensure_ascii=False, indent=2) + "\n"
        )
        full = visible == typed
        observed_fields.append(
            {
                "field": key,
                "label": label,
                "typed_value": typed,
                "visible_value": visible,
                "full_value_observed": full,
                "status": "fully_observed"
                if full
                else "typed_only_full_value_not_visible",
                "screen": "prepared-field-" + key + ".json",
            }
        )
        return full

    def select_project(identity, name):
        send(b"1", 0.3)
        # UUID filtering plus Home selects the exact existing project, not a
        # similarly named row. Overview's Projects pane is retained throughout.
        send(
            b"/" + b"\x7f" * 256 + identity["project_id"].encode() + b"\r\x1b[H",
            1,
        )
        text = screen(name)
        if f"Projet {identity['project_id']}" not in text:
            send(b"i", 0.3)  # reveal the normal project detail inspector
            text = screen(name)
        assert f"Projet {identity['project_id']}" in text, (
            "Selected project UUID must be shown in its detail pane"
        )
        assert f"Nom : {identity['name']}" in text, (
            "Selected project name must match the public CLI read"
        )
        send(b"/" + b"\x7f" * 256 + b"\r", 0.2)

    csv_pane_selected = False

    def observe_csv_panel(name, present):
        nonlocal csv_pane_selected
        send(b"5", 0.3)
        text = screen(name + "-navigation")
        if "Workflows / Automations Q-20" not in text:
            send(b"v", 0.3)
        if not csv_pane_selected:
            send(b"\t", 0.2)  # TemplatesQ20 -> DraftsAndCsv, retained on return
            csv_pane_selected = True
        text = screen(name)
        panel = csv_panel_lines(text)
        flat = compact("\n".join(panel))
        fields = {
            "data_revision_id": ("ID révision CSV", args.data_revision),
            "report_id": ("Rapport CSV", report["evaluation_report_id"]),
            "automation_version_id": (
                "Version automatisation",
                binding["automation_version_id"],
            ),
        }
        if present:
            for label, value in fields.values():
                assert compact(f"{label} : {value}") in flat, (
                    f"Expected CSV pane field absent: {label}={value}"
                )
            assert (
                compact(
                    f"Mode du rapport : {binding['automation_mode']} · modèle {binding['model_policy']}"
                )
                in flat
            )
        else:
            assert compact("ID révision CSV : non fourni") in flat
            assert compact("Rapport CSV : non fourni") in flat
            for _, value in fields.values():
                assert compact(value) not in flat, "Project A leaked in CSV pane B"
        observation = {
            "screen": name + ".json",
            "panel_lines": panel,
            "project_a_fields_present": present,
            "checked_project_a_fields": {
                key: value for key, (_, value) in fields.items()
            },
        }
        (out / (name + "-panel.json")).write_text(
            json.dumps(observation, ensure_ascii=False, indent=2) + "\n"
        )
        return observation

    try:
        data.extend(j.read_screen(master, proc, 2))
        send(b"1r", 2)
        send(b"/" + b"\x7f" * 256 + project["name"].encode() + b"\r\x1b[H", 1)
        send(b"/" + b"\x7f" * 256 + b"\r5", 1)
        send(b"/" + b"\x7f" * 256 + args.data_revision.encode() + b"\r", 0.5)
        send(b"\x10" + b"\x7f" * 256 + b"GetAutomationDataRevision\r", 2)
        observed = screen("csv-validation-report-tui")
        for value in (
            args.data_revision,
            report["evaluation_report_id"],
            binding["automation_version_id"],
            binding["automation_mode"],
            binding["model_policy"],
            report["result"],
        ):
            assert value in observed, (
                f"Native validation field absent in actual TUI: {value}"
            )
        send(b"\x1b", 0.3)
        send(b"\x10" + b"\x7f" * 256 + b"CreateRun\r", 0.5)
        send(b"\x1b[C", 0.2)  # explicit source_kind, never submit
        assert observe_field("source_kind", "Source publiée", "automation_version")
        send(b"\t", 0.1)
        digest = version.get("content_hash", version.get("digest"))
        assert isinstance(digest, str) and digest.startswith("sha256:")
        fields = [
            ("mission_id", "Mission", args.mission),
            ("source_id", "ID source publiée", binding["automation_version_id"]),
            ("version", "Version publiée", str(args.version)),
            ("digest", "Digest version", digest),
            ("data_revision_ref", "Révision CSV (automatisation)", args.data_revision),
            ("automation_mode", "Mode automatisation", None),
            (
                "selection_reason",
                "Motif sélection",
                "Préparation de lecture CSV sans soumission",
            ),
            ("scope_ref", "Digest portée", args.scope_ref),
        ]
        for key, label, value in fields:
            if value is None:
                assert binding["automation_mode"] in ("replay", "supervised")
                if binding["automation_mode"] == "supervised":
                    send(b"\x1b[C", 0.1)
                expected = binding["automation_mode"]
            else:
                _, initial = wait_for_field(current_screen, pump, label)
                send(b"\r", 0.1)
                send(b"\x1b[F" + b"\x7f" * clear_key_count(initial), 0.1)
                wait_for_field(current_screen, pump, label, editing=True)
                # Normal bracketed paste is supported by the production TUI.
                send(b"\x1b[200~" + value.encode() + b"\x1b[201~", 0.1)
                send(b"\r", 0.1)
                expected = value
            fully_observed = observe_field(key, label, expected)
            if key in ("mission_id", "version", "automation_mode"):
                assert fully_observed, f"Expected complete form value visible: {label}"
            send(b"\t", 0.1)
        prepared = screen("csv-create-run-prepared-not-submitted")
        assert "automation_version" in prepared and "CreateRun" in prepared
        send(b"\x1b", 0.3)
        if other_project is not None:
            before = observe_csv_panel("csv-project-a-after-form-closed", True)
            select_project(other_project, "csv-project-b-selected")
            cleared = observe_csv_panel("csv-project-b-panel-cleared", False)
            select_project(project, "csv-project-a-selected-again")
            before_reread = observe_csv_panel("csv-project-a-before-reread", False)
            # Only A is ever queried for A's revision, after its identity is
            # selected and observed again; no revision query is emitted in B.
            send(b"/" + b"\x7f" * 256 + args.data_revision.encode() + b"\r", 0.3)
            send(b"\x10" + b"\x7f" * 256 + b"GetAutomationDataRevision\r", 2)
            screen("csv-project-a-explicit-reread")
            send(b"\x1b", 0.3)
            restored = observe_csv_panel("csv-project-a-restored", True)
            project_switch = {
                "project_a": {"project_id": args.project, "name": project["name"]},
                "project_b": {
                    "project_id": args.other_project,
                    "name": other_project["name"],
                },
                "before_switch": before,
                "project_b_panel": cleared,
                "project_a_before_reread": before_reread,
                "project_a_after_explicit_reread": restored,
                "revision_a_queried_from_project_b": False,
                "limits": [
                    "Assertions concern the bordered Brouillons/CSV pane; historical notifications outside it are not treated as retained panel data",
                    "Existing projects only, no import, validation, CreateRun, StartRun or model prompt submitted",
                ],
            }
        send(b"q", 1)
        proc.wait(timeout=5)
        assert proc.returncode == 0
        result = {
            "ok": True,
            "project_id": args.project,
            "data_revision_id": args.data_revision,
            "validation_report": report,
            "mission_id": mission["mission_id"],
            "mission_revision": mission["revision"],
            "prepared_source": {
                "kind": "automation_version",
                "id": binding["automation_version_id"],
                "version": args.version,
                "digest": digest,
                "automation_mode": binding["automation_mode"],
                "data_revision_ref": args.data_revision,
            },
            "form_field_observations": observed_fields,
            "project_switch": project_switch,
            "typed_only_fields": [
                field["field"]
                for field in observed_fields
                if not field["full_value_observed"]
            ],
            "tui_exit_code": proc.returncode,
            "create_run_submitted": False,
            "start_run_submitted": False,
            "model_requests": 0,
            "recipe_module_sha256": hashlib.sha256(
                Path(j.__file__).read_bytes()
            ).hexdigest(),
            "limits": [
                "Numeric version is read again by entry_id/version and must resolve to the same exact native ID/registry/digest as the report binding; scope_ref remains an explicit owner argument because GetMission does not project the scope manifest",
                "Each focused field has its exact visible text and capture; values clipped by the native form are explicitly typed_only, not claimed fully observed",
                "Form references typed through normal keyboard flow; no CreateRun or StartRun submitted, no model prompt",
            ],
        }
        (out / "result.json").write_text(
            json.dumps(result, ensure_ascii=False, indent=2) + "\n"
        )
        print(json.dumps(result, ensure_ascii=False))
    finally:
        if proc.poll() is None:
            send(b"\x1b", 0.2)
            send(b"q", 0.5)
            try:
                proc.wait(timeout=5)
            except j.subprocess.TimeoutExpired:
                os.write(master, b"\x03")
                proc.wait(timeout=5)
        os.close(master)


if __name__ == "__main__":
    main()
