# g0039-astra63-p1-remediation — Remédiation P1 Reproduits (Campagne 62 Tests Astra 6.3) & Intégration Sélective (Mandat Actif 11)

- Statut : in_progress
- Demandé : 2026-12-12T18:20:00+01:00 par l'utilisateur ; outil : Antigravity
- Branche : `fix/astra63-p1-remediation` ; base : `dev@dabd18a3` (inclut `db2cdc22`, `main@b760ba0a`)
- Options : merge=oui (dev si 100 % gates locaux + E2E DEV verts ; main uniquement si CI `ci-gate` + Scout `0C/0H fixable` + QA E2E 100 % PASS ; aucun tag `v*`), dry-run=non

## Objectif reformulé

Corriger de façon chirurgicale et définitive (discipline `ovtp-pragmatic-staff-fix`, TDD RED → GREEN, 0 skip silencieux, zéro attente passive CI) les 11 familles de bugs P1 reproduits expérimentalement par la campagne de 62 tests Astra 6.3 sur `dev@db2cdc22`, récupérer sélectivement les bons acquis validés de `fix/astra-63-audit-fixes@34d8a373` (restauration streaming < 128 MiB `1a3d3994`, reprise idempotente `e89dde3f`, témoin K8s NFS `cf673da0`, contrôle `372a1048`/`e8b6bc9c`), puis qualifier `dev` (Rust + Vitest + Python + Playwright + K8s DEV) et promouvoir `main` uniquement sur preuves complètes.

## Critères de terminé

- [x] Lot 1 : Monotonie sauvegardes + restauration streaming < 128 MiB + reprise idempotente (`backup.rs`, `cf673da0`) ; expiration transactionnelle échéances run & timeouts d'action (`workflow_run_start.rs`, `mechanical_replay.rs`) ; clôture rejeu & libération réservations sur `for_each` non sélectionné (`workflow_run_plan.rs`, `mechanical_replay.rs`, `replay_driver.rs`) ; cohérence Worker AIFM (`NotExecuted` jamais `RUN_COMPLETED`, reprise `stage="executed"`, fixture `worker_v2_cli.rs` v1.2 valide).
- [x] Lot 2 : Simulateur & moteur (`simulate_ast_paths` arrêt immédiat sur `fail`, `/items/rows/value`, `GUARD_UNKNOWN`, `LOOP_EXHAUSTED`, `/results/<seq>/outputs/<champ>`, `repeat.last_outputs`) ; qualification honnête (CSV vide sans `dry-run-0`, rejet opérations non exécutables localement) ; identité métier CSV + épinglage toutes sources + `item_results_digest` sur résultats réels ; circuit-breaker ADR-26 persisté/restauré + `resume_after_index >= shard.len()` refusé au décodage.
- [x] Lot 3 : Matrice E2E `run_deployments_matrix.py` sans faux verts (9 contre-exemples) + filtre de branche CI `container-image.yml` ; GUI `WorkflowRunPanel.tsx` (reprise `STALE_EVIDENCE`, workers `ended`/`failed` hors actifs) ; vérification sélective `372a1048`/`e8b6bc9c`.
- [x] Portes complètes locales & E2E (Rust workspace 22 crates + doctests, fmt, clippy `-D warnings`, cargo doc `-D warnings`, cargo deny, Vitest 68/68, Python 73/73, Playwright OIDC 16/16, `examples-check` 8/8, SPDX/SBOM, `validate.py` 0 erreur 0 warning, 0 lien mort) + merge `dev`.
- [ ] CI GitHub Actions (`ci.yml` + `container-image.yml` `ci-gate` + Docker Scout `0C/0H fixable`) + miroir Harbor DEV + K8s DEV & QA + promotion conditionnelle `main` (en attente asynchrone des pipelines `dev`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T0 | Branche `fix/astra63-p1-remediation`, audit `wt-unleash` RO, `HANDOFF.md` | `.claude/state/goals/g0039-*/`, `HANDOFF.md` | — | `coordinator` | `frontier` | Branche propre sur `dev@dabd18a3` | done |
| T1 | Lot 1 — `backup.rs` monotonie + streaming, timers transactionnels, `for_each` non sélectionné, Worker AIFM `NotExecuted`/reprise/v1.2 | `crates/unleash-{store,daemon,aifm-bootstrap,cli}/` | T0 | `implementer` | `frontier` | Commit `01d67814` — 100 % PASS + clippy 0w | done |
| T2 | Lot 2 — Simulateur & `replay.rs`, qualification honnête, CSV identité/sources/digest, circuit-breaker ADR-26 | `crates/unleash-{daemon,harness,store,aifm-bootstrap}/` | T1 | `implementer` | `frontier` | Commit `89a16fd1` — 100 % PASS + clippy 0w | done |
| T3 | Lot 3 — `run_deployments_matrix.py`, `container-image.yml`, `WorkflowRunPanel.tsx`, portage sélectif `34d8a373` | `tools/`, `.github/workflows/`, `apps/gui-renderer/`, `docs/` | T2 | `implementer` | `frontier` | Commit `f6aa258a` — Python 28/28 + Vitest 68/68 (549/549) + build OK | done |
| T4a | Portes locales complètes, Playwright OIDC 16/16, docs/dossier `0 err / 0 warn`, merge `dev` + push | `crates/`, `docs/`, `deploy/k8s/README.md`, `HANDOFF.md`, `.claude/` | T3 | `verifier` | `frontier` | 100 % PASS local & E2E + push `dev` | done |
| T4b | CI GitHub Actions (`ci-gate` + Scout `0C/0H fixable`), miroir Harbor DEV, recette K8s DEV & QA, promotion conditionnelle `main` | `deploy/k8s/overlays/`, `HANDOFF.md` | T4a | `verifier` | `frontier` | En attente asynchrone CI `dev` (règle #8) | pending |
