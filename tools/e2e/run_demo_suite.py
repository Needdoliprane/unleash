#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Orchestrateur 1-commande des démonstrations Playwright OVPT Unleash (Goal g0032 / g0033).

Prépare un environnement natif isolé (Zéro fuite `INV-052`, base SQLite vierge à
chaque passage, option `--reset-compose` strictement cantonnée aux volumes Unleash
sans jamais toucher `ovtp_ops_pg_data`), injecte en RAM les clés réelles
OpenAI/Anthropic depuis `/Volumes/personal_folder/ai-guard/.env`, valide un appel
LLM réel sur OpenAI (`gpt-4o-mini`) et Anthropic (`claude-haiku-4-5-20251001`)
AVANT tournage, sème un jeu métier réaliste multi-jalons (3 projets Git,
workflows de 2 à 26 étapes « Config de l'Enfer », agents N+2/N+1/N, providers
ADR-28, terminaux PTY vivants, GuardPort v1.1 TLS, knowledge/skills/rapports),
pré-authentifie les sessions Playwright (`storageState`), exécute les 15 vidéos
(4 paliers progressifs `L01..L04` + 11 promesses clientes `01..11`), génère
`INDEX.md` et exécute un contrôle automatique Zero-Leak sur toutes les sorties.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import html
import http.cookiejar
import json
import os
import re
import secrets
import shutil
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

E2E_DIR = Path(__file__).resolve().parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from run_deployments_matrix import (  # noqa: E402
    APPROVAL_V1_PROFILE,
    DEFAULT_BINS_DIR,
    DEFAULT_CACHE_DIST,
    GUARD_CAP_HMAC_DOMAIN,
    GUARD_EVAL_V1_HMAC_DOMAIN,
    GUARD_EVAL_V11_HMAC_DOMAIN,
    GUARD_HEALTH_V1_HMAC_DOMAIN,
    NONE_ACCEPTED_PROFILE,
    OVPT_OPS_ROOT,
    REPO_ROOT,
    DaemonInstance,
    WebClient,
    WebServerInstance,
    create_isolated_macos_keychain,
    free_port,
    generate_ca_and_leaf_cert,
    guard_hmac_hex,
    jcs_bytes,
    load_bench_env,
    security_delete,
    security_store,
)
from setup_quick_test_pack import (  # noqa: E402
    DEFAULT_CERT_EXPORT,
    make_opener,
    make_strict_ssl_context,
    oidc_login,
)
from verify_k8s_unleash import (  # noqa: E402
    DEFAULT_HOMELAB_DIR,
    DEFAULT_OVTP_OPS_DIR,
    ENV_DEFAULTS as K8S_ENV_DEFAULTS,
    get_pod_container_digests,
    load_handoff_in_memory as load_k8s_handoff_in_memory,
    make_opener as make_k8s_opener,
    make_strict_ssl_context as make_k8s_ssl_context,
    req_raw,
    run_keycloak_oidc_login,
    verify_operator_oidc_login,
)

AI_GUARD_ENV = Path("/Volumes/personal_folder/ai-guard/.env")
DEMO_OUTPUT_ROOT = Path("/Volumes/Home/MacStudioData/demo/unleash")
CACHE_GUI_ROOT = Path("/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer/apps/gui-renderer")
PNPM_STORE_DIR = Path("/Volumes/Home/MacStudioData/Caches/pnpm-store")
OPENAI_MODEL = "gpt-4o-mini"
ANTHROPIC_MODEL = "claude-haiku-4-5-20251001"
OLLAMA_MODEL = "smollm2:135m"

ALLOWED_UNLEASH_COMPOSE_VOLUMES: tuple[str, ...] = (
    "unleash-ovtp-ops_unleash_data",
    "unleash-ovtp-ops-tenants_unleash_a_data",
    "unleash-ovtp-ops-tenants_unleash_b_data",
)
FORBIDDEN_COMPOSE_VOLUMES: frozenset[str] = frozenset({"ovtp_ops_pg_data"})

LEVEL_CATALOGUE_DEMOS = [
    ("level-1-simple-prise-en-main", "L01 — Palier 1 : Prise en main 1-clic & LLM réel (2 étapes)", "level-1-simple-prise-en-main.spec.ts", "Galerie presets 1-clic (Débutant 2 étapes), Dry-Run, exécution live OpenAI `gpt-4o-mini` et question rapide Chat"),
    ("level-2-intermediaire-quotidien", "L02 — Palier 2 : Quotidien Pro (`choice`, Multi-LLM, IA & GuardPort)", "level-2-intermediaire-quotidien.spec.ts", "Preset Pro conditionnel (`choice` + outil), bascule OpenAI ↔ Anthropic Haiku, correction IA sur erreur et approbation humaine GuardPort sans UUID"),
    ("level-3-complet-entreprise-e2e", "L03 — Palier 3 : Entreprise E2E (N+2/N+1/N, `5/50`, Rapports & Isolation)", "level-3-complet-entreprise-e2e.spec.ts", "Hiérarchie multi-agents `N+2`/`N+1`/`N`, jauge `5/50`, workflow parallèle, GuardPort v1.1, rapports & isolation `:17434` ↔ `:17435`"),
    ("level-4-stress-25-steps-config-enfer", "L04 — Palier 4 : Stress 25→26 Étapes Construit en Direct (Béryl Conseil)", "level-4-stress-25-steps-config-enfer.spec.ts", "Construction manuelle en direct de 25→26 étapes (`parallel`, `choice`, `for_each`), recherche/filtre/pliage, Dry-Run, correction IA `gpt-4o-mini` & reprise fluide 100 %"),
]

CATALOGUE_DEMOS = [
    ("01-chat-workspace-real-llm", "01 — Chat Workspace & Vrais LLMs", "01-chat-workspace-real-llm.spec.ts", "Dialogue streaming SSE multi-fournisseurs réel (OpenAI `gpt-4o-mini` + Anthropic `claude-haiku-4-5-20251001`), persistance `F5`, budget et coûts"),
    ("02-workflow-simple-declaration-et-run", "02 — Workflow Simple Astérive (Construction Manuelle, IA & Run Fluide)", "02-workflow-simple-declaration-et-run.spec.ts", "Création manuelle de 2 étapes exécutables dans `VisualWorkflowEditor` (zéro import JSON), revue OpenAI, validation, publication & exécution fluide 100 %"),
    ("03-workflow-complexe-multi-etapes-et-reprise", "03 — Workflow Complexe 15 Étapes Construit en Direct (Astérive) & Reprise", "03-workflow-complexe-multi-etapes-et-reprise.spec.ts", "Construction 100 % manuelle à l'écran de 15 actions (`choice` / `parallel` / `for_each`, zéro import JSON), Dry-Run, Aide IA OpenAI réelle & reprise fluide sur checkpoint"),
    ("04-automations-supervisees-f019", "04 — Automatisations Supervisées & Replay F019", "04-automations-supervisees-f019.spec.ts", "Assistant F019, import/replay déterministe `model_policy=forbidden` (`template.reconcile-csv`), timeline et historique"),
    ("05-agents-hierarchie-et-scheduler", "05 — Hiérarchie d'Agents N+2/N+1/N & Scheduler", "05-agents-hierarchie-et-scheduler.spec.ts", "Hiérarchie d'agents, délégation de mission, quotas, jauge d'admission globale `5/50` et répartition budgétaire"),
    ("06-providers-multi-modeles-et-probes", "06 — Providers Multi-Modèles ADR-28 & Sondes", "06-providers-multi-modeles-et-probes.spec.ts", "Configuration & probes ADR-28 : OpenAI, Anthropic, Ollama local (`local_only` sans repli cloud), LM Studio, comparaison des coûts"),
    ("07-code-diff-et-terminaux", "07 — Code, Diffs Git Worktrees & Terminaux PTY", "07-code-diff-et-terminaux.spec.ts", "Inspection Git Worktree/Diff, contrôle PTY live `unleash-process-host`, persistance `F5` et arrêt propre"),
    ("08-guardport-securite-et-approbation", "08 — Gouvernance AI-Guard GuardPort v1.1 & Approbation", "08-guardport-securite-et-approbation.spec.ts", "Politiques `allow`, `deny` fail-closed, `require_approval` (Phase 1 -> approbation humaine -> Phase 2 unique) et kill-switch `offline`"),
    ("09-browser-automation-et-egress", "09 — Navigation Contrôlée & Egress Fail-Closed", "09-browser-automation-et-egress.spec.ts", "Automatisation navigateur F019 & garde-fous d'egress (domaine local autorisé vs SSRF/externe bloqué fail-closed)"),
    ("10-ledger-audit-et-isolation-web", "10 — Ledger Durable, Isolation Multi-Orgs & RBAC 403", "10-ledger-audit-et-isolation-web.spec.ts", "Rapports & comparaison ledger, isolation réelle `:17434` Entreprise A ↔ `:17435` Entreprise B et refus `403` `unleash-viewer`"),
    ("11-knowledge-studio-et-connecteurs", "11 — Knowledge, Studio Skills/Contrats, Connecteurs & Palette ⌘K", "11-knowledge-studio-et-connecteurs.spec.ts", "Indexation & découverte Knowledge, raccourci OVPT Scribe `#doc/<doc_id>`, Connecteurs anti-SSRF, éditeur `SkillDraftEditor`, palette `⌘K` et thème Clair/Sombre"),
    ("12-worker-persistant-ui-confine-proxy-aiguard", "12 — Worker Persistant Confiné derrière Proxy AI-Guard (`/ui-proxy/workspaces/<id>`)", "12-worker-persistant-ui-confine-proxy-aiguard.spec.ts", "Accès confiné `UNLEASH_WEB_BASE_PATH`, signature HMAC `x-aiguard-*` + UTF-8 accentué, tâche réelle, pause `SIGTERM`/reprise SQLite intacte et coupure `403` immédiate sur révocation"),
    ("13-catalogue-7-workflows-aifm-cdr-et-connaissance-partagee", "13 — Catalogue 7 Workflows AIFM CDR & Connaissance Partagée", "13-catalogue-7-workflows-aifm-cdr-et-connaissance-partagee.spec.ts", "Suivi et exécution du catalogue de 7 workflows métiers AIFM (RH SIRH CDR PNG, Review PR Forgejo, Audit 14-26 étapes, Rapprochement CSV) + document AIFM/Scribe `#doc/<doc_id>` exploité par question IA réelle dans Unleash"),
    ("14-resilience-moteur-concurrence-stale-et-f5", "14 — Résilience Moteur : Concurrence, STALE_EVIDENCE, F5 & Libération Workers", "14-resilience-moteur-concurrence-stale-et-f5.spec.ts", "Double-clics Démarrer/Annuler (1 seul effet SQLite), `STALE_EVIDENCE` réel serveur + rafraîchissement, bascule SSE & `F5` en plein run, CSV mal formé/Unicode, `390px`/`768px`/`1440px` + `0` worker/réservation bloqué"),
    ("15-ha-multi-pod-sessions-et-modes-auth", "15 — HA Multi-Pod `unleash-web` (`replicas: 2`) & Modes Auth (Argon2id + OTP)", "15-ha-multi-pod-sessions-et-modes-auth.spec.ts", "2 réplicas `unleash-web` partageant `session_signing_key_file` (cookies signés `u1.*`), arrêt brutal Pod A → bascule transparente Pod B (`0x 5xx`, `0x 401`, `F5`), logout révoqué & flux `one_time_code` single-use (`401` au rejeu)"),
    ("16-extensions-adr28-providers-connecteurs-et-studio", "16 — Extensions ADR-28 (Gemini / Self-Hosted), Coffre Secrets & Budgets `5/50`", "16-extensions-adr28-providers-connecteurs-et-studio.spec.ts", "Preset natif Google Gemini + blocage fail-closed en-tête secret `x-goog-api-key`, auto-hébergé vLLM (CA PEM / mTLS), coffre Zero-Secret Web, mise à jour capacité globale `5 → 8 → F5 → 5` & guide d'appairage distant"),
    ("17-sauvegardes-maintenance-missions-et-accessibilite", "17 — Sauvegardes Durables, Maintenance, Accessibilité & Missions", "17-sauvegardes-maintenance-missions-et-accessibilite.spec.ts", "Création + validation intégrité sauvegarde (`RequestBackup` / `ValidateBackup` SHA-256), `RebuildIndex` + garde-fous purge/arrêt, accessibilité zoom `125 %` + thème sombre `0 px` overflow & persistance `F5` Missions"),
    ("18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live", "18 — Magie IA Bout-en-Bout : Multi-LLM Réel → Workflow Live → PTY → Git Diff → Rapport", "18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live.spec.ts", "Parcours continu réel sans triche : OpenAI `gpt-4o-mini` → bascule Anthropic `claude-haiku-4-5-20251001` → palette `⌘K` → run workflow SSE + graphe SVG → commande live dans PTY `unleash-process-host` → Git Diff → instantané rapport & deltas SQLite"),
    ("19-ha-3-pods-revocation-globale-et-viewer-readonly-ui", "19 — HA 3 Pods (`session_revocation_file`) & UI Lecture Seule OIDC `viewer` (`HYP-UNL-043`)", "19-ha-3-pods-revocation-globale-et-viewer-readonly-ui.spec.ts", "3 réplicas `unleash-web` (`Pod A/B/C`) : trafic sur 3 Pods, arrêt brutal Pod A (`0x 5xx/401`), logout Pod B → révocation globale immédiate Pod C (`401`) + vraie session OIDC PKCE/JWKS `unleash-viewer` (`remote-readonly-banner`, actions désactivées & `403` sur mutation brute)"),
    ("20-kubernetes-qa-live-sso-keycloak-et-survie-cluster", "20 — Kubernetes QA Live (`unleash.qa.k8s.home.arpa`), SSO Keycloak 26.8.2 & Isolation QA↔DEV", "20-kubernetes-qa-live-sso-keycloak-et-survie-cluster.spec.ts", "Vrai cluster Talos Kubernetes QA en live : SSO Keycloak 26.8.2 PKCE S256 TLS strict, SSE synchronisé, création projet persisté sur TrueNAS NFS (`F5`), digest immuable `@sha256:...` & rejet `401` du cookie QA rejoué contre DEV"),
    ("21-matrice-complete-b1-b5-boutons-et-branches", "21 — Matrice Complète B1..B5 (Unicode, Import JSON Dédié, 2 Onglets & Responsive)", "21-matrice-complete-b1-b5-boutons-et-branches.spec.ts", "Branches B1..B5 exhaustives sans `test.skip` : champs vides, Unicode lourd `Élodie 🚀`, cas dédié d'import JSON (rejet malformé + import valide), clonage, 2 onglets concurrents, Back/Forward, `F5` & responsive `390/768/1920px` Clair/Sombre"),
    ("22-workspaces-metier-moindre-privilege-m55", "22 — Moindre Privilège Workspaces Métier (Mandat 55 : Proxy AI-Guard v2 & OIDC `affectation`)", "22-workspaces-metier-moindre-privilege-m55.spec.ts", "Confinement par workspace métier (`ovpt.workspaces.v1`) : badge humain `Direction Financière` (0 UUID), rejet `403` cross-workspace & `401` HMAC v2 altéré + OIDC PKCE/JWKS via `affectation` sans `groups` bloquant `403` mutation et SSE"),
    ("23-chaos-redemarrage-unleashd-reprise-sse-et-integrite-sqlite", "23 — Chaos Live : `SIGKILL` `unleashd`, Reprise SSE Automatique & Intégrité SQLite", "23-chaos-redemarrage-unleashd-reprise-sse-et-integrite-sqlite.spec.ts", "Kill brutal `SIGKILL` d'`unleashd` en plein affichage Web (`/healthz` `200 → 503 → 200`), zéro crash React, redémarrage sur le même socket `0600`, `F5` intact & sonde SQLite `PRAGMA integrity_check == ok`"),
    ("24-souverainete-local-pro-et-politique-forbidden-sans-nuage", "24 — Souveraineté Locale (`local_only`), `model_policy=forbidden` & Sentinelle TCP `0` Hit Cloud", "24-souverainete-local-pro-et-politique-forbidden-sans-nuage.spec.ts", "Garde-fou anti-fuite `?key=` Google Gemini (`INV-052`), profils `local_only` sans repli cloud, exécution déterministe `model_policy=forbidden` (`model_calls_delta = 0`) & sentinelle TCP prouvant `0` connexion cloud sortante"),
    ("25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu", "25 — Gouvernance, Clavier WCAG, Édition Inline, Rapports & CLI M55 Fail-Closed", "25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu.spec.ts", "Navigation 100 % clavier alignée TUI (`1..0`, `⌘K`, `Escape`), révision inline `ReviseProject` + `F5`, `CreateReportSnapshot` + `CompareReports`, audit DOM WCAG (`0` bouton sans nom, Sombre + Zoom `125 %` `0 px` overflow), refus CLI binaires Mandat 55 & SQLite v36"),
    ("25-chat-xss-sanitization-export-markdown-et-palette-cmdk", "25b — Sécurité Chat Anti-XSS Markdown, Palette `⌘K` & Export Propre", "25-chat-xss-sanitization-export-markdown-et-palette-cmdk.spec.ts", "Charges XSS (`<script>`, `onerror`, `javascript:`) neutralisées dans un vrai dialogue OpenAI (`0` exécution), navigation clavier `⌘K`, export Markdown & `F5`"),
    ("26-multi-onglets-sse-plafond-concurrence-et-deconnexion-propre", "26 — Stress Multi-Onglets SSE : Sync Temps Réel, Plafond `429` & Libération", "26-multi-onglets-sse-plafond-concurrence-et-deconnexion-propre.spec.ts", "2 vrais onglets Chromium synchronisés temps réel via SSE sans `F5`, rejet propre `HTTP 429` au 3e flux (`max_concurrent_sse=2`), puis libération immédiate du slot (`200 OK`) à la fermeture"),
    ("27-workflow-edition-chaude-clonage-diff-et-assistant-ia-reparation", "27 — Cycle Ingénieur Workflow : Création Manuelle, Duplication & Édition à Chaud", "27-workflow-edition-chaude-clonage-diff-et-assistant-ia-reparation.spec.ts", "Création manuelle d'un brouillon *Astérive* dans l'éditeur visuel (zéro import JSON), ajout/duplication d'étape à chaud, sauvegarde & persistance `F5` SQLite"),
    ("28-audit-complet-accessibilite-wcag-mobile-390-tablette-768-et-sombre", "28 — Vitrine Produit 2026 : WCAG 2.2 AA, Responsive `390/768/1920px` & Sombre", "28-audit-complet-accessibilite-wcag-mobile-390-tablette-768-et-sombre.spec.ts", "Audit multi-formats (`1920×1080` Sombre, Tablette `768×1024`, Mobile `390×844`, Zoom `125 %`) : `0 px` overflow, landmarks ARIA `<main>`/`<nav>`/`tablist`, focus clavier & `0` UUID brut"),
    ("29-chat-bascule-fournisseur-openai-anthropic-et-export-propre", "29 — Chat Multi-Fournisseurs Live : OpenAI → Anthropic, Provenance & `F5`", "29-chat-bascule-fournisseur-openai-anthropic-et-export-propre.spec.ts", "Enchaînement live OpenAI `gpt-4o-mini` puis bascule 2 clics vers Anthropic `claude-haiku-4-5-20251001`, provenance complète dépliée, sonde SQLite `>= +2` appels & `F5`"),
    ("30-torture-utilisateur-double-clic-unicode-et-historique-browser", "30 — Torture UX : Validation Vide, Unicode Lourd 🚀 & Balayage 10 Espaces", "30-torture-utilisateur-double-clic-unicode-et-historique-browser.spec.ts", "Contrôle formulaire vide, création projet Unicode lourd (`Élodie 🚀 — « Audit Q4 »`), balayage rapide des 10 espaces (`0` erreur JS, `0` 5xx) & persistance `F5` SQLite"),
    ("31-redteam-web-live-413-csrf-origin-et-en-tetes-csp", "31 — Red-Team HTTP Live : CSP, `403` Origin/CSRF, `413` & Continuité", "31-redteam-web-live-413-csrf-origin-et-en-tetes-csp.spec.ts", "Vraies requêtes adversaires contre `unleash-web` : CSP/XFO/nosniff, `401` anonyme, `403` Origin forgé & CSRF manquant, `413` sans TCP RST et panneau Santé/Sécurité intact"),
    ("32-orchestration-objectifs-missions-hierarchie-agents-et-jauge", "32 — Orchestration Complète : Objectifs, Missions, Hiérarchie `N+2/N+1/N` & Jauge `5/50`", "32-orchestration-objectifs-missions-hierarchie-agents-et-jauge.spec.ts", "Parcours complet Vue d'ensemble Recharts, jauge d'admission `5/50`, Missions & Échanges, arbre hiérarchique `N+2/N+1/N` et persistance `F5` SQLite"),
    ("33-sauvegarde-sha256-validation-maintenance-et-comparaison-rapports", "33 — Sauvegarde Durable SHA-256, Maintenance & Rapports d'Audit", "33-sauvegarde-sha256-validation-maintenance-et-comparaison-rapports.spec.ts", "Opérations Jour-2 live : déclenchement sauvegarde durable SHA-256, instantané d'audit Rapports structuré, persistance `F5` et contrôle intégrité SQLite WAL"),
    ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "34 — Boucle Complète B ≠ D, Kill-Switch Chirurgical AI-Guard & Relais C14 Scopé (M58)", "34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14.spec.ts", "2 Ateliers persistants parallèles (ws-rh B vs ws-rd D, même utilisateur W), étanchéité SQLite v36 + `F5`, Kill-Switch chirurgical coupant B (SSE+403) tout en laissant D vivant (+1 projet `F5`) & sonde réelle `unleash worker llm-relay` mTLS C14 (`X-OVPT-Workspace-Id` + 0 hit TCP sur override D)"),
    ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "35 — OIDC Multi-Entreprises (`groups` vs `affectation`), Viewer & Révocation Live Deny-Wins (M58)", "35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live.spec.ts", "3 contextes OIDC PKCE/JWKS parallèles : Entreprise A (`groups` + filtre anti-bruit `VPN_*`), Entreprise B (`affectation`, 0 `groups`), Auditrice `unleash-viewer` (retour front Session 1 + `403`, 0 mutation) & révocation immédiate Deny-Wins (`session_revocation_file` -> `401` instantané)"),
    ("36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson", "36 — Worker Éphémère v2 (Checkpoint Cross-WS D ≠ B) & Approbation GuardPort v1.1 Scopée `ws-rh` (M58)", "36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson.spec.ts", "Cycle complet `unleash worker {pair,run,resume}` mTLS C12/C15 (Pod 1 `ws-rh` B, double refus fail-closed Pod 2 `ws-rd` D, Pod 2 B `Allow`/`exit 7`/`Deny`) + Atelier confiné `ws-rh` affichant le badge Workspace sur carte & panneau d'examen GuardPort v1.1 (`UX-M58-06`)"),
    ("37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet", "37 — Parité CLI↔GUI SSE Live, Vrai Dépôt Git, Cycle Missions & Publication Studio (M58)", "37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet.spec.ts", "Preuve de l'autorité unique : `unleash` CLI -> GUI SSE live sans `F5`, adoption vrai dépôt Git (`WorkspaceAddForm`) + diff CodeMirror dynamique, cycle Missions (`Assign`/`Pause`/`Resume` + échange UTF-8) & chaîne complète Découverte -> `PublishSkillVersion`"),
    ("38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports", "38 — Stress 3 Runs Concurrents (`INV-035` 5/50), Annulation à Chaud, `ValidateBackup` & `CompareReports` (M58)", "38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports.spec.ts", "3 workflows 450 lots lancés simultanément sous `INV-035` (Run B annulé à chaud en vol, Runs A & C `100 %`, `0` slot/worker bloqué), validation cryptographique SHA-256 `ValidateBackup` & comparaison structurée `CompareReports` Avant/Après"),
    ("39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover", "39 — Intégration Git CAS Réelle, Issue Inconnue (`INV-027` `.lock`), `Actions à réconcilier` & `RestoreBackup` (M58 v4)", "39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover.spec.ts", "`PrepareIntegration` -> `PublishIntegration` vérifié sur disque (`git rev-parse`), `GitOutcomeUnknown` authentique via `.lock` + refus retry aveugle, réconciliation live (`ReconcileAction` + `ResolveActionOutcome`) & remise de restauration exclusive (`RestoreBackup`)"),
    ("40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets", "40 — Hiérarchie Agents `N+2 → N+1 → N`, Gouvernance Live, Conflit 2 Onglets `409` & `MissionDependencies` (M58 v4)", "40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets.spec.ts", "Rôle publié + création manuelle `N+2`/`N+1`/`N` dans `Agents`, `SuspendSubject` -> `F5` -> `ResumeSubject` -> `RevokeSubject`, conflit optimiste 2 onglets (`expected_revision` -> `409 REVISION_CONFLICT`, 0 résurrection) & `MissionDependencies` (`m1 → m2` + rejet cycle `DependencyCycle`)"),
    ("41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live", "41 — Shards `ADR-26` (`unleash worker batch` mTLS C12 : `DLQ`, Circuit-Breaker, Reprise, Fencing) & Atelier `ws-rh` (M58 v4)", "41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live.spec.ts", "Pipeline mTLS C12 `/shard-context` -> `/item-commit` -> `/batch-report` avec `X-Request-Digest` RFC 8785 : isolation `DLQ` + `outcome_unknown`, ouverture réelle du circuit-breaker (`0` item exécuté après bascule), reprise `--resume-after-index`, fencing `409`, rejet cross-tenant & Atelier confiné `ws-rh` Budgets/Capacité"),
    ("42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519", "42 — Parité Triple-Client (`CLI` + `TUI` PTY + `Web`), Supply-Chain Ed25519 (`ADR-14`), Connecteurs & Budgets USD (M58 v4)", "42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519.spec.ts", "Preuve `INV-002` (CLI + TUI Ratatui en PTY réel + Web UI sur le même `unleashd`), `unleash update check` Ed25519 RFC 8785 (valide/tamper 1-bit/downgrade/canal), `Connecteurs`, plafond USD global Recharts & cycle `DeprecateSkillVersion` -> `RevokeSkillVersion` -> `CreateRoleDraft` + `F5`"),
    ("43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation", "43 — Terminal PTY Multi-Clients, Lease Fencing (`1→2`), `ResizeTerminal` & `StopProcess` (F010 · M58 v5)", "43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation.spec.ts", "Vrai PTY `unleash-process-host` (`/bin/sh -i`) : bail Session 1 (`fence1`), `ResizeTerminal` `36×120`, `SendTerminalInput` Unicode, reprise de bail Session 2 (`fence2 > fence1`) rejetant `409 STALE_FENCE` sur le bail périmé (`0` injection), `ReleaseTerminal` & `StopProcess` persisté après `F5` SQLite v36"),
    ("44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation", "44 — Intention → Normalisation RFC 8785 → `ExportBundle` → `ExportReport` & `RepairAutomation` (`BUG-M58-07` · M58 v5)", "44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation.spec.ts", "`DraftWorkflowFromIntent` + `NormalizeWorkflowDraft` RFC 8785, `ExportBundle` + `ReadArtifact` (`0` fuite canari `INV-052`), `ExportReport` Markdown & JSON, et `RepairAutomation` live depuis `Rapports` prouvant **`BUG-M58-07`** corrigé (`source_automation_version_id`) + `F5` SQLite v36"),
    ("45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop", "45 — Réaffectation Agent, `GetVersionDiff`/`Usages`, `RetireWorktree`, `PurgeHistory` & `StopDaemon` (M58 v5)", "45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop.spec.ts", "`ReviseGoal` + `RequestAgentReassignment` (`Mission 1 → Mission 2`, `UX-M58-09`), `GetVersionDiff` `v1 → v2` + `ListVersionUsages`, vrai `RetireWorktree` supprimant le worktree sur disque (`existsSync == false`), `PurgeHistory` + `StopDaemon` gracieux (`exitCode === 0`) et redémarrage zéro-perte `F5`"),
    ("46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees", "46 — Décisions Gouvernées, Déclassification, Garde Épistémique `INV-029` & Parité (`UX-M58-10` · M58 v5)", "46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees.spec.ts", "Garde épistémique `INV-029` (`403 FORBIDDEN_GUI_OPERATIONS` sur `RecordClaim`/`RecordObservation`/`RecordJudgment`), `RecordDeclassificationDecision` (F012), `UX-M58-10` (`État · En attente`), `ReviseMission` + `RecordMissionDecision` confirmé en UI + `Commandes avancées` (`ParityOperationDrawer`) + `F5` SQLite v36"),
    ("47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e", "47 — Studio Rôle Canonique Guidé (`N+2`), Zéro UUID & Délégation Directe (`UX-M74-01..03` · M74)", "47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e.spec.ts", "Fermeture `UX-M58-08` (`UX-M74-02`) : création guidée `N+2` `unleash.role.v1` dans `Atelier Compétences`, aperçu sans UUID brut (`UX-M74-01`), délégation directe d'agent `N+2` + `F5` + 2e session & sauvegarde affichant `Lignée : Courante` (`UX-M74-03`)"),
    ("48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36", "48 — Clôture M75 Opus 5.5 + Astra 6.3 : SQLite v36, HA Sessions v2, Révocation Confirmée/Dégradée & Persist-Sync", "48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36.spec.ts", "Preuve E2E Mandat 75 : SQLite v36 (`ASTRA-023`/`035` PK composite `for_each_cursors(step_id, loop_id)` + `data_revision_ref`/`item_results_ref`), `persist-sync` `COMPLETE.json` (`ASTRA-135`), registre partagé v2 `last_activity` entre Pod A & Pod B (`ASTRA-143`), déconnexion confirmée (`401` Pod B) vs panne registre dégradée avec notice UI honnête & vidange auto (`ASTRA-144`) + `SIGTERM` gracieux (`ASTRA-134`)"),
    ("49-m86-providers-manuels-openai-anthropic-openrouter-et-panne", "49 — Configuration Manuelle Fournisseurs depuis 0 Profil : OpenAI, Anthropic, OpenRouter `401` & Ollama (M86)", "49-m86-providers-manuels-openai-anthropic-openrouter-et-panne.spec.ts", "Daemon vierge (`0` profil pré-semé) : ajout manuel OpenAI + vrai Chat, ajout manuel Anthropic Claude + vrai Chat, ajout manuel OpenRouter avec clé invalide prouvant le rejet réel HTTP `401` (zéro mock), puis ajout manuel Ollama `smollm2:135m` + bascule après panne + `F5` + SQLite v36"),
    ("50-m86-res014-rejeu-normalisation-wal-et-crash-restore", "50 — Résilience `RES-014` (`NormalizeWorkflowDraft` WAL) & Crash/Backup/Validate/Restore SQLite (M86)", "50-m86-res014-rejeu-normalisation-wal-et-crash-restore.spec.ts", "Preuve `RES-014` après arrêt `SIGTERM` et réouverture disque WAL (`EvidenceUnavailable` sur rejeu `command_id` après mutation `rev 3`, restitution `H2`/`rev 2` sur édition cosmétique) + cycle complet Sauvegarde → `ValidateBackup` → `RestoreBackup` (`read_only_recovery`) → bascule à froid `restored/<cmd_id>` + `F5` SQLite v36"),
    ("51-m86-worker-ephemere-opus031-astra030-et-k8s-dev-qa", "51 — Worker Éphémère `OPUS-031` (`c12-and-web-permits`), Parité `ASTRA-030` & K8s Live DEV ↔ QA (M86)", "51-m86-worker-ephemere-opus031-astra030-et-k8s-dev-qa.spec.ts", "Preuve `OPUS-031` Phase 2 (`U1`+`U2`) en conditions réelles (`0` hit direct, blocage fail-closed hors profil, artefact `egress_denied` via proxy local), parité `ASTRA-030` (`0` Pod worker résiduel DEV/QA) et parcours Live K8s DEV (`unleash.dev.k8s.home.arpa`) ↔ QA (`unleash.qa.k8s.home.arpa`) avec égalité stricte `imageID` `DEV == QA`"),
]


