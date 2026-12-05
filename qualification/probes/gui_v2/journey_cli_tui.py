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
import tty
import uuid

from browser_runtime import ARTIFACTS, BENCH, BIN, PATH, PROJECT, RTK, require_runtime_config
from terminal_screen import terminal_lines

PREFIX = [RTK, "proxy", "docker", "exec"]
CONTAINER = BENCH



def cli(socket, binary, *args, input_data=None):
    result = subprocess.run(PREFIX + (["-i"] if input_data is not None else []) + [CONTAINER, binary, "--json", "--socket", socket, *args],
                            capture_output=True, timeout=30, check=False, input=input_data, env={**os.environ, "PATH": PATH})
    if result.returncode:
        raise RuntimeError(f"CLI rc {result.returncode}: {result.stderr.decode()[:1500]}")
    return json.loads(result.stdout)


def result_value(value):
    return value.get("result", value)


def read_screen(master, process, seconds):
    end = time.monotonic() + seconds
    data = bytearray()
    while time.monotonic() < end:
        ready, _, _ = select.select([master], [], [], max(0, min(.2, end-time.monotonic())))
        if ready:
            try:
                chunk = os.read(master, 65536)
            except OSError:
                break
            if not chunk:
                break
            data.extend(chunk)
        elif process.poll() is not None:
            break
    return bytes(data)


def wait_assistant(socket, binary, project, conversation, body, timeout=120, pump=None):
    deadline=time.monotonic()+timeout
    while time.monotonic()<deadline:
        if pump is not None:
            pump()
        projection=result_value(cli(socket,binary,"conversation","show",conversation,"--project-id",project))
        message_ids={m["message_id"] for m in projection["messages"] if m["body"]==body}
        turns=[t for t in projection.get("assistant_turns",[]) if t["message_id"] in message_ids]
        if turns:
            turn=turns[-1]
            if turn["state"] in ("failed","cancelled","outcome_unknown"):
                raise AssertionError(f"Assistant request stopped without retry: {turn}")
            if turn["state"]=="succeeded":
                replies=[m for m in projection["messages"] if m["message_id"]==turn.get("response_message_id")]
                assert any(m["author"]=="assistant" and m["body"].strip() for m in replies), "No durable assistant response attached to this turn"
                return projection,turn
        time.sleep(.25)
    raise TimeoutError("Assistant outcome not terminal; do not resend this human message")


