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

    def test_run_demo_suite_sh_executable_and_help(self) -> None:
        sh = ROOT / "tools" / "e2e" / "run-demo-suite.sh"
        self.assertTrue(sh.is_file())
        self.assertTrue(os.access(sh, os.X_OK), f"{sh} must be executable")
        res = subprocess.run([str(sh), "--help"], capture_output=True, text=True, check=False)
        self.assertEqual(res.returncode, 0)
        self.assertIn("--reset-compose", res.stdout)
        self.assertIn("ovtp_ops_pg_data", res.stdout)


if __name__ == "__main__":
    unittest.main()
