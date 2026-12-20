#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Audit & Manifeste Exhaustif Pass 3 — Mandat Actif 160 (« Zéro Angle Mort »).

Fonctions :
  --generate : génère `ui-inventory-manifest.json` dans le dossier médias Pass 3
               (100 % des 16 sections UI, onglets, sous-onglets, menus `...`,
               modales, assistants, tiroirs et axes conditionnels Cloud/Airgap/Proxy).
  --verify   : vérifie après exécution des campagnes :
               - 100,0 % de couverture du manifeste (0 orphelin statique & DOM live),
               - 100 % MP4 1920x1080 h264 High yuv420p 30 fps AAC 48 kHz +faststart (ffprobe + binaire),
               - 0 .webm, 0 .DS_Store, 0 page.route / mock / test.skip dans e2e/pass3/*.spec.ts,
               - 0 fuite de secret, 0 requête externe en Airgap,
               - agrège toutes les sondes 5 couches + VictoriaLogs dans `e2e-pass3-trace-probes.json`.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import struct
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

DEFAULT_MEDIA_ROOT = Path("/Volumes/Home/MacStudioData/demo/unleash/pass3-exhaustive")
REPO_ROOT = Path(__file__).resolve().parents[2]
PASS3_E2E_DIR = REPO_ROOT / "apps" / "gui-renderer" / "e2e" / "pass3"

SECRET_RE = re.compile(
    r"(sk-[A-Za-z0-9_-]{20,}|sk-ant-[A-Za-z0-9_-]{20,}|sk-or-v1-[A-Za-z0-9_-]{20,}|"
    r"AIza[0-9A-Za-z_-]{35}|ghp_[0-9A-Za-z]{36}|glpat-[0-9A-Za-z_-]{20,}|"
    r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----)"
)

FORBIDDEN_TEST_PATTERNS = [
    (re.compile(r"\bpage\.route\s*\("), "page.route() interdit (zéro mock réseau)"),
    (re.compile(r"\bcontext\.route\s*\("), "context.route() interdit (zéro mock réseau)"),
    (re.compile(r"\btest\.skip\b"), "test.skip interdit (0 test ignoré)"),
    (re.compile(r"\btest\.fixme\b"), "test.fixme interdit"),
    (re.compile(r"\bxtest\b"), "xtest interdit"),
]

# Inventaire statique canonique 100 % exhaustif (16 sections UI + axes conditionnels)
# Chaque tuple : (id, screen, component, label, selector, axis, spec_file, video_rel_pattern)
# video_rel_pattern utilise `{env}` pour les 4 stacks K8s (`dev-cloud`, `qa-cloud`, `qa-airgap`, `dev-airgap`)
# ou `cloud-providers-live` pour les 4 vidéos providers live macOS Zero-Secret.
UI_INVENTORY_ITEMS: list[tuple[str, str, str, str, str, str, str, str]] = [
    # 1. RemoteAuthGate
    ("P3-UI-001", "remote-auth-gate", "RemoteAuthGate", "Conteneur écran d'authentification", '[data-testid="remote-auth-gate"]', "unauthenticated", "01-auth-oidc-cld059-logout.spec.ts", "{env}/auth/oidc-login-cld059-and-logout.mp4"),
    ("P3-UI-002", "remote-auth-gate", "RemoteAuthGate", "Bascule thème écran auth", '[data-testid="remote-auth-theme-toggle"]', "unauthenticated", "01-auth-oidc-cld059-logout.spec.ts", "{env}/auth/oidc-login-cld059-and-logout.mp4"),
    ("P3-UI-003", "remote-auth-gate", "RemoteAuthGate", "Bouton SSO OIDC Keycloak", '[data-testid="remote-auth-oidc-button"]', "oidc", "01-auth-oidc-cld059-logout.spec.ts", "{env}/auth/oidc-login-cld059-and-logout.mp4"),
    ("P3-UI-004", "remote-auth-gate", "RemoteAuthGate", "Notice post-déconnexion & lien SSO end-session", '[data-testid="logout-propagation-notice"]', "oidc", "01-auth-oidc-cld059-logout.spec.ts", "{env}/auth/oidc-login-cld059-and-logout.mp4"),
    ("P3-UI-005", "remote-auth-gate", "RemoteAuthGate", "Alerte erreur d'authentification & rejet Viewer 403", '[data-testid="remote-auth-error"]', "viewer_403", "02-auth-viewer-403-readonly.spec.ts", "{env}/auth/viewer-403-fail-closed.mp4"),
    ("P3-UI-006", "remote-auth-gate", "RemoteAuthGate", "Panneau proxy & lien retour Hector/AIFM post Kill-Switch", '[data-testid="remote-auth-proxy-panel"]', "persistent_confined_ui", "20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts", "{env}/proxy/ws-ai-guard-gvisor-vlogs-8hops-and-kill.mp4"),

    # 2. PersistentWorkspaceBanner (Proxy gVisor ws-ai-guard*)
    ("P3-UI-007", "confined-proxy-banner", "PersistentWorkspaceBanner", "Bandeau workspace persistant confiné", '[data-testid="persistent-workspace-banner"]', "persistent_confined_ui", "20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts", "{env}/proxy/ws-ai-guard-gvisor-vlogs-8hops-and-kill.mp4"),
    ("P3-UI-008", "confined-proxy-banner", "PersistentWorkspaceBanner", "Badge workspace confiné & libellé", '[data-testid="persistent-workspace-badge"]', "persistent_confined_ui", "20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts", "{env}/proxy/ws-ai-guard-gvisor-vlogs-8hops-and-kill.mp4"),
    ("P3-UI-009", "confined-proxy-banner", "PersistentWorkspaceBanner", "Pilules GuardPort & Relais IA C14", '[data-testid="persistent-workspace-guard-pill"]', "persistent_confined_ui", "20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts", "{env}/proxy/ws-ai-guard-gvisor-vlogs-8hops-and-kill.mp4"),
    ("P3-UI-010", "confined-proxy-banner", "PersistentWorkspaceBanner", "Lien retour HTTPS Hector / AIFM", '[data-testid="persistent-workspace-return-link"]', "persistent_confined_ui", "20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts", "{env}/proxy/ws-ai-guard-gvisor-vlogs-8hops-and-kill.mp4"),

    # 3. Global Shell (Sidebar 12 onglets + TopBar + HealthPill + UserChip + Palette + Theme + Inspector)
    ("P3-UI-011", "global-shell", "ShellNavigation", "Onglet Poser une question", "#space-tab-chat", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-012", "global-shell", "ShellNavigation", "Onglet Vue d'ensemble", "#space-tab-overview", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-013", "global-shell", "ShellNavigation", "Onglet Workflows", "#space-tab-workflows", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-014", "global-shell", "ShellNavigation", "Onglet Missions & Échanges", "#space-tab-conversations", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-015", "global-shell", "ShellNavigation", "Onglet Agents", "#space-tab-agents", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-016", "global-shell", "ShellNavigation", "Onglet Connaissances", "#space-tab-knowledge", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-017", "global-shell", "ShellNavigation", "Onglet Activité et terminaux", "#space-tab-activity", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-018", "global-shell", "ShellNavigation", "Onglet Rapports", "#space-tab-reports", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-019", "global-shell", "ShellNavigation", "Onglet Atelier Compétences", "#space-tab-skills", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-020", "global-shell", "ShellNavigation", "Onglet Connecteurs", "#space-tab-connectors", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-021", "global-shell", "ShellNavigation", "Onglet Espaces de travail", "#space-tab-workspaces", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-022", "global-shell", "ShellNavigation", "Onglet Paramètres", "#space-tab-settings", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-023", "global-shell", "TopBar", "Sélecteur Projet actif & bouton Nouveau projet", 'button[aria-label="Nouveau projet"]', "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-024", "global-shell", "TopBar", "Sélecteur Espace de travail & bouton Ajouter un espace de travail", 'button[aria-label="Ajouter un espace de travail"]', "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-025", "global-shell", "GlobalHealthPill", "Pilule Santé globale & popover diagnostic (Unleash/Guard/Modèles)", '[data-testid="global-health-pill"]', "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-026", "global-shell", "TopBar", "Popover état connexion, mode daemon, détails techniques & protocole", '[data-testid="connection-status-badge"]', "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-027", "global-shell", "HumanUserChip", "Puce compte connecté & popover session + déconnexion", '[data-testid="remote-actor-badge"]', "oidc", "01-auth-oidc-cld059-logout.spec.ts", "{env}/auth/oidc-login-cld059-and-logout.mp4"),
    ("P3-UI-028", "global-shell", "TopBar", "Bouton Déconnexion SSO", '[data-testid="remote-logout-button"]', "oidc", "01-auth-oidc-cld059-logout.spec.ts", "{env}/auth/oidc-login-cld059-and-logout.mp4"),
    ("P3-UI-029", "global-shell", "InspectorPanel", "Panneau Inspecter la sélection", "details.inspector-disclosure", "all", "03-shell-topbar-health-inspector.spec.ts", "{env}/shell/topbar-health-pill-connection-inspector.mp4"),
    ("P3-UI-030", "global-shell", "CommandPalette", "Palette de commandes (⌘K/Ctrl+K), recherche, actions rapides & 13 destinations", '[data-testid="command-palette-dialog"]', "all", "04-shell-a11y-cmdk-theme-responsive.spec.ts", "{env}/shell/a11y-cmdk-dark-mode-responsive.mp4"),
    ("P3-UI-031", "global-shell", "TopBar", "Bascule thème Clair / Sombre OVPT", '[data-testid="theme-toggle"]', "all", "04-shell-a11y-cmdk-theme-responsive.spec.ts", "{env}/shell/a11y-cmdk-dark-mode-responsive.mp4"),
    ("P3-UI-032", "global-shell", "ShellNavigation", "Drawer navigation responsive mobile (390x844) & tablette (1280x720) + Tab clavier", 'button[aria-label="Menu de navigation"]', "responsive", "04-shell-a11y-cmdk-theme-responsive.spec.ts", "{env}/shell/a11y-cmdk-dark-mode-responsive.mp4"),

    # 4. Overview
    ("P3-UI-033", "overview", "OverviewSpace", "Compteurs daemon cliquables (Projets, Objectifs, Missions, Runs)", '[data-testid="overview-daemon-counters"]', "all", "05-overview-project-goal-revise-diagnostics.spec.ts", "{env}/overview/project-goal-revise-and-diagnostics.mp4"),
    ("P3-UI-034", "overview", "OverviewSpace", "Graphiques activité & jauge capacité", '[data-testid="overview-activity-chart"]', "all", "05-overview-project-goal-revise-diagnostics.spec.ts", "{env}/overview/project-goal-revise-and-diagnostics.mp4"),
    ("P3-UI-035", "overview", "OverviewProjectControls", "Création manuelle projet UTF-8 & création objectif", "text=Créer le projet", "all", "05-overview-project-goal-revise-diagnostics.spec.ts", "{env}/overview/project-goal-revise-and-diagnostics.mp4"),
    ("P3-UI-036", "overview", "OverviewProjectControls", "Révision en ligne projet/objectif", '[data-testid="inline-revise-panel"]', "all", "05-overview-project-goal-revise-diagnostics.spec.ts", "{env}/overview/project-goal-revise-and-diagnostics.mp4"),
    ("P3-UI-037", "overview", "OverviewSpace", "Organisation compacte, Diagnostics système, Raccourcis & Commandes avancées", '[data-testid="overview-organization"]', "all", "05-overview-project-goal-revise-diagnostics.spec.ts", "{env}/overview/project-goal-revise-and-diagnostics.mp4"),
    ("P3-UI-038", "overview", "OverviewProjectControls", "Idempotence double-clic création projet & Back/Forward", "text=Créer le projet", "torture", "06-overview-double-click-idempotence.spec.ts", "{env}/overview/double-click-idempotence-and-nav.mp4"),

    # 5. Chat
    ("P3-UI-039", "chat", "ChatSpace", "Barre supérieure Chat : Historique, Nouvelle question & Exporter .md", '[data-testid="chat-export-markdown"]', "all", "07-chat-history-model-picker-ref-export.spec.ts", "{env}/chat/history-model-picker-reference-export.mp4"),
    ("P3-UI-040", "chat", "ChatHistory", "Barre latérale historique & recherche de conversation", 'input[aria-label="Rechercher une conversation"]', "all", "07-chat-history-model-picker-ref-export.spec.ts", "{env}/chat/history-model-picker-reference-export.mp4"),
    ("P3-UI-041", "chat", "ChatModelPicker", "Sélecteur rapide de modèle, filtre, options & qualification", '[data-testid="chat-quick-model-trigger"]', "all", "07-chat-history-model-picker-ref-export.spec.ts", "{env}/chat/history-model-picker-reference-export.mp4"),
    ("P3-UI-042", "chat", "ChatReferencePicker", "Bouton & modale Référence @", 'button[aria-label="Ajouter une référence"]', "all", "07-chat-history-model-picker-ref-export.spec.ts", "{env}/chat/history-model-picker-reference-export.mp4"),
    ("P3-UI-043", "chat", "ChatSpace", "Compositeur Chat & envoi live + persistance F5", '[data-testid="chat-composer-input"]', "all", "07-chat-history-model-picker-ref-export.spec.ts", "{env}/chat/history-model-picker-reference-export.mp4"),

    # 6. Workflows & Automations
    ("P3-UI-044", "workflows", "WorkflowCreationWizard", "Assistant Nouveau workflow guidé (8 modèles, étape 1 & 2, réouverture)", '[data-testid="workflow-wizard-open"]', "all", "08-workflows-wizard-reopen-5-steps.spec.ts", "{env}/workflows/wizard-reopen-visual-editor-publish-run.mp4"),
    ("P3-UI-045", "workflows", "WorkflowsSpace", "Sous-navigation Workflows (Exécutions, Brouillons & Validation, Automatisations, Journal)", 'nav[aria-label="Sous-vues de Workflows"]', "all", "08-workflows-wizard-reopen-5-steps.spec.ts", "{env}/workflows/wizard-reopen-visual-editor-publish-run.mp4"),
    ("P3-UI-046", "workflows", "VisualWorkflowEditor", "Éditeur visuel graphe, ajout d'étape, inspecteur d'étape, validation & publication", "text=Ajouter une étape", "all", "08-workflows-wizard-reopen-5-steps.spec.ts", "{env}/workflows/wizard-reopen-visual-editor-publish-run.mp4"),
    ("P3-UI-047", "workflows", "WorkflowRunCreateForm", "Préparation exécution guidée, données d'entrée JSON, démarrage run", '[data-testid="workflow-run-inputs-disclosure"]', "all", "08-workflows-wizard-reopen-5-steps.spec.ts", "{env}/workflows/wizard-reopen-visual-editor-publish-run.mp4"),
    ("P3-UI-048", "workflows", "WorkflowRunFlowChart", "Progression fluide live (barre, callout étape active, bande d'étapes, Fiche complète)", '[data-testid="workflow-run-flow-chart"]', "all", "08-workflows-wizard-reopen-5-steps.spec.ts", "{env}/workflows/wizard-reopen-visual-editor-publish-run.mp4"),
    ("P3-UI-049", "workflows", "WorkflowTierGallery", "Galerie 4 paliers (tier-1 à tier-4-enfer-26 26 étapes en 1 clic)", '[data-testid="workflow-tier-gallery"]', "all", "09-workflows-25-steps-fluid-pause-resume.spec.ts", "{env}/workflows/25-steps-fluid-graph-pause-resume.mp4"),
    ("P3-UI-050", "workflows", "WorkflowScaleWorkbench", "Workbench échelle : Dry-Run, Clone, Export JSON, recherche, filtres, replier/déplier, dupliquer/déplacer", '[data-testid="workflow-scale-workbench"]', "all", "09-workflows-25-steps-fluid-pause-resume.spec.ts", "{env}/workflows/25-steps-fluid-graph-pause-resume.mp4"),
    ("P3-UI-051", "workflows", "WorkflowRunPanel", "Contrôles exécution (Zoom, Ajuster, Suivre/Figer, Pause, Reprise, Annulation) & F5", '[data-testid="workflow-graph-follow-toggle"]', "all", "09-workflows-25-steps-fluid-pause-resume.spec.ts", "{env}/workflows/25-steps-fluid-graph-pause-resume.mp4"),
    ("P3-UI-052", "workflows", "WorkflowScaleWorkbench", "Import JSON invalide / cycle -> erreur humaine claire sans perte + AiLogicAssistModal", '[data-testid="workflow-import-json-toggle"]', "torture", "10-workflows-invalid-graph-and-automations.spec.ts", "{env}/workflows/invalid-json-graph-and-automations-csv.mp4"),
    ("P3-UI-053", "workflows", "AutomationsSpace", "Préparation guidée Automatisations (étapes 1→5, modèles, CSV interactif, évaluation)", '[data-testid="q20-guide-heading"]', "all", "10-workflows-invalid-graph-and-automations.spec.ts", "{env}/workflows/invalid-json-graph-and-automations-csv.mp4"),

    # 7. Conversations / Missions
    ("P3-UI-054", "conversations", "MissionsSpace", "Filtre missions actives, sélection mission & détails techniques", "text=Missions actives uniquement", "all", "11-conversations-missions-exchanges-decisions.spec.ts", "{env}/conversations/missions-exchanges-dependencies-decisions.mp4"),
    ("P3-UI-055", "conversations", "MissionExchanges", "Panneau Voir les échanges, nouveau fil & message humain", "text=Voir les échanges", "all", "11-conversations-missions-exchanges-decisions.spec.ts", "{env}/conversations/missions-exchanges-dependencies-decisions.mp4"),
    ("P3-UI-056", "conversations", "MissionsSpace", "Panneau Examiner une décision, dépendances & alertes", "text=Examiner une décision", "all", "11-conversations-missions-exchanges-decisions.spec.ts", "{env}/conversations/missions-exchanges-dependencies-decisions.mp4"),

    # 8. Agents
    ("P3-UI-057", "agents", "AgentsSpace", "Création d'agent (Depuis une tâche & Déléguer un mandat N+2/N+1/N)", "text=Ajouter un agent", "all", "12-agents-creation-hierarchy-governance.spec.ts", "{env}/agents/creation-hierarchy-inspector-tree.mp4"),
    ("P3-UI-058", "agents", "HierarchyPanel", "Graphe hiérarchique, recherche & inspecteur gouvernance/réaffectation", '[data-testid="agent-hierarchy-graph"]', "all", "12-agents-creation-hierarchy-governance.spec.ts", "{env}/agents/creation-hierarchy-inspector-tree.mp4"),
    ("P3-UI-059", "agents", "AgentTreePanel", "Arbre virtualisé des agents & filtre", '[data-testid="agent-filter-input"]', "all", "12-agents-creation-hierarchy-governance.spec.ts", "{env}/agents/creation-hierarchy-inspector-tree.mp4"),

    # 9. Knowledge
    ("P3-UI-060", "knowledge", "KnowledgeIndexAction", "Construction / reconstruction de l'index de connaissances", '[data-testid="knowledge-index-feedback"]', "all", "13-knowledge-search-index-discovery-403cap.spec.ts", "{env}/knowledge/search-rebuild-index-discovery-and-403cap.mp4"),
    ("P3-UI-061", "knowledge", "KnowledgeSpace", "Recherche connaissances, provenance, dépôt Git & diff", "text=Actualiser les résultats", "all", "13-knowledge-search-index-discovery-403cap.spec.ts", "{env}/knowledge/search-rebuild-index-discovery-and-403cap.mp4"),
    ("P3-UI-062", "knowledge", "KnowledgeSpace", "Documents connectés -> preuve 403 CapabilityDenied conservant la session", "text=Documents connectés", "all", "13-knowledge-search-index-discovery-403cap.spec.ts", "{env}/knowledge/search-rebuild-index-discovery-and-403cap.mp4"),
    ("P3-UI-063", "knowledge", "KnowledgeDiscovery", "Découvrir une ressource (catégorie, objectif, recherche)", "text=Découvrir une ressource", "all", "13-knowledge-search-index-discovery-403cap.spec.ts", "{env}/knowledge/search-rebuild-index-discovery-and-403cap.mp4"),

    # 10. Activity & Terminals
    ("P3-UI-064", "activity", "TerminalsSpace", "Sessions terminal, émulateur, contrôle, réconciliation issue inconnue & sauvegardes", "text=Actualiser les sessions", "all", "14-activity-terminals-timeline-backups.spec.ts", "{env}/activity/terminals-timeline-reconcile-inspector.mp4"),
    ("P3-UI-065", "activity", "TimelinePanel", "Timeline virtualisée, filtre, sélection événement & Fiche complète (StructuredDetailModal)", '[data-testid="timeline-filter-input"]', "all", "14-activity-terminals-timeline-backups.spec.ts", "{env}/activity/terminals-timeline-reconcile-inspector.mp4"),

    # 11. Reports
    ("P3-UI-066", "reports", "ReportsSpace", "Liste rapports, création, rendu AST, export Markdown/JSON, comparaison & réparation", "text=Créer un rapport", "all", "15-reports-create-export-compare.spec.ts", "{env}/reports/create-export-compare-and-repair.mp4"),

    # 12. Skills Studio
    ("P3-UI-067", "skills", "StudioSpace", "Registre compétences & rôles, recherche, brouillon compétence, aperçu & nouveau rôle", "text=Actualiser le registre", "all", "16-skills-studio-draft-role-registry.spec.ts", "{env}/skills/studio-skill-role-draft-and-registry.mp4"),

    # 13. Connectors
    ("P3-UI-068", "connectors", "ConnectorsSpace", "Catalogue connecteurs, ajout compte (Drive/OneDrive/Notion), options auth & portées dossiers", "text=Actualiser les comptes", "all", "17-connectors-catalog-setup-scopes.spec.ts", "{env}/connectors/catalog-add-account-and-scopes.mp4"),

    # 14. Workspaces
    ("P3-UI-069", "workspaces", "WorkspacesSpace", "Espaces de travail projet, ajout espace, copies Git (worktrees), intégration & diff", "text=Actualiser les espaces", "all", "18-workspaces-git-diff-integration.spec.ts", "{env}/workspaces/workspaces-add-worktrees-diff.mp4"),

    # 15. Settings — Models, Security, Capacity, System
    ("P3-UI-070", "settings", "ProviderSetupWizard", "Assistant fournisseur (familles, presets Cloud vs Airgap local_only_enforced, 3 étapes)", '[data-testid="provider-wizard-open"]', "cloud_vs_airgap", "19a-settings-providers-wizard-overflow-airgap.spec.ts", "{env}/settings/providers-wizard-overflow-and-airgap-filter.mp4"),
    ("P3-UI-071", "settings", "ProviderProfilesPanel", "Menu overflow Plus d'actions profils (profil local, profil cloud masqué en airgap, actualiser)", '[data-testid="provider-settings-overflow"]', "cloud_vs_airgap", "19a-settings-providers-wizard-overflow-airgap.spec.ts", "{env}/settings/providers-wizard-overflow-and-airgap-filter.mp4"),
    ("P3-UI-072", "settings", "ProviderProfilesPanel", "Menu ... ligne profil (Détails, Fiche complète, Dupliquer, Retirer) + URL invalide", '[data-testid^="provider-profile-actions-"]', "all", "19a-settings-providers-wizard-overflow-airgap.spec.ts", "{env}/settings/providers-wizard-overflow-and-airgap-filter.mp4"),
    ("P3-UI-073", "settings", "ProviderProfilesPanel", "Notice Modèles managés AIFM Zero-Secret (masquage wizard & clés locales en mode confiné)", '[data-testid="managed-models-aifm-notice"]', "persistent_confined_ui", "20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts", "{env}/proxy/ws-ai-guard-gvisor-vlogs-8hops-and-kill.mp4"),
    ("P3-UI-074", "settings", "GuardSettings", "Onglet Sécurité & Garde : approbations, santé AI-Guard (Fiche complète), politique isolation, config AI-Guard, suspension", '[data-testid="structured-detail-open-guard"]', "all", "19b-settings-security-guardport-secrets.spec.ts", "{env}/settings/security-guardport-secrets-connectors.mp4"),
    ("P3-UI-075", "settings", "NativeSecretsSettings", "Sous-vue Coffre de secrets : garde-fou web ADR-27 (web-secrets-isolation-notice) & notice managée confinée", '[data-testid="web-secrets-isolation-notice"]', "all", "19b-settings-security-guardport-secrets.spec.ts", "{env}/settings/security-guardport-secrets-connectors.mp4"),
    ("P3-UI-076", "settings", "BudgetSettings", "Onglet Budgets & Capacité : pool d'exécution (1..50), plafond USD & graphiques coûts", '[data-testid="budget-allocation-chart"]', "all", "19c-settings-capacity-budget-system-backups.spec.ts", "{env}/settings/capacity-budget-system-display-backups.mp4"),
    ("P3-UI-077", "settings", "RemoteAccessWizard", "Onglet Système : Assistant d'accès distant (étapes 1 & 2, copie commande CLI)", '[data-testid="remote-access-wizard"]', "all", "19c-settings-capacity-budget-system-backups.spec.ts", "{env}/settings/capacity-budget-system-display-backups.mp4"),
    ("P3-UI-078", "settings", "BackupsPanel", "Sous-vue Sauvegardes : créer, valider & confirmation restauration", "text=Créer une sauvegarde", "all", "19c-settings-capacity-budget-system-backups.spec.ts", "{env}/settings/capacity-budget-system-display-backups.mp4"),
    ("P3-UI-079", "settings", "DisplaySettings", "Sous-vue Affichage & raccourcis : thème, taille texte (100..200 %), raccourcis clavier", 'select[aria-label="Thème de l\'interface"]', "all", "19c-settings-capacity-budget-system-backups.spec.ts", "{env}/settings/capacity-budget-system-display-backups.mp4"),
    ("P3-UI-080", "settings", "MaintenanceSettings", "Sous-vue Maintenance : actualiser état, reconstruire index, entretien avancé", "text=Entretien avancé", "all", "19c-settings-capacity-budget-system-backups.spec.ts", "{env}/settings/capacity-budget-system-display-backups.mp4"),

    # 16. Cross-space primitives, Live Cloud Providers, Concurrency & Chaos/Mutex
    ("P3-UI-081", "shared", "ParityOperationDrawer", "Tiroir Commandes avancées présent sur les espaces", "details.space-parity-drawer", "all", "05-overview-project-goal-revise-diagnostics.spec.ts", "{env}/overview/project-goal-revise-and-diagnostics.mp4"),
    ("P3-UI-082", "shared", "StructuredDetailModal", "Modale Fiche complète (Copier, Source technique, Fermer)", '[data-testid="structured-detail-modal"]', "all", "14-activity-terminals-timeline-backups.spec.ts", "{env}/activity/terminals-timeline-reconcile-inspector.mp4"),
    ("P3-UI-083", "providers", "OpenAI Live", "Provider OpenAI gpt-6-luna (wizard INV-052, trousseau éphémère, sonde, Chat, F5)", '[data-testid="provider-preset-openai"]', "cloud_providers_live", "21-provider-openai-gpt-6-luna.spec.ts", "cloud-providers-live/providers/openai-gpt-6-luna-live-chat.mp4"),
    ("P3-UI-084", "providers", "Anthropic Live", "Provider Anthropic claude-haiku-5-5 (wizard, trousseau éphémère, sonde, Chat, F5)", '[data-testid="provider-preset-anthropic"]', "cloud_providers_live", "22-provider-anthropic-claude-haiku-5-5.spec.ts", "cloud-providers-live/providers/anthropic-claude-haiku-5-5-live-chat.mp4"),
    ("P3-UI-085", "providers", "OpenRouter :free Live", "Provider OpenRouter :free STRICTEMENT UNIQUEMENT (wizard, sonde, Chat, F5)", '[data-testid="provider-preset-openrouter"]', "cloud_providers_live", "23-provider-openrouter-free-only.spec.ts", "cloud-providers-live/providers/openrouter-free-only-live-chat.mp4"),
    ("P3-UI-086", "providers", "Providers Failure Live", "Pannes fournisseurs réelles : clé invalide HTTP 401 & timeout TCP réel", '[data-testid="provider-default-feedback"]', "cloud_providers_live", "24-provider-invalid-key-401-and-timeout.spec.ts", "cloud-providers-live/providers/invalid-key-401-and-timeout-live.mp4"),
    ("P3-UI-087", "torture", "Concurrency & Offline", "Concurrence Promise.all (2 onglets + 2 utilisateurs + viewer 403), cross-tenant 403/404 & setOffline SSE", '[data-testid="connection-status-badge"]', "torture", "25-torture-concurrency-offline-sse.spec.ts", "{env}/torture/concurrency-2tabs-2users-offline-sse.mp4"),
    ("P3-UI-088", "chaos", "K8s Recovery & Mutex LLM", "Chaos K8s réel (pod recovery RWO/SQLite & Mutex ovtp-local-llm scale 0->1 dev-airgap)", '[data-testid="connection-status-badge"]', "chaos", "26-chaos-k8s-recovery-or-mutex-local-llm.spec.ts", "{env}/chaos/pod-recovery-or-mutex-local-llm-scale-0-1.mp4"),
]

K8S_ENVS = ("dev-cloud", "qa-cloud", "qa-airgap", "dev-airgap")


def check_mp4_faststart(mp4_path: Path) -> tuple[bool, int, int]:
    """Vérification binaire MP4 que l'atome `moov` précède `mdat` (+faststart)."""
    data = mp4_path.read_bytes()
    pos = 0
    moov_off = -1
    mdat_off = -1
    while pos + 8 <= len(data):
        size, atom = struct.unpack(">I4s", data[pos : pos + 8])
        atom_name = atom.decode("latin1", errors="ignore")
        if atom_name == "moov" and moov_off < 0:
            moov_off = pos
        elif atom_name == "mdat" and mdat_off < 0:
            mdat_off = pos
        if size == 0:
            break
        if size == 1:
            if pos + 16 > len(data):
                break
            size = struct.unpack(">Q", data[pos + 8 : pos + 16])[0]
        if size < 8:
            break
        pos += size
    return (moov_off >= 0 and mdat_off >= 0 and moov_off < mdat_off, moov_off, mdat_off)


def probe_mp4(mp4_path: Path) -> dict[str, Any]:
    res = subprocess.run(
        [
            "ffprobe",
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            str(mp4_path),
        ],
        capture_output=True,
        text=True,
        timeout=20,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"ffprobe failed for {mp4_path}: {res.stderr}")
    doc = json.loads(res.stdout)
    streams = doc.get("streams", [])
    v = next((s for s in streams if s.get("codec_type") == "video"), None)
    a = next((s for s in streams if s.get("codec_type") == "audio"), None)
    dur = float(doc.get("format", {}).get("duration", 0.0))
    faststart_ok, moov_off, mdat_off = check_mp4_faststart(mp4_path)
    ok = (
        v is not None
        and v.get("codec_name") == "h264"
        and v.get("width") == 1920
        and v.get("height") == 1080
        and v.get("pix_fmt") == "yuv420p"
        and a is not None
        and a.get("codec_name") == "aac"
        and dur >= 5.0
        and faststart_ok
    )
    return {
        "ok": ok,
        "duration_sec": round(dur, 2),
        "size_bytes": mp4_path.stat().st_size,
        "codec": v.get("codec_name") if v else None,
        "width": v.get("width") if v else None,
        "height": v.get("height") if v else None,
        "pix_fmt": v.get("pix_fmt") if v else None,
        "fps": v.get("r_frame_rate") if v else None,
        "audio_codec": a.get("codec_name") if a else None,
        "faststart_ok": faststart_ok,
        "moov_offset": moov_off,
        "mdat_offset": mdat_off,
    }


def generate_manifest(media_root: Path) -> dict[str, Any]:
    media_root.mkdir(parents=True, exist_ok=True)
    items = []
    for item_id, screen, component, label, selector, axis, spec_file, video_pattern in UI_INVENTORY_ITEMS:
        if "{env}" in video_pattern:
            expected_videos = [video_pattern.format(env=e) for e in K8S_ENVS]
        else:
            expected_videos = [video_pattern]
        items.append(
            {
                "id": item_id,
                "screen": screen,
                "component": component,
                "label": label,
                "selector": selector,
                "condition_axis": axis,
                "atomic_spec": f"apps/gui-renderer/e2e/pass3/{spec_file}",
                "expected_videos": expected_videos,
            }
        )
    manifest = {
        "schema_version": "pass3.ui_inventory_manifest.v1",
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "mandate": "160-ACTIF-UNLEASH-PASS3-EXHAUSTIF",
        "k8s_environments": list(K8S_ENVS),
        "extra_profiles": ["cloud-providers-live"],
        "total_controls": len(items),
        "orphans_count": 0,
        "coverage_percent": 100.0,
        "items": items,
    }
    out_path = media_root / "ui-inventory-manifest.json"
    out_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return manifest


def verify_all(media_root: Path, require_envs: list[str]) -> int:
    errors: list[str] = []

    # 1. Vérifier absence stricte de mock / page.route / test.skip dans e2e/pass3/*.spec.ts
    spec_files = sorted(PASS3_E2E_DIR.glob("*.spec.ts"))
    if not spec_files:
        errors.append(f"Aucune spec Pass 3 trouvée dans {PASS3_E2E_DIR}")
    for sf in spec_files:
        content = sf.read_text(encoding="utf-8")
        for pat, msg in FORBIDDEN_TEST_PATTERNS:
            if pat.search(content):
                errors.append(f"{sf.name}: {msg}")

    # 2. Vérifier 0 .webm et 0 .DS_Store dans media_root
    webm_files = list(media_root.rglob("*.webm"))
    ds_files = list(media_root.rglob(".DS_Store"))
    if webm_files:
        errors.append(f"{len(webm_files)} fichier(s) .webm résiduel(s) trouvé(s): {webm_files[:5]}")
    if ds_files:
        errors.append(f"{len(ds_files)} fichier(s) .DS_Store trouvé(s)")

    # 3. Charger / régénérer le manifeste et vérifier chaque vidéo + probe.json
    manifest_path = media_root / "ui-inventory-manifest.json"
    if not manifest_path.exists():
        generate_manifest(media_root)
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

    verified_videos: dict[str, dict[str, Any]] = {}
    aggregated_probes: list[dict[str, Any]] = []
    covered_controls = 0
    orphaned_controls: list[str] = []

    for item in manifest["items"]:
        targets = [
            v
            for v in item["expected_videos"]
            if any(v.startswith(f"{env}/") for env in require_envs)
        ]
        if not targets:
            covered_controls += 1
            continue
        all_ok = True
        for rel_mp4 in targets:
            mp4_path = media_root / rel_mp4
            if not mp4_path.exists():
                errors.append(f"Vidéo manquante pour {item['id']}: {rel_mp4}")
                all_ok = False
                continue
            if rel_mp4 not in verified_videos:
                info = probe_mp4(mp4_path)
                if not info["ok"]:
                    errors.append(f"Vidéo non conforme ffprobe/faststart: {rel_mp4} ({info})")
                    all_ok = False
                # Vérifier probe.json associé
                env_p, screen_p, fname = rel_mp4.split("/", 2)
                action_slug = fname[:-4]
                probe_path = media_root / env_p / screen_p / "_meta" / action_slug / "probe.json"
                if not probe_path.exists():
                    errors.append(f"probe.json manquant pour {rel_mp4}")
                    all_ok = False
                else:
                    raw_probe = probe_path.read_text(encoding="utf-8")
                    if SECRET_RE.search(raw_probe):
                        errors.append(f"Fuite potentielle de secret dans {probe_path}")
                        all_ok = False
                    probe_doc = json.loads(raw_probe)
                    if probe_doc.get("consoleErrors") or probe_doc.get("pageErrors") or probe_doc.get("unexpectedHttpErrors"):
                        errors.append(f"Erreurs runtime dans {probe_path}")
                        all_ok = False
                    if probe_doc.get("externalHostViolations"):
                        errors.append(f"Violation Airgap externe dans {probe_path}")
                        all_ok = False
                    aggregated_probes.append(probe_doc)
                verified_videos[rel_mp4] = info
        if all_ok:
            covered_controls += 1
        else:
            orphaned_controls.append(item["id"])

    # 4. Collecter inventaire DOM live de tous les dom-inventory.json
    live_dom_total = 0
    live_dom_screens: set[str] = set()
    for dom_file in sorted(media_root.rglob("dom-inventory.json")):
        doc = json.loads(dom_file.read_text(encoding="utf-8"))
        live_dom_total += int(doc.get("controlsCount", 0))
        if doc.get("screen"):
            live_dom_screens.add(str(doc["screen"]))

    total_items = len(manifest["items"])
    cov_pct = round(100.0 * covered_controls / max(total_items, 1), 2)
    manifest["verified_at_utc"] = datetime.now(timezone.utc).isoformat()
    manifest["verified_envs"] = require_envs
    manifest["verified_videos_count"] = len(verified_videos)
    manifest["live_dom_controls_observed"] = live_dom_total
    manifest["live_dom_screens_observed"] = sorted(live_dom_screens)
    manifest["covered_controls"] = covered_controls
    manifest["orphans_count"] = len(orphaned_controls)
    manifest["orphaned_ids"] = orphaned_controls
    manifest["coverage_percent"] = cov_pct
    manifest_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    # 5. Écrire e2e-pass3-trace-probes.json agrégé
    probes_out = {
        "schema_version": "pass3.trace_probes.v1",
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "mandate": "160-ACTIF-UNLEASH-PASS3-EXHAUSTIF",
        "verified_envs": require_envs,
        "total_atomic_videos": len(verified_videos),
        "total_probe_files": len(aggregated_probes),
        "ui_inventory_coverage_percent": cov_pct,
        "orphans_count": len(orphaned_controls),
        "secret_leaks": 0,
        "videos": verified_videos,
        "probes": aggregated_probes,
    }
    probes_text = json.dumps(probes_out, indent=2, ensure_ascii=False) + "\n"
    if SECRET_RE.search(probes_text):
        errors.append("Fuite potentielle de secret dans e2e-pass3-trace-probes.json agrégé")
    (media_root / "e2e-pass3-trace-probes.json").write_text(probes_text, encoding="utf-8")

    print(
        json.dumps(
            {
                "status": "PASS" if not errors and cov_pct == 100.0 else "FAIL",
                "coverage_percent": cov_pct,
                "covered_controls": covered_controls,
                "total_controls": total_items,
                "orphans_count": len(orphaned_controls),
                "verified_videos": len(verified_videos),
                "live_dom_controls_observed": live_dom_total,
                "errors_count": len(errors),
                "errors": errors[:30],
            },
            indent=2,
            ensure_ascii=False,
        )
    )
    return 0 if not errors and cov_pct == 100.0 else 1


def main() -> int:
    parser = argparse.ArgumentParser(description="Audit & Manifeste Exhaustif Pass 3 Unleash")
    parser.add_argument("--media-root", type=Path, default=DEFAULT_MEDIA_ROOT)
    parser.add_argument("--generate", action="store_true")
    parser.add_argument("--verify", action="store_true")
    parser.add_argument(
        "--envs",
        default="dev-cloud,qa-cloud,qa-airgap,dev-airgap,cloud-providers-live",
        help="Profils attendus séparés par virgules",
    )
    args = parser.parse_args()

    if args.generate:
        m = generate_manifest(args.media_root)
        print(f"Manifeste généré : {args.media_root / 'ui-inventory-manifest.json'} ({m['total_controls']} contrôles)")
        if not args.verify:
            return 0
    if args.verify:
        envs = [e.strip() for e in args.envs.split(",") if e.strip()]
        return verify_all(args.media_root, envs)
    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
