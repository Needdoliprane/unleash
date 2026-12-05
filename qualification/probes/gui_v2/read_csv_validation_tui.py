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


def visible_field_value(screen, label, expected):
    match = re.search(r">[ \t]*" + re.escape(label) + r"\*?:[ \t]*([^│|\r\n]*)", screen)
    assert match is not None, f"Focused form field not observed: {label}"
    visible = match.group(1).rstrip()
    if visible != expected:
        assert visible.startswith("<") or visible.endswith(">"), (
            label,
            visible,
            expected,
        )
        fragment = visible.removeprefix("<").removesuffix(">")
        assert fragment and fragment in expected, (label, visible, expected)
    return visible


def main():
    parser = argparse.ArgumentParser()
    for name in ("config", "binary", "socket", "project", "data-revision", "out"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--recipes", default=str(Path(__file__).resolve().parent))
    parser.add_argument("--entry-id", required=True)
    parser.add_argument("--mission", required=True)
    parser.add_argument("--scope-ref", required=True)
    parser.add_argument("--version", required=True, type=int)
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

    def observe_field(key, label, typed):
        text = screen("prepared-field-" + key)
        visible = visible_field_value(text, label, typed)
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
                send(b"\r\x1b[F" + b"\x7f" * 256 + value.encode() + b"\r", 0.1)
                expected = value
            fully_observed = observe_field(key, label, expected)
            if key in ("mission_id", "version", "automation_mode"):
                assert fully_observed, f"Expected complete form value visible: {label}"
            send(b"\t", 0.1)
        prepared = screen("csv-create-run-prepared-not-submitted")
        assert "automation_version" in prepared and "CreateRun" in prepared
        send(b"\x1b", 0.3)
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
