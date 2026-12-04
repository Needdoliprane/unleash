#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Measure InspectRecovery over a synthetic capsule with absent action parents."""

import argparse
import contextlib
import hashlib
import json
from pathlib import Path
import sqlite3
import uuid

from benchmark_overview_projection import daemon, measure, query


def fixture_id(index):
    return str(uuid.UUID(int=(0x6ea1 << 96) | index))


def put_capsule(root, count):
    payload_hash = "sha256:" + hashlib.sha256(b"audit recovery fixture").hexdigest()
    actions = []
    dispatches = []
    for index in range(count):
        action_id = fixture_id(100 + index)
        actions.append({
            "action_id": action_id, "scope_id": "audit", "state": "outcome_unknown",
            "source_state": "dispatching", "reconcile_strategy": "manual",
            "settled_micros": None, "reserved_unknown_micros": None,
            "account_id": None, "source_revision": 5, "payload_hash": payload_hash,
        })
        for ordinal, label in ((9, "first-nine"), (7, "seven"), (9, "last-nine")):
            dispatches.append({
                "dispatch_id": f"{label}-{index}", "action_id": action_id, "ordinal": ordinal,
                "adapter_id": "audit-fixture", "request_hash": payload_hash,
                "provider_request_id": None, "started_at_ms": 1, "ended_at_ms": None,
                "transport_state": "unknown", "receipt_hash": payload_hash if label == "last-nine" else None,
            })
    capsule = {
        "restore_id": fixture_id(1), "command_receipt_id": fixture_id(2), "backup_id": fixture_id(3),
        "source_authority_generation": fixture_id(4), "snapshot_stream_id": fixture_id(5),
        "snapshot_sequence": 0, "coverage": "complete", "affected_scopes": ["audit"],
        "actions": actions, "dispatches": dispatches, "budget_reservations": [], "receipts": [],
        "inbox_consumptions": [], "sealed_at_ms": 100,
    }
    data = json.dumps(capsule, separators=(",", ":"), ensure_ascii=False).encode()
    digest = "sha256:" + hashlib.sha256(data).hexdigest()
    capsule_file = root / "data" / "artifacts" / "audit-capsule.json"
    capsule_file.write_bytes(data)
    db = root / "data" / "unleash-authority.db"
    with contextlib.closing(sqlite3.connect(db)) as conn, conn:
        conn.execute("PRAGMA foreign_keys=ON")
        conn.execute(
            "INSERT INTO object_records(object_hash,object_generation,relative_path,byte_length,"
            "media_type,state,created_at_ms) VALUES(?,1,?,?,'application/json','live',100)",
            (digest, capsule_file.name, len(data)),
        )
        conn.execute(
            "INSERT INTO restore_imports(restore_id,command_receipt_id,backup_id,"
            "source_authority_generation,target_authority_generation,capsule_object_hash,coverage,"
            "state,frozen_scopes_json,revision) VALUES(?,?,?,?,?,?,'complete','activated','[]',1)",
            (fixture_id(1), fixture_id(2), fixture_id(3), fixture_id(4), fixture_id(6), digest),
        )
    return len(data), payload_hash


def validate_report(report, expected, payload_hash):
    imports = report["restore_imports"]
    assert len(imports) == 1, imports[:1]
    assert imports[0].get("capsule_error") is None, imports[0].get("capsule_error")
    assert len(report["items"]) == expected
    for index, item in enumerate(report["items"]):
        assert item["action_id"] == fixture_id(100 + index)
        assert item["state"] == "outcome_unknown"
        assert item["last_dispatch_id"] == f"last-nine-{index}"
        assert item["last_receipt_hash"] == payload_hash
        assert item["provenance"]["present_in_active_ledger"] is False
        assert item["allowed_operations"] == []


def benchmark(root, binaries, sizes, repeats):
    for count in sizes:
        case_root = root / f"recovery-{count}"
        case_root.mkdir()
        with daemon(binaries, case_root):
            pass
        capsule_bytes, digest = put_capsule(case_root, count)
        with daemon(binaries, case_root) as address:
            _, first, response_bytes = query(binaries, address, "InspectRecovery")
            validate_report(first, count, digest)
            stats = []
            for _ in range(repeats):
                elapsed, report, _ = query(binaries, address, "InspectRecovery")
                validate_report(report, count, digest)
                stats.append(elapsed)
            print(json.dumps({"actions": count, "dispatches": 3 * count, "capsule_bytes": capsule_bytes,
                              "response_bytes": response_bytes, "measurements": measure(stats)}), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--work-dir", type=Path, required=True, help="New directory for synthetic standalone daemon state")
    parser.add_argument("--sizes", type=int, nargs="+", default=[128, 1024, 2048])
    parser.add_argument("--repeats", type=int, default=13)
    args = parser.parse_args()
    args.work_dir.mkdir(exist_ok=False)
    benchmark(args.work_dir, args.bin_dir, args.sizes, args.repeats)


if __name__ == "__main__":
    main()
