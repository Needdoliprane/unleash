# g0028-ux-craft-redteam-e2e — Wave 2 : UX Intelligente, Red-Team Sécurité & Garantie E2E

- Statut : done
- Demandé : 2026-12-09T22:47:10Z par l'utilisateur ; outil : Antigravity (swarm multi-agents)
- Branche : `goal/g0028-ux-craft-redteam-e2e` ; base : `dev@433428e4` (`433428e4`)
- Worktree isolé : `.claude/worktrees/g0028-ux-craft-redteam-e2e` (zéro écriture sur `deploy/k8s/`, zéro écriture sur `main`)
- Options : merge=après contre-audit indépendant `@qa-v2` (Phase 2), dry-run=non

## Objectif reformulé

Conduire la Vague 2 post-certification V1 d'OVPT Unleash sur trois missions complémentaires menées en parallèle et vérifiées sans mocks :
1. **Mission A — UX Intelligente & Chasse Impitoyable à la Friction (`@ux-craft`)** : `FilterableSelect` & `ModelCombobox` dynamiques sur inventaire réel (`TestProviderProfile(phase=Inventory)`), réduction du nombre de clics, zéro jargon interne sur les surfaces visibles, assistants guidés (`ProviderSetupWizard`, `WorkflowCreationWizard`, `RemoteAccessWizard`), affichage adaptatif au contexte (`unleash-web` vs natif / standalone), `StructuredDetailModal` (zéro JSON brut ni UUID), assistant logique IA strictement opt-in zéro-secret & fail-closed (`AiLogicAssistModal`), sélecteur rapide de modèle en chat + `⌘K`, duplication 1-clic, graphique coûts/consommation Recharts hors-ligne, pastille de santé globale TopBar et export Markdown hors-ligne.
2. **Mission B — Garantie E2E Reproductible « 100 % des boutons fonctionnent en live » (`@e2e-playwright`)** : registre versionné `apps/gui-renderer/e2e/interactive-coverage.{json,md}` + suite Playwright permanente (`pnpm test:e2e`) contre la pile réelle (`unleashd` + `unleash-web` + Keycloak `ovtp-ops` + serveur fixture modèle loopback local), sans mocks backend, idempotente sur deux exécutions consécutives, 0 erreur JS/HTTP/CSP et 0px overflow.
3. **Mission C — Support Backend & Red-Team Sécurité / Chaos (`@redteam-backend`)** : support backend chirurgical pour Mission A (persistance `subject_status` des profils révoqués/suspendus dans `ListProviderProfiles`/`GetProviderProfile`, blocage fail-closed d'un profil révoqué), audit offensif/défensif live et test-first (RED→GREEN) couvrant matrice d'accès `unleash-web`, souveraineté modèle (`local_only` / `model_policy=forbidden` / anti-302 / anti-IMDS-SSRF littéral & DNS / en-têtes proxy), XSS AST Markdown, injection/traversée `unleash-process-host`, payloads géants (`413 Connection: close`), fail-closed `ActionBroker ↔ GuardPort`, burst SSE (`429`) & chaos `SIGKILL` `unleashd`, codifié dans `tools/e2e/run_redteam_v2_e2e.py`.

## Rattachement

Jalon : Wave 2 V1 Product A++ (`ADR-03`, `ADR-14`, `ADR-25`, `ADR-27`, `ADR-28`) — Features : F001, F007, F012, F014, F015, F016, F017 — Invariants : INV-026, INV-032, INV-046, INV-049, INV-052, INV-054, INV-055.

## Critères de terminé

- [x] **Support backend Mission A** : contrats API confirmés (`@ux-craft`), persistance `subject_status` sur `ListProviderProfiles`/`GetProviderProfile` + blocage fail-closed des profils révoqués/suspendus (`ts-rs` 0 drift).
- [x] **Mission A (`@ux-craft`)** : 8 livrables UX Craft implémentés dans `apps/gui-renderer/`, `pnpm format:check && pnpm lint && pnpm typecheck && pnpm audit && pnpm test && pnpm build` PASS (65/65 suites, 526/526 tests, 0 warning, 0 vuln), SPDX 100 % (`1232/1232`).
- [x] **Mission B (`@e2e-playwright`)** : `interactive-coverage.{json,md}` 100 % (68/68 contrôles) + suite Playwright `pnpm test:e2e` PASS 2 fois de suite contre la pile live sans mocks backend (`15/15` en `26.0s` puis `24.7s`).
- [x] **Mission C (`@redteam-backend`)** : tous constats P0/P1/P2 Red-Team (`RT-SEC-01..05`) corrigés RED→GREEN + `tools/e2e/run_redteam_v2_e2e.py` PASS 6/6 en live (`UNLEASH_LIVE_TESTS=0`), `run_ovtp_ops_e2e.py` 9/9 PASS, `run_business_and_modes_e2e.py` 4/4 PASS.
- [x] **Gates complètes Rust + Frontend + SPDX + SBOM + Dossier** : `cargo fmt`, `clippy -D warnings`, `doc -D warnings`, `test --workspace --all-features` (`2 388/2 388`), `cargo deny check`, `ts-rs` 0-drift, 4 binaires `--release`, `generate_sbom.py --check-spdx` (`1232/1232`) & `--check`, `validate.py .` (`0 errors`), `unittest discover -s tools` (`37 OK`).
- [x] **Sign-off indépendant Phase 2 (`@qa-v2`, #120)** : contre-audit complet **100 % PASS — PRODUCT A++**, pile live reconstruite (`ovtp-ops` 10/10, `E2E-01..09` 9/9, `E2E-10..13` 4/4, `run_redteam_v2_e2e.py` 6/6, Playwright `pnpm test:e2e` ×2 `15/15` PASS), QA visuelle navigateur `after-v2/` (25/25 PNGs Desktop/Tablet/Mobile + Dark) approuvée.

## Hors périmètre

- `deploy/k8s/` (aucune modification).
- Dépôts frères (`ovtp-ops`, `ai-guard`, `ovpt-aifm`, `ovpt-hector`).
- Appels payants (`UNLEASH_LIVE_TESTS=0`), push sur `main`, tag ou release.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- |
| t00 | Setup worktree `g0028`, `goal.md`, `journal.md`, `HANDOFF.md` + contrats backend | `HANDOFF.md`, `.claude/state/goals/g0028-ux-craft-redteam-e2e/**` | — | `redteam-backend` | `git worktree list`, annonce `@all` | done |
| t01 | Baseline Friction, Jargon & Click-Count BEFORE (`dev@433428e4`) | lecture seule | — | `qa-v2` | Scorecard BEFORE #93 | done |
| t02 | Support backend Mission A + remédiations Red-Team RED→GREEN + `tools/e2e/run_redteam_v2_e2e.py` | `crates/**`, `tools/e2e/**`, `deploy/web/**` | t00 | `redteam-backend` | Rust gates + Red-Team live 6/6 + E2E 9/9 & 4/4 | done |
| t03 | Mission A — Refonte UX Craft 8 livrables (`apps/gui-renderer/src/**`) | `apps/gui-renderer/{src,public,index.html,package.json,pnpm-lock.yaml,vite.config.ts,tsconfig.json,eslint.config.js,.prettierignore}` | t00, t01 | `ux-craft` | `pnpm` full gate (526/526) + SPDX 1232/1232 | done |
| t04 | Mission B — Registre couverture + Suite Playwright live 0-mock (`apps/gui-renderer/e2e/**`) | `apps/gui-renderer/e2e/**`, `apps/gui-renderer/playwright.config.ts` | t00, t03 | `e2e-playwright` | `pnpm test:e2e` ×2 PASS (15/15 ×2, 68/68 contrôles) | done |
| t05 | Contre-audit indépendant Phase 2 + QA visuelle navigateur `after-v2/` | lecture seule + captures `after-v2/` | t02–t04 | `qa-v2` | Gates complètes + Playwright ×2 + 25 PNGs PASS (#120) | done |
| t06 | Consolidation rapport, SBOM, dossier `.claude/`, `HANDOFF.md` & intégration | `HANDOFF.md`, `.claude/audits/V1_AUDIT_CERTIFICATION.md`, `.claude/state/**`, `qualification/packaging/sbom*`, `THIRD-PARTY-LICENSES` | t05 | `redteam-backend` | `validate.py` 0 errors, `--check-spdx` 100 %, merge `--no-ff` `dev` + CI verte | done |
