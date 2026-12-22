# SPDX-License-Identifier: Apache-2.0
"""Tests unitaires du runner `tools/e2e/run_extensions_test_suite.py`."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools" / "e2e"))

import run_extensions_test_suite as runner  # noqa: E402


class TestExtensionsRunner(unittest.TestCase):
    def test_catalog_has_unique_slugs_and_locked_cargo_args(self) -> None:
        slugs = [s.slug for s in runner.EXTENSION_SUITES]
        self.assertEqual(len(slugs), len(set(slugs)))
        self.assertGreaterEqual(len(slugs), 32)
        for suite in runner.EXTENSION_SUITES:
            if suite.runner == "cargo":
                self.assertEqual(suite.cargo_args[0], "test")
                self.assertIn("--locked", suite.cargo_args)
            else:
                self.assertIn(suite.runner, ("vitest", "python", "gui_gates"))
                self.assertTrue(suite.custom_cmd)

    def test_parse_vitest_and_python_unittest_totals(self) -> None:
        vitest_out = "\x1b[32m Test Files  73 passed (73)\n      Tests  569 passed (569)\x1b[0m\n"
        self.assertEqual(runner.parse_vitest_totals(vitest_out), (569, 0, 0))
        py_out = "..........\n----------------------------------------------------------------------\nRan 29 tests in 2.110s\n\nOK\n"
        self.assertEqual(runner.parse_python_unittest_totals(py_out), (29, 0, 0))

    def test_parse_cargo_test_totals_aggregates_multiple_binaries(self) -> None:
        sample = """
running 4 tests
test result: ok. 4 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.12s

running 12 tests
test result: ok. 11 passed; 1 failed; 0 ignored; 0 measured; 2 filtered out; finished in 1.50s
"""
        self.assertEqual(runner.parse_cargo_test_totals(sample), (15, 1, 1))

    def test_select_suites_filters_and_rejects_unknown(self) -> None:
        picked = runner.select_suites("ext-web-remote,ext-connectors-f013")
        self.assertEqual([s.slug for s in picked], ["ext-web-remote", "ext-connectors-f013"])
        with self.assertRaises(ValueError):
            runner.select_suites("ext-does-not-exist")

    def test_fiab_211_mixed_selection_reports_unknown_token(self) -> None:
        """FIAB-211: mixed valid + unknown CSV filter must diagnose the unmatched token."""
        with self.assertRaises(ValueError) as ctx:
            runner.select_suites("ext-connectors-f013,ext-tui-paritx")
        self.assertIn("ext-tui-paritx", str(ctx.exception))

    def test_fiab_242_journey_profiles_reports_has_no_unused_imports(self) -> None:
        """FIAB-242: qualification/probes/gui_v2/journey_profiles_reports.py has zero unused imports."""
        import ast

        target = ROOT / "qualification" / "probes" / "gui_v2" / "journey_profiles_reports.py"
        tree = ast.parse(target.read_text(encoding="utf-8"))
        imported: dict[str, int] = {}
        used: set[str] = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    imported[alias.asname or alias.name.split(".")[0]] = node.lineno
            elif isinstance(node, ast.ImportFrom):
                for alias in node.names:
                    if alias.name != "*":
                        imported[alias.asname or alias.name] = node.lineno
            elif isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load):
                used.add(node.id)
        unused = sorted(name for name in imported if name not in used)
        self.assertEqual(unused, [], f"unused imports in {target}: {unused}")

    def test_render_markdown_report_contains_totals_and_commands(self) -> None:
        res = [
            runner.SuiteRunResult(
                slug="ext-web-remote",
                title="unleash-web",
                category="Web",
                scope="crates/unleash-web",
                command="cargo test --locked -p unleash-web --all-features -- --test-threads=4",
                status="PASS",
                exit_code=0,
                passed=42,
                failed=0,
                ignored=0,
                duration_s=3.45,
            )
        ]
        md = runner.render_markdown_report(res, git_sha="a8d14d91", generated_at="2026-12-13T21:30:00+01:00")
        self.assertIn("**`PASS`** (`1/1` extensions vertes)", md)
        self.assertIn("**`42` PASS**", md)
        self.assertIn("`ext-web-remote`", md)
        self.assertIn("make test-extensions", md)


if __name__ == "__main__":
    unittest.main()
