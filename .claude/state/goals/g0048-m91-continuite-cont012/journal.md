# Journal — g0048-m91-continuite-cont012

## 2026-12-17T12:46Z — Prévol & vérification `continuite-20261216`

- `shasum -a 256 -c --quiet SHA256SUMS` : `OK`.
- `python3 -I -B tools/preflight.py` (code sortie `2` attendu : dépôts frères en `REVIEW`) :
  - `unleash refs/remotes/origin/dev 776cf731a48ceb263e52d64bf7894acc53f51a95 CHECK_PATCHES série 1 à arbitrer 0` → `series/unleash/CONT-012.patch`.
  - `unleash refs/remotes/origin/main 776cf731a48ceb263e52d64bf7894acc53f51a95 CHECK_PATCHES série 1 à arbitrer 0` → `series/unleash/CONT-012.patch`.
- SHA-256 vérifiés :
  - `series/unleash/CONT-012.patch` : `b63944ac9e2cc14c9b68863177aeaa91e23f179813f149a22ed504a46a06a221`.
  - `series/unleash/prerequisites/RES-014.patch` : `364e0f024433d0827997af3ec05ce7b9314635241cc7cef0a573293315732660` (déjà intégré en M86, blob SHA-1 pré-image exact `77edcf255d5123df3071961d36c90ec31dba593f` pour `workflow_simulations.rs`, `90d8822ace7501b567283a1d568462bf408a7eec` pour `docs/workflows.md`).
- Vérification `workflow_drafts` / `PurgeHistory` / `WorkflowDraftsSection.tsx` :
  - Aucun `DELETE` ni `ON DELETE CASCADE` sur `workflow_drafts` ; seuls `(text_hash, text_utf8, revision, updated_at_ms)` sont mis à jour.
  - `record_event_and_receipt` fixe `accepted_at` depuis `now.as_i64()`, identique à `created_at_ms`/`updated_at_ms` initiaux.
  - `WorkflowDraftsSection.tsx:401,428-433,1150-1154` est déjà fail-closed : si `DraftWorkflowFromIntent` renvoie `new_revision = 1` et `GetWorkflowDraft` renvoie `revision != 1`, `loadDraft` lève `"Le brouillon relu ne correspond pas à la révision demandée."` (`role="alert"`) sans basculer sur la vue graphe.

## 2026-12-17T12:58Z — Worktree & application stricte `CONT-012.patch` (`RED → GREEN`)

- Worktree `.claude/worktrees/g0048-m91-continuite` créé sur `fix/m91-continuite-cont012` depuis `origin/dev@776cf731`, `core.fileMode false`.
- **RED** (test seul extrait avant correctif) : `cargo test --locked --all-features -p unleash-store --test t_f006_creation_replay` → `RED_RC=101` (`left: Revision(2), right: Revision(1)` à `t_f006_creation_replay.rs:55:5`).
- Suppression du fichier de test temporaire, puis `git apply --check --index --whitespace=error-all` (`OK`) + `git am --no-3way --whitespace=error-all` → commit autonome **`aa22b298a5ff692cf303c5e6fb6b9ad314d9fbc6`** (`3 files changed, 71 insertions(+), 2 deletions(-)`).
- **GREEN** : `rustfmt --edition 2024 --check` OK ; `t_f006_creation_replay` `1/1 ok` (`0.10s`) ; `t_f006_normalization_replay_keeps_one_revision` `1/1 ok` ; `t_res_014_normalize_replay_after_wal_reopen_and_edit` `1/1 ok` (`0.30s`).

## 2026-12-17T13:02Z — Tests de qualification étendue (`CONT-012`)

- Ajout dans `crates/unleash-store/tests/t_f006_workflow_draft.rs` : `t_cont_012_creation_replay_across_disk_restart_and_edits` (42 reprises séquentielles multi-révisions + 4 concurrentes + redémarrages writer + conflit + `RES-014`) et `t_cont_012_creation_replay_across_history_and_retention_purge` (`purge_history` événements tombstonés puis `execute_retention_purge` Q-12 reçu tombstoné → `IdempotencyWindowExpired`) → `2/2 ok` (`0.65s`).
- Ajout dans `crates/unleash-daemon/tests/t_audit_w2a_intent_compiler.rs` : `t_cont_012_daemon_ipc_creation_replay_vs_current_draft_after_restart` → `1/1 ok` (`0.71s`).
- Ajout dans `apps/gui-renderer/src/__tests__/workflowGraph.test.tsx` : refus fail-closed de présenter une révision ultérieure (`rev 3`) comme résultat du reçu de création (`rev 1`).

## 2026-12-17T13:34Z — Portes locales complètes (`PASS`)

- **GUI CI-équivalent** (SSD `/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer`) : `format:check` OK, `typecheck` OK, `eslint --max-warnings 0` OK (après retrait d'un optional chaining superflu `el.textContent.includes`), `vitest` **`75/75` fichiers / `601/601` tests** (`24.49s`), `vite build` (`3.30s`).
- **Workspace Rust** (`TERM=xterm-256color LANG=en_US.UTF-8 LC_ALL=en_US.UTF-8`, `29m 41s`) : `cargo fmt --all -- --check` OK, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` OK (`1m 09s`), `cargo test --workspace --all-features --locked` **`371` suites / `2 797 passed` / `0 failed` / `113 ignored`**, `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --locked` OK, `cargo deny check` OK (`advisories/bans/licenses/sources ok`).
- **Ré-contrôle ciblé M83** : `t_astra_030` `1/1`, `egress` (`OPUS-031 U1`) `5/5`, `opus_031_web_research` (`OPUS-031 U2`) `4/4`, `opus_001` `2/2`, `opus_002_restore_backup_refused_before_barrier` `1/1`.
- **Types générés & Python/SBOM/SPDX** : `git diff --exit-code apps/gui-renderer/src/generated*` OK ; `test_docs_and_examples.py` + `test_container_hardening.py` `20/20 OK` ; repli sans `PyYAML` `14/14 OK` ; `generate_sbom.py --root . --check-spdx --check` OK (`1 329/1 329`, `missing: 0`).