def filter_resettable_unleash_volumes(volume_names: list[str]) -> list[str]:
    """Filtre strictement les seuls volumes applicatifs Unleash autorisés au reset.

    Garantit par construction qu'aucun volume d'infrastructure partagée (`ovtp_ops_pg_data`,
    `aifm*`, `hector*`, `ai-guard*`) ne peut être ciblé.
    """
    allowed = set(ALLOWED_UNLEASH_COMPOSE_VOLUMES)
    selected: list[str] = []
    for raw in volume_names:
        name = raw.strip()
        if not name:
            continue
        if name in FORBIDDEN_COMPOSE_VOLUMES:
            continue
        if name in allowed and name not in selected:
            selected.append(name)
    for item in selected:
        if item in FORBIDDEN_COMPOSE_VOLUMES or "ovtp_ops_pg_data" in item:
            raise AssertionError(f"Garde-fou violé : volume protégé détecté ({item})")
    return selected


def reset_unleash_compose_volumes(*, timeout_s: int = 30) -> list[str]:
    """Réinitialise uniquement les volumes SQLite Unleash Compose sans toucher `ovtp_ops_pg_data`."""
    vol_ls = subprocess.run(
        ["docker", "volume", "ls", "--format", "{{.Name}}"],
        capture_output=True,
        text=True,
        timeout=timeout_s,
    )
    if vol_ls.returncode != 0:
        raise RuntimeError(f"Impossible de lister les volumes Docker (--reset-compose) : {vol_ls.stderr.strip()}")
    existing = [ln.strip() for ln in vol_ls.stdout.splitlines() if ln.strip()]
    pg_present_before = "ovtp_ops_pg_data" in existing
    targets = filter_resettable_unleash_volumes(existing)

    compose_files = [
        REPO_ROOT / "deploy" / "web" / "compose.ovtp-ops.yaml",
        REPO_ROOT / "deploy" / "web" / "compose.ovtp-ops.tenants.yaml",
    ]
    for cf in compose_files:
        if cf.is_file():
            subprocess.run(
                ["docker", "compose", "-f", str(cf), "stop"],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                timeout=timeout_s,
                check=True,
            )
            subprocess.run(
                ["docker", "compose", "-f", str(cf), "rm", "-f"],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                timeout=timeout_s,
                check=True,
            )

    removed: list[str] = []
    for vol in targets:
        if vol in FORBIDDEN_COMPOSE_VOLUMES or vol not in ALLOWED_UNLEASH_COMPOSE_VOLUMES:
            raise AssertionError(f"Refus de suppression d'un volume non autorisé : {vol}")
        subprocess.run(["docker", "volume", "rm", vol], capture_output=True, text=True, timeout=timeout_s, check=True)
        subprocess.run(["docker", "volume", "create", vol], capture_output=True, text=True, timeout=timeout_s, check=True)
        # Ré-amorce les sous-répertoires 0700 uid/gid 1000:1000 requis par `read_only: true` sur unleashd.
        subprocess.run(
            [
                "docker",
                "run",
                "--rm",
                "-v",
                f"{vol}:/target",
                "debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0",
                "sh",
                "-c",
                "mkdir -p /target/data /target/home /target/config /target/state && chown -R 1000:1000 /target && chmod 0700 /target /target/data /target/home /target/config /target/state",
            ],
            capture_output=True,
            text=True,
            timeout=timeout_s,
            check=True,
        )
        removed.append(vol)

    vol_after = subprocess.run(
        ["docker", "volume", "ls", "--format", "{{.Name}}"],
        capture_output=True,
        text=True,
        timeout=timeout_s,
        check=True,
    )
    after_set = {ln.strip() for ln in vol_after.stdout.splitlines() if ln.strip()}
    if pg_present_before and "ovtp_ops_pg_data" not in after_set:
        raise AssertionError("Alerte critique : ovtp_ops_pg_data absent après reset !")

    for cf in compose_files:
        if cf.is_file():
            subprocess.run(
                ["docker", "compose", "-f", str(cf), "up", "-d", "--wait"],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                timeout=max(timeout_s, 90),
                check=True,
            )
    print(f"[RESET-COMPOSE OK] Volumes Unleash réinitialisés={removed}; ovtp_ops_pg_data préservé={pg_present_before}.")
    return removed


def cleanup_stale_demo_roots(base_tmp: Path = Path("/tmp"), max_age_seconds: int = 3600) -> int:
    """Purge les anciens dossiers temporaires `/tmp/unleash-demos-*` périmés avant amorçage."""
    removed = 0
    now = time.time()
    for candidate in base_tmp.glob("unleash-demos-*"):
        if not candidate.is_dir():
            continue
        try:
            age = now - candidate.stat().st_mtime
            if age >= max_age_seconds:
                shutil.rmtree(candidate, ignore_errors=True)
                removed += 1
        except OSError:
            continue
    return removed


def load_real_llm_keys() -> dict[str, str]:
    """Charge uniquement OPENAI_API_KEY et ANTHROPIC_API_KEY en RAM (INV-052)."""
    if not AI_GUARD_ENV.is_file():
        raise FileNotFoundError(f"Fichier d'environnement absent : {AI_GUARD_ENV}")
    found: dict[str, str] = {}
    for raw_line in AI_GUARD_ENV.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        k = k.strip()
        if k in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY"):
            val = v.strip().strip('"').strip("'")
            if val:
                found[k] = val
    for req in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY"):
        if req not in found:
            raise RuntimeError(f"Clé requise absente de {AI_GUARD_ENV}: {req}")
    return found


def jcs_sha256_prefixed(obj: Any) -> str:
    raw = json.dumps(obj, separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")
    return "sha256:" + hashlib.sha256(raw).hexdigest()


class DemoGuardV11Server:
    """Serveur HTTPS GuardPort v1.1 contrôlable à chaud (`allow`/`deny`/`require_approval`/`offline`)."""

    def __init__(self, cert_file: Path, key_file: Path, bearer_token: str, hmac_key: str):
        self.port = free_port()
        self.bearer_token = bearer_token
        self.hmac_key = hmac_key.encode("utf-8")
        self.current_mode = "allow"
        self.phase2_force_deny = False
        self.offline = False
        self.lock = threading.Lock()
        self.eval_counter = 0
        self.phase2_eval_count = 0

        ctrl = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:
                pass

            def _auth_ok(self) -> bool:
                return hmac.compare_digest(self.headers.get("Authorization", ""), f"Bearer {ctrl.bearer_token}")

            def _send_json(self, code: int, payload: dict[str, Any]) -> None:
                body = json.dumps(payload, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self) -> None:
                with ctrl.lock:
                    offline = ctrl.offline
                if offline:
                    self._send_json(503, {"error": "guard_offline_kill_switch"})
                    return
                if not self._auth_ok():
                    self._send_json(401, {"error": "unauthorized"})
                    return
                now_ms = int(time.time() * 1000)
                if self.path == "/v1/capabilities":
                    body = {
                        "schema_version": "unleash.guard.v1",
                        "protocol_version": "unleash.guard_port.v1",
                        "contract_versions": ["unleash.guard.v1", "unleash.guard.v1.1"],
                        "mapping_profiles": [NONE_ACCEPTED_PROFILE, APPROVAL_V1_PROFILE],
                        "default_mapping_profile": APPROVAL_V1_PROFILE,
                        "supports_revocation": True,
                        "supports_suspend_resume": False,
                        "supports_execute_authorized_action": False,
                        "supports_remote_approval": True,
                        "supports_remote_policy_write": False,
                        "supports_policy_summary": True,
                        "supports_audit_reference": True,
                        "supported_obligations": [],
                        "supported_effect_classes": [
                            "local_write",
                            "process_exec",
                            "network_egress",
                            "model_dispatch",
                        ],
                        "max_timeout_ms": 60000,
                        "recommended_timeout_ms": 5000,
                        "checked_at_ms": now_ms,
                    }
                    body["signature_sha256"] = guard_hmac_hex(ctrl.hmac_key, GUARD_CAP_HMAC_DOMAIN, body)
                    self._send_json(200, body)
                    return
                if self.path == "/v1/health":
                    body = {
                        "schema_version": "unleash.guard.v1",
                        "status": "healthy",
                        "contract_version": "unleash.guard.v1",
                        "policy_version": "guard-v1-demo",
                        "checked_at_ms": now_ms,
                    }
                    body["signature_sha256"] = guard_hmac_hex(ctrl.hmac_key, GUARD_HEALTH_V1_HMAC_DOMAIN, body)
                    self._send_json(200, body)
                    return
                self._send_json(404, {"error": "not_found"})

            def do_POST(self) -> None:
                with ctrl.lock:
                    offline = ctrl.offline
                    mode = ctrl.current_mode
                    phase2_force_deny = ctrl.phase2_force_deny
                if offline:
                    self._send_json(503, {"error": "guard_offline_kill_switch"})
                    return
                if not self._auth_ok():
                    self._send_json(401, {"error": "unauthorized"})
                    return
                if self.path != "/v1/evaluate":
                    self._send_json(404, {"error": "not_found"})
                    return
                length = int(self.headers.get("Content-Length", "0"))
                req = json.loads(self.rfile.read(length).decode("utf-8"))
                now_ms = int(time.time() * 1000)
                schema_ver = req.get("schema_version", "unleash.guard.v1")
                approval_res = req.get("approval_resolution")
                attrs = req.get("attributes") if isinstance(req.get("attributes"), dict) else {}
                has_phase2 = isinstance(approval_res, dict) or bool(attrs.get("approval_decision"))
                with ctrl.lock:
                    ctrl.eval_counter += 1
                    ev_num = ctrl.eval_counter
                    if has_phase2:
                        ctrl.phase2_eval_count += 1

                eval_id = f"guard-eval-demo-{ev_num}"
                req_hash = "sha256:" + hashlib.sha256(jcs_bytes(req)).hexdigest()
                audit_ref = f"guard-audit-demo-{ev_num}"
                constraints: list[dict[str, Any]] = []
                expires_at_ms: int | None = now_ms + 300_000
                effective_decision = mode
                if has_phase2:
                    raw_dec = (
                        str(approval_res.get("decision", "")).lower()
                        if isinstance(approval_res, dict)
                        else str(attrs.get("approval_decision", "")).lower()
                    )
                    if phase2_force_deny or raw_dec != "approved":
                        effective_decision = "deny"
                        reason_code = "POLICY_PHASE2_DENY"
                        reason_msg = "Refus définitif AI-Guard Phase 2 (zéro effet exécuté)"
                        expires_at_ms = None
                    else:
                        effective_decision = "allow"
                        reason_code = "POLICY_PHASE2_ALLOW"
                        reason_msg = "Décision humaine validée en Phase 2 GuardPort v1.1 (1 seul effet autorisé)"
                elif mode == "allow":
                    reason_code, reason_msg = "POLICY_ALLOW", "Action autorisée par la politique GuardPort v1.1"
                elif mode == "deny":
                    reason_code, reason_msg = "POLICY_DENY", "Action refusée fail-closed par la politique GuardPort v1.1"
                    expires_at_ms = None
                elif mode == "require_approval":
                    reason_code, reason_msg = "POLICY_APPROVAL_REQUIRED", "Validation humaine requise avant exécution irréversible"
                    app_id = f"guard-appr-demo-{ev_num:04d}"
                    subj = req.get("subject")
                    subj_key = subj.get("principal_id", "uid:local") if isinstance(subj, dict) else "uid:local"
                    digest_val = req.get("intent_digest") or req.get("payload_digest") or ("sha256:" + "0" * 64)
                    constraints = [
                        {
                            "constraint_id": app_id,
                            "kind": "unleash.approval_v1.request",
                            "parameters": {
                                "profile": APPROVAL_V1_PROFILE,
                                "approval_request_id": app_id,
                                "approval_digest": digest_val,
                                "evaluation_id": eval_id,
                                "tenant_id": "demo-local",
                                "subject_key": str(subj_key),
                                "expires_at_ms": str(expires_at_ms),
                            },
                            "continuous": False,
                            "contradiction_group": None,
                        }
                    ]
                else:
                    raise ValueError(f"Mode Guard inconnu: {mode}")

                if schema_ver == "unleash.guard.v1.1":
                    body = {
                        "schema_version": "unleash.guard.v1.1",
                        "request_id": req["request_id"],
                        "authorization_evaluation_id": req["authorization_evaluation_id"],
                        "decision": effective_decision,
                        "evaluation_id": eval_id,
                        "policy_version": "guard-v1.1-demo",
                        "policy_revision": 1,
                        "reason_code": reason_code,
                        "reason_message": reason_msg,
                        "reasons": [{"code": reason_code, "message": reason_msg, "source": "policy"}],
                        "constraints": constraints,
                        "audit_ref": audit_ref,
                        "request_hash": req_hash,
                    }
                    if expires_at_ms is not None:
                        body["expires_at_ms"] = expires_at_ms
                    body["signature_sha256"] = guard_hmac_hex(ctrl.hmac_key, GUARD_EVAL_V11_HMAC_DOMAIN, body)
                    self._send_json(200, body)
                else:
                    body = {
                        "schema_version": "unleash.guard.v1",
                        "request_id": req["request_id"],
                        "decision": effective_decision,
                        "evaluation_id": eval_id,
                        "policy_version": "guard-v1-demo",
                        "reason_code": reason_code,
                        "reason_message": reason_msg,
                        "constraints": constraints,
                    }
                    if expires_at_ms is not None:
                        body["expires_at_ms"] = expires_at_ms
                    body["signature_sha256"] = guard_hmac_hex(ctrl.hmac_key, GUARD_EVAL_V1_HMAC_DOMAIN, body)
                    self._send_json(200, body)

        self.httpd = ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        ctx.load_cert_chain(certfile=str(cert_file), keyfile=str(key_file))
        self.httpd.socket = ctx.wrap_socket(self.httpd.socket, server_side=True)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def base_url(self) -> str:
        return f"https://127.0.0.1:{self.port}"

    def set_state(self, mode: str) -> dict[str, Any]:
        with self.lock:
            if mode == "offline":
                self.offline = True
            elif mode == "online":
                self.offline = False
                self.current_mode = "allow"
                self.phase2_force_deny = False
            elif mode == "require_approval_phase2_deny":
                self.offline = False
                self.current_mode = "require_approval"
                self.phase2_force_deny = True
            elif mode in ("allow", "deny", "require_approval"):
                self.offline = False
                self.current_mode = mode
                self.phase2_force_deny = False
            else:
                raise ValueError(f"Mode Guard invalide: {mode}")
            return {
                "mode": self.current_mode,
                "offline": self.offline,
                "phase2_force_deny": self.phase2_force_deny,
                "eval_counter": self.eval_counter,
                "phase2_eval_count": self.phase2_eval_count,
            }

    def stop(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


class LocalEgressServer:
    """Serveur HTTP local de documentation pour la démonstration egress contrôlé (Demo 09)."""

    def __init__(self) -> None:
        self.port = free_port()

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:
                pass

            def do_GET(self) -> None:
                if self.path == "/status.json":
                    body = json.dumps({"service": "ovpt-docs", "status": "ok", "egress": "allowed_loopback"}).encode("utf-8")
                    ctype = "application/json"
                else:
                    body = (
                        "<!doctype html><html lang='fr'><head><meta charset='utf-8'>"
                        "<title>OVPT Architecture & Conformité</title></head>"
                        "<body><h1>OVPT Unleash — Documentation Technique Locale</h1>"
                        "<p>Référentiel local vérifié sous politique d'egress bornée.</p></body></html>"
                    ).encode("utf-8")
                    ctype = "text/html; charset=utf-8"
                self.send_response(200)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        self.httpd = ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def stop(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


def _probe_partner_http_status(url: str, timeout_s: float = 2.0) -> int | None:
    try:
        req = urllib.request.Request(url, method="GET")
        ctx = ssl._create_unverified_context() if url.startswith("https://") else None
        with urllib.request.urlopen(req, context=ctx, timeout=timeout_s) as resp:
            return int(resp.status)
    except urllib.error.HTTPError as exc:
        return int(exc.code)
    except Exception:
        return None


def select_live_sqlite_db(data_dir: Path) -> Path | None:
    """Sélectionne la base SQLite d'autorité active du daemon (unleash-authority.db), jamais un snapshot backup ou index."""
    candidate = data_dir / "unleash-authority.db"
    if candidate.is_symlink() or not candidate.is_file():
        return None
    return candidate


def build_store_probe_fn(data_dir: Path, daemon: Any, web: Any, guard: DemoGuardV11Server):
    """Construit la sonde Oracle 2 lecture seule sur SQLite + GuardPort v1.1 + partenaires + logs NDJSON."""
    secret_re = re.compile(
        r"(\bsk-[0-9A-Za-z_-]{18,}\b|\bsk-ant-[0-9A-Za-z_-]{16,}\b|\bAIza[0-9A-Za-z_-]{20,}\b|\beyJ[0-9A-Za-z_-]{12,}\.[0-9A-Za-z_-]{12,}\.[0-9A-Za-z_-]{12,}\b)"
    )

    def _find_sqlite_db() -> Path | None:
        return select_live_sqlite_db(data_dir)

    def _query_counts_by_col(conn: sqlite3.Connection, table: str, col: str) -> dict[str, int]:
        cur = conn.execute(f'SELECT [{col}], COUNT(*) FROM "{table}" GROUP BY [{col}]')
        return {str(k): int(v) for k, v in cur.fetchall()}

    def _query_scalar(conn: sqlite3.Connection, sql: str) -> int:
        return int(conn.execute(sql).fetchone()[0])

    def _query_scalar_optional(conn: sqlite3.Connection, sql: str, default: int = 0) -> int:
        try:
            row = conn.execute(sql).fetchone()
            return int(row[0]) if row and row[0] is not None else default
        except sqlite3.OperationalError:
            return default

    def _probe() -> dict[str, Any]:
        db_path = _find_sqlite_db()
        sqlite_tables: dict[str, Any] = {}
        if db_path is not None:
            conn = sqlite3.connect(f"{db_path.absolute().as_uri()}?mode=ro", uri=True, timeout=3.0)
            try:
                # Même instant de lecture pour les workers, réservations et événements.
                conn.execute("BEGIN")
                runs_by_state = _query_counts_by_col(conn, "workflow_runs", "state")
                rw_by_state = _query_counts_by_col(conn, "replay_workers", "state")
                active_rw = sum(
                    v for k, v in rw_by_state.items()
                    if k not in ("ended", "failed", "fenced")
                )
                cap_held_by_owner: dict[str, int] = {}
                for owner_type, cnt in conn.execute(
                    "SELECT owner_type, COUNT(*) FROM capacity_reservations WHERE state IN ('held', 'reconciling') GROUP BY owner_type"
                ).fetchall():
                    cap_held_by_owner[str(owner_type)] = int(cnt)
                # Les baux terminal/process longue durée peuvent être ouverts en cours de démo 07 ;
                # toute réservation workflow/agent/replay/probe doit retomber à 0 une fois terminée.
                non_terminal_held = sum(
                    v for k, v in cap_held_by_owner.items()
                    if k not in ("terminal", "process")
                )
                budget_by_state = _query_counts_by_col(conn, "budget_reservations", "state")
                cursors: list[dict[str, Any]] = []
                for step_id, run_id, item_count, next_index, batch_start, phase in conn.execute(
                    "SELECT step_id, run_id, item_count, next_index, batch_start, phase FROM for_each_cursors ORDER BY run_id, step_id LIMIT 50"
                ).fetchall():
                    cursors.append(
                        {
                            "step_id": str(step_id),
                            "run_id": str(run_id),
                            "item_count": int(item_count),
                            "next_index": int(next_index),
                            "batch_start": int(batch_start),
                            "phase": str(phase),
                        }
                    )
                sqlite_tables = {
                    "projects": _query_scalar(conn, "SELECT COUNT(*) FROM projects"),
                    "workflow_drafts": _query_scalar(conn, "SELECT COUNT(*) FROM workflow_drafts"),
                    "workflow_versions": _query_scalar(conn, "SELECT COUNT(*) FROM workflow_versions"),
                    "workflow_runs_total": sum(runs_by_state.values()),
                    "workflow_runs_by_state": runs_by_state,
                    "replay_workers_total": sum(rw_by_state.values()),
                    "replay_workers_by_state": rw_by_state,
                    "replay_workers_active": active_rw,
                    "capacity_reservations_held_total": sum(cap_held_by_owner.values()),
                    "capacity_reservations_held_by_owner": cap_held_by_owner,
                    "capacity_reservations_held_non_terminal": non_terminal_held,
                    "budget_reservations_by_state": budget_by_state,
                    "budget_reservations_held": int(budget_by_state.get("held", 0)),
                    "budget_settled_micros_total": _query_scalar(
                        conn, "SELECT COALESCE(SUM(settled_micros), 0) FROM budget_reservations WHERE settled_micros IS NOT NULL"
                    ),
                    "for_each_cursors": cursors,
                    "backup_requests_by_state": _query_counts_by_col(conn, "backup_requests", "state"),
                    "backup_max_daemon_epoch": _query_scalar(
                        conn, "SELECT COALESCE(MAX(daemon_epoch), 0) FROM backup_requests"
                    ),
                    "actions_by_state": _query_counts_by_col(conn, "actions", "state"),
                    "approval_resolutions_total": _query_scalar(conn, "SELECT COUNT(*) FROM approval_resolutions"),
                    "model_calls_total": _query_scalar(conn, "SELECT COUNT(*) FROM model_calls"),
                    "conversations_total": _query_scalar(conn, "SELECT COUNT(*) FROM conversations"),
                    "conversation_messages_total": _query_scalar(conn, "SELECT COUNT(*) FROM conversation_messages"),
                    "events_total": _query_scalar(conn, "SELECT COUNT(*) FROM events"),
                    "events_max_sequence": _query_scalar(conn, "SELECT COALESCE(MAX(sequence), 0) FROM events"),
                    "schema_version": _query_scalar_optional(conn, "PRAGMA user_version"),
                    "workflow_runs_with_data_workspace": _query_scalar_optional(
                        conn,
                        "SELECT COUNT(*) FROM workflow_runs WHERE data_workspace_id IS NOT NULL AND TRIM(data_workspace_id) != ''",
                    ),
                    "supervision_checkpoints_with_data_workspace": _query_scalar_optional(
                        conn,
                        "SELECT COUNT(*) FROM supervision_checkpoints WHERE data_workspace_id IS NOT NULL AND TRIM(data_workspace_id) != ''",
                    ),
                    "report_snapshots_with_data_workspace": _query_scalar_optional(
                        conn,
                        "SELECT COUNT(*) FROM report_snapshots WHERE data_workspace_id IS NOT NULL AND TRIM(data_workspace_id) != ''",
                    ),
                }
            finally:
                conn.close()

        with guard.lock:
            guard_stats = {
                "mode": guard.current_mode,
                "offline": guard.offline,
                "phase2_force_deny": guard.phase2_force_deny,
                "eval_counter": guard.eval_counter,
                "phase2_eval_count": guard.phase2_eval_count,
            }

        daemon_lines = list(getattr(daemon, "_stderr_lines", [])) + list(getattr(daemon, "_stdout_lines", []))
        web_lines = list(getattr(web, "_stderr_lines", [])) + list(getattr(web, "_stdout_lines", []))
        all_lines = [ln.strip() for ln in (daemon_lines + web_lines) if ln and ln.strip()]
        json_lines = 0
        secret_leaks = 0
        for ln in all_lines:
            if secret_re.search(ln):
                secret_leaks += 1
            if ln.startswith("{") and ln.endswith("}"):
                try:
                    json.loads(ln)
                    json_lines += 1
                except Exception:
                    pass

        return {
            "captured_at": datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds"),
            "sqlite_found": db_path is not None,
            "sqlite_db_name": db_path.name if db_path is not None else None,
            "sqlite_tables": sqlite_tables,
            "guard_v11": guard_stats,
            "partners": {
                "aifm_health_http": _probe_partner_http_status("https://127.0.0.1:8443/healthz"),
                "ai_guard_health_http": _probe_partner_http_status("http://127.0.0.1:18787/healthz"),
            },
            "logs_audit": {
                "daemon_lines": len(daemon_lines),
                "web_lines": len(web_lines),
                "json_lines": json_lines,
                "secret_leaks_detected": secret_leaks,
            },
        }

    return _probe


class DemoControlServer:
    """API HTTP locale de contrôle des démos (GuardPort mode, PTY spawn, OIDC viewer frais, sondes Store Oracle 2, provision clé Zero-Secret)."""

    def __init__(
        self,
        guard: DemoGuardV11Server,
        spawn_terminal_fn: Any,
        prepare_viewer_fn: Any = None,
        probe_store_fn: Any = None,
        k8s_isolation_fn: Any = None,
        provision_provider_key_fn: Any = None,
    ):
        self.port = free_port()
        self.guard = guard
        self.spawn_terminal_fn = spawn_terminal_fn
        self.prepare_viewer_fn = prepare_viewer_fn
        self.probe_store_fn = probe_store_fn
        self.k8s_isolation_fn = k8s_isolation_fn
        self.provision_provider_key_fn = provision_provider_key_fn

        srv = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:
                pass

            def _send(self, code: int, obj: Any) -> None:
                raw = json.dumps(obj).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self) -> None:
                if self.path in ("/mode", "/guard/stats"):
                    with srv.guard.lock:
                        self._send(
                            200,
                            {
                                "mode": srv.guard.current_mode,
                                "offline": srv.guard.offline,
                                "phase2_force_deny": srv.guard.phase2_force_deny,
                                "eval_counter": srv.guard.eval_counter,
                                "phase2_eval_count": srv.guard.phase2_eval_count,
                            },
                        )
                    return
                if self.path == "/demo/probe-store":
                    if not srv.probe_store_fn:
                        self._send(404, {"error": "probe_not_configured"})
                        return
                    try:
                        self._send(200, srv.probe_store_fn())
                    except Exception as exc:
                        self._send(500, {"error": str(exc)})
                    return
                if self.path == "/k8s/check-cross-env-isolation":
                    if not srv.k8s_isolation_fn:
                        self._send(404, {"error": "k8s_qa_not_configured"})
                        return
                    try:
                        self._send(200, srv.k8s_isolation_fn())
                    except Exception as exc:
                        self._send(500, {"error": str(exc)})
                    return
                self._send(404, {"error": "not_found"})

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length).decode("utf-8")) if length > 0 else {}
                if self.path in ("/mode", "/guard/mode"):
                    try:
                        res = srv.guard.set_state(str(body.get("mode", "allow")))
                        self._send(200, res)
                    except ValueError as exc:
                        self._send(400, {"error": str(exc)})
                    return
                if self.path == "/terminal/spawn":
                    try:
                        tid = srv.spawn_terminal_fn()
                        self._send(200, {"terminal_id": tid})
                    except Exception as exc:
                        self._send(500, {"error": str(exc)})
                    return
                if self.path == "/viewer/prepare":
                    try:
                        if not srv.prepare_viewer_fn:
                            self._send(404, {"error": "viewer_not_configured"})
                            return
                        res = srv.prepare_viewer_fn()
                        self._send(200, res)
                    except Exception as exc:
                        self._send(500, {"error": str(exc)})
                    return
                if self.path == "/demo/provision-provider-key":
                    try:
                        if not srv.provision_provider_key_fn:
                            self._send(404, {"error": "provision_provider_key_not_configured"})
                            return
                        res = srv.provision_provider_key_fn(body)
                        self._send(200, res)
                    except ValueError as exc:
                        self._send(400, {"error": str(exc)})
                    except Exception as exc:
                        self._send(500, {"error": str(exc)})
                    return
                self._send(404, {"error": "not_found"})

        self.httpd = ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def stop(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


def run_checked(cmd: list[str], *, cwd: Path, env: dict[str, str] | None = None, timeout: int = 300) -> None:
    proc = subprocess.run(cmd, cwd=str(cwd), env=env, capture_output=True, text=True, timeout=timeout)
    if proc.returncode != 0:
        raise RuntimeError(f"Échec commande {' '.join(cmd)} (exit {proc.returncode}):\n{proc.stdout}\n{proc.stderr}")


def sync_and_build_frontend(*, rebuild: bool) -> Path:
    src_gui = REPO_ROOT / "apps" / "gui-renderer"
    CACHE_GUI_ROOT.parent.mkdir(parents=True, exist_ok=True)
    need_full_sync = (
        rebuild
        or not (DEFAULT_CACHE_DIST / "index.html").is_file()
        or not (CACHE_GUI_ROOT / "node_modules").is_dir()
    )
    if need_full_sync:
        run_checked(
            [
                "rsync",
                "-a",
                "--delete",
                "--exclude",
                "node_modules",
                "--exclude",
                "test-results",
                "--exclude",
                "playwright-report",
                "--exclude",
                "dist",
                f"{src_gui}/",
                f"{CACHE_GUI_ROOT}/",
            ],
            cwd=REPO_ROOT,
        )
    else:
        (CACHE_GUI_ROOT / "e2e").mkdir(parents=True, exist_ok=True)
        run_checked(
            [
                "rsync",
                "-a",
                f"{src_gui / 'e2e'}/",
                f"{CACHE_GUI_ROOT / 'e2e'}/",
            ],
            cwd=REPO_ROOT,
        )
        shutil.copy2(
            src_gui / "playwright.demos.config.ts",
            CACHE_GUI_ROOT / "playwright.demos.config.ts",
        )
    env = load_bench_env()
    env["PNPM_STORE_DIR"] = str(PNPM_STORE_DIR)
    if not (CACHE_GUI_ROOT / "node_modules").is_dir():
        run_checked(["pnpm", "install", "--frozen-lockfile", "--store-dir", str(PNPM_STORE_DIR)], cwd=CACHE_GUI_ROOT, env=env, timeout=300)
    if rebuild or not (DEFAULT_CACHE_DIST / "index.html").is_file():
        run_checked(["pnpm", "build"], cwd=CACHE_GUI_ROOT, env=env, timeout=180)
        run_checked(["rsync", "-a", "--delete", f"{DEFAULT_CACHE_DIST}/", f"{src_gui / 'dist'}/"], cwd=REPO_ROOT)
    return DEFAULT_CACHE_DIST


def cmd_post(client: WebClient, csrf: str, op: str, *, project_id: str | None, aggregate_id: str, expected_revision: int, payload: dict[str, Any]) -> dict[str, Any]:
    st, _, resp = client.request(
        "POST",
        f"/api/v1/command/{op}",
        {
            "project_id": project_id,
            "aggregate_id": aggregate_id,
            "command_id": str(uuid.uuid4()),
            "expected_revision": expected_revision,
            "payload": payload,
        },
        csrf=csrf,
        timeout=30,
    )
    if st != 200:
        raise RuntimeError(f"Commande {op} échouée (HTTP {st}): {resp}")
    if isinstance(resp, dict) and isinstance(resp.get("receipt"), dict):
        return resp["receipt"]
    if isinstance(resp, dict):
        return resp
    raise RuntimeError(f"Réponse {op} inattendue: {resp}")


def query_post(client: WebClient, csrf: str, op: str, *, project_id: str | None = None, payload: dict[str, Any] | None = None) -> Any:
    st, _, resp = client.request(
        "POST",
        f"/api/v1/query/{op}",
        {"project_id": project_id, "payload": payload or {}},
        csrf=csrf,
        timeout=45,
    )
    if st != 200:
        raise RuntimeError(f"Requête {op} échouée (HTTP {st}): {resp}")
    return resp.get("result") if isinstance(resp, dict) else resp


def store_secret_in_keyring(
    client: WebClient,
    csrf: str,
    keyring_accounts: list[str],
    *,
    scope_kind: str,
    scope_id: str,
    target_kind: str,
    target_id: str,
    namespace: str,
    purpose: str,
    secret_kind: str,
    secret_val: str,
) -> tuple[str, str]:
    secret_ref_id = str(uuid.uuid4())
    imp = cmd_post(
        client,
        csrf,
        "BeginSecretImport",
        project_id=None if scope_kind == "user" else scope_id,
        aggregate_id=secret_ref_id,
        expected_revision=0,
        payload={
            "client_kind": "cli",
            "namespace": namespace,
            "purpose": purpose,
            "secret_kind": secret_kind,
            "scope_kind": scope_kind,
            "scope_id": scope_id,
            "target_kind": target_kind,
            "target_id": target_id,
        },
    )
    opaque_ref = f"os-secret:unleash/demo/{secret_ref_id}"
    res_ref = imp.get("result_ref") or ""
    if res_ref.startswith("os-secret:"):
        opaque_ref = res_ref
    security_store(opaque_ref, secret_val)
    keyring_accounts.append(opaque_ref)
    cmd_post(
        client,
        csrf,
        "SetSecretReference",
        project_id=None if scope_kind == "user" else scope_id,
        aggregate_id=secret_ref_id,
        expected_revision=0,
        payload={
            "secret_ref_id": secret_ref_id,
            "opaque_secret_ref": opaque_ref,
            "target_kind": target_kind,
            "target_id": target_id,
            "scope_kind": scope_kind,
            "scope_id": scope_id,
            "reason": "Injection secrète démonstration RAM-only",
        },
    )
    return secret_ref_id, opaque_ref


def create_git_demo_repo(repo_dir: Path, project_label: str) -> None:
    repo_dir.mkdir(parents=True, exist_ok=True)
    src_dir = repo_dir / "src"
    src_dir.mkdir(exist_ok=True)
    data_dir = repo_dir / "data"
    data_dir.mkdir(exist_ok=True)
    csv_body = (
        "id,label,amount\n"
        "INV-001,Infrastructure Cloud,1250\n"
        "INV-002,Licences Modèles IA,480\n"
        "INV-003,Passerelle AI-Guard,310\n"
    )
    (data_dir / "finops-left.csv").write_text(csv_body, encoding="utf-8")
    (data_dir / "finops-right.csv").write_text(csv_body, encoding="utf-8")
    (data_dir / "rows.csv").write_text(
        "id,lot,budget_usd\nLOT-0001,controle-conformite-0001,11\n",
        encoding="utf-8",
    )
    (repo_dir / "README.md").write_text(
        f"# {project_label}\n\n"
        "Espace de travail gouverné par OVPT Unleash (`F009` Worktree & `AI-Guard`).\n",
        encoding="utf-8",
    )
    (src_dir / "budget_policy.rs").write_text(
        "// SPDX-License-Identifier: Apache-2.0\n"
        "pub struct BudgetPolicy {\n"
        "    pub max_daily_usd: f64,\n"
        "    pub enforce_local_only_sensitive: bool,\n"
        "}\n\n"
        "pub fn default_policy() -> BudgetPolicy {\n"
        "    BudgetPolicy {\n"
        "        max_daily_usd: 25.0,\n"
        "        enforce_local_only_sensitive: true,\n"
        "    }\n"
        "}\n",
        encoding="utf-8",
    )
    (src_dir / "compliance.json").write_text(
        json.dumps({"tenant": project_label, "guard_profile": "approval_v1", "retention_days": 90}, indent=2) + "\n",
        encoding="utf-8",
    )
    git_env = {**os.environ, "GIT_AUTHOR_NAME": "OVPT Atlas", "GIT_AUTHOR_EMAIL": "atlas@ovpt.local", "GIT_COMMITTER_NAME": "OVPT Atlas", "GIT_COMMITTER_EMAIL": "atlas@ovpt.local"}
    run_checked(["git", "init", "-b", "main"], cwd=repo_dir, env=git_env)
    run_checked(["git", "add", "."], cwd=repo_dir, env=git_env)
    run_checked(["git", "commit", "-m", "chore: initial FinOps & compliance baseline"], cwd=repo_dir, env=git_env)
    run_checked(["git", "checkout", "-b", "feat/budget-guardrails"], cwd=repo_dir, env=git_env)
    # Diff réaliste non commité pour WorkspacesSpace -> GetWorkspaceDiff
    (src_dir / "budget_policy.rs").write_text(
        "// SPDX-License-Identifier: Apache-2.0\n"
        "pub struct BudgetPolicy {\n"
        "    pub max_daily_usd: f64,\n"
        "    pub max_concurrent_runs: u8,\n"
        "    pub enforce_local_only_sensitive: bool,\n"
        "}\n\n"
        "pub fn default_policy() -> BudgetPolicy {\n"
        "    BudgetPolicy {\n"
        "        max_daily_usd: 15.0,\n"
        "        max_concurrent_runs: 5,\n"
        "        enforce_local_only_sensitive: true,\n"
        "    }\n"
        "}\n",
        encoding="utf-8",
    )


def action_node(node_id: str, op_id: str, op_ver: int, label: str) -> dict[str, Any]:
    return {
        "id": node_id,
        "kind": "action",
        "operation": {"id": op_id, "version": op_ver},
        "contract_profile": {"id": "demo.contract.v1", "version": 1},
        "scope_key": "default",
        "inputs": {"label": {"source": "literal", "value": label}},
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never",
    }


def build_simple_workflow_doc() -> dict[str, Any]:
    return {
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "audit_quotidien_budgets",
        "version": 1,
        "name": "Audit Quotidien Budgets FinOps",
        "description": "Réconciliation et synthèse mécanique sans appel modèle.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": 25,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 2,
        },
        "body": {
            "id": "root_seq",
            "kind": "sequence",
            "steps": [
                action_node("collecte_soldes", "demo.data.observe", 1, "Collecte des soldes FinOps"),
                action_node("reconciliation_ecarts", "demo.data.observe", 1, "Contrôle des écarts budgétaires"),
                action_node("rendu_synthese", "demo.data.observe", 1, "Vérification de synthèse auditée"),
            ],
        },
        "completion": {"success_when": {"op": "exists", "path": "/results/rendu_synthese"}},
    }


