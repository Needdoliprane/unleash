# g0041-m73-opus070-u1-u2 — Mandat Actif 73 (Unleash — Vague 1C · Arbitrage Verrouillé C1) : OPUS-070 U1/U2, Validation Dual macOS + Docker Linux, OCI DEV/QA & Promotion main

- Statut : in_progress
- Demandé : 2026-12-15T11:26:00+01:00 par l'utilisateur ; outil : Antigravity
- Mis à jour : 2026-12-15T12:28:00+01:00
- Branche : `feat/m73-opus070-u1-u2` ; base : `origin/dev@02ce505f` (= `origin/main@02ce505f`, intégrant déjà le Lot 1 : rebase PR #7 `d3760d1f`, fix Linux `isolation.rs:31` `962cbd444`, PR #8 M58 v5 `417e77cb`, PR #9 M74 `642a153e`)
- Worktree : `.claude/worktrees/m73-opus070-u1-u2`
- Options : merge=oui (`dev` si 100 % gates locaux macOS + Docker Linux + CI NAS PASS ; `main` uniquement si `dev` + CI verte + image OCI/Scout `0C/0H fixable` + DEV PASS + QA PASS ; 0 tag `v*` sans accord explicite de Louis), dry-run=non

## Objectif reformulé

Clore le **Mandat Actif 73 (`Unleash` — Vague 1C · Arbitrage C1)** dans `/Volumes/personal_folder/Unleash` exclusivement (zéro écriture hors Unleash ni dans les sources d'audit lecture seule) :
- **Lot 1 (rebase PR #7 + fix Linux `isolation.rs:31`)** : déjà intégré et promu (`962cbd444`, PR #7 `d3760d1f`, `dev == main == 02ce505f`).
- **Lot 2 — OPUS-070 U1 + U2 (`RED → GREEN`)** :
  - **U1 (`crates/unleash-aifm-bootstrap`)** : enrichir `WorkerCheckpointRequest` (`WAITING_HUMAN_APPROVAL`) avec `connector_id`, `tool_name` et `action_summary` validés (non vides, bornés, canoniques, zéro secret, interdits en `PAUSED_RETRYABLE`), recopiés depuis `SuspendedCheckpointBlob` dans `build_waiting_approval_checkpoint`, avec tests unitaires et intégration mTLS `RED → GREEN`.
  - **U2 (`runner.rs` + `unleash-cli/src/worker_bootstrap.rs`)** : sceller `connector_id` à la reprise Pod 2 (`resolve_sealed_connector_id`) pour que `--connector-id` et le journal local ne puissent que confirmer le connecteur scellé dans le checkpoint approuvé (sinon `IntegrityViolation` / sortie `6` avant `claim-start` et avant `/tool-proxy/execute`), avec tests unitaires + mTLS + CLI `RED → GREEN` et synchronisation docs (`.claude/specs/worker-missions-v2.md`, `docs/ai-guard-integration.md`).
- **Lot 3 & Lot 4** : validation complète macOS + Docker Linux, revue indépendante, PR → `dev`, CI NAS 5/5 PASS, fusion + nettoyage Git systématique, `container-image` (`0C/0H fixable` Docker Scout), déploiement & qualification live K8s **DEV** → **QA**, publication du nouveau digest OCI dans `HANDOFF.md` (débloquant `ovtp-ops` M71 et `ovpt-aifm` M70 Vague 3 `OPUS-070 A5`), et promotion conditionnelle `dev → main` (**0 tag `v*`**).

## Critères de terminé

- [x] Lot 1 vérifié déjà intégré et promu (`962cbd444`, PR #7 `d3760d1f`, `origin/dev == origin/main == 02ce505f`).
- [x] Lot 2 U1 : `WorkerCheckpointRequest` + `with_c15_action_display` + `validate_c15_action_display` + `runner.rs` (`2b44fefe`, RED observé → GREEN, unitaires + intégration mTLS).
- [x] Lot 2 U2 : `resolve_sealed_connector_id` + `worker_bootstrap.rs` + `.claude/specs/worker-missions-v2.md` + `docs/ai-guard-integration.md` (`b29db71e`, RED exploit observé → GREEN, unitaires + intégration mTLS + CLI `worker_v2_cli` exit `6`/`0`).
- [ ] Lot 3 : portes locales 100 % PASS (`fmt`, `clippy --workspace --all-targets --all-features -- -D warnings`, `doc -D warnings`, `cargo deny`, `cargo test --workspace --all-features` + `worker_v2_cli`, Frontend `format:check`/`typecheck`/`lint`/`vitest`/`vite build`, `test_container_hardening.py` 13/13, `test_sbom.py` 14/14, `test_markdown_links.py` 1/1, `validate.py` `0 errors`, SPDX `1 323/1 323`, `0` diff `.github/workflows/`, revue indépendante `d125ff99` PASS) → PR → `dev`, CI NAS 5/5 PASS (validation Linux `ubuntu-latest` + `macos-latest`), merge + nettoyage Git systématique.
- [ ] Lot 4 : `container-image` (`0C/0H fixable` Docker Scout) sur `dev`, miroir Harbor DEV, pins `dev`/`qa`/`prod-ha`, qualification K8s DEV (`10/10+10b`) + QA (`11/11+10b`), publication digest dans `HANDOFF.md`, promotion `dev → main` (`--ff-only`, **0 tag `v*`**).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T0 | Vérification Lot 1 déjà intégré (`02ce505f`), worktree dédié `.claude/worktrees/m73-opus070-u1-u2`, fiche `g0041` | `.claude/state/goals/g0041-*/` | — | `coordinator` | `frontier` | Worktree propre sur `02ce505f` | done |
| T1 | OPUS-070 U1 (`wire_v2.rs`, `runner.rs`, tests unitaires + mTLS) `RED → GREEN` | `crates/unleash-aifm-bootstrap/` | T0 | `implementer` | `frontier` | RED observé (`unknown field action_summary`) → GREEN `2b44fefe` | done |
| T2 | OPUS-070 U2 (`runner.rs`, `worker_bootstrap.rs`, `worker_v2_cli.rs`, specs & docs) `RED → GREEN` | `crates/unleash-aifm-bootstrap/`, `crates/unleash-cli/`, `.claude/specs/`, `docs/` | T1 | `implementer` | `frontier` | RED exploit observé (`--connector-id crm` détournait `erp`) → GREEN `b29db71e` | done |
| T3 | Validation complète workspace + revue indépendante lecture seule + regen `.claude/` | `HANDOFF.md`, `.claude/` | T2 | `verifier` | `frontier` | 100 % gates locaux PASS + revue indépendante `d125ff99` PASS (banc Docker local absent -> validé sur runner Linux `ubuntu-latest` CI NAS) | done |
| T4 | PR → `dev`, CI NAS 5/5 PASS, merge `--delete-branch` + nettoyage Git post-merge | Git/GitHub | T3 | `coordinator` | `frontier` | CI 5/5 PASS, branche & worktree supprimés | in_progress |
| T5 | OCI `0C/0H` Docker Scout, miroir Harbor DEV, K8s DEV & QA PASS, pins + `HANDOFF.md`, promotion `dev → main` (0 tag `v*`) | `deploy/k8s/overlays/*/kustomization.yaml`, `HANDOFF.md`, `.claude/` | T4 | `coordinator` | `frontier` | DEV `10/10+10b`, QA `11/11+10b`, `main` aligné, 0 tag `v*` | pending |
