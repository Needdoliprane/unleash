# SPDX-License-Identifier: Apache-2.0
import io
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from tools.e2e import run_deployments_matrix as matrix


class MatrixEvidence(unittest.TestCase):
    @patch.object(matrix, "load_bench_env", return_value={})
    @patch.object(matrix, "run_cmd_checked")
    def test_mysql_frontier_requires_executed_barrier_and_nonempty_inventory(self, run, _env):
        good = (0, "test t_f002_001_explicit_mysql_does_not_open_sqlite ... ok\ntest result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out")
        inventory = (0, "mysql::startup: test")
        for barrier, listing, expected in [
            ((0, "test result: ok. 0 passed; 0 failed"), inventory, False),
            (good, (0, "0 tests"), False),
            ((1, "failed"), inventory, False),
            (good, inventory, True),
        ]:
            with self.subTest(barrier=barrier, listing=listing):
                run.side_effect = [barrier, listing]
                result = matrix.check_c7_mysql()
                self.assertEqual(result.passed, expected)
                self.assertEqual(result.summary.startswith("PASS"), expected)

    @patch.object(matrix, "run_cmd_checked")
    def test_local_pack_requires_a_complete_final_count(self, run):
        for rc, message in [
            (0, "[PASS] one check OK"),
            (0, "ALL CHECKS OK: 23/23 PASS"),
            (0, "=== Quick Test Pack (--env local) 1/23 PASS ==="),
            (0, "=== Quick Test Pack (--env local) 1/1 PASS ==="),
            (0, "[FAIL] check\n=== Quick Test Pack (--env local) 23/23 PASS ==="),
            (1, "=== Quick Test Pack (--env local) 23/23 PASS ==="),
        ]:
            with self.subTest(message=message):
                run.return_value = rc, message
                result = matrix.check_c5_docker_compose()
                self.assertFalse(result.passed)
                self.assertNotIn("23/23", result.summary)

    @patch.object(matrix, "run_cmd_checked")
    def test_local_pack_summary_matches_the_producer(self, run):
        from tools.e2e import verify_quick_test_pack as pack

        output = io.StringIO()
        with (
            patch.object(pack, "load_users_map"),
            patch.object(pack, "make_strict_ssl_context"),
            patch.object(pack, "assert_login_and_revocation") as positive,
            patch.object(pack, "assert_oidc_denied_403") as negative,
            redirect_stdout(output),
        ):
            pack.verify_local(Path("unused"), Path("unused"))
        self.assertEqual((positive.call_count, negative.call_count), (8, 15))
        self.assertIn("23/23", output.getvalue().splitlines()[-1])
        run.return_value = 0, output.getvalue()
        result = matrix.check_c5_docker_compose()
        self.assertTrue(result.passed)
        self.assertIn("23/23", result.summary)
