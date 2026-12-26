#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Auditeur Croisé & Falsifiable 100 % Boutons `6 Maillons` — Pass 6 (M296 Phase B-1 · Standard OVPT v6.0).

Zéro tautologie, zéro exemption `shared-ui`, zéro `"verified": True` hardcodé :
1. Garde anti-mock GLOBALE sur 100 % de `apps/gui-renderer/e2e/**/*.ts` :
   - Interdit tout appel code à `page.route(`, `context.route(`, `routeFromHAR(`, `route.fulfill(`, `vi.mock(`.
2. Lint dur sur `apps/gui-renderer/e2e/pass6/*.ts` :
   - Interdit `test.skip(` / `test.fixme(`,
   - Interdit tout garde silencieux `isVisible()` (positif, négatif `!`, ou `.isVisible(...).catch(`),
   - Interdit `waitForTimeout(` et `humanPause(`,
   - Interdit `.catch(() => {})` / `.catch(() => false)` / `.catch(() => null)` / `.catch(() => ({}))`,
   - Interdit `runKubectl(..., true)` (`allowFail=true` silencieux).
3. Politique médias & HAR sur `pass6-qualif-e2e/` :
   - `0` `.mp4` sous `dev-*`, `0` `.vtt` / `.srt` / `.webm` / `.DS_Store` partout,
   - `videoProbe.subtitleStreams == 0` et `faststartMoovBeforeMdat == true` sur chaque `.mp4` QA,
   - Chaque sonde live dispose d'un `network.har` réel avec `harEntries >= 1`, `0` domaine externe hors
     allowlist sur Airgap / `local-sqlite`, `consoleErrorsCount == 0`, `pageErrorsCount == 0`,
     `unexpectedHttpErrorsCount == 0`, `requestFailedCount == 0`, et `latencyMetrics.p95Ms >= 0`.
4. Validation structurée non-tautologique des `6 Maillons` sur chaque `buttonProof` :
   - M1 (`layer1_front`), M2 (`layer2_network`), M3 (`layer3_persistence`),
   - M4 (`layer4_audit_vlogs` : `totalHits >= 1`, `correlationId` valide, `secretLeaks == 0`),
   - M5 (`layer5_ui_f5` : témoin DOM non-toast, `f5ReloadExecuted == true`, `f5TimestampUtc >= layer1.observedTimestampUtc`),
   - M6 (`layer6_session2` : `session2ContextId != session1ContextId`, statut cohérent avec `expectedOutcome`).
5. Résolution sans passe-droit `shared-ui` :
   - Graphe d'imports ES inverse rapide (`os.path.normpath`, zéro tempête `stat()` SMB) reliant chaque
     composant partagé aux espaces métier qui l'importent réellement + aux tests interactifs Vitest.
   - Échoue (`exit 1`) si `unverified_buttons > 0`, `toast_only_assertions > 0`, erreur 6 Maillons,
     violation média/HAR, ou espace actif sans `buttonProof` 6 Maillons valide en `--require-live-probes`.
