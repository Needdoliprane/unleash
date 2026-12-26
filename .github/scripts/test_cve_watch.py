#!/usr/bin/env python3
"""Unit tests for canonical cve_watch.py (Python 3 stdlib only, identical across all 7 repos)."""
from __future__ import annotations

import datetime as dt
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cve_watch as cw  # noqa: E402


class TestSemverAndTags(unittest.TestCase):
    def test_next_tag_computes_calver_from_calver_and_legacy_semver(self) -> None:
        today = dt.date(2026, 12, 20)
        self.assertEqual(
            cw.compute_next_tag(["v1.0.0", "v1.0.2", "v1.0.1", "v0.9.9"], today_utc=today),
            "v26.12.20.0",
        )
        self.assertEqual(
            cw.compute_next_tag(["v26.12.19.2", "v26.12.20.0", "v26.12.20.1"], today_utc=today),
            "v26.12.20.2",
        )
        self.assertEqual(
            cw.compute_next_tag(["v26.12.19.0", "v26.12.19.1"], today_utc=today),
            "v26.12.20.0",
        )

    def test_next_tag_ignores_non_matching_and_returns_no_base_tag(self) -> None:
        today = dt.date(2026, 12, 20)
        self.assertEqual(cw.compute_next_tag([], today_utc=today), "NO_BASE_TAG")
        self.assertEqual(
            cw.compute_next_tag(["V0.0.1", "1.0.0", "v1.0.0-rc1", "v26.12.20.0-rc.0", "release-1"], today_utc=today),
            "NO_BASE_TAG",
        )

    def test_is_safe_remediation_path_rejects_build_artifacts(self) -> None:
        self.assertTrue(cw.is_safe_remediation_path("backend/Cargo.lock"))
        self.assertTrue(cw.is_safe_remediation_path(".github/cve-base-refresh.txt"))
        self.assertTrue(cw.is_safe_remediation_path("infra/hector/backend.Dockerfile"))
        self.assertFalse(cw.is_safe_remediation_path("backend/target/debug/libfoo.rlib"))
        self.assertFalse(cw.is_safe_remediation_path("web/node_modules/pkg/index.js"))
        self.assertFalse(cw.is_safe_remediation_path("web/dist/app.js"))
        self.assertFalse(cw.is_safe_remediation_path(".venv/bin/python"))
        self.assertFalse(cw.is_safe_remediation_path("../outside.txt"))
        self.assertFalse(cw.is_safe_remediation_path("/etc/passwd"))

    def test_semver_compatibility_rules(self) -> None:
        self.assertTrue(cw.is_semver_compatible("1.2.3", "1.2.4", "rust"))
        self.assertTrue(cw.is_semver_compatible("1.2.3", "1.9.0", "rust"))
        self.assertFalse(cw.is_semver_compatible("1.2.3", "2.0.0", "rust"))
        # 0.x minor bump is breaking
        self.assertTrue(cw.is_semver_compatible("0.14.2", "0.14.5", "rust"))
        self.assertFalse(cw.is_semver_compatible("0.14.2", "0.15.0", "rust"))
        self.assertFalse(cw.is_semver_compatible("0.0.3", "0.0.4", "rust"))
        # OS packages remain compatible within distro release
        self.assertTrue(cw.is_semver_compatible("3.0.11-1~deb12u2", "3.0.13-1~deb12u1", "os"))
        self.assertTrue(cw.is_semver_compatible("1:4.13.1-1", "1:4.17.5-0+deb13u1", "os"))

    def test_choose_fixed_version_prefers_minimal_compatible(self) -> None:
        ver, is_major = cw.choose_fixed_version("1.2.0", ["2.0.0", "1.2.5", "1.3.0"], "npm")
        self.assertEqual((ver, is_major), ("1.2.5", False))
        ver, is_major = cw.choose_fixed_version("1.2.0", ["2.1.0", "3.0.0"], "npm")
        self.assertEqual((ver, is_major), ("2.1.0", True))

    def test_calendar_requires_a_real_base_day(self) -> None:
        today = dt.date(2026, 12, 23)
        for tag in ("v26.02.29.4", "v26.04.31.0", "v00.02.30.0"):
            with self.subTest(tag=tag):
                self.assertEqual(cw.compute_next_tag([tag], today_utc=today), "NO_BASE_TAG")
                self.assertIsNone(cw.select_best_tag([tag], ["v"]))
        self.assertEqual(cw.compute_next_tag(["v24.02.29.7"], today_utc=dt.date(2024, 2, 29)), "v24.02.29.8")
        self.assertEqual(cw.compute_next_tag(["v26.02.29.4", "v1.0.2"], today_utc=today), "v26.12.23.0")

    def test_next_refresh_epoch(self) -> None:
        fixed_now = dt.datetime(2026, 12, 17, 12, 0, tzinfo=dt.timezone.utc)
        self.assertEqual(cw.next_refresh_epoch("epoch=2026121700\n", now=fixed_now), "2026121701")
        self.assertEqual(cw.next_refresh_epoch("epoch=2026121705\n", now=fixed_now), "2026121706")
        self.assertEqual(cw.next_refresh_epoch("epoch=2026121699\n", now=fixed_now), "2026121701")


