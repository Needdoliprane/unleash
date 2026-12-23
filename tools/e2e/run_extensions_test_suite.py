#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Exécuteur unifié des tests par extensions OVPT Unleash (`make test-extensions`).

Exécute de vraies suites Cargo (`--locked`, zéro mock complaisant, zéro skip silencieux)
regroupées par extension/sous-système opt-in d'Unleash, analyse les compteurs réels
`passed / failed / ignored`, et génère un rapport consolidé Markdown + JSON.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
from dataclasses import asdict, dataclass
from datetime import datetime, timezone
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_REPORT_DIR = Path("/Volumes/Home/MacStudioData/demo/unleash")
TEST_RESULT_RE = re.compile(
    r"test result:\s+(?P<status>ok|FAILED)\.\s+"
    r"(?P<passed>\d+)\s+passed;\s+"
    r"(?P<failed>\d+)\s+failed;\s+"
    r"(?P<ignored>\d+)\s+ignored;\s+"
    r"(?P<measured>\d+)\s+measured;\s+"
    r"(?P<filtered>\d+)\s+filtered out"
)
VITEST_TESTS_RE = re.compile(r"(?m)^[ \t]*Tests[ \t]+(?P<summary>[^\n]+)")
PYTHON_UNITTEST_RE = re.compile(r"Ran\s+(?P<ran>\d+)\s+tests?\s+in\s+")


@dataclass(frozen=True)
class ExtensionSuite:
    """Définition d'un domaine de tests par extension."""

    slug: str
    title: str
    category: str
    scope: str
    cargo_args: tuple[str, ...]
    runner: str = "cargo"
    custom_cmd: tuple[str, ...] = ()


