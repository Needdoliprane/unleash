# g0048-m91-continuite-cont012 — Mandat Actif 91 : Reprise Campagne « Continuité OVPT » (`RES-014` + `CONT-012`)

- Statut : in_progress
- Demandé : 2026-12-17T12:46:00Z par l'utilisateur ; outil : Antigravity (`/goal /boost`)
- Branche : `fix/m91-continuite-cont012` ; base : `dev@776cf731a48ceb263e52d64bf7894acc53f51a95`
- Worktree : `.claude/worktrees/g0048-m91-continuite`
- Périmètre exclusif : `/Volumes/personal_folder/Unleash` (+ miroir `audit-closure-matrix.md` dans `/Volumes/Home/MacStudioData/demo/unleash/`) et namespaces Kubernetes Unleash (`unleash`, `unleash-airgap`) en DEV & QA. Zéro écriture croisée, zéro écriture dans `continuite-20261216/`, zéro secret exposé, zéro modification `.github/workflows/`, zéro tag `v*` sans accord explicite de Louis.
- Source canonique (lecture seule stricte) : `$AUDIT_ARCHIVES_ROOT/astra-63-barbare-audit/continuite-20261216/` (`.patch` uniquement, jamais de merge `wt-unleash`).

## Critères de terminé (Mandat 91 §1 & §2)

- [x] **Prévol & intégrité stricts** : `shasum -a 256 -c --quiet SHA256SUMS` (`OK`) et `python3 -I -B tools/preflight.py` (`unleash` `origin/dev@776cf731` et `origin/main@776cf731` → `CHECK_PATCHES série 1 à arbitrer 0 : series/unleash/CONT-012.patch`). `RES-014` (et `PREC-003/013/014`) confirmés déjà présents par empreinte blob Git exacte (`workflow_simulations.rs` `77edcf255d5123df3071961d36c90ec31dba593f`, `docs/workflows.md` `90d8822ace7501b567283a1d568462bf408a7eec`).
- [x] **Application stricte `CONT-012.patch` (`RED → git am --no-3way → GREEN`)** :
  - SHA-256 `series/unleash/CONT-012.patch` : `b63944ac9e2cc14c9b68863177aeaa91e23f179813f149a22ed504a46a06a221`.
  - Preuve `RED` avant correctif (`creation_replay_keeps_revision_one` → `exit 101`, `Revision(2) != Revision(1)`).
  - `git apply --check --index --whitespace=error-all` + `git am --no-3way --whitespace=error-all` → commit autonome `aa22b298a5ff692cf303c5e6fb6b9ad314d9fbc6`.
  - Preuve `GREEN` (`t_f006_creation_replay` `1/1`, `t_f006_normalization_replay_keeps_one_revision` `1/1`, `t_res_014_normalize_replay_after_wal_reopen_and_edit` `1/1`, `rustfmt --edition 2024 --check` OK).
- [x] **Qualification réelle étendue (disque, redémarrage à froid, purge, daemon IPC, interface Web)** :
  - Store SQLite sur disque (`t_f006_workflow_draft`) : 42 reprises séquentielles multi-révisions + 4 concurrentes + redémarrages à froid writer + conflit `IdempotencyConflict` + croisement `RES-014` (`EvidenceUnavailable`) + `purge_history` (événements tombstonés, reçu complet) + `execute_retention_purge` Q-12 (reçu expiré → `IdempotencyWindowExpired`, brouillon courant préservé).
  - Daemon IPC sur vrai socket Unix (`t_audit_w2a_intent_compiler`) : `DraftWorkflowFromIntent` → `NormalizeWorkflowDraft` → `SaveWorkflowDraft` → redémarrage à froid → rejeu (`rev 1`) vs `GetWorkflowDraft` (`rev 3`) → conflit → tombstone reçu (`ContractViolation` / `IdempotencyWindowExpired`).
  - Interface Web (`apps/gui-renderer/src/__tests__/workflowGraph.test.tsx`) : refus fail-closed de présenter une révision ultérieure (`rev 3`) comme résultat du reçu de création (`rev 1`).
- [x] **Vérification clôture Mandat 83** : contre-vérification `ASTRA-030` (`1/1`), `OPUS-001` (`2/2`), `OPUS-002` (`1/1`), `OPUS-031 U1` (`5/5`), `OPUS-031 U2` (`4/4`), `PREC-003/013/014`, `BARB-008`, `OPUS-102/105/106` (inclus dans la passe workspace `371` suites / `2 797` passés).
- [ ] **Portes locales complètes** : `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo test --workspace --all-features --locked`, `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --locked`, `cargo deny check`, GUI (`format:check`, `typecheck`, `lint`, `vitest`, `vite build`, `pnpm run test:e2e`), Python `tools/` (`test_docs_and_examples.py`, `test_container_hardening.py` avec/sans `PyYAML`), `generate_sbom.py --check-spdx --check`, `validate.py` (`0 errors`), `current_state.py --check`.
- [ ] **Revue indépendante lecture seule** : sous-agent `research` à contexte neuf (`PASS`, 0 P0/P1/P2).
- [ ] **CI NAS + Mono-Build OCI `ASTRA-120` (`DEV == QA`, `0C/0H`)** :
  - `container-image.yml` `6/6 success`, Docker Scout `0C/0H` fixable, index immuable `F_m91` miroité bit-à-bit sur Harbor DEV.
  - Épinglage `F_m91` sur les 5 overlays (`dev`, `qa`, `prod-ha`, `homelab-dev-airgap`, `homelab-qa-airgap`), déploiement & qualification live DEV puis QA (`verify_k8s_unleash.py`, `verify_k8s_unleash_airgap.py`, `verify-k8s-interconnect.py --require-worker-v2`, `verify-k8s-ha.py --audit-only --env qa` `GAP=0`, `verify-k8s-logs.py` DEV/QA).
- [ ] **Clôture, documentation, promotion `dev → main` & nettoyage Git** :
  - Mise à jour `docs/audit-closure-matrix.md` (+ miroir identique dans `$UNLEASH_DEMO_DIR/audit-closure-matrix.md`), `docs/V1-SIGN-OFF-REPORT.md`, `HANDOFF.md`, `current-state.md`.
  - PR → `dev` (`--delete-branch`), promotion `--ff-only` `dev → main`, suppression branche locale + worktree + `git fetch --prune`, `0` tag `v*`.
