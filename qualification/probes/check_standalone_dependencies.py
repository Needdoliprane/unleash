"""Verify the runtime dependency graph of the standalone product offline."""
from pathlib import Path
import subprocess
import unittest


ROOT = Path(__file__).resolve().parents[2]


class StandaloneDependencies(unittest.TestCase):
    def test_bootstrap_is_outside_runtime_graphs(self):
        for package in ("unleash-daemon", "unleash-client", "unleash-tui", "unleash-gui"):
            with self.subTest(package=package):
                graph = subprocess.check_output(
                    ["cargo", "tree", "--locked", "--offline", "--all-features", "-p", package,
                     "--edges", "normal", "--prefix", "none", "--format", "{p}"],
                    cwd=ROOT, text=True, timeout=60,
                )
                names = {line.split()[0] for line in graph.splitlines() if line}
                self.assertIn(package, names)
                self.assertNotIn("unleash-aifm-bootstrap", names)


if __name__ == "__main__":
    unittest.main()
