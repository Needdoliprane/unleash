#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Unit tests for `tools/ci/rust_coverage_ratchet.py` (M296 Phase 1 stable LLVM prod-only ratchet)."""
from __future__ import annotations

import inspect
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rust_coverage_ratchet as mod


class TestRustCoverageRatchet(unittest.TestCase):
    def _sample_export(self, repo: Path, *, covered_regions: int = 85, total_regions: int = 100) -> dict:
        return {
            "data": [
                {
                    "files": [
                        {
                            "filename": str(repo / "crates/unleash-domain/src/ids.rs"),
                            "summary": {
                                "regions": {
                                    "count": total_regions,
                                    "covered": covered_regions,
                                    "notcovered": total_regions - covered_regions,
                                },
                                "lines": {"count": 200, "covered": 180},
                            },
                        },
                        # Must be excluded: test helper inside src/
                        {
                            "filename": str(repo / "crates/unleash-domain/src/ids_tests.rs"),
                            "summary": {
                                "regions": {"count": 500, "covered": 500, "notcovered": 0},
                                "lines": {"count": 500, "covered": 500},
                            },
                        },
                        # Must be excluded: integration test under tests/
                        {
                            "filename": str(repo / "crates/unleash-domain/tests/state_transitions.rs"),
                            "summary": {
                                "regions": {"count": 300, "covered": 300, "notcovered": 0},
                                "lines": {"count": 300, "covered": 300},
                            },
                        },
                        # Must be excluded: stdlib / cargo cache
                        {
                            "filename": "/root/.rustup/toolchains/1.94.1/lib/rustlib/src/rust/library/std/src/lib.rs",
                            "summary": {
                                "regions": {"count": 100, "covered": 0, "notcovered": 100},
                                "lines": {"count": 100, "covered": 0},
                            },
                        },
                        # Must be excluded: crate outside configured scope
                        {
                            "filename": str(repo / "crates/unleash-gui/src/main.rs"),
                            "summary": {
                                "regions": {"count": 100, "covered": 0, "notcovered": 100},
                                "lines": {"count": 100, "covered": 0},
                            },
                        },
                    ]
                }
            ]
        }

    def test_zero_unstable_bootstrap_or_z_flags_in_runner(self) -> None:
        src = inspect.getsource(mod.run_coverage_measurement)
        self.assertIn("-C instrument-coverage", src)
        self.assertNotIn("-Z coverage-options", src)
        self.assertNotIn('env["RUSTC_BOOTSTRAP"]', src)

    def test_excludes_tests_stdlib_and_unscoped_crates_from_denominator(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            (repo / "crates/unleash-domain/src").mkdir(parents=True)
            (repo / "crates/unleash-domain/src/ids.rs").write_text("pub fn id() -> u32 { 1 }\n", encoding="utf-8")
            payload = self._sample_export(repo, covered_regions=84, total_regions=100)
            agg = mod.aggregate_llvm_cov_export(
                payload,
                repo_root=repo,
                crates=["unleash-domain"],
            )
            self.assertEqual(agg["files_counted"], 1)
            self.assertEqual(agg["totals"]["regions"]["count"], 100)
            self.assertEqual(agg["totals"]["regions"]["covered"], 84)
            self.assertAlmostEqual(agg["branch_coverage_pct"], 84.0)
            self.assertAlmostEqual(agg["region_coverage_pct"], 84.0)
            self.assertAlmostEqual(agg["line_coverage_pct"], 90.0)
            self.assertEqual(agg["excluded_test_files_count"], 2)

    def test_inline_cfg_test_blocks_are_excluded_from_segments(self) -> None:
        src = """\
pub fn classify(x: i32) -> &'static str {
    let brace_lit = '{';
    let raw = r#"not a } closing brace"#;
    let _ = (brace_lit, raw);
    if x > 0 {
        "pos"
    } else {
        "nonpos"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample() {
        assert_eq!(classify(1), "pos");
    }
}
"""
        test_lines = mod.compute_inline_test_lines(src)
        self.assertNotIn(1, test_lines)
        self.assertNotIn(10, test_lines)
        self.assertIn(12, test_lines)
        self.assertIn(20, test_lines)

        # Segments: lines 1..10 have 3 prod regions (2 covered, 1 missed); lines 12..20 have 4 test regions (all 0 or all covered)
        segments = [
            [1, 1, 5, True, True, False],
            [5, 8, 5, True, True, False],
            [7, 12, 0, True, True, False],
            [10, 2, 0, False, False, False],
            [17, 5, 100, True, True, False],
            [18, 9, 100, True, True, False],
            [19, 6, 0, False, False, False],
        ]
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            p = repo / "crates/unleash-domain/src/classify.rs"
            p.parent.mkdir(parents=True)
            p.write_text(src, encoding="utf-8")
            payload = {
                "data": [
                    {
                        "files": [
                            {
                                "filename": str(p),
                                "segments": segments,
                                "summary": {
                                    "regions": {"count": 5, "covered": 4},
                                    "lines": {"count": 12, "covered": 10},
                                },
                            }
                        ]
                    }
                ]
            }
            agg = mod.aggregate_llvm_cov_export(
                payload,
                repo_root=repo,
                crates=["unleash-domain"],
            )
            self.assertEqual(agg["inline_test_files_trimmed"], 1)
            self.assertEqual(agg["totals"]["regions"]["count"], 3)
            self.assertEqual(agg["totals"]["regions"]["covered"], 2)
            self.assertAlmostEqual(agg["branch_coverage_pct"], 66.67)

    def test_documented_exclusions_and_globs_exclude_files_and_report_reasons(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            (repo / "crates/unleash-store/src/mysql").mkdir(parents=True)
            (repo / "crates/unleash-store/src/mysql/schema.rs").write_text("// mysql\n", encoding="utf-8")
            (repo / "crates/unleash-store/src/store.rs").write_text("// sqlite\n", encoding="utf-8")
            payload = {
                "data": [
                    {
                        "files": [
                            {
                                "filename": str(repo / "crates/unleash-store/src/mysql/schema.rs"),
                                "summary": {
                                    "regions": {"count": 100, "covered": 0},
                                    "lines": {"count": 100, "covered": 0},
                                },
                            },
                            {
                                "filename": str(repo / "crates/unleash-store/src/store.rs"),
                                "summary": {
                                    "regions": {"count": 100, "covered": 90},
                                    "lines": {"count": 100, "covered": 92},
                                },
                            },
                        ]
                    }
                ]
            }
            doc_excl = [
                {
                    "path": "crates/unleash-store/src/mysql/**",
                    "reason": "Live MySQL adapter covered by Homelab E2E",
                }
            ]
            agg = mod.aggregate_llvm_cov_export(
                payload,
                repo_root=repo,
                crates=["unleash-store"],
                documented_exclusions=doc_excl,
            )
            self.assertEqual(agg["files_counted"], 1)
            self.assertAlmostEqual(agg["branch_coverage_pct"], 90.0)
            self.assertEqual(len(agg["excluded_documented"]), 1)
            self.assertEqual(
                agg["excluded_documented"][0]["path"], "crates/unleash-store/src/mysql/schema.rs"
            )

    def test_ratchet_passes_when_above_threshold_and_fails_on_regression(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            (repo / "crates/unleash-domain/src").mkdir(parents=True)
            (repo / "crates/unleash-domain/src/ids.rs").write_text("// ok\n", encoding="utf-8")

            ok_agg = mod.aggregate_llvm_cov_export(
                self._sample_export(repo, covered_regions=83, total_regions=100),
                repo_root=repo,
                crates=["unleash-domain"],
            )
            ok, errs = mod.evaluate_ratchet(ok_agg, min_branch_pct=82.0, min_line_pct=85.0)
            self.assertTrue(ok)
            self.assertEqual(errs, [])

            bad_agg = mod.aggregate_llvm_cov_export(
                self._sample_export(repo, covered_regions=79, total_regions=100),
                repo_root=repo,
                crates=["unleash-domain"],
            )
            ok2, errs2 = mod.evaluate_ratchet(bad_agg, min_branch_pct=80.0, min_line_pct=85.0)
            self.assertFalse(ok2)
            self.assertTrue(any("79.00%" in e and "80.00%" in e for e in errs2))

    def test_ratchet_fails_closed_when_region_count_is_zero(self) -> None:
        agg = {
            "files_counted": 1,
            "branch_coverage_pct": 0.0,
            "line_coverage_pct": 95.0,
            "totals": {"regions": {"count": 0, "covered": 0, "notcovered": 0}},
            "per_crate": {},
        }
        ok, errs = mod.evaluate_ratchet(agg, min_branch_pct=80.0, min_line_pct=80.0)
        self.assertFalse(ok)
        self.assertTrue(any("Zero LLVM region" in e for e in errs))

    def test_discover_test_binaries_filters_packages_and_deduplicates(self) -> None:
        lines = [
            json.dumps(
                {
                    "reason": "compiler-artifact",
                    "package_id": "path+file:///repo/crates/unleash-domain#1.0.0",
                    "manifest_path": "/repo/crates/unleash-domain/Cargo.toml",
                    "profile": {"test": True},
                    "executable": "/target/debug/deps/unleash_domain-abc",
                }
            ),
            json.dumps(
                {
                    "reason": "compiler-artifact",
                    "package_id": "path+file:///repo/crates/unleash-scheduler#unleash-scheduler@1.0.0",
                    "profile": {"test": True},
                    "executable": "/target/debug/deps/unleash_scheduler-xyz",
                }
            ),
            json.dumps(
                {
                    "reason": "compiler-artifact",
                    "package_id": "path+file:///repo/crates/unleash-gui#1.0.0",
                    "manifest_path": "/repo/crates/unleash-gui/Cargo.toml",
                    "profile": {"test": True},
                    "executable": "/target/debug/deps/unleash_gui-def",
                }
            ),
            json.dumps(
                {
                    "reason": "compiler-artifact",
                    "package_id": "path+file:///repo/crates/unleash-domain#1.0.0",
                    "profile": {"test": False},
                    "executable": "/target/debug/unleash-domain",
                }
            ),
        ]
        bins = mod.discover_test_binaries(
            lines, allowed_packages={"unleash-domain", "unleash-scheduler"}
        )
        self.assertEqual(
            bins,
            ["/target/debug/deps/unleash_domain-abc", "/target/debug/deps/unleash_scheduler-xyz"],
        )


if __name__ == "__main__":
    unittest.main()
