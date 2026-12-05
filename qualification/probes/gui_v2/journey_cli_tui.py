#!/usr/bin/env python3
"""Read the same daemon through the new CLI and an actual TUI PTY."""
from __future__ import annotations
import argparse
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import termios
import time

from browser_runtime import ARTIFACTS, BENCH, BIN, PATH, PROJECT, RTK, require_runtime_config
from terminal_screen import terminal_lines

PREFIX = [RTK, "proxy", "docker", "exec"]
CONTAINER = BENCH


def cli(socket, binary, *args):
    result = subprocess.run(PREFIX + [CONTAINER, binary, "--json", "--socket", socket, *args],
                            capture_output=True, timeout=30, check=False, env={**os.environ, 'PATH': PATH})
    if result.returncode:
        raise RuntimeError(f"CLI rc {result.returncode}: {result.stderr.decode()[:1500]}")
    return json.loads(result.stdout)


def result_value(value):
    return value.get("result", value)


def read_screen(master, process, seconds):
    end = time.monotonic() + seconds
    data = bytearray()
    while process.poll() is None and time.monotonic() < end:
        ready, _, _ = select.select([master], [], [], max(0, min(.2, end-time.monotonic())))
        if ready:
            try:
                chunk = os.read(master, 65536)
            except OSError:
                break
            if not chunk:
                break
            data.extend(chunk)
    return bytes(data)


def wait_assistant(socket, binary, project, conversation, body, timeout=120):
    deadline=time.monotonic()+timeout
    while time.monotonic()<deadline:
        projection=result_value(cli(socket,binary,"conversation","show",conversation,"--project-id",project))
        message_ids={m["message_id"] for m in projection["messages"] if m["body"]==body}
        turns=[t for t in projection.get("assistant_turns",[]) if t["message_id"] in message_ids]
        if turns:
            turn=turns[-1]
            if turn["state"] in ("failed","cancelled","outcome_unknown"):
                raise AssertionError(f"Assistant request stopped without retry: {turn}")
            if turn["state"]=="succeeded":
                return projection,turn
        time.sleep(.25)
    raise TimeoutError("Assistant outcome not terminal; do not resend this human message")


