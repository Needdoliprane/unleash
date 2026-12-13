#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Offline regression harness for AUD-UNL-003, AUD-UNL-019, and AUD-UNL-020:
- Verifies K8s deployment manifest uses fail-closed `--hydrate-only`, periodic `--persist-sync-dir`,
  offloaded `--backups-dir`, merged CA bundle, and real RPC / `/api/v1/healthz` probes.
- Exercises real `unleashd` binary against SIGKILL + orphan `data.old.*` recovery + fail-closed
  corrupt persistence refusal when the compiled binary is present.
"""

from __future__ import annotations

import json
import os
import signal
import sqlite3
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DEPLOYMENT_YAML = REPO_ROOT / "deploy" / "k8s" / "base" / "deployment.yaml"
VERIFY_K8S_SCRIPT = REPO_ROOT / "tools" / "e2e" / "verify_k8s_unleash.py"


def _find_unleashd_binary() -> Path | None:
    candidates: list[Path] = []
    if env_bin := os.environ.get("UNLEASH_DAEMON_BIN"):
        candidates.append(Path(env_bin))
    if target_dir := os.environ.get("CARGO_TARGET_DIR"):
        candidates.append(Path(target_dir) / "debug" / "unleashd")
        candidates.append(Path(target_dir) / "release" / "unleashd")
    candidates.extend(
        [
            Path("/Volumes/Home/MacStudioData/Caches/unleash-cargo-target/debug/unleashd"),
            REPO_ROOT / "target" / "debug" / "unleashd",
        ]
    )
    for cand in candidates:
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand
    return None


class K8sPersistenceAndProbesTests(unittest.TestCase):
    def test_k8s_deployment_uses_atomic_persist_and_real_rpc_probes(self) -> None:
        text = DEPLOYMENT_YAML.read_text(encoding="utf-8")
        # AUD-UNL-003: no fragile shell mv swap; uses built-in fail-closed hydrate & periodic sync.
        self.assertIn("--hydrate-only", text)
        self.assertIn("--persist-sync-dir", text)
        self.assertIn("--persist-sync-interval-secs", text)
        self.assertIn("--backups-dir", text)
        self.assertNotIn("sync_to_persist()", text)
        self.assertNotIn("mv /var/lib/unleash-persist/data", text)

        # AUD-UNL-020: unleashd probes run real RPC status, unleash-web probes hit /api/v1/healthz.
        self.assertIn("/usr/local/bin/unleash", text)
        self.assertIn("path: /api/v1/healthz", text)
        self.assertNotIn("path: /api/v1/auth/status", text)
        # Ensure `test -S` is not used in startup/readiness/liveness probes of unleashd.
        probes_section = text.split("startupProbe:", 1)[1].split("containers:", 1)[0]
        unleashd_probes = probes_section.split("- name: unleash-web", 1)[0]
        self.assertNotIn("test -S", unleashd_probes)

        # Piste 12: merged CA bundle preserves system CAs alongside OVPT CA.
        self.assertIn("ca-bundle.crt", text)

        # Mandat 23 HA-Warm-Recovery hardening: explicit exemption annotations, selector label, preStop drain.
        self.assertIn("app: unleash", text)
        self.assertIn('ovpt.io/ha-tier: "HA-Warm-Recovery"', text)
        self.assertIn("preStop:", text)
        self.assertIn("terminationGracePeriodSeconds: 60", text)

    def test_prod_ha_overlay_declares_active_web_and_lease_coordinator(self) -> None:
        prod_dir = REPO_ROOT / "deploy" / "k8s" / "overlays" / "prod-ha"
        web_yaml = (prod_dir / "deployment-web-ha.yaml").read_text(encoding="utf-8")
        daemon_yaml = (prod_dir / "deployment-daemon-ha.yaml").read_text(encoding="utf-8")
        pdb_yaml = (prod_dir / "pdb.yaml").read_text(encoding="utf-8")
        rbac_yaml = (prod_dir / "rbac-lease.yaml").read_text(encoding="utf-8")
        web_toml = (prod_dir / "unleash-web.toml").read_text(encoding="utf-8")

        self.assertIn("replicas: 3", web_yaml)
        self.assertIn("maxUnavailable: 0", web_yaml)
        self.assertIn("topologySpreadConstraints:", web_yaml)
        self.assertIn("preStop:", web_yaml)
        self.assertIn("session_signing_key_file", web_toml)
        self.assertIn("session_revocation_file", web_toml)

        self.assertIn("replicas: 2", daemon_yaml)
        self.assertIn("topologySpreadConstraints:", daemon_yaml)
        self.assertIn("UNLEASH_HA_LEASE_NAME", daemon_yaml)
        self.assertIn("unleash-scheduler-leader", rbac_yaml)
        self.assertIn("coordination.k8s.io", rbac_yaml)
        self.assertIn("minAvailable: 2", pdb_yaml)
        self.assertIn("minAvailable: 1", pdb_yaml)

    def test_verify_k8s_unleash_checks_nfs_and_hard_kill_persistence(self) -> None:
        text = VERIFY_K8S_SCRIPT.read_text(encoding="utf-8")
        self.assertIn("/var/lib/unleash-persist/current/COMPLETE.json", text)
        self.assertIn("--grace-period=0", text)
        self.assertIn("--force", text)
        self.assertIn("/api/v1/healthz", text)

    def test_hard_kill_between_swaps_never_hydrates_empty(self) -> None:
        unleashd = _find_unleashd_binary()
        if unleashd is None:
            self.skipTest("compiled unleashd binary not available in this environment")

        with tempfile.TemporaryDirectory(prefix="unleash-k8s-persist-", dir="/tmp") as tmp_str:
            tmp = Path(tmp_str)
            persist = tmp / "persist"
            local = tmp / "local"
            persist.mkdir(mode=0o700)

            # 1. Legacy orphan `data.old.*` + truncated `data.next.*` -> recovers `data.old.*`.
            orphan_old = persist / "data.old.39710"
            orphan_next = persist / "data.next.39710"
            orphan_old.mkdir(mode=0o700)
            orphan_next.mkdir(mode=0o700)
            conn = sqlite3.connect(orphan_old / "unleash-authority.db")
            conn.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)")
            conn.execute("INSERT INTO t(v) VALUES ('survived-mv-crash')")
            conn.commit()
            conn.close()
            (orphan_next / "unleash-authority.db").write_bytes(b"corrupted-partial")

            res = subprocess.run(
                [
                    str(unleashd),
                    "--hydrate-only",
                    "--data-root",
                    str(local),
                    "--persist-sync-dir",
                    str(persist),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res.returncode, 0, f"hydrate failed: {res.stderr}")
            check_conn = sqlite3.connect(local / "unleash-authority.db")
            rows = [r[0] for r in check_conn.execute("SELECT v FROM t").fetchall()]
            check_conn.close()
            self.assertEqual(rows, ["survived-mv-crash"])

            # 2. All-corrupt persist artifacts -> MUST fail closed (non-zero), never empty boot!
            corrupt_persist = tmp / "corrupt-persist"
            corrupt_gen = corrupt_persist / "gen-000000000000001-1-000001"
            corrupt_gen.mkdir(parents=True)
            (corrupt_gen / "unleash-authority.db").write_bytes(b"garbage")
            corrupt_local = tmp / "corrupt-local"
            res_bad = subprocess.run(
                [
                    str(unleashd),
                    "--hydrate-only",
                    "--data-root",
                    str(corrupt_local),
                    "--persist-sync-dir",
                    str(corrupt_persist),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(res_bad.returncode, 0, "corrupt persist MUST fail closed")

            # 3. Live unleashd periodic sync + real SIGKILL -> hydrated DB survives intact.
            live_local = tmp / "live-local"
            live_persist = tmp / "live-persist"
            live_backups = live_persist / "backups"
            live_rdv = tmp / "live-rdv"
            live_local.mkdir(mode=0o700)
            live_persist.mkdir(mode=0o700)
            live_backups.mkdir(mode=0o700)
            live_rdv.mkdir(mode=0o700)

            proc = subprocess.Popen(
                [
                    str(unleashd),
                    "--data-root",
                    str(live_local),
                    "--backups-dir",
                    str(live_backups),
                    "--persist-sync-dir",
                    str(live_persist),
                    "--persist-sync-interval-secs",
                    "1",
                    "--rendezvous-dir",
                    str(live_rdv),
                    "--foreground",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
                text=True,
            )
            try:
                marker_path = live_persist / "current" / "COMPLETE.json"
                deadline = time.monotonic() + 15.0
                while time.monotonic() < deadline and not marker_path.is_file():
                    time.sleep(0.2)
                self.assertTrue(
                    marker_path.is_file(),
                    f"periodic snapshot did not produce {marker_path}",
                )
                marker = json.loads(marker_path.read_text(encoding="utf-8"))
                self.assertGreater(marker["db_bytes"], 0)
            finally:
                # Hard SIGKILL (simulates node loss / kubectl delete pod --force --grace-period=0).
                proc.send_signal(signal.SIGKILL)
                proc.wait(timeout=5)
                if proc.stderr is not None:
                    proc.stderr.close()

            recovered_local = tmp / "recovered-local"
            res_rec = subprocess.run(
                [
                    str(unleashd),
                    "--hydrate-only",
                    "--data-root",
                    str(recovered_local),
                    "--persist-sync-dir",
                    str(live_persist),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res_rec.returncode, 0, f"post-SIGKILL hydrate failed: {res_rec.stderr}")
            rec_conn = sqlite3.connect(recovered_local / "unleash-authority.db")
            integrity = rec_conn.execute("PRAGMA integrity_check").fetchall()
            rec_conn.close()
            self.assertEqual(integrity, [("ok",)])


if __name__ == "__main__":
    unittest.main()
