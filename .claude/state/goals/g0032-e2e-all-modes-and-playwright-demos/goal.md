# g0032-e2e-all-modes-and-playwright-demos — E2E Exhaustif (TOUS Modes de Déploiement + TOUTES Promesses Clientes Web) & Vidéos Playwright

- Statut : done
- Demandé : 2026-12-11T02:02:08Z par l'utilisateur ; outil : Antigravity
- Branche : goal/g0032-e2e-all-modes-and-playwright-demos ; base : dev@da8571e3
- Worktree isolé : `.claude/worktrees/g0032-e2e-all-modes-and-playwright-demos`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Mission A — Matrice E2E automatisée des 10 conditions de déploiement** :
   - Créer `tools/e2e/run_deployments_matrix.py` (SPDX Apache-2.0, zéro secret journalisé) et générer `/Volumes/Home/MacStudioData/demo/unleash/deployments-matrix.md` après exécution réelle des 10 conditions : local natif (`none`, `password` Argon2id, `one_time_code` `0600`, `oidc` Keycloak TLS), Docker Compose multi-instances (`:17432`, `:17434`, `:17435`), SQLite (`JournalLock` + persistance SIGTERM), frontière MySQL ADR-21, bus NATS ADR-26 (SSE `Last-Event-ID`/`ResyncRequired` + `worker_missions_v2_batch` + sonde AIFM), K8s DEV & QA (`verify-k8s-keycloak.py`, `verify_k8s_unleash.py`, `verify_quick_test_pack.py`), et modes d'intégration (Autonome, AI-Guard `GuardPort v1.1` live + santé `ai-guard-live`, AIFM / `Hector Local Pro`).
2. **Mission B — Suite Playwright démos rejouable & 11+ vidéos (`/Volumes/Home/MacStudioData/demo/unleash/`)** :
   - Configurer `apps/gui-renderer/playwright.demos.config.ts` (`1440×900`, `slowMo` lisible `550ms`, `demoHelper.ts` avec halo de clic, pauses `humanPause`, `captureStep`, `summary.md`, validation WebM), `test:demos` dans `apps/gui-renderer/package.json` et lanceur `tools/e2e/run_demo_suite.py` (clés `OPENAI_API_KEY` & `ANTHROPIC_API_KEY` chargées en RAM uniquement depuis `/Volumes/personal_folder/ai-guard/.env`, seed réaliste, contrôle pré-tournage OpenAI `gpt-4o-mini` + Anthropic Haiku, scan Zero-Leak automatique).
   - Produire les 11 vidéos (`01-chat-workspace-real-llm` à `11-knowledge-studio-et-connecteurs`), inspecter visuellement les captures `steps/*.png`, corriger tout défaut UX/layout/seed détecté, assembler `INDEX.md`.
3. **Clôture & Gates** :
   - Vérifier les 11 vidéos (> 50 KiB, lisibles `ffmpeg-mac`), zéro fuite (`INV-052`), gates Rust/Frontend/SPDX/Dossier (`0 errors`)/tools unittest, intégrer `--no-ff` sur `dev` et pousser `origin/dev`.

## Rattachement

Jalon : Qualification E2E Multi-Modes & Démos Web Client — Features : F001–F019 — Invariants : INV-032, INV-046, INV-052.

## Critères de terminé

- [x] Phase 1 : Préflight, binaires natifs `HEAD` & frontend `dist` à jour, vérification appels LLM réels OpenAI & Anthropic via `unleashd`.
- [x] Phase 2 (Mission A) : `tools/e2e/run_deployments_matrix.py` vert sur 10/10 conditions et `/Volumes/Home/MacStudioData/demo/unleash/deployments-matrix.md` généré.
- [x] Phase 3 (Mission B) : `playwright.demos.config.ts`, `demoHelper.ts`, `run_demo_suite.py`, `11/11` vidéos tournées et inspectées visuellement (anti-vide-mort + zéro fuite), `INDEX.md` généré.
- [x] Phase 4 (Clôture) : Audit Zero-Leak 0 alerte, `ffmpeg-mac -i` + >50 KiB sur 11/11 vidéos, gates Cargo/Frontend/SPDX/`validate.py`/`unittest` vertes, intégration `--no-ff` sur `dev`, `origin/dev` poussé, stacks voisines intactes.

