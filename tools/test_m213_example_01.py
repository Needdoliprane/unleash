# SPDX-License-Identifier: Apache-2.0
"""Tests M213 (185-R3) pour examples/01-first-project-and-mission/run.sh (FIAB-672, FIAB-673)."""

from __future__ import annotations

import contextlib
import io
import textwrap
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
EXAMPLE_01 = REPO_ROOT / "examples" / "01-first-project-and-mission" / "run.sh"


def run_example_01_snapshot_fragment(
    *, epoch: int = 13, missing_mission: bool = False, terminal_state: str = "completed"
) -> tuple[str, Exception | None]:
    src = EXAMPLE_01.read_text(encoding="utf-8")
    frag = src[src.index('    snap = cli.run_json("snapshot")') : src.index('print("[OK] Exemple 01')]
    ok_line = next(line for line in src.splitlines() if line.startswith('print("[OK] Exemple 01'))
    body = textwrap.dedent(frag) + "\n" + ok_line

    project = "00000000-0000-4000-8000-000000000001"
    mission = "00000000-0000-4000-8000-000000000002"
    cmd = "00000000-0000-4000-8000-000000000003"
    projects = [{"project_id": project}]
    snapshot = {
        "daemon": {"daemon_epoch": epoch},
        "projects": projects,
        "missions": []
        if missing_mission
        else [{"mission_id": mission, "project_id": project, "state": "active"}],
    }

    class FakeCli:
        def run_json(self, *args: str) -> dict[str, object]:
            table: dict[tuple[str, ...], dict[str, object]] = {
                ("snapshot",): {"watermark": {}, "snapshot": snapshot},
                ("project", "list"): {"result": projects},
                ("receipt", cmd): {"receipt": {"state": terminal_state, "command_id": cmd}},
            }
            return table[args]

    output = io.StringIO()
    err: Exception | None = None
    try:
        with contextlib.redirect_stdout(output):
            exec(
                compile(body, "exemple-01-formatage", "exec"),
                {
                    "cli": FakeCli(),
                    "m_rcpt": {"command_id": cmd},
                    "proj_id": project,
                    "mission_id": mission,
                },
            )
    except (ValueError, RuntimeError) as exc:
        err = exc
    return output.getvalue(), err


class TestM213Example01(unittest.TestCase):
    def test_fiab_672_example_01_prints_actual_daemon_epoch(self) -> None:
        for expected_epoch in (1, 13, 412):
            out, err = run_example_01_snapshot_fragment(epoch=expected_epoch)
            self.assertIsNone(err)
            self.assertIn(f"daemon_epoch={expected_epoch},", out)

    def test_fiab_673_example_01_fails_without_active_mission_or_completed_receipt(self) -> None:
        ok_out, ok_err = run_example_01_snapshot_fragment()
        self.assertIsNone(ok_err)
        self.assertIn("[OK]", ok_out)

        missing_out, missing_err = run_example_01_snapshot_fragment(missing_mission=True)
        self.assertIsNotNone(missing_err)
        self.assertNotIn("[OK]", missing_out)

        accepted_out, accepted_err = run_example_01_snapshot_fragment(terminal_state="accepted")
        self.assertIsNotNone(accepted_err)
        self.assertNotIn("[OK]", accepted_out)


if __name__ == "__main__":
    unittest.main()
