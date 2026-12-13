# SPDX-License-Identifier: Apache-2.0
import json
import os
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools" / "e2e"))

import run_demo_suite  # noqa: E402


def _count_action_nodes(node: object) -> int:
    if not isinstance(node, dict):
        return 0
    kind = node.get("kind")
    if kind == "action":
        return 1
    total = 0
    if kind == "sequence":
        for child in node.get("steps") or []:
            total += _count_action_nodes(child)
    elif kind == "parallel":
        for br in node.get("branches") or []:
            total += _count_action_nodes(br)
    elif kind == "choice":
        for c in node.get("cases") or []:
            if isinstance(c, dict):
                total += _count_action_nodes(c.get("then"))
        total += _count_action_nodes(node.get("otherwise"))
    elif kind == "for_each":
        total += _count_action_nodes(node.get("body"))
        total += _count_action_nodes(node.get("after_batch"))
    return total


class TestDemoSuiteSafety(unittest.TestCase):
    def test_reset_compose_never_targets_protected_volumes(self) -> None:
        all_vols = [
            "ovtp_ops_pg_data",
            "ovtp_ops_proxy_config",
            "ovtp_ops_public_ca",
            "aifm_pg_data",
            "hector_pg_data",
            "ai_guard_data",
            "unleash-ovtp-ops_unleash_data",
            "unleash-ovtp-ops_unleash_rdv",
            "unleash-ovtp-ops-tenants_unleash_a_data",
            "unleash-ovtp-ops-tenants_unleash_b_data",
            "unleash-ovtp-ops_unleash_web_secrets",
        ]
        selected = run_demo_suite.filter_resettable_unleash_volumes(all_vols)
        self.assertEqual(
            selected,
            [
                "unleash-ovtp-ops_unleash_data",
                "unleash-ovtp-ops-tenants_unleash_a_data",
                "unleash-ovtp-ops-tenants_unleash_b_data",
            ],
        )
        self.assertNotIn("ovtp_ops_pg_data", selected)
        self.assertEqual(run_demo_suite.filter_resettable_unleash_volumes(["ovtp_ops_pg_data"]), [])

    def test_reset_unleash_compose_volumes_recreates_and_stages_only_allowlisted(self) -> None:
        calls: list[list[str]] = []

        def fake_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
            calls.append(cmd)
            if cmd[:3] == ["docker", "volume", "ls"]:
                return subprocess.CompletedProcess(
                    cmd,
                    0,
                    stdout="\n".join(
                        [
                            "ovtp_ops_pg_data",
                            "aifm_pg_data",
                            "unleash-ovtp-ops_unleash_data",
                            "unleash-ovtp-ops-tenants_unleash_a_data",
                        ]
                    ),
                    stderr="",
                )
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

        orig_run = run_demo_suite.subprocess.run
        run_demo_suite.subprocess.run = fake_run  # type: ignore[assignment]
        try:
            removed = run_demo_suite.reset_unleash_compose_volumes(timeout_s=5)
        finally:
            run_demo_suite.subprocess.run = orig_run

        self.assertEqual(
            removed,
            ["unleash-ovtp-ops_unleash_data", "unleash-ovtp-ops-tenants_unleash_a_data"],
        )
        rm_cmds = [c for c in calls if c[:3] == ["docker", "volume", "rm"]]
        self.assertEqual(
            [c[3] for c in rm_cmds],
            ["unleash-ovtp-ops_unleash_data", "unleash-ovtp-ops-tenants_unleash_a_data"],
        )
        create_cmds = [c for c in calls if c[:3] == ["docker", "volume", "create"]]
        self.assertEqual(
            [c[3] for c in create_cmds],
            ["unleash-ovtp-ops_unleash_data", "unleash-ovtp-ops-tenants_unleash_a_data"],
        )
        stage_cmds = [c for c in calls if c[:2] == ["docker", "run"]]
        self.assertEqual(len(stage_cmds), 2)
        self.assertTrue(all("chown -R 1000:1000 /target" in " ".join(c) for c in stage_cmds))

    def test_hell_26_step_workflow_valid_and_has_26_actions(self) -> None:
        doc = run_demo_suite.build_hell_26_step_workflow_doc()
        self.assertEqual(doc["schema_version"], "unleash.workflow.v1.2")
        self.assertEqual(_count_action_nodes(doc["body"]), 26)
        schema_path = ROOT / ".claude" / "schemas" / "workflow-v1.2.schema.json"
        try:
            import jsonschema
        except ImportError:
            return
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
        jsonschema.validate(instance=doc, schema=schema)

    def test_all_seeded_workflows_self_contained_and_schema_valid(self) -> None:
        builders = (
            run_demo_suite.build_simple_workflow_doc,
            run_demo_suite.build_intermediate_workflow_doc,
            run_demo_suite.build_complete_workflow_doc,
            run_demo_suite.build_hell_22_step_workflow_doc,
            run_demo_suite.build_hell_26_step_workflow_doc,
        )
        schema_path = ROOT / ".claude" / "schemas" / "workflow-v1.2.schema.json"
        schema = None
        try:
            import jsonschema

            schema = json.loads(schema_path.read_text(encoding="utf-8"))
        except ImportError:
            schema = None
        for builder in builders:
            doc = builder()
            raw = json.dumps(doc)
            self.assertNotIn("demo.data.reconcile", raw, builder.__name__)
            self.assertNotIn("safe_to_continue", raw, builder.__name__)
            if schema is not None:
                import jsonschema

                jsonschema.validate(instance=doc, schema=schema)

    def test_run_demo_suite_sh_executable_and_help(self) -> None:
        sh = ROOT / "tools" / "e2e" / "run-demo-suite.sh"
        self.assertTrue(sh.is_file())
        self.assertTrue(os.access(sh, os.X_OK), f"{sh} must be executable")
        res = subprocess.run([str(sh), "--help"], capture_output=True, text=True, check=False)
        self.assertEqual(res.returncode, 0)
        self.assertIn("--reset-compose", res.stdout)
        self.assertIn("ovtp_ops_pg_data", res.stdout)

    def test_m37_only_the_local_authority_is_eligible_for_reads_and_seed(self) -> None:
        import tempfile

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            copy = root / "gen-old" / "unleash-authority.db"
            copy.parent.mkdir()
            copy.touch()
            (root / "store.sqlite").touch()
            live = root / "unleash-authority.db"
            for alias in (False, True):
                if alias:
                    live.symlink_to(copy)
                with self.subTest(alias=alias, operation="probe"):
                    self.assertIsNone(run_demo_suite.select_live_sqlite_db(root))
                with self.subTest(alias=alias, operation="seed"):
                    with self.assertRaises(FileNotFoundError):
                        run_demo_suite.find_writable_sqlite_db(root)
            live.unlink()
            live.touch()
            self.assertEqual(run_demo_suite.find_writable_sqlite_db(root), live)

    def test_m37_store_probe_distinguishes_empty_from_unreadable(self) -> None:
        import sqlite3
        import tempfile
        from contextlib import closing, nullcontext
        from types import SimpleNamespace
        from unittest.mock import patch

        guard = SimpleNamespace(
            lock=nullcontext(), current_mode="test", offline=True,
            phase2_force_deny=False, eval_counter=0, phase2_eval_count=0,
        )
        schema = (ROOT / "crates/unleash-store/src/schema.sql").read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory(prefix="sonde #") as td, patch.object(
            run_demo_suite, "_probe_partner_http_status", return_value=None
        ):
            probe = run_demo_suite.build_store_probe_fn(Path(td), None, None, guard)
            self.assertFalse(probe()["sqlite_found"])
            with closing(sqlite3.connect(Path(td) / "unleash-authority.db")) as db:
                db.executescript(schema)
                counts = probe()["sqlite_tables"]
                self.assertEqual(counts["replay_workers_active"], 0)
                self.assertEqual(counts["capacity_reservations_held_non_terminal"], 0)
                for table in ("capacity_reservations", "replay_workers", "events", "for_each_cursors"):
                    with self.subTest(table=table):
                        db.execute(f"ALTER TABLE {table} RENAME TO unavailable")
                        try:
                            with self.assertRaises(sqlite3.OperationalError):
                                probe()
                        finally:
                            db.execute(f"ALTER TABLE unavailable RENAME TO {table}")

    def test_select_live_sqlite_db_prefers_authority_over_backups_and_index(self) -> None:
        import tempfile

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "backups" / "b1").mkdir(parents=True)
            (root / "backups" / "b1" / "db.sqlite").write_bytes(b"backup")
            (root / "knowledge").mkdir(parents=True)
            (root / "knowledge" / "index.sqlite").write_bytes(b"index")
            live = root / "unleash-authority.db"
            live.write_bytes(b"live")
            self.assertEqual(run_demo_suite.select_live_sqlite_db(root), live)


if __name__ == "__main__":
    unittest.main()
