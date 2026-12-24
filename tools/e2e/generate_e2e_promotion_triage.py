#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Triage E2E -> Démo Client (Mandat 180 · Standard OVPT v5.2 · Étage 1).

Classifie 100 % des specs E2E de `apps/gui-renderer/e2e/**/*.spec.ts` en :
- `@qualif-only` : stress, double-clic, RBAC 403, chaos, redteam, graphes invalides, corruption.
- `@qualif+demo` : parcours fonctionnels lisibles préparant les 18 films Démo Client bilingues
  FR/EN de l'Étage 2 (sans RIEN écrire dans `user-journeys/`).

Produit :
- `/Volumes/Home/MacStudioData/demo/unleash/pass5-qualif-e2e/e2e-promotion-matrix.md`
- `/Volumes/Home/MacStudioData/demo/unleash/pass5-qualif-e2e/e2e-demo-catalog.json`
"""
from __future__ import annotations

import json
import re
import sys
from datetime import datetime, timezone
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
E2E_ROOT = REPO_ROOT / "apps" / "gui-renderer" / "e2e"
OUT_ROOT = Path("/Volumes/Home/MacStudioData/demo/unleash/pass5-qualif-e2e")

QUALIF_ONLY_PATTERNS = (
    "viewer-403",
    "403",
    "double-click",
    "clumsy",
    "torture",
    "chaos",
    "invalid-graph",
    "invalid-key",
    "redteam",
    "xss",
    "erreur",
    "incoherences",
    "concurrence",
    "stale",
    "offline",
    "resilience",
    "mutex",
)

STAGE2_DEMO_PLANS = [
    ("UJ-01", "Connexion SSO Keycloak & Tableau de bord Vue d'ensemble", "SSO Login & Overview Dashboard", ["e2e/pass5/01-auth-rbac-viewer-and-shell.spec.ts", "e2e/pass3/01-auth-oidc-cld059-logout.spec.ts"]),
    ("UJ-02", "Création de projet, objectifs & Chat IA multi-modèles", "Project Creation, Goals & Multi-Model AI Chat", ["e2e/pass5/02-overview-projects-utf8-doubleclick-and-chat.spec.ts", "e2e/pass3/07-chat-history-model-picker-ref-export.spec.ts"]),
    ("UJ-03", "Assistant guidé de création de Workflow & exécution 25 étapes", "Guided Workflow Wizard & 25-Step Execution", ["e2e/pass5/03-workflows-25steps-torture-f5-back-3tabs-and-invalid-graph.spec.ts", "e2e/pass3/08-workflows-wizard-reopen-5-steps.spec.ts"]),
    ("UJ-04", "Pause, reprise et pilotage en direct d'un Workflow complexe", "Live Pause, Resume & Complex Workflow Control", ["e2e/pass3/09-workflows-25-steps-fluid-pause-resume.spec.ts"]),
    ("UJ-05", "Orchestration de Missions, échanges et décisions tracées", "Mission Orchestration, Exchanges & Traced Decisions", ["e2e/pass3/11-conversations-missions-exchanges-decisions.spec.ts"]),
    ("UJ-06", "Hiérarchie d'Agents N+2 / N+1 / N & Gouvernance", "N+2 / N+1 / N Agent Hierarchy & Governance", ["e2e/pass3/12-agents-creation-hierarchy-governance.spec.ts"]),
    ("UJ-07", "Base de Connaissances, recherche, indexation & lien Scribe", "Knowledge Studio, Search, Indexing & Scribe Link", ["e2e/pass3/13-knowledge-search-index-discovery-403cap.spec.ts"]),
    ("UJ-08", "Terminaux interactifs, Diff Git & Espaces de travail", "Interactive Terminals, Git Diff & Workspaces", ["e2e/pass3/14-activity-terminals-timeline-backups.spec.ts", "e2e/pass3/18-workspaces-git-diff-integration.spec.ts"]),
    ("UJ-09", "Rapports structurés, comparaison & export Markdown/JSON", "Structured Reports, Comparison & Markdown/JSON Export", ["e2e/pass3/15-reports-create-export-compare.spec.ts"]),
    ("UJ-10", "Atelier Compétences & Rôles versionnés (registre global & projet)", "Skills & Roles Studio (Global & Project Registry)", ["e2e/pass3/16-skills-studio-draft-role-registry.spec.ts"]),
    ("UJ-11", "Connecteurs documentaires & Connecteur natif mandaté Unleash <-> DAM", "Document Connectors & Mandated Unleash <-> DAM Connector", ["e2e/pass5/05-dam-connector-int015-int-t11-live.spec.ts", "e2e/pass3/17-connectors-catalog-setup-scopes.spec.ts"]),
    ("UJ-12", "Gouvernance Sécurité AI-Guard, approbations 1-clic & suspension sujet", "AI-Guard Security Governance, 1-Click Approvals & Subject Suspension", ["e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts", "e2e/pass3/19b-settings-security-guardport-secrets.spec.ts"]),
    ("UJ-13", "Pop dynamique à la volée : burst multi-instances éphémères + Kill-Switch chirurgical", "Dynamic On-the-Fly Pop: Multi-Instance Ephemeral Burst & Surgical Kill-Switch", ["e2e/pass5/06-dynamic-pop-burst-ephemeral-and-persistent-assistant.spec.ts"]),
    ("UJ-14", "Agent Assistant persistant AI-Guard + Unleash : survie F5, session & redémarrage Pod", "Persistent Agent Assistant AI-Guard + Unleash: F5, Session & Pod Restart Survival", ["e2e/pass5/06-dynamic-pop-burst-ephemeral-and-persistent-assistant.spec.ts", "e2e/pass3/20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts"]),
    ("UJ-15", "Fournisseurs Cloud chiffrés : OpenAI, Claude & OpenRouter :free gouverné", "Encrypted Cloud Providers: OpenAI, Claude & Governed OpenRouter :free", ["e2e/pass5/07-providers-4x-and-local-sqlite-cont012.spec.ts", "e2e/pass3/21-provider-openai-gpt-6-luna.spec.ts", "e2e/pass3/22-provider-anthropic-claude-haiku-5-5.spec.ts", "e2e/pass3/23-provider-openrouter-free-only.spec.ts"]),
    ("UJ-16", "Mode Airgap souverain : 0 egress externe, LLM local & blocage Cloud fail-closed", "Sovereign Airgap Mode: Zero External Egress, Local LLM & Fail-Closed Cloud Block", ["e2e/pass5/07-providers-4x-and-local-sqlite-cont012.spec.ts", "e2e/pass3/19a-settings-providers-wizard-overflow-airgap.spec.ts"]),
    ("UJ-17", "Autonomie locale SQLite : sauvegardes vérifiées, restauration & reprise après arrêt", "Local SQLite Autonomy: Verified Backups, Restore & Crash Recovery", ["e2e/pass5/07-providers-4x-and-local-sqlite-cont012.spec.ts", "e2e/pass3/27-local-autonomous-backup-cld077-cont012.spec.ts"]),
    ("UJ-18", "Accessibilité WCAG, palette Cmd+K, thèmes Clair/Sombre & responsive mobile", "WCAG Accessibility, Cmd+K Palette, Light/Dark Themes & Mobile Responsive", ["e2e/pass5/01-auth-rbac-viewer-and-shell.spec.ts", "e2e/pass3/04-shell-a11y-cmdk-theme-responsive.spec.ts"]),
]


def classify_spec(rel_path: str) -> tuple[str, str]:
    lower = rel_path.lower()
    if any(tok in lower for tok in QUALIF_ONLY_PATTERNS):
        return "@qualif-only", "Stress/chaos/RBAC-refus/redteam ou validation négative dédiée à la qualification violente."
    return "@qualif+demo", "Parcours utilisateur nominal valorisable en film Démo Client bilingue FR/EN (Étage 2)."


def main() -> int:
    OUT_ROOT.mkdir(parents=True, exist_ok=True)
    specs = sorted(E2E_ROOT.rglob("*.spec.ts"))
    entries = []
    qualif_only_count = 0
    qualif_demo_count = 0

    for spec in specs:
        rel = spec.relative_to(REPO_ROOT / "apps" / "gui-renderer").as_posix()
        tag, rationale = classify_spec(rel)
        text = spec.read_text(encoding="utf-8", errors="replace")
        silent_guards = len(re.findall(r"if\s*\(\s*await\b[^\n]*\.isVisible\(", text))
        test_skips = len(re.findall(r"\btest\.(?:skip|fixme)\s*\(", text))
        if tag == "@qualif-only":
            qualif_only_count += 1
        else:
            qualif_demo_count += 1
        entries.append(
            {
                "spec": rel,
                "classification": tag,
                "rationale": rationale,
                "suite": rel.split("/")[1] if len(rel.split("/")) > 2 else "root",
                "silentIsVisibleGuards": silent_guards,
                "testSkipCalls": test_skips,
            }
        )

    catalog = {
        "schemaVersion": "ovpt.e2e-demo-catalog.v5.2",
        "product": "OVPT Unleash",
        "stage": "stage1-qualif-only",
        "stage1UserJourneysPolicy": "STRICT_ZERO_FILES_IN_USER_JOURNEYS_UNTIL_STAGE2",
        "generatedAtUtc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "summary": {
            "totalSpecsAudited": len(entries),
            "qualifOnlyCount": qualif_only_count,
            "qualifPlusDemoCount": qualif_demo_count,
            "stage2PlannedBilingualDemos": len(STAGE2_DEMO_PLANS),
        },
        "stage2DemoBlueprints": [
            {
                "demoId": demo_id,
                "titleFr": fr,
                "titleEn": en,
                "sourceSpecs": srcs,
                "targetMode": "OVPT_MODE=demo (Stage 2 ONLY, post FREEZE-7OF7-GREEN.json)",
                "languages": ["fr", "en"],
            }
            for demo_id, fr, en, srcs in STAGE2_DEMO_PLANS
        ],
        "specs": entries,
    }

    (OUT_ROOT / "e2e-demo-catalog.json").write_text(
        json.dumps(catalog, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )

    lines = [
        "# OVPT Unleash — Matrice de Triage E2E → Démo Client (Mandat 180 · v5.2 · Étage 1)",
        "",
        f"- **Date UTC** : `{catalog['generatedAtUtc']}`",
        f"- **Total specs E2E auditées** : `{len(entries)}` (`@qualif+demo`: **{qualif_demo_count}**, `@qualif-only`: **{qualif_only_count}**)",
        "- **Étanchéité Étage 1** : **0 fichier** produit sous `/Volumes/Home/MacStudioData/demo/unleash/user-journeys/` (réservé à l'Étage 2 après `FREEZE-7OF7-GREEN.json`).",
        "",
        "## 1. Plan Directeur des 18 Films Démo Client Bilingues (FR/EN · Étage 2)",
        "",
        "| ID | Titre FR | Titre EN | Specs Sources (`OVPT_MODE=qualif\\|demo`) |",
        "| --- | --- | --- | --- |",
    ]
    for demo_id, fr, en, srcs in STAGE2_DEMO_PLANS:
        lines.append(f"| `{demo_id}` | {fr} | {en} | {', '.join(f'`{s}`' for s in srcs)} |")

    lines.extend(
        [
            "",
            "## 2. Classification Exhaustive des Specs E2E Existantes & Pass 5",
            "",
            "| Spec | Suite | Classification | Gardes `isVisible()` | `test.skip` | Justification |",
            "| --- | --- | --- | ---: | ---: | --- |",
        ]
    )
    for item in entries:
        lines.append(
            f"| `{item['spec']}` | `{item['suite']}` | `{item['classification']}` | "
            f"{item['silentIsVisibleGuards']} | {item['testSkipCalls']} | {item['rationale']} |"
        )

    (OUT_ROOT / "e2e-promotion-matrix.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"OK: {len(entries)} specs triaged ({qualif_demo_count} @qualif+demo, {qualif_only_count} @qualif-only)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