def exercise(socket, out, project=PROJECT, conversation=None, binary=None, exercise_send=False):
    require_runtime_config()
    binary = binary or f"{BIN}/unleash"
    if binary != f"{BIN}/unleash":
        raise ValueError("CLI/TUI binary must match the configured immutable bin")
    out = Path(out)
    if not out.resolve().is_relative_to(ARTIFACTS):
        raise ValueError("CLI/TUI receipts must remain in evidence_root")
    out.mkdir(parents=True, exist_ok=True)
    profiles = result_value(cli(socket, binary, "provider", "list", "--project-id", project))["profiles"]
    assert profiles, "No model profile is registered for the actual project"
    assert all(p.get("data_locality") in ("local_only", "approved_remote") for p in profiles)
    profile = profiles[0]
    detail = result_value(cli(socket, binary, "provider", "show", "--project-id", project,
        "--profile-id", profile["profile_id"], "--profile-version", str(profile["profile_version"])))
    receipts = {"profiles":profiles, "profile_detail":detail}
    project_detail = result_value(cli(socket, binary, "project", "show", project))
    project_name = project_detail.get("name", "")
    if conversation:
        projection = result_value(cli(socket, binary, "conversation", "show", conversation, "--project-id", project))
        turns = projection.get("assistant_turns", [])
        assert any(t["state"] == "succeeded" for t in turns), "No durable successful assistant turn"
        assert any(m["author"] == "assistant" and m["body"].strip() for m in projection["messages"])
        assert all(t.get("profile_version") and t.get("invocation_id") for t in turns)
        receipts["conversation"] = projection
        if exercise_send:
            retained=next(t for t in reversed(turns) if t["state"]=="succeeded")
            body="Qualification CLI "+str(time.time_ns())+" : réponds simplement OK."
            revision=projection["conversation"]["revision"]
            receipts["cli_send"]={"body":body,"state":"dispatch_intent"}
            (out/"commands.json").write_text(json.dumps(receipts["cli_send"],ensure_ascii=False,indent=2))
            command_receipt=cli(socket,binary,"conversation","send","--conversation-id",conversation,
                "--project-id",project,"--expected-revision",str(revision),"--body",body,
                "--profile-id",retained["profile_id"],"--profile-version",str(retained["profile_version"]),
                "--max-output-tokens","64","--timeout-ms","60000")
            receipts["cli_send"]={"body":body,"receipt":command_receipt}
            (out/"commands.json").write_text(json.dumps(receipts["cli_send"],ensure_ascii=False,indent=2))
            projection,turn=wait_assistant(socket,binary,project,conversation,body)
            receipts["cli_send"]["assistant_turn"]=turn
            receipts["conversation"]=projection

        rows = result_value(cli(socket, binary, "conversation", "list", "--project-id", project))["conversations"]
        conversation_index = next(i for i,row in enumerate(rows) if row["conversation_id"]==conversation)
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 180, 0, 0))
    process = subprocess.Popen(PREFIX + ["-it", "-e", "TERM=xterm-256color",
        CONTAINER, binary, "--socket", socket, "tui"], stdin=slave, stdout=slave,
        stderr=slave, start_new_session=True, env={**os.environ, 'PATH': PATH})
    os.close(slave)
    data = bytearray()
    try:
        data.extend(read_screen(master, process, 2))
        os.write(master,b"1r")
        data.extend(read_screen(master,process,2))
        if project_name:
            os.write(master,b"/"+project_name.encode()+b"\r")
            data.extend(read_screen(master,process,1))
        os.write(master,b"/\r0p")
        data.extend(read_screen(master,process,3))
        os.write(master,b"\r")
        data.extend(read_screen(master,process,2))
        screen = "\n".join(terminal_lines(data.decode("utf-8","replace"),180,50))
        (out/"settings-tui.json").write_text(json.dumps({"screen":screen},ensure_ascii=False,indent=2)+"\n")
        expected_locality = "Local uniquement" if detail["data_locality"]=="local_only" else "Distant autorisé"
        assert expected_locality in screen, f"Canonical locality absent in real TUI: {screen}"
        outcome=detail.get("latest_probe_outcome")
        if outcome:
            assert outcome["outcome"] in screen, f"Last probe outcome absent in TUI: {screen}"
        receipts["tui_settings"]={"locality":expected_locality,"outcome":outcome,"process_alive":process.poll() is None}
        if conversation:
            os.write(master,b"4r")
            data.extend(read_screen(master,process,2))
            os.write(master,b"\x1b[B"*conversation_index+b"\r")
            data.extend(read_screen(master,process,2))
            chat_screen="\n".join(terminal_lines(data.decode("utf-8","replace"),180,50))
            (out/"conversation-tui.json").write_text(json.dumps({"screen":chat_screen},ensure_ascii=False,indent=2)+"\n")
            assert conversation in chat_screen, f"Exact conversation absent: {chat_screen}"
            assert "IA [succeeded]" in chat_screen, f"Assistant provenance absent: {chat_screen}"
            receipts["tui_conversation"]={"conversation_id":conversation,"assistant_state":"succeeded"}
            if exercise_send:
                retained=next(t for t in reversed(projection["assistant_turns"]) if t["state"]=="succeeded")
                body="TUI"+str(time.time_ns())[-9:]+" : OK"
                receipts["tui_send"]={"body":body,"profile_id":retained["profile_id"],"profile_version":retained["profile_version"]}
                (out/"commands.json").write_text(json.dumps({k:v for k,v in receipts.items() if k.endswith("_send")},ensure_ascii=False,indent=2))
                os.write(master,b"a")
                data.extend(read_screen(master,process,.5))
                fields=[conversation,body,retained["profile_id"],str(retained["profile_version"]),None,"64","60000",""]
                for value in fields:
                    if value is not None:
                        os.write(master,b"\r\x1b[F"+b"\x7f"*256+value.encode()+b"\r")
                    os.write(master,b"\t")
                    data.extend(read_screen(master,process,.1))
                os.write(master,b"\x13")
                data.extend(read_screen(master,process,.5))
                submit_screen="\n".join(terminal_lines(data.decode("utf-8","replace"),180,50))
                (out/"conversation-tui-submit.json").write_text(json.dumps({"screen":submit_screen},ensure_ascii=False,indent=2)+"\n")
                if "Confirmer" in submit_screen:
                    os.write(master,b"y")
                    data.extend(read_screen(master,process,.5))
                projection,turn=wait_assistant(socket,binary,project,conversation,body)
                receipts["tui_send"]["assistant_turn"]=turn
                os.write(master,b"\x1b")
                data.extend(read_screen(master,process,.25))
                os.write(master,b"r")
                data.extend(read_screen(master,process,2))
                final_chat="\n".join(terminal_lines(data.decode("utf-8","replace"),180,50))
                (out/"conversation-tui-after-send.json").write_text(json.dumps({"screen":final_chat},ensure_ascii=False,indent=2)+"\n")
                assert body in final_chat, "Human message sent from TUI absent after reload"

        os.write(master,b"q")
        data.extend(read_screen(master,process,2))
        process.wait(timeout=5)
        assert process.returncode==0, process.returncode
        receipts["tui_exit_code"]=process.returncode
        receipts["ok"]=True
        (out/"cli-tui-result.json").write_text(json.dumps(receipts,ensure_ascii=False,indent=2)+"\n")
        return receipts
    finally:
        if process.poll() is None:
            os.write(master,b"q")
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.write(master,b"\x03")
                process.wait(timeout=5)
        os.close(master)


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--container",default=CONTAINER)
    parser.add_argument("--rtk",default=PREFIX[0])
    parser.add_argument("--socket",required=True)
    parser.add_argument("--binary",default=f"{BIN}/unleash",help="Immutable runtime snapshot path inside Docker")
    parser.add_argument("--project",default=PROJECT)
    parser.add_argument("--conversation")
    parser.add_argument("--exercise-send",action="store_true")
    parser.add_argument("--out",type=Path,required=True)
    args=parser.parse_args()
    if args.container != BENCH or args.rtk != RTK:
        parser.error("--container/--rtk must match the explicit qualification configuration")
    CONTAINER=args.container
    PREFIX=[args.rtk,"proxy","docker","exec"]
    print(json.dumps(exercise(args.socket,args.out,args.project,args.conversation,args.binary,args.exercise_send),ensure_ascii=False))
