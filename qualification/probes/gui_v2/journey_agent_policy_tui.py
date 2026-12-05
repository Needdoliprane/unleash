#!/usr/bin/env python3
"""Verify the role policy in the native Studio from a read-only Docker PTY."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import pty
import struct
import subprocess
import termios
import time
import tty
import uuid

from browser_runtime import ARTIFACTS, BENCH, BIN, PATH, PROJECT, RTK, query, runtime_evidence
from journey_cli_tui import cli, read_screen, result_value
from terminal_screen import terminal_lines

SIZE_ON_PEER = (
    "import fcntl,termios,struct,os,sys;"
    "fcntl.ioctl(0,termios.TIOCSWINSZ,struct.pack('HHHH',50,180,0,0));"
    "os.execv(sys.argv[1],sys.argv[1:])"
)


def read_studio(socket, out, project, role, before):
    name = result_value(cli(socket, f"{BIN}/unleash", "project", "show", project))["name"]
    master, slave = pty.openpty()
    tty.setraw(slave)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 180, 0, 0))
    argv = [
        RTK, "proxy", "docker", "exec", "-it", "-e", "TERM=xterm-256color",
        BENCH, "python3", "-c", SIZE_ON_PEER, f"{BIN}/unleash", "--socket", socket, "tui",
    ]
    process = subprocess.Popen(
        argv, stdin=slave, stdout=slave, stderr=slave, start_new_session=True,
        env={**os.environ, "PATH": PATH},
    )
    os.close(slave)
    frames = bytearray()

    def screen(seconds):
        frames.extend(read_screen(master, process, seconds))
        return terminal_lines(frames.decode("utf-8", "replace"), 180, 50)

    def wait_for(pred):
        deadline = time.monotonic() + 10
        lines = []
        while time.monotonic() < deadline:
            lines = screen(0.25)
            if pred(lines):
                return lines
        (out / "last-screen.txt").write_text("\n".join(lines) + "\n")
        raise AssertionError("Le PTY n’a pas affiché l’état attendu")

    def catalog_rows(lines):
        return [
            line for line in lines
            if any(f"[{status}]" in line for status in ("PUBLIE", "DEPRECIE", "BROUILLON", "VALIDE"))
            and ("[Skill]" in line or "[Rôle]" in line)
        ]

    try:
        screen(1)
        os.write(master, b"1r")
        wait_for(lambda lines: any(name in line for line in lines))
        os.write(master, b"/" + b"\x7f" * 256 + name.encode() + b"\r\x1b[H")
        screen(0.5)
        os.write(master, b"/" + b"\x7f" * 256 + b"\r6r")
        lifecycle = {"published": "PUBLIE", "deprecated": "DEPRECIE"}[role["status"]]
        version_prefix = "v" if before else ""
        identity = f"[{lifecycle}] {role['id']}@{version_prefix}{role['version']} "
        ready = wait_for(lambda lines: any(identity in row for row in catalog_rows(lines)))
        position = next(i for i, row in enumerate(catalog_rows(ready)) if identity in row)
        os.write(master, b"\x1b[H" + b"\x1b[B" * position)
        selected = wait_for(lambda lines: any(
            row.startswith("│> ") and identity in row for row in catalog_rows(lines)
        ))
        (out / "studio-selected.txt").write_text("\n".join(selected) + "\n")
        os.write(master, b"\x10GetRoleVersion\r")
        if before:
            detail = screen(1)
            assert any("GetRoleVersion" in line for line in detail), detail
            assert not any("Politique modèle du rôle" in line for line in detail), detail
        else:
            reference = role["model_policy"]["policy_ref"]
            expected = f"Politique modèle du rôle · {reference['id']} v{reference['version']}"
            detail = wait_for(lambda lines: any(expected in line for line in lines))
            assert any(role["version_id"] in line for line in detail), detail
        (out / "studio-policy.txt").write_text("\n".join(detail) + "\n")
        os.write(master, b"\x1b")
        screen(0.2)
        os.write(master, b"q")
        screen(0.5)
        process.wait(timeout=5)
        assert process.returncode == 0, process.returncode
        return {"argv": argv, "exit": process.returncode, "size": [180, 50]}
    finally:
        if process.poll() is None:
            os.write(master, b"\x1bq")
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.terminate()
                process.wait(timeout=5)
        (out / "studio-policy.ansi").write_bytes(frames)
        os.close(master)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", required=True)
    parser.add_argument("--agent-id", type=uuid.UUID, required=True)
    parser.add_argument("--project", type=uuid.UUID, default=PROJECT)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--before", action="store_true")
    args = parser.parse_args()
    out = args.out.resolve()
    assert out.is_relative_to(ARTIFACTS), out
    out.mkdir(parents=True, exist_ok=False)
    project = str(args.project)
    identity = runtime_evidence(args.socket)
    subject = query(args.socket, "GetAgent", project, {"agent_id": str(args.agent_id)})
    version_id = subject["role_version_id"]
    role = query(args.socket, "GetRoleVersion", project, {"registry_version_id": version_id})
    assert role["version_id"] == version_id
    observation = read_studio(args.socket, out, project, role, args.before)
    after = runtime_evidence(args.socket)
    keys = ("served_binary_sha256", "tool_binary_sha256", "process_start_identity")
    assert all(identity[key] == after[key] for key in keys)
    assert identity["observed_status"]["watermark"] == after["observed_status"]["watermark"]
    result = {
        "status": "passed", "baseline": args.before, "subject_id": subject["agent_id"],
        "role": role, "pty": observation, "runtime_before": identity, "runtime_after": after,
    }
    (out / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    main()
