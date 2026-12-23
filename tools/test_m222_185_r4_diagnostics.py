# SPDX-License-Identifier: Apache-2.0
"""Tests M222 (185-R4) — Diagnostics de suites & découverte Python (FIAB-962..966)."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "tools" / "e2e"))

import run_extensions_test_suite as runner  # noqa: E402


class TestM222R4Diagnostics(unittest.TestCase):
    # FIAB-962: Skipped Python suite cannot pass via auxiliary checks or misparse printed failures=42.
    def test_fiab_962_skipped_python_suite_cannot_pass_via_extra_checks(self) -> None:
        only_skipped = (
            "s\n"
            "----------------------------------------------------------------------\n"
            "Ran 1 test in 0.001s\n\n"
            "OK (skipped=1)\n"
        )
        self.assertEqual(runner.parse_python_unittest_totals(only_skipped), (0, 0, 1))

        mixed = (
            ".s\n"
            "----------------------------------------------------------------------\n"
            "Ran 2 tests in 0.002s\n\n"
            "OK (skipped=1)\n"
        )
        self.assertEqual(runner.parse_python_unittest_totals(mixed), (1, 0, 1))

        noisy_stdout = (
            "diagnostic output failures=42 errors=7 skipped=9\n"
            ".\n"
            "----------------------------------------------------------------------\n"
            "Ran 1 test in 0.001s\n\n"
            "OK\n"
        )
        self.assertEqual(runner.parse_python_unittest_totals(noisy_stdout), (1, 0, 0))

        expected_fail = (
            "x\n"
            "----------------------------------------------------------------------\n"
            "Ran 1 test in 0.001s\n\n"
            "OK (expected failures=1)\n"
        )
        self.assertEqual(runner.parse_python_unittest_totals(expected_fail), (0, 0, 1))

        suite = runner.ExtensionSuite(
            slug="ext-docs-examples-and-contracts",
            title="Docs",
            category="Docs",
            scope="tools/",
            cargo_args=(),
            runner="python",
            custom_cmd=("python3", "-m", "unittest"),
        )
        fake_primary = mock.Mock(returncode=0, stdout="", stderr=only_skipped)
        fake_extra = mock.Mock(returncode=0, stdout="ok", stderr="")
        with mock.patch.object(
            runner.subprocess,
            "run",
            side_effect=[fake_primary, fake_extra, fake_extra],
        ):
            res = runner.run_extension_suite(suite, repo_root=REPO_ROOT, env={}, test_threads=1)
        self.assertEqual(res.status, "FAIL")
        self.assertNotEqual(res.exit_code, 0)
        self.assertEqual(res.ignored, 1)

    # FIAB-963: Vitest parser preserves lone failure or lone skip when passed is absent.
    def test_fiab_963_vitest_totals_preserve_single_failure_or_skip_without_passed(self) -> None:
        self.assertEqual(
            runner.parse_vitest_totals(" Test Files  1 passed (1)\n      Tests  1 passed (1)\n"),
            (1, 0, 0),
        )
        self.assertEqual(
            runner.parse_vitest_totals(
                " Test Files  1 failed | 1 passed (2)\n      Tests  1 failed | 2 passed | 1 skipped (4)\n"
            ),
            (2, 1, 1),
        )
        self.assertEqual(
            runner.parse_vitest_totals(" Test Files  1 failed (1)\n      Tests  1 failed (1)\n"),
            (0, 1, 0),
        )
        self.assertEqual(
            runner.parse_vitest_totals(" Test Files  1 skipped (1)\n      Tests  1 skipped (1)\n"),
            (0, 0, 1),
        )

    # FIAB-964: ANSI color & charset sequences in libtest output must not zero Cargo counts.
    def test_fiab_964_libtest_ansi_colored_output_preserves_cargo_counts(self) -> None:
        plain = (
            "running 2 tests\n"
            "test alpha ... ok\n"
            "test beta ... ignored\n"
            "test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        )
        colored = (
            "running 2 tests\n"
            "test alpha ... \x1b[32mok\x1b(B\x1b[m\n"
            "test beta ... \x1b[33mignored\x1b(B\x1b[m\n"
            "test result: \x1b[32mok\x1b(B\x1b[m. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        )
        self.assertEqual(runner.parse_cargo_test_totals(plain), (1, 0, 1))
        self.assertEqual(runner.parse_cargo_test_totals(colored), (1, 0, 1))

    # FIAB-965: Unittest discovery from tools/ must include the 6 offline project witness tests in tools/e2e/.
    def test_fiab_965_python_unittest_discovery_includes_e2e_project_recovery_witness(self) -> None:
        def iter_test_ids(suite: unittest.TestSuite) -> list[str]:
            found: list[str] = []
            for item in suite:
                if isinstance(item, unittest.TestSuite):
                    found.extend(iter_test_ids(item))
                else:
                    found.append(item.id())
            return found

        direct_loader = unittest.TestLoader()
        direct_ids = iter_test_ids(
            direct_loader.discover(
                start_dir=str(REPO_ROOT / "tools" / "e2e"),
                pattern="test_project_recovery_witness.py",
                top_level_dir=str(REPO_ROOT / "tools" / "e2e"),
            )
        )
        self.assertEqual(len(direct_ids), 6)

        parent_loader = unittest.TestLoader()
        parent_ids = iter_test_ids(
            parent_loader.discover(
                start_dir=str(REPO_ROOT / "tools"),
                pattern="test_project_recovery_witness.py",
                top_level_dir=str(REPO_ROOT / "tools"),
            )
        )
        parent_methods = {tid.rsplit(".", 1)[-1] for tid in parent_ids}
        direct_methods = {tid.rsplit(".", 1)[-1] for tid in direct_ids}
        self.assertEqual(parent_methods, direct_methods)
        self.assertEqual(len(parent_ids), 6)

    # FIAB-966: Markdown report replay command must pass ONLY=<selected slugs> instead of all 32 suites.
    def test_fiab_966_markdown_report_replay_command_scopes_only_selected_suites(self) -> None:
        single = [
            runner.SuiteRunResult(
                slug="ext-docs-examples-and-contracts",
                title="Docs",
                category="Docs",
                scope="tools/",
                command="python3 -m unittest",
                status="PASS",
                exit_code=0,
                passed=5,
                failed=0,
                ignored=1,
                duration_s=0.12,
            )
        ]
        md = runner.render_markdown_report(
            single,
            git_sha="deadbeef",
            generated_at="2026-12-22T14:00:00+01:00",
        )
        self.assertIn("`make test-extensions ONLY=ext-docs-examples-and-contracts`", md)
        self.assertIn("ignorés ou échecs attendus", md)
        # Re-selecting with the emitted ONLY token must yield exactly 1 suite (not 32).
        selected = runner.select_suites("ext-docs-examples-and-contracts")
        self.assertEqual([s.slug for s in selected], ["ext-docs-examples-and-contracts"])


if __name__ == "__main__":
    unittest.main()
