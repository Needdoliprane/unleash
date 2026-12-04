#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Replay the scoped GetOverview projection against a dense, isolated synthetic ledger."""

import argparse
import contextlib
import hashlib
import json
import math
from pathlib import Path
import sqlite3
import subprocess
import time
import uuid


PROJECT = "0de5eed0-0000-4000-8000-000000000001"
DRAFTS = ("bench-D00000", "bench-D00001", "bench-D00002")
DRAFT_QUERY = ("SELECT draft_id, name, project_id, template_version_id, state, revision, saved_at_ms "
               "FROM guided_setup_drafts ORDER BY saved_at_ms DESC, draft_id ASC")
DRAFT_SCOPED_QUERY = DRAFT_QUERY.replace("ORDER BY", "WHERE project_id = ? ORDER BY") + " LIMIT ? OFFSET ?"


@contextlib.contextmanager
def daemon(bin_dir, root):
    root.mkdir(exist_ok=True)
    with (root / "daemon.stdout").open("w") as stdout, (root / "daemon.stderr").open("w") as stderr:
        child = subprocess.Popen(
            [bin_dir / "unleashd", "--foreground", "--ready-json",
             "--data-root", root / "data", "--rendezvous-dir", root / "rdv"],
            stdout=stdout, stderr=stderr,
        )
        try:
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                if child.poll() is not None:
                    raise RuntimeError(f"daemon exited {child.returncode}: {(root/'daemon.stderr').read_text()[-800:]}")
                lines = (root / "daemon.stdout").read_text().splitlines()
                if lines:
                    try:
                        ready = json.loads(lines[0])
                    except json.JSONDecodeError:
                        continue
                    break
                time.sleep(0.02)
            else:
                raise RuntimeError("daemon readiness expired")
            yield ready["socket_path"]
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def query(bin_dir, socket, name, project=None, payload_path=None):
    command = [bin_dir / "unleash", "--socket", socket, "--json", "op", "query", name]
    if project is not None:
        command += ["--project", project]
    if payload_path is not None:
        command += ["--payload", "@" + str(payload_path)]
    start = time.perf_counter_ns()
    run = subprocess.run(command, capture_output=True, timeout=30, check=False)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    if run.returncode != 0:
        raise RuntimeError(f"{name} exited {run.returncode}: {run.stderr.decode()[-800:]}")
    return elapsed, json.loads(run.stdout)["result"], len(run.stdout)


def measure(samples):
    ordered = sorted(samples)
    return {
        "n": len(ordered),
        "p50_ms": round(ordered[math.ceil(0.50 * len(ordered))-1], 3),
        "p95_ms": round(ordered[math.ceil(0.95 * len(ordered))-1], 3),
        "max_ms": round(ordered[-1], 3),
        "samples_ms": [round(x, 3) for x in samples],
    }


def seed_guided_fixtures(root, foreign_count):
    db = root / "data" / "unleash-authority.db"
    with contextlib.closing(sqlite3.connect(db)) as conn, conn:
        conn.execute("PRAGMA foreign_keys=ON")
        other = [str(uuid.UUID(int=0xb3a0 << 96 | i)) for i in range(1,25)]
        conn.executemany("INSERT INTO projects(project_id,name,created_at_ms) VALUES(?,?,0)",
                         [(PROJECT, "Audit Target"), *((p, f"Independent project {i}") for i,p in enumerate(other))])
        digest = "sha256:" + hashlib.sha256(b"audit preview row").hexdigest()
        rows = [(draft, "Same-time target draft", PROJECT, 0) for draft in reversed(DRAFTS)]
        rows += [(f"foreign-{i:08d}", "Foreign draft for pagination scaling", other[i % len(other)], i)
                 for i in range(foreign_count)]
        rows.append(("global-draft", "Non-project draft", None, foreign_count + 1))
        conn.executemany(
            "INSERT INTO guided_setup_drafts(draft_id,name,project_id,template_version_id,"
            "content_hash,state,revision,created_by_actor,created_at_ms,saved_at_ms) "
            "VALUES(?,?,?,'fixture:1',?,'draft',1,'fixture',0,?)",
            [(key,name,project,digest,saved) for key,name,project,saved in rows],
        )
        return {
            "all_plan": [row[3] for row in conn.execute("EXPLAIN QUERY PLAN " + DRAFT_QUERY)],
            "scoped_plan": [row[3] for row in conn.execute("EXPLAIN QUERY PLAN " + DRAFT_SCOPED_QUERY,
                                                        (PROJECT, 2, 0))],
            "counts": dict(conn.execute("SELECT 'drafts', COUNT(*) FROM guided_setup_drafts "
                                        "UNION ALL SELECT 'projects', COUNT(*) FROM projects")),
        }


def benchmark(bin_dir, root, sizes, repeats):
    for count in sizes:
        case_root = root / f"overview-{count}"
        case_root.mkdir()
        with daemon(bin_dir, case_root):
            pass
        fixture = seed_guided_fixtures(case_root, count)
        with daemon(bin_dir, case_root) as socket:
            def read(project, payload):
                path = case_root / "preview-query.json"
                path.write_text(json.dumps(payload))
                return query(bin_dir, socket, "GetOverview", project, path)
            _, first, _ = read(PROJECT, {"page_size": 1})
            assert first["guided_setup_drafts"][0]["draft_id"] == DRAFTS[0]
            assert first["next_cursor"]
            _, second, _ = read(PROJECT, {"page_size": 1, "opaque_cursor": first["next_cursor"]})
            assert [d["draft_id"] for d in second["guided_setup_drafts"]] == [DRAFTS[1]]
            _, last, _ = read(PROJECT, {"page_size": 1, "opaque_cursor": second["next_cursor"]})
            assert [d["draft_id"] for d in last["guided_setup_drafts"]] == [DRAFTS[2]]
            assert last.get("next_cursor") is None
            _, global_view, _ = read(None, {"page_size": 1})
            assert [d["draft_id"] for d in global_view["guided_setup_drafts"]] == ["global-draft"]
            result = {"foreign_drafts": count, "fixture": fixture}
            for limit in (1, 50):
                stats = [read(PROJECT, {"page_size": limit}) for _ in range(repeats)]
                assert all(row[1]["guided_setup_drafts"] == stats[0][1]["guided_setup_drafts"] for row in stats)
                result[f"scope_page_{limit}"] = measure([row[0] for row in stats])
                result[f"scope_page_{limit}"]["sample_response_bytes"] = stats[0][2]
            print(json.dumps(result), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--work-dir", type=Path, required=True, help="New directory for synthetic standalone daemon state")
    parser.add_argument("--foreign-counts", type=int, nargs="+", default=[1000, 10000, 60000])
    parser.add_argument("--repeats", type=int, default=13)
    args = parser.parse_args()
    args.work_dir.mkdir(exist_ok=False)
    benchmark(args.bin_dir, args.work_dir, args.foreign_counts, args.repeats)


if __name__ == "__main__":
    main()