class TestParsersAndClassification(unittest.TestCase):
    def test_trivy_image_parser(self) -> None:
        fixture = {
            "Results": [
                {
                    "Target": "debian:trixie-slim",
                    "Class": "os-pkgs",
                    "Type": "debian",
                    "Vulnerabilities": [
                        {
                            "VulnerabilityID": "CVE-2026-0001",
                            "PkgName": "openssl",
                            "InstalledVersion": "3.5.9-1",
                            "FixedVersion": "3.5.10-1~deb13u1",
                            "Severity": "CRITICAL",
                            "Title": "OpenSSL vuln",
                            "PrimaryURL": "https://avd.aquasec.com/nvd/cve-2026-0001",
                        },
                        {
                            "VulnerabilityID": "CVE-2026-0002",
                            "PkgName": "glibc",
                            "InstalledVersion": "2.41-1",
                            "Severity": "HIGH",
                        },
                        {
                            "VulnerabilityID": "CVE-2026-0003",
                            "PkgName": "zlib",
                            "InstalledVersion": "1.3.0",
                            "FixedVersion": "1.3.1",
                            "Severity": "MEDIUM",
                        },
                    ],
                },
                {
                    "Target": "usr/local/bin/app",
                    "Class": "lang-pkgs",
                    "Type": "gobinary",
                    "Vulnerabilities": [
                        {
                            "VulnerabilityID": "CVE-2026-0004",
                            "PkgName": "golang.org/x/net",
                            "InstalledVersion": "0.30.0",
                            "FixedVersion": "0.31.0",
                            "Severity": "HIGH",
                        }
                    ],
                },
            ]
        }
        parsed = cw.deduplicate_findings(cw.parse_trivy_json(fixture, "app-img", "trivy-image"))
        by_id = {f.vuln_id: f for f in parsed}
        self.assertEqual(by_id["CVE-2026-0001"].category, "fixable_critical")
        self.assertEqual(by_id["CVE-2026-0002"].category, "unfixable_high")
        self.assertEqual(by_id["CVE-2026-0003"].category, "medium_low")
        self.assertEqual(by_id["CVE-2026-0004"].category, "manual_major")

    def test_docker_scout_sarif_parser(self) -> None:
        fixture = {
            "runs": [
                {
                    "tool": {
                        "driver": {
                            "rules": [
                                {
                                    "id": "CVE-2026-1000",
                                    "shortDescription": {"text": "Scout issue"},
                                    "helpUri": "https://scout.docker.com/v/CVE-2026-1000",
                                    "properties": {
                                        "cvssV3_severity": "CRITICAL",
                                        "purl": "pkg:deb/debian/openssl@3.5.9-1?os_name=debian",
                                        "fixed_version": "3.5.10-1~deb13u1",
                                    },
                                }
                            ]
                        }
                    },
                    "results": [{"ruleId": "CVE-2026-1000", "message": {"text": "Vulnerable"}}],
                }
            ]
        }
        parsed = cw.deduplicate_findings(cw.parse_scout_sarif(fixture, "app-img"))
        self.assertEqual(len(parsed), 1)
        self.assertEqual(parsed[0].package, "openssl")
        self.assertEqual(parsed[0].ecosystem, "os")
        self.assertEqual(parsed[0].category, "fixable_critical")

    def test_cargo_deny_and_audit_and_ignores(self) -> None:
        ndjson = json.dumps({
            "type": "diagnostic",
            "fields": {
                "code": "A001",
                "severity": "error",
                "advisory": {
                    "id": "RUSTSEC-2026-0010",
                    "package": "ring",
                    "title": "Minor fix in ring",
                    "versions": {"patched": [">=0.17.12"]},
                },
                "graphs": [{"Krate": {"name": "ring", "version": "0.17.10"}}],
            },
        })
        audit_json = {
            "vulnerabilities": {
                "list": [
                    {
                        "advisory": {"id": "RUSTSEC-2026-0010", "package": "ring", "title": "Minor fix in ring", "cvss": "7.8"},
                        "package": {"name": "ring", "version": "0.17.10"},
                        "versions": {"patched": [">=0.17.12"]},
                    },
                    {
                        "advisory": {"id": "RUSTSEC-2026-0099", "package": "hyper", "title": "Major fix", "cvss": "9.1"},
                        "package": {"name": "hyper", "version": "0.14.28"},
                        "versions": {"patched": [">=1.0.0"]},
                    },
                ]
            }
        }
        merged = cw.deduplicate_findings(
            cw.parse_cargo_deny_ndjson(ndjson, "Cargo.lock") + cw.parse_cargo_audit_json(audit_json, "Cargo.lock")
        )
        by_id = {f.vuln_id: f for f in merged}
        self.assertEqual(by_id["RUSTSEC-2026-0010"].scanner, "cargo-deny+cargo-audit")
        self.assertEqual(by_id["RUSTSEC-2026-0010"].category, "fixable_high")
        self.assertEqual(by_id["RUSTSEC-2026-0099"].category, "manual_major")

        with tempfile.TemporaryDirectory() as td:
            deny = Path(td) / "deny.toml"
            deny.write_text('[advisories]\nignore = [\n  "RUSTSEC-2026-0099", # reviewed\n]\n')
            self.assertEqual(cw.parse_deny_toml_ignores(deny), {"RUSTSEC-2026-0099"})

    def test_npm_and_pnpm_audit_parsers(self) -> None:
        npm_fixture = {
            "vulnerabilities": {
                "lodash": {
                    "severity": "high",
                    "range": "<4.17.22",
                    "fixAvailable": {"name": "lodash", "version": "4.17.22", "isSemVerMajor": False},
                    "via": [{"name": "lodash", "severity": "high", "title": "Proto pollution", "url": "https://github.com/advisories/GHSA-1111"}],
                },
                "vite": {
                    "severity": "critical",
                    "range": "5.0.0",
                    "fixAvailable": {"name": "vite", "version": "6.0.0", "isSemVerMajor": True},
                    "via": [{"name": "vite", "severity": "critical", "title": "FS bypass", "url": "https://github.com/advisories/GHSA-2222"}],
                },
                "transitive": {
                    "severity": "high",
                    "range": "<5.0.0",
                    "fixAvailable": True,
                    "via": [{"name": "transitive", "severity": "high", "title": "Transitive", "url": "https://github.com/advisories/GHSA-4444"}],
                },
            }
        }
        npm_res = {f.vuln_id: f for f in cw.deduplicate_findings(cw.parse_npm_audit_json(npm_fixture, "package-lock.json"))}
        self.assertEqual(npm_res["GHSA-1111"].category, "fixable_high")
        self.assertEqual(npm_res["GHSA-2222"].category, "manual_major")
        self.assertEqual(npm_res["GHSA-4444"].category, "fixable_high")

        pnpm_fixture = {
            "advisories": {
                "123": {
                    "module_name": "cross-spawn",
                    "github_advisory_id": "GHSA-3333",
                    "cves": ["CVE-2024-21538"],
                    "severity": "high",
                    "title": "ReDoS",
                    "patched_versions": ">=7.0.5",
                    "findings": [{"version": "7.0.3"}],
                }
            }
        }
        pnpm_res = cw.deduplicate_findings(cw.parse_pnpm_audit_json(pnpm_fixture, "apps/web/pnpm-lock.yaml"))
        self.assertEqual(len(pnpm_res), 1)
        self.assertEqual(pnpm_res[0].category, "fixable_high")

    def test_pip_audit_parser_and_hashed_flag(self) -> None:
        fixture = {
            "dependencies": [
                {
                    "name": "cryptography",
                    "version": "44.0.0",
                    "vulns": [{"id": "PYSEC-2026-1", "fix_versions": ["44.0.2"], "aliases": ["CVE-2026-7777"]}],
                }
            ]
        }
        plain = cw.deduplicate_findings(cw.parse_pip_audit_json(fixture, "ia/requirements-qa.txt", hashed=False))
        self.assertEqual(plain[0].category, "fixable_high")
        hashed = cw.deduplicate_findings(cw.parse_pip_audit_json(fixture, "req.txt", hashed=True))
        self.assertEqual(hashed[0].category, "manual_major")

    def test_binary_finding_and_sarif_export(self) -> None:
        f_high = cw.Finding(
            vuln_id="BIN-DRIFT-COSIGN",
            scanner="pinned-binaries",
            ecosystem="binary",
            target=".github/scripts/cve_watch.py",
            package="cosign",
            installed_version="2.0.0",
            fixed_version="3.1.7",
            severity="HIGH",
        )
        f_med = cw.Finding(
            vuln_id="BIN-DRIFT-TRIVY",
            scanner="pinned-binaries",
            ecosystem="binary",
            target=".github/scripts/cve_watch.py",
            package="trivy",
            installed_version="0.76.0",
            fixed_version="0.77.0",
            severity="MEDIUM",
        )
        res = cw.deduplicate_findings([f_high, f_med])
        self.assertEqual([r.category for r in res], ["manual_binary", "manual_binary"])

        sarif_default = cw.build_sarif(res)
        self.assertEqual(sarif_default["version"], "2.1.0")
        default_results = sarif_default["runs"][0]["results"]
        default_rules = {r["id"]: r for r in sarif_default["runs"][0]["tool"]["driver"]["rules"]}
        self.assertEqual(len(default_results), 1)
        self.assertEqual(default_results[0]["ruleId"], "BIN-DRIFT-COSIGN")
        self.assertEqual(default_results[0]["level"], "error")
        self.assertEqual(default_rules["BIN-DRIFT-COSIGN"]["properties"]["security-severity"], "7.5")

        sarif_all = cw.build_sarif(res, actionable_only=False)
        all_results = sarif_all["runs"][0]["results"]
        all_rules = {r["id"]: r for r in sarif_all["runs"][0]["tool"]["driver"]["rules"]}
        self.assertEqual(len(all_results), 2)
        self.assertEqual({r["ruleId"] for r in all_results}, {"BIN-DRIFT-COSIGN", "BIN-DRIFT-TRIVY"})
        self.assertEqual(all_rules["BIN-DRIFT-TRIVY"]["properties"]["security-severity"], "5.0")

    def test_build_sarif_filters_unfixed_and_medium_low_prevents_severity_bleed_and_deduplicates(self) -> None:
        # 1. Unfixable CRITICAL + unfixed MEDIUM must produce an empty valid SARIF 2.1.0.
        noise_only = cw.deduplicate_findings([
            cw.Finding("CVE-2026-151128", "docker-scout", "os", "unleash", "perl-base", ">0", "", "CRITICAL"),
            cw.Finding("CVE-2026-151128", "trivy-image", "os", "unleash", "perl-base", "5.40.1-6+deb13u1", "", "MEDIUM"),
            cw.Finding("CVE-2026-140014", "trivy-fs", "rust", "Cargo.lock", "cookie", "0.16.2", "0.18.3", "MEDIUM"),
        ])
        empty_sarif = cw.build_sarif(noise_only)
        self.assertEqual(empty_sarif["version"], "2.1.0")
        self.assertEqual(empty_sarif["runs"][0]["tool"]["driver"]["rules"], [])
        self.assertEqual(empty_sarif["runs"][0]["results"], [])
        # When actionable_only=False, same CVE with CRITICAL + MEDIUM must still split rules (zero bleed).
        all_noise_sarif = cw.build_sarif(noise_only, actionable_only=False)
        noise_rules = {r["id"]: r for r in all_noise_sarif["runs"][0]["tool"]["driver"]["rules"]}
        self.assertEqual(
            set(noise_rules.keys()),
            {"CVE-2026-151128-critical", "CVE-2026-151128-medium", "CVE-2026-140014"},
        )
        self.assertEqual(noise_rules["CVE-2026-151128-critical"]["properties"]["security-severity"], "9.0")
        self.assertEqual(noise_rules["CVE-2026-151128-medium"]["properties"]["security-severity"], "5.0")
        # Exhaustive counts remain intact for cve-report.json / cve-summary.md.
        self.assertEqual(
            cw.count_by_category(noise_only),
            {
                "fixable_critical": 0,
                "fixable_high": 0,
                "unfixable_critical": 1,
                "unfixable_high": 0,
                "manual_major": 0,
                "manual_binary": 0,
                "medium_low": 2,
            },
        )

        # 2, 3, 4, 5. Actionable findings, zero severity bleed across CRITICAL/HIGH for same CVE,
        # multi-image deduplication on .github/cve-watch.json, and exhaustive count preservation.
        mixed = [
            # Unfixed / medium noise that must stay out of SARIF but remain in count_by_category
            cw.Finding("CVE-2026-151129", "docker-scout", "os", "img-a", "perl-base", ">0", "", "CRITICAL"),
            cw.Finding("CVE-2026-99901", "trivy-image", "os", "img-a", "zlib", "1.3.0", "", "HIGH"),
            cw.Finding("CVE-2026-99902", "trivy-image", "os", "img-a", "curl", "8.0.0", "8.1.0", "MEDIUM"),
            # Fixable CRITICAL (unclassified input -> classify_finding called automatically)
            cw.Finding("CVE-2026-20001", "trivy-image", "os", "img-a", "openssl", "3.5.0", "3.5.1", "CRITICAL"),
            # Same CVE seen as CRITICAL and HIGH with fixed versions -> distinct -critical / -high rules
            cw.Finding("CVE-2026-30001", "docker-scout", "os", "img-a", "libssl", "3.0.0", "3.0.2", "CRITICAL"),
            cw.Finding("CVE-2026-30001", "trivy-image", "os", "img-b", "libssl", "3.0.0", "3.0.2", "HIGH"),
            # Same manual_major finding across 3 distinct images -> deduplicated to 1 SARIF result
            cw.Finding("CVE-2026-40001", "cargo-audit", "rust", "dam-scan", "libsqlite3-sys", "0.30.1", "0.39.0", "HIGH"),
            cw.Finding("CVE-2026-40001", "cargo-audit", "rust", "dam-api", "libsqlite3-sys", "0.30.1", "0.39.0", "HIGH"),
            cw.Finding("CVE-2026-40001", "trivy-image", "rust", "dam-worker", "libsqlite3-sys", "0.30.1", "0.39.0", "HIGH"),
        ]
        # Verify build_sarif classifies findings when category is empty
        sarif = cw.build_sarif(mixed)
        rules_by_id = {r["id"]: r for r in sarif["runs"][0]["tool"]["driver"]["rules"]}
        results = sarif["runs"][0]["results"]
        results_by_rule = {r["ruleId"]: r for r in results}

        self.assertEqual(len(results), 4)
        self.assertEqual(
            set(rules_by_id.keys()),
            {"CVE-2026-20001", "CVE-2026-30001-critical", "CVE-2026-30001-high", "CVE-2026-40001"},
        )
        self.assertEqual(rules_by_id["CVE-2026-20001"]["properties"]["security-severity"], "9.0")
        self.assertEqual(rules_by_id["CVE-2026-30001-critical"]["properties"]["security-severity"], "9.0")
        self.assertEqual(rules_by_id["CVE-2026-30001-high"]["properties"]["security-severity"], "7.5")
        self.assertEqual(rules_by_id["CVE-2026-40001"]["properties"]["security-severity"], "7.5")

        # Deduplicated multi-image result aggregates all 3 sorted targets and scanners
        dedup_res = results_by_rule["CVE-2026-40001"]
        self.assertEqual(
            dedup_res["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            ".github/cve-watch.json",
        )
        self.assertEqual(
            dedup_res["message"]["text"],
            "[HIGH] libsqlite3-sys 0.30.1 -> 0.39.0 (manual_major, targets: dam-api, dam-scan, dam-worker, via cargo-audit+trivy-image)",
        )

        # Exhaustive category counts remain unchanged
        self.assertEqual(
            cw.count_by_category(mixed),
            {
                "fixable_critical": 2,
                "fixable_high": 1,
                "unfixable_critical": 1,
                "unfixable_high": 1,
                "manual_major": 3,
                "manual_binary": 0,
                "medium_low": 1,
            },
        )

    def test_check_pinned_binaries_respects_major_version_constraint(self) -> None:
        releases_payload = [
            {"tag_name": "v13.0.0-alpha.0", "prerelease": True, "draft": False},
            {"tag_name": "v12.30.1", "prerelease": False, "draft": False},
            {"tag_name": "v11.29.1", "prerelease": False, "draft": False},
            {"tag_name": "v10.34.10", "prerelease": False, "draft": False},
            {"tag_name": "v10.34.9", "prerelease": False, "draft": False},
        ]

        def fake_http(url: str, headers=None, data=None, timeout: int = 20):
            if "/releases/latest" in url:
                return 200, {"tag_name": "v12.30.1"}, {}
            return 200, releases_payload, {}

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            script = root / ".github/scripts/cve_watch.py"
            script.parent.mkdir(parents=True)
            script.write_text('version = "10.34.10"\n')

            with mock.patch.object(cw, "http_json", side_effect=fake_http):
                findings_ok, checks_ok = cw.check_pinned_binaries(
                    [{
                        "name": "pnpm",
                        "version": "10.34.10",
                        "file": ".github/scripts/cve_watch.py",
                        "source_repo": "pnpm/pnpm",
                        "major_version": 10,
                    }],
                    root,
                    None,
                )
            self.assertEqual(findings_ok, [])
            self.assertEqual(checks_ok[0]["latest"], "v10.34.10")
            self.assertEqual(checks_ok[0]["status"], "up-to-date")

            script.write_text('version = "10.34.9"\n')
            with mock.patch.object(cw, "http_json", side_effect=fake_http):
                findings_patch, checks_patch = cw.check_pinned_binaries(
                    [{
                        "name": "pnpm",
                        "version": "10.34.9",
                        "file": ".github/scripts/cve_watch.py",
                        "source_repo": "pnpm/pnpm",
                        "major_version": 10,
                    }],
                    root,
                    None,
                )
            self.assertEqual(len(findings_patch), 1)
            self.assertEqual(findings_patch[0].fixed_version, "v10.34.10")
            self.assertEqual(findings_patch[0].severity, "MEDIUM")
            self.assertEqual(checks_patch[0]["status"], "outdated")

            # Combination of tag_prefix + major_version=0 selects highest 0.x release matching prefix
            script.write_text('version = "0.23.0"\n')
            prefixed_releases = [
                {"tag_name": "tool/v1.0.0", "prerelease": False, "draft": False},
                {"tag_name": "tool/v0.23.0", "prerelease": False, "draft": False},
                {"tag_name": "tool/v0.22.1", "prerelease": False, "draft": False},
            ]
            with mock.patch.object(cw, "http_json", return_value=(200, prefixed_releases, {})):
                findings_pref, checks_pref = cw.check_pinned_binaries(
                    [{
                        "name": "cargo-audit",
                        "version": "0.23.0",
                        "file": ".github/scripts/cve_watch.py",
                        "source_repo": "rustsec/rustsec",
                        "tag_prefix": "tool/",
                        "major_version": 0,
                    }],
                    root,
                    None,
                )
            self.assertEqual(findings_pref, [])
            self.assertEqual(checks_pref[0]["latest"], "v0.23.0")
            self.assertEqual(checks_pref[0]["status"], "up-to-date")


class TestDockerfileAndGitHelpers(unittest.TestCase):
    def test_parse_final_base_image_and_refresh(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            df = Path(td) / "Dockerfile"
            old_sha = "sha256:" + "a" * 64
            new_sha = "sha256:" + "b" * 64
            df.write_text(
                f"FROM rust:1.94-trixie@{old_sha} AS builder\n"
                f"FROM debian:trixie-slim@{old_sha} AS runtime\n"
                "ARG CVE_BASE_REFRESH=0\n"
                "RUN apt-get update && apt-get upgrade -y\n"
                "FROM runtime AS final\n"
            )
            self.assertEqual(cw.parse_final_base_image(df, "final"), f"debian:trixie-slim@{old_sha}")
            changes = cw.refresh_dockerfile_base_digests(df, digest_resolver=lambda ref: new_sha)
            self.assertEqual(len(changes), 2)
            self.assertTrue(cw.bump_dockerfile_refresh_arg(df, "2026121701"))
            content = df.read_text()
            self.assertIn(f"debian:trixie-slim@{new_sha}", content)
            self.assertIn("ARG CVE_BASE_REFRESH=2026121701", content)

    def test_python_requirement_bump_skips_hashed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            plain = Path(td) / "req.txt"
            plain.write_text("cryptography==44.0.0\nidna==3.10\n")
            self.assertTrue(cw.bump_python_requirement_line(plain, "cryptography", "44.0.2"))
            self.assertIn("cryptography==44.0.2", plain.read_text())

            hashed = Path(td) / "req-hash.txt"
            hashed.write_text("cryptography==44.0.0 --hash=sha256:deadbeef\n")
            self.assertFalse(cw.bump_python_requirement_line(hashed, "cryptography", "44.0.2"))

    def test_diff_idempotence(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            subprocess.run(["git", "init", "-q", "-b", "main"], cwd=repo, check=True)
            subprocess.run(["git", "config", "core.hooksPath", "/dev/null"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.email", "t@example.com"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.name", "Test"], cwd=repo, check=True)
            (repo / "f.txt").write_text("v1\n")
            subprocess.run(["git", "add", "."], cwd=repo, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "chore(test): init fixture"], cwd=repo, check=True)
            subprocess.run(["git", "checkout", "-q", "-b", "sec/cve-watch"], cwd=repo, check=True)
            (repo / "f.txt").write_text("v2\n")
            subprocess.run(["git", "commit", "-q", "-am", "fix(security): apply fixture update"], cwd=repo, check=True)
            subprocess.run(["git", "checkout", "-q", "main"], cwd=repo, check=True)
            subprocess.run(["git", "checkout", "-q", "-b", "candidate"], cwd=repo, check=True)
            (repo / "f.txt").write_text("v2\n")
            subprocess.run(["git", "commit", "-q", "-am", "fix(security): same fixture update"], cwd=repo, check=True)
            self.assertTrue(cw.is_diff_identical_to_branch(repo, "HEAD", "sec/cve-watch"))
            (repo / "f.txt").write_text("v3\n")
            subprocess.run(["git", "commit", "-q", "-am", "fix(security): different fixture update"], cwd=repo, check=True)
            self.assertFalse(cw.is_diff_identical_to_branch(repo, "HEAD", "sec/cve-watch"))

    def test_select_best_tag_skips_attestations(self) -> None:
        tags = ["sha256-abc.att", "sha256-abc.sig", "dev-12345678", "main-87654321", "v1.0.1", "v1.0.2"]
        self.assertEqual(cw.select_best_tag(tags, ["main-", "v"]), "main-87654321")
        self.assertEqual(cw.select_best_tag(tags, ["v", "main-"]), "v1.0.2")
        calver_tags = ["v1.0.2", "v26.12.20.0", "v26.12.20.1", "v26.12.21.0"]
        self.assertEqual(cw.select_best_tag(calver_tags, ["v"]), "v26.12.21.0")

    def test_cld_065_pinned_tools_have_binary_sha256_and_reject_tampered_cache(self) -> None:
        for name, spec in cw.PINNED_TOOLS.items():
            self.assertRegex(spec["sha256"], r"^[0-9a-f]{64}$", name)
            self.assertRegex(spec["binary_sha256"], r"^[0-9a-f]{64}$", name)
        with tempfile.TemporaryDirectory() as td:
            tools_dir = Path(td)
            bin_dir = tools_dir / "bin"
            bin_dir.mkdir(parents=True)
            tampered = bin_dir / "pnpm"
            tampered.write_bytes(b"#!/bin/sh\necho poisoned\n")
            tampered.chmod(0o755)
            # Forged matching archive stamp must NOT bypass binary hash verification.
            (bin_dir / ".pnpm.sha256").write_text(cw.PINNED_TOOLS["pnpm"]["sha256"] + "\n")
            called = {"dl": 0}
            orig_run = cw.run_cmd

            def fake_run(cmd, **_kwargs):
                called["dl"] += 1
                return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="offline test")

            cw.run_cmd = fake_run  # type: ignore[assignment]
            try:
                with self.assertRaises(RuntimeError):
                    cw.ensure_pinned_tool("pnpm", tools_dir)
                self.assertEqual(called["dl"], 1, "tampered cached binary must trigger fail-closed re-download")
            finally:
                cw.run_cmd = orig_run  # type: ignore[assignment]

    def test_validate_catches_bad_workflow_and_accepts_good_repo(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / ".github/workflows").mkdir(parents=True)
            (root / "Dockerfile").write_text("FROM scratch\n")
            (root / ".github/cve-base-refresh.txt").write_text("epoch=2026121700\n")
            (root / ".github/cve-watch.json").write_text(json.dumps({
                "target_branch": "main",
                "images": [{"name": "x", "dockerfile": "Dockerfile", "context": "."}],
                "rust": [], "node": [], "python": [], "pinned_binaries": [],
            }))
            good_wf = (
                "name: test\n"
                "on: workflow_dispatch\n"
                "permissions:\n"
                "  actions: read\n"
                "  contents: read\n"
                "concurrency: {group: g, cancel-in-progress: false}\n"
                "jobs:\n"
                "  j:\n"
                f"    runs-on: {cw.EXPECTED_RUNS_ON}\n"
                "    timeout-minutes: 10\n"
                "    if: github.event.pull_request.head.repo.full_name == github.repository\n"
                "    steps:\n"
                "      - uses: actions/checkout@" + "a" * 40 + "\n"
            )
            (root / ".github/workflows/cve-watch.yml").write_text(good_wf)
            (root / ".github/workflows/cve-auto-tag.yml").write_text(good_wf)
            self.assertEqual(cw.validate_repo(root), [])

            # The shared CI_RUNS_ON pool must never route privileged CVE jobs (CLD-066);
            # only the isolated CI_RELEASE_RUNS_ON pool (or fallback ubuntu-24.04) is accepted.
            override = "${{ vars.CI_RUNS_ON && !github.event.pull_request.head.repo.fork && fromJSON(vars.CI_RUNS_ON) || 'ubuntu-24.04' }}"
            (root / ".github/workflows/cve-watch.yml").write_text(good_wf.replace(cw.EXPECTED_RUNS_ON, override))
            self.assertTrue(any("invalid runs-on" in e for e in cw.validate_repo(root)))

            bad_wf = (
                good_wf.replace(cw.EXPECTED_RUNS_ON, "self-hosted")
                .replace("@" + "a" * 40, "@v4")
                .replace("  actions: read\n", "")
                + "      - run: |\n          git add -A\n          gh pr list\n"
            )
            (root / ".github/workflows/cve-watch.yml").write_text(bad_wf)
            errs = cw.validate_repo(root)
            self.assertTrue(any("invalid runs-on" in e for e in errs))
            self.assertTrue(any("40-hex" in e for e in errs))
            self.assertTrue(any("actions: read" in e for e in errs))
            self.assertTrue(any("git add -A" in e for e in errs))
            self.assertTrue(any("gh CLI" in e for e in errs))

            (root / ".github/workflows/cve-watch.yml").write_text(
                good_wf + "      - env:\n          KEY: ${{ secrets.OVPT_APP_PRIVATE_KEY }}\n"
            )
            self.assertTrue(
                any("secret must be guarded against pull_request" in e for e in cw.validate_repo(root))
            )

            (root / ".github/workflows/cve-watch.yml").write_text(good_wf)
            for bad_mv in (True, -1, "10"):
                (root / ".github/cve-watch.json").write_text(json.dumps({
                    "target_branch": "main",
                    "images": [{"name": "x", "dockerfile": "Dockerfile", "context": "."}],
                    "rust": [], "node": [], "python": [],
                    "pinned_binaries": [{
                        "name": "pnpm", "version": "10.34.10", "file": "Dockerfile",
                        "source_repo": "pnpm/pnpm", "major_version": bad_mv,
                    }],
                }))
                self.assertTrue(any("major_version" in e for e in cw.validate_repo(root)), f"must reject {bad_mv!r}")

    def test_alias_deduplication_and_pinned_tools(self) -> None:
        f1 = cw.Finding("RUSTSEC-2026-0050", "cargo-audit", "rust", "Cargo.lock", "foo", "1.0.0", "1.0.1", "HIGH", aliases=["CVE-2026-5050"])
        f2 = cw.Finding("CVE-2026-5050", "trivy-fs", "rust", "Cargo.lock", "foo", "1.0.0", "1.0.1", "CRITICAL")
        merged = cw.deduplicate_findings([f1, f2])
        self.assertEqual(len(merged), 1)
        self.assertEqual(merged[0].vuln_id, "CVE-2026-5050")
        self.assertEqual(merged[0].severity, "CRITICAL")
        self.assertEqual(merged[0].scanner, "cargo-audit+trivy-fs")
        for name, spec in cw.PINNED_TOOLS.items():
            self.assertRegex(spec["sha256"], r"^[0-9a-f]{64}$", f"bad sha256 for {name}")
            self.assertTrue(spec["url"].startswith("https://"), f"non-https url for {name}")

    def test_remediate_reverts_when_rescan_ineffective_and_succeeds_when_fixed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            subprocess.run(["git", "init", "-q", "-b", "main"], cwd=repo, check=True)
            subprocess.run(["git", "config", "core.hooksPath", "/dev/null"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.email", "t@example.com"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.name", "Test"], cwd=repo, check=True)
            (repo / "req.txt").write_text("demo==1.0.0\n")
            subprocess.run(["git", "add", "."], cwd=repo, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "chore(test): init fixture"], cwd=repo, check=True)

            cfg = {"images": [], "rust": [], "node": [], "python": [{"path": "req.txt"}], "pinned_binaries": []}
            finding = cw.Finding("CVE-2026-9999", "pip-audit", "python", "req.txt", "demo", "1.0.0", "1.0.1", "HIGH")
            cw.classify_finding(finding)
            ephem = repo / ".ephem"
            ephem.write_text("")

            with mock.patch.object(cw, "scan_repository", return_value=([finding], {}, [], [])):
                res = cw.remediate_and_rescan(cfg, [finding], repo, repo / ".tools", repo / ".out", ephem)
                self.assertTrue(res["reverted"])
                self.assertEqual((repo / "req.txt").read_text(), "demo==1.0.0\n")

            with mock.patch.object(cw, "scan_repository", return_value=([], {}, [], [])):
                res = cw.remediate_and_rescan(cfg, [finding], repo, repo / ".tools", repo / ".out", ephem)
                self.assertFalse(res["reverted"])
                self.assertEqual(res["after_fixable"], 0)
                self.assertEqual(len(res["fixed_findings"]), 1)
                self.assertEqual(res["touched_files"], ["req.txt"])
                self.assertEqual((repo / "req.txt").read_text(), "demo==1.0.1\n")

    def test_sync_pr_and_issue_rest_api_no_gh_cli(self) -> None:
        calls: list[tuple[str, str]] = []

        def fake_rest(method: str, api_base: str, path: str, token: str, payload=None, timeout: int = 30):
            calls.append((method, path))
            if method == "GET" and path.startswith("repos/Needdoliprane/ovpt-hector/pulls?"):
                return 200, []
            if method == "POST" and path.endswith("/labels"):
                return 201, {}
            if method == "POST" and path == "repos/Needdoliprane/ovpt-hector/pulls":
                return 201, {"number": 88, "node_id": "PR_node_88"}
            if method == "POST" and path == "graphql":
                return 200, {"data": {"enablePullRequestAutoMerge": {"pullRequest": {"number": 88}}}}
            return 200, []

        with tempfile.TemporaryDirectory() as td:
            body_f = Path(td) / "pr.md"
            body_f.write_text("body\n", encoding="utf-8")
            with mock.patch.dict("os.environ", {"GH_TOKEN": "tok-test"}):
                with mock.patch.object(cw, "_gh_rest", side_effect=fake_rest):
                    rc = cw.main([
                        "sync-pr",
                        "--api-url", "https://api.github.com",
                        "--repo", "Needdoliprane/ovpt-hector",
                        "--base", "dev",
                        "--head", "sec/cve-watch",
                        "--title", "fix(security): test",
                        "--body-file", str(body_f),
                        "--auto-merge", "true",
                    ])
            self.assertEqual(rc, 0)
            self.assertTrue(any(m == "POST" and p == "repos/Needdoliprane/ovpt-hector/pulls" for m, p in calls))
            self.assertTrue(any(m == "POST" and p == "graphql" for m, p in calls))

    def test_sync_promote_pr_creates_pr_and_enables_merge_method(self) -> None:
        calls: list[tuple[str, str, object]] = []

        def fake_rest(method: str, api_base: str, path: str, token: str, payload=None, timeout: int = 30):
            calls.append((method, path, payload))
            if method == "GET" and path == "repos/Needdoliprane/unleash/compare/main...dev":
                return 200, {"ahead_by": 2, "behind_by": 0}
            if method == "GET" and path.startswith("repos/Needdoliprane/unleash/pulls?"):
                return 200, []
            if method == "POST" and path.endswith("/labels"):
                return 201, {}
            if method == "POST" and path == "repos/Needdoliprane/unleash/pulls":
                return 201, {"number": 99, "node_id": "PR_node_99"}
            if method == "POST" and path == "graphql":
                return 200, {"data": {"enablePullRequestAutoMerge": {"pullRequest": {"number": 99}}}}
            return 200, {}

        with tempfile.TemporaryDirectory() as td:
            body_f = Path(td) / "promote.md"
            body_f.write_text("promote body\n", encoding="utf-8")
            with mock.patch.dict("os.environ", {"GH_TOKEN": "tok-test"}):
                with mock.patch.object(cw, "_gh_rest", side_effect=fake_rest):
                    rc = cw.main([
                        "sync-promote-pr",
                        "--api-url", "https://api.github.com",
                        "--repo", "Needdoliprane/unleash",
                        "--head", "dev",
                        "--base", "main",
                        "--title", "chore(security): promote dev -> main (CVE-Watch #22)",
                        "--body-file", str(body_f),
                        "--label", "automated-cve-promote",
                        "--auto-merge", "true",
                    ])
            self.assertEqual(rc, 0)
            pr_creates = [p for m, path, p in calls if m == "POST" and path == "repos/Needdoliprane/unleash/pulls"]
            self.assertEqual(len(pr_creates), 1)
            self.assertEqual(pr_creates[0]["head"], "dev")
            self.assertEqual(pr_creates[0]["base"], "main")
            label_attaches = [p for m, path, p in calls if m == "POST" and path == "repos/Needdoliprane/unleash/issues/99/labels"]
            self.assertEqual(len(label_attaches), 1)
            self.assertEqual(label_attaches[0]["labels"], ["security", "automated-cve-promote"])
            gql_calls = [p for m, path, p in calls if m == "POST" and path == "graphql"]
            self.assertEqual(len(gql_calls), 1)
            self.assertIn("mergeMethod: MERGE", gql_calls[0]["query"])
            self.assertNotIn("SQUASH", gql_calls[0]["query"])
            self.assertNotIn("REBASE", gql_calls[0]["query"])
            self.assertFalse(any(m == "DELETE" for m, _, _ in calls))

    def test_sync_promote_pr_updates_existing_pr_idempotently(self) -> None:
        calls: list[tuple[str, str, object]] = []

        def fake_rest(method: str, api_base: str, path: str, token: str, payload=None, timeout: int = 30):
            calls.append((method, path, payload))
            if method == "GET" and path == "repos/Needdoliprane/unleash/compare/main...dev":
                return 200, {"ahead_by": 1}
            if method == "GET" and path.startswith("repos/Needdoliprane/unleash/pulls?"):
                return 200, [{"number": 42, "node_id": "PR_node_42"}]
            if method == "PATCH" and path == "repos/Needdoliprane/unleash/pulls/42":
                return 200, {"number": 42, "node_id": "PR_node_42"}
            if method == "POST" and path.endswith("/labels"):
                return 201, {}
            if method == "POST" and path == "graphql":
                return 200, {"data": {"enablePullRequestAutoMerge": {"pullRequest": {"number": 42}}}}
            return 200, {}

        with tempfile.TemporaryDirectory() as td:
            body_f = Path(td) / "promote.md"
            body_f.write_text("updated promote body\n", encoding="utf-8")
            with mock.patch.dict("os.environ", {"GH_TOKEN": "tok-test"}):
                with mock.patch.object(cw, "_gh_rest", side_effect=fake_rest):
                    rc = cw.main([
                        "sync-promote-pr",
                        "--api-url", "https://api.github.com",
                        "--repo", "Needdoliprane/unleash",
                        "--head", "dev",
                        "--base", "main",
                        "--title", "chore(security): promote dev -> main",
                        "--body-file", str(body_f),
                        "--auto-merge", "false",
                    ])
            self.assertEqual(rc, 0)
            self.assertFalse(any(m == "POST" and path == "repos/Needdoliprane/unleash/pulls" for m, path, _ in calls))
            self.assertTrue(any(m == "PATCH" and path == "repos/Needdoliprane/unleash/pulls/42" for m, path, _ in calls))
            self.assertFalse(any(path == "graphql" for _, path, _ in calls))
            self.assertFalse(any(m == "DELETE" for m, _, _ in calls))

    def test_sync_promote_pr_noop_when_dev_equals_main(self) -> None:
        calls: list[tuple[str, str]] = []

        def fake_rest(method: str, api_base: str, path: str, token: str, payload=None, timeout: int = 30):
            calls.append((method, path))
            if method == "GET" and path == "repos/Needdoliprane/unleash/compare/main...dev":
                return 200, {"ahead_by": 0, "behind_by": 0}
            return 200, []

        with mock.patch.dict("os.environ", {"GH_TOKEN": "tok-test"}):
            with mock.patch.object(cw, "_gh_rest", side_effect=fake_rest):
                rc = cw.main([
                    "sync-promote-pr",
                    "--api-url", "https://api.github.com",
                    "--repo", "Needdoliprane/unleash",
                    "--head", "dev",
                    "--base", "main",
                    "--auto-merge", "true",
                ])
        self.assertEqual(rc, 0)
        self.assertEqual(calls, [("GET", "repos/Needdoliprane/unleash/compare/main...dev")])

    def test_sync_promote_pr_fail_closed_and_graphql_warning_non_fatal(self) -> None:
        with mock.patch.dict("os.environ", {"GH_TOKEN": "tok-test"}):
            rc_same = cw.main([
                "sync-promote-pr",
                "--repo", "Needdoliprane/unleash",
                "--head", "dev",
                "--base", "dev",
            ])
            self.assertEqual(rc_same, 1)

        with mock.patch.dict("os.environ", {}, clear=True):
            rc_no_tok = cw.main([
                "sync-promote-pr",
                "--repo", "Needdoliprane/unleash",
                "--head", "dev",
                "--base", "main",
            ])
            self.assertEqual(rc_no_tok, 1)

        with self.assertRaises(ValueError):
            cw._enable_pr_auto_merge_graphql("https://api.github.com", "tok", "PR_1", merge_method="FAST_FORWARD")

        def fake_rest_gql_fail(method: str, api_base: str, path: str, token: str, payload=None, timeout: int = 30):
            if method == "GET" and path == "repos/Needdoliprane/unleash/compare/main...dev":
                return 200, {"ahead_by": 1}
            if method == "GET" and path.startswith("repos/Needdoliprane/unleash/pulls?"):
                return 200, []
            if method == "POST" and path == "repos/Needdoliprane/unleash/pulls":
                return 201, {"number": 55, "node_id": "PR_55"}
            if method == "POST" and path == "graphql":
                return 200, {"errors": [{"message": "Auto merge is not allowed"}]}
            return 201, {}

        import io
        from contextlib import redirect_stdout
        buf = io.StringIO()
        with mock.patch.dict("os.environ", {"GH_TOKEN": "tok-test"}):
            with mock.patch.object(cw, "_gh_rest", side_effect=fake_rest_gql_fail):
                with redirect_stdout(buf):
                    rc = cw.main([
                        "sync-promote-pr",
                        "--repo", "Needdoliprane/unleash",
                        "--head", "dev",
                        "--base", "main",
                        "--auto-merge", "true",
                    ])
        self.assertEqual(rc, 0)
        self.assertIn("::warning::", buf.getvalue())

    def test_validate_repo_dev_target_branch_and_auto_tag_guards(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / ".github/workflows").mkdir(parents=True)
            (root / "Dockerfile").write_text("FROM scratch\n")
            (root / ".github/cve-base-refresh.txt").write_text("epoch=2026122100\n")
            (root / ".github/cve-watch.json").write_text(json.dumps({
                "target_branch": "dev",
                "images": [{"name": "x", "dockerfile": "Dockerfile", "context": "."}],
                "rust": [], "node": [], "python": [], "pinned_binaries": [],
            }))
            base_wf = (
                "name: test\n"
                "on: workflow_dispatch\n"
                "permissions:\n"
                "  actions: read\n"
                "  contents: write\n"
                "  pull-requests: write\n"
                "concurrency: {group: g, cancel-in-progress: false}\n"
                "jobs:\n"
                "  j:\n"
                f"    runs-on: {cw.EXPECTED_RUNS_ON}\n"
                "    timeout-minutes: 10\n"
                "    if: github.event.pull_request.head.repo.full_name == github.repository\n"
                "    steps:\n"
                "      - uses: actions/checkout@" + "a" * 40 + "\n"
                "      - run: |\n"
                "          git push origin --delete sec/cve-watch\n"
                "          # GET repos/x/y/git/ref/heads/dev and POST repos/x/y/git/refs if 404\n"
            )
            (root / ".github/workflows/cve-watch.yml").write_text(base_wf)
            (root / ".github/workflows/cve-auto-tag.yml").write_text(base_wf)
            self.assertEqual(cw.validate_repo(root), [])

            for snippet, expected_substr in [
                ("          git push origin --delete dev\n", "delete"),
                ("          git -c \"http.extra=x\" \\\n            push origin --delete dev\n", "delete"),
                ("          git push --delete origin main\n", "delete"),
                ("          git push origin :refs/heads/dev\n", "delete"),
                ("          curl -X DELETE https://api.github.com/repos/o/r/git/refs/heads/dev\n", "delete"),
                ("          gh pr create --base main --head dev\n", "gh CLI"),
                ("          git push origin refs/tags/v26.12.21.0\n", "solitary tags"),
            ]:
                (root / ".github/workflows/cve-auto-tag.yml").write_text(base_wf + snippet)
                errs = cw.validate_repo(root)
                self.assertTrue(
                    any(expected_substr in e for e in errs),
                    f"Expected error containing {expected_substr!r} for snippet {snippet!r}, got {errs}",
                )

    def test_cmd_run_defaults_target_branch_to_dev(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            cfg = root / "cve-watch.json"
            cfg.write_text(json.dumps({
                "images": [], "rust": [], "node": [], "python": [], "pinned_binaries": [],
            }))
            out_dir = root / "out"
            tools_dir = root / "tools"
            with mock.patch.dict("os.environ", {"CVE_TARGET_BRANCH": ""}):
                with mock.patch.object(cw, "scan_repository", return_value=([], {}, [], [])):
                    rc = cw.main([
                        "run",
                        "--config", str(cfg),
                        "--repo-root", str(root),
                        "--out-dir", str(out_dir),
                        "--tools-dir", str(tools_dir),
                        "--dry-run",
                    ])
            self.assertEqual(rc, 0)
            report = json.loads((out_dir / "cve-report.json").read_text())
            self.assertEqual(report["target_branch"], "dev")

    def test_remediate_handles_missing_binaries_without_crashing(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            cfg = {
                "images": [{"name": "img", "dockerfile": "Dockerfile", "context": "."}],
                "rust": [{"manifest": "Cargo.toml", "lockfile": "Cargo.lock"}],
                "node": [{"lockfile": "package-lock.json", "directory": ".", "manager": "npm"}],
                "python": [],
                "pinned_binaries": [],
            }
            (repo / "Dockerfile").write_text("FROM scratch\n")
            findings = [
                cw.Finding("CVE-1", "trivy-image", "os", "img", "openssl", "1.0", "1.1", "HIGH"),
                cw.Finding("RUSTSEC-1", "cargo-audit", "rust", "Cargo.lock", "foo", "1.0.0", "1.0.1", "HIGH"),
                cw.Finding("GHSA-1", "npm-audit", "npm", "package-lock.json", "bar", "1.0.0", "1.0.1", "HIGH", trusted_compatible=True),
            ]
            for f in findings:
                cw.classify_finding(f)
            ephem = repo / ".ephem"
            ephem.write_text("")
            with mock.patch.object(cw.shutil, "which", return_value=None):
                res = cw.remediate_and_rescan(cfg, findings, repo, repo / ".tools", repo / ".out", ephem)
            self.assertEqual(len(res["failures"]), 3)
            self.assertFalse(res["reverted"])

    def test_current_repo_if_configured(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        if (repo_root / ".github/cve-watch.json").is_file():
            self.assertEqual(cw.validate_repo(repo_root), [])
            try:
                import yaml  # type: ignore
            except ImportError:
                return
            for wf in (".github/workflows/cve-watch.yml", ".github/workflows/cve-auto-tag.yml"):
                parsed = yaml.safe_load((repo_root / wf).read_text())
                self.assertIsInstance(parsed, dict)
                for job in (parsed.get("jobs") or {}).values():
                    self.assertEqual(job.get("runs-on"), cw.EXPECTED_RUNS_ON)


if __name__ == "__main__":
    unittest.main()
