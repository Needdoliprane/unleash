# SPDX-License-Identifier: Apache-2.0
"""Exercise only Check 10b's GetProject verdict, without running any service checks."""
import ast
import json
from pathlib import Path
import unittest

HERE = Path(__file__).parent
PROJECT = "00000000-0000-4000-8000-000000000185"
NAME = f"k8s-e2e-qa-{PROJECT[:8]}"


class ProjectWitness(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        source = (HERE / "verify_k8s_unleash.py").read_text(encoding="utf-8")
        fn = next(
            n for n in ast.parse(source).body
            if isinstance(n, ast.FunctionDef)
            and n.name == "verify_healthz_and_hard_kill_persistence"
        )
        # Isolate the consumer of the response, between the request and cleanup.
        start = next(
            i for i, n in enumerate(fn.body)
            if isinstance(n, ast.Assign)
            and "body_gp" in {x.id for x in ast.walk(n.targets[0]) if isinstance(x, ast.Name)}
        ) + 1
        end = next(i for i, n in enumerate(fn.body) if i >= start and isinstance(n, ast.Expr))
        block = ast.Module(body=fn.body[start:end], type_ignores=[])
        if not block.body or any(
            ast.unparse(node.func) not in {"json.loads", "isinstance", "RuntimeError", "body_gp.decode",
                                           "response.get", "row.get"}
            for node in ast.walk(block) if isinstance(node, ast.Call)
        ):
            raise ValueError("Check 10b response validation changed, review the fixture")
        cls.check = compile(block, "<GetProject verdict>", "exec")
        cls.report = next(ast.unparse(n) for n in fn.body if "Check 10b (" in ast.unparse(n)
                          and ast.unparse(n).startswith("print("))

    def observe(self, row, status=200, sequence=20):
        data = {"result": row, "watermark": {"stream_id": "stream", "sequence": sequence}}
        exec(self.check, {"json": json, "st_gp": status, "body_gp": json.dumps(data).encode(),
                          "proj_id": PROJECT, "env": "qa"})

    def test_exact_project_can_be_present_despite_position_regression(self):
        for sequence in [19, 20, 21]:
            self.observe({"project_id": PROJECT, "name": NAME}, sequence=sequence)
        self.assertIn("journal position not measured", self.report)

    def test_id_in_a_different_field_is_not_a_match(self):
        with self.assertRaises((AssertionError, RuntimeError)):
            self.observe({"project_id": "other", "name": NAME, "description": PROJECT})

    def test_id_must_match_exactly(self):
        with self.assertRaises((AssertionError, RuntimeError)):
            self.observe({"project_id": PROJECT + "0", "name": NAME})

    def test_project_name_must_also_match(self):
        with self.assertRaises((AssertionError, RuntimeError)):
            self.observe({"project_id": PROJECT, "name": "Old copy"})

    def test_http_failure_or_missing_record(self):
        for status, row in [(404, {"project_id": PROJECT, "name": NAME}), (200, None), (200, [])]:
            with self.subTest(status=status, row=row), self.assertRaises((AssertionError, RuntimeError)):
                self.observe(row, status=status)

    def test_guide_separates_project_presence_and_position_evidence(self):
        guide = (HERE.parents[1] / "docs" / "deployment-ha.md").read_text(encoding="utf-8")
        self.assertNotIn("sans régression (epoch, seq)", guide)
        self.assertIn("10b ne mesure ni l’époque ni la séquence", guide)
