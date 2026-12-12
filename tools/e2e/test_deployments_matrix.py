# SPDX-License-Identifier: Apache-2.0
import unittest
from unittest.mock import patch

from tools.e2e import run_deployments_matrix as matrix


class MatrixEvidence(unittest.TestCase):
    @patch.object(matrix, "load_bench_env", return_value={})
    @patch.object(matrix, "run_cmd_checked")
    def test_mysql_frontier_requires_executed_barrier_and_nonempty_inventory(self, run, _env):
        good = (0, "test t_f002_001_explicit_mysql_does_not_open_sqlite ... ok\ntest result: ok. 4 passed; 0 failed; 0 ignored")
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
