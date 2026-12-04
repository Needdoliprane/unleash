#!/usr/bin/env python3
"""Exercise 16 ordinary concurrent project creations on a private real daemon.

Only supported CLI operations mutate the daemon; SQLite is inspected read-only.
A successful burst alone never establishes that the writer queue reached 8/8.
Python 3.10+ and matching prebuilt unleash/unleashd binaries are required.

Run with --bin-dir, --sandbox-parent and a new --artifacts directory. The
16 attempts can finish with completed receipts or explicit backpressure;
"passed" means that all outcomes and their durable effects were reconciled.
No command is retried. The status pulse measures CLI responsiveness while
create calls are in flight, not an internal daemon heartbeat counter.
"""

import argparse
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import time
import uuid


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n")


class CliFailure(RuntimeError):
    def __init__(self, command, result):
        super().__init__(f"CLI {command[:2]} exited {result.returncode}")
        try:
            error = json.loads(result.stderr)
        except (ValueError, TypeError):
            error = {"unparsed_stderr": result.stderr}
        self.details = {"returncode": result.returncode, "error": error}


def run(args):
    artifacts = args.artifacts.resolve()
    artifacts.mkdir(parents=True, exist_ok=False)
    args.sandbox_parent.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="cc-", dir=args.sandbox_parent))
    os.chmod(root, 0o700)
    rdv = root / "r"
    rdv.mkdir(mode=0o700)
    binaries = args.bin_dir.resolve()
    deadline = time.monotonic() + args.deadline_seconds
    origin = time.monotonic()
    records, pulses = [], []
    record_lock = threading.Lock()
    pulse_stop = threading.Event()
    burst_started, burst_finished = threading.Event(), threading.Event()
    daemon, pulse_thread = None, None
    summary = {
        "scenario": "16 concurrent distinct CreateProject commands",
        "sandbox": str(root), "binary_directory": str(binaries),
        "deadline_seconds": args.deadline_seconds,
        "result": "incomplete", "errors": [],
        "queue_claim": "not_observed",
        "pulse_kind": "GetDaemonStatus responsiveness; not an internal heartbeat counter",
    }

    def remaining(maximum=8):
        value = min(maximum, deadline - time.monotonic())
        if value <= 0:
            raise TimeoutError("qualification deadline expired")
        return value

    def cli(*command):
        start = time.monotonic()
        row = {"args": list(command), "started_ms": (start - origin) * 1000}
        argv = [str(binaries / "unleash"), "--socket", str(rdv / "daemon.sock"),
                "--json", "--timeout-ms", "5000", *command]
        try:
            result = subprocess.run(argv, capture_output=True, text=True, timeout=remaining())
            row.update(returncode=result.returncode, stdout=result.stdout, stderr=result.stderr)
            if result.returncode:
                raise CliFailure(command, result)
            row["json"] = json.loads(result.stdout)
            return row["json"]
        except Exception as error:
            row["error"] = str(error)
            raise
        finally:
            row["ended_ms"] = (time.monotonic() - origin) * 1000
            row["elapsed_ms"] = (time.monotonic() - start) * 1000
            with record_lock:
                records.append(row)

    def pulse():
        while not pulse_stop.is_set():
            phase = "after" if burst_finished.is_set() else "during" if burst_started.is_set() else "before"
            row = {"phase_at_start": phase, "started_ms": (time.monotonic() - origin) * 1000}
            tick = time.monotonic()
            try:
                row["status"] = cli("status")
            except Exception as error:
                row["error"] = str(error)
            row["ended_ms"] = (time.monotonic() - origin) * 1000
            row["elapsed_ms"] = (time.monotonic() - tick) * 1000
            pulses.append(row)
            pulse_stop.wait(0.01)

    stdout_path, stderr_path = artifacts / "daemon.stdout", artifacts / "daemon.stderr"
    try:
        summary["binary_sha256"] = {
            name: hashlib.sha256((binaries / name).read_bytes()).hexdigest()
            for name in ("unleash", "unleashd")
        }
        with stdout_path.open("wb") as stdout, stderr_path.open("wb") as stderr:
            daemon = subprocess.Popen(
                [str(binaries / "unleashd"), "--data-root", str(root / "d"),
                 "--rendezvous-dir", str(rdv), "--foreground", "--ready-json"],
                stdout=stdout, stderr=stderr,
            )
        summary["owned_daemon_pid"] = daemon.pid
        while True:
            lines = stdout_path.read_text().splitlines()
            if lines:
                ready = json.loads(lines[0])
                if ready.get("status") != "ready":
                    raise RuntimeError(f"private daemon not ready: {ready}")
                summary["ready"] = ready
                break
            if daemon.poll() is not None:
                raise RuntimeError(f"private daemon exited before readiness: {daemon.returncode}")
            remaining()
            time.sleep(0.01)

        health_before = cli("health")
        specifications = [
            {"name": f"synthetic-concurrency-{index:02d}",
             "project_id": str(uuid.uuid4()), "command_id": str(uuid.uuid4())}
            for index in range(16)
        ]
        write_json(artifacts / "commands.json", specifications)
        gate = threading.Barrier(17, timeout=remaining())

        def create(spec):
            gate.wait(timeout=remaining())
            return cli("project", "create", "--name", spec["name"],
                       "--project-id", spec["project_id"], "--command-id", spec["command_id"])

        pulse_thread = threading.Thread(target=pulse, name="daemon-status-pulse")
        pulse_thread.start()
        creations = []
        with concurrent.futures.ThreadPoolExecutor(max_workers=16) as pool:
            futures = [pool.submit(create, spec) for spec in specifications]
            burst_started.set()
            summary["burst_started_ms"] = (time.monotonic() - origin) * 1000
            gate.wait(timeout=remaining())
            for spec, future in zip(specifications, futures):
                try:
                    creations.append({"specification": spec, "receipt": future.result(timeout=remaining())})
                except CliFailure as error:
                    creations.append({"specification": spec, "failure": error.details})
                except Exception as error:
                    creations.append({"specification": spec, "error": str(error)})
            summary["burst_ended_ms"] = (time.monotonic() - origin) * 1000
            burst_finished.set()
        health_after = cli("health")
        pulse_stop.set()
        pulse_thread.join(timeout=remaining())
        if pulse_thread.is_alive():
            raise TimeoutError("status pulse did not stop")
        write_json(artifacts / "creations.json", creations)
        write_json(artifacts / "health-before.json", health_before)
        write_json(artifacts / "health-after.json", health_after)

        projects = cli("project", "list")["result"]
        inspections, views = [], []
        for item in creations:
            spec = item["specification"]
            view = {"specification": spec}
            inspection = {"specification": spec}
            try:
                view["result"] = cli("project", "show", spec["project_id"])["result"]
            except CliFailure as error:
                view["failure"] = error.details
            try:
                inspection["result"] = cli("receipt", spec["command_id"])
            except CliFailure as error:
                inspection["failure"] = error.details
            views.append(view)
            inspections.append(inspection)
        write_json(artifacts / "project-list.json", projects)
        write_json(artifacts / "project-views.json", views)
        write_json(artifacts / "receipt-inspections.json", inspections)

        with sqlite3.connect((root / "d" / "unleash-authority.db").as_uri() + "?mode=ro", uri=True) as db:
            db.execute("PRAGMA query_only=ON")
            db.row_factory = sqlite3.Row
            database = {
                "integrity_check": [row[0] for row in db.execute("PRAGMA integrity_check")],
                "foreign_key_check": [list(row) for row in db.execute("PRAGMA foreign_key_check")],
                "projects": [dict(row) for row in db.execute("SELECT project_id,name,weight,state,revision FROM projects ORDER BY name")],
                "receipts": [dict(row) for row in db.execute("SELECT command_id,receipt_id,aggregate_id,state,response_json FROM command_receipts WHERE command_type='CreateProject' ORDER BY command_id")],
            }
        write_json(artifacts / "sqlite-after.json", database)
        receipts_by_command = {row["command_id"]: row for row in database["receipts"]}
        completed = [item for item in creations if item.get("receipt", {}).get("state") == "completed"]
        refused = [item for item in creations if item.get("failure", {}).get("error", {}).get("code") == "ResourceBusy"
                   and item["failure"]["error"].get("reason_code") == "BACKPRESSURE"]
        expected = {(item["specification"]["project_id"], item["specification"]["name"]) for item in completed}
        refused_ids = {item["specification"]["project_id"] for item in refused}
        refused_commands = {item["specification"]["command_id"] for item in refused}
        completed_ids = {item["specification"]["project_id"] for item in completed}
        completed_commands = {item["specification"]["command_id"] for item in completed}
        successful_views = [item["result"] for item in views if item["specification"]["project_id"] in completed_ids and "result" in item]
        create_intervals = [(row["started_ms"], row["ended_ms"]) for row in records
                            if row["args"][:2] == ["project", "create"]]
        def responded_during_create(row):
            return "error" not in row and any(start <= row["ended_ms"] <= end for start, end in create_intervals)
        summary["outcomes"] = {"attempted": len(creations), "completed": len(completed),
            "backpressure_refused": len(refused), "unclassified": len(creations) - len(completed) - len(refused),
            "retries": 0}
        summary["checks"] = {
            "16_outcomes_classified": len(creations) == 16 and len(completed) + len(refused) == 16 and bool(completed),
            "distinct_completed_receipt_ids": len({item["receipt"]["receipt_id"] for item in completed}) == len(completed),
            "receipt_identities_match_commands": all(
                item["receipt"]["command_id"] == item["specification"]["command_id"]
                and item["receipt"]["aggregate_id"] == item["specification"]["project_id"]
                and item["receipt"]["new_revision"] == 1 for item in completed),
            "list_matches_completed_projects": {(row["project_id"], row["name"]) for row in projects} == expected,
            "views_match_completed_projects": len(successful_views) == len(completed) and {(row["project_id"], row["name"]) for row in successful_views} == expected,
            "sqlite_matches_completed_projects": {(row["project_id"], row["name"]) for row in database["projects"]} == expected,
            "durable_receipts_match_completed_commands": len(receipts_by_command) == len(completed) and all(
                receipts_by_command.get(item["specification"]["command_id"], {}).get("state") == "completed"
                and json.loads(receipts_by_command[item["specification"]["command_id"]]["response_json"]) == item.get("receipt")
                for item in completed),
            "receipt_reads_match_originals": all(inspect.get("result", {}).get("receipt") == item["receipt"]
                for inspect, item in zip(inspections, creations) if item["specification"]["command_id"] in completed_commands),
            "refused_projects_not_found": all(item.get("failure", {}).get("error", {}).get("code") == "NotFoundOrHidden"
                for item in views if item["specification"]["project_id"] in refused_ids),
            "refused_receipts_not_found": all(item.get("failure", {}).get("error", {}).get("code") == "NotFoundOrHidden"
                for item in inspections if item["specification"]["command_id"] in refused_commands),
            "sqlite_integrity_ok": database["integrity_check"] == ["ok"] and database["foreign_key_check"] == [],
            "status_response_while_create_cli_inflight": any(responded_during_create(row) for row in pulses),
            "no_status_pulse_errors": bool(pulses) and all("error" not in row for row in pulses),
        }
        before = health_before["wal_telemetry"]
        after = health_after["wal_telemetry"]
        summary["queue_telemetry"] = {"before": before, "after": after,
            "reference_default_capacity": 8,
            "capacity_source": "crates/unleash-store/src/config.rs DEFAULT_WRITER_QUEUE_CAPACITY",
            "full_queue_8_of_8_observed": before["max_queue_depth_observed"] < 8 and after["max_queue_depth_observed"] == 8}
        if summary["queue_telemetry"]["full_queue_8_of_8_observed"]:
            summary["queue_claim"] = "8/8 reached according to retained maximum-depth telemetry during the measurement window"
        else:
            summary["queue_claim"] = "8/8 not established; concurrent burst and reported telemetry only"
        summary["checks"]["backpressure_count_matches_telemetry"] = (
            after["total_rejected_backpressure"] - before["total_rejected_backpressure"] == len(refused))
        summary["pulse_summary"] = {"count": len(pulses), "responses_while_create_cli_inflight": sum(responded_during_create(row) for row in pulses),
            "max_elapsed_ms": max((row["elapsed_ms"] for row in pulses), default=None)}
        summary["result"] = "passed" if all(summary["checks"].values()) else "failed"
        summary["stop_response"] = cli("daemon", "stop", "--reason", "synthetic concurrency qualification", "--drain-timeout-ms", "3000")
        daemon.wait(timeout=remaining(5))
        summary["daemon_exit_code"] = daemon.returncode
        if daemon.returncode != 0:
            summary["result"] = "failed"
    except Exception as error:
        summary["errors"].append(f"{type(error).__name__}: {error}")
        summary["result"] = "failed"
    finally:
        pulse_stop.set()
        if pulse_thread is not None:
            pulse_thread.join(timeout=9)
        if daemon is not None and daemon.poll() is None:
            # Cleanup only this probe's process; never target another daemon.
            try:
                summary["cleanup_stop_response"] = cli("daemon", "stop", "--reason", "synthetic probe cleanup", "--drain-timeout-ms", "3000")
                daemon.wait(timeout=5)
            except Exception:
                daemon.terminate()
                try:
                    daemon.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    daemon.kill()
                    daemon.wait(timeout=5)
                summary["cleanup_signal_fallback_used"] = True
                summary["result"] = "failed"
        summary["owned_daemon_terminated"] = daemon is None or daemon.poll() is not None
        summary["total_elapsed_ms"] = (time.monotonic() - origin) * 1000
        write_json(artifacts / "cli-calls.json", sorted(records, key=lambda row: row["started_ms"]))
        write_json(artifacts / "status-pulses.json", pulses)
        write_json(artifacts / "result.json", summary)
    print(json.dumps(summary, ensure_ascii=False))
    return 0 if summary["result"] == "passed" else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--sandbox-parent", type=Path, required=True)
    parser.add_argument("--artifacts", type=Path, required=True, help="New directory; refuses reuse")
    parser.add_argument("--deadline-seconds", type=float, default=45)
    args = parser.parse_args()
    if not 10 <= args.deadline_seconds <= 120:
        parser.error("--deadline-seconds must be between 10 and 120")
    return run(args)


if __name__ == "__main__":
    raise SystemExit(main())