"""
from __future__ import annotations

import datetime as dt
import json
import os
import re
import sys
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

REPO_ROOT = Path(__file__).resolve().parents[2]
GUI_SRC = REPO_ROOT / "apps" / "gui-renderer" / "src"
E2E_ROOT = REPO_ROOT / "apps" / "gui-renderer" / "e2e"
PASS6_DIR = E2E_ROOT / "pass6"
OUT_ROOT = Path("/Volumes/Home/MacStudioData/demo/unleash/pass6-qualif-e2e")

BUTTON_OPEN_RE = re.compile(r"<(?:Button|button|ActionButton)\b")
IMPORT_RE = re.compile(
    r"""(?:(?:import|export)\s+[^'"]*?\s+from\s+["']([^"']+)["']|\bimport\s*\(\s*["']([^"']+)["']\s*\))"""
)
INTERACTIVE_TEST_RE = re.compile(
    r"(?:\.click\s*\(|\bfireEvent\.(?:click|submit|change|keyDown)\s*\(|\buser\.(?:click|keyboard|type|press|tab)\s*\(|\bonPress\b)"
)
ASSERTION_TEST_RE = re.compile(r"\bexpect\s*\(")

MOCK_CALL_RE = re.compile(
    r"\b(?:(?:page|context)\.route(?:FromHAR)?\s*\(|route\.fulfill\s*\(|vi\.(?:fn|mock)\s*\(|jest\.fn\s*\()"
)
SILENT_GUARD_RE = re.compile(
    r"(?:if\s*\(\s*!?\s*\(?\s*await\b[^\n]*\.isVisible\(|\.isVisible\([^\n]*\)\.catch\s*\()"
)
TEST_SKIP_RE = re.compile(r"\btest\.(?:skip|fixme)\s*\(")
WAIT_TIMEOUT_RE = re.compile(r"(?:\.waitForTimeout\s*\(|\bhumanPause\s*\()")
EMPTY_CATCH_RE = re.compile(
    r"\.catch\s*\(\s*\(\s*\)\s*=>\s*(?:\{\s*\}|\(\s*\{\s*\}\s*\)|false|null|undefined|''|\"\")\s*\)"
)
ALLOW_FAIL_TRUE_RE = re.compile(r"\brunKubectl\s*\([^)]*,\s*true\s*\)")

TOAST_ONLY_RE = re.compile(
    r"^(?:toast|snackbar|notification)(?:\s+(?:seul|only|uniquement|affich[ée]))?[\s.!]*$",
    re.IGNORECASE,
)
DOM_STATE_TOKENS = (
    "dom",
    "visible",
    "heading",
    "modal",
    "row",
    "count",
    "disabled",
    "tab",
    "panel",
    "navig",
    "receipt",
    "state",
    "form",
    "list",
    "table",
    "badge",
    "input",
    "filter",
    "drawer",
    "aria-pressed",
    "data-theme",
    "rendered",
    "closed",
    "hidden",
    "dismissed",
    "toggled",
    "banner",
    "chart",
    "version",
    "v1",
    "v2",
)
GENERIC_PERSIST_FILLERS = {"ok", "pass", "passed", "true", "verified", "done", "http 200", "n/a", "none"}
INVALID_CORRELATION_PLACEHOLDERS = {"", "none", "null", "n/a", "na", "todo", "fake", "dummy", "unknown", "placeholder"}

VALID_METHODS = {"GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "WS", "SSE", "CLI"}
VALID_BACKEND_KINDS = {"sqlite", "k8s", "dam", "session-store", "guard", "aifm-aiguard"}
VALID_VLOGS_SOURCES = {"victoria-logs", "local-ndjson-audit"}
VALID_S2_OUTCOMES = {
    "authorized_visible",
    "unauthorized_403_401",
    "anti_enumeration_404",
    "isolated_workspace_verified",
}

SPACE_SPEC_MAP = {
    "App.tsx": ("shell", "e2e/pass6/01-auth-rbac-viewer-and-shell.spec.ts"),
    "RemoteAuthGate.tsx": ("auth-gate", "e2e/pass6/01-auth-rbac-viewer-and-shell.spec.ts"),
    "TopBar.tsx": ("topbar", "e2e/pass6/01-auth-rbac-viewer-and-shell.spec.ts"),
    "GlobalHealthPill.tsx": ("topbar", "e2e/pass6/01-auth-rbac-viewer-and-shell.spec.ts"),
    "CommandPalette.tsx": ("shell", "e2e/pass6/01-auth-rbac-viewer-and-shell.spec.ts"),
    "ShellNavigation.tsx": ("shell", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Overview": ("overview", "e2e/pass6/02-projects-chat-hostile-battery-and-offline.spec.ts"),
    "Chat": ("chat", "e2e/pass6/02-projects-chat-hostile-battery-and-offline.spec.ts"),
    "Workflow": ("workflows", "e2e/pass6/03-workflows-25steps-cycle-and-r5-barb2-185.spec.ts"),
    "Automation": ("workflows", "e2e/pass6/03-workflows-25steps-cycle-and-r5-barb2-185.spec.ts"),
    "Mission": ("missions", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Agent": ("agents", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Hierarchy": ("agents", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Knowledge": ("knowledge", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Terminal": ("activity", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Backup": ("activity", "e2e/pass6/07-providers-via-unleash-and-local-sqlite-restore-cld077.spec.ts"),
    "Report": ("reports", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Diff": ("reports", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Studio": ("skills", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Skill": ("skills", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Connector": ("connectors", "e2e/pass6/05-dam-connector-r5-barb2-188-live.spec.ts"),
    "Workspace": ("workspaces", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Provider": ("settings-providers", "e2e/pass6/07-providers-via-unleash-and-local-sqlite-restore-cld077.spec.ts"),
    "profileCreation": ("settings-providers", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Guard": ("settings-security", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Secret": ("settings-security", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Budget": ("settings-budgets", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Maintenance": ("settings-system", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "Display": ("settings-system", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
    "RemoteAccess": ("settings-system", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts"),
}

REQUIRED_LIVE_PROOF_SPACES = {
    "auth-gate",
    "topbar",
    "shell",
    "overview",
    "chat",
    "workflows",
    "missions",
    "agents",
    "knowledge",
    "activity",
    "reports",
    "skills",
    "connectors",
    "workspaces",
    "settings-providers",
    "settings-security",
    "settings-budgets",
    "settings-system",
}


def map_file_to_space_and_spec(rel_path: str) -> tuple[str, str]:
    base = Path(rel_path).name
    for prefix, mapped in SPACE_SPEC_MAP.items():
        if prefix in base or prefix in rel_path:
            return mapped
    return ("shared-ui", "e2e/pass6/04-all-12-spaces-interactive-audit-and-guard-suspend.spec.ts")


def _parse_iso8601(raw: Any) -> dt.datetime | None:
    if not isinstance(raw, str) or not raw.strip():
        return None
    text = raw.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = dt.datetime.fromisoformat(text)
    except ValueError:
        return None
    return parsed if parsed.tzinfo is not None else None


def _is_internal_host(host: str) -> bool:
    h = host.strip().lower()
    return (
        h in ("localhost", "127.0.0.1", "::1")
        or h.endswith(".k8s.home.arpa")
        or h.endswith(".ovpt.localhost")
        or h.endswith(".ovpt.test")
        or h.endswith(".svc.cluster.local")
    )


def _strip_comment_lines(text: str) -> list[tuple[int, str]]:
    out: list[tuple[int, str]] = []
    in_block = False
    for idx, line in enumerate(text.splitlines(), start=1):
        s = line.strip()
        if in_block:
            if "*/" in s:
                in_block = False
            continue
        if s.startswith("/*"):
            if "*/" not in s:
                in_block = True
            continue
        if not s or s.startswith("//") or s.startswith("*"):
            continue
        # Strip trailing // comment when outside quotes (best-effort)
        code = re.sub(r"\s//.*$", "", line)
        out.append((idx, code))
    return out


def lint_e2e_and_pass6(
    *,
    e2e_root: Path = E2E_ROOT,
    pass6_dir: Path = PASS6_DIR,
) -> dict[str, Any]:
    counts = {
        "page_route_mocks": 0,
        "silent_isvisible_guards": 0,
        "test_skip_count": 0,
        "wait_for_timeout_count": 0,
        "empty_catch_count": 0,
        "allow_fail_true_count": 0,
    }
    errors: list[str] = []

    if e2e_root.exists():
        for ts_file in sorted(e2e_root.rglob("*.ts")):
            rel = ts_file.relative_to(e2e_root).as_posix()
            for lineno, code in _strip_comment_lines(ts_file.read_text(encoding="utf-8", errors="ignore")):
                if MOCK_CALL_RE.search(code):
                    counts["page_route_mocks"] += 1
                    errors.append(f"{rel}:{lineno}: appel mock/interception interdit ({code.strip()[:90]})")

    if not pass6_dir.exists():
        errors.append(f"Répertoire Pass 6 introuvable : {pass6_dir}")
        return {**counts, "errors": errors}

    for ts_file in sorted(pass6_dir.glob("*.ts")):
        text = ts_file.read_text(encoding="utf-8", errors="ignore")
        for lineno, code in _strip_comment_lines(text):
            if SILENT_GUARD_RE.search(code):
                counts["silent_isvisible_guards"] += 1
                errors.append(f"pass6/{ts_file.name}:{lineno}: garde silencieux isVisible() interdit")
            if TEST_SKIP_RE.search(code):
                counts["test_skip_count"] += 1
                errors.append(f"pass6/{ts_file.name}:{lineno}: test.skip/fixme interdit")
            if WAIT_TIMEOUT_RE.search(code):
                counts["wait_for_timeout_count"] += 1
                errors.append(f"pass6/{ts_file.name}:{lineno}: waitForTimeout/humanPause interdit")
            if EMPTY_CATCH_RE.search(code):
                counts["empty_catch_count"] += 1
                errors.append(f"pass6/{ts_file.name}:{lineno}: catch silencieux interdit")
            if ALLOW_FAIL_TRUE_RE.search(code):
                counts["allow_fail_true_count"] += 1
                errors.append(f"pass6/{ts_file.name}:{lineno}: runKubectl(..., true) silencieux interdit")

    return {**counts, "errors": errors}


def build_import_graph_and_vitest_coverage(
    gui_src: Path, repo_root: Path
) -> tuple[dict[Path, list[str]], dict[Path, list[str]]]:
    """Construit en une passe rapide (`os.path.normpath`) :
    - `vitest_coverage[src_path]` -> tests interactifs Vitest réels couvrant `src_path`,
    - `host_spaces[src_path]` -> espaces métier réels important `src_path` (résout `shared-ui` sans passe-droit).
    """
    gui_root = Path(os.path.realpath(gui_src))
    repo_real = Path(os.path.realpath(repo_root))
    all_files = {
        Path(os.path.normpath(p))
        for p in gui_root.rglob("*")
        if p.suffix in (".ts", ".tsx") and p.is_file()
    }

    def resolve_rel(importer: Path, spec: str) -> Path | None:
        if not spec.startswith("."):
            return None
        base = Path(os.path.normpath(os.path.join(str(importer.parent), spec)))
        for cand in (
            base,
            base.with_suffix(".tsx"),
            base.with_suffix(".ts"),
            base / "index.tsx",
            base / "index.ts",
        ):
            if cand in all_files:
                return cand
        return None

    reverse_importers: dict[Path, set[Path]] = {}
    interactive_tests: set[Path] = set()
    for src_file in sorted(all_files):
        text = src_file.read_text(encoding="utf-8", errors="ignore")
        for match in IMPORT_RE.finditer(text):
            spec = match.group(1) or match.group(2)
            if not spec:
                continue
            target = resolve_rel(src_file, spec)
            if target is not None:
                reverse_importers.setdefault(target, set()).add(src_file)
        if "/__tests__/" in src_file.as_posix() and ".test." in src_file.name:
            if INTERACTIVE_TEST_RE.search(text) and ASSERTION_TEST_RE.search(text):
                interactive_tests.add(src_file)

    vitest_cov: dict[Path, list[str]] = {}
    host_spaces: dict[Path, list[str]] = {}
    for src_file in sorted(all_files):
        if "/__tests__/" in src_file.as_posix():
            continue
        found_tests: set[str] = set()
        found_spaces: set[str] = set()
        frontier = {src_file}
        visited = {src_file}
        for _depth in range(6):
            next_frontier: set[Path] = set()
            for node in frontier:
                for imp in reverse_importers.get(node, ()):
                    if imp in interactive_tests:
                        found_tests.add(imp.name)
                    elif "/__tests__/" not in imp.as_posix() and "/test/" not in imp.as_posix():
                        rel_imp = (
                            imp.relative_to(repo_real).as_posix()
                            if imp.is_relative_to(repo_real)
                            else imp.as_posix()
                        )
                        sp, _ = map_file_to_space_and_spec(rel_imp)
                        if sp != "shared-ui":
                            found_spaces.add(sp)
                    if imp not in visited:
                        visited.add(imp)
                        next_frontier.add(imp)
            frontier = next_frontier
            if not frontier:
                break
        if found_tests:
            vitest_cov[src_file] = sorted(found_tests)
        if found_spaces:
            host_spaces[src_file] = sorted(found_spaces)

    return vitest_cov, host_spaces


def _is_toast_only_text(text: str) -> bool:
    cleaned = text.strip()
    if not cleaned:
        return True
    if TOAST_ONLY_RE.match(cleaned):
        return True
    low = cleaned.lower()
    if "toast" in low and not any(tok in low for tok in DOM_STATE_TOKENS):
        return True
    return False


def validate_six_layer_button_proof(bp: Any, *, probe_context: dict[str, Any] | None = None) -> tuple[bool, bool, list[str]]:
    """Valide une preuve `Pass6ButtonProof` sur les 6 Maillons sans tautologie.
    Retourne `(is_valid, is_toast_only, errors)`.
    """
    errors: list[str] = []
    toast_only = False
    if not isinstance(bp, dict):
        return False, True, ["buttonProof doit être un objet JSON"]

    bid = str(bp.get("buttonId") or "<sans-id>")

    # M1 — Front S1
    l1 = bp.get("layer1_front")
    t1: dt.datetime | None = None
    if not isinstance(l1, dict):
        errors.append(f"{bid}: layer1_front manquant ou non-objet")
    else:
        if not str(l1.get("action") or "").strip():
            errors.append(f"{bid}: layer1_front.action vide")
        if not str(l1.get("selectorOrTestId") or "").strip():
            errors.append(f"{bid}: layer1_front.selectorOrTestId vide")
        t1 = _parse_iso8601(l1.get("observedTimestampUtc"))
        if t1 is None:
            errors.append(f"{bid}: layer1_front.observedTimestampUtc ISO-8601 invalide")

    # M2 — Réseau
    l2 = bp.get("layer2_network")
    l2_path = ""
    if not isinstance(l2, dict):
        errors.append(f"{bid}: layer2_network manquant ou non-objet")
    else:
        method = str(l2.get("method") or "").upper()
        l2_path = str(l2.get("path") or "").strip()
        status = l2.get("status")
        latency = l2.get("latencyMs")
        if method not in VALID_METHODS:
            errors.append(f"{bid}: layer2_network.method invalide ({method!r})")
        if not l2_path:
            errors.append(f"{bid}: layer2_network.path vide")
        if not isinstance(status, int) or isinstance(status, bool):
            errors.append(f"{bid}: layer2_network.status doit être un entier")
        if not isinstance(latency, (int, float)) or isinstance(latency, bool) or latency < 0:
            errors.append(f"{bid}: layer2_network.latencyMs invalide ({latency!r})")

    # M3 — Persistance / Effet Matériel Direct
    l3 = bp.get("layer3_persistence")
    if not isinstance(l3, dict):
        errors.append(f"{bid}: layer3_persistence manquant ou non-objet")
    else:
        bk = str(l3.get("backendKind") or "")
        op = str(l3.get("verificationOp") or "").strip()
        witness = str(l3.get("observedWitness") or "").strip()
        if bk not in VALID_BACKEND_KINDS:
            errors.append(f"{bid}: layer3_persistence.backendKind invalide ({bk!r})")
        if not op:
            errors.append(f"{bid}: layer3_persistence.verificationOp vide")
        if not witness or witness.lower() in GENERIC_PERSIST_FILLERS:
            errors.append(f"{bid}: layer3_persistence.observedWitness vide ou tautologique ({witness!r})")
        if "/api/v1/command/" in l2_path and len(witness) < 8:
            errors.append(f"{bid}: commande mutative {l2_path} exige un témoin persistance détaillé")

    # M4 — Audit & VictoriaLogs NDJSON corrélé (`0` secret)
    l4 = bp.get("layer4_audit_vlogs")
    if not isinstance(l4, dict):
        errors.append(f"{bid}: layer4_audit_vlogs manquant ou non-objet")
    else:
        src = str(l4.get("source") or "")
        q = str(l4.get("query") or "").strip()
        hits = l4.get("totalHits")
        corr = str(l4.get("correlationId") or "").strip()
        leaks = l4.get("secretLeaks")
        if src not in VALID_VLOGS_SOURCES:
            errors.append(f"{bid}: layer4_audit_vlogs.source invalide ({src!r})")
        if not q:
            errors.append(f"{bid}: layer4_audit_vlogs.query vide")
        if not isinstance(hits, int) or isinstance(hits, bool) or hits < 1:
            errors.append(f"{bid}: layer4_audit_vlogs.totalHits doit être >= 1 (got {hits!r})")
        if len(corr) < 6 or corr.lower() in INVALID_CORRELATION_PLACEHOLDERS:
            errors.append(f"{bid}: layer4_audit_vlogs.correlationId invalide ou factice ({corr!r})")
        if leaks != 0:
            errors.append(f"{bid}: layer4_audit_vlogs.secretLeaks != 0 ({leaks!r})")

    # M5 — UI dérivée non-toast + F5 APRÈS l'action
    l5 = bp.get("layer5_ui_f5")
    if not isinstance(l5, dict):
        errors.append(f"{bid}: layer5_ui_f5 manquant ou non-objet")
        toast_only = True
    else:
        dom_w = str(l5.get("derivedDomWitness") or "")
        post_f5_w = str(l5.get("postF5DomWitness") or "")
        f5_exec = l5.get("f5ReloadExecuted")
        t5 = _parse_iso8601(l5.get("f5TimestampUtc"))
        if _is_toast_only_text(dom_w):
            toast_only = True
            errors.append(f"{bid}: layer5_ui_f5.derivedDomWitness est toast-only ou vide ({dom_w!r})")
        if _is_toast_only_text(post_f5_w):
            toast_only = True
            errors.append(f"{bid}: layer5_ui_f5.postF5DomWitness est toast-only ou vide ({post_f5_w!r})")
        if f5_exec is not True:
            errors.append(f"{bid}: layer5_ui_f5.f5ReloadExecuted doit être true")
        if t5 is None:
            errors.append(f"{bid}: layer5_ui_f5.f5TimestampUtc ISO-8601 invalide")
        elif t1 is not None and t5 < t1:
            errors.append(
                f"{bid}: VIOLATION ordre temporel F5 ({l5.get('f5TimestampUtc')}) < action ({l1.get('observedTimestampUtc')})"
            )

    # M6 — Isolation Multi-Acteurs Session 2 (distinct BrowserContext)
    l6 = bp.get("layer6_session2")
    if not isinstance(l6, dict):
        errors.append(f"{bid}: layer6_session2 manquant ou non-objet")
    else:
        c1 = str(l6.get("session1ContextId") or "").strip()
        c2 = str(l6.get("session2ContextId") or "").strip()
        role = str(l6.get("actorRole") or "").strip()
        outcome = str(l6.get("expectedOutcome") or "")
        obs_st = l6.get("observedStatus")
        obs_w = str(l6.get("observedWitness") or "").strip()
        if not c1 or not c2 or c1 == c2:
            errors.append(f"{bid}: layer6_session2 exige deux contextes distincts ({c1!r} vs {c2!r})")
        if not role:
            errors.append(f"{bid}: layer6_session2.actorRole vide")
        if outcome not in VALID_S2_OUTCOMES:
            errors.append(f"{bid}: layer6_session2.expectedOutcome invalide ({outcome!r})")
        if not isinstance(obs_st, int) or isinstance(obs_st, bool):
            errors.append(f"{bid}: layer6_session2.observedStatus doit être un entier")
        else:
            if outcome == "unauthorized_403_401" and obs_st not in (401, 403):
                errors.append(f"{bid}: layer6_session2 unauthorized attend 401/403 (got {obs_st})")
            elif outcome == "anti_enumeration_404" and obs_st not in (403, 404):
                errors.append(f"{bid}: layer6_session2 anti_enumeration attend 403/404 (got {obs_st})")
            elif outcome in ("authorized_visible", "isolated_workspace_verified") and obs_st != 200:
                errors.append(f"{bid}: layer6_session2 {outcome} attend 200 (got {obs_st})")
        if not obs_w or obs_w.lower() in GENERIC_PERSIST_FILLERS:
            errors.append(f"{bid}: layer6_session2.observedWitness vide ou tautologique ({obs_w!r})")

    # Croisement avec le probeDoc parent (M1 strict)
    if probe_context is not None:
        for fld in ("consoleErrorsCount", "pageErrorsCount", "unexpectedHttpErrorsCount", "requestFailedCount"):
            if int(probe_context.get(fld) or 0) > 0:
                errors.append(f"{bid}: sonde parente en erreur M1 ({fld}={probe_context.get(fld)})")

    return len(errors) == 0, toast_only, errors


def audit_media_and_har(out_root: Path) -> tuple[list[str], int]:
    """Vérifie la politique médias (`0` .mp4 sous `dev-*`, `0` .vtt/.srt/.webm/.DS_Store)
    et les fichiers `.har` (0 domaine externe sur Airgap/local-sqlite).
    """
    errors: list[str] = []
    har_checked = 0
    if not out_root.exists():
        return errors, har_checked

    for f in sorted(out_root.rglob("*")):
        if not f.is_file():
            continue
        rel = f.relative_to(out_root).as_posix()
        top_env = rel.split("/", 1)[0].lower()
        name = f.name
        if name == ".DS_Store" or name.endswith((".vtt", ".srt", ".webm")):
            errors.append(f"Média/artéfact interdit sous pass6-qualif-e2e : {rel}")
        if top_env.startswith("dev-") and name.endswith(".mp4"):
            errors.append(f"VIOLATION video:off sur dev-* : fichier .mp4 interdit détecté ({rel})")

    for har_path in sorted(out_root.rglob("network.har")):
        har_checked += 1
        rel = har_path.relative_to(out_root).as_posix()
        top_env = rel.split("/", 1)[0].lower()
        is_airgap_or_local = "airgap" in top_env or "local-sqlite" in top_env
        try:
            har_doc = json.loads(har_path.read_text(encoding="utf-8"))
        except Exception as exc:
            errors.append(f"HAR illisible {rel}: {exc}")
            continue
        entries = (har_doc.get("log") or {}).get("entries") or []
        if not isinstance(entries, list) or len(entries) < 1:
            errors.append(f"HAR vide (0 entrée) : {rel}")
            continue
        if is_airgap_or_local:
            bad_hosts: set[str] = set()
            for entry in entries:
                u = str((entry.get("request") or {}).get("url") or "")
                if u.startswith(("http://", "https://")):
                    h = urlparse(u).hostname or ""
                    if not _is_internal_host(h):
                        bad_hosts.add(h)
            if bad_hosts:
                errors.append(
                    f"VIOLATION HAR anti-egress Airgap dans {rel} : hôtes externes {sorted(bad_hosts)}"
                )
    return errors, har_checked


def collect_live_evidence(out_root: Path = OUT_ROOT) -> dict[str, Any]:
    probes: list[dict[str, Any]] = []
    valid_proofs_by_space: dict[str, list[dict[str, Any]]] = {}
    all_button_proofs: list[dict[str, Any]] = []
    invalid_proof_errors: list[str] = []
    probe_errors: list[str] = []
    toast_only_proofs: list[dict[str, Any]] = []
    dom_envs_by_label: dict[str, set[str]] = {}
    total_dom = 0
    envs: set[str] = set()

    if out_root.exists():
        for probe_file in sorted(out_root.rglob("*.probes.json")):
            data = json.loads(probe_file.read_text(encoding="utf-8"))
            probes.append(data)
            env_name = str(data.get("envProfile") or "")
            spec_slug = str(data.get("specSlug") or probe_file.stem)
            if env_name:
                envs.add(env_name)
            total_dom += int(data.get("domControlsHarvested") or 0)

            for fld in ("consoleErrorsCount", "pageErrorsCount", "unexpectedHttpErrorsCount", "requestFailedCount"):
                val = int(data.get(fld) or 0)
                if val > 0:
                    probe_errors.append(f"{env_name}/{spec_slug}: {fld}={val} (attendu 0)")

            if ("airgap" in env_name.lower() or "local-sqlite" in env_name.lower()) and int(
                data.get("externalNetworkCount") or 0
            ) > 0:
                probe_errors.append(
                    f"{env_name}/{spec_slug}: externalNetworkCount={data.get('externalNetworkCount')} en mode Airgap/local"
                )

            lat = data.get("latencyMetrics") or {}
            if not isinstance(lat, dict) or lat.get("p95Ms") is None or int(lat.get("sampleCount") or 0) < 1:
                probe_errors.append(f"{env_name}/{spec_slug}: latencyMetrics.p95Ms absent ou 0 échantillon")

            if not env_name.lower().startswith("dev-") and data.get("videoFile"):
                vp = data.get("videoProbe") or {}
                if vp.get("subtitleStreams") != 0 or vp.get("faststartMoovBeforeMdat") is not True:
                    probe_errors.append(
                        f"{env_name}/{spec_slug}: videoProbe non conforme (ST={vp.get('subtitleStreams')}, faststart={vp.get('faststartMoovBeforeMdat')})"
                    )

            for bp in data.get("buttonProofs") or []:
                rec = {**bp, "_env": env_name, "_spec": spec_slug}
                all_button_proofs.append(rec)
                ok, is_toast, errs = validate_six_layer_button_proof(bp, probe_context=data)
                if is_toast:
                    toast_only_proofs.append(rec)
                if ok:
                    sp = str(bp.get("space") or "")
                    if sp:
                        valid_proofs_by_space.setdefault(sp, []).append(rec)
                else:
                    invalid_proof_errors.extend(f"{env_name}/{spec_slug}: {e}" for e in errs)

        for dom_file in sorted(out_root.rglob("dom-inventory.json")):
            d = json.loads(dom_file.read_text(encoding="utf-8"))
            env_name = str(d.get("envProfile") or "")
            for ctrl in d.get("controls") or []:
                for cand in (ctrl.get("ariaLabel"), ctrl.get("label"), ctrl.get("text"), ctrl.get("testId")):
                    val = str(cand or "").strip()
                    if val and env_name:
                        dom_envs_by_label.setdefault(val.lower(), set()).add(env_name)

    media_errors, har_checked = audit_media_and_har(out_root)
    return {
        "probes": probes,
        "all_button_proofs": all_button_proofs,
        "valid_proofs_by_space": valid_proofs_by_space,
        "invalid_proof_errors": invalid_proof_errors,
        "probe_errors": probe_errors,
        "media_errors": media_errors,
        "har_files_checked": har_checked,
        "toast_only_proofs": toast_only_proofs,
        "dom_envs_by_label": dom_envs_by_label,
        "total_dom": total_dom,
        "envs": sorted(envs),
    }


def extract_button_label(tsx_stem: str, lines: list[str], lineno: int) -> tuple[str, str | None]:
    snippet = " ".join(lines[lineno - 1 : min(len(lines), lineno + 10)])
    tid_m = re.search(r'data-testid="([^"]+)"', snippet)
    aria_m = re.search(r'aria-label="([^"]+)"', snippet)
    text_m = re.search(r">([^<>{}\n]{2,60})</(?:Button|button|ActionButton)>", snippet)
    test_id = tid_m.group(1) if tid_m else None
    if aria_m:
        return aria_m.group(1).strip(), test_id
    if text_m and text_m.group(1).strip():
        return text_m.group(1).strip(), test_id
    if test_id:
        return test_id, test_id
    return f"{tsx_stem}:L{lineno}", test_id


def audit_button_coverage(
    *,
    repo_root: Path = REPO_ROOT,
    gui_src: Path = GUI_SRC,
    e2e_root: Path = E2E_ROOT,
    pass6_dir: Path = PASS6_DIR,
    out_root: Path = OUT_ROOT,
    strict_probes: bool = False,
    required_spaces: set[str] | None = None,
) -> tuple[int, dict[str, Any]]:
    lint = lint_e2e_and_pass6(e2e_root=e2e_root, pass6_dir=pass6_dir)
    evidence = collect_live_evidence(out_root)
    vitest_cov, host_spaces_map = build_import_graph_and_vitest_coverage(gui_src, repo_root)

    gui_real = Path(os.path.realpath(gui_src))
    repo_real = Path(os.path.realpath(repo_root))

    buttons: list[dict[str, Any]] = []
    idx = 0
    for tsx in sorted(gui_real.rglob("*.tsx")):
        norm_tsx = Path(os.path.normpath(tsx))
        rel = norm_tsx.relative_to(repo_real).as_posix() if norm_tsx.is_relative_to(repo_real) else norm_tsx.as_posix()
        if "/__tests__/" in rel or "/test/" in rel:
            continue
        lines = norm_tsx.read_text(encoding="utf-8").splitlines()
        raw_space, spec_file = map_file_to_space_and_spec(rel)
        resolved_vitest = vitest_cov.get(norm_tsx, [])
        resolved_hosts = host_spaces_map.get(norm_tsx, []) if raw_space == "shared-ui" else [raw_space]

        candidate_proofs: list[dict[str, Any]] = []
        for sp in resolved_hosts:
            candidate_proofs.extend(evidence["valid_proofs_by_space"].get(sp, []))

        for lineno, line in enumerate(lines, start=1):
            for _m in BUTTON_OPEN_RE.finditer(line):
                idx += 1
                label, test_id = extract_button_label(norm_tsx.stem, lines, lineno)
                norm_label = label.lower()
                norm_tid = test_id.lower() if test_id else ""

                direct_bp_ids = sorted(
                    {
                        str(bp.get("buttonId"))
                        for bp in candidate_proofs
                        if (
                            (norm_tid and norm_tid in json.dumps(bp, ensure_ascii=False).lower())
                            or (
                                not norm_label.startswith(norm_tsx.stem.lower() + ":l")
                                and norm_label in str(bp.get("label", "")).lower()
                            )
                        )
                    }
                )
                space_bp_ids = sorted({str(bp.get("buttonId")) for bp in candidate_proofs})
                live_dom_envs = sorted(
                    evidence["dom_envs_by_label"].get(norm_label, set())
                    | (evidence["dom_envs_by_label"].get(norm_tid, set()) if norm_tid else set())
                )

                has_vitest = len(resolved_vitest) > 0
                has_direct_live = len(direct_bp_ids) > 0
                has_space_live = len(space_bp_ids) > 0
                has_dom_live = len(live_dom_envs) > 0

                # Zéro passe-droit `shared-ui` : un composant partagé doit être importé par au moins
                # un espace réel qui dispose d'une preuve 6 Maillons valide + test interactif Vitest.
                if strict_probes:
                    verified = has_direct_live or (has_vitest and has_space_live)
                else:
                    verified = has_direct_live or (has_vitest and (raw_space != "shared-ui" or len(resolved_hosts) > 0))

                if has_direct_live:
                    mode = "live-6maillons-direct+vitest" if has_vitest else "live-6maillons-direct"
                elif has_vitest and has_dom_live and has_space_live:
                    mode = "vitest-interactive+live-dom+space-6maillons"
                elif has_vitest and has_space_live:
                    mode = "vitest-interactive+space-6maillons"
                elif has_vitest and not strict_probes and (raw_space != "shared-ui" or len(resolved_hosts) > 0):
                    mode = "vitest-interactive-offline"
                else:
                    mode = "UNVERIFIED"

                buttons.append(
                    {
                        "buttonId": f"BTN-P6-{idx:04d}",
                        "sourceFile": rel,
                        "line": lineno,
                        "space": raw_space,
                        "resolvedHostSpaces": resolved_hosts,
                        "label": label,
                        "testId": test_id,
                        "specFile": spec_file,
                        "verificationMode": mode,
                        "matchedDirectLiveProofIds": direct_bp_ids,
                        "matchedSpaceLiveProofIds": space_bp_ids,
                        "matchedLiveDomEnvs": live_dom_envs,
                        "matchedVitestTests": resolved_vitest,
                        "verified": verified,
                    }
                )

    unverified = sum(1 for b in buttons if not b["verified"])
    toast_only = len(evidence["toast_only_proofs"])
    req_sp = required_spaces if required_spaces is not None else REQUIRED_LIVE_PROOF_SPACES
    missing_live_spaces = (
        sorted(sp for sp in req_sp if not evidence["valid_proofs_by_space"].get(sp))
        if strict_probes
        else []
    )
    valid_proof_ids = sorted(
        {str(bp.get("buttonId")) for bps in evidence["valid_proofs_by_space"].values() for bp in bps}
    )

    matrix = {
        "schemaVersion": "ovpt.buttons-e2e-proof-matrix.v6.0-6maillons",
        "product": "OVPT Unleash",
        "generatedAtUtc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "summary": {
            "total_tsx_buttons": len(buttons),
            "verified_buttons": len(buttons) - unverified,
            "unverified_buttons": unverified,
            "toast_only_assertions": toast_only,
            "page_route_mocks": lint["page_route_mocks"],
            "silent_isvisible_guards": lint["silent_isvisible_guards"],
            "test_skip_count": lint["test_skip_count"],
            "wait_for_timeout_count": lint["wait_for_timeout_count"],
            "empty_catch_count": lint["empty_catch_count"],
            "allow_fail_true_count": lint["allow_fail_true_count"],
            "live_probes_collected": len(evidence["probes"]),
            "har_files_checked": evidence["har_files_checked"],
            "live_valid_6maillons_button_proofs": len(valid_proof_ids),
            "live_valid_6maillons_proof_ids": valid_proof_ids,
            "invalid_6maillons_proof_errors": len(evidence["invalid_proof_errors"]),
            "probe_gate_errors": len(evidence["probe_errors"]),
            "media_har_errors": len(evidence["media_errors"]),
            "live_dom_controls_harvested": evidence["total_dom"],
            "missing_required_live_spaces": missing_live_spaces,
            "environments_executed": evidence["envs"],
        },
        "buttons": buttons,
    }

    all_errors = [
        *lint["errors"],
        *evidence["media_errors"],
        *evidence["probe_errors"],
        *evidence["invalid_proof_errors"],
    ]
    failed = bool(
        all_errors
        or unverified > 0
        or toast_only > 0
        or (strict_probes and (not evidence["probes"] or missing_live_spaces or evidence["har_files_checked"] == 0))
    )
    return (1 if failed else 0), {
        "matrix": matrix,
        "errors": all_errors,
        "lint": lint,
        "missing_live_spaces": missing_live_spaces,
    }


def main(argv: list[str] | None = None) -> int:
    args = sys.argv[1:] if argv is None else argv
    strict_probes = "--require-live-probes" in args
    out_root = OUT_ROOT
    if "--out-root" in args:
        pos = args.index("--out-root")
        out_root = Path(args[pos + 1])

    rc, result = audit_button_coverage(out_root=out_root, strict_probes=strict_probes)
    matrix = result["matrix"]
    s = matrix["summary"]

    for err in result["errors"]:
        print(f"ERROR: {err}", file=sys.stderr)
    if strict_probes and s["live_probes_collected"] == 0:
        print(f"ERROR: Aucune sonde live *.probes.json trouvée sous {out_root}", file=sys.stderr)
    if result["missing_live_spaces"]:
        print(
            f"ERROR: Espaces sans buttonProof 6 Maillons valide : {', '.join(result['missing_live_spaces'])}",
            file=sys.stderr,
        )
    if s["unverified_buttons"] > 0:
        sample = [b for b in matrix["buttons"] if not b["verified"]][:10]
        print(
            f"ERROR: {s['unverified_buttons']} bouton(s) TSX non vérifié(s) : "
            + ", ".join(f"{b['sourceFile']}:{b['line']}" for b in sample),
            file=sys.stderr,
        )

    out_root.mkdir(parents=True, exist_ok=True)
    (out_root / "buttons-e2e-proof-matrix.json").write_text(
        json.dumps(matrix, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )

    by_space: dict[str, dict[str, int]] = {}
    for b in matrix["buttons"]:
        entry = by_space.setdefault(b["space"], {"total": 0, "verified": 0, "unverified": 0})
        entry["total"] += 1
        if b["verified"]:
            entry["verified"] += 1
        else:
            entry["unverified"] += 1

    md_lines = [
        "# OVPT Unleash — Matrice Croisée 100 % Boutons & Parcours Prouvés `6 Maillons` (Pass 6 · v6.0)",
        "",
        f"- **Date UTC** : `{matrix['generatedAtUtc']}`",
        f"- **Schéma** : `{matrix['schemaVersion']}` (audit croisé falsifiable — zéro tautologie, zéro exemption `shared-ui`)",
        f"- **Total boutons TSX (`apps/gui-renderer/src/**/*.tsx`)** : **{s['total_tsx_buttons']}**",
        f"- **`verified_buttons`** : **`{s['verified_buttons']}`** · **`unverified_buttons`** : **`{s['unverified_buttons']}`**",
        f"- **`toast_only_assertions`** : **`{s['toast_only_assertions']}`**",
        f"- **Lint strict** : `page_route_mocks={s['page_route_mocks']}`, `silent_isvisible_guards={s['silent_isvisible_guards']}`, `test_skip={s['test_skip_count']}`, `waitForTimeout={s['wait_for_timeout_count']}`, `empty_catch={s['empty_catch_count']}`, `allowFail_true={s['allow_fail_true_count']}`",
        f"- **Preuves live 6 Maillons valides** : **`{s['live_valid_6maillons_button_proofs']}`** ({', '.join(f'`{x}`' for x in s['live_valid_6maillons_proof_ids'])})",
        f"- **Sondes / HAR / Contrôles DOM** : `{s['live_probes_collected']}` sondes · `{s['har_files_checked']}` HAR · `{s['live_dom_controls_harvested']}` contrôles DOM",
        f"- **Environnements exécutés** : {', '.join(f'`{e}`' for e in s['environments_executed']) if s['environments_executed'] else '_aucun_'}",
        "",
        "| Espace | Boutons TSX | Vérifiés | Non vérifiés |",
        "| --- | ---: | ---: | ---: |",
    ]
    for sp in sorted(by_space):
        md_lines.append(
            f"| `{sp}` | {by_space[sp]['total']} | {by_space[sp]['verified']} | {by_space[sp]['unverified']} |"
        )

    (out_root / "buttons-and-flows-matrix.md").write_text("\n".join(md_lines) + "\n", encoding="utf-8")

    if rc == 0:
        print(
            f"OK: {s['verified_buttons']}/{s['total_tsx_buttons']} TSX buttons 6-Maillons cross-verified "
            f"(unverified={s['unverified_buttons']}, toast_only={s['toast_only_assertions']}, "
            f"mocks={s['page_route_mocks']}, har={s['har_files_checked']}, "
            f"valid_6m_proofs={s['live_valid_6maillons_button_proofs']})"
        )
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