## Hors périmètre

- Modification des autres realms `ovtp-ops`, volumes `ovtp_ops_pg_data`, ou stacks `aifm`/`hector`/`ai-guard`.
- Exposition de clé API/mot de passe/cookie, push sur `main`, force-push, modèles payants lourds (Opus/Sonnet/Pro).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Phase 1 | Préflight worktree, compilation binaires/frontend & vérif LLM réels | `.claude/state/goals/g0032-*/**`, `HANDOFF.md` | — | `implementer` | `standard` | `cargo build --bins`, `pnpm build`, sondes chat OpenAI & Anthropic | done |
| Phase 2 | Mission A : script + matrice E2E 10 conditions de déploiement | `tools/e2e/run_deployments_matrix.py`, `/Volumes/Home/MacStudioData/demo/unleash/deployments-matrix.md` | Phase 1 | `implementer` | `strong` | Exécution réelle 10/10 conditions & rapport | done |
| Phase 3 | Mission B : suite Playwright démos 11 vidéos + critique visuelle + correctifs UI | `apps/gui-renderer/**`, `tools/e2e/run_demo_suite.py`, `/Volumes/Home/MacStudioData/demo/unleash/**` | Phase 1 | `implementer` | `strong` | 11/11 vidéos > 50 KiB, inspection PNG, rejeu 1 commande | done |
| Phase 4 | Clôture : Zero-Leak, gates complets, dossier, intégration `--no-ff` `dev` & push | `HANDOFF.md`, `.claude/state/**` | Phase 2, Phase 3 | `integrator` | `standard` | `validate.py`, `check-spdx`, `test`, `lint`, `dev` poussé | done |

### Actions de clôture ouvertes

Aucune — toutes les preuves et intégrations de `g0032` sont soldées.

## Résultat

Mission A (`tools/e2e/run_deployments_matrix.py`, **10/10 PASS** dans `/Volumes/Home/MacStudioData/demo/unleash/deployments-matrix.md`), Mission B (`tools/e2e/run_demo_suite.py` + `playwright.demos.config.ts` + `11/11` parcours Playwright `demo.webm` `2154–10542 KiB` valides VP9 `1440×900`, `58` captures `steps/*.png` inspectées, `INDEX.md`, Zero-Leak **0 alerte**), correctifs réels découverts en E2E (`crates/unleash-daemon/src/backup_service.rs` + test de régression `t_m1_request_backup_ipc` 10/10, `DiffAndReportPanel.tsx` ShadowRoot/Constructable Stylesheet sous `STRICT_CSP`, `ModelCostComparisonChart.tsx`, `BackupsPanel.tsx`, `AiLogicAssistModal.tsx`, `ChatModelPicker.tsx` `pinnedWaitingScope`, `WorkflowCreationWizard.tsx` `workflowDraftPlaceholder`, `WorkflowDraftsSection.tsx` sync `workflowId`/`expectedPrevVersion`, `WorkflowRunPanel.tsx` `offersStart` automation, `WorkflowRunFlowChart.tsx`, `WorkflowGraph.tsx`, `ProviderProfilesPanel.tsx` + `ProviderFleetChart.tsx`, `AgentsSpace.tsx` mémoïsation + priorité mission active, `AgentDelegationForm.tsx` stabilité `missionId` + déduction ancêtre `N+2` `owner_agent_id`, `shared.tsx`, `ui2026.css`) et gates complètes vérifiées (`cargo fmt/clippy -D warnings/test 2 415 passed 0 failed 112 ignored (323 suites)/doc/deny`, Frontend `65/65 suites 531/531 tests + build`, SPDX `1239/1239`, `validate.py` `0 errors`, `tools` unittest `47 OK / 1 Debian skipped`).
