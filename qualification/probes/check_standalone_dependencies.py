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
                self.assertNotIn("unleash-web", names)

    def test_gui_core_is_tauri_and_storage_agnostic(self):
        graph = subprocess.check_output(
            ["cargo", "tree", "--locked", "--offline", "--all-features", "-p", "unleash-gui-core",
             "--edges", "normal", "--prefix", "none", "--format", "{p}"],
            cwd=ROOT, text=True, timeout=60,
        )
        names = {line.split()[0] for line in graph.splitlines() if line}
        self.assertIn("unleash-gui-core", names)
        for forbidden in (
            "tauri",
            "tauri-build",
            "rusqlite",
            "sqlx",
            "unleash-store",
            "unleash-daemon",
            "unleash-web",
            "unleash-aifm-bootstrap",
            "unleash-update",
        ):
            self.assertNotIn(forbidden, names)

    def test_web_is_storage_and_tauri_agnostic(self):
        graph = subprocess.check_output(
            ["cargo", "tree", "--locked", "--offline", "--all-features", "-p", "unleash-web",
             "--edges", "normal", "--prefix", "none", "--format", "{p}"],
            cwd=ROOT, text=True, timeout=60,
        )
        names = {line.split()[0] for line in graph.splitlines() if line}
        self.assertIn("unleash-web", names)
        for forbidden in (
            "rusqlite",
            "sqlx",
            "unleash-store",
            "unleash-daemon",
            "tauri",
            "tauri-build",
            "unleash-aifm-bootstrap",
        ):
            self.assertNotIn(forbidden, names)


if __name__ == "__main__":
    unittest.main()