EXTENSION_SUITES: tuple[ExtensionSuite, ...] = (
    ExtensionSuite(
        slug="ext-web-remote",
        title="unleash-web — Interface Web distante, OIDC, HA multi-Pod & RBAC 200 ops",
        category="Web & Auth (ADR-27)",
        scope="crates/unleash-web",
        cargo_args=("test", "--locked", "-p", "unleash-web", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-model-router-adr28",
        title="unleash-model-router — Providers ADR-28 (Google Gemini, Vertex, Locaux, Self-Hosted, C14)",
        category="Providers & Souveraineté (ADR-11/17/28)",
        scope="crates/unleash-model-router",
        cargo_args=("test", "--locked", "-p", "unleash-model-router", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-guardport-v11",
        title="unleash-guard-adapter & unleash-action-broker — GuardPort v1.1 Phase 2 & Vecteurs JCS/HMAC v2",
        category="Gouvernance AI-Guard (F017 / ADR-25)",
        scope="crates/unleash-guard-adapter, crates/unleash-action-broker",
        cargo_args=(
            "test",
            "--locked",
            "-p",
            "unleash-guard-adapter",
            "-p",
            "unleash-action-broker",
            "--all-features",
        ),
    ),
    ExtensionSuite(
        slug="ext-aifm-worker-v2",
        title="unleash-aifm-bootstrap — Worker-Missions v2, Shards ADR-26, Local Pro & Anti-SSRF",
        category="Intégration AIFM / Hector (ADR-25/26)",
        scope="crates/unleash-aifm-bootstrap",
        cargo_args=("test", "--locked", "-p", "unleash-aifm-bootstrap", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-connectors-f013",
        title="unleash-connectors — Connecteurs F013 (Drive/Notion/OneDrive), OAuth PKCE & Anti-SSRF",
        category="Connecteurs Documentaires (F013)",
        scope="crates/unleash-connectors",
        cargo_args=("test", "--locked", "-p", "unleash-connectors", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-browser-f019",
        title="unleash-browser — WebDriver W3C, EgressProxy Fail-Closed & model_policy=forbidden",
        category="Automatisation Navigateur (F019)",
        scope="crates/unleash-browser",
        cargo_args=("test", "--locked", "-p", "unleash-browser", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-process-host-pty",
        title="unleash-process-host — Isolation PTY, TMPDIR/Secrets & Redteam Injection",
        category="Terminaux & Confinement (F011)",
        scope="crates/unleash-process-host",
        cargo_args=("test", "--locked", "-p", "unleash-process-host", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-tui-parity",
        title="unleash-tui — Parité Ratatui 10 espaces, Palette Knowledge & Ergonomie",
        category="Interface TUI (ADR-15)",
        scope="crates/unleash-tui",
        cargo_args=("test", "--locked", "-p", "unleash-tui", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-update-ed25519",
        title="unleash-update — Manifestes Ed25519 RFC 8785, Rotation Clés & Rollback Atomique",
        category="Mises à jour Signées (ADR-14)",
        scope="crates/unleash-update",
        cargo_args=("test", "--locked", "-p", "unleash-update", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-storage-backups",
        title="unleash-store — Backups Monotones, Restauration Atomique, Baux & Barrière MySQL ADR-21",
        category="Persistance & Sauvegardes (F002 / ADR-21)",
        scope="crates/unleash-store",
        cargo_args=(
            "test",
            "--locked",
            "-p",
            "unleash-store",
            "--all-features",
            "--test",
            "t_f002_010_backup_restore",
            "--test",
            "t_f002_009_leases_fences",
            "--test",
            "t_aud_unl_003_persist_sync",
        ),
    ),
    ExtensionSuite(
        slug="ext-daemon-ha-k8s",
        title="unleash-daemon — Élection Leader Lease K8s, Snapshot K8s & Câblage Navigateur F019",
        category="Haute Disponibilité K8s & Intégrations (M23 / F019)",
        scope="crates/unleash-daemon",
        cargo_args=(
            "test",
            "--locked",
            "-p",
            "unleash-daemon",
            "--all-features",
            "--test",
            "t_ha_leader_election",
            "--test",
            "t_k8s_snapshot",
            "--test",
            "t_aud_unl_018_browser_wiring",
        ),
    ),
    ExtensionSuite(
        slug="ext-harness-workflows-f019",
        title="unleash-harness — Compilateur Workflow DSL v1.2, Streaming CSV Mono-Passe & Replay F019",
        category="Moteur Workflows & Automatisations (F005 / F006 / F019)",
        scope="crates/unleash-harness",
        cargo_args=("test", "--locked", "-p", "unleash-harness", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-gui-core-protocol",
        title="unleash-gui-core & unleash-protocol — 200 Ops PAR-*, RFC 8785 JCS, Bindings TS & Markdown AST",
        category="Contrats Wire & Présentation (ADR-03 / ADR-15)",
        scope="crates/unleash-gui-core, crates/unleash-protocol",
        cargo_args=(
            "test",
            "--locked",
            "-p",
            "unleash-gui-core",
            "-p",
            "unleash-protocol",
            "--all-features",
        ),
    ),
    ExtensionSuite(
        slug="ext-cli-surfaces",
        title="unleash-cli — Parité 58 Groupes, Web Serve CLI, Worker v2, Persistent UI & NDJSON",
        category="Surfaces CLI & Ops (F015 / ADR-25 / ADR-27)",
        scope="crates/unleash-cli",
        cargo_args=("test", "--locked", "-p", "unleash-cli", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-data-workspaces-m55",
        title="Mandat 55/56 — Moindre Privilège Workspace Métier (Worker C12, Relais C14, GuardPort, Store v35, Proxy v2 & OIDC SSE 403)",
        category="Étanchéité Workspaces Métier (Mandat 55 / M56)",
        scope="crates/unleash-aifm-bootstrap, unleash-model-router, unleash-guard-adapter, unleash-store, unleash-web",
        cargo_args=(
            "test",
            "--locked",
            "-p",
            "unleash-aifm-bootstrap",
            "--test",
            "worker_missions_v2",
            "-p",
            "unleash-model-router",
            "--test",
            "t_adr25_aifm_relay",
            "-p",
            "unleash-guard-adapter",
            "--test",
            "t_adr25_guard_v1_1",
            "-p",
            "unleash-store",
            "--test",
            "m56_ext_schema_v35_isolation_and_checkpoint_fencing",
            "-p",
            "unleash-web",
            "--test",
            "m56_ext_data_workspace_and_sse_isolation",
            "--test",
            "persistent_confined_ui",
            "--all-features",
        ),
    ),
    ExtensionSuite(
        slug="ext-scheduler-admission",
        title="unleash-scheduler & unleash-agent-worker — Pool Global 5/50 (INV-035), Réserve Contrôle Dure, Équité & Workers Éphémères",
        category="Admission & Ordonnancement (INV-035 / F003)",
        scope="crates/unleash-scheduler, crates/unleash-agent-worker",
        cargo_args=(
            "test",
            "--locked",
            "-p",
            "unleash-scheduler",
            "-p",
            "unleash-agent-worker",
            "--all-features",
        ),
    ),
    ExtensionSuite(
        slug="ext-domain-platform-security",
        title="unleash-domain, unleash-platform & unleash-client — Invariants Domaine, Zero-Secret NDJSON (INV-052), JournalLock & UDS 0600 (INV-032)",
        category="Sécurité Socle & Télémétrie (INV-032 / INV-052)",
        scope="crates/unleash-domain, crates/unleash-platform, crates/unleash-client",
        cargo_args=(
            "test",
            "--locked",
            "-p",
            "unleash-domain",
            "-p",
            "unleash-platform",
            "-p",
            "unleash-client",
            "--all-features",
        ),
    ),
    ExtensionSuite(
        slug="ext-store-schema-and-ledger",
        title="unleash-store — Schéma v35 (137 Tables), ADR-23 Fail-Closed, Budgets/Capacité, Checkpoints & F019",
        category="Intégrité Catalogue & Ledger (ADR-23 / F002 / M55)",
        scope="crates/unleash-store",
        cargo_args=(
            "test",
            "--locked",
            "-p",
            "unleash-store",
            "--all-features",
            "--test",
            "t_v1_schema_complete",
            "--test",
            "t_f002_005_schema_open",
            "--test",
            "t_f002_008_budgets_capacity",
            "--test",
            "t_v1_store_2f",
            "--test",
            "m56_ext_schema_v35_isolation_and_checkpoint_fencing",
        ),
    ),
    ExtensionSuite(
        slug="ext-gui-renderer-vitest",
        title="apps/gui-renderer — Vitest Complet (UI 2026, Fluidité Workflow SSE, DataWorkspaceScope M55 & Parité Web)",
        category="Frontend Web & Accessibilité (ADR-15 / ADR-27)",
        scope="apps/gui-renderer",
        cargo_args=(),
        runner="vitest",
        custom_cmd=("pnpm", "run", "test"),
    ),
    ExtensionSuite(
        slug="ext-packaging-k8s-supplychain",
        title="Packaging, K8s Hardening, SBOM SPDX & Dossier de Conception (`validate.py` + `unittest`)",
        category="Supply Chain, K8s & Gouvernance Dossier",
        scope="tools/, deploy/k8s/, .claude/",
        cargo_args=(),
        runner="python",
        custom_cmd=(
            "python3",
            "-B",
            "-m",
            "unittest",
            "tools/test_container_hardening.py",
            "tools/test_k8s_persistence.py",
            "tools/test_sbom.py",
            "tools/test_demo_suite_safety.py",
            "tools/test_extensions_runner.py",
        ),
    ),
    ExtensionSuite(
        slug="ext-store-all-contracts",
        title="unleash-store (Intégral) — 62 Suites Contrats SQLite WAL, Outbox, Agents, Workflows, Terminaux & Approvals",
        category="Couverture Intégrale Persistance (F002..F019)",
        scope="crates/unleash-store (all targets)",
        cargo_args=("test", "--locked", "-p", "unleash-store", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-daemon-core-and-ipc",
        title="unleash-daemon (--lib) — 250+ Tests Cœur Daemon, IPC, SSE, Admissions, Probes & Workflows",
        category="Couverture Intégrale Daemon (ADR-01..ADR-28)",
        scope="crates/unleash-daemon (--lib)",
        cargo_args=("test", "--locked", "-p", "unleash-daemon", "--lib", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-daemon-integration-workflows",
        title="unleash-daemon (--test '*') — Suites Intégration Bout-en-Bout Daemon, IPC, HA, Chat & Browser",
        category="Intégration Daemon Bout-en-Bout",
        scope="crates/unleash-daemon/tests/*",
        cargo_args=("test", "--locked", "-p", "unleash-daemon", "--test", "*", "--all-features"),
    ),
    ExtensionSuite(
        slug="ext-adversarial-security-matrix",
        title="Gate Sécurité Adversaire Transversale — Suites Red-Team, M48, M56 & M57 sur 10 Crates",
        category="Sécurité Adversaire & Red-Team (INV-032 / INV-035 / INV-052)",
        scope="10 crates (m48_*, m56_*, m57_*, redteam_*, security_hardening)",
        cargo_args=(
            "test",
            "--locked",
            "--all-features",
            "-p",
            "unleash-web",
            "--test",
            "security_hardening",
            "--test",
            "m48_ha_3pods_revocation_and_sse_isolation",
            "--test",
            "m56_ext_data_workspace_and_sse_isolation",
            "-p",
            "unleash-model-router",
            "--test",
            "redteam_sovereignty_and_redirects",
            "--test",
            "m48_ext_gemini_vertex_local_matrix",
            "-p",
            "unleash-guard-adapter",
            "--test",
            "redteam_guard_fail_closed",
            "--test",
            "m48_ext_guardport_revocation_and_failclosed",
            "-p",
            "unleash-process-host",
            "--test",
            "redteam_injection_and_traversal",
            "--test",
            "m57_ext_pty_env_scrubbing_and_signal_cleanup",
            "-p",
            "unleash-browser",
            "--test",
            "m57_ext_egress_ssrf_ipv6_and_redirect_matrix",
            "-p",
            "unleash-connectors",
            "--test",
            "t_m47_ext_connectors_ssrf_and_scopes",
            "--test",
            "m57_ext_oauth_pkce_ssrf_and_scope_boundary",
            "-p",
            "unleash-harness",
            "--test",
            "m57_ext_workflow_dsl_adversarial_and_csv_torture",
            "-p",
            "unleash-protocol",
            "--test",
            "m57_ext_wire_jcs_and_closed_schema_fuzz",
            "-p",
            "unleash-gui-core",
            "--test",
            "m57_ext_parity_200_ops_and_markdown_xss",
            "-p",
            "unleash-platform",
            "--test",
            "m56_ext_zero_secret_logging_and_ndjson",
            "-p",
            "unleash-scheduler",
            "--test",
            "m56_ext_admission_saturation_and_budget_fairness",
            "-p",
            "unleash-store",
            "--test",
            "m56_ext_schema_v35_isolation_and_checkpoint_fencing",
        ),
    ),
    ExtensionSuite(
        slug="ext-gui-static-and-build-gates",
        title="apps/gui-renderer — Gates Statiques & Bundle (Prettier, TypeScript Strict, ESLint 0 Warning & Vite Build)",
        category="Qualité Statique & Build Frontend",
        scope="apps/gui-renderer (format/typecheck/lint/build)",
        cargo_args=(),
        runner="gui_gates",
        custom_cmd=("pnpm", "run", "format:check", "&&", "typecheck", "&&", "lint", "&&", "build"),
    ),
    ExtensionSuite(
        slug="ext-docs-examples-and-contracts",
        title="Dossier Design-Package Unittest, `current_state.py --check` & Exemples Canoniques (`examples-check`)",
        category="Contrats Documentaires & Exemples Canoniques",
        scope="tools/design-package/, examples/, .claude/state/",
        cargo_args=(),
        runner="python",
        custom_cmd=(
            "python3",
            "-B",
            "-m",
            "unittest",
            "discover",
            "-s",
            "tools/design-package",
        ),
    ),
    ExtensionSuite(
        slug="ext-m58-gui-native-and-testkit",
        title="unleash-gui & unleash-testkit — Hôte Tauri 2, Keyring OS, Updater Bridge, Crash-Harness & Déterminisme",
        category="Couverture Intégrale Workspace (23/23 Crates)",
        scope="crates/unleash-gui, crates/unleash-testkit",
        cargo_args=(
            "test",
            "--locked",
            "-p",
            "unleash-gui",
            "-p",
            "unleash-testkit",
            "--all-features",
        ),
    ),
    ExtensionSuite(
        slug="ext-m58-supply-chain-and-broker-matrix",
        title="M58 Adversaire — Ed25519 Anti-Downgrade/Tamper & ActionBroker Autorité/Isolation/Canaris (24 Tests)",
        category="Sécurité Supply-Chain & Médiation (Q-16 / F017)",
        scope="crates/unleash-update, crates/unleash-action-broker",
        cargo_args=(
            "test",
            "--locked",
            "--all-features",
            "-p",
            "unleash-update",
            "--test",
            "m58_ext_ed25519_supply_chain_downgrade_and_tamper",
            "-p",
            "unleash-action-broker",
            "--test",
            "m58_ext_authority_redaction_and_isolation_matrix",
        ),
    ),
    ExtensionSuite(
        slug="ext-m58-aifm-dlq-and-worker-wire",
        title="M58 Adversaire — AIFM Shards/DLQ/Circuit-Breaker/Scope M55 & Protocole Hérité Worker v1..v4 (24 Tests)",
        category="Orchestration Shards & Workers Éphémères (ADR-25 / ADR-26)",
        scope="crates/unleash-aifm-bootstrap, crates/unleash-agent-worker",
        cargo_args=(
            "test",
            "--locked",
            "--all-features",
            "-p",
            "unleash-aifm-bootstrap",
            "--test",
            "m58_ext_shard_dlq_circuit_breaker_and_scope_matrix",
            "-p",
            "unleash-agent-worker",
            "--test",
            "m58_ext_inherited_channel_wire_v1_v4_adversarial",
        ),
    ),
    ExtensionSuite(
        slug="ext-m58-model-sovereignty-and-store-wal",
        title="M58 Adversaire — Souveraineté Modèles/Gemini/302-Redirect & SQLite WAL Concurrence/ADR-23 (24 Tests)",
        category="Souveraineté IA & Intégrité Stockage (ADR-23 / ADR-28)",
        scope="crates/unleash-model-router, crates/unleash-store",
        cargo_args=(
            "test",
            "--locked",
            "--all-features",
            "-p",
            "unleash-model-router",
            "--test",
            "m58_ext_sovereignty_headers_and_gemini_url_matrix",
            "-p",
            "unleash-store",
            "--test",
            "m58_ext_wal_concurrency_fencing_and_backup_integrity",
        ),
    ),
    ExtensionSuite(
        slug="ext-m58-web-http-hardening-and-tui-headless",
        title="M58 Adversaire — Durcissement HTTP Web (CSP/413/CSRF/Host/Traversal) & Parité TUI 10 Espaces (24 Tests)",
        category="Durcissement Web & Parité TUI Headless (ADR-15 / ADR-27)",
        scope="crates/unleash-web, crates/unleash-tui",
        cargo_args=(
            "test",
            "--locked",
            "--all-features",
            "-p",
            "unleash-web",
            "--test",
            "m58_ext_http_hardening_csp_headers_and_body_limits",
            "-p",
            "unleash-tui",
            "--test",
            "m58_ext_ratatui_10_spaces_sanitize_and_csv_matrix",
        ),
    ),
    ExtensionSuite(
        slug="ext-m58-workspace-all-doctests",
        title="Workspace Complet — Exécution Réelle de Tous les Doc-Tests Rust (`--workspace --doc`)",
        category="Documentation Exécutable & Contrats Publics",
        scope="workspace entier (23 crates --doc)",
        cargo_args=("test", "--locked", "--workspace", "--doc", "--all-features"),
    ),
)


@dataclass
class SuiteRunResult:
    """Résultat d'exécution réel d'une extension."""

    slug: str
    title: str
    category: str
    scope: str
    command: str
    status: str
    exit_code: int
    passed: int
    failed: int
    ignored: int
    duration_s: float


def parse_cargo_test_totals(output: str) -> tuple[int, int, int]:
    """Additionne les compteurs `passed`, `failed`, `ignored` de toutes les binaires Cargo."""
    passed = 0
    failed = 0
    ignored = 0
    plain = re.sub(r"\x1b(?:\[[0-9;]*m|\(B)", "", output)
    for match in TEST_RESULT_RE.finditer(plain):
        passed += int(match.group("passed"))
        failed += int(match.group("failed"))
        ignored += int(match.group("ignored"))
    return passed, failed, ignored


def select_suites(only: str | None) -> list[ExtensionSuite]:
    """Filtre les suites par sous-chaîne/CSV (ou retourne l'intégralité si `only` est vide)."""
    if not only or not only.strip():
        return list(EXTENSION_SUITES)
    raw_tokens = [tok.strip() for tok in only.split(",") if tok.strip()]
    unmatched: list[str] = []
    matched_slugs: set[str] = set()
    for raw_tok in raw_tokens:
        tok = raw_tok.lower()
        hits = [
            suite.slug
            for suite in EXTENSION_SUITES
            if tok in suite.slug.lower() or tok in suite.title.lower()
        ]
        if not hits:
            unmatched.append(raw_tok)
        else:
            matched_slugs.update(hits)
    if unmatched:
        available = ", ".join(s.slug for s in EXTENSION_SUITES)
        missing = ", ".join(unmatched)
        raise ValueError(
            f"Filtre(s) d'extension sans correspondance : `{missing}` (sélection `{only}`). Disponibles : {available}"
        )
    return [suite for suite in EXTENSION_SUITES if suite.slug in matched_slugs]


def build_cargo_env(repo_root: Path) -> dict[str, str]:
    """Charge l'environnement de build partagé (`CARGO_TARGET_DIR`, `UNLEASH_LIVE_TESTS=0`)."""
    env = os.environ.copy()
    # Force un profil terminal UTF-8/256 couleurs pour les tests Ratatui (`unleash-tui`) hors TTY.
    env["TERM"] = "xterm-256color"
    env.pop("NO_COLOR", None)
    env.setdefault("UNLEASH_LIVE_TESTS", "0")
    env.setdefault("CARGO_INCREMENTAL", "0")
    env.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
    env.setdefault("CARGO_PROFILE_TEST_DEBUG", "0")
    shared_target = Path("/Volumes/Home/MacStudioData/Caches/unleash-cargo-target")
    if "CARGO_TARGET_DIR" not in env and shared_target.parent.is_dir():
        env["CARGO_TARGET_DIR"] = str(shared_target)
    cargo_bin = Path.home() / ".cargo" / "bin"
    if cargo_bin.is_dir():
        env["PATH"] = f"{cargo_bin}:{env.get('PATH', '')}"
    _ = repo_root
    return env


def parse_vitest_totals(output: str) -> tuple[int, int, int]:
    """Extrait `(passed, failed, skipped)` depuis la sortie Vitest (ANSI nettoyés)."""
    clean = re.sub(r"\x1b\[[0-9;]*m", "", output)
    matches = list(VITEST_TESTS_RE.finditer(clean))
    if not matches:
        return 0, 0, 0
    last = matches[-1]
    counts = {
        label: int(number)
        for number, label in re.findall(r"(\d+)\s+(passed|failed|skipped|todo)\b", last.group("summary"))
    }
    return counts.get("passed", 0), counts.get("failed", 0), counts.get("skipped", 0) + counts.get("todo", 0)


def parse_python_unittest_totals(output: str) -> tuple[int, int, int]:
    """Extrait `(passed, failed, ignored)` depuis la sortie `python -m unittest`."""
    ran = sum(int(m.group("ran")) for m in PYTHON_UNITTEST_RE.finditer(output))
    failed = ignored = 0
    for line in output.splitlines():
        if not line.startswith(("OK (", "FAILED (", "NO TESTS RAN (")):
            continue
        for kind, count in re.findall(r"(expected failures|unexpected successes|skipped|failures|errors)=(\d+)", line):
            if kind in {"skipped", "expected failures"}:
                ignored += int(count)
            else:
                failed += int(count)
    return max(0, ran - failed - ignored), failed, ignored


def run_extension_suite(
    suite: ExtensionSuite,
    *,
    repo_root: Path,
    env: dict[str, str],
    test_threads: int,
    dry_run: bool = False,
) -> SuiteRunResult:
    """Exécute réellement une suite d'extension via Cargo, Vitest ou Python."""
    cwd = repo_root
    run_env = env.copy()
    if suite.runner == "cargo":
        cmd = ["cargo", *suite.cargo_args, "--", f"--test-threads={test_threads}"]
    elif suite.runner == "vitest" or suite.runner == "gui_gates":
        gui_cache = Path("/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer/apps/gui-renderer")
        if gui_cache.is_dir():
            # Synchronise les sources du repo vers le cache APFS unique sans toucher node_modules.
            subprocess.run(
                [
                    "rsync",
                    "-a",
                    "--delete",
                    "--exclude",
                    "node_modules",
                    "--exclude",
                    "dist",
                    f"{repo_root / 'apps' / 'gui-renderer'}/",
                    f"{gui_cache}/",
                ],
                check=False,
                capture_output=True,
            )
            cwd = gui_cache
        else:
            cwd = repo_root / "apps" / "gui-renderer"
        cmd = list(suite.custom_cmd)
    elif suite.runner == "python":
        schema_py = repo_root / ".claude" / "cache" / "design-package" / "schema-python"
        if schema_py.is_dir():
            prev = run_env.get("PYTHONPATH", "")
            run_env["PYTHONPATH"] = f"{schema_py}:{prev}" if prev else str(schema_py)
        cmd = list(suite.custom_cmd)
    else:
        raise ValueError(f"Runner d'extension inconnu : {suite.runner}")

    cmd_str = " ".join(cmd)
    if dry_run:
        return SuiteRunResult(
            slug=suite.slug,
            title=suite.title,
            category=suite.category,
            scope=suite.scope,
            command=cmd_str,
            status="DRY_RUN",
            exit_code=0,
            passed=0,
            failed=0,
            ignored=0,
            duration_s=0.0,
        )

    t0 = time.monotonic()
    if suite.runner == "gui_gates":
        passed = 0
        failed = 0
        ignored = 0
        combined = ""
        rc = 0
        for script in ("format:check", "typecheck", "lint", "build"):
            p = subprocess.run(
                ["pnpm", "run", script],
                cwd=str(cwd),
                env=run_env,
                capture_output=True,
                text=True,
                check=False,
            )
            combined += f"\n=== pnpm run {script} (rc={p.returncode}) ===\n{p.stdout}\n{p.stderr}"
            if p.returncode == 0:
                passed += 1
            else:
                failed += 1
                rc = p.returncode or 1
        elapsed = round(time.monotonic() - t0, 2)
        ok = rc == 0 and failed == 0 and passed == 4
        if not ok:
            tail = "\n".join(combined.splitlines()[-40:])
            print(f"[FAIL] {suite.slug} (rc={rc}, passed={passed}, failed={failed}):\n{tail}", file=sys.stderr)
        return SuiteRunResult(
            slug=suite.slug,
            title=suite.title,
            category=suite.category,
            scope=suite.scope,
            command=cmd_str,
            status="PASS" if ok else "FAIL",
            exit_code=rc,
            passed=passed,
            failed=failed,
            ignored=ignored,
            duration_s=elapsed,
        )

    proc = subprocess.run(
        cmd,
        cwd=str(cwd),
        env=run_env,
        capture_output=True,
        text=True,
        check=False,
    )
    elapsed = round(time.monotonic() - t0, 2)
    combined = f"{proc.stdout}\n{proc.stderr}"
    empty_primary = False
    if suite.runner == "cargo":
        passed, failed, ignored = parse_cargo_test_totals(combined)
    elif suite.runner == "vitest":
        passed, failed, ignored = parse_vitest_totals(combined)
    else:
        passed, failed, ignored = parse_python_unittest_totals(combined)
        empty_primary = passed + failed == 0
        extra_cmds: list[list[str]] = []
        if proc.returncode == 0 and suite.slug == "ext-packaging-k8s-supplychain":
            extra_cmds = [
                ["python3", "-B", "tools/generate_sbom.py", "--root", ".", "--check-spdx", "--check"],
                ["python3", "-B", "tools/design-package/validate.py", "."],
            ]
        elif proc.returncode == 0 and suite.slug == "ext-docs-examples-and-contracts":
            extra_cmds = [
                ["python3", "-B", "tools/design-package/current_state.py", "--check", "."],
                ["make", "examples-check"],
            ]
        for extra in extra_cmds:
            ep = subprocess.run(extra, cwd=str(repo_root), env=run_env, capture_output=True, text=True, check=False)
            if ep.returncode == 0:
                passed += 1
            else:
                failed += 1
                combined += f"\n[EXTRA FAIL {' '.join(extra)}]\n{ep.stdout}\n{ep.stderr}"
        elapsed = round(time.monotonic() - t0, 2)

    ok = proc.returncode == 0 and failed == 0 and passed > 0 and not empty_primary
    if empty_primary:
        combined += "\nNo Python tests executed before supplementary checks."
    if not ok:
        tail = "\n".join(combined.splitlines()[-40:])
        print(f"[FAIL] {suite.slug} (rc={proc.returncode}, passed={passed}, failed={failed}):\n{tail}", file=sys.stderr)
    return SuiteRunResult(
        slug=suite.slug,
        title=suite.title,
        category=suite.category,
        scope=suite.scope,
        command=cmd_str,
        status="PASS" if ok else "FAIL",
        exit_code=proc.returncode if ok else (proc.returncode or 1),
        passed=passed,
        failed=failed,
        ignored=ignored,
        duration_s=elapsed,
    )


def render_markdown_report(results: list[SuiteRunResult], *, git_sha: str, generated_at: str) -> str:
    """Génère le rapport Markdown consolidé des tests par extensions."""
    total_passed = sum(r.passed for r in results)
    total_failed = sum(r.failed for r in results)
    total_ignored = sum(r.ignored for r in results)
    total_duration = round(sum(r.duration_s for r in results), 2)
    pass_suites = sum(1 for r in results if r.status == "PASS")
    overall = "PASS" if results and all(r.status == "PASS" for r in results) else "FAIL"

    lines = [
        "# OVPT Unleash — Rapport des Tests par Extensions",
        "",
        f"- **Date de génération** : `{generated_at}`",
        f"- **Commit Git** : `{git_sha}`",
        f"- **Verdict global** : **`{overall}`** (`{pass_suites}/{len(results)}` extensions vertes)",
        f"- **Totaux réels exécutés** : **`{total_passed}` PASS** · `{total_failed}` FAIL · `{total_ignored}` ignorés ou échecs attendus · `{total_duration:.2f} s`",
        "- **Rejeu en 1 commande** : `make test-extensions ONLY="
        + ",".join(result.slug for result in results)
        + "`",
        "",
        "| # | Extension | Catégorie | Tests PASS | Échecs | Ignorés | Durée | Statut |",
        "| :---: | :--- | :--- | :---: | :---: | :---: | :---: | :---: |",
    ]
    for idx, res in enumerate(results, start=1):
        lines.append(
            f"| `{idx:02d}` | **{res.slug}** — {res.title} | {res.category} | "
            f"`{res.passed}` | `{res.failed}` | `{res.ignored}` | `{res.duration_s:.2f}s` | **{res.status}** |"
        )
    lines.extend(
        [
            "",
            "## Commandes exactes par extension",
            "",
        ]
    )
    for res in results:
        lines.append(f"- **`{res.slug}`** (`{res.scope}`) : `{res.command}`")
    lines.append("")
    return "\n".join(lines)


def current_git_sha(repo_root: Path) -> str:
    proc = subprocess.run(
        ["git", "rev-parse", "--short", "HEAD"],
        cwd=str(repo_root),
        capture_output=True,
        text=True,
        check=False,
    )
    return proc.stdout.strip() if proc.returncode == 0 and proc.stdout.strip() else "unknown"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Exécute la campagne complète de tests par extensions OVPT Unleash."
    )
    parser.add_argument(
        "--only",
        help="Filtre une ou plusieurs extensions séparées par des virgules (ex: ext-web-remote,ext-connectors-f013)",
    )
    parser.add_argument(
        "--report-dir",
        type=Path,
        default=DEFAULT_REPORT_DIR,
        help="Dossier de sortie pour extensions-tests-report.{md,json}",
    )
    parser.add_argument(
        "--test-threads",
        type=int,
        default=4,
        help="Nombre de threads Cargo par suite (défaut : 4)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Affiche le plan d'exécution sans lancer Cargo",
    )
    args = parser.parse_args(argv)

    suites = select_suites(args.only)
    # Tauri (`unleash-gui`, dev-dep de `unleash-daemon`) exige que `apps/gui-renderer/dist` existe.
    (REPO_ROOT / "apps" / "gui-renderer" / "dist").mkdir(parents=True, exist_ok=True)
    env = build_cargo_env(REPO_ROOT)
    results: list[SuiteRunResult] = []
    for idx, suite in enumerate(suites, start=1):
        print(f"[{idx:02d}/{len(suites):02d}] {suite.slug} — {suite.title}", flush=True)
        res = run_extension_suite(
            suite,
            repo_root=REPO_ROOT,
            env=env,
            test_threads=args.test_threads,
            dry_run=args.dry_run,
        )
        print(
            f"        -> {res.status} ({res.passed} passed, {res.failed} failed, {res.ignored} ignored, {res.duration_s:.2f}s)",
            flush=True,
        )
        results.append(res)

    if args.dry_run:
        return 0

    now_iso = datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")
    sha = current_git_sha(REPO_ROOT)
    args.report_dir.mkdir(parents=True, exist_ok=True)
    md_path = args.report_dir / "extensions-tests-report.md"
    json_path = args.report_dir / "extensions-tests-report.json"
    md_path.write_text(
        render_markdown_report(results, git_sha=sha, generated_at=now_iso),
        encoding="utf-8",
    )
    json_path.write_text(
        json.dumps(
            {
                "generated_at": now_iso,
                "git_sha": sha,
                "overall": "PASS" if all(r.status == "PASS" for r in results) else "FAIL",
                "total_passed": sum(r.passed for r in results),
                "total_failed": sum(r.failed for r in results),
                "total_ignored": sum(r.ignored for r in results),
                "suites": [asdict(r) for r in results],
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    print(f"[REPORT] {md_path} & {json_path}", flush=True)
    return 0 if all(r.status == "PASS" for r in results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
