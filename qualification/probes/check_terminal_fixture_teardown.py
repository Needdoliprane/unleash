"""Linux-only audit of a terminal test's ownership of its packaged process host."""
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest


CASE = "track_b_a04_105_expired_renewal_approval_rejects_stale_and_disposes_pending_renewal"
ROOT = Path(__file__).resolve().parents[2]


def owned_handles(binary):
    handles = []
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            if not (proc / "exe").samefile(binary):
                continue
            fd = os.pidfd_open(int(proc.name))
            try:
                if (proc / "exe").samefile(binary):
                    handles.append((int(proc.name), fd))
                    continue
            except FileNotFoundError:
                pass
            os.close(fd)
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue
    return handles


class TerminalFixture(unittest.TestCase):
    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux /proc + pidfd requis")
    def test_expired_renewal_fixture_releases_its_packaged_host(self):
        target = Path(os.environ.get("CARGO_TARGET_DIR", str(ROOT / "target")))
        with tempfile.TemporaryDirectory(prefix="host-owner-") as directory:
            copy = Path(directory) / "unleash-process-host"
            shutil.copy2(target / "debug/unleash-process-host", copy)
            try:
                env = dict(os.environ, UNLEASH_TEST_PROCESS_HOST_BIN=str(copy))
                result = subprocess.run(
                    ["cargo", "test", "--offline", "--locked", "--all-features", "-p",
                     "unleash-daemon", "--test", "t_audit_track_b_privacy_guard", CASE, "--",
                     "--exact"],
                    cwd=ROOT, env=env, text=True, capture_output=True, timeout=100,
                )
                self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                self.assertIn(f"test {CASE} ... ok", result.stdout)
                deadline = time.monotonic() + 2
                while True:
                    handles = owned_handles(copy)
                    for _, fd in handles:
                        os.close(fd)
                    if not handles or time.monotonic() >= deadline:
                        break
                    time.sleep(.04)
                self.assertFalse(handles, f"fixture passed with host PIDs {[pid for pid, _ in handles]} still live")
            finally:
                for _, fd in owned_handles(copy):
                    try:
                        signal.pidfd_send_signal(fd, signal.SIGTERM)
                        poll = select.poll()
                        poll.register(fd, select.POLLIN)
                        if not poll.poll(1000):
                            signal.pidfd_send_signal(fd, signal.SIGKILL)
                            self.assertTrue(poll.poll(2000), "owned host did not exit")
                    except ProcessLookupError:
                        pass
                    finally:
                        os.close(fd)


if __name__ == "__main__":
    unittest.main()