def exercise(socket, out, project=PROJECT, conversation=None, binary=None, exercise_send=False, inspect_workspaces=False, preferred_profile=False, new_conversation=False, tui_send_only=False):
    require_runtime_config()
    binary = binary or f"{BIN}/unleash"
    if binary != f"{BIN}/unleash":
        raise ValueError("CLI/TUI binary must match the configured immutable bin")
    out = Path(out)
    if not out.resolve().is_relative_to(ARTIFACTS):
        raise ValueError("CLI/TUI receipts must remain in evidence_root")
    out.mkdir(parents=True, exist_ok=True)
    profiles = result_value(cli(socket, binary, "provider", "list", "--project-id", project))["profiles"]
    assert all(p.get("data_locality") in ("local_only", "approved_remote") for p in profiles)
    profile_scope_project = True
    preference = None
    if preferred_profile:
        settings = result_value(cli(socket,binary,"op","query","ReadSettings",
            "--project",project,"--payload","@/dev/stdin",
            input_data=json.dumps({"scope_kind":"project","scope_id":project}).encode()))
        preference = settings.get("chat_default_profile")
        assert isinstance(preference,dict), "The project has no retained chat preference"
        matches = [p for p in profiles if p["profile_id"]==preference["profile_id"]]
        if not matches:
            profiles = result_value(cli(socket,binary,"provider","list"))["profiles"]
            profile_scope_project = False
            matches = [p for p in profiles if p["profile_id"]==preference["profile_id"]]
        assert len(matches)==1, "The retained exact profile is unavailable in its scope"
        profile = matches[0]
        assert profile["profile_version"]==preference["profile_version"], "Do not replace an unavailable retained version"
    else:
        assert profiles, "No model profile is registered for the actual project"
        profile = profiles[0]
    profile_index = profiles.index(profile)
    scope_args = ["--project-id",project] if profile_scope_project else []
    detail = result_value(cli(socket,binary,"provider","show",*scope_args,
        "--profile-id",profile["profile_id"],"--profile-version",str(profile["profile_version"])))
    if preferred_profile:
        assert detail.get("latest_probe_outcome") is not None, "The preferred profile has no retained inventory/probe outcome"
    if preference is not None and detail.get("configuration_digest") is not None:
        assert detail["configuration_digest"]==preference["configuration_digest"], "Retained digest differs from the selected exact version"
    receipts = {"profiles":profiles, "profile_detail":detail, "profile_scope_project":profile_scope_project,
        "chat_default_profile":preference}
    if inspect_workspaces:
        receipts["workspaces"]=result_value(cli(socket,binary,"op","query","ListWorkspaces",
            "--project",project,"--payload","@/dev/stdin",input_data=b"{}"))

    project_detail = result_value(cli(socket, binary, "project", "show", project))
    project_name = project_detail.get("name", "")
    assert project_name, "Project identity must be readable before opening the TUI"
    if new_conversation:
        assert exercise_send and preferred_profile and conversation is None, "A fresh thread requires an explicit send with the retained profile"
        conversation=str(uuid.uuid4())
        projection={"conversation":{"conversation_id":conversation,"revision":0},"messages":[],"assistant_turns":[]}
        retained=profile
        receipts["new_conversation_id"]=conversation
    elif conversation:
        projection = result_value(cli(socket, binary, "conversation", "show", conversation, "--project-id", project))
        turns = projection.get("assistant_turns", [])
        assert any(t["state"] == "succeeded" for t in turns), "No durable successful assistant turn"
        assert any(m["author"] == "assistant" and m["body"].strip() for m in projection["messages"])
        assert all(t.get("profile_version") and t.get("invocation_id") for t in turns)
        receipts["conversation"] = projection
        retained=next(t for t in reversed(turns) if t["state"]=="succeeded")
    if conversation:
        if exercise_send:
            assert retained["data_locality"]=="local_only", "This replay only authorizes the actual local model"
            body="CLI"+str(time.time_ns())[-9:]+" : Combien font un plus un ? Réponds en un mot."
            revision=projection["conversation"]["revision"]
            receipts["cli_send"]={"body":body,"conversation_id":conversation,"max_output_tokens":512,"state":"dispatch_intent"}
            (out/"commands.json").write_text(json.dumps(receipts["cli_send"],ensure_ascii=False,indent=2))
            command_receipt=cli(socket,binary,"conversation","send","--conversation-id",conversation,
                "--project-id",project,"--expected-revision",str(revision),"--body",body,
                "--profile-id",retained["profile_id"],"--profile-version",str(retained["profile_version"]),
                "--max-output-tokens","512","--assistant-timeout-ms","60000")
            receipts["cli_send"]["receipt"]=command_receipt
            (out/"commands.json").write_text(json.dumps(receipts["cli_send"],ensure_ascii=False,indent=2))
            projection,turn=wait_assistant(socket,binary,project,conversation,body)
            assert (turn["profile_id"],turn["profile_version"])==(retained["profile_id"],retained["profile_version"]), "CLI exact profile/version was substituted"
            receipts["cli_send"]["assistant_turn"]=turn
            receipts["conversation"]=projection
            (out/"cli-positive.json").write_text(json.dumps(receipts,ensure_ascii=False,indent=2))

        rows = result_value(cli(socket, binary, "conversation", "list", "--project-id", project))["items"]
        conversation_index = next(i for i,row in enumerate(rows) if row["conversation_id"]==conversation)
    master, slave = pty.openpty()
    tty.setraw(slave)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 180, 0, 0))
    remote_pty = 'import fcntl,termios,struct,os,sys; fcntl.ioctl(0,termios.TIOCSWINSZ,struct.pack("HHHH",50,180,0,0)); os.execv(sys.argv[1],sys.argv[1:])'
    process = subprocess.Popen(PREFIX + ["-it", "-e", "TERM=xterm-256color",
        CONTAINER, "python3", "-c", remote_pty, binary, "--socket", socket, "tui"],
        stdin=slave, stdout=slave, stderr=slave, start_new_session=True, env={**os.environ, "PATH": PATH})
    os.close(slave)
    data = bytearray()
    try:
        data.extend(read_screen(master, process, 2))
        os.write(master,b"1r")
        data.extend(read_screen(master,process,2))
        if project_name:
            os.write(master,b"/"+b"\x7f"*256+project_name.encode()+b"\r\x1b[H")
            data.extend(read_screen(master,process,1))
        os.write(master,b"/"+b"\x7f"*256+b"\r0")
        if profile_scope_project:
            os.write(master,b"p")
        data.extend(read_screen(master,process,3))
        os.write(master,b"\x1b[H"+b"\x1b[B"*profile_index+b"\r")
        data.extend(read_screen(master,process,2))
        (out/"tui-raw.ansi").write_bytes(data)
        if process.poll() is not None:
            raise AssertionError("TUI exited before readback: "+str(process.returncode)+", raw="+data.decode("utf-8","replace")[-2000:])
        screen = "\n".join(terminal_lines(data.decode("utf-8","replace"),180,50))
        (out/"settings-tui.json").write_text(json.dumps({"screen":screen},ensure_ascii=False,indent=2)+"\n")
        expected_locality = "Local uniquement" if detail["data_locality"]=="local_only" else "Distant autorisé"
        assert expected_locality in screen, f"Canonical locality absent in real TUI: {screen}"
        outcome=detail.get("latest_probe_outcome")
        if outcome:
            assert outcome["outcome"] in screen, f"Last probe outcome absent in TUI: {screen}"
            if outcome.get("phase"):
                assert outcome["phase"] in screen, f"Last probe phase absent in TUI: {screen}"
        else:
            assert "Issue de sonde non fournie" in screen, "Missing probe outcome must remain explicitly unavailable"
        receipts["tui_settings"]={"locality":expected_locality,"outcome":outcome,"process_alive":process.poll() is None}
        if inspect_workspaces:
            os.write(master,b"2r")
            data.extend(read_screen(master,process,2))
            workspace_screen="\n".join(terminal_lines(data.decode("utf-8","replace"),180,50))
            (out/"workspaces-tui.json").write_text(json.dumps({"screen":workspace_screen},ensure_ascii=False,indent=2)+"\n")
            records=receipts["workspaces"].get("items",[])
            directory_records=[w for w in records if w.get("kind")=="directory"]
            if directory_records:
                assert any(w["workspace_id"] in workspace_screen for w in directory_records), "Directory workspace identity absent in actual TUI"
            receipts["tui_workspaces"]={"items":len(records),"directory_items":len(directory_records)}
        if conversation:
            os.write(master,b"4r")
            data.extend(read_screen(master,process,2))
            os.write(master,b"\x1b[B"*conversation_index+b"\r")
            data.extend(read_screen(master,process,2))
            chat_screen="\n".join(terminal_lines(data.decode("utf-8","replace"),180,50))
            (out/"conversation-tui.json").write_text(json.dumps({"screen":chat_screen},ensure_ascii=False,indent=2)+"\n")
            assert rows[conversation_index]["title"][:24] in chat_screen, f"Selected conversation title absent: {chat_screen}"
            if exercise_send:
                assert receipts["cli_send"]["body"].split(" :")[0] in chat_screen, "Unique durable CLI message absent in this TUI conversation"
            assert "IA [succeeded]" in chat_screen, f"Assistant provenance absent: {chat_screen}"
            receipts["tui_conversation"]={"conversation_id":conversation,"assistant_state":"succeeded"}
            os.write(master,b"r")
            data.extend(read_screen(master,process,2))
            reloaded_chat="\n".join(terminal_lines(data.decode("utf-8","replace"),180,50))
            (out/"conversation-tui-reloaded.json").write_text(json.dumps({"screen":reloaded_chat},ensure_ascii=False,indent=2)+"\n")
            latest_success=next(t for t in reversed(projection["assistant_turns"]) if t["state"]=="succeeded")
            assert "IA [succeeded]" in reloaded_chat
            assert latest_success["invocation_id"] in reloaded_chat, "Exact successful invocation absent after TUI reload"
            assert latest_success["profile_id"] in reloaded_chat, "Exact profile absent after TUI reload"
            assert latest_success["model_id"] in reloaded_chat, "Model provenance absent after TUI reload"
            receipts["tui_reload"]={"conversation_id":conversation,"invocation_id":latest_success["invocation_id"],"profile_id":latest_success["profile_id"],"profile_version":latest_success["profile_version"]}
            if exercise_send or tui_send_only:
                retained=next(t for t in reversed(projection["assistant_turns"]) if t["state"]=="succeeded")
                assert retained["data_locality"]=="local_only"
                body="TUI"+str(time.time_ns())[-9:]+" : Quelle couleur a le ciel par temps clair ? Réponds en un mot."
                receipts["tui_send"]={"body":body,"profile_id":retained["profile_id"],"profile_version":retained["profile_version"]}
                (out/"commands.json").write_text(json.dumps({k:v for k,v in receipts.items() if k.endswith("_send")},ensure_ascii=False,indent=2))
                os.write(master,b"a")
                data.extend(read_screen(master,process,.5))
                fields=[conversation,body,retained["profile_id"],str(retained["profile_version"]),None,"512","60000",""]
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
                projection,turn=wait_assistant(socket,binary,project,conversation,body,pump=lambda:data.extend(read_screen(master,process,.05)))
                assert (turn["profile_id"],turn["profile_version"])==(retained["profile_id"],retained["profile_version"]), "TUI exact profile/version was substituted"
                receipts["tui_send"]["assistant_turn"]=turn
                os.write(master,b"\x1b")
                data.extend(read_screen(master,process,.25))
                os.write(master,b"r")
                data.extend(read_screen(master,process,2))
                final_chat="\n".join(terminal_lines(data.decode("utf-8","replace"),180,50))
                (out/"conversation-tui-after-send.json").write_text(json.dumps({"screen":final_chat},ensure_ascii=False,indent=2)+"\n")
                assert body.split(" :")[0] in final_chat, "Human message sent from TUI absent after reload"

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
    parser.add_argument("--tui-send-only",action="store_true",help="Read an existing successful thread and submit only its TUI turn")
    parser.add_argument("--new-conversation",action="store_true",help="Send one new question in a fresh thread at revision zero")
    parser.add_argument("--inspect-workspaces",action="store_true")
    parser.add_argument("--preferred-profile",action="store_true")
    parser.add_argument("--out",type=Path,required=True)
    args=parser.parse_args()
    if args.container != BENCH or args.rtk != RTK:
        parser.error("--container/--rtk must match the explicit qualification configuration")
    CONTAINER=args.container
    PREFIX=[args.rtk,"proxy","docker","exec"]
    print(json.dumps(exercise(args.socket,args.out,args.project,args.conversation,args.binary,args.exercise_send,args.inspect_workspaces,args.preferred_profile,args.new_conversation,args.tui_send_only),ensure_ascii=False))
