#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Helper IPC minimal (stdlib uniquement) autour des binaires `unleash` / `unleashd`."""

from __future__ import annotations

import json
import os
import subprocess
import tempfile
import time
import urllib.request
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Any


def repo_root() -> Path:
    env_root = os.environ.get("REPO_ROOT")
    if env_root:
        return Path(env_root).resolve()
    return Path(__file__).resolve().parents[2]


def _resolve_cargo_target_dir(root: Path) -> Path:
    env_target = os.environ.get("CARGO_TARGET_DIR")
    if env_target:
        return Path(env_target)
    bench_env = root / "tools" / "bench" / "env.sh"
    if bench_env.is_file():
        probe = subprocess.run(
            ["/bin/sh", "-c", 'UNLEASH_ENV_QUIET=1 . "$1" >/dev/null 2>&1 && printf "%s" "${CARGO_TARGET_DIR:-}"', "sh", str(bench_env)],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            check=False,
        )
        out = probe.stdout.strip()
        if out:
            return Path(out)
    return root / "target"


def find_binaries(profile: str | None = None) -> tuple[Path, Path]:
    root = repo_root()
    prof = profile or os.environ.get("PROFILE", "debug")
    bin_dir_env = os.environ.get("BIN_DIR")
    if bin_dir_env:
        bdir = Path(bin_dir_env)
    else:
        target_dir = _resolve_cargo_target_dir(root)
        bdir = target_dir / prof
    return bdir / "unleash", bdir / "unleashd"


def resolve_socket_path() -> Path | None:
    sock = os.environ.get("SOCKET_PATH") or os.environ.get("UNLEASH_SOCKET_PATH")
    if sock:
        return Path(sock)
    data_root = Path(os.path.expanduser(os.environ.get("DATA_ROOT", "~/.unleash-dev"))).resolve()
    candidate = data_root / "runtime" / "rdv" / "daemon.sock"
    return candidate if candidate.exists() else None


def _resolve_linux_secret_tool() -> str | None:
    for candidate in ("/usr/bin/secret-tool", "/bin/secret-tool"):
        if Path(candidate).is_file():
            return candidate
    return None


def store_os_secret(opaque_ref: str, secret_value: str) -> bool:
    """Enregistre un secret éphémère dans le trousseau OS natif (macOS Keychain ou Linux secret-tool)."""
    import base64

    sysname = os.uname().sysname
    if sysname == "Darwin" and Path("/usr/bin/security").exists():
        encoded = "ovpt-b64v1:" + base64.b64encode(secret_value.encode("utf-8")).decode("ascii")
        hex_payload = encoded.encode("utf-8").hex()
        script = f'add-generic-password -U -s "ovpt.unleash" -a "{opaque_ref}" -X "{hex_payload}"\n'
        proc = subprocess.run(
            ["/usr/bin/security", "-i"],
            input=script.encode("utf-8"),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        return proc.returncode == 0

    if sysname == "Linux":
        dbus = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "").strip()
        tool = _resolve_linux_secret_tool()
        if dbus and tool:
            proc = subprocess.run(
                [
                    tool,
                    "store",
                    "--label",
                    f"OVPT Unleash ({opaque_ref})",
                    "service",
                    "ovpt.unleash",
                    "account",
                    opaque_ref,
                ],
                input=secret_value.encode("utf-8"),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )
            return proc.returncode == 0
    return False


def delete_os_secret(opaque_ref: str) -> None:
    sysname = os.uname().sysname
    if sysname == "Darwin" and Path("/usr/bin/security").exists():
        subprocess.run(
            ["/usr/bin/security", "delete-generic-password", "-s", "ovpt.unleash", "-a", opaque_ref],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
    elif sysname == "Linux":
        dbus = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "").strip()
        tool = _resolve_linux_secret_tool()
        if dbus and tool:
            subprocess.run(
                [tool, "clear", "service", "ovpt.unleash", "account", opaque_ref],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            )


def store_macos_keychain_secret(opaque_ref: str, secret_value: str) -> bool:
    """Alias historique conservé pour compatibilité : délègue à `store_os_secret`."""
    return store_os_secret(opaque_ref, secret_value)


def delete_macos_keychain_secret(opaque_ref: str) -> None:
    delete_os_secret(opaque_ref)


@dataclass
class EphemeralDaemon:
    data_dir: Path
    rdv_dir: Path
    socket_path: Path
    proc: subprocess.Popen[bytes]
    authority_generation: str


def _wait_ready_json(proc: subprocess.Popen[bytes], timeout_s: float = 15.0) -> dict[str, Any]:
    deadline = time.monotonic() + timeout_s
    assert proc.stdout is not None
    while time.monotonic() < deadline:
        line = proc.stdout.readline()
        if line:
            text = line.decode("utf-8", errors="replace").strip()
            if text.startswith("{"):
                return json.loads(text)
        if proc.poll() is not None:
            err = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
            raise RuntimeError(f"unleashd s'est arrêté prématurément ({proc.returncode}): {err}")
        time.sleep(0.05)
    raise TimeoutError("Timeout en attendant --ready-json d'unleashd")


