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
import posixpath
import re
import signal
import sqlite3
import subprocess
import tempfile
import time
import tomllib
import unittest
from pathlib import Path

try:
    import yaml  # type: ignore[import-untyped]
except ImportError:  # pragma: no cover - environnement sans PyYAML
    yaml = None  # type: ignore[assignment]

REPO_ROOT = Path(__file__).resolve().parent.parent
DEPLOYMENT_YAML = REPO_ROOT / "deploy" / "k8s" / "base" / "deployment.yaml"
PROD_HA_DIR = REPO_ROOT / "deploy" / "k8s" / "overlays" / "prod-ha"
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
        # AUD-UNL-003 + M299 B2: no shell mv swap; uses native Rust `unleash runtime init-dirs`
        # (invoking `unleashd --hydrate-only` + recursive S_ISGID 0700 strip) & periodic sync.
        self.assertIn("init-dirs", text)
        self.assertIn("--persist-sync-dir", text)
        self.assertIn("--persist-sync-interval-secs", text)
        self.assertIn("--backups-dir", text)
        self.assertIn("--backup-max-manual-count", text)
        self.assertIn("--backup-max-manual-bytes", text)
        self.assertNotIn("sync_to_persist()", text)
        self.assertNotIn("mv /var/lib/unleash-persist/data", text)
        self.assertNotIn("/bin/sh", text)

        # BUG-M91-01 + M299 B2: native `unleash runtime init-dirs` replaces shell `find ... chmod`
        # and strips S_ISGID to exact 0700 under `/var/lib/unleash/data` in base & Airgap overlays.
        for rel in (
            "deploy/k8s/overlays/homelab-dev-airgap/patches-dev-airgap.yaml",
            "deploy/k8s/overlays/homelab-qa-airgap/patches-qa-airgap.yaml",
        ):
            patch_text = (REPO_ROOT / rel).read_text(encoding="utf-8")
            self.assertIn("init-dirs", patch_text, rel)
            self.assertNotIn("/bin/sh", patch_text, rel)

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

        # Mandat 23 HA-Warm-Recovery + M299 B2 native preStop.sleep hardening.
        self.assertIn("app: unleash", text)
        self.assertIn('ovpt.io/ha-tier: "HA-Warm-Recovery"', text)
        self.assertIn("preStop:", text)
        self.assertIn("seconds: 5", text)
        self.assertIn("terminationGracePeriodSeconds: 60", text)

    def test_prod_ha_overlay_declares_active_web_and_lease_coordinator(self) -> None:
        prod_dir = REPO_ROOT / "deploy" / "k8s" / "overlays" / "prod-ha"
        web_yaml = (prod_dir / "deployment-web-ha.yaml").read_text(encoding="utf-8")
        pdb_yaml = (prod_dir / "pdb.yaml").read_text(encoding="utf-8")
        rbac_yaml = (prod_dir / "rbac-lease.yaml").read_text(encoding="utf-8")
        web_toml = (prod_dir / "unleash-web.toml").read_text(encoding="utf-8")

        self.assertIn("replicas: 3", web_yaml)
        self.assertIn("maxUnavailable: 0", web_yaml)
        self.assertIn("topologySpreadConstraints:", web_yaml)
        self.assertIn("preStop:", web_yaml)
        self.assertIn("runtimeClassName: gvisor", web_yaml)
        self.assertIn("enableServiceLinks: false", web_yaml)
        self.assertIn("ephemeral-storage:", web_yaml)
        self.assertNotIn("/bin/sh", web_yaml)
        self.assertIn("session_signing_key_file", web_toml)
        self.assertIn("session_revocation_file", web_toml)

        self.assertIn("UNLEASH_HA_LEASE_NAME", web_yaml)
        self.assertIn("unleash-scheduler-leader", rbac_yaml)
        self.assertIn("coordination.k8s.io", rbac_yaml)
        self.assertIn("minAvailable: 2", pdb_yaml)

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


def _overlay_docs(overlay: Path) -> list[dict]:
    kustomization = yaml.safe_load((overlay / "kustomization.yaml").read_text(encoding="utf-8"))
    docs: list[dict] = []
    for rel in kustomization.get("resources", []):
        docs.extend(d for d in yaml.safe_load_all((overlay / rel).read_text(encoding="utf-8")) if d)
    return docs


def _cmd(container: dict) -> str:
    return " ".join(container.get("command", []) + container.get("args", []))


def _flag(container: dict, flag: str) -> str | None:
    match = re.search(rf"{re.escape(flag)}[ =](\S+)", _cmd(container))
    return match.group(1) if match else None


def _env(container: dict, name: str) -> str | None:
    return next((e.get("value") for e in container.get("env", []) if e["name"] == name), None)


def _selects(selector: dict, labels: dict) -> bool:
    return bool(selector) and all(labels.get(k) == v for k, v in selector.items())


