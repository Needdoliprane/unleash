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
- [x] **Portes locales complètes** : `cargo fmt --all -- --check` OK, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` OK, `cargo test --workspace --all-features --locked` **`371` suites / `2 797 passed` / `0 failed` / `113 ignored`**, `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --locked` OK, `cargo deny check` OK, GUI (`format:check`, `typecheck`, `lint`, `vitest` **`75/75` / `601/601`**, `vite build` `3.30s`), `pnpm run test:e2e` sur `F_m91` (Compose `17/18` `50.6s`, K8s DEV `05-clumsy` `2/3` `7.0s` — échec `strictFixture` test #1 : `4× 429 HTTP_TOO_MANY_REQUESTS` / `0× 5xx` préexistant sur rafale HTTP/2, consigné dans `V1-SIGN-OFF-REPORT.md` §5), Python `tools/` (`test_docs_and_examples.py` + `test_container_hardening.py` + `test_k8s_persistence.py` OK, repli sans `PyYAML` `14/14` OK), `generate_sbom.py --check-spdx --check` (`1 329/1 329`), `validate.py` (`0 errors`), `current_state.py --check` OK.
- [x] **Revue indépendante lecture seule** : sous-agent `research` à contexte neuf (`36c5efa5`, **`PASS`**, `0` P0 / `0` P1 / `0` P2 dans `776cf731..bae62a3c` ; 2 dettes P2 préexistantes hors diff consignées pour `v1.0.1`).
- [ ] **CI NAS + Mono-Build OCI `ASTRA-120` (`DEV == QA`, `0C/0H`)** :
  - [x] `container-image.yml` `#50069181731` **`6/6 success`** (tentative 1), Docker Scout **`0C/0H` fixable** sur `M_m91 = sha256:2f7339f3…`, index immuable **`F_m91 = sha256:f02270a3fc802a58fec2f56b9eec61d09b65b3a62df6d85a50b20cc296484338`** (`sha-bae62a3c`, reçu `oci-promotion-receipt-50069181731-1`) miroité bit-à-bit sur Harbor DEV (`HARBOR_PARITY=OK`).
  - [x] Épinglage `F_m91` sur les 5 overlays (`dev`, `qa`, `prod-ha`, `homelab-dev-airgap`, `homelab-qa-airgap`) + fix `BUG-M91-01` (`chmod a-s,u=rwx,go=` récursif sur `/var/lib/unleash/data` dans `init-unleashd-dirs`), déploiement & qualification live DEV (`verify_k8s_unleash.py` `10/10+10b PASS`, `verify_k8s_unleash_airgap.py` `PASS`, `verify-k8s-interconnect.py --require-worker-v2` `14/14 PASS`, `verify-k8s-logs.py` `ns=unleash` `2 033` lignes `100 %` JSON `0` fuite).
  - [ ] Merge PR → `dev`, déploiement & qualification live QA (`--compare-dev`, `verify-k8s-ha.py --audit-only --env qa` `GAP=0`, `verify-k8s-interconnect.py --require-worker-v2`, `verify-k8s-logs.py`).
- [ ] **Clôture, documentation, promotion `dev → main` & nettoyage Git** :
  - Mise à jour `docs/audit-closure-matrix.md` (+ miroir identique dans `$UNLEASH_DEMO_DIR/audit-closure-matrix.md`), `docs/V1-SIGN-OFF-REPORT.md`, `HANDOFF.md`, `current-state.md`.
  - PR → `dev` (`--delete-branch`), promotion `--ff-only` `dev → main`, suppression branche locale + worktree + `git fetch --prune`, `0` tag `v*`.