class UnleashCli:
    """Client CLI JSON strict vers un daemon actif."""

    def __init__(self, unleash_bin: Path, socket_path: Path, timeout_ms: int = 30000) -> None:
        self.unleash_bin = unleash_bin
        self.socket_path = socket_path
        self.timeout_ms = timeout_ms
        self._authority_generation: str | None = None

    def run_json(self, *args: str) -> Any:
        cmd = [
            str(self.unleash_bin),
            "--socket",
            str(self.socket_path),
            "--timeout-ms",
            str(self.timeout_ms),
            "--json",
            *args,
        ]
        proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)
        if proc.returncode != 0:
            raise RuntimeError(
                f"Commande CLI en échec (rc={proc.returncode}): {' '.join(args)}\n"
                f"stderr: {proc.stderr.strip()}\nstdout: {proc.stdout.strip()}"
            )
        out = proc.stdout.strip()
        return json.loads(out) if out else {}

    def authority_generation(self) -> str:
        if not self._authority_generation:
            st = self.status()
            self._authority_generation = str(st["authority_generation"])
        return self._authority_generation

    def health(self) -> dict[str, Any]:
        return self.run_json("health")

    def status(self) -> dict[str, Any]:
        return self.run_json("status")

    def query(self, op: str, payload: dict[str, Any] | None = None, project_id: str | None = None) -> Any:
        with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False) as tf:
            json.dump(payload or {}, tf)
            tf_path = tf.name
        try:
            args = ["op", "query", op]
            if project_id:
                args.extend(["--project", project_id])
            args.extend(["--payload", f"@{tf_path}"])
            res = self.run_json(*args)
            return res.get("result", res)
        finally:
            try:
                os.unlink(tf_path)
            except OSError:
                pass

    def command(
        self,
        op: str,
        aggregate_id: str,
        expected_revision: int,
        payload: dict[str, Any] | None = None,
        project_id: str | None = None,
        wait: bool = False,
    ) -> Any:
        with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False) as tf:
            json.dump(payload or {}, tf)
            tf_path = tf.name
        try:
            args = [
                "op",
                "command",
                op,
                "--aggregate",
                aggregate_id,
                "--expected-revision",
                str(expected_revision),
            ]
            if project_id:
                args.extend(["--project", project_id])
            if wait:
                args.append("--wait")
            args.extend(["--payload", f"@{tf_path}"])
            res = self.run_json(*args)
            return res.get("receipt", res)
        finally:
            try:
                os.unlink(tf_path)
            except OSError:
                pass

    def create_project(self, name: str, project_id: str | None = None) -> str:
        pid = project_id or str(uuid.uuid4())
        self.run_json("project", "create", "--name", name, "--project-id", pid)
        return pid

    def assign_mission(
        self,
        project_id: str,
        mission_id: str | None = None,
        project_revision: int = 1,
    ) -> tuple[str, Any]:
        mid = mission_id or str(uuid.uuid4())
        rcpt = self.command(
            "AssignMission",
            mid,
            0,
            {
                "completion_policy": "mechanical",
                "state": "active",
                "scopes": {
                    "implementation": {"kind": "project", "revision": project_revision},
                    "selected.exports": {"kind": "project", "revision": project_revision},
                    "integration": {"kind": "project", "revision": project_revision},
                    "browser.target": {"kind": "project", "revision": project_revision},
                    "browser.design": {"kind": "project", "revision": project_revision},
                    "mission": {"kind": "project", "revision": project_revision},
                },
            },
            project_id=project_id,
        )
        res_ref = str(rcpt.get("result_ref", ""))
        if res_ref.startswith("mission-scope:"):
            return mid, res_ref.split("mission-scope:", 1)[1]
        ev = self.query(
            "SearchEvents",
            {"aggregate_id": mid, "event_type": "MissionAssigned", "page_size": 5},
            project_id=project_id,
        )
        items = ev.get("items", [])
        if not items:
            raise RuntimeError(f"Événement MissionAssigned introuvable pour mission {mid} (rcpt={rcpt})")
        return mid, items[0]["payload"]["scope_ref"]

    def create_validate_publish_run_workflow(
        self,
        project_id: str,
        mission_id: str,
        scope_ref: dict[str, Any],
        workflow_doc: dict[str, Any],
        workflow_id: str | None = None,
        reason: str = "demo workflow run",
        wait_terminal: bool = True,
        timeout_s: float = 30.0,
        inputs: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        draft_id = str(uuid.uuid4())
        val_id = str(uuid.uuid4())
        wf_id = workflow_id or workflow_doc.get("workflow_id") or f"wf-{uuid.uuid4().hex[:8]}"
        if isinstance(workflow_doc, dict) and workflow_doc.get("workflow_id") != wf_id:
            workflow_doc = {**workflow_doc, "workflow_id": wf_id}
        run_id = str(uuid.uuid4())

        self.command(
            "CreateWorkflowDraft",
            draft_id,
            0,
            {"source": {"kind": "text", "text": json.dumps(workflow_doc, ensure_ascii=False)}},
            project_id=project_id,
        )
        self.command(
            "ValidateWorkflowDraft",
            val_id,
            0,
            {"draft_id": draft_id, "draft_revision": 1, "catalogue_snapshot_ref": None},
            project_id=project_id,
        )
        val = self.query(
            "GetWorkflowValidation",
            {"validation_report_id": val_id},
            project_id=project_id,
        )
        if val.get("status") != "valid" and val.get("valid") is not True:
            raise RuntimeError(f"Validation workflow refusée: {json.dumps(val, ensure_ascii=False)}")
        digest = val["normalized_digest"]

        self.command(
            "PublishWorkflowVersion",
            draft_id,
            1,
            {
                "draft_id": draft_id,
                "draft_revision": 1,
                "validation_report_id": val_id,
                "normalized_digest": digest,
                "workflow_id": wf_id,
                "expected_previous_version": 0,
            },
            project_id=project_id,
        )
        create_payload: dict[str, Any] = {
            "mission_id": mission_id,
            "source": {
                "kind": "workflow_version",
                "id": wf_id,
                "version": 1,
                "digest": digest,
            },
            "purpose": "operational",
            "predecessor_run_id": None,
            "selection_reason": reason,
            "scope_ref": scope_ref,
        }
        if inputs is not None:
            create_payload["inputs"] = inputs
        self.command(
            "CreateRun",
            run_id,
            0,
            create_payload,
            project_id=project_id,
        )
        self.command("StartRun", run_id, 1, {}, project_id=project_id)

        run_state: dict[str, Any] = {}
        if wait_terminal:
            deadline = time.monotonic() + timeout_s
            while time.monotonic() < deadline:
                run_state = self.query("GetRun", {"run_id": run_id}, project_id=project_id)
                st = run_state.get("state")
                if st in {"succeeded", "failed", "cancelled", "stopped"}:
                    break
                time.sleep(0.15)
        return {
            "draft_id": draft_id,
            "validation_report_id": val_id,
            "workflow_id": wf_id,
            "normalized_digest": digest,
            "run_id": run_id,
            "run": run_state,
        }


class DaemonSession:
    """Context manager : réutilise un daemon actif ou démarre un daemon éphémère isolé."""

    def __init__(self, force_ephemeral: bool = False, extra_env: dict[str, str] | None = None) -> None:
        self.force_ephemeral = force_ephemeral
        self.extra_env = extra_env or {}
        self._tmpdir: tempfile.TemporaryDirectory[str] | None = None
        self._ephemeral: EphemeralDaemon | None = None
        self.client: UnleashCli | None = None
        self.data_root: Path | None = None

    def __enter__(self) -> UnleashCli:
        unleash_bin, unleashd_bin = find_binaries()
        if not unleash_bin.exists() or not unleashd_bin.exists():
            raise RuntimeError(f"Binaires introuvables ({unleash_bin}). Lancez `make build`.")

        existing = None if self.force_ephemeral else resolve_socket_path()
        if existing is not None:
            cli = UnleashCli(unleash_bin, existing)
            try:
                cli.health()
                self.client = cli
                return cli
            except Exception:
                pass

        # Utilise /tmp avec un préfixe très court pour rester sous la limite Unix sun_path (104 octets).
        self._tmpdir = tempfile.TemporaryDirectory(prefix="ul-")
        root = Path(self._tmpdir.name)
        data_dir = root / "d"
        rdv_dir = root / "r"
        data_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        rdv_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(rdv_dir, 0o700)

        env = os.environ.copy()
        env.update(self.extra_env)
        proc = subprocess.Popen(
            [
                str(unleashd_bin),
                "--data-root",
                str(data_dir),
                "--rendezvous-dir",
                str(rdv_dir),
                "--foreground",
                "--ready-json",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
        )
        try:
            ready = _wait_ready_json(proc)
        except Exception:
            proc.terminate()
            proc.wait(timeout=3)
            raise
        sock = Path(ready["socket_path"])
        self._ephemeral = EphemeralDaemon(
            data_dir=data_dir,
            rdv_dir=rdv_dir,
            socket_path=sock,
            proc=proc,
            authority_generation=ready["authority_generation"],
        )
        self.data_root = data_dir
        self.client = UnleashCli(unleash_bin, sock)
        return self.client

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        if self._ephemeral is not None:
            try:
                self.client.run_json("daemon", "stop") if self.client else None
            except Exception:
                pass
            try:
                self._ephemeral.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self._ephemeral.proc.terminate()
                try:
                    self._ephemeral.proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    self._ephemeral.proc.kill()
        if self._tmpdir is not None:
            self._tmpdir.cleanup()


def check_web_status(port: int) -> dict[str, Any]:
    url = f"http://127.0.0.1:{port}/api/v1/auth/status"
    with urllib.request.urlopen(url, timeout=3) as resp:
        if resp.status != 200:
            raise RuntimeError(f"GET {url} -> HTTP {resp.status}")
        return json.loads(resp.read().decode("utf-8"))