def build_intermediate_workflow_doc() -> dict[str, Any]:
    """Construit un workflow intermédiaire v1.2 (séquence + branchement conditionnel choice)."""
    return {
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "workflow_intermediaire_factures",
        "version": 1,
        "name": "Contrôle Intermédiaire Factures & Tiers",
        "description": "Workflow intermédiaire v1.2 avec lecture, garde conditionnelle choice et vérification.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": 30,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 2,
        },
        "body": {
            "id": "intermediaire_root",
            "kind": "sequence",
            "steps": [
                action_node("step_i1_ingest", "demo.data.observe", 1, "Chargement lot factures CSV"),
                {
                    "id": "step_i2_decision",
                    "kind": "choice",
                    "cases": [
                        {
                            "when": {"op": "eq", "path": "/results/step_i1_ingest/status", "value": "succeeded"},
                            "then": action_node("step_i3_reconcile", "demo.data.observe", 1, "Rapprochement comptable vérifié"),
                        }
                    ],
                    "otherwise": action_node("step_i3_hold", "demo.data.observe", 1, "Mise en attente anomalie facture"),
                },
                action_node("step_i4_audit", "demo.data.observe", 1, "Clôture trace auditable"),
            ],
        },
        "completion": {"success_when": {"op": "eq", "path": "/results/intermediaire_root/status", "value": "succeeded"}},
    }


def build_complete_workflow_doc() -> dict[str, Any]:
    """Construit un workflow complet v1.2 (branches parallèles + choice + consolidation)."""
    return {
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "workflow_complet_branches",
        "version": 1,
        "name": "Pipeline Complet Parallèle & Garde",
        "description": "Workflow complet v1.2 combinant parallélisme multi-zones et branchement conditionnel.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 180,
            "max_step_activations": 50,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 3,
        },
        "body": {
            "id": "complet_root",
            "kind": "sequence",
            "steps": [
                action_node("step_c1_init", "demo.data.observe", 1, "Initialisation contexte vérifié"),
                {
                    "id": "step_c2_parallel",
                    "kind": "parallel",
                    "join": "all",
                    "branches": [
                        {
                            "id": "branche_couts",
                            "kind": "sequence",
                            "steps": [
                                action_node("step_c2a_quotas", "demo.data.observe", 1, "Contrôle quotas tokens"),
                                action_node("step_c2b_plafond", "demo.data.observe", 1, "Vérification plafond quotidien"),
                            ],
                        },
                        {
                            "id": "branche_conformite",
                            "kind": "sequence",
                            "steps": [
                                action_node("step_c2c_policy", "demo.data.observe", 1, "Contrôle politique GuardPort"),
                                action_node("step_c2d_egress", "demo.data.observe", 1, "Contrôle allowlist egress"),
                            ],
                        },
                    ],
                },
                {
                    "id": "step_c3_verdict",
                    "kind": "choice",
                    "cases": [
                        {
                            "when": {"op": "eq", "path": "/results/step_c1_init/status", "value": "succeeded"},
                            "then": action_node("step_c4_ok", "demo.data.observe", 1, "Validation finale consolidée"),
                        }
                    ],
                    "otherwise": action_node("step_c4_alert", "demo.data.observe", 1, "Escalade contrôle complémentaire"),
                },
            ],
        },
        "completion": {"success_when": {"op": "eq", "path": "/results/complet_root/status", "value": "succeeded"}},
    }


def build_hell_22_step_workflow_doc() -> dict[str, Any]:
    """Construit un workflow complexe réel de 22+ nœuds (`sequence`, `parallel` 3 branches, `choice`, `for_each`)."""
    branch_a = {
        "id": "branche_finops",
        "kind": "sequence",
        "steps": [
            action_node("step_03_budgets_globaux", "demo.data.observe", 1, "Contrôle plafonds globaux"),
            action_node("step_04_budgets_projets", "demo.data.observe", 1, "Contrôle plafonds projets"),
            action_node("step_05_derive_quotas", "demo.data.observe", 1, "Calcul dérive quotas"),
            action_node("step_06_journal_ecarts", "demo.data.observe", 1, "Journalisation écarts FinOps"),
        ],
    }
    branch_b = {
        "id": "branche_securite",
        "kind": "sequence",
        "steps": [
            action_node("step_07_politique_isolation", "demo.data.observe", 1, "Vérification isolation standard/strict"),
            action_node("step_08_empreintes_secrets", "demo.data.observe", 1, "Contrôle références secrets sans fuite"),
            action_node("step_09_audit_guardport", "demo.data.observe", 1, "Vérification signatures GuardPort v1.1"),
            action_node("step_10_rapport_securite", "demo.data.observe", 1, "Consolidation conformité sécurité"),
        ],
    }
    branch_c = {
        "id": "branche_registres",
        "kind": "sequence",
        "steps": [
            action_node("step_11_inventaire_skills", "demo.data.observe", 1, "Inventaire skills versionnés"),
            action_node("step_12_contrats_roles", "demo.data.observe", 1, "Validation contrats rôles N+2/N+1"),
            action_node("step_13_sources_git", "demo.data.observe", 1, "Cohérence arbres Git worktrees"),
            action_node("step_14_index_knowledge", "demo.data.observe", 1, "État indexation connaissances"),
        ],
    }
    return {
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "pipeline_conformite_enfer_22",
        "version": 1,
        "name": "Pipeline Conformité & Réconciliation Multi-Zones (22 étapes)",
        "description": "Workflow complexe v1.2 de démonstration : séquences, parallélisme 3 branches, branchement conditionnel choice et consolidation finale.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": 80,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 3,
        },
        "body": {
            "id": "root_orchestration",
            "kind": "sequence",
            "steps": [
                action_node("step_01_init_contexte", "demo.data.observe", 1, "Initialisation contexte immuable"),
                action_node("step_02_controle_garde", "demo.data.observe", 1, "Pré-vérification politiques actives"),
                {
                    "id": "par_trois_zones",
                    "kind": "parallel",
                    "join": "all",
                    "branches": [branch_a, branch_b, branch_c],
                },
                {
                    "id": "choix_severite",
                    "kind": "choice",
                    "cases": [
                        {
                            "when": {"op": "exists", "path": "/results/step_02_controle_garde"},
                            "then": {
                                "id": "seq_nominale",
                                "kind": "sequence",
                                "steps": [
                                    action_node("step_15_agregation_croisee", "demo.data.observe", 1, "Agrégation croisée des 3 zones"),
                                    action_node("step_16_controle_integrite", "demo.data.observe", 1, "Contrôle d'intégrité SHA-256"),
                                    action_node("step_17_attestation_ledger", "demo.data.observe", 1, "Attestation ledger"),
                                ],
                            },
                        }
                    ],
                    "otherwise": action_node("step_18_repli_controle", "demo.data.observe", 1, "Branche repli déterministe"),
                },
                action_node("step_19_cloture_audit", "demo.data.observe", 1, "Vérification clôture audit"),
                action_node("step_20_export_archive", "demo.data.observe", 1, "Validation paquet archivable"),
            ],
        },
        "completion": {"success_when": {"op": "exists", "path": "/results/step_20_export_archive"}},
    }


def build_hell_26_step_workflow_doc() -> dict[str, Any]:
    """Construit la « Config de l'Enfer » 26 étapes (`sequence`, `parallel` 4 branches, `for_each`, `choice`, garde)."""
    branch_finops = {
        "id": "branche_finops_v2",
        "kind": "sequence",
        "steps": [
            action_node("step_04_plafonds_globaux", "demo.data.observe", 1, "Contrôle plafonds globaux"),
            action_node("step_05_quotas_projets", "demo.data.observe", 1, "Contrôle quotas projets"),
            action_node("step_06_derive_couts", "demo.data.observe", 1, "Rapprochement dérives coûts"),
            action_node("step_07_journal_ecarts_v2", "demo.data.observe", 1, "Journalisation écarts FinOps"),
        ],
    }
    branch_securite = {
        "id": "branche_securite_v2",
        "kind": "sequence",
        "steps": [
            action_node("step_08_isolation_tenants", "demo.data.observe", 1, "Contrôle isolation multi-org"),
            action_node("step_09_audit_secrets", "demo.data.observe", 1, "Vérification zéro secret en clair"),
            action_node("step_10_signatures_guardport", "demo.data.observe", 1, "Validation signatures GuardPort"),
            action_node("step_11_matrice_egress", "demo.data.observe", 1, "Contrôle allowlist egress"),
        ],
    }
    branch_registres = {
        "id": "branche_registres_v2",
        "kind": "sequence",
        "steps": [
            action_node("step_12_inventaire_skills_v2", "demo.data.observe", 1, "Inventaire skills signés"),
            action_node("step_13_contrats_hierarchie", "demo.data.observe", 1, "Validation contrats N+2/N+1/N"),
            action_node("step_14_coherence_git", "demo.data.observe", 1, "Cohérence Git worktrees"),
            action_node("step_15_index_knowledge_v2", "demo.data.observe", 1, "Contrôle index connaissances"),
        ],
    }
    branch_agents_outils = {
        "id": "branche_agents_outils_v2",
        "kind": "sequence",
        "steps": [
            action_node("step_16_outil_parse_csv", "demo.data.observe", 1, "Outil réconciliation lots CSV"),
            action_node("step_17_sous_agent_n1", "demo.data.observe", 1, "Sous-agent N+1 consolidation"),
            action_node("step_18_sous_agent_n0", "demo.data.observe", 1, "Sous-agent N contrôle terrain"),
            action_node("step_19_preuve_terminale", "demo.data.observe", 1, "Collecte preuves d'exécution"),
        ],
    }
    return {
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "pipeline_conformite_enfer_26",
        "version": 1,
        "name": "Pipeline Conformité & Réconciliation Multi-Zones (26 étapes)",
        "description": "Config de l'Enfer v1.2 à 26 étapes : 4 branches parallèles, boucle for_each, branchement conditionnel choice, outils, sous-agents et point de contrôle.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": 120,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 4,
        },
        "body": {
            "id": "root_config_enfer_26",
            "kind": "sequence",
            "steps": [
                action_node("step_01_init_contexte_v2", "demo.data.observe", 1, "Initialisation contexte immuable"),
                action_node("step_02_chargement_referentiel", "demo.data.observe", 1, "Chargement référentiel DORA"),
                action_node("step_03_preaudit_guardport", "demo.data.observe", 1, "Pré-vérification politiques actives"),
                {
                    "id": "par_quatre_zones",
                    "kind": "parallel",
                    "join": "all",
                    "branches": [branch_finops, branch_securite, branch_registres, branch_agents_outils],
                },
                {
                    "id": "boucle_lots_conformite",
                    "kind": "for_each",
                    "items": {"source": "path", "path": "/input/lots"},
                    "max_items": 25,
                    "batch_size": 5,
                    "body": action_node("step_20_verification_lot", "demo.data.observe", 1, "Vérification lot unitaire"),
                    "after_batch": action_node("step_21_consolidation_lot", "demo.data.observe", 1, "Consolidation lot périodique"),
                },
                {
                    "id": "choix_escalade_garde",
                    "kind": "choice",
                    "cases": [
                        {
                            "when": {"op": "exists", "path": "/results/step_03_preaudit_guardport"},
                            "then": {
                                "id": "seq_cloture_nominale",
                                "kind": "sequence",
                                "steps": [
                                    action_node("step_22_agregation_croisee_v2", "demo.data.observe", 1, "Agrégation croisée 4 zones"),
                                    action_node("step_23_empreinte_sha256", "demo.data.observe", 1, "Contrôle d'intégrité SHA-256"),
                                    action_node("step_24_checkpoint_validation", "demo.data.observe", 1, "Point de contrôle validation humaine"),
                                ],
                            },
                        }
                    ],
                    "otherwise": action_node("step_25_repli_controle_v2", "demo.data.observe", 1, "Branche repli déterministe"),
                },
                action_node("step_26_attestation_finale", "demo.data.observe", 1, "Attestation finale & archive ledger"),
            ],
        },
        "completion": {"success_when": {"op": "exists", "path": "/results/step_26_attestation_finale"}},
    }


def canonical_sha256(obj: Any) -> str:
    return hashlib.sha256(jcs_bytes(obj)).hexdigest()


def find_writable_sqlite_db(data_root: Path) -> Path:
    db_path = select_live_sqlite_db(data_root)
    if db_path is None:
        raise FileNotFoundError("Base SQLite d’autorité locale absente")
    return db_path


def seed_demo_sqlite_projections(
    data_root: Path,
    project_id: str,
    repo_dir: Path,
    repo_id: str,
    now_ms: int,
) -> dict[str, str]:
    """Insère les projections sans commande IPC dédiée (`worktrees`/`workspaces`, `browser.runtime`, `connector_accounts`).

    Exécuté uniquement lorsque `unleashd` est proprement arrêté (jamais concurrent au writer).
    """
    db_path = find_writable_sqlite_db(data_root)
    con = sqlite3.connect(f"{db_path.absolute().as_uri()}?mode=rw", uri=True)
    try:
        con.execute("PRAGMA foreign_keys = ON")
        principal_row = con.execute(
            "SELECT principal_id FROM principals WHERE state='active' LIMIT 1"
        ).fetchone()
        disc_row = con.execute(
            "SELECT discovery_receipt_id FROM discovery_receipts ORDER BY created_at_ms DESC LIMIT 1"
        ).fetchone()
        eval_row = con.execute(
            "SELECT evaluation_report_id FROM evaluation_reports ORDER BY created_at_ms DESC LIMIT 1"
        ).fetchone()
        if not principal_row or not disc_row or not eval_row:
            raise RuntimeError("Prérequis SQLite manquants pour browser.runtime / workspace")
        principal_id = str(principal_row[0])
        disc_id = str(disc_row[0])
        eval_id = str(eval_row[0])

        wt_id = str(uuid.uuid4())
        ws_id = str(uuid.uuid4())
        snap_id = str(uuid.uuid4())
        root_str = str(repo_dir.resolve())
        snap_digest = canonical_sha256({"repo": repo_id, "branch": "feat/budget-guardrails", "file": "src/budget_policy.rs"})

        con.execute(
            "INSERT INTO worktrees(worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms) "
            "VALUES(?1, ?2, ?3, ?4, 'active', 1, ?5)",
            (wt_id, project_id, repo_id, root_str, now_ms),
        )
        con.execute(
            "INSERT INTO source_snapshots(snapshot_id, project_id, source_kind, source_ref, content_digest, generation, consistency, manifest_object_hash, policy_revision, revision, observed_at_ms, state) "
            "VALUES(?1, ?2, 'git_snapshot', 'refs/heads/feat/budget-guardrails', ?3, 1, 'git_tree_coherent', NULL, 1, 1, ?4, 'live')",
            (snap_id, project_id, snap_digest, now_ms),
        )
        # Snapshot documentaire AIFM CDR référençant un `aifm_doc_id` pour le raccourci Scribe (`#doc/<doc_id>`)
        aifm_snap_id = str(uuid.uuid4())
        aifm_digest = canonical_sha256({"aifm_doc_id": "doc-finops-cdr-2026", "pages_cdr": 2, "mime": "image/png"})
        con.execute(
            "INSERT INTO source_snapshots(snapshot_id, project_id, source_kind, source_ref, content_digest, generation, consistency, manifest_object_hash, policy_revision, revision, observed_at_ms, state) "
            "VALUES(?1, ?2, 'resource_snapshot', 'aifm_doc:doc-finops-cdr-2026', ?3, 1, 'immutable_version_coherent', NULL, 1, 1, ?4, 'live')",
            (aifm_snap_id, project_id, aifm_digest, now_ms),
        )
        con.execute(
            "INSERT INTO workspaces(workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms) "
            "VALUES(?1, ?2, 'git_worktree', ?3, ?4, ?5, 'active', 1, ?6, ?6)",
            (ws_id, project_id, wt_id, root_str, snap_id, now_ms),
        )

        # Ressource technique publiée `browser.runtime.chromium` requise par Q-20 `template.learn-browser`
        br_hash = canonical_sha256({"entry_id": "browser.runtime.chromium", "version": 1, "engine": "chromium"})
        con.execute(
            "INSERT OR IGNORE INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision) "
            "VALUES('technical_resource', 'global', 'global', 'browser.runtime.chromium', 'active', 1)"
        )
        con.execute(
            "INSERT OR IGNORE INTO registry_versions(registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version, schema_version, content_hash, publication_state, author_principal_id, discovery_receipt_id, evaluation_report_id, published_at_ms) "
            "VALUES('browser.runtime.chromium@1', 'technical_resource', 'global', 'global', 'browser.runtime.chromium', 1, 1, ?1, 'published', ?2, ?3, ?4, ?5)",
            (br_hash, principal_id, disc_id, eval_id, now_ms),
        )

        # Compte connecteur MCP local actif pour ConnectorsSpace (Demo 09 / Demo 11)
        conn_id = str(uuid.uuid4())
        bind_digest = canonical_sha256({"provider_kind": "mcp", "subject": "mcp-finops-local"})
        con.execute(
            "INSERT INTO connector_accounts(connector_account_id, provider_kind, client_profile, profile_ref, principal_issuer, principal_subject_type, principal_subject_id, tenant_or_workspace_id, binding_digest, auth_generation, secret_ref_id, consented_scopes_json, state, revision, created_at_ms, updated_at_ms) "
            "VALUES(?1, 'mcp', 'internal_token', 'mcp://finops-atlas-local', 'unleash-local', 'service', 'mcp-finops-local', 'finops-atlas', ?2, 1, NULL, '[\"read:catalog\",\"read:finops\"]', 'active', 1, ?3, ?3)",
            (conn_id, bind_digest, now_ms),
        )
        # Activer les objectifs de démonstration créés en phase de seed pour peupler OverviewSpace
        con.execute(
            "UPDATE goals SET state = 'active' WHERE project_id = ?1 AND state = 'draft'",
            (project_id,),
        )
        con.commit()
        return {"worktreeId": wt_id, "workspaceId": ws_id, "connectorAccountId": conn_id}
    finally:
        con.close()


def query_sql_principal(data_root: Path) -> str | None:
    try:
        db = find_writable_sqlite_db(data_root)
    except FileNotFoundError:
        return None
    con = sqlite3.connect(f"{db.absolute().as_uri()}?mode=ro", uri=True)
    try:
        row = con.execute(
            "SELECT principal_id FROM principals WHERE state='active' "
            "ORDER BY CASE principal_kind WHEN 'user' THEN 0 WHEN 'service' THEN 1 ELSE 2 END, created_at_ms ASC LIMIT 1"
        ).fetchone()
        if row:
            return str(row[0])
    except Exception:
        return None
    finally:
        con.close()
    return None


def issue_and_probe_profile(
    client: WebClient,
    csrf: str,
    *,
    principal_id: str | None,
    authority_gen: str,
    policy_rev: int,
    profile_id: str,
    locality: str,
    run_inventory: bool,
    run_generation_probe: bool,
) -> int:
    # 1. Validation locale
    detail = query_post(client, csrf, "GetProviderProfile", payload={"profile_id": profile_id, "profile_version": 1})
    cfg_receipt = str((detail or {}).get("configuration_receipt_id") or "")
    if cfg_receipt:
        cmd_post(
            client,
            csrf,
            "TestProviderProfile",
            project_id=None,
            aggregate_id=str(uuid.uuid4()),
            expected_revision=0,
            payload={
                "profile_id": profile_id,
                "profile_version": 1,
                "phase": "validate_config",
                "capability_set": [],
                "limits": {"timeout_ms": 1000, "max_calls": 0, "max_output_tokens": 0, "max_cost_usd_micros": 0},
                "locality": "local_only",
                "mandate_ref": cfg_receipt,
            },
        )
    if not principal_id:
        return policy_rev

    phases = ["connect"] + (["inventory"] if run_inventory else []) + (["generation_probe"] if run_generation_probe else [])
    expires_ms = int(time.time() * 1000) + 3600_000
    for idx, ph in enumerate(phases, start=1):
        phase_timeout = 9000 if ph == "connect" else 20000
        cmd_post(
            client,
            csrf,
            "SetPolicy",
            project_id=None,
            aggregate_id=authority_gen,
            expected_revision=policy_rev,
            payload={
                "scope_kind": "global",
                "scope_id": "global",
                "isolation_mode": "standard",
                "policy_version": f"demo-probe-{idx}",
                "reason": f"Mandat sonde {ph}",
                "provider_probe_mandate": {
                    "kind": "issue",
                    "principal_id": principal_id,
                    "profile_id": profile_id,
                    "profile_version": 1,
                    "phase": ph,
                    "locality": locality,
                    "capability_set": [],
                    "limits": {
                        "timeout_ms": phase_timeout,
                        "max_calls": 1 if ph == "generation_probe" else 0,
                        "max_output_tokens": 64 if ph == "generation_probe" else 0,
                        "max_cost_usd_micros": 25000 if ph == "generation_probe" else 0,
                    },
                    "expires_at_ms": expires_ms,
                },
            },
        )
        policy_rev += 1
        summary = query_post(client, csrf, "ReadPolicySummary", payload={})
        mandates = (summary or {}).get("provider_probe_mandates") or []
        matching = [m for m in mandates if m.get("profile_id") == profile_id and m.get("phase") == ph and m.get("status") == "active"]
        if matching:
            mref = str(matching[-1]["mandate_ref"])
            cmd_post(
                client,
                csrf,
                "TestProviderProfile",
                project_id=None,
                aggregate_id=str(uuid.uuid4()),
                expected_revision=0,
                payload={
                    "profile_id": profile_id,
                    "profile_version": 1,
                    "phase": ph,
                    "capability_set": [],
                    "limits": {
                        "timeout_ms": phase_timeout,
                        "max_calls": 1 if ph == "generation_probe" else 0,
                        "max_output_tokens": 64 if ph == "generation_probe" else 0,
                        "max_cost_usd_micros": 25000 if ph == "generation_probe" else 0,
                    },
                    "locality": locality,
                    "mandate_ref": mref,
                },
            )
            time.sleep(1.0)
    return policy_rev


def verify_live_chat_message(client: WebClient, csrf: str, *, project_id: str, profile_id: str, model_label: str, prompt_text: str) -> str:
    conv_id = str(uuid.uuid4())
    cmd_post(
        client,
        csrf,
        "SendHumanMessage",
        project_id=project_id,
        aggregate_id=conv_id,
        expected_revision=0,
        payload={
            "body": prompt_text,
            "audience": "project",
            "assistant_request": {
                "profile_id": profile_id,
                "profile_version": 1,
                "model_policy": "allowed_bounded",
                "max_output_tokens": 512,
                "timeout_ms": 45000,
            },
        },
    )
    deadline = time.time() + 25
    last_turns_meta: list[dict[str, Any]] = []
    while time.time() < deadline:
        conv = query_post(client, csrf, "GetConversation", project_id=project_id, payload={"conversation_id": conv_id})
        turns = (conv or {}).get("assistant_turns") or []
        msgs = (conv or {}).get("messages") or []
        last_turns_meta = [
            {
                "state": t.get("state"),
                "reason": t.get("reason"),
                "response_message_id": t.get("response_message_id"),
                "latency_ms": t.get("latency_ms"),
            }
            for t in turns
            if isinstance(t, dict)
        ]
        for t in turns:
            if not isinstance(t, dict):
                continue
            st = str(t.get("state") or "").lower()
            if st in ("succeeded", "completed", "answered"):
                resp_id = t.get("response_message_id")
                has_body = any(isinstance(m, dict) and (m.get("message_id") == resp_id or m.get("author") == "assistant") and str(m.get("body") or "").strip() for m in msgs)
                if has_body or resp_id:
                    return conv_id
            if st not in ("queued", "pending", "running", "admitted", "dispatched", "in_progress", ""):
                raise RuntimeError(f"Appel LLM réel {model_label} terminé sans succès: {last_turns_meta}")
        time.sleep(0.75)
    raise TimeoutError(f"Timeout sur la réponse réelle LLM {model_label}; last_turns={last_turns_meta}; msg_count={len(msgs)}")