class ProdHaOverlayTopologyTests(unittest.TestCase):
    def setUp(self) -> None:
        if yaml is None:
            self.skipTest("PyYAML indisponible")
        self.docs = _overlay_docs(PROD_HA_DIR)
        self.pods = [
            (d["metadata"]["name"], d["spec"]["template"])
            for d in self.docs
            if d.get("kind") in {"Deployment", "StatefulSet", "DaemonSet"}
        ]

    def _web_pods(self) -> list[tuple[str, dict, dict]]:
        webs = [
            (name, pod, c)
            for name, pod in self.pods
            for c in pod["spec"]["containers"]
            if re.search(r"\bweb serve\b", _cmd(c))
        ]
        self.assertTrue(webs, "prod-ha ne lance aucun « unleash web serve »")
        return webs

    # C1 (RC-A) : la façade Web joint un unleashd du même Pod par un volume partagé.
    def test_prod_ha_web_has_daemon_ipc_path(self) -> None:
        for name, pod, web in self._web_pods():
            sock = _flag(web, "--socket") or _env(web, "UNLEASH_SOCKET_PATH")
            self.assertTrue(sock, f"{name}/{web['name']} : ni --socket ni UNLEASH_SOCKET_PATH")
            rdv = posixpath.dirname(sock)
            daemons = [
                c
                for c in pod["spec"]["containers"]
                if "unleashd" in _cmd(c) and _flag(c, "--rendezvous-dir") == rdv
            ]
            self.assertTrue(
                daemons, f"{name} : aucun unleashd --rendezvous-dir {rdv} dans le même Pod"
            )
            web_mounts = {(m["name"], m["mountPath"]) for m in web.get("volumeMounts", [])}
            shared = web_mounts & {
                (m["name"], m["mountPath"]) for m in daemons[0].get("volumeMounts", [])
            }
            self.assertTrue(
                any(rdv == mp or rdv.startswith(mp.rstrip("/") + "/") for _, mp in shared),
                f"{name}/{web['name']} : {rdv} n'est pas sur un volume partagé avec unleashd",
            )
        for d in self.docs:
            # Garde : réparer l'IPC en retirant le bail démarrerait N écrivains SQLite indépendants.
            if d["kind"] == "Deployment" and d["spec"].get("replicas", 1) > 1:
                for c in d["spec"]["template"]["spec"]["containers"]:
                    if "unleashd" in _cmd(c):
                        self.assertEqual(
                            _env(c, "UNLEASH_HA_MODE"),
                            "active_lease",
                            f"{d['metadata']['name']} : unleashd répliqué sans bail refusé au démarrage",
                        )
            if d["kind"] in {"Service", "PodDisruptionBudget"}:
                sel = d["spec"]["selector"]
                sel = sel.get("matchLabels", sel) if d["kind"] == "PodDisruptionBudget" else sel
                self.assertTrue(
                    any(_selects(sel, pod["metadata"]["labels"]) for _, pod in self.pods),
                    f"{d['kind']}/{d['metadata']['name']} ne sélectionne aucun Pod de l'overlay",
                )

    # C2 (RC-B) : chaque PVC référencé est déclaré par l'overlay.
    def test_prod_ha_overlay_declares_every_claim(self) -> None:
        declared = {
            d["metadata"]["name"] for d in self.docs if d["kind"] == "PersistentVolumeClaim"
        }
        for name, pod in self.pods:
            for vol in pod["spec"].get("volumes", []):
                claim = vol.get("persistentVolumeClaim", {}).get("claimName")
                if claim:
                    self.assertIn(
                        claim, declared, f"{name} : PVC {claim} non déclaré dans prod-ha"
                    )

    # C3 (RC-B) : seul Traefik joint TCP 7432 sur les Pods Web.
    def test_prod_ha_web_ingress_is_fenced_to_traefik(self) -> None:
        labels = self._web_pods()[0][1]["metadata"]["labels"]

        def fenced(d: dict) -> bool:
            return (
                d["kind"] == "NetworkPolicy"
                and _selects(d["spec"]["podSelector"].get("matchLabels", {}), labels)
                and "Ingress" in d["spec"]["policyTypes"]
                and all(
                    p["port"] == 7432
                    and all(
                        f.get("namespaceSelector", {})
                        .get("matchLabels", {})
                        .get("kubernetes.io/metadata.name")
                        == "traefik"
                        for f in rule.get("from", [{}])
                    )
                    for rule in d["spec"].get("ingress", [])
                    for p in rule.get("ports", [{"port": None}])
                )
            )

        self.assertTrue(
            any(fenced(d) for d in self.docs),
            "aucune NetworkPolicy ne réserve TCP 7432 à Traefik",
        )

    # C4 (RC-B) : IngressRoute TLS vers le Service Web et Certificate du même hôte.
    def test_prod_ha_web_is_routed_with_tls(self) -> None:
        cfg = tomllib.loads((PROD_HA_DIR / "unleash-web.toml").read_text(encoding="utf-8"))
        host = cfg["web"]["public_origin"].removeprefix("https://")
        labels = self._web_pods()[0][1]["metadata"]["labels"]
        services = {
            d["metadata"]["name"]
            for d in self.docs
            if d["kind"] == "Service" and _selects(d["spec"]["selector"], labels)
        }
        routes = [
            d
            for d in self.docs
            if d["kind"] == "IngressRoute"
            and any(
                f"Host(`{host}`)" in r["match"] and {s["name"] for s in r["services"]} & services
                for r in d["spec"]["routes"]
            )
        ]
        self.assertTrue(
            routes, f"aucune IngressRoute Host(`{host}`) vers {services or 'un Service Web'}"
        )
        tls = {r["spec"]["tls"]["secretName"] for r in routes}
        self.assertTrue(
            any(
                d["kind"] == "Certificate"
                and host in d["spec"]["dnsNames"]
                and d["spec"]["secretName"] in tls
                for d in self.docs
            ),
            f"aucun Certificate {host} lié au secret TLS de l'IngressRoute",
        )

    def test_prod_ha_doc_matches_colocated_topology(self) -> None:
        doc = (REPO_ROOT / "docs" / "deployment-ha.md").read_text(encoding="utf-8")
        self.assertNotIn("sépare les\ndéploiements Web et daemon", doc)
        self.assertNotIn("vérifie deux réplicas réels", doc)


if __name__ == "__main__":
    unittest.main()
