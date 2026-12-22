#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""M287 Security Overview regression tests for Python CI scripts, probes, and E2E harnesses."""
from __future__ import annotations

import importlib.util
import io
import json
import os
import re
import ssl
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[1]


def _load_module(name: str, rel_path: str):
    path = REPO_ROOT / rel_path
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


class TestM287SecurityHardening(unittest.TestCase):
    def test_cve_watch_registry_host_sanitization_blocks_spoofed_urls(self) -> None:
        """M287 (#241, #242): cve_watch registry parsing must check exact hostname via urlparse."""
        cw = _load_module("m287_cve_watch", ".github/scripts/cve_watch.py")

        self.assertEqual(
            cw._parse_registry_host_and_repo("docker.io/library/alpine"),
            ("docker.io", "library/alpine"),
        )
        self.assertEqual(
            cw._parse_registry_host_and_repo("ghcr.io/ovpt-production/unleash"),
            ("ghcr.io", "ovpt-production/unleash"),
        )

        # Spoofed/embedded/traversal refs MUST be rejected fail-closed.
        for bad in (
            "docker.io.evil.com/library/alpine",
            "evil.com/docker.io/alpine",
            "ghcr.io@evil.com/org/repo",
            "docker.io:8443/library/alpine",
            "ghcr.io/ovpt/../secret",
            "https://ghcr.io/org/repo",
            "ghcr.io/org/repo?foo=bar",
            "ghcr.io/",
            "",
        ):
            self.assertIsNone(cw._parse_registry_host_and_repo(bad), f"must reject {bad!r}")

    def test_ollama_request_counter_sanitizes_content_type_header(self) -> None:
        """M287 (#245): sanitize_content_type must strip/reject CRLF response splitting."""
        probe = _load_module("m287_ollama_probe", "qualification/probes/ollama_request_counter.py")

        self.assertEqual(probe.sanitize_content_type("application/json"), "application/json")
        self.assertEqual(
            probe.sanitize_content_type("text/event-stream; charset=utf-8"),
            "text/event-stream; charset=utf-8",
        )
        for bad in (
            "application/json\r\nX-Injected: evil",
            "text/plain\nSet-Cookie: sid=evil",
            "text/plain\rSet-Cookie: sid=evil",
            "",
            None,
            "not a valid mime type",
        ):
            self.assertEqual(
                probe.sanitize_content_type(bad),
                "application/json",
                f"must neutralize {bad!r}",
            )

    def test_run_demo_suite_confines_tmp_keychain_path(self) -> None:
        """M287 (#239, #240): _resolve_confined_tmp_keychain_path rejects traversal and non-tmp paths."""
        demo = _load_module("m287_run_demo_suite", "tools/e2e/run_demo_suite.py")

        with tempfile.TemporaryDirectory(dir="/tmp", prefix="m287-kc-") as td:
            valid_kc = Path(td) / "isolated.keychain-db"
            valid_kc.write_bytes(b"fixture")
            resolved = demo._resolve_confined_tmp_keychain_path(str(valid_kc))
            self.assertEqual(resolved, valid_kc.resolve())

            # Traversal, wrong extension, null byte, outside /tmp must all be rejected.
            for bad in (
                f"{td}/../etc/passwd",
                f"{td}/../../etc/passwd.keychain-db",
                "/etc/passwd.keychain-db",
                f"{td}/not-a-keychain.txt",
                f"{td}/bad\x00.keychain-db",
                "",
            ):
                with self.assertRaises(ValueError, msg=f"must reject {bad!r}"):
                    demo._resolve_confined_tmp_keychain_path(bad)

            # Symlink escaping /tmp must also be rejected.
            escape_link = Path(td) / "escape.keychain-db"
            escape_link.symlink_to("/etc/hosts")
            with self.assertRaises(ValueError):
                demo._resolve_confined_tmp_keychain_path(str(escape_link))

    def test_e2e_scripts_enforce_tls_1_2_minimum_and_no_plaintext_secret_copy(self) -> None:
        """M287 (#232..#238, #246): E2E harnesses enforce TLSv1_2 minimum and avoid copying OIDC secrets."""
        tls_scripts = (
            "tools/e2e/run_deployments_matrix.py",
            "tools/e2e/run_demo_suite.py",
            "tools/e2e/run_redteam_v2_e2e.py",
            "tools/e2e/verify_k8s_unleash.py",
        )
        for rel in tls_scripts:
            text = (REPO_ROOT / rel).read_text(encoding="utf-8")
            self.assertIn(
                "minimum_version = ssl.TLSVersion.TLSv1_2",
                text,
                f"{rel} must enforce TLSv1_2 minimum",
            )

        matrix_text = (REPO_ROOT / "tools/e2e/run_deployments_matrix.py").read_text(encoding="utf-8")
        self.assertNotIn("c4-oidc.secret", matrix_text)

        # Functional test of verify_k8s_unleash.make_strict_ssl_context
        vk = _load_module("m287_verify_k8s", "tools/e2e/verify_k8s_unleash.py")
        with tempfile.TemporaryDirectory() as td:
            # Generate a minimal self-signed CA cert to verify SSLContext minimum_version directly.
            ca_file = Path(td) / "ca.pem"
            import subprocess
            subprocess.run(
                [
                    "openssl",
                    "req",
                    "-x509",
                    "-newkey",
                    "rsa:2048",
                    "-keyout",
                    str(Path(td) / "ca.key"),
                    "-out",
                    str(ca_file),
                    "-days",
                    "1",
                    "-nodes",
                    "-subj",
                    "/CN=m287-test-ca",
                ],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            ctx = vk.make_strict_ssl_context(ca_file)
            self.assertEqual(ctx.minimum_version, ssl.TLSVersion.TLSv1_2)
            self.assertTrue(ctx.check_hostname)
            self.assertEqual(ctx.verify_mode, ssl.CERT_REQUIRED)

    def test_audit_pass4_inventory_never_prints_secret_canaries(self) -> None:
        """M287 (#308): audit_pass4_inventory leak counting never prints raw canary values."""
        p4 = _load_module("m287_audit_pass4", "tools/e2e/audit_pass4_inventory.py")
        canary = "M287_TOP_SECRET_CANARY_987654321"
        has_rx, canary_hits = p4._count_leak_indicators(f"clean text {canary}", [canary])
        self.assertFalse(has_rx)
        self.assertEqual(canary_hits, 1)

        has_rx2, canary_hits2 = p4._count_leak_indicators("clean text without secrets", [canary])
        self.assertFalse(has_rx2)
        self.assertEqual(canary_hits2, 0)

    def test_codeql_config_excludes_tests_only_not_production(self) -> None:
        """M287 Lot C: .github/codeql/codeql-config.yml excludes test paths and keeps prod covered."""
        cfg_path = REPO_ROOT / ".github/codeql/codeql-config.yml"
        self.assertTrue(cfg_path.is_file(), "codeql-config.yml must exist")
        text = cfg_path.read_text(encoding="utf-8")
        for required in ("**/tests/**", "**/tests.rs", "**/*.test.*", "**/*.spec.*", "tools/test_*.py"):
            self.assertIn(required, text)
        for forbidden in ("crates/", "apps/gui-renderer/src", ".github/scripts"):
            self.assertNotIn(f'- "{forbidden}', text)


if __name__ == "__main__":
    unittest.main()