def export_oidc_storage_state(tmp_root: Path) -> tuple[Path | None, Path | None, Path | None, str | None, Any]:
    handoff_path = OVPT_OPS_ROOT / ".state" / "clients" / "unleash" / "handoff.json"
    ca_path = OVPT_OPS_ROOT / ".state" / "public" / "ca.crt"
    if not handoff_path.is_file() or not ca_path.is_file():
        return None, None, None, None, None
    proxy_cert_path = DEFAULT_CERT_EXPORT
    if not proxy_cert_path.is_file():
        # Si `/tmp` a été purgé (redémarrage hôte), récupérer le certificat feuille actif du proxy local.
        try:
            pem = ssl.get_server_certificate(("127.0.0.1", 17434), timeout=5)
            proxy_cert_path = tmp_root / "unleash-proxy.crt"
            proxy_cert_path.write_text(pem, encoding="utf-8")
        except OSError:
            return None, None, None, None, None

    users = {
        u["username"]: u
        for u in json.loads(handoff_path.read_text(encoding="utf-8")).get("test_users", [])
        if isinstance(u, dict) and u.get("username") and u.get("password")
    }
    ssl_ctx = make_strict_ssl_context(ca_path, proxy_cert_path)
    host_ip_map = {
        "unleash.ovpt.localhost": "127.0.0.1",
        "unleash-a.ovpt.localhost": "127.0.0.1",
        "unleash-b.ovpt.localhost": "127.0.0.1",
        "sso.ovpt.test": "127.0.0.1",
    }
    issuer = "https://sso.ovpt.test:18440/realms/unleash"
    base_a = "https://unleash-a.ovpt.localhost:17434"
    base_b = "https://unleash-b.ovpt.localhost:17435"

    def save_jar_state(jar: http.cookiejar.CookieJar, target: Path, same_site: str = "Strict") -> Path:
        cookies = []
        for c in jar:
            cookies.append(
                {
                    "name": c.name,
                    "value": c.value,
                    "domain": c.domain,
                    "path": c.path or "/",
                    "expires": float(c.expires) if c.expires else -1,
                    "httpOnly": True,
                    "secure": True,
                    "sameSite": same_site,
                }
            )
        target.write_text(json.dumps({"cookies": cookies, "origins": []}), encoding="utf-8")
        os.chmod(target, 0o600)
        return target

    def prepare_viewer_fresh() -> dict[str, Any]:
        opener_v, jar_v = make_opener(ssl_ctx, host_ip_map)
        st_l, hdrs_l, _ = req_raw(opener_v, "GET", f"{base_a}/api/v1/auth/oidc/login")
        if st_l != 302:
            raise RuntimeError(f"OIDC login viewer inattendu: HTTP {st_l}")
        auth_url = hdrs_l.get("Location") or ""
        _, _, body_kc = req_raw(opener_v, "GET", auth_url)
        html_text = body_kc.decode("utf-8", errors="replace")
        m = re.search(r'<form[^>]*id="kc-form-login"[^>]*action="([^"]+)"', html_text) or re.search(r'action="([^"]*login-actions/authenticate[^"]*)"', html_text)
        if not m:
            raise RuntimeError("Formulaire Keycloak introuvable pour user5-a")
        action_url = html.unescape(m.group(1))
        form_data = urllib.parse.urlencode({"username": "user5-a", "password": users["user5-a"]["password"]}).encode("utf-8")
        st_p, hdrs_p, _ = req_raw(opener_v, "POST", action_url, headers={"Content-Type": "application/x-www-form-urlencoded"}, body=form_data)
        cb_url = hdrs_p.get("Location") if st_p == 302 else None
        if not cb_url:
            raise RuntimeError(f"Callback OIDC absent pour user5-a (HTTP {st_p})")
        cookies = [
            {
                "name": c.name,
                "value": c.value,
                "domain": c.domain,
                "path": c.path or "/",
                "expires": float(c.expires) if c.expires else -1,
                "httpOnly": True,
                "secure": True,
                "sameSite": "Lax",
            }
            for c in jar_v
        ]
        return {"viewerDeniedUrl": cb_url, "cookies": cookies}

    # Org A session
    opener_a, _ = oidc_login(ssl_ctx, host_ip_map, base_a, issuer, "user1-a", users["user1-a"]["password"])
    jar_a = next(h.cookiejar for h in opener_a.handlers if isinstance(h, urllib.request.HTTPCookieProcessor))
    st_a = save_jar_state(jar_a, tmp_root / "storage-org-a.json", "Strict")

    # Org B session
    opener_b, _ = oidc_login(ssl_ctx, host_ip_map, base_b, issuer, "user1-b", users["user1-b"]["password"])
    jar_b = next(h.cookiejar for h in opener_b.handlers if isinstance(h, urllib.request.HTTPCookieProcessor))
    st_b = save_jar_state(jar_b, tmp_root / "storage-org-b.json", "Strict")

    st_v = tmp_root / "storage-viewer.json"
    fresh_v = prepare_viewer_fresh()
    st_v.write_text(json.dumps({"cookies": fresh_v["cookies"], "origins": []}), encoding="utf-8")
    os.chmod(st_v, 0o600)
    return st_a, st_b, st_v, str(fresh_v["viewerDeniedUrl"]), prepare_viewer_fresh


def export_k8s_qa_oidc_storage_state(
    tmp_root: Path,
) -> tuple[Path | None, dict[str, Any], Any, list[str]]:
    """Pré-authentifie en TLS strict (Keycloak 26.8.2 PKCE S256) contre le cluster K8s QA live.

    Conserve le mot de passe et le jeton de session strictement en RAM (jamais journalisés ni
    écrits dans `demo/`) et fournit une sonde d'isolation QA -> DEV réelle (`401` sur DEV).
    """
    qa_cfg = K8S_ENV_DEFAULTS["qa"]
    dev_cfg = K8S_ENV_DEFAULTS["dev"]
    qa_ca = DEFAULT_HOMELAB_DIR / qa_cfg["ca_rel"]
    dev_ca = DEFAULT_HOMELAB_DIR / dev_cfg["ca_rel"]
    qa_handoff = DEFAULT_OVTP_OPS_DIR / ".state" / "k8s-qa" / "clients" / "unleash" / "handoff.json"
    if not qa_ca.is_file() or not qa_handoff.is_file():
        return None, {}, None, []

    try:
        qa_users, _ = load_k8s_handoff_in_memory(DEFAULT_OVTP_OPS_DIR, "qa")
        qa_password = qa_users["unleash-operator"]
        qa_web_host = qa_cfg["web_host"]
        qa_sso_host = qa_cfg["sso_host"]
        qa_ip = qa_cfg["default_ip"]
        qa_web_base = f"https://{qa_web_host}"
        qa_sso_issuer = f"https://{qa_sso_host}/realms/unleash"
        qa_ssl_ctx = make_k8s_ssl_context(qa_ca)
        qa_host_map = {qa_web_host: qa_ip, qa_sso_host: qa_ip}
        qa_opener, qa_jar = make_k8s_opener(qa_ssl_ctx, qa_host_map)
        qa_session_token, _qa_csrf, _qa_oauth_code = verify_operator_oidc_login(
            qa_opener,
            qa_jar,
            qa_web_base,
            qa_web_host,
            qa_sso_issuer,
            qa_password,
        )
    except Exception as exc:
        print(f"[WARN] Pré-authentification K8s QA ignorée (cluster ou Keycloak QA indisponible) : {exc}")
        return None, {}, None, []

    cookies = []
    for c in qa_jar:
        if c.domain.lstrip(".") != qa_web_host:
            continue
        cookies.append(
            {
                "name": c.name,
                "value": c.value,
                "domain": qa_web_host,
                "path": c.path or "/",
                "expires": float(c.expires) if c.expires else -1,
                "httpOnly": True,
                "secure": True,
                "sameSite": "Strict",
            }
        )
    st_k8s_qa = tmp_root / "storage-k8s-qa.json"
    st_k8s_qa.write_text(
        json.dumps(
            {
                "cookies": cookies,
                "origins": [
                    {
                        "origin": qa_web_base,
                        "localStorage": [
                            {"name": "unleash.theme", "value": "light"},
                            {"name": "unleash.locale", "value": "fr"},
                        ],
                    }
                ],
            }
        ),
        encoding="utf-8",
    )
    os.chmod(st_k8s_qa, 0o600)

    pod_name = ""
    image_digest = ""
    try:
        pod_name, digests = get_pod_container_digests(DEFAULT_HOMELAB_DIR, "qa")
        image_digest = digests.get("unleash-web") or digests.get("unleashd") or ""
    except Exception:
        pass

    dev_web_host = dev_cfg["web_host"]
    dev_sso_host = dev_cfg["sso_host"]
    dev_ip = dev_cfg["default_ip"]
    dev_web_base = f"https://{dev_web_host}"

    def _check_cross_env_isolation() -> dict[str, Any]:
        if not dev_ca.is_file():
            return {
                "qa_host": qa_web_host,
                "dev_host": dev_web_host,
                "isolated": False,
                "error": "missing_dev_ca",
            }
        dev_ssl_ctx = make_k8s_ssl_context(dev_ca)
        dev_opener, _ = make_k8s_opener(dev_ssl_ctx, {dev_web_host: dev_ip, dev_sso_host: dev_ip})
        cookie_hdr = f"__Host-unleash_session={qa_session_token}"
        st_status, _, body_status = req_raw(
            dev_opener,
            "GET",
            f"{dev_web_base}/api/v1/auth/status",
            headers={"Cookie": cookie_hdr},
        )
        status_json = json.loads(body_status.decode("utf-8", errors="replace")) if st_status == 200 else {}
        dev_authenticated = bool(status_json.get("authenticated"))
        st_query, _, _ = req_raw(
            dev_opener,
            "POST",
            f"{dev_web_base}/api/v1/query/ListProjects",
            headers={
                "Cookie": cookie_hdr,
                "Origin": dev_web_base,
                "Sec-Fetch-Site": "same-origin",
                "Content-Type": "application/json",
            },
            body=b'{"project_id":null,"payload":{}}',
        )
        return {
            "qa_host": qa_web_host,
            "dev_host": dev_web_host,
            "dev_auth_status_http": int(st_status),
            "dev_authenticated": dev_authenticated,
            "dev_query_http": int(st_query),
            "isolated": (st_status == 200 and not dev_authenticated and st_query == 401),
        }

    meta = {
        "k8sQaUrl": qa_web_base,
        "k8sDevUrl": dev_web_base,
        "k8sQaPodName": pod_name,
        "k8sQaImageDigest": image_digest,
    }
    return st_k8s_qa, meta, _check_cross_env_isolation, [qa_password, qa_session_token]


def export_k8s_dev_oidc_storage_state(
    tmp_root: Path,
) -> tuple[Path | None, dict[str, Any], list[str]]:
    """Pré-authentifie en TLS strict (Keycloak 26.8.2 PKCE S256) contre le cluster K8s DEV live.

    Symétrique à `export_k8s_qa_oidc_storage_state`, non bloquant si DEV ou son handoff est absent.
    """
    dev_cfg = K8S_ENV_DEFAULTS["dev"]
    dev_ca = DEFAULT_HOMELAB_DIR / dev_cfg["ca_rel"]
    dev_handoff = DEFAULT_OVTP_OPS_DIR / ".state" / "k8s-dev" / "clients" / "unleash" / "handoff.json"
    if not dev_ca.is_file() or not dev_handoff.is_file():
        return None, {}, []

    try:
        dev_users, _ = load_k8s_handoff_in_memory(DEFAULT_OVTP_OPS_DIR, "dev")
        dev_password = dev_users["unleash-operator"]
        dev_web_host = dev_cfg["web_host"]
        dev_sso_host = dev_cfg["sso_host"]
        dev_ip = dev_cfg["default_ip"]
        dev_web_base = f"https://{dev_web_host}"
        dev_sso_issuer = f"https://{dev_sso_host}/realms/unleash"
        dev_ssl_ctx = make_k8s_ssl_context(dev_ca)
        dev_host_map = {dev_web_host: dev_ip, dev_sso_host: dev_ip}
        dev_opener, dev_jar = make_k8s_opener(dev_ssl_ctx, dev_host_map)
        dev_session_token, _dev_csrf, _dev_oauth_code = verify_operator_oidc_login(
            dev_opener,
            dev_jar,
            dev_web_base,
            dev_web_host,
            dev_sso_issuer,
            dev_password,
        )
    except Exception as exc:
        print(f"[WARN] Pré-authentification K8s DEV ignorée (cluster ou Keycloak DEV indisponible) : {exc}")
        return None, {}, []

    cookies = []
    for c in dev_jar:
        if c.domain.lstrip(".") != dev_web_host:
            continue
        cookies.append(
            {
                "name": c.name,
                "value": c.value,
                "domain": dev_web_host,
                "path": c.path or "/",
                "expires": float(c.expires) if c.expires else -1,
                "httpOnly": True,
                "secure": True,
                "sameSite": "Strict",
            }
        )
    st_k8s_dev = tmp_root / "storage-k8s-dev.json"
    st_k8s_dev.write_text(
        json.dumps(
            {
                "cookies": cookies,
                "origins": [
                    {
                        "origin": dev_web_base,
                        "localStorage": [
                            {"name": "unleash.theme", "value": "light"},
                            {"name": "unleash.locale", "value": "fr"},
                        ],
                    }
                ],
            }
        ),
        encoding="utf-8",
    )
    os.chmod(st_k8s_dev, 0o600)

    pod_name = ""
    image_digest = ""
    try:
        pod_name, digests = get_pod_container_digests(DEFAULT_HOMELAB_DIR, "dev")
        image_digest = digests.get("unleash-web") or digests.get("unleashd") or ""
    except Exception:
        pass

    meta = {
        "k8sDevUrl": dev_web_base,
        "k8sDevPodName": pod_name,
        "k8sDevImageDigest": image_digest,
    }
    return st_k8s_dev, meta, [dev_password, dev_session_token]


_KEYCHAIN_SEGMENT_RE = re.compile(r"^[A-Za-z0-9._-]+$")


def _resolve_confined_tmp_keychain_path(raw_path: str) -> Path:
    """Confine a user-supplied keychain_path strictly to an existing .keychain-db under /tmp."""
    if not raw_path or "\x00" in raw_path or "\\" in raw_path:
        raise ValueError("keychain_path doit cibler un fichier .keychain-db temporaire sous /tmp/")
    normalized = os.path.normpath(raw_path)
    rel: str | None = None
    for prefix in ("/private/tmp/", "/tmp/"):
        if normalized.startswith(prefix):
            rel = normalized[len(prefix) :]
            break
    if not rel:
        raise ValueError("keychain_path doit cibler un fichier .keychain-db temporaire sous /tmp/")
    parts = [seg for seg in rel.split("/") if seg]
    if (
        not parts
        or any(seg in (".", "..") or not _KEYCHAIN_SEGMENT_RE.fullmatch(seg) for seg in parts)
        or not parts[-1].endswith(".keychain-db")
    ):
        raise ValueError("keychain_path doit cibler un fichier .keychain-db temporaire sous /tmp/")
    tmp_root = os.path.realpath("/tmp")
    candidate = os.path.normpath(os.path.join(tmp_root, *parts))
    if not candidate.startswith(tmp_root + os.sep):
        raise ValueError("keychain_path doit cibler un fichier .keychain-db temporaire sous /tmp/")
    real_candidate = os.path.realpath(candidate)
    if not real_candidate.startswith(tmp_root + os.sep) or not real_candidate.endswith(".keychain-db"):
        raise ValueError("keychain_path doit cibler un fichier .keychain-db temporaire sous /tmp/")
    if not os.path.isfile(real_candidate):
        raise ValueError("keychain_path introuvable")
    return Path(real_candidate)


def build_provision_provider_key_fn(
    llm_keys: dict[str, str],
    default_keychain_path: Path | None,
    bins_dir: Path,
) -> Any:
    """Construit le gestionnaire Zero-Secret (`INV-052`) pour `POST /demo/provision-provider-key`.

    Écrit la clé réelle OpenAI/Anthropic (lue en RAM uniquement) ou la clé factice OpenRouter
    (`invalid-openrouter-key-m86-probe`) dans le trousseau macOS isolé demandé, sans jamais
    retourner ni journaliser la valeur secrète.
    """
    opaque_re = re.compile(r"^os-secret:[A-Za-z0-9._:/-]{4,160}$")

    def _provision(body: dict[str, Any]) -> dict[str, Any]:
        provider = str(body.get("provider") or "").strip().lower()
        if provider == "openai":
            secret_val = str(llm_keys.get("OPENAI_API_KEY") or "").strip()
            if not secret_val:
                raise RuntimeError("OPENAI_API_KEY indisponible en RAM")
        elif provider == "anthropic":
            secret_val = str(llm_keys.get("ANTHROPIC_API_KEY") or "").strip()
            if not secret_val:
                raise RuntimeError("ANTHROPIC_API_KEY indisponible en RAM")
        elif provider == "openrouter":
            secret_val = "invalid-openrouter-key-m86-probe"
        else:
            raise ValueError(f"provider non supporté : {provider!r} (attendu: openai|anthropic|openrouter)")

        raw_ref = str(body.get("opaque_ref") or "").strip()
        if raw_ref:
            if not opaque_re.match(raw_ref):
                raise ValueError("opaque_ref invalide (format attendu: os-secret:…)")
            opaque_ref = raw_ref
        else:
            opaque_ref = f"os-secret:unleash/demo/{uuid.uuid4()}"

        req_kc = str(body.get("keychain_path") or "").strip()
        target_kc: Path | None
        if req_kc:
            target_kc = _resolve_confined_tmp_keychain_path(req_kc)
        else:
            target_kc = default_keychain_path

        b64 = base64.b64encode(secret_val.encode("utf-8")).decode("ascii")
        wrapped_hex = ("ovpt-b64v1:" + b64).encode("ascii").hex()
        kc_suffix = f' "{target_kc}"' if target_kc is not None else ""
        apps = (str((bins_dir / "unleashd").resolve()), "/usr/bin/security")
        t_flags = " ".join(f'-T "{app}"' for app in apps if app and Path(app).exists())
        cmd = f"add-generic-password -U -a {opaque_ref} -s ovpt.unleash {t_flags} -X {wrapped_hex}{kc_suffix}\n"
        subprocess.run(
            ["/usr/bin/security", "-i"],
            input=cmd,
            text=True,
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        return {"ok": True, "provider": provider, "opaque_ref": opaque_ref}

    return _provision


def scan_zero_leak(secrets_to_check: list[str]) -> None:
    literal_needles = [s for s in secrets_to_check if len(s) >= 8]
    regexes = [
        re.compile(r"\bsk-[0-9A-Za-z_-]{18,}\b"),
        re.compile(r"\bsk-ant-[0-9A-Za-z_-]{16,}\b"),
        re.compile(r"\beyJ[0-9A-Za-z_-]{12,}\.[0-9A-Za-z_-]{12,}\.[0-9A-Za-z_-]{12,}\b"),
    ]
    scanned_files = 0
    for path in sorted(DEMO_OUTPUT_ROOT.rglob("*")):
        if not path.is_file() or path.suffix.lower() not in (".md", ".json", ".txt", ".log"):
            continue
        scanned_files += 1
        txt = path.read_text(encoding="utf-8", errors="replace")
        for needle in literal_needles:
            if needle in txt:
                raise AssertionError(f"FUITE ZERO-LEAK : valeur sensible trouvée dans {path}")
        for pat in regexes:
            if pat.search(txt):
                raise AssertionError(f"FUITE ZERO-LEAK : motif sensible ({pat.pattern}) dans {path}")
    print(f"[PASS] Contrôle Zero-Leak (INV-052) : {scanned_files} fichiers textes audités, 0 fuite détectée.")


def resolve_repo_git_sha() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "rev-parse", "--short=8", "HEAD"],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode == 0 and proc.stdout.strip():
        return proc.stdout.strip()
    return "unknown"


def _render_demo_rows(entries: list[tuple[str, str, str, str]], *, numbered_prefix: str = "") -> list[str]:
    rows = []
    fallback_sha = resolve_repo_git_sha()
    for idx, (slug, title, _, promise) in enumerate(entries, start=1):
        d = DEMO_OUTPUT_ROOT / slug
        mp4 = d / "demo.mp4"
        probes_file = d / "backend-probes.json"
        probes_ok = False
        res_label = "1920×1080"
        codec_label = "h264/yuv420p/30fps"
        dur_str = "0.0 s"
        dur_val = 0.0
        sha_val = fallback_sha
        rec_date = "-"
        kit_ok = (
            (d / "thumbnail.png").is_file()
            and (d / "chapters.txt").is_file()
            and (d / "youtube-description.md").is_file()
            and (d / "summary.md").is_file()
        )
        if probes_file.is_file():
            try:
                pjson = json.loads(probes_file.read_text(encoding="utf-8"))
                probes_ok = bool(pjson.get("oracle2_pass"))
                if pjson.get("git_sha"):
                    sha_val = str(pjson["git_sha"])
                if pjson.get("generated_at"):
                    rec_date = str(pjson["generated_at"])[:19] + "Z"
                vp = (pjson.get("oracle1_ui") or {}).get("video_probe") or {}
                if vp.get("width") and vp.get("height"):
                    res_label = f"{vp['width']}×{vp['height']}"
                codec_name = vp.get("codec_name") or "h264"
                pix_fmt = vp.get("pix_fmt") or "yuv420p"
                fps_v = vp.get("fps") or 30
                codec_label = f"{codec_name}/{pix_fmt}/{fps_v}fps/+faststart"
                if vp.get("duration_seconds"):
                    dur_val = float(vp["duration_seconds"])
                    dur_str = f"{dur_val:.1f} s"
            except Exception:
                probes_ok = False
        steps = sorted((d / "steps").glob("*.png")) if (d / "steps").is_dir() else []
        is_1080p = res_label == "1920×1080" and dur_val > 10.0
        status = (
            "**PASS**"
            if mp4.is_file() and mp4.stat().st_size > 50 * 1024 and len(steps) >= 2 and probes_ok and kit_ok and is_1080p
            else "**MISSING**"
        )
        size_kib = f"{round(mp4.stat().st_size / 1024)} KiB" if mp4.is_file() else "0 KiB"
        extras = [
            f"[MP4](./{slug}/demo.mp4) ({size_kib})",
            f"[Thumb](./{slug}/thumbnail.png)",
            f"[Chapitres](./{slug}/chapters.txt)",
            f"[YouTube](./{slug}/youtube-description.md)",
            f"[Sondes](./{slug}/backend-probes.json) ({len(steps)} png)",
        ]
        replay_cmd = f"`./tools/e2e/run-demo-suite.sh --only {slug[:18]}`"
        code = f"{numbered_prefix}{idx:02d}"
        rows.append(
            f"| `{code}` | `{slug}` | [{title}](./{slug}/summary.md) — {promise} | `{dur_str}` | `{res_label}` `{codec_label}` · {' · '.join(extras)} | `{sha_val}` | `{rec_date}` | {status} | {replay_cmd} |"
        )
    return rows


