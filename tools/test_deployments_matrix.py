# SPDX-License-Identifier: Apache-2.0
"""Tests de non-régression Mandat Actif 11 — Lot 3.1 : élimination des 9 faux verts
dans tools/e2e/run_deployments_matrix.py."""

from __future__ import annotations

import importlib.util
import json
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

REPO_ROOT = Path(__file__).resolve().parents[1]
MATRIX_PATH = REPO_ROOT / "tools" / "e2e" / "run_deployments_matrix.py"


def _load_matrix():
    spec = importlib.util.spec_from_file_location("run_deployments_matrix", MATRIX_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


class DeploymentsMatrixHonestyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.mtx = _load_matrix()

    def test_01_only_empty_is_rejected_with_nonzero_exit(self) -> None:
        with self.assertRaises(ValueError):
            self.mtx.parse_only_indices("")
        with self.assertRaises(ValueError):
            self.mtx.parse_only_indices(" , , ")
        self.assertEqual(self.mtx.main(["--only", ""]), 2)

    def test_02_only_unknown_or_out_of_range_index_is_rejected(self) -> None:
        for bad in ("0", "11", "99", "1,42", "-1"):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    self.mtx.parse_only_indices(bad)
                self.assertEqual(self.mtx.main(["--only", bad]), 2)

    def test_03_only_non_numeric_is_rejected(self) -> None:
        with self.assertRaises(ValueError):
            self.mtx.parse_only_indices("abc")
        self.assertEqual(self.mtx.main(["--only", "1,foo"]), 2)

    def test_04_docker_compose_partial_1_of_23_never_passes(self) -> None:
        passed, summary = self.mtx.evaluate_compose_output(0, "=== Quick Test Pack (--env local) 1/23 PASS ===\n")
        self.assertFalse(passed, f"1/23 must NEVER pass: {summary}")
        self.assertNotIn("PASS", summary)
        self.assertIn("1/23", summary)

        passed2, summary2 = self.mtx.evaluate_compose_output(0, "OK\n[FAIL] check 2\n22/23 PASS\n")
        self.assertFalse(passed2, f"22/23 with [FAIL] must NEVER pass: {summary2}")

    def test_05_docker_compose_full_23_of_23_passes_with_observed_counts(self) -> None:
        passed, summary = self.mtx.evaluate_compose_output(0, "=== Quick Test Pack (--env local) 23/23 PASS ===\n")
        self.assertTrue(passed, summary)
        self.assertIn("23/23", summary)

    def test_06_mysql_zero_passed_four_ignored_never_passes(self) -> None:
        out_barrier = "test result: ok. 0 passed; 0 failed; 4 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
        out_list = "daemon::mysql_startup::tests::t_mysql_1: test\n"
        passed, passed_cnt, ignored_cnt, listed = self.mtx.evaluate_mysql_boundary(
            0, out_barrier, 0, out_list, True
        )
        self.assertFalse(passed)
        self.assertEqual(passed_cnt, 0)
        self.assertEqual(ignored_cnt, 4)
        self.assertEqual(listed, 1)

        out_ok = "test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s\n"
        passed_ok, passed_cnt2, ignored_cnt2, _ = self.mtx.evaluate_mysql_boundary(
            0, out_ok, 0, out_list, True
        )
        self.assertFalse(passed_ok, "the named MySQL test is missing")
        named = "test t_f002_001_explicit_mysql_does_not_open_sqlite ... ok\n" + out_ok
        for trace, expected in [(named, True), (named.replace("4 passed", "1 passed"), False),
                                (named.replace("0 ignored", "1 ignored"), False)]:
            with self.subTest(trace=trace):
                self.assertEqual(self.mtx.evaluate_mysql_boundary(0, trace, 0, out_list, True)[0], expected)
        self.assertEqual(passed_cnt2, 4)
        self.assertEqual(ignored_cnt2, 0)

    def test_07_sse_resume_requires_strictly_newer_seq_and_matching_project(self) -> None:
        stream = "00000000-0000-4000-8000-000000000001"
        target_proj = "00000000-0000-4000-8000-0000000000aa"
        other_proj = "00000000-0000-4000-8000-0000000000bb"

        # Stale seq == prev_seq on same stream MUST fail
        stale_chunk = f"id: {stream}:5\ndata: {json.dumps({'kind': 'events', 'events': [{'project_id': target_proj}]})}\n\n"
        with self.assertRaises(AssertionError):
            self.mtx.verify_sse_resume_chunk(stale_chunk, stream, 5, target_proj)

        # Newer seq > prev_seq but unrelated project MUST fail
        other_chunk = f"id: {stream}:6\ndata: {json.dumps({'kind': 'events', 'events': [{'project_id': other_proj}]})}\n\n"
        with self.assertRaises(AssertionError):
            self.mtx.verify_sse_resume_chunk(other_chunk, stream, 5, target_proj)

        # Strictly newer seq + matching project MUST pass
        good_chunk = f"id: {stream}:7\ndata: {json.dumps({'kind': 'events', 'events': [{'aggregate_id': target_proj}]})}\n\n"
        self.assertEqual(self.mtx.verify_sse_resume_chunk(good_chunk, stream, 5, target_proj), 7)

    def test_08_k8s_parity_rejects_old_digest_when_candidate_digest_specified(self) -> None:
        old_dig = "sha256:" + "a" * 64
        cand_dig = "sha256:" + "b" * 64
        kv = {
            "DEV_IMG": f"registry.k8s.home.arpa/dev/unleash:sha-old@{old_dig}",
            "QA_IMG": f"docker.io/dolicorp/unleash:sha-old@{old_dig}",
            "DEV_PSS": "restricted",
            "QA_PSS": "restricted",
            "DEV_SC": "truenas-nfs-dev",
            "QA_SC": "truenas-nfs-qa",
            "QA_SECRETS": "",
        }
        ok_mismatch, _, _ = self.mtx.evaluate_k8s_parity(0, kv, expected_digest=cand_dig)
        self.assertFalse(ok_mismatch, "old cluster digest must FAIL when candidate digest differs")

        kv_match = {
            **kv,
            "DEV_IMG": f"registry.k8s.home.arpa/dev/unleash:sha-new@{cand_dig}",
            "QA_IMG": f"docker.io/dolicorp/unleash:sha-new@{cand_dig}",
        }
        ok_match, dev_d, qa_d = self.mtx.evaluate_k8s_parity(0, kv_match, expected_digest=cand_dig)
        self.assertTrue(ok_match)
        self.assertEqual(dev_d, cand_dig)
        self.assertEqual(qa_d, cand_dig)

    def test_09_cargo_zero_passed_suite_is_rejected_and_check_c5_uses_parser(self) -> None:
        counts = self.mtx.parse_cargo_test_counts(
            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out; finished in 0.00s\n"
        )
        self.assertEqual(counts, (0, 0, 0))
        with patch.object(self.mtx, "run_cmd_checked", return_value=(0, "1/23 PASS\n")):
            res = self.mtx.check_c5_docker_compose()
        self.assertFalse(res.passed)


if __name__ == "__main__":
    unittest.main()