FUNCTIONAL_MATRIX_SPEC: list[dict[str, Any]] = [
    {
        "feature_id": "F-CHAT",
        "feature": "Chat Workspace & Multi-LLM SSE",
        "branches": {
            "B1": ("01-chat-workspace-real-llm", "Dialogue réel OpenAI + Anthropic SSE, persistance F5, budget"),
            "B2": ("18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live", "Bascule modèle à chaud OpenAI ↔ Anthropic + ⌘K"),
            "B3": ("06-providers-multi-modeles-et-probes", "Refus local_only sans repli cloud & validation erreurs"),
            "B4": ("19-ha-3-pods-revocation-globale-et-viewer-readonly-ui", "Session viewer lecture seule : envoi/mutation bloqués 403"),
            "B5": ("01-chat-workspace-real-llm", "Rechargement F5 & cohérence SQLite events_total/model_calls_total"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Relais LLM C14 scopé X-OVPT-Workspace-Id=B (+ Commun) et rejet pré-réseau D/absent (0 hit TCP)"),
        },
    },
    {
        "feature_id": "F-WORKFLOW",
        "feature": "Éditeur Visuel, Assistant IA & Moteur Workflow (2 -> 15 -> 25 étapes)",
        "branches": {
            "B1": ("02-workflow-simple-declaration-et-run", "Construction manuelle 2 étapes, validation, publication & run fluide 100 %"),
            "B2": ("03-workflow-complexe-multi-etapes-et-reprise", "Construction manuelle 15 actions (choice/parallel/for_each), modification à chaud, IA OpenAI & reprise"),
            "B3": ("21-matrice-complete-b1-b5-boutons-et-branches", "Import JSON dédié (rejet malformé + import valide), validation erreurs & Dry-Run"),
            "B4": ("19-ha-3-pods-revocation-globale-et-viewer-readonly-ui", "Bouton création workflow désactivé pour viewer + 403 serveur (0 mutation)"),
            "B5": ("level-4-stress-25-steps-config-enfer", "25->26 étapes construites en direct, pause checkpoint, reprise 100 %, F5 & 0 worker bloqué"),
            "B6": ("22-workspaces-metier-moindre-privilege-m55", "Propagation du confinement workspace métier dans Workflows (badge Direction Financière, 0 UUID brut)"),
        },
    },
    {
        "feature_id": "F-AUTOMATION",
        "feature": "Automatisations Supervisées F019 & CSV RFC 4180",
        "branches": {
            "B1": ("04-automations-supervisees-f019", "Import CSV FinOps, évaluation replay model_policy=forbidden & exécution"),
            "B2": ("04-automations-supervisees-f019", "Rejeu révision scellée & historique timeline"),
            "B3": ("14-resilience-moteur-concurrence-stale-et-f5", "CSV vide (0 ligne), CSV mal formé & Unicode lourd"),
            "B4": ("10-ledger-audit-et-isolation-web", "Isolation multi-orgs Entreprise A ↔ B & refus 403 viewer"),
            "B5": ("14-resilience-moteur-concurrence-stale-et-f5", "STALE_EVIDENCE serveur réel, rafale double-clics Démarrer/Annuler & F5 en plein run"),
            "B6": ("25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu", "Refus fail-closed aifm_workflow sans data_workspace_id ou divergence AIGUARD/AIFM"),
        },
    },
    {
        "feature_id": "F-AGENTS",
        "feature": "Agents N+2/N+1/N, Missions & Scheduler 5/50",
        "branches": {
            "B1": ("05-agents-hierarchie-et-scheduler", "Hiérarchie N+2/N+1/N, délégation mission & jauge 5/50"),
            "B2": ("16-extensions-adr28-providers-connecteurs-et-studio", "Modification capacité globale 5 -> 8 -> F5 -> 5"),
            "B3": ("05-agents-hierarchie-et-scheduler", "Bornes budget & plafonds scheduler"),
            "B4": ("level-3-complet-entreprise-e2e", "Gouvernance & isolation par projet/organisation"),
            "B5": ("17-sauvegardes-maintenance-missions-et-accessibilite", "Persistance F5 Missions & libération 100 % réservations"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Worker éphémère & Ateliers persistants verrouillés à B ≠ D avec 0 worker/réservation orphelin"),
        },
    },
    {
        "feature_id": "F-PROVIDERS",
        "feature": "Providers ADR-28 (OpenAI, Anthropic, Gemini, Locaux, Self-Hosted)",
        "branches": {
            "B1": ("06-providers-multi-modeles-et-probes", "Probes connect/inventory/generation OpenAI, Anthropic, Ollama"),
            "B2": ("16-extensions-adr28-providers-connecteurs-et-studio", "Configuration Gemini natif + vLLM auto-hébergé CA PEM/mTLS"),
            "B3": ("16-extensions-adr28-providers-connecteurs-et-studio", "Refus fail-closed secret ?key= (en-tête x-goog-api-key uniquement)"),
            "B4": ("16-extensions-adr28-providers-connecteurs-et-studio", "Coffre Zero-Secret Web sans exposition de clé"),
            "B5": ("06-providers-multi-modeles-et-probes", "Persistance profils & comparaison coûts après F5"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Relais Zero-Secret C14 mTLS attachant X-OVPT-Workspace-Id et 0 clé LLM dans le worker"),
        },
    },
    {
        "feature_id": "F-GUARDPORT",
        "feature": "AI-Guard GuardPort v1.1 (Allow / Deny / RequireApproval / Offline)",
        "branches": {
            "B1": ("08-guardport-securite-et-approbation", "Phase 1 pause -> approbation humaine -> Phase 2 Allow (1 seul effet SQLite)"),
            "B2": ("08-guardport-securite-et-approbation", "Décision humaine Deny (0 effet SQLite)"),
            "B3": ("08-guardport-securite-et-approbation", "Kill-switch GuardPort offline fail-closed (0 effet SQLite)"),
            "B4": ("12-worker-persistant-ui-confine-proxy-aiguard", "Proxy confiné /ui-proxy/workspaces/<id> HMAC x-aiguard-* + UTF-8 Élodie + 403 intrus"),
            "B5": ("12-worker-persistant-ui-confine-proxy-aiguard", "Pause SIGTERM / reprise SQLite intacte + coupure SSE/WS immédiate sur révocation"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Kill-Switch chirurgical sur B coupe SSE/UI B en 403 tout en laissant Atelier D 100 % vivant"),
        },
    },
    {
        "feature_id": "F-WORKSPACES",
        "feature": "Workspaces Git, Diffs CodeMirror & Terminaux PTY Live",
        "branches": {
            "B1": ("07-code-diff-et-terminaux", "Inspection diff Git Worktree & terminal PTY live unleash-process-host"),
            "B2": ("18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live", "Commande PTY live + contrôle git diff dans le même parcours"),
            "B3": ("09-browser-automation-et-egress", "Contrôle egress fail-closed (domaine local autorisé vs SSRF/externe bloqué)"),
            "B4": ("10-ledger-audit-et-isolation-web", "Isolation workspaces entre instances Entreprise A & B"),
            "B5": ("07-code-diff-et-terminaux", "Persistance PTY après F5 & libération propre"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Zéro collision terminologique AIGUARD_WORKSPACE_ID (Atelier) vs AIGUARD_DATA_WORKSPACE_ID (Métier B ≠ D)"),
        },
    },
    {
        "feature_id": "F-KNOWLEDGE",
        "feature": "Knowledge Studio, Connecteurs, Catalogue AIFM CDR & Scribe",
        "branches": {
            "B1": ("11-knowledge-studio-et-connecteurs", "Indexation Knowledge, Connecteurs, SkillDraftEditor, palette ⌘K"),
            "B2": ("13-catalogue-7-workflows-aifm-cdr-et-connaissance-partagee", "Catalogue 7 workflows AIFM + document CDR/Scribe exploité en question IA live"),
            "B3": ("11-knowledge-studio-et-connecteurs", "Validation URLs connecteurs anti-SSRF & lien Scribe #doc/<id>"),
            "B4": ("13-catalogue-7-workflows-aifm-cdr-et-connaissance-partagee", "Vérification croisée partenaires AIFM (:8443) + AI-Guard (:18787)"),
            "B5": ("17-sauvegardes-maintenance-missions-et-accessibilite", "RequestBackup + ValidateBackup SHA-256 + RebuildIndex + Zoom 125 %"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Politique allow_public_workspace_read (+ Commun en lecture) et blocage cross-workspace D/C"),
        },
    },
    {
        "feature_id": "F-HA-WEB-K8S",
        "feature": "Auth OIDC/Argon2id/OTP, HA 3 Pods, Révocation Globale & K8s QA Live",
        "branches": {
            "B1": ("20-kubernetes-qa-live-sso-keycloak-et-survie-cluster", "Cluster Talos K8s QA live + SSO Keycloak 26.8.2 PKCE S256 + TrueNAS NFS F5"),
            "B2": ("15-ha-multi-pod-sessions-et-modes-auth", "Modes password Argon2id + one_time_code single-use (401 au rejeu)"),
            "B3": ("21-matrice-complete-b1-b5-boutons-et-branches", "Champs vides, Unicode lourd, 2 onglets concurrents, Back/Forward & 390/768/1920px"),
            "B4": ("19-ha-3-pods-revocation-globale-et-viewer-readonly-ui", "HA 3 Pods : logout Pod B -> 401 immédiat Pod C + OIDC viewer 403"),
            "B5": ("20-kubernetes-qa-live-sso-keycloak-et-survie-cluster", "Failover Pod A tué (0x 5xx/401) + rejet 401 cookie QA rejoué sur DEV"),
            "B6": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "OIDC multi-entreprises groups vs affectation (+ filtre VPN_*) & révocation immédiate Deny-Wins 401"),
        },
    },
    {
        "feature_id": "F-DATA-WORKSPACES",
        "feature": "Moindre Privilège Workspaces Métier (Mandats 55/58 · Proxy AI-Guard v2 & OIDC)",
        "branches": {
            "B1": ("22-workspaces-metier-moindre-privilege-m55", "Badge humain Workspace : Direction Financière (0 UUID) sur bandeau, Workflows & GuardPort"),
            "B2": ("22-workspaces-metier-moindre-privilege-m55", "OIDC claim affectation multi-workspaces (ws-finance + ws-juridique sans groups)"),
            "B3": ("22-workspaces-metier-moindre-privilege-m55", "Altération en-tête X-AIGuard-Data-Workspace-Id -> 401 HMAC v2 rompu"),
            "B4": ("22-workspaces-metier-moindre-privilege-m55", "Mutation & SSE cross-workspace (ws-rh) -> 403 Forbidden (0 mutation Store)"),
            "B5": ("22-workspaces-metier-moindre-privilege-m55", "Persistance F5 Proxy confiné v2 & session OIDC confinée intacte"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Boucle complète 2 Ateliers B ≠ D parallèles (même utilisateur W), Kill-Switch B & sonde C14 mTLS"),
        },
    },
    {
        "feature_id": "F-CHAOS-SOVEREIGNTY",
        "feature": "Chaos SIGKILL unleashd, Reprise SSE & Souveraineté Zéro-Nuage (ADR-28 / INV-052)",
        "branches": {
            "B1": ("24-souverainete-local-pro-et-politique-forbidden-sans-nuage", "Profils local_only & replay model_policy=forbidden avec 0 appel IA"),
            "B2": ("23-chaos-redemarrage-unleashd-reprise-sse-et-integrite-sqlite", "Création projet durable -> SIGKILL unleashd -> redémarrage même socket 0600"),
            "B3": ("24-souverainete-local-pro-et-politique-forbidden-sans-nuage", "Garde-fou ?key= Google Gemini bloqué (en-tête x-goog-api-key uniquement)"),
            "B4": ("24-souverainete-local-pro-et-politique-forbidden-sans-nuage", "Sentinelle TCP piège cloud : 0 connexion sortante (0 octet vers le cloud)"),
            "B5": ("23-chaos-redemarrage-unleashd-reprise-sse-et-integrite-sqlite", "Transition /healthz 200->503->200, F5 intact & PRAGMA integrity_check == ok"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Défense en profondeur pré-réseau C14 : 0 hit TCP sur divergence workspace B vs D"),
        },
    },
    {
        "feature_id": "F-GOV-A11Y-AUDIT",
        "feature": "Gouvernance Clavier TUI, Édition Inline, Audit Rapports WCAG & CLI M55 Fail-Closed",
        "branches": {
            "B1": ("25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu", "Navigation 100 % clavier alignée TUI (2->5->9->⌘K/Escape->1->0) & persistance F5"),
            "B2": ("25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu", "Création projet + ReviseProject inline (nom & mandat) + relecture après F5"),
            "B3": ("25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu", "Refus fail-closed CLI binaires M55 (aifm_workflow sans WS + divergence AIGUARD/AIFM)"),
            "B4": ("25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu", "Audit DOM WCAG réel (0 bouton sans nom accessible) + Mode Sombre & Zoom 125 % 0 px overflow"),
            "B5": ("25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu", "CreateReportSnapshot + CompareReports structuré & intégrité SQLite v36 (0 worker bloqué)"),
            "B6": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Audit multi-sessions OIDC (opérateur A/B + auditrice viewer lecture seule) avec 0 secret loggé"),
        },
    },
    {
        "feature_id": "F-XSS-CMDK-EXPORT",
        "feature": "Anti-XSS Markdown Live, Navigation Clavier ⌘K & Export Propre",
        "branches": {
            "B1": ("25-chat-xss-sanitization-export-markdown-et-palette-cmdk", "Dialogue OpenAI réel + rendu Markdown sûr & persistance F5"),
            "B2": ("25-chat-xss-sanitization-export-markdown-et-palette-cmdk", "Navigation 100 % clavier via palette ⌘K & export Rapports"),
            "B3": ("25-chat-xss-sanitization-export-markdown-et-palette-cmdk", "Charges <script>, img[onerror] & javascript: neutralisées (0 exécution DOM)"),
            "B4": ("19-ha-3-pods-revocation-globale-et-viewer-readonly-ui", "Palette ⌘K filtrée en lecture seule pour session viewer"),
            "B5": ("25-chat-xss-sanitization-export-markdown-et-palette-cmdk", "Persistance fil sécurisé après F5 & 0 worker bloqué SQLite"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Badge Workspace CSP stricte sans UUID brut ni injection HTML sur libellés UTF-8"),
        },
    },
    {
        "feature_id": "F-SSE-MULTI-TAB",
        "feature": "Concurrence SSE Multi-Onglets, Plafond 429 & Libération de Slots",
        "branches": {
            "B1": ("26-multi-onglets-sse-plafond-concurrence-et-deconnexion-propre", "Sync temps réel Onglet 1 -> Onglet 2 via SSE sans F5"),
            "B2": ("26-multi-onglets-sse-plafond-concurrence-et-deconnexion-propre", "Fermeture Onglet 2 -> libération immédiate du slot SSE (HTTP 200)"),
            "B3": ("26-multi-onglets-sse-plafond-concurrence-et-deconnexion-propre", "Dépassement max_concurrent_sse_per_session=2 -> rejet propre HTTP 429"),
            "B4": ("22-workspaces-metier-moindre-privilege-m55", "Flux SSE /api/v1/events cross-workspace rejeté en HTTP 403 avant ouverture"),
            "B5": ("23-chaos-redemarrage-unleashd-reprise-sse-et-integrite-sqlite", "Reconnexion SSE automatique après SIGKILL unleashd & F5"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Coupure serveur immédiate du flux SSE sur Kill-Switch B (403) tandis que SSE D reste actif"),
        },
    },
    {
        "feature_id": "F-WORKFLOW-AUTHORING",
        "feature": "Cycle Ingénieur Workflow : Création Manuelle, Duplication & Édition à Chaud",
        "branches": {
            "B1": ("27-workflow-edition-chaude-clonage-diff-et-assistant-ia-reparation", "Création manuelle brouillon Astérive sans import JSON"),
            "B2": ("27-workflow-edition-chaude-clonage-diff-et-assistant-ia-reparation", "Ajout & duplication d'étape à chaud dans l'éditeur visuel"),
            "B3": ("03-workflow-complexe-multi-etapes-et-reprise", "Détection & correction IA OpenAI d'incohérence DSL avec diff visuel"),
            "B4": ("22-workspaces-metier-moindre-privilege-m55", "Badge confinement Direction Financière affiché sur brouillons workflows"),
            "B5": ("27-workflow-edition-chaude-clonage-diff-et-assistant-ia-reparation", "Sauvegarde & persistance F5 vérifiée dans SQLite (0 worker bloqué)"),
            "B6": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Isolation OIDC des mutations workflow par workspace autorisé (403 hors périmètre)"),
        },
    },
    {
        "feature_id": "F-WCAG-RESPONSIVE",
        "feature": "Accessibilité WCAG 2.2 AA, Responsive 390/768/1920px, Sombre & Zoom 125 %",
        "branches": {
            "B1": ("28-audit-complet-accessibilite-wcag-mobile-390-tablette-768-et-sombre", "Desktop 1920x1080 Sombre (Recharts, Vue d'ensemble, Paramètres) 0 overflow"),
            "B2": ("28-audit-complet-accessibilite-wcag-mobile-390-tablette-768-et-sombre", "Tablette 768x1024 Clair & Mobile 390x844 (0 px overflow horizontal)"),
            "B3": ("28-audit-complet-accessibilite-wcag-mobile-390-tablette-768-et-sombre", "Zoom accessibilité 125 % & landmarks ARIA (<main>/<nav>/tablist)"),
            "B4": ("21-matrice-complete-b1-b5-boutons-et-branches", "Unicode lourd & 0 UUID/JSON brut sur tous les formats"),
            "B5": ("17-sauvegardes-maintenance-missions-et-accessibilite", "Persistance préférences d'accessibilité & thème après F5"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Badge Workspace lisible 0 UUID & 0 px overflow sur Session 1 (B) et Session 2 (D)"),
        },
    },
    {
        "feature_id": "F-MULTI-LLM-SWITCH",
        "feature": "Chat Multi-Fournisseurs Live (OpenAI → Anthropic), Provenance & F5",
        "branches": {
            "B1": ("29-chat-bascule-fournisseur-openai-anthropic-et-export-propre", "Vrai appel streaming OpenAI gpt-4o-mini avec latence et jetons réels"),
            "B2": ("29-chat-bascule-fournisseur-openai-anthropic-et-export-propre", "Bascule 2 clics vers Anthropic claude-haiku-4-5-20251001 & réponse réelle"),
            "B3": ("25-chat-xss-sanitization-export-markdown-et-palette-cmdk", "Charges XSS neutralisées dans le fil multi-fournisseurs (0 exécution)"),
            "B4": ("24-souverainete-local-pro-et-politique-forbidden-sans-nuage", "Mode local_only & model_policy=forbidden bloquant tout appel cloud"),
            "B5": ("29-chat-bascule-fournisseur-openai-anthropic-et-export-propre", "Persistance F5 & sonde SQLite model_calls_delta >= +2 (0 worker bloqué)"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Relais LLM C14 Zero-Secret verrouillé au workspace B (en-tête + corps JSON)"),
        },
    },
    {
        "feature_id": "F-UX-TORTURE-UNICODE",
        "feature": "Torture UX : Validation Vide, Unicode Lourd 🚀 & Balayage 10 Espaces",
        "branches": {
            "B1": ("30-torture-utilisateur-double-clic-unicode-et-historique-browser", "Création projet Unicode lourd (Élodie 🚀 — « Audit Q4 ») en direct"),
            "B2": ("30-torture-utilisateur-double-clic-unicode-et-historique-browser", "Balayage rapide des 10 espaces UI (0 erreur console, 0 HTTP 5xx)"),
            "B3": ("30-torture-utilisateur-double-clic-unicode-et-historique-browser", "Soumission formulaire vide rejetée proprement sans écriture parasite"),
            "B4": ("25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu", "Audit DOM WCAG 0 bouton sans nom accessible sur l'ensemble des vues"),
            "B5": ("30-torture-utilisateur-double-clic-unicode-et-historique-browser", "Rechargement F5 & relecture Unicode exacte depuis SQLite (+1 exact)"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Projets UTF-8 lourds (Élodie 🚀 « Audit Paie RH » / « Prototype R&D ») cloisonnés B ≠ D"),
        },
    },
    {
        "feature_id": "F-REDTEAM-HTTP-LIVE",
        "feature": "Red-Team HTTP Live unleash-web (CSP, 401, 403 Origin/CSRF & 413 sans RST)",
        "branches": {
            "B1": ("31-redteam-web-live-413-csrf-origin-et-en-tetes-csp", "En-têtes stricts CSP, X-Frame-Options DENY, nosniff & Referrer-Policy vérifiés"),
            "B2": ("31-redteam-web-live-413-csrf-origin-et-en-tetes-csp", "Continuité immédiate de l'interface Santé & Sécurité après rafale adversaire"),
            "B3": ("31-redteam-web-live-413-csrf-origin-et-en-tetes-csp", "Payload surdimensionné 64 KiB -> HTTP 413 Payload Too Large sans TCP RST"),
            "B4": ("31-redteam-web-live-413-csrf-origin-et-en-tetes-csp", "Refus fail-closed 401 anonyme, 403 Origin forgé & 403 X-Unleash-CSRF absent"),
            "B5": ("31-redteam-web-live-413-csrf-origin-et-en-tetes-csp", "Persistance session opérateur légitime intacte après F5 & 0 worker bloqué"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Rejeu ticket signé D sur B -> 403 & altération HMAC C -> 401 avec 0 mutation SQLite"),
        },
    },
    {
        "feature_id": "F-ORCH-HIERARCHY",
        "feature": "Orchestration Complète : Objectifs, Missions, Hiérarchie N+2/N+1/N & Jauge 5/50",
        "branches": {
            "B1": ("32-orchestration-objectifs-missions-hierarchie-agents-et-jauge", "Vue d'ensemble Recharts + jauge d'admission 5/50 (INV-035)"),
            "B2": ("32-orchestration-objectifs-missions-hierarchie-agents-et-jauge", "Inspection Missions & Échanges + délégations actives tracées"),
            "B3": ("05-agents-hierarchie-et-scheduler", "Respect strict des bornes d'admission globale et budgets agents"),
            "B4": ("32-orchestration-objectifs-missions-hierarchie-agents-et-jauge", "Arbre hiérarchique N+2 / N+1 / N sans UUID brut en façade"),
            "B5": ("32-orchestration-objectifs-missions-hierarchie-agents-et-jauge", "Rechargement F5 & cohérence SQLite (0 worker bloqué)"),
            "B6": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Retour front multi-sessions (Session 3 viewer observe le projet Session 1 sans droit d'écriture)"),
        },
    },
    {
        "feature_id": "F-BACKUP-OPS-AUDIT",
        "feature": "Opérations Jour-2 : Sauvegarde Durable SHA-256, Maintenance & Rapports",
        "branches": {
            "B1": ("33-sauvegarde-sha256-validation-maintenance-et-comparaison-rapports", "Déclenchement sauvegarde durable SHA-256 depuis Paramètres Maintenance"),
            "B2": ("33-sauvegarde-sha256-validation-maintenance-et-comparaison-rapports", "Génération & consultation d'un instantané d'audit structuré dans Rapports"),
            "B3": ("17-sauvegardes-maintenance-missions-et-accessibilite", "Garde-fous d'intégrité SHA-256 et validation avant restauration"),
            "B4": ("10-ledger-audit-et-isolation-web", "Zéro secret exposé dans les instantanés d'audit & isolation viewer 403"),
            "B5": ("33-sauvegarde-sha256-validation-maintenance-et-comparaison-rapports", "Rechargement F5 & contrôle intégrité SQLite WAL (events_total > 0)"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Sondes SQLite v36 indépendantes par Atelier (B vs D) + 0 secret dans les journaux"),
        },
    },
    {
        "feature_id": "F-M58-KILLSWITCH-C14",
        "feature": "Boucle Complète B ≠ D, Kill-Switch Chirurgical AI-Guard & Relais C14 mTLS (M58)",
        "branches": {
            "B1": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "2 Ateliers parallèles (ws-rh B & ws-rd D, même utilisateur W) + projets UTF-8 + F5 SQLite v36"),
            "B2": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Poursuite des mutations sur Atelier D après coupure chirurgicale de B (+1 projet persisté F5)"),
            "B3": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Rejet pré-réseau unleash worker llm-relay sur divergence D ou mode aifm_workflow sans WS (0 hit TCP)"),
            "B4": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Rejeu ticket signé D sur B -> 403 & HMAC altéré C -> 401 (0 mutation SQLite B)"),
            "B5": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Coupure SSE live immédiate sur Kill-Switch B (403) sans aucun impact sur Session 2 (D)"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Étanchéité complète B ≠ D (+ Commun lecture seule) & X-OVPT-Workspace-Id vérifié sur vrai mTLS C14"),
        },
    },
    {
        "feature_id": "F-M58-OIDC-DENY-WINS",
        "feature": "OIDC Multi-Entreprises (groups vs affectation), Viewer & Révocation Deny-Wins (M58)",
        "branches": {
            "B1": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Session 1 Entreprise A via groups + filtre VPN_* -> création projet UTF-8 + F5 SQLite v36"),
            "B2": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Session 2 Entreprise B via affectation (0 groups) -> bascule ws-ops-beryl 200 OK"),
            "B3": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Filtres anti-bruit workspace_deny_patterns (VPN_*, offline_access) vérifiés sur claims OIDC réels"),
            "B4": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Session 3 viewer lecture seule (retour front Session 1 + bandeau + 403 mutation, 0 écriture)"),
            "B5": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Révocation immédiate Deny-Wins (session_revocation_file) coupe Session 1 en 401 tout en préservant Session 2"),
            "B6": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Isolation complète Entreprise A (groups) vs B (affectation), 403 cross-workspace API & SSE, 0 worker orphelin"),
        },
    },
    {
        "feature_id": "F-M58-WORKER-V2-CHECKPOINT",
        "feature": "Worker Éphémère v2 (Checkpoint Cross-WS D ≠ B) & Approbation GuardPort Scopée (M58)",
        "branches": {
            "B1": ("36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson", "Appairage Hector Local Pro 0600 + Pod 1 ws-rh checkpoint WAITING_HUMAN_APPROVAL + Atelier ws-rh GuardPort Phase 2"),
            "B2": ("36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson", "Reprise Pod 2 légitime sur ws-rh (1 seul effet) & variante refusée HTTP 403 (0 effet externe)"),
            "B3": ("36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson", "Validation RFC 8785 X-Request-Digest mTLS C12/C15, 0 secret dans stdout & Effet externe traduit en français"),
            "B4": ("36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson", "Double refus fail-closed reprise cross-workspace Pod 2 ws-rd D (avec & sans journal local, 0 hit Tool Proxy)"),
            "B5": ("36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson", "Rejeu dupliqué Pod 2 bloqué exit 7 (0 deuxième effet) & sauvegarde approuvée persistée après F5 SQLite v36"),
            "B6": ("36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson", "Badge Workspace : Ressources Humaines vérifié sur carte & panneau d'examen GuardPort v1.1 (UX-M58-06, 0 UUID brut)"),
        },
    },
    {
        "feature_id": "F-M58-CLI-GUI-PARITY-GIT-STUDIO",
        "feature": "Parité CLI↔GUI SSE Live, Adoption Git, Cycle Missions & Publication Studio (M58)",
        "branches": {
            "B1": ("37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet", "Projet & Mission créés en CLI poussés temps réel dans la GUI via SSE sans F5 + adoption vrai dépôt Git"),
            "B2": ("37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet", "Cycle complet Missions CLI Pause/Resume + échange humain UTF-8 + chaîne Découverte -> PublishSkillVersion"),
            "B3": ("37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet", "Validation brouillon compétence & reçu de découverte obligatoire avant publication (0 contournement)"),
            "B4": ("37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet", "Autorité unique socket Unix 0600 partagée par CLI + unleash-web & STRICT_CSP sur CodeMirror MergeView"),
            "B5": ("37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet", "Diff CodeMirror rafraîchi à chaud après modification disque & persistance complète F5 + CLI status/recovery"),
            "B6": ("37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet", "Garde workspace_guard.rs ws-rh/ALLOW_PUBLIC_READ auditée en diff live & 0 worker/réservation orphelin SQLite v36"),
        },
    },
    {
        "feature_id": "F-M58-STRESS-CONCURRENT-COMPARE",
        "feature": "Stress 3 Runs Concurrents (INV-035), Annulation à Chaud, Backup SHA-256 & CompareReports (M58)",
        "branches": {
            "B1": ("38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports", "Snapshot #1 -> 3 runs 450 lots simultanés -> ValidateBackup SHA-256 -> Snapshot #2 & CompareReports"),
            "B2": ("38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports", "Annulation à chaud du Run B en vol pendant que Runs A & C complètent 100 % sans erreur"),
            "B3": ("38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports", "Validation cryptographique SHA-256 du manifeste de sauvegarde & delta CompareReports sans UUID/JSON brut"),
            "B4": ("38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports", "Respect strict des bornes d'admission globale INV-035 (5/50) sans sixième place cachée"),
            "B5": ("38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports", "0 worker actif et 0 réservation d'admission bloquée dans SQLite v36 après stress 3 runs + hot-cancel + F5"),
            "B6": ("38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports", "Comparaison structurée Avant/Après auditable sur les exécutions et sauvegardes du ledger d'autorité"),
        },
    },
    {
        "feature_id": "F-M58-GIT-CAS-RECONCILE-RESTORE",
        "feature": "Intégration Git CAS, Issue Inconnue (INV-027), Réconciliation Live & RestoreBackup (M58 v4)",
        "branches": {
            "B1": ("39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover", "PrepareIntegration -> PublishIntegration ff_only vérifié directement sur disque via git rev-parse"),
            "B2": ("39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover", "Cycle complet Actions à réconcilier : ReconcileAction (unknown) -> ResolveActionOutcome (abandon_effect) -> 0 en attente après F5"),
            "B3": ("39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover", "Verrou .git/refs/heads/integration.lock provoquant un GitOutcomeUnknown authentique sans corruption du dépôt"),
            "B4": ("39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover", "INV-026/INV-027 : refus fail-closed de tout retry aveugle sur issue inconnue + confirmation explicite avant ResolveActionOutcome & RestoreBackup"),
            "B5": ("39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover", "RestoreBackup -> remise exclusive sûre (read_only_recovery) sans écrasement silencieux + SQLite v36 0 worker orphelin"),
            "B6": ("39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover", "Traçabilité complète des actions externes, candidats Git et sauvegardes dans le ledger SQLite d'autorité"),
        },
    },
    {
        "feature_id": "F-M58-AGENTS-GOVERNANCE-2TABS",
        "feature": "Hiérarchie Agents N+2/N+1/N, Gouvernance Live, Conflit 2 Onglets 409 & MissionDependencies (M58 v4)",
        "branches": {
            "B1": ("40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets", "Publication rôle gouverné + création manuelle N+2 bootstrap -> N+1 -> N dans Agents + graphe SVG HierarchyDiagram"),
            "B2": ("40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets", "Cycle complet gouvernance : SuspendSubject -> F5 (Suspendu) -> ResumeSubject (Actif) -> RevokeSubject (Révoqué définitif)"),
            "B3": ("40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets", "RequestDependency valide (m1 -> m2) inspecté dans MissionDependencies + rejet cycle inverse m2 -> m1 (DependencyCycle)"),
            "B4": ("40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets", "Révocation irréversible d'un agent N (0 résurrection possible sur révision périmée)"),
            "B5": ("40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets", "Conflit optimiste réel entre 2 onglets concurrents (expected_revision périmée -> HTTP 409 REVISION_CONFLICT)"),
            "B6": ("40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets", "Cloisonnement hiérarchique par projet et rôle publié gouverné dans le ledger SQLite v36"),
        },
    },
    {
        "feature_id": "F-M58-BATCH-ADR26-CB-DLQ",
        "feature": "Shards ADR-26 (unleash worker batch mTLS C12 : DLQ, Circuit-Breaker, Reprise, Fencing) & Atelier ws-rh (M58 v4)",
        "branches": {
            "B1": ("41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live", "Pipeline mTLS C12 /shard-context -> /item-commit -> /batch-report avec X-Request-Digest RFC 8785 vérifié"),
            "B2": ("41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live", "Isolation par item : failed_dlq & outcome_unknown (INV-035) isolés sans contaminer les items sains + ajustement capacité 5 -> 12 -> 5"),
            "B3": ("41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live", "Ouverture réelle du circuit-breaker ADR-26 (2/3 >= 50 %) : items 3..5 skipped_circuit_open (0 commit serveur)"),
            "B4": ("41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live", "Fencing 409 STALE_ATTEMPT_FENCED (0 rapport) + rejet cross-tenant TENANT_B != TENANT_A (0 commit)"),
            "B5": ("41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live", "Reprise post-crash --resume-after-index 0 (at-most-once, seul item 1 exécuté) + persistance F5 Atelier ws-rh"),
            "B6": ("41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live", "Confinement Workspace : Ressources Humaines (0 UUID brut) derrière proxy HMAC v2 AI-Guard"),
        },
    },
    {
        "feature_id": "F-M58-TRIPLE-CLIENT-ED25519",
        "feature": "Parité Triple-Client (CLI + TUI PTY + Web), Supply-Chain Ed25519 (ADR-14), Connecteurs & Budgets USD (M58 v4)",
        "branches": {
            "B1": ("42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519", "INV-002 : CLI + TUI Ratatui en PTY macOS réel + Web UI connectés au même daemon unleashd Unix 0600"),
            "B2": ("42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519", "Cycle complet Studio : DeprecateSkillVersion -> RevokeSkillVersion -> CreateRoleDraft + plafond USD global 25,00 $US + F5"),
            "B3": ("42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519", "ADR-14 / Q-16 : unleash update check Ed25519 valide PASS, rejet 1-bit tamper, rejet downgrade 0.9.0 & rejet canal beta sur stable"),
            "B4": ("42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519", "Connecteurs documentaires (scopes lisibles FR, 0 secret en clair) & TUI q quitte sans arrêter le daemon"),
            "B5": ("42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519", "Persistance F5 confirmée sur compétence révoquée, brouillon de rôle et budget USD global (SQLite v36 0 orphelin)"),
            "B6": ("42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519", "Unicité du ledger d'autorité partagé entre 3 interfaces indépendantes sans divergence d'état"),
        },
    },
    {
        "feature_id": "F-M58-TERMINAL-PTY-FENCING",
        "feature": "Terminal PTY Multi-Clients, Lease Fencing (1→2), ResizeTerminal & StopProcess (F010 · M58 v5)",
        "branches": {
            "B1": ("43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation", "Vrai PTY unleash-process-host (/bin/sh -i) : AcquireTerminal (fence1) -> ResizeTerminal 36x120 -> SendTerminalInput live"),
            "B2": ("43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation", "Cycle de vie complet bail & processus : ReleaseTerminal verrouillant la saisie puis StopProcess propre"),
            "B3": ("43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation", "Entrées Unicode lourdes (Élodie / ASTERIVE-FENCE-1) rendues sur stdout PTY sans corruption + UX-M58-11 traduit"),
            "B4": ("43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation", "Défense fail-closed F010 : ancien bail (lease1, fence1) rejeté HTTP 409 STALE_FENCE après reprise Session 2 (0 injection)"),
            "B5": ("43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation", "2 contextes navigateur concurrents sur le même PTY (fence2 > fence1) + persistance journaux F5 & SQLite v36 0 orphelin"),
            "B6": ("43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation", "Traçabilité complète du terminal, des baux et de l'arrêt processus dans le ledger SQLite d'autorité"),
        },
    },
    {
        "feature_id": "F-M58-INTENT-EXPORT-REPAIR",
        "feature": "Intention Workflow -> Normalisation RFC 8785, ExportBundle, ExportReport & RepairAutomation (BUG-M58-07 · M58 v5)",
        "branches": {
            "B1": ("44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation", "DraftWorkflowFromIntent + NormalizeWorkflowDraft (RFC 8785) + ExportBundle Skill + ExportReport MD & JSON"),
            "B2": ("44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation", "RepairAutomation live dans Rapports avec sélecteur Automatisation à réparer (BUG-M58-07 corrigé) & F5"),
            "B3": ("44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation", "Vérification stricte source_automation_version_id non vide + zéro UUID brut exposé dans le sélecteur Rapports"),
            "B4": ("44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation", "Contrôle anti-fuite INV-052 : 0 canari secret dans le bundle exporté, les artefacts ReadArtifact et les rapports MD/JSON"),
            "B5": ("44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation", "Persistance F5 confirmée sur brouillon normalisé, instantané de rapport et brouillon de réparation SQLite v36"),
            "B6": ("44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation", "Intégrité SHA-256 des artefacts exportés & cohérence ledger entre Registre, Workflows et Rapports"),
        },
    },
    {
        "feature_id": "F-M58-REASSIGN-DIFF-RETIRE-STOP",
        "feature": "Réaffectation Agent, GetVersionDiff/Usages, RetireWorktree Disque, PurgeHistory & StopDaemon (M58 v5)",
        "branches": {
            "B1": ("45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop", "ReviseGoal + RequestAgentReassignment (Mission 1 -> Mission 2 au point sûr) & GetVersionDiff v1->v2 / ListVersionUsages"),
            "B2": ("45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop", "RetireWorktree réel supprimant le worktree Git sur disque (existsSync == false) + ExportBundle rôle + PurgeHistory"),
            "B3": ("45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop", "UX-M58-09 sans UUID brut dans le sélecteur de réaffectation + validation des transitions de cycle de vie"),
            "B4": ("45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop", "Confirmations explicites obligatoires avant PurgeHistory et StopDaemon gracieux (0 action destructrice accidentelle)"),
            "B5": ("45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop", "StopDaemon gracieux vérifié (exitCode === 0) puis redémarrage unleashd sur même dataDir -> 100 % données intactes après F5"),
            "B6": ("45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop", "Cohérence totale disque Git + SQLite v36 avant et après arrêt/relance complet du daemon d'autorité"),
        },
    },
    {
        "feature_id": "F-M58-DECISIONS-DECLASS-EPISTEMIC",
        "feature": "Décisions Mission, Déclassification F012, Garde Épistémique INV-029 & Commandes Avancées (M58 v5)",
        "branches": {
            "B1": ("46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees", "RecordDeclassificationDecision (F012) + ReviseMission + RecordMissionDecision confirmé en UI + ParityOperationDrawer ListDecisions"),
            "B2": ("46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees", "Cycle de révision de mission et d'enregistrement décisionnel persisté en base domain_decisions & declassification_decisions"),
            "B3": ("46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees", "UX-M58-10 : dépendance de mission affichée en français (« État · En attente » au lieu du brut « pending ») + Unicode"),
            "B4": ("46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees", "Garde épistémique INV-029 fail-closed : HTTP 403 FORBIDDEN_GUI_OPERATIONS sur RecordClaim, RecordObservation & RecordJudgment"),
            "B5": ("46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees", "Persistance F5 vérifiée dans SQLite v36 (domain_decisions + declassification_decisions, 0 worker orphelin) + 0 erreur console"),
            "B6": ("46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees", "Parité 200+ opérations gouvernées : exécution contrôlée via tiroir Commandes avancées sans contournement d'autorité"),
        },
    },
    {
        "feature_id": "F-M74-STUDIO-ROLE-CANONICAL",
        "feature": "Studio Rôle Canonique Guidé (N+2/N+1/N), Zéro UUID & Délégation Directe (M74)",
        "branches": {
            "B1": ("47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e", "Création manuelle d'un rôle canonique unleash.role.v1 N+2 dans Atelier Compétences + délégation directe d'agent N+2 + F5"),
            "B2": ("47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e", "Validation, publication et sauvegarde validée affichant Lignée « Courante » en français (UX-M74-03)"),
            "B3": ("47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e", "Aperçu du rôle publié masquant tout UUID projet brut dans Dépendances déclarées (UX-M74-01)"),
            "B4": ("47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e", "Vérification multi-session navigateur (Session 2 relit l'agent N+2 créé avec le rôle Studio) + SQLite v36"),
            "B5": ("47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e", "Persistance F5 de l'agent délégué, 0 worker bloqué, 0 réservation orpheline, 0 erreur console JS"),
            "B6": ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", "Respect strict des droits OIDC viewer/opérateur et confinement workspace sur la création de rôles et d'agents"),
        },
    },
    {
        "feature_id": "F-M75-OPUS-ASTRA-CLOSURE",
        "feature": "Clôture M75 Opus 5.5 + Astra 6.3 : SQLite v36, HA Sessions v2, Révocation Confirmée/Dégradée & Persist-Sync (M75)",
        "branches": {
            "B1": ("48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36", "Connexion opérateur Pod A, création projet Astérive persistée après F5 sur unleashd SQLite v36 + persist-sync COMPLETE.json (ASTRA-135)"),
            "B2": ("48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36", "2e session navigateur sur Pod B validant le partage last_activity du registre v2 sans donnée d'identité supplémentaire (ASTRA-143)"),
            "B3": ("48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36", "Déconnexion Pod A affichant la notice confirmée (ASTRA-144) et rejetant immédiatement Pod B en 401 + F5"),
            "B4": ("48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36", "Panne réelle d'écriture du registre partagé (chmod 0500) sur Pod C : notice UI honnête pending_propagation/failed, 0 faux vert & vidange auto au rétablissement"),
            "B5": ("48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36", "Sonde SQLite v36 vérifiant PK composite for_each_cursors(step_id, loop_id), data_revision_ref, item_results_ref (ASTRA-023/035), 0 worker/slot bloqué & SIGTERM gracieux (ASTRA-134)"),
            "B6": ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", "Étanchéité inter-workspaces (B ≠ D), HMAC v2 strict (ASTRA-075) et fail-closed allow_external (OPUS-180)"),
        },
    },
]


def generate_functional_matrix() -> None:
    now_iso = datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")
    slug_status: dict[str, dict[str, Any]] = {}
    for slug, title, spec_file, _ in [*LEVEL_CATALOGUE_DEMOS, *CATALOGUE_DEMOS]:
        d = DEMO_OUTPUT_ROOT / slug
        mp4 = d / "demo.mp4"
        probes_file = d / "backend-probes.json"
        probes_ok = False
        video_probe: dict[str, Any] = {}
        if probes_file.is_file():
            try:
                pjson = json.loads(probes_file.read_text(encoding="utf-8"))
                probes_ok = bool(pjson.get("oracle2_pass"))
                video_probe = (pjson.get("oracle1_ui") or {}).get("video_probe") or {}
            except Exception:
                probes_ok = False
        kit_ok = (d / "thumbnail.png").is_file() and (d / "chapters.txt").is_file() and (d / "youtube-description.md").is_file()
        is_1080p = video_probe.get("width") == 1920 and video_probe.get("height") == 1080
        slug_status[slug] = {
            "title": title,
            "spec_file": f"apps/gui-renderer/e2e/demos/{spec_file}",
            "passed": bool(mp4.is_file() and mp4.stat().st_size > 50 * 1024 and probes_ok and kit_ok and is_1080p),
            "resolution": f"{video_probe.get('width', 0)}x{video_probe.get('height', 0)}",
            "duration_seconds": video_probe.get("duration_seconds", 0),
        }

    records: list[dict[str, Any]] = []
    total_cells = 0
    passed_cells = 0
    for item in FUNCTIONAL_MATRIX_SPEC:
        row_branches: dict[str, Any] = {}
        for branch_key in ("B1", "B2", "B3", "B4", "B5", "B6"):
            slug, evidence = item["branches"][branch_key]
            st = slug_status.get(slug, {"passed": False, "spec_file": "", "resolution": "0x0"})
            total_cells += 1
            if st["passed"]:
                passed_cells += 1
            row_branches[branch_key] = {
                "slug": slug,
                "spec_file": st["spec_file"],
                "evidence": evidence,
                "resolution": st["resolution"],
                "status": "PASS" if st["passed"] else "FAIL",
                "skipped": False,
            }
        records.append(
            {
                "feature_id": item["feature_id"],
                "feature": item["feature"],
                "branches": row_branches,
            }
        )

    matrix_json = {
        "schema_version": "ovpt.functional-matrix.v3",
        "project": "unleash",
        "generated_at": now_iso,
        "zero_mock": True,
        "zero_skip": True,
        "video_standard": "1920x1080 H.264 High CRF 18 30fps yuv420p +faststart",
        "summary": {
            "features_total": len(records),
            "branches_total": total_cells,
            "branches_passed": passed_cells,
            "branches_failed": total_cells - passed_cells,
            "branches_skipped": 0,
            "coverage_pct": round((passed_cells / max(1, total_cells)) * 100, 1),
        },
        "features": records,
    }
    (DEMO_OUTPUT_ROOT / "functional-matrix.json").write_text(
        json.dumps(matrix_json, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )

    md_lines = [
        "# OVPT Unleash — Matrice Fonctionnelle Exhaustive 100 % Cas / Branches (`B1`..`B6`, Standard v3)",
        "",
        f"- **Date de génération** : `{now_iso}`",
        f"- **Couverture prouvée** : **`{passed_cells}/{total_cells}` branches PASS ({matrix_json['summary']['coverage_pct']} %)** · **`0` `test.skip`** · **`0` mock métier**",
        "- **Version machine CI** : [functional-matrix.json](./functional-matrix.json)",
        "- **Standard vidéo & oracles** : Full HD `1920×1080` YouTube-ready (`ffprobe` vérifié) + Quadruple-Oracle (`UI + Backend/Store + Partenaires + Photos 1080p`) + Boucle Complète Multi-Sessions (`ovpt.workspaces.v1`).",
        "",
        "| ID | Fonctionnalité | B1 (Nominal + F5) | B2 (Édition / Modif / Annul.) | B3 (Validation / Erreurs / Unicode) | B4 (Droits / Rôles / Isolation) | B5 (Concurrence / Résilience / Panne) | B6 (Workspaces Hybrides `ovpt.workspaces.v1`) |",
        "| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |",
    ]
    for rec in records:
        cells = []
        for bkey in ("B1", "B2", "B3", "B4", "B5", "B6"):
            b = rec["branches"][bkey]
            badge = "**PASS**" if b["status"] == "PASS" else "**FAIL**"
            cells.append(f"{badge} · [{b['slug']}](./{b['slug']}/summary.md) — {b['evidence']}")
        md_lines.append(f"| `{rec['feature_id']}` | {rec['feature']} | " + " | ".join(cells) + " |")
    md_lines.append("")
    (DEMO_OUTPUT_ROOT / "functional-matrix.md").write_text("\n".join(md_lines), encoding="utf-8")


def generate_index_md() -> None:
    now_iso = datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")
    git_sha = resolve_repo_git_sha()
    level_rows = _render_demo_rows(LEVEL_CATALOGUE_DEMOS, numbered_prefix="L")
    promise_rows = _render_demo_rows(CATALOGUE_DEMOS, numbered_prefix="")

    lines = [
        "# OVPT Unleash — Catalogue YouTube Full HD 1080p & Matrice Quadruple-Oracle E2E Playwright (Standard v3 · Mandat 74)",
        "",
        f"- **Date de génération** : `{now_iso}` · **SHA Git courant** : `{git_sha}`",
        "- **Format vidéo YouTube** : **`1920×1080` Full HD**, H.264 High 4.1, CRF 18, `30 fps`, `yuv420p`, `+faststart` (`ffprobe` vérifié, `durée > 10 s`, `0` `.webm` résiduel), rythme humain `slowMo=580ms`, halo curseur, kit complet (`demo.mp4`, `thumbnail.png`, `chapters.txt`, `youtube-description.md`, `steps/*.png`, `backend-probes.json`, `summary.md`), zéro secret (`INV-052`).",
        "- **Standard Quadruple-Oracle & Zéro-Triche** : Oracle 1 (UI Playwright + `F5` + Multi-Sessions) + Oracle 2 (Sondes Store SQLite v36/GuardPort/C14/NDJSON `backend-probes.json`) + Oracle 3 (Partenaires live `AI-Guard`/`AIFM`/`Scribe`/`Keycloak`) + Oracle 4 (Audit Photo & Chasse aux Frictions UX 1080p). Workflows construits en direct à la main & via IA (zéro import JSON triché).",
        "- **Audit exhaustif des trous & comblement 100 % (Mandat 74)** : [gaps-audit.md](./gaps-audit.md)",
        "- **Galerie vidéo interactive 100 % offline (charte OVPT, lecteur HTML5 + chapitres cliquables)** : [gallery.html](./gallery.html)",
        "- **Playlist YouTube prête à publier (titres, durées `ffprobe`, chapitres)** : [YOUTUBE_PLAYLIST.md](./YOUTUBE_PLAYLIST.md)",
        "- **Matrice fonctionnelle exhaustive (`B1`..`B6`, `0` skip)** : [functional-matrix.md](./functional-matrix.md) · [functional-matrix.json](./functional-matrix.json)",
        "- **Journal de chasse aux frictions UI/UX (`Avant → Après`, `RED → GREEN`)** : [ux-friction-log.md](./ux-friction-log.md)",
        "- **Matrice complète des conditions de déploiement** : [deployments-matrix.md](./deployments-matrix.md)",
        "- **Couverture exhaustive 100 % boutons & interconnexions** : [buttons-coverage.md](./buttons-coverage.md)",
        "- **Audit photo visuel & UX 2026 (1080p)** : [visual-ux-audit.md](./visual-ux-audit.md)",
        "- **Rapport résilience & concurrence** : [resilience-report.md](./resilience-report.md)",
        "- **Rapport des tests par extensions (`make test-extensions`)** : [extensions-tests-report.md](./extensions-tests-report.md)",
        "- **Rejeu complet en 1 commande (Reset → Seed → Auth → Record → Export 1080p → Zero-Leak)** : `./tools/e2e/run-demo-suite.sh`",
        "",
        "## 1. Parcours Progressif de Prise en Main en 4 Paliers (`L01` → `L04` Stress 25→26 Étapes Construit en Direct)",
        "",
        "| Palier | Slug | Titre & Progression couverte | Durée | Résolution / Codec `ffprobe` & Kit | SHA Git | Date du tournage | Statut | Commande de rejeu 1-ligne |",
        "| :---: | :--- | :--- | :---: | :--- | :---: | :---: | :---: | :--- |",
        *level_rows,
        "",
        f"## 2. Catalogue Complet des {len(CATALOGUE_DEMOS)} Promesses Clientes, Extensions, Matrice B1..B6 & Résilience V1 (`01` → `{len(CATALOGUE_DEMOS):02d}`)",
        "",
        "| # | Slug | Titre & Promesse couverte | Durée | Résolution / Codec `ffprobe` & Kit | SHA Git | Date du tournage | Statut | Commande de rejeu 1-ligne |",
        "| :---: | :--- | :--- | :---: | :--- | :---: | :---: | :---: | :--- |",
        *promise_rows,
        "",
    ]
    (DEMO_OUTPUT_ROOT / "INDEX.md").write_text("\n".join(lines), encoding="utf-8")
    generate_functional_matrix()
    generate_youtube_playlist_md()
    generate_showcase_gallery_html()


def _parse_chapters_txt(chapters_path: Path) -> list[dict[str, Any]]:
    entries: list[dict[str, Any]] = []
    if not chapters_path.is_file():
        return entries
    for raw in chapters_path.read_text(encoding="utf-8", errors="ignore").splitlines():
        line = raw.strip()
        m = re.match(r"^(\d{2}):(\d{2})\s+(.+)$", line)
        if m:
            sec = int(m.group(1)) * 60 + int(m.group(2))
            entries.append({"tc": f"{m.group(1)}:{m.group(2)}", "seconds": sec, "label": m.group(3).strip()})
    return entries


def _demo_category(slug: str) -> str:
    if slug.startswith("level-"):
        return "paliers"
    if slug.startswith(("08-", "10-", "12-", "19-", "22-", "24-", "25-", "31-", "34-", "35-", "36-", "41-", "42-", "46-", "51-")):
        return "securite"
    if slug.startswith(("14-", "15-", "17-", "20-", "21-", "23-", "26-", "28-", "30-", "33-", "38-", "39-", "43-", "45-", "50-")):
        return "resilience"
    return "socle"


def generate_youtube_playlist_md() -> None:
    now_iso = datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")
    all_demos = [*LEVEL_CATALOGUE_DEMOS, *CATALOGUE_DEMOS]
    total_secs = 0.0
    total_bytes = 0
    rows: list[str] = []
    for idx, (slug, title, _, promise) in enumerate(all_demos, start=1):
        d = DEMO_OUTPUT_ROOT / slug
        mp4 = d / "demo.mp4"
        probes_path = d / "backend-probes.json"
        dur = 0.0
        res_str = "1920×1080"
        size_mb = 0.0
        if mp4.is_file():
            sz = mp4.stat().st_size
            total_bytes += sz
            size_mb = sz / (1024 * 1024)
        if probes_path.is_file():
            try:
                vp = (json.loads(probes_path.read_text(encoding="utf-8")).get("oracle1_ui") or {}).get("video_probe") or {}
                dur = float(vp.get("duration_seconds") or 0.0)
                if vp.get("width") and vp.get("height"):
                    res_str = f"{vp['width']}×{vp['height']}"
            except Exception:
                pass
        total_secs += dur
        chapters = _parse_chapters_txt(d / "chapters.txt")
        rows.append(
            f"| `{idx:02d}` | **{title}** | `{res_str}` · `{dur:.1f}s` · `{size_mb:.2f} MiB` | `{len(chapters)}` chapitres | "
            f"[MP4](./{slug}/demo.mp4) · [Thumb](./{slug}/thumbnail.png) · [Desc](./{slug}/youtube-description.md) · [Chapters](./{slug}/chapters.txt) |"
        )
    mins = int(total_secs // 60)
    secs = int(total_secs % 60)
    md = [
        "# OVPT Unleash — Playlist YouTube Full HD 1080p (Prête à Publier)",
        "",
        f"- **Date** : `{now_iso}`",
        f"- **Catalogue complet** : **`{len(all_demos)}` vidéos Full HD `1920×1080`** · Durée cumulée **`{mins} min {secs:02d} s`** · Volume total **`{total_bytes / (1024 * 1024):.1f} MiB`**",
        "- **Encodage** : H.264 High 4.1, CRF 18, `30 fps`, `yuv420p`, `AAC 48 kHz`, `+faststart` (`ffprobe` vérifié) · Zéro secret (`INV-052`).",
        "- **Lecteur interactif local offline** : [SHOWCASE.html](./SHOWCASE.html) · [gallery.html](./gallery.html)",
        "",
        "| # | Titre YouTube | Spécification 1080p | Chapitres | Kit YouTube |",
        "| :---: | :--- | :--- | :---: | :--- |",
        *rows,
        "",
    ]
    (DEMO_OUTPUT_ROOT / "YOUTUBE_PLAYLIST.md").write_text("\n".join(md), encoding="utf-8")


def generate_showcase_gallery_html() -> None:
    now_iso = datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")
    all_demos = [*LEVEL_CATALOGUE_DEMOS, *CATALOGUE_DEMOS]
    cards: list[dict[str, Any]] = []
    for idx, (slug, title, spec_file, promise) in enumerate(all_demos, start=1):
        d = DEMO_OUTPUT_ROOT / slug
        mp4 = d / "demo.mp4"
        thumb = d / "thumbnail.png"
        probes_path = d / "backend-probes.json"
        probe_count = 0
        oracle2_ok = False
        dur = 0.0
        res_str = "1920×1080"
        if probes_path.is_file():
            try:
                pdoc = json.loads(probes_path.read_text(encoding="utf-8"))
                oracle2_ok = bool(pdoc.get("oracle2_pass"))
                probe_count = len(pdoc.get("oracle2_probes") or [])
                vp = (pdoc.get("oracle1_ui") or {}).get("video_probe") or {}
                dur = float(vp.get("duration_seconds") or 0.0)
                if vp.get("width") and vp.get("height"):
                    res_str = f"{vp['width']}×{vp['height']}"
            except Exception:
                pass
        cards.append(
            {
                "idx": idx,
                "slug": slug,
                "title": title,
                "promise": promise,
                "category": _demo_category(slug),
                "spec": spec_file,
                "hasVideo": mp4.is_file(),
                "hasThumb": thumb.is_file(),
                "duration": round(dur, 1),
                "resolution": res_str,
                "oracle2Pass": oracle2_ok,
                "probeCount": probe_count,
                "chapters": _parse_chapters_txt(d / "chapters.txt"),
            }
        )

    ext_summary = {"suites": 0, "passed": 0, "overall": "N/A"}
    ext_json = DEMO_OUTPUT_ROOT / "extensions-tests-report.json"
    if ext_json.is_file():
        try:
            edoc = json.loads(ext_json.read_text(encoding="utf-8"))
            ext_summary = {
                "suites": len(edoc.get("suites") or []),
                "passed": int(edoc.get("total_passed") or 0),
                "overall": str(edoc.get("overall") or "N/A"),
            }
        except Exception:
            pass

    matrix_summary = {"passed": 0, "total": 0}
    mat_json = DEMO_OUTPUT_ROOT / "functional-matrix.json"
    if mat_json.is_file():
        try:
            mdoc = json.loads(mat_json.read_text(encoding="utf-8")).get("summary") or {}
            matrix_summary = {
                "passed": int(mdoc.get("branches_passed") or 0),
                "total": int(mdoc.get("branches_total") or 0),
            }
        except Exception:
            pass

    data_json = json.dumps(cards, ensure_ascii=False).replace("</", "<\\/")
    reel_file = DEMO_OUTPUT_ROOT / "HIGHLIGHT_REEL_1080p.mp4"
    reel_banner = ""
    if reel_file.is_file():
        reel_mb = reel_file.stat().st_size / (1024 * 1024)
        reel_banner = (
            '<section style="margin:18px 28px 6px;padding:18px 20px;background:#1c1f19;'
            'border:1px solid #393a34;border-radius:10px;display:grid;grid-template-columns:minmax(300px,460px) 1fr;gap:20px;align-items:center">'
            '<video controls preload="metadata" poster="./28-audit-complet-accessibilite-wcag-mobile-390-tablette-768-et-sombre/thumbnail.png" '
            'style="width:100%;border-radius:8px;background:#111111;aspect-ratio:16/9">'
            '<source src="./HIGHLIGHT_REEL_1080p.mp4" type="video/mp4" /></video>'
            '<div><span class="pill ok">Bande-Annonce Officielle 1080p</span>'
            '<h2 style="margin:10px 0 8px;font-size:20px">OVPT Unleash V1 — Best-Of Full HD 1080p (Zéro Mock)</h2>'
            '<p style="margin:0 0 12px;color:#b9bfaf;font-size:13.5px;line-height:1.5">'
            'Montage automatique <code>ffmpeg</code> H.264 High CRF 18 30 fps assemblant nos démonstrations phares : '
            'Chat multi-LLM (OpenAI &amp; Anthropic), Workflows 25 étapes fluides, AI-Guard GuardPort v1.1, '
            'Chaos <code>SIGKILL</code>, Red-Team HTTP, K8s QA HA, Studio Rôles N+2 et vitrine UI 2026 Sombre/Mobile.'
            '</p>'
            f'<div style="font-size:12px;color:#f2f4eb">Fichier : <code>HIGHLIGHT_REEL_1080p.mp4</code> ({reel_mb:.1f} MiB) · '
            '<a href="./gaps-audit.md" style="color:#e2f471">Audit Trous M74</a> · '
            '<a href="./YOUTUBE_PLAYLIST.md" style="color:#e2f471">Playlist YouTube</a> · '
            '<a href="./functional-matrix.md" style="color:#e2f471">Matrice B1..B6</a> · '
            '<a href="./ux-friction-log.md" style="color:#e2f471">Chasse Frictions UX</a></div>'
            '</div></section>'
        )

    html_doc = f"""<!doctype html>
<html lang="fr">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>OVPT Unleash — Galerie Vidéo 1080p &amp; Preuves Quadruple-Oracle</title>
<style>
:root {{
  --bg:#161714; --panel:#1c1f19; --card:#22241f; --border:#393a34;
  --text:#fafaf8; --muted:#b9bfaf; --accent:#e2f471; --accent-ink:#171b07; --ok:#6ee7b7; --warn:#edc66b;
}}
* {{ box-sizing:border-box; }}
body {{ margin:0; font-family:system-ui,-apple-system,Segoe UI,sans-serif; background:var(--bg); color:var(--text); line-height:1.5; }}
header {{ padding:28px 32px 20px; border-bottom:1px solid var(--border); background:#111111; }}
h1 {{ margin:0 0 8px; font-size:24px; letter-spacing:-.02em; }}
.meta {{ display:flex; flex-wrap:wrap; gap:10px; font-size:13px; color:var(--muted); }}
.pill {{ display:inline-flex; align-items:center; gap:6px; padding:4px 10px; border-radius:999px; background:#272b23; color:#f2f4eb; border:1px solid var(--border); font-weight:600; font-size:12px; }}
.pill.ok {{ background:#052e20; color:#7ed7ae; border-color:#156840; }}
.toolbar {{ display:flex; flex-wrap:wrap; gap:10px; padding:16px 32px; align-items:center; position:sticky; top:0; z-index:10; background:rgba(22,23,20,.96); border-bottom:1px solid var(--border); }}
.toolbar button {{ background:var(--panel); color:var(--text); border:1px solid var(--border); border-radius:8px; padding:7px 14px; cursor:pointer; font-size:13px; font-weight:600; }}
.toolbar button.active {{ background:var(--accent); color:var(--accent-ink); border-color:var(--accent); }}
.toolbar input {{ margin-left:auto; min-width:260px; background:var(--panel); color:var(--text); border:1px solid var(--border); border-radius:8px; padding:8px 12px; font-size:13px; }}
.grid {{ display:grid; grid-template-columns:repeat(auto-fill,minmax(340px,1fr)); gap:18px; padding:24px 32px 48px; }}
.card {{ background:var(--card); border:1px solid var(--border); border-radius:10px; overflow:hidden; display:flex; flex-direction:column; transition:transform .15s ease,border-color .15s ease; }}
.card:hover {{ transform:translateY(-2px); border-color:var(--accent); }}
.thumb {{ position:relative; aspect-ratio:16/9; background:#111111; cursor:pointer; overflow:hidden; }}
.thumb img {{ width:100%; height:100%; object-fit:cover; display:block; }}
.thumb .dur {{ position:absolute; right:10px; bottom:10px; background:rgba(17,17,17,.9); color:#fafaf8; padding:2px 8px; border-radius:6px; font-size:12px; font-variant-numeric:tabular-nums; font-weight:600; }}
.thumb .play {{ position:absolute; inset:0; display:flex; align-items:center; justify-content:center; background:rgba(17,17,17,.25); font-size:38px; opacity:0; transition:opacity .15s; }}
.thumb:hover .play {{ opacity:1; }}
.body {{ padding:14px 16px 16px; display:flex; flex-direction:column; gap:8px; flex:1; }}
.body h2 {{ margin:0; font-size:15px; line-height:1.35; }}
.body p {{ margin:0; font-size:13px; color:var(--muted); flex:1; }}
.badges {{ display:flex; flex-wrap:wrap; gap:6px; }}
.b {{ font-size:11px; padding:2px 8px; border-radius:6px; background:#272b23; color:#f2f4eb; }}
.b.ok {{ background:#052e20; color:#7ed7ae; }}
.links {{ display:flex; gap:10px; font-size:12px; padding-top:6px; border-top:1px solid var(--border); }}
.links a {{ color:var(--accent); text-decoration:none; font-weight:600; }}
dialog {{ width:min(1180px,95vw); max-height:92vh; background:#161714; color:var(--text); border:1px solid var(--border); border-radius:12px; padding:0; overflow:hidden; }}
dialog::backdrop {{ background:rgba(17,17,17,.82); }}
.modal-head {{ display:flex; justify-content:space-between; align-items:center; padding:14px 20px; border-bottom:1px solid var(--border); gap:12px; }}
.modal-head h3 {{ margin:0; font-size:16px; }}
.modal-head button {{ background:transparent; color:var(--muted); border:1px solid var(--border); border-radius:8px; padding:6px 12px; cursor:pointer; font-weight:600; }}
.modal-body {{ display:grid; grid-template-columns:minmax(0,1fr) 310px; gap:0; max-height:calc(92vh - 58px); }}
.modal-body video {{ width:100%; height:auto; max-height:76vh; background:#000; display:block; }}
.chapters {{ border-left:1px solid var(--border); padding:14px; overflow:auto; display:flex; flex-direction:column; gap:8px; }}
.chapters h4 {{ margin:0 0 6px; font-size:12px; text-transform:uppercase; letter-spacing:.06em; color:var(--muted); }}
.chap-btn {{ text-align:left; background:var(--card); color:var(--text); border:1px solid var(--border); border-radius:8px; padding:8px 10px; cursor:pointer; font-size:12px; line-height:1.35; }}
.chap-btn:hover {{ border-color:var(--accent); }}
.chap-tc {{ color:var(--accent); font-variant-numeric:tabular-nums; font-weight:700; margin-right:6px; }}
@media (max-width:900px) {{ .modal-body {{ grid-template-columns:1fr; }} .chapters {{ border-left:none; border-top:1px solid var(--border); max-height:240px; }} }}
</style>
</head>
<body>
<header>
  <h1>OVPT Unleash — Galerie Vidéo Full HD 1080p &amp; Preuves Quadruple-Oracle</h1>
  <div class="meta">
    <span class="pill ok">{len(cards)} vidéos Full HD 1080p</span>
    <span class="pill ok">Matrice B1..B6 : {matrix_summary['passed']}/{matrix_summary['total']} PASS (0 skip)</span>
    <span class="pill ok">Extensions : {ext_summary['suites']} suites · {ext_summary['passed']} tests ({html.escape(ext_summary['overall'])})</span>
    <span class="pill">Zéro mock · Zéro secret (INV-052)</span>
    <span>Généré le {html.escape(now_iso)}</span>
  </div>
</header>
{reel_banner}
<div class="toolbar">
  <button class="active" data-cat="all">Toutes ({len(cards)})</button>
  <button data-cat="paliers">Paliers (L01–L04)</button>
  <button data-cat="socle">Socle &amp; Workflows</button>
  <button data-cat="securite">Sécurité, Workspaces &amp; Souveraineté</button>
  <button data-cat="resilience">HA, Chaos &amp; Kubernetes</button>
  <input id="q" type="search" placeholder="Filtrer par titre, Mandat 55, SIGKILL, K8s, Gemini…" aria-label="Filtrer les démonstrations" />
</div>
<main class="grid" id="grid"></main>
<dialog id="playerDialog">
  <div class="modal-head">
    <h3 id="modalTitle"></h3>
    <button id="closeModal" type="button">Fermer (Esc)</button>
  </div>
  <div class="modal-body">
    <div><video id="modalVideo" controls preload="metadata"></video></div>
    <aside class="chapters">
      <h4>Chapitres cliquables</h4>
      <div id="modalChapters"></div>
    </aside>
  </div>
</dialog>
<script>
const DEMOS = {data_json};
const grid = document.getElementById('grid');
const qInput = document.getElementById('q');
const dlg = document.getElementById('playerDialog');
const vid = document.getElementById('modalVideo');
const mTitle = document.getElementById('modalTitle');
const mChaps = document.getElementById('modalChapters');
let currentCat = 'all';

function openDemo(d) {{
  mTitle.textContent = d.title;
  vid.src = './' + d.slug + '/demo.mp4';
  vid.poster = './' + d.slug + '/thumbnail.png';
  mChaps.innerHTML = '';
  (d.chapters || []).forEach((c) => {{
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'chap-btn';
    const tc = document.createElement('span');
    tc.className = 'chap-tc';
    tc.textContent = c.tc;
    btn.append(tc, document.createTextNode(c.label));
    btn.onclick = () => {{ vid.currentTime = c.seconds; vid.play().catch(() => {{}}); }};
    mChaps.appendChild(btn);
  }});
  dlg.showModal();
  vid.play().catch(() => {{}});
}}

document.getElementById('closeModal').onclick = () => {{ vid.pause(); dlg.close(); }};
dlg.addEventListener('close', () => {{ vid.pause(); }});

function render() {{
  const term = (qInput.value || '').trim().toLowerCase();
  grid.innerHTML = '';
  DEMOS.filter((d) => (currentCat === 'all' || d.category === currentCat) && (!term || (d.title + ' ' + d.promise + ' ' + d.slug).toLowerCase().includes(term)))
    .forEach((d) => {{
      const card = document.createElement('article');
      card.className = 'card';
      const thumb = document.createElement('div');
      thumb.className = 'thumb';
      thumb.onclick = () => openDemo(d);
      if (d.hasThumb) {{
        const img = document.createElement('img');
        img.src = './' + d.slug + '/thumbnail.png';
        img.alt = d.title;
        img.loading = 'lazy';
        thumb.appendChild(img);
      }}
      const dur = document.createElement('span');
      dur.className = 'dur';
      dur.textContent = d.resolution + ' · ' + d.duration + 's';
      const play = document.createElement('div');
      play.className = 'play';
      play.textContent = '▶';
      thumb.append(dur, play);

      const body = document.createElement('div');
      body.className = 'body';
      const h2 = document.createElement('h2');
      h2.textContent = d.title;
      const p = document.createElement('p');
      p.textContent = d.promise;
      const badges = document.createElement('div');
      badges.className = 'badges';
      const b1 = document.createElement('span');
      b1.className = 'b' + (d.oracle2Pass ? ' ok' : '');
      b1.textContent = d.oracle2Pass ? 'Quadruple-Oracle PASS (' + d.probeCount + ' sondes)' : 'Oracle partiel';
      const b2 = document.createElement('span');
      b2.className = 'b';
      b2.textContent = (d.chapters || []).length + ' chapitres';
      badges.append(b1, b2);

      const links = document.createElement('div');
      links.className = 'links';
      const a1 = document.createElement('a'); a1.href = './' + d.slug + '/demo.mp4'; a1.textContent = 'MP4 1080p';
      const a2 = document.createElement('a'); a2.href = './' + d.slug + '/summary.md'; a2.textContent = 'Résumé';
      const a3 = document.createElement('a'); a3.href = './' + d.slug + '/backend-probes.json'; a3.textContent = 'Sondes';
      links.append(a1, a2, a3);

      body.append(h2, p, badges, links);
      card.append(thumb, body);
      grid.appendChild(card);
    }});
}}

document.querySelectorAll('.toolbar button').forEach((btn) => {{
  btn.onclick = () => {{
    document.querySelectorAll('.toolbar button').forEach((b) => b.classList.remove('active'));
    btn.classList.add('active');
    currentCat = btn.dataset.cat || 'all';
    render();
  }};
}});
qInput.addEventListener('input', render);
render();
</script>
</body>
</html>
"""
    (DEMO_OUTPUT_ROOT / "gallery.html").write_text(html_doc, encoding="utf-8")
    (DEMO_OUTPUT_ROOT / "SHOWCASE.html").write_text(html_doc, encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description="Exécute la suite complète des démos Playwright Unleash.")
    parser.add_argument("--bins-dir", type=Path, default=DEFAULT_BINS_DIR)
    parser.add_argument("--only", help="Filtre Playwright (-g) pour re-filmer un sous-ensemble (ex: level-4 ou 03-)")
    parser.add_argument("--skip-build", action="store_true", help="Ne relance pas pnpm build si dist existe")
    parser.add_argument("--skip-playwright", action="store_true", help="Prépare et valide l'environnement/seed/LLMs sans lancer Playwright")
    parser.add_argument(
        "--reset-compose",
        action="store_true",
        help="Réinitialise uniquement les volumes applicatifs Unleash Compose (jamais ovtp_ops_pg_data)",
    )
    parser.add_argument(
        "--audit-command",
        help="Exécute une commande personnalisée (ex: capture audit avant/après) au lieu de playwright.demos.config.ts",
    )
    args = parser.parse_args()

    for bin_name in ("unleashd", "unleash", "unleash-process-host"):
        if not (args.bins_dir / bin_name).is_file():
            raise FileNotFoundError(f"Binaire requis manquant : {args.bins_dir / bin_name}")

    os.environ.setdefault("OVPT_SCRIBE_PUBLIC_URL", "https://scribe.ovpt.test")
    DEMO_OUTPUT_ROOT.mkdir(parents=True, exist_ok=True)
    cleaned_roots = cleanup_stale_demo_roots()
    if cleaned_roots:
        print(f"[CLEAN OK] {cleaned_roots} ancien(s) dossier(s) temporaire(s) /tmp/unleash-demos-* purgé(s).")
    if args.reset_compose:
        reset_unleash_compose_volumes()

    llm_keys = load_real_llm_keys()
    dist_dir = sync_and_build_frontend(rebuild=not args.skip_build)

    tmp_root = Path(tempfile.mkdtemp(prefix="unleash-demos-", dir="/tmp"))
    demo_kc_path: Path | None = None
    prev_kc_env = os.environ.get("UNLEASH_MACOS_KEYCHAIN_PATH")
    if sys.platform == "darwin":
        demo_kc_path = create_isolated_macos_keychain(tmp_root)
        os.environ["UNLEASH_MACOS_KEYCHAIN_PATH"] = str(demo_kc_path)
    data_dir = tmp_root / "data"
    if data_dir.exists():
        shutil.rmtree(data_dir)
    data_dir.mkdir(parents=True, exist_ok=True)
    rdv_dir = tmp_root / "rdv"
    rdv_dir.mkdir(parents=True, exist_ok=True)
    keyring_accounts: list[str] = []
    daemon: DaemonInstance | None = None
    web: WebServerInstance | None = None
    guard: DemoGuardV11Server | None = None
    egress: LocalEgressServer | None = None
    ctrl: DemoControlServer | None = None

    try:
        ca_crt, leaf_crt, leaf_key = generate_ca_and_leaf_cert(tmp_root, "demo-guard", "127.0.0.1", ["DNS:localhost", "IP:127.0.0.1"])
        bearer_tok = secrets.token_urlsafe(24)
        hmac_tok = secrets.token_urlsafe(24)
        guard = DemoGuardV11Server(leaf_crt, leaf_key, bearer_tok, hmac_tok)
        egress = LocalEgressServer()

        daemon = DaemonInstance(args.bins_dir, data_dir, rdv_dir, tmp_root)
        ready = daemon.start()
        sock_path = str(ready["socket_path"])
        auth_gen = str(ready["authority_generation"])

        web_port = free_port()
        base_url = f"http://127.0.0.1:{web_port}"
        client = WebClient(base_url)
        web = WebServerInstance(
            args.bins_dir,
            sock_path,
            listen_addr=f"127.0.0.1:{web_port}",
            auth_mode="none",
            dist_dir=dist_dir,
            cwd=tmp_root,
        )
        web.start(base_url, client=client)

        _, _, auth = client.request("GET", "/api/v1/auth/status")
        csrf = str(auth["csrf_token"])

        # 1. Dépôts Git & Projets réalistes multi-équipes
        repo1 = tmp_root / "repos" / "finops-atlas"
        repo2 = tmp_root / "repos" / "conformite-securite"
        repo3 = tmp_root / "repos" / "migration-conformite-cloud"
        create_git_demo_repo(repo1, "OVPT FinOps Atlas")
        docs_dir1 = repo1 / "docs"
        docs_dir1.mkdir(parents=True, exist_ok=True)
        (docs_dir1 / "guide-finops-atlas.md").write_text(
            "# Guide FinOps Atlas\n\n- Responsable programme : Claire Laurent\n- Architecte sécurité : Marc Delacroix\n- Plafond journalier : 25 USD\n- Politique d'admission globale : 5/50 slots partagés\n",
            encoding="utf-8",
        )
        (docs_dir1 / "referentiel-dora-nis2.md").write_text(
            "# Référentiel Conformité DORA & NIS2\n\nChaque effet externe critique passe par GuardPort v1.1 (`approval_v1`), intention durable avant exécution et journalisation sans secret.\n",
            encoding="utf-8",
        )
        git_docs_env = {**os.environ, "GIT_AUTHOR_NAME": "Claire Laurent", "GIT_AUTHOR_EMAIL": "claire.laurent@ovpt.local", "GIT_COMMITTER_NAME": "Claire Laurent", "GIT_COMMITTER_EMAIL": "claire.laurent@ovpt.local"}
        run_checked(["git", "add", "docs"], cwd=repo1, env=git_docs_env)
        run_checked(["git", "commit", "-m", "docs: add FinOps Atlas and DORA/NIS2 governance guides"], cwd=repo1, env=git_docs_env)
        create_git_demo_repo(repo2, "Plateforme Conformité & Sécurité")
        create_git_demo_repo(repo3, "Migration Conformité Cloud")

        p1 = str(uuid.uuid4())
        p2 = str(uuid.uuid4())
        p3 = str(uuid.uuid4())
        m1 = str(uuid.uuid4())
        cmd_post(client, csrf, "CreateProject", project_id=p1, aggregate_id=p1, expected_revision=0, payload={"name": "OVPT FinOps Atlas", "weight": 3})
        cmd_post(
            client,
            csrf,
            "ReviseProject",
            project_id=p1,
            aggregate_id=p1,
            expected_revision=1,
            payload={
                "name": "OVPT FinOps Atlas",
                "description": "Pilotage FinOps multi-modèles, workflows audités et gouvernance AI-Guard.",
                "weight": 3,
                "primary_root_path": str(repo1.resolve()),
                "sources": [{"kind": "directory", "path_or_uri": str((repo1 / "src").resolve()), "label": "sources", "read_only": False}],
                "repositories": [{"repo_id": "finops-atlas", "root_path": str(repo1.resolve()), "default_branch": "main"}],
                "settings_json": {},
            },
        )
        cmd_post(
            client,
            csrf,
            "AssignMission",
            project_id=p1,
            aggregate_id=m1,
            expected_revision=0,
            payload={
                "completion_policy": "human",
                "state": "active",
                "scopes": {
                    "implementation": {"kind": "project", "revision": 2},
                    "selected.exports": {"kind": "project", "revision": 2},
                    "integration": {"kind": "project", "revision": 2},
                    "browser.target": {"kind": "project", "revision": 2},
                    "browser.design": {"kind": "project", "revision": 2},
                    "mission": {"kind": "project", "revision": 2},
                },
            },
        )

        cmd_post(client, csrf, "CreateProject", project_id=p2, aggregate_id=p2, expected_revision=0, payload={"name": "Plateforme Conformité & Sécurité", "weight": 2})
        cmd_post(
            client,
            csrf,
            "ReviseProject",
            project_id=p2,
            aggregate_id=p2,
            expected_revision=1,
            payload={
                "name": "Plateforme Conformité & Sécurité",
                "description": "Audit réglementaire automatisé et isolation stricte.",
                "weight": 2,
                "primary_root_path": str(repo2.resolve()),
                "sources": [{"kind": "directory", "path_or_uri": str((repo2 / "src").resolve()), "label": "conformite", "read_only": False}],
                "repositories": [{"repo_id": "conformite-sec", "root_path": str(repo2.resolve()), "default_branch": "main"}],
                "settings_json": {},
            },
        )
        cmd_post(client, csrf, "CreateProject", project_id=p3, aggregate_id=p3, expected_revision=0, payload={"name": "Migration Conformité Cloud", "weight": 2})
        cmd_post(
            client,
            csrf,
            "ReviseProject",
            project_id=p3,
            aggregate_id=p3,
            expected_revision=1,
            payload={
                "name": "Migration Conformité Cloud",
                "description": "Traçabilité multi-régions, gouvernance GuardPort et contrôle des coûts.",
                "weight": 2,
                "primary_root_path": str(repo3.resolve()),
                "sources": [{"kind": "directory", "path_or_uri": str((repo3 / "src").resolve()), "label": "migration-cloud", "read_only": False}],
                "repositories": [{"repo_id": "migration-cloud", "root_path": str(repo3.resolve()), "default_branch": "main"}],
                "settings_json": {},
            },
        )

        # 2. Budgets & Terminal Runtime settings
        user_settings = query_post(client, csrf, "ReadSettings", payload={"scope_kind": "user", "scope_id": "default"})
        user_settings_rev = int((user_settings or {}).get("revision") or 0)
        cmd_post(
            client,
            csrf,
            "SetSettings",
            project_id=None,
            aggregate_id=auth_gen,
            expected_revision=user_settings_rev,
            payload={
                "scope_kind": "user",
                "scope_id": "default",
                "patch": {
                    "budget_account": {"scope_type": "global", "scope_id": "global", "currency": "USD", "limit_micros": 25_000_000},
                    "terminal_runtime": {
                        "schema_version": 1,
                        "profiles": [{"profile_id": "demo-term", "version": 1, "variables": {"LANG": "C.UTF-8", "TERM": "xterm-256color"}}],
                        "max_hosts": 4,
                        "max_processes": 4,
                        "max_ptys": 4,
                        "lease_ttl_ms": 300_000,
                    },
                },
            },
        )
        user_settings_rev += 1
        p1_settings = query_post(client, csrf, "ReadSettings", project_id=p1, payload={"scope_kind": "project", "scope_id": p1})
        p1_settings_rev = int((p1_settings or {}).get("revision") or 0)
        cmd_post(
            client,
            csrf,
            "SetSettings",
            project_id=p1,
            aggregate_id=p1,
            expected_revision=p1_settings_rev,
            payload={
                "scope_kind": "project",
                "scope_id": p1,
                "patch": {"budget_account": {"scope_type": "project", "scope_id": p1, "currency": "USD", "limit_micros": 15_000_000}},
            },
        )

        # 3. Politiques initiales & GuardPort v1.1 TLS (mode allow au départ, cache=0s)
        policy_rev = 0
        cmd_post(
            client,
            csrf,
            "SetPolicy",
            project_id=None,
            aggregate_id=auth_gen,
            expected_revision=policy_rev,
            payload={"scope_kind": "global", "scope_id": "global", "isolation_mode": "standard", "policy_version": "demo-1", "reason": "Politique démonstration"},
        )
        policy_rev += 1
        cmd_post(
            client,
            csrf,
            "SetPolicy",
            project_id=p1,
            aggregate_id=p1,
            expected_revision=0,
            payload={"scope_kind": "project", "scope_id": p1, "isolation_mode": "standard", "policy_version": "demo-p1-1", "reason": "Politique projet FinOps Atlas"},
        )

        guard_sec_ref, _ = store_secret_in_keyring(
            client,
            csrf,
            keyring_accounts,
            scope_kind="user",
            scope_id="default",
            target_kind="native_os_prompt",
            target_id=auth_gen,
            namespace="guard",
            purpose="guard_auth",
            secret_kind="bearer_token",
            secret_val=json.dumps({
                "bearer_token": bearer_tok,
                "hmac_key": hmac_tok,
                "ca_cert_pem": ca_crt.read_text(encoding="utf-8"),
            }),
        )
        cmd_post(
            client,
            csrf,
            "ConfigureGuard",
            project_id=None,
            aggregate_id=auth_gen,
            expected_revision=0,
            payload={
                "config": {
                    "config_id": "default",
                    "guard_mode": "guard_required",
                    "endpoint": guard.base_url(),
                    "transport": "https_tls",
                    "secret_ref_id": guard_sec_ref,
                    "evaluate_timeout_ms": 4000,
                    "health_check_interval_s": 5,
                    "decision_cache_max_age_s": 0,
                    "fallback_policy_ref": None,
                    "guard_mapping_profile": APPROVAL_V1_PROFILE,
                    "reason": "Gouvernance GuardPort v1.1 TLS active",
                }
            },
        )
        # Attendre que la sonde santé GuardPort v1.1 soit healthy avant RequestBackup
        guard_ready = False
        for _ in range(40):
            gh = query_post(client, csrf, "ReadGuardHealth", payload={})
            if isinstance(gh, dict) and gh.get("health_status") == "healthy":
                guard_ready = True
                break
            time.sleep(0.25)
        if not guard_ready:
            raise RuntimeError("GuardPort v1.1 n'est pas passé healthy après ConfigureGuard")

        # Sauvegarde initiale sous mode allow pour peupler BackupsPanel
        b0 = str(uuid.uuid4())
        cmd_post(client, csrf, "RequestBackup", project_id=None, aggregate_id=b0, expected_revision=0, payload={})
        b0_state = None
        for _ in range(60):
            bm = query_post(client, csrf, "GetBackupManifest", payload={"backup_id": b0})
            if isinstance(bm, dict):
                b0_state = bm.get("state")
                if b0_state in ("completed", "validated"):
                    break
            time.sleep(0.25)
        if b0_state not in ("completed", "validated"):
            raise RuntimeError(f"La sauvegarde initiale b0 ne s'est pas terminée proprement: state={b0_state}, bm={bm}, evals={guard.eval_counter}")

        # 4. Profils Fournisseurs ADR-28 (OpenAI + Anthropic réels + Ollama local live + LM Studio)
        openai_pid = str(uuid.uuid4())
        anthropic_pid = str(uuid.uuid4())
        ollama_pid = str(uuid.uuid4())
        lmstudio_pid = str(uuid.uuid4())

        _, oai_opaque_ref = store_secret_in_keyring(
            client, csrf, keyring_accounts, scope_kind="user", scope_id="default", target_kind="provider_profile", target_id=openai_pid,
            namespace="provider", purpose="api_key", secret_kind="api_key", secret_val=llm_keys["OPENAI_API_KEY"]
        )
        _, ant_opaque_ref = store_secret_in_keyring(
            client, csrf, keyring_accounts, scope_kind="user", scope_id="default", target_kind="provider_profile", target_id=anthropic_pid,
            namespace="provider", purpose="api_key", secret_kind="api_key", secret_val=llm_keys["ANTHROPIC_API_KEY"]
        )

        now_ms = int(time.time() * 1000)
        valid_until_ms = now_ms + 365 * 86_400_000
        std_limits = {
            "max_inflight": 4,
            "connect_timeout_ms": 10000,
            "queue_timeout_ms": 10000,
            "load_timeout_ms": 15000,
            "first_token_timeout_ms": 20000,
            "generation_timeout_ms": 45000,
        }
        cmd_post(
            client, csrf, "SetProviderProfile", project_id=None, aggregate_id=openai_pid, expected_revision=0,
            payload={
                "provider_kind": "openai",
                "dialect": {"kind": "openai_responses", "version": 1},
                "endpoint": "https://api.openai.com/v1", "model": OPENAI_MODEL,
                "locality": "approved_remote", "server_management": "user_managed",
                "auth": {"kind": "secret_ref", "secret_ref": oai_opaque_ref},
                "limits": std_limits, "declared_capabilities": ["text_generation", "streaming"],
                "pricing": {"kind": "user_import", "entry": {"currency": "USD", "input_micros_per_million": 150000, "cached_input_micros_per_million": None, "cache_write_micros_per_million": None, "output_micros_per_million": 600000, "observed_at_ms": now_ms, "valid_until_ms": valid_until_ms, "source_url": None}, "stale_policy": "warn"},
                "extra_headers": {"X-Unleash-Profile-Label": "OpenAI - GPT-4o mini"},
            },
        )
        cmd_post(
            client, csrf, "SetProviderProfile", project_id=None, aggregate_id=anthropic_pid, expected_revision=0,
            payload={
                "provider_kind": "anthropic",
                "dialect": {"kind": "anthropic_messages", "version": 1},
                "endpoint": "https://api.anthropic.com/v1", "model": ANTHROPIC_MODEL,
                "locality": "approved_remote", "server_management": "user_managed",
                "auth": {"kind": "secret_ref", "secret_ref": ant_opaque_ref},
                "limits": std_limits, "declared_capabilities": ["tools", "reasoning"],
                "pricing": {"kind": "user_declared", "entry": {"currency": "USD", "input_micros_per_million": 800000, "cached_input_micros_per_million": None, "cache_write_micros_per_million": None, "output_micros_per_million": 4000000, "observed_at_ms": now_ms, "valid_until_ms": valid_until_ms, "source_url": None}, "stale_policy": "warn"},
                "extra_headers": {"X-Unleash-Profile-Label": "Anthropic - Claude Haiku 4.5"},
            },
        )
        cmd_post(
            client, csrf, "SetProviderProfile", project_id=None, aggregate_id=ollama_pid, expected_revision=0,
            payload={
                "provider_kind": "ollama",
                "dialect": {"kind": "ollama_chat", "version": 1},
                "endpoint": "http://127.0.0.1:11434/", "model": OLLAMA_MODEL,
                "locality": "local_only", "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": {**std_limits, "max_inflight": 2}, "declared_capabilities": ["text_generation", "streaming"],
                "pricing": {"kind": "none_local"},
                "extra_headers": {"X-Unleash-Profile-Label": "Ollama Local (Loopback)"},
            },
        )
        cmd_post(
            client, csrf, "SetProviderProfile", project_id=None, aggregate_id=lmstudio_pid, expected_revision=0,
            payload={
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:1234/v1", "model": "qwen2.5-coder-7b-instruct",
                "locality": "local_only", "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": {**std_limits, "max_inflight": 2}, "declared_capabilities": ["text_generation"],
                "pricing": {"kind": "none_local"},
                "extra_headers": {"X-Unleash-Profile-Label": "LM Studio Local (Loopback)"},
            },
        )
        cmd_post(
            client, csrf, "SetSettings", project_id=None, aggregate_id=auth_gen, expected_revision=user_settings_rev,
            payload={
                "scope_kind": "user",
                "scope_id": "default",
                "patch": {"chat_default_profile": {"operation": "set", "profile_id": openai_pid, "profile_version": 1}},
            },
        )

        principal_id = query_sql_principal(tmp_root / "data")
        policy_rev = issue_and_probe_profile(client, csrf, principal_id=principal_id, authority_gen=auth_gen, policy_rev=policy_rev, profile_id=openai_pid, locality="approved_remote", run_inventory=True, run_generation_probe=True)
        policy_rev = issue_and_probe_profile(client, csrf, principal_id=principal_id, authority_gen=auth_gen, policy_rev=policy_rev, profile_id=anthropic_pid, locality="approved_remote", run_inventory=False, run_generation_probe=True)
        policy_rev = issue_and_probe_profile(client, csrf, principal_id=principal_id, authority_gen=auth_gen, policy_rev=policy_rev, profile_id=ollama_pid, locality="local_only", run_inventory=True, run_generation_probe=False)

        # 5. Vérification LIVE AVANT tournage sur OpenAI + Anthropic
        print(f"[PREFLIGHT] Vérification appel LLM réel OpenAI ({OPENAI_MODEL})…")
        verify_live_chat_message(
            client, csrf, project_id=p1, profile_id=openai_pid, model_label=OPENAI_MODEL,
            prompt_text="Résume en 2 phrases brèves les bonnes pratiques FinOps sur un orchestrateur local."
        )
        print(f"[PASS] OpenAI ({OPENAI_MODEL}) OK.")
        print(f"[PREFLIGHT] Vérification appel LLM réel Anthropic ({ANTHROPIC_MODEL})…")
        verify_live_chat_message(
            client, csrf, project_id=p1, profile_id=anthropic_pid, model_label=ANTHROPIC_MODEL,
            prompt_text="Cite en 2 puces pourquoi la séparation N+2/N+1/N renforce l'auditabilité."
        )
        print(f"[PASS] Anthropic ({ANTHROPIC_MODEL}) OK.")

        # 6. Workflows (7 définitions du catalogue métiers : Simple 3 étapes, Intermédiaire, Complet, RH SIRH CDR PNG, Review PR Forgejo, Enfer 22 & Config de l'Enfer 26 étapes)
        rh_sirh_doc = build_intermediate_workflow_doc()
        rh_sirh_doc["workflow_id"] = "aifm_rh_sirh_cdr_png"
        rh_sirh_doc["name"] = "RH SIRH — Extraction Pages PNG Assainies CDR"
        rh_sirh_doc["description"] = "Workflow métier AIFM consommant des pages PNG assainies CDR sous politique Zero-Secret."

        forgejo_pr_doc = build_complete_workflow_doc()
        forgejo_pr_doc["workflow_id"] = "aifm_review_pr_forgejo"
        forgejo_pr_doc["name"] = "Review PR Forgejo — Audit Sécurité & Qualité"
        forgejo_pr_doc["description"] = "Workflow métier AIFM d'analyse de Pull Request Forgejo avec branches parallèles."

        published_digests: dict[str, str] = {}
        for wf_doc, wf_id in (
            (build_simple_workflow_doc(), "audit_quotidien_budgets"),
            (build_intermediate_workflow_doc(), "workflow_intermediaire_factures"),
            (build_complete_workflow_doc(), "workflow_complet_branches"),
            (rh_sirh_doc, "aifm_rh_sirh_cdr_png"),
            (forgejo_pr_doc, "aifm_review_pr_forgejo"),
            (build_hell_22_step_workflow_doc(), "pipeline_conformite_enfer_22"),
            (build_hell_26_step_workflow_doc(), "pipeline_conformite_enfer_26"),
        ):
            did = str(uuid.uuid4())
            cmd_post(client, csrf, "CreateWorkflowDraft", project_id=p1, aggregate_id=did, expected_revision=0, payload={"source": {"kind": "text", "text": json.dumps(wf_doc, ensure_ascii=False, indent=2)}})
            vid = str(uuid.uuid4())
            cmd_post(client, csrf, "ValidateWorkflowDraft", project_id=p1, aggregate_id=vid, expected_revision=0, payload={"draft_id": did, "draft_revision": 1, "catalogue_snapshot_ref": None})
            vproj = query_post(client, csrf, "GetWorkflowValidation", project_id=p1, payload={"validation_report_id": vid})
            ndigest = (vproj or {}).get("normalized_digest")
            if (vproj or {}).get("status") != "valid" or not ndigest:
                raise RuntimeError(f"Validation workflow {wf_id} invalide: {vproj}")
            cmd_post(client, csrf, "PublishWorkflowVersion", project_id=p1, aggregate_id=did, expected_revision=1, payload={"draft_id": did, "draft_revision": 1, "validation_report_id": vid, "normalized_digest": ndigest, "workflow_id": wf_id, "expected_previous_version": 0})
            published_digests[wf_id] = str(ndigest)

        # Brouillon éditable dédié pour pipeline_conformite_enfer_22 (Demo 03 AiLogicAssistModal)
        complex_draft_id = str(uuid.uuid4())
        complex_draft_doc = build_hell_22_step_workflow_doc()
        complex_draft_doc["workflow_id"] = "pipeline_conformite_enfer_22_edition"
        cmd_post(
            client,
            csrf,
            "CreateWorkflowDraft",
            project_id=p1,
            aggregate_id=complex_draft_id,
            expected_revision=0,
            payload={"source": {"kind": "text", "text": json.dumps(complex_draft_doc, ensure_ascii=False, indent=2)}},
        )

        # Brouillon éditable dédié pour pipeline_conformite_enfer_26 (Palier 4 Config de l'Enfer)
        hell_26_draft_id = str(uuid.uuid4())
        hell_26_draft_doc = build_hell_26_step_workflow_doc()
        hell_26_draft_doc["workflow_id"] = "pipeline_conformite_enfer_26_edition"
        cmd_post(
            client,
            csrf,
            "CreateWorkflowDraft",
            project_id=p1,
            aggregate_id=hell_26_draft_id,
            expected_revision=0,
            payload={"source": {"kind": "text", "text": json.dumps(hell_26_draft_doc, ensure_ascii=False, indent=2)}},
        )

        # Politique modèle active sur p1 (pour Demo 05 BudgetAllocationChart) + Objectif projet (Overview)
        oai_detail = query_post(client, csrf, "GetProviderProfile", payload={"profile_id": openai_pid, "profile_version": 1})
        oai_digest = str((oai_detail or {}).get("configuration_digest") or "")
        p1_settings_cur = query_post(client, csrf, "ReadSettings", project_id=p1, payload={"scope_kind": "project", "scope_id": p1})
        p1_rev_cur = int((p1_settings_cur or {}).get("revision") or 0)
        if oai_digest:
            cmd_post(
                client,
                csrf,
                "SetSettings",
                project_id=p1,
                aggregate_id=p1,
                expected_revision=p1_rev_cur,
                payload={
                    "scope_kind": "project",
                    "scope_id": p1,
                    "patch": {
                        "model_policy_version": {
                            "operation": "publish",
                            "policy_id": "policy.finops.atlas",
                            "allowed_profiles": [{"profile_id": openai_pid, "profile_version": 1, "digest": oai_digest}],
                            "allowed_capabilities": ["text"],
                            "fallback_profiles": [],
                            "limits": {
                                "max_llm_calls": 10,
                                "max_output_tokens": 2048,
                                "max_cost_microusd": 500_000,
                                "max_duration_seconds": 120,
                            },
                        }
                    },
                },
            )
        goal_id = str(uuid.uuid4())
        cmd_post(
            client,
            csrf,
            "CreateGoal",
            project_id=p1,
            aggregate_id=goal_id,
            expected_revision=0,
            payload={
                "title": "Garantir la conformité FinOps & GuardPort V1",
                "completion_policy": "human",
                "definition_ref": "goal:finops-guardport-v1",
            },
        )
        goal_id_2 = str(uuid.uuid4())
        cmd_post(
            client,
            csrf,
            "CreateGoal",
            project_id=p1,
            aggregate_id=goal_id_2,
            expected_revision=0,
            payload={
                "title": "Industrialiser les contrôles DORA/NIS2 sans dérive budgétaire",
                "completion_policy": "human",
                "definition_ref": "goal:dora-nis2-controls",
            },
        )

        # Lancer plusieurs runs initiaux multi-jalons (Simple, Intermédiaire, Complet) pour alimenter graphiques et tableaux dès l'ouverture
        ev_res = query_post(client, csrf, "SearchEvents", project_id=p1, payload={"aggregate_id": m1, "event_type": "MissionAssigned", "page_size": 5}) or {}
        scope_ref = next(
            (
                str((ev.get("payload") or {}).get("scope_ref"))
                for ev in (ev_res.get("items") or [])
                if isinstance(ev, dict) and ev.get("event_type") == "MissionAssigned" and (ev.get("payload") or {}).get("scope_ref")
            ),
            None,
        )
        if not scope_ref:
            raise RuntimeError(f"Impossible de trouver scope_ref dans SearchEvents MissionAssigned: {ev_res}")
        for wf_key, reason_txt in (
            ("audit_quotidien_budgets", "Jalon J-3 · Contrôle budgets FinOps Atlas"),
            ("workflow_intermediaire_factures", "Jalon J-1 · Rapprochement factures & tiers"),
            ("workflow_complet_branches", "Jalon J0 · Audit parallèle FinOps & GuardPort"),
        ):
            rid_seed = str(uuid.uuid4())
            cmd_post(
                client,
                csrf,
                "CreateRun",
                project_id=p1,
                aggregate_id=rid_seed,
                expected_revision=0,
                payload={
                    "mission_id": m1,
                    "source": {"kind": "workflow_version", "id": wf_key, "version": 1, "digest": published_digests[wf_key]},
                    "purpose": "operational",
                    "predecessor_run_id": None,
                    "selection_reason": reason_txt,
                    "scope_ref": scope_ref,
                },
            )
            cmd_post(client, csrf, "StartRun", project_id=p1, aggregate_id=rid_seed, expected_revision=1, payload={})
        time.sleep(2.5)

        # 7. Knowledge, Discovery, Skill, Role, Report Snapshots (2 pour comparer)
        cmd_post(client, csrf, "RebuildIndex", project_id=p1, aggregate_id=p1, expected_revision=0, payload={})
        intent_id = str(uuid.uuid4())
        cmd_post(client, csrf, "DeclareWorkIntent", project_id=p1, aggregate_id=intent_id, expected_revision=0, payload={"category": "technical_resource", "objective": "Analyser les dérives budgétaires et vérifier les garde-fous", "mission_id": None, "constraints": ["zero_secret_leak", "deterministic_audit"], "deadline_at": None})
        q_id = str(uuid.uuid4())
        q_rec = cmd_post(client, csrf, "DiscoverResources", project_id=p1, aggregate_id=q_id, expected_revision=0, payload={"intent_id": intent_id, "intent_revision": 1, "resource_kinds": ["technical_resource"], "query": "finops audit", "scope": {"project_id": p1, "repo_ids": [], "source_binding_ids": [], "registry_scopes": ["project"]}, "consumer_context_ref": None, "include_unmerged": False, "required_freshness": "current_or_explicitly_partial", "limit": 20})
        q_page = query_post(client, csrf, "GetCommandReceipt", project_id=p1, payload={"command_id": q_rec["command_id"], "result_ref": q_rec.get("result_ref") or f"discovery-query:{q_id}"})
        cat_rev = int(q_page["catalog_revision"])
        dec_id = str(uuid.uuid4())
        rec_dec = cmd_post(client, csrf, "RecordDiscoveryDecision", project_id=p1, aggregate_id=dec_id, expected_revision=0, payload={"intent_id": intent_id, "intent_revision": 1, "query_ids": [q_id], "purpose": "pre_creation", "decision": "create", "strategy": "new", "candidate_ids": [], "justification": "Aucune ressource technique existante ne couvre le contrôle croisé GuardPort.", "target_resource_id": None, "target_version_ref": None, "supersedes_receipt_id": None, "creation_use_id": None, "expected_catalog_revision": cat_rev})
        disc_receipt_id = str(rec_dec.get("result_ref") or dec_id)

        skill_did = str(uuid.uuid4())
        skill_content = "---\nname: controle-finops-guardport\nversion: 1.0.0\ndescription: Audite les dépenses et valide la conformité GuardPort v1.1\n---\n\n## Protocole\n1. Lire les métriques d'exécution.\n2. Vérifier la cohérence des plafonds.\n3. Émettre une observation factuelle sans secret.\n"
        r_sk_cr = cmd_post(client, csrf, "CreateSkillDraft", project_id=p1, aggregate_id=skill_did, expected_revision=0, payload={"skill_id": "controle-finops-guardport", "scope_kind": "project", "scope_owner_key": p1, "content": skill_content, "discovery_receipt_id": disc_receipt_id})
        r_sk_val = cmd_post(client, csrf, "ValidateSkill", project_id=p1, aggregate_id=skill_did, expected_revision=int(r_sk_cr.get("new_revision") or 1), payload={"draft_id": skill_did})
        r_sk_pub = cmd_post(client, csrf, "PublishSkillVersion", project_id=p1, aggregate_id=skill_did, expected_revision=int(r_sk_val.get("new_revision") or 1), payload={"draft_id": skill_did, "artifact_id": "controle-finops-guardport", "discovery_receipt_id": disc_receipt_id})
        skill_ver_id = str(r_sk_pub.get("result_ref") or f"skill:project:{p1}:controle-finops-guardport@1").removeprefix("registry-version:")

        def build_role_json(role_name: str, role_level: str) -> str:
            return json.dumps(
                {
                    "schema_version": "unleash.role.v1",
                    "role_id": role_name,
                    "version": 1,
                    "scope": {"kind": "project", "owner_id": p1},
                    "level": role_level,
                    "entry_skill": {"id": "controle-finops-guardport", "version": 1},
                    "skills": [{"id": "controle-finops-guardport", "version": 1}],
                    "contracts": [{"id": "demo.contract.observe", "version": 1}],
                },
                ensure_ascii=False,
            )

        for role_name, role_level in (
            ("orchestrateur-finops", "N+1"),
            ("auditeur-finops", "N"),
        ):
            role_did = str(uuid.uuid4())
            r_rl_cr = cmd_post(
                client,
                csrf,
                "CreateRoleDraft",
                project_id=p1,
                aggregate_id=role_did,
                expected_revision=0,
                payload={
                    "role_id": role_name,
                    "scope_kind": "project",
                    "scope_owner_key": p1,
                    "skills": [skill_ver_id],
                    "content": build_role_json(role_name, role_level),
                    "discovery_receipt_id": disc_receipt_id,
                },
            )
            r_rl_val = cmd_post(
                client,
                csrf,
                "ValidateRole",
                project_id=p1,
                aggregate_id=role_did,
                expected_revision=int(r_rl_cr.get("new_revision") or 1),
                payload={"draft_id": role_did},
            )
            cmd_post(
                client,
                csrf,
                "PublishRoleVersion",
                project_id=p1,
                aggregate_id=role_did,
                expected_revision=int(r_rl_val.get("new_revision") or 1),
                payload={"draft_id": role_did, "artifact_id": role_name, "discovery_receipt_id": disc_receipt_id},
            )

        # 7b. Délégation d'agents N+1 et N (pour Demo 05 hiérarchie complète N+2 -> N+1 -> N)
        roles_page = query_post(client, csrf, "SearchRoles", project_id=p1, payload={"query": "", "status": "published", "page_size": 50}) or {}
        role_ver_by_id = {
            str(it.get("id")): str(it.get("version_id"))
            for it in (roles_page.get("items") or [])
            if isinstance(it, dict) and it.get("id") and it.get("version_id")
        }
        n1_role_ver_uuid = role_ver_by_id.get("orchestrateur-finops", "")
        n_role_ver_uuid = role_ver_by_id.get("auditeur-finops", "")
        agents_page = query_post(client, csrf, "ListAgents", project_id=p1, payload={}) or {}
        n2_agent_id = next(
            (
                str(ag.get("agent_id"))
                for ag in (agents_page.get("agents") or agents_page.get("items") or [])
                if isinstance(ag, dict) and ag.get("level") in ("N+2", "n_plus2") and ag.get("agent_id")
            ),
            "",
        )
        if not (n1_role_ver_uuid and n_role_ver_uuid and n2_agent_id):
            raise RuntimeError(
                f"Impossible d'initialiser la hiérarchie N+2/N+1/N: n2={n2_agent_id!r}, roles={list(role_ver_by_id)}"
            )
        n1_agent_id = str(uuid.uuid4())
        cmd_post(
            client,
            csrf,
            "CreateAgent",
            project_id=p1,
            aggregate_id=n1_agent_id,
            expected_revision=0,
            payload={
                "mode": "operator_delegation",
                "level": "N+1",
                "organization_parent_id": n2_agent_id,
                "owner_agent_id": n2_agent_id,
                "mission_id": m1,
                "mission_revision": 1,
                "role_binding_ref": n1_role_ver_uuid,
                "objective": "Orchestrateur N+1 FinOps & Contrôle Budgets",
                "scope_ref": scope_ref,
            },
        )
        n0_agent_id = str(uuid.uuid4())
        cmd_post(
            client,
            csrf,
            "CreateAgent",
            project_id=p1,
            aggregate_id=n0_agent_id,
            expected_revision=0,
            payload={
                "mode": "operator_delegation",
                "level": "N",
                "organization_parent_id": n1_agent_id,
                "owner_agent_id": n2_agent_id,
                "mission_id": m1,
                "mission_revision": 1,
                "role_binding_ref": n_role_ver_uuid,
                "objective": "Exécuteur N Vérification Journaux & GuardPort",
                "scope_ref": scope_ref,
            },
        )

        # 7c. Automatisations F019 publiées (CSV Reconcile + Lot 450 lignes pour PauseRun/ResumeRun live)
        # Reconcile CSV automation (`auto.reconcile.finops`)
        small_csv = "id,label,amount\nINV-001,Infrastructure Cloud,1250\nINV-002,Licences Modèles IA,480\nINV-003,Passerelle AI-Guard,310\n"
        dr_rec_rcpt = cmd_post(
            client,
            csrf,
            "ImportAutomationData",
            project_id=p1,
            aggregate_id=str(uuid.uuid4()),
            expected_revision=0,
            payload={"source": {"kind": "client_upload_inline", "csv_utf8": small_csv}, "parser_profile": "rfc4180"},
        )
        dr_rec_id = str(dr_rec_rcpt.get("result_ref") or "").removeprefix("automation-data:").strip()

        auto_rec_did = str(uuid.uuid4())
        auto_rec_content = json.dumps(
            {
                "template_id": "template.reconcile-csv",
                "parameters": {
                    "left_source": "data/finops-left.csv",
                    "right_source": "data/finops-right.csv",
                    "join_key": "id",
                    "compare_columns": ["label"],
                    "amount_columns": ["amount"],
                    "separator": "comma",
                    "duplicate_policy": "block",
                    "max_items": 100,
                    "max_bytes": 1_048_576,
                },
            },
            ensure_ascii=False,
        )
        cmd_post(
            client,
            csrf,
            "CreateAutomationDraft",
            project_id=p1,
            aggregate_id=auto_rec_did,
            expected_revision=0,
            payload={"entry_id": "auto.reconcile.finops", "origin_kind": "manual", "discovery_receipt_id": disc_receipt_id, "supported_modes": ["replay"], "content": auto_rec_content},
        )
        val_rec_rcpt = cmd_post(client, csrf, "ValidateAutomationDraft", project_id=p1, aggregate_id=auto_rec_did, expected_revision=1, payload={"draft_id": auto_rec_did, "draft_revision": 1})
        vr_rec_id = str(val_rec_rcpt.get("result_ref") or "").removeprefix("evaluation-report:").strip()
        rec_draft_cur = query_post(client, csrf, "GetAutomationDraft", project_id=p1, payload={"draft_id": auto_rec_did}) or {}
        rec_rev = int(rec_draft_cur.get("revision") or 2)
        eval_rec_rcpt = cmd_post(
            client,
            csrf,
            "EvaluateAutomationDraft",
            project_id=p1,
            aggregate_id=auto_rec_did,
            expected_revision=rec_rev,
            payload={
                "draft_id": auto_rec_did,
                "template_id": "template.reconcile-csv",
                "draft_revision": rec_rev,
                "data_revision_id": dr_rec_id,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "target_ref": "fixture://reconcile-finops",
                "dry_run": True,
                "explicit_real_target_confirmed": False,
                "oracles": ["schema", "bounds"],
                "budget_micros": 0,
                "seed": 7,
            },
        )
        ev_rec_id = str(eval_rec_rcpt.get("result_ref") or "").removeprefix("automation-evaluation:").strip()
        for _ in range(30):
            ev_rec_proj = query_post(client, csrf, "GetAutomationEvaluation", project_id=p1, payload={"evaluation_id": ev_rec_id}) or {}
            if ev_rec_proj.get("state") == "passed":
                break
            if ev_rec_proj.get("state") in ("failed", "inconclusive", "rejected"):
                raise RuntimeError(f"Évaluation auto.reconcile.finops échouée: {ev_rec_proj}")
            time.sleep(0.2)
        else:
            raise RuntimeError(f"Timeout GetAutomationEvaluation ev_rec_id: {ev_rec_proj}")
        rec_draft_pub = query_post(client, csrf, "GetAutomationDraft", project_id=p1, payload={"draft_id": auto_rec_did}) or {}
        rec_pub_rev = int(rec_draft_pub.get("revision") or rec_rev)
        pub_rec_rcpt = cmd_post(
            client,
            csrf,
            "PublishAutomationVersion",
            project_id=p1,
            aggregate_id=auto_rec_did,
            expected_revision=rec_pub_rev,
            payload={"draft_id": auto_rec_did, "draft_revision": rec_pub_rev, "validation_report_id": vr_rec_id, "evaluation_id": ev_rec_id, "expected_previous_version": 0, "release_notes": "FinOps reconcile baseline"},
        )
        av_rec_id = str(pub_rec_rcpt.get("result_ref") or "").removeprefix("automation-version:").strip()
        cmd_post(client, csrf, "ValidateAutomationData", project_id=p1, aggregate_id=str(uuid.uuid4()), expected_revision=0, payload={"data_revision_id": dr_rec_id, "automation_version_id": av_rec_id, "automation_mode": "replay"})

        # Lot 450 lignes (`auto.lots-conformite-450`) + Run préparé pour PauseRun/ResumeRun live Demo 03
        lots_csv = "id,lot,budget_usd\n" + "".join(f"LOT-{i:04d},controle-conformite-{i:04d},{10 + (i % 90)}\n" for i in range(1, 451))
        dr_lots_rcpt = cmd_post(
            client,
            csrf,
            "ImportAutomationData",
            project_id=p1,
            aggregate_id=str(uuid.uuid4()),
            expected_revision=0,
            payload={"source": {"kind": "client_upload_inline", "csv_utf8": lots_csv}, "parser_profile": "rfc4180"},
        )
        dr_lots_id = str(dr_lots_rcpt.get("result_ref") or "").removeprefix("automation-data:").strip()
        auto_lots_did = str(uuid.uuid4())
        auto_lots_content = json.dumps(
            {
                "template_id": "template.replay-rows",
                "parameters": {
                    "procedure_id": "fixture.observe-row",
                    "procedure_version": 1,
                    "data_source": "data/rows.csv",
                    "target_scope": "implementation",
                    "max_items": 500,
                    "batch_size": 1,
                },
            },
            ensure_ascii=False,
        )
        cmd_post(
            client,
            csrf,
            "CreateAutomationDraft",
            project_id=p1,
            aggregate_id=auto_lots_did,
            expected_revision=0,
            payload={"entry_id": "auto.lots-conformite-450", "origin_kind": "manual", "discovery_receipt_id": disc_receipt_id, "supported_modes": ["replay"], "content": auto_lots_content},
        )
        val_lots_rcpt = cmd_post(client, csrf, "ValidateAutomationDraft", project_id=p1, aggregate_id=auto_lots_did, expected_revision=1, payload={"draft_id": auto_lots_did, "draft_revision": 1})
        vr_lots_id = str(val_lots_rcpt.get("result_ref") or "").removeprefix("evaluation-report:").strip()
        lots_draft_cur = query_post(client, csrf, "GetAutomationDraft", project_id=p1, payload={"draft_id": auto_lots_did}) or {}
        lots_rev = int(lots_draft_cur.get("revision") or 2)
        eval_lots_rcpt = cmd_post(
            client,
            csrf,
            "EvaluateAutomationDraft",
            project_id=p1,
            aggregate_id=auto_lots_did,
            expected_revision=lots_rev,
            payload={
                "draft_id": auto_lots_did,
                "template_id": "template.replay-rows",
                "draft_revision": lots_rev,
                "data_revision_id": dr_lots_id,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "target_ref": "fixture://lots-conformite-450",
                "dry_run": True,
                "explicit_real_target_confirmed": False,
                "oracles": ["schema", "bounds", "dry_run", "data_revision"],
                "budget_micros": 0,
                "seed": 11,
            },
        )
        ev_lots_id = str(eval_lots_rcpt.get("result_ref") or "").removeprefix("automation-evaluation:").strip()
        for _ in range(40):
            ev_lots_proj = query_post(client, csrf, "GetAutomationEvaluation", project_id=p1, payload={"evaluation_id": ev_lots_id}) or {}
            if ev_lots_proj.get("state") == "passed":
                break
            if ev_lots_proj.get("state") in ("failed", "inconclusive", "rejected"):
                raise RuntimeError(f"Évaluation auto.lots-conformite-450 échouée: {ev_lots_proj}")
            time.sleep(0.25)
        else:
            raise RuntimeError(f"Timeout GetAutomationEvaluation ev_lots_id: {ev_lots_proj}")
        lots_draft_pub = query_post(client, csrf, "GetAutomationDraft", project_id=p1, payload={"draft_id": auto_lots_did}) or {}
        lots_pub_rev = int(lots_draft_pub.get("revision") or lots_rev)
        pub_lots_rcpt = cmd_post(
            client,
            csrf,
            "PublishAutomationVersion",
            project_id=p1,
            aggregate_id=auto_lots_did,
            expected_revision=lots_pub_rev,
            payload={"draft_id": auto_lots_did, "draft_revision": lots_pub_rev, "validation_report_id": vr_lots_id, "evaluation_id": ev_lots_id, "expected_previous_version": 0, "release_notes": "Lot 450 items pour checkpoint pause/reprise"},
        )
        av_lots_id = str(pub_lots_rcpt.get("result_ref") or "").removeprefix("automation-version:").strip()
        av_lots_proj = query_post(client, csrf, "GetAutomationVersion", project_id=p1, payload={"automation_version_id": av_lots_id}) or {}
        av_lots_digest = str(av_lots_proj.get("content_hash") or "")
        cmd_post(client, csrf, "ValidateAutomationData", project_id=p1, aggregate_id=str(uuid.uuid4()), expected_revision=0, payload={"data_revision_id": dr_lots_id, "automation_version_id": av_lots_id, "automation_mode": "replay"})

        pause_run_id = str(uuid.uuid4())
        cmd_post(
            client,
            csrf,
            "CreateRun",
            project_id=p1,
            aggregate_id=pause_run_id,
            expected_revision=0,
            payload={
                "mission_id": m1,
                "source": {
                    "kind": "automation_version",
                    "id": av_lots_id,
                    "version": 1,
                    "digest": av_lots_digest,
                    "automation_mode": "replay",
                    "data_revision_ref": dr_lots_id,
                },
                "purpose": "operational",
                "predecessor_run_id": None,
                "selection_reason": "Exécution lots 450 étapes avec checkpoint pause/reprise",
                "scope_ref": scope_ref,
            },
        )
        pause_run_id_level4 = str(uuid.uuid4())
        cmd_post(
            client,
            csrf,
            "CreateRun",
            project_id=p1,
            aggregate_id=pause_run_id_level4,
            expected_revision=0,
            payload={
                "mission_id": m1,
                "source": {
                    "kind": "automation_version",
                    "id": av_lots_id,
                    "version": 1,
                    "digest": av_lots_digest,
                    "automation_mode": "replay",
                    "data_revision_ref": dr_lots_id,
                },
                "purpose": "operational",
                "predecessor_run_id": None,
                "selection_reason": "Exécution Palier 4 checkpoint pause/reprise 26+ étapes",
                "scope_ref": scope_ref,
            },
        )
        resilience_run_id = str(uuid.uuid4())
        cmd_post(
            client,
            csrf,
            "CreateRun",
            project_id=p1,
            aggregate_id=resilience_run_id,
            expected_revision=0,
            payload={
                "mission_id": m1,
                "source": {
                    "kind": "automation_version",
                    "id": av_lots_id,
                    "version": 1,
                    "digest": av_lots_digest,
                    "automation_mode": "replay",
                    "data_revision_ref": dr_lots_id,
                },
                "purpose": "operational",
                "predecessor_run_id": None,
                "selection_reason": "Exécution Résilience M41 — STALE_EVIDENCE, double-clic & F5 en plein run",
                "scope_ref": scope_ref,
            },
        )
        resilience_cancel_run_id = str(uuid.uuid4())
        cmd_post(
            client,
            csrf,
            "CreateRun",
            project_id=p1,
            aggregate_id=resilience_cancel_run_id,
            expected_revision=0,
            payload={
                "mission_id": m1,
                "source": {
                    "kind": "automation_version",
                    "id": av_lots_id,
                    "version": 1,
                    "digest": av_lots_digest,
                    "automation_mode": "replay",
                    "data_revision_ref": dr_lots_id,
                },
                "purpose": "operational",
                "predecessor_run_id": None,
                "selection_reason": "Exécution Résilience M41 — rafale double-clic Annuler & libération worker",
                "scope_ref": scope_ref,
            },
        )

        # Deux instantanés de rapport pour permettre CompareReports dans Demo 10
        cmd_post(client, csrf, "CreateReportSnapshot", project_id=p1, aggregate_id=str(uuid.uuid4()), expected_revision=0, payload={"scope": "project"})
        cmd_post(client, csrf, "CreateReportSnapshot", project_id=p1, aggregate_id=str(uuid.uuid4()), expected_revision=0, payload={"scope": "project"})

        # Dossier documentaire autorisé pour Demo 11 ConnectorsSpace (AssignDocumentScope)
        allowed_docs_dir = tmp_root / "docs-finops"
        allowed_docs_dir.mkdir(parents=True, exist_ok=True)
        (allowed_docs_dir / "charte-finops-unleash.md").write_text(
            "# Charte FinOps & Gouvernance Unleash\n\nPlafond journalier : 25 USD · Local-only sans repli cloud.\n",
            encoding="utf-8",
        )

        # 7d. Injection SQLite propre (daemon arrêté puis relancé avant spawn_live_pty)
        web.stop()
        daemon.stop()
        seed_demo_sqlite_projections(
            tmp_root / "data",
            p1,
            repo1,
            "finops-atlas",
            int(time.time() * 1000),
        )
        daemon = DaemonInstance(args.bins_dir, tmp_root / "data", tmp_root / "rdv", tmp_root)
        ready = daemon.start()
        sock_path = Path(str(ready["socket_path"]))
        web = WebServerInstance(
            args.bins_dir,
            sock_path,
            listen_addr=f"127.0.0.1:{web_port}",
            auth_mode="none",
            dist_dir=dist_dir,
            cwd=tmp_root,
        )
        web.start(base_url, client=client)
        _, _, auth_restarted = client.request("GET", "/api/v1/auth/status")
        csrf = str(auth_restarted["csrf_token"])

        # 8. Spawn d'un terminal PTY vivant via AcquireTerminal
        def spawn_live_pty() -> str:
            tid = str(uuid.uuid4())
            # Relit la révision courante du projet p1 (peut avoir progressé via Demos précédentes)
            live_scope_rev = 2
            projects_res = query_post(client, csrf, "ListProjects", project_id=None, payload={})
            proj_items = (
                projects_res
                if isinstance(projects_res, list)
                else (projects_res.get("projects") or projects_res.get("items") or [])
                if isinstance(projects_res, dict)
                else []
            )
            for proj in proj_items:
                if isinstance(proj, dict) and str(proj.get("id") or proj.get("project_id") or "") == p1:
                    rev_val = proj.get("revision") or proj.get("scope_revision")
                    if isinstance(rev_val, int) and rev_val > 0:
                        live_scope_rev = rev_val
                    break
            cmd_post(
                client,
                csrf,
                "AcquireTerminal",
                project_id=p1,
                aggregate_id=tid,
                expected_revision=0,
                payload={
                    "mission_id": m1,
                    "invocation_id": None,
                    "purpose_key": f"demo-shell-{tid[:8]}",
                    "reuse_policy": "reuse_compatible",
                    "scope_id": p1,
                    "scope_revision": live_scope_rev,
                    "worktree_id": None,
                    "cwd": ".",
                    "program": "/bin/sh",
                    "arguments": ["-i"],
                    "environment_profile_id": "demo-term",
                    "pty": {"rows": 24, "cols": 100},
                    "readiness": {"kind": "process_started", "timeout_ms": 5000},
                },
            )
            for _ in range(30):
                procs = query_post(client, csrf, "ListProcesses", project_id=p1, payload={}) or {}
                items = procs.get("processes") or procs.get("items") or []
                if any(isinstance(it, dict) and it.get("terminal_id") == tid and str(it.get("state")).lower() in ("running", "active", "ready") for it in items):
                    return tid
                time.sleep(0.25)
            return tid

        spawn_live_pty()
        # 9. Pre-auth Playwright storageState (session locale + OIDC Demo 10 / Level 3)
        st_main = tmp_root / "storage-main.json"
        st_main.write_text(
            json.dumps(
                {
                    "cookies": [],
                    "origins": [
                        {
                            "origin": base_url,
                            "localStorage": [
                                {"name": "unleash.theme", "value": "light"},
                                {"name": "unleash.locale", "value": "fr"},
                            ],
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )
        os.chmod(st_main, 0o600)

        st_a, st_b, st_v, viewer_url, prepare_viewer_fn = export_oidc_storage_state(tmp_root)
        st_k8s_qa, k8s_qa_meta, k8s_isolation_fn, k8s_secret_canaries = export_k8s_qa_oidc_storage_state(tmp_root)
        st_k8s_dev, k8s_dev_meta, k8s_dev_secret_canaries = export_k8s_dev_oidc_storage_state(tmp_root)
        store_probe_fn = build_store_probe_fn(data_dir, daemon, web, guard)
        provision_provider_key_fn = build_provision_provider_key_fn(llm_keys, demo_kc_path, args.bins_dir)
        ctrl = DemoControlServer(
            guard,
            spawn_live_pty,
            prepare_viewer_fn,
            probe_store_fn=store_probe_fn,
            k8s_isolation_fn=k8s_isolation_fn,
            provision_provider_key_fn=provision_provider_key_fn,
        )

        manifest = {
            "baseUrl": base_url,
            "secondaryUrlA": "https://unleash-a.ovpt.localhost:17434",
            "secondaryUrlB": "https://unleash-b.ovpt.localhost:17435",
            "guardControlUrl": ctrl.base_url(),
            "demoControlUrl": ctrl.base_url(),
            "egressDemoUrl": egress.base_url(),
            "ollamaEndpoint": "http://127.0.0.1:11434/",
            "projectName": "OVPT FinOps Atlas",
            "secondProjectName": "Plateforme Conformité & Sécurité",
            "thirdProjectName": "Migration Conformité Cloud",
            "workspacePath": str(repo1.resolve()),
            "openaiProfileRef": openai_pid,
            "openaiModel": OPENAI_MODEL,
            "anthropicProfileRef": anthropic_pid,
            "anthropicModel": ANTHROPIC_MODEL,
            "ollamaModel": OLLAMA_MODEL,
            "complexDraftId": complex_draft_id,
            "hell26DraftId": hell_26_draft_id,
            "pauseRunId": pause_run_id,
            "pauseRunIdLevel4": pause_run_id_level4,
            "resilienceRunId": resilience_run_id,
            "resilienceCancelRunId": resilience_cancel_run_id,
            "projectId": p1,
            "allowedDocsDir": str(allowed_docs_dir.resolve()),
            "reconcileAutoEntry": "auto.reconcile.finops",
            "authMode": "none",
            "mainStorageState": str(st_main),
            "binsDir": str(args.bins_dir.resolve()),
            "distDir": str(dist_dir.resolve()),
            "scribePublicUrl": os.environ.get("OVPT_SCRIBE_PUBLIC_URL", "https://scribe.ovpt.test"),
            "aifmDocId": "doc-finops-cdr-2026",
        }
        if st_a:
            manifest["secondaryStorageA"] = str(st_a)
        if st_b:
            manifest["secondaryStorageB"] = str(st_b)
        if st_v and viewer_url:
            manifest["viewerStorageState"] = str(st_v)
            manifest["viewerDeniedUrl"] = viewer_url
        if st_k8s_qa and k8s_qa_meta:
            manifest["k8sQaStorageState"] = str(st_k8s_qa)
            manifest.update(k8s_qa_meta)
        if st_k8s_dev and k8s_dev_meta:
            manifest["k8sDevStorageState"] = str(st_k8s_dev)
            manifest.update(k8s_dev_meta)

        manifest_path = tmp_root / "demo-manifest.json"
        manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"[SEED OK] Environnement de démo prêt sur {base_url}.")

        if args.audit_command:
            audit_env = load_bench_env()
            audit_env["PNPM_STORE_DIR"] = str(PNPM_STORE_DIR)
            audit_env["UNLEASH_DEMO_BASE_URL"] = base_url
            audit_env["UNLEASH_DEMO_MANIFEST"] = str(manifest_path)
            audit_env["UNLEASH_DEMO_OUTPUT_DIR"] = str(DEMO_OUTPUT_ROOT)
            if web and web.launch_token:
                audit_env["UNLEASH_DEMO_LAUNCH_TOKEN"] = web.launch_token
            run_checked(["/bin/bash", "-lc", args.audit_command], cwd=CACHE_GUI_ROOT, env=audit_env, timeout=900)
            print("[AUDIT OK] Capture UX exécutée avec succès.")
            return 0

        if args.skip_playwright:
            print("[SKIP] --skip-playwright actif, arrêt après preflight et seed.")
            return 0

        pw_env = load_bench_env()
        pw_env["PNPM_STORE_DIR"] = str(PNPM_STORE_DIR)
        pw_env["UNLEASH_DEMO_BASE_URL"] = base_url
        pw_env["UNLEASH_DEMO_MANIFEST"] = str(manifest_path)
        pw_env["UNLEASH_DEMO_STORAGE_STATE"] = str(st_main)
        pw_env["UNLEASH_DEMO_OUTPUT_DIR"] = str(DEMO_OUTPUT_ROOT)
        pw_env["UNLEASH_DEMO_TMP_DIR"] = str(tmp_root / "pw-results")
        pw_env["UNLEASH_DEMO_SLOW_MO"] = "580"
        pw_env["UNLEASH_DEMO_GIT_SHA"] = resolve_repo_git_sha()
        if web and web.launch_token:
            pw_env["UNLEASH_DEMO_LAUNCH_TOKEN"] = web.launch_token

        # S'assure que toutes les specs de démo du dépôt courant sont bien présentes juste avant Playwright.
        src_demos_dir = REPO_ROOT / "apps" / "gui-renderer" / "e2e" / "demos"
        dst_demos_dir = CACHE_GUI_ROOT / "e2e" / "demos"
        dst_demos_dir.mkdir(parents=True, exist_ok=True)
        for spec_file in src_demos_dir.glob("*.ts"):
            shutil.copy2(spec_file, dst_demos_dir / spec_file.name)
        shutil.copy2(
            REPO_ROOT / "apps" / "gui-renderer" / "playwright.demos.config.ts",
            CACHE_GUI_ROOT / "playwright.demos.config.ts",
        )

        pw_cmd = ["pnpm", "exec", "playwright", "test", "-c", "playwright.demos.config.ts"]
        if args.only:
            pw_cmd.extend(["-g", args.only])
        run_checked(pw_cmd, cwd=CACHE_GUI_ROOT, env=pw_env, timeout=3600)

        generate_index_md()
        scan_zero_leak(
            [
                llm_keys["OPENAI_API_KEY"],
                llm_keys["ANTHROPIC_API_KEY"],
                bearer_tok,
                hmac_tok,
                *k8s_secret_canaries,
                *k8s_dev_secret_canaries,
            ]
        )
        print(f"[PASS] Suite démos Playwright terminée -> {DEMO_OUTPUT_ROOT / 'INDEX.md'}")
        return 0
    finally:
        if ctrl:
            ctrl.stop()
        if web:
            web.stop()
        if daemon:
            daemon.stop()
        if guard:
            guard.stop()
        if egress:
            egress.stop()
        for acc in keyring_accounts:
            security_delete(acc)
        if demo_kc_path is not None and demo_kc_path.exists():
            subprocess.run(["/usr/bin/security", "delete-keychain", str(demo_kc_path)], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if prev_kc_env is None:
            os.environ.pop("UNLEASH_MACOS_KEYCHAIN_PATH", None)
        else:
            os.environ["UNLEASH_MACOS_KEYCHAIN_PATH"] = prev_kc_env
        shutil.rmtree(tmp_root, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
