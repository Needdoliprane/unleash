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
- **Dossier de conception** : `current_state.py .` + `--check` OK (`CURRENT_STATE=OK`) ; `validate.py .` OK (`0 errors, 1 warnings` — `jsonschema` absent localement, vérifié en CI `Dossier de conception`, `7m 55s` sur SMB).
- **Commit `C2`** : **`bae62a3c850b5edb89fdf00b56b87c31f2cb5241`** (`6 files changed, 505 insertions(+)`), `0` diff dans `.github/workflows/`.

## 2026-12-17T13:55Z — Revue indépendante (`PASS`) & déclenchement OCI `container-image.yml`

- **Revue indépendante lecture seule** (`research`, `Independent M91 Code Verifier`, contexte neuf `36c5efa5`) : **`PASS`** — `0` P0, `0` P1, `0` P2 dans le diff `776cf731..bae62a3c` (4 `Info`). Les 3 blob SHA-1 post-image de `CONT-012.patch` dans `aa22b298` sont confirmés identiques (`2aff356a…`, `2c8e825c…`, `6f764626…`). Deux dettes P2 préexistantes hors diff consignées pour `v1.0.1` (`check_replay_by_wire` fail-open si `wire_record` absent dans `common.rs:407-414` + `command_wire_digest` hors `is_object_protected_tx` ; garde `draftEpoch` post-`await` dans `WorkflowDraftsSection.tsx:384-422`).
- **Push & mono-build OCI `ASTRA-120`** (runners NAS et macOS 100 % libres, `#50055745330` `main@776cf731` terminé `success`) : `fix/m91-continuite-cont012@bae62a3c` poussé ; `container-image.yml` `#50069181731` → **`6/6 success`** (tentative 1, terminé à `15:02Z`).
  - Index `F_m91` : `sha256:f02270a3fc802a58fec2f56b9eec61d09b65b3a62df6d85a50b20cc296484338` (`sha-bae62a3c`, `dev-bae62a3c` confirmés sur GHCR & Docker Hub).
  - Manifeste `M_m91` (`linux/amd64`) : `sha256:2f7339f35e5344f6faffbf6485ec4aea818cfd6d64d4689ed236c8f1bae5445a`.
  - Attestation SBOM SPDX + SLSA v1 `mode=max` : `sha256:7df04fd046936c2945cce75458d6ca0de91f69459c84e67355591ddb659ffe4b`.
  - Docker Scout (`oci-dir` `@M_m91`) : **`PASS` (`fixable_critical: 0`, `fixable_high: 0`, `exit_code: 0`)** · Reçu : `oci-promotion-receipt-50069181731-1`.
  - Miroir bit-à-bit Harbor DEV (`skopeo copy --all --preserve-digests`) : **`HARBOR_PARITY=OK`**.

## 2026-12-17T15:19Z..15:31Z — Correctif `BUG-M91-01` & qualification live DEV + Compose (`F_m91`)

- **Incident détecté au rollout DEV `unleash-airgap` (`BUG-M91-01`)** : `postStart` `bootstrap-airgap-provider.sh` a échoué (`GetProviderProfile` → `ContractViolation` : `parent du manifeste maintenance non privé ou mauvais propriétaire`). Cause racine : sous `fsGroup: 1000` (`S_ISGID` sur `emptyDir`), `init-unleashd-dirs` créait `artifacts/` et `maintenance/` (et sous-répertoires hydratés) en `02755` (`drwxr-sr-x`) sans retirer `S_ISGID`/groupe/autres, violant `crates/unleash-store/src/fs_sync.rs:89` (`mode & 0o7777 == 0o700`) dès qu'une observation fournisseur persistée existait.
- **Correctif chirurgical (`0` reconstruction OCI, `F_m91` inchangé)** : ajout de `find /var/lib/unleash/data -type d -exec chmod a-s,u=rwx,go= {} +` dans `deploy/k8s/base/deployment.yaml`, `deploy/k8s/overlays/homelab-dev-airgap/patches-dev-airgap.yaml` et `deploy/k8s/overlays/homelab-qa-airgap/patches-qa-airgap.yaml` + test de non-régression dans `tools/test_k8s_persistence.py`. Contrôles : `kubectl kustomize` `5/5 OK`, `verify-airgap-llm-e2e.py --mode static-manifests` **`[PASS] files=2 docs=24`**, `test_k8s_persistence.py` + `test_container_hardening.py` **`23/23 OK`**, repli sans `PyYAML` **`14/14 OK`**.
- **Qualification live DEV sur `F_m91`** :
  - Stack 1 (`unleash`) : **`ALL 10 K8S UNLEASH E2E CHECKS PASSED + 10b`** (`jxdsw → f9lnj`, SSE `91 ms`, NFS `gen-001797521008699-1-000005` `2 195 456 B`, projet `k8s-e2e-dev-7eb3d38a` survécu au hard-kill, `0` restart).
  - Stack 2 (`unleash-airgap`) : **`ALL K8S UNLEASH AIRGAP CHECKS PASSED`** (`r96dc`, `0` restart, mTLS `0400`, CA privée seule, SSE `91 ms`, NFS `gen-001797521002359-1-000003`, Nemotron mTLS `validate=OK`, `inventory=809 ms`, `gen_probe=959 ms`, `chat=1011 ms`, `in=28`, `out=11`, workflow `airgap_wf_86674008` `run=c39a6bdf` `succeeded` `3` étapes, egress `6/6` bloqués, `aifm-airgap:8447 OPEN`, `tool=get_time`, NDJSON `unleashd=35` / `unleash-web=74` `invalid=0 leaks=0`, non-régression Stack 1 `f9lnj` `restarts=0` `F_m91`).
  - Répertoires `/var/lib/unleash/data/**` : `100 %` `700 1000:1000` dans les deux stacks DEV (`f9lnj` & `r96dc`).
  - Sondes binaire `F_m91` (`f9lnj`) : `OPUS_001_FLAG=OK`, `OPUS_031_U2_FLAG=OK`, `OPUS_105_FAIL_CLOSED=OK(rc=1)`.
  - Interconnect DEV (`--require-worker-v2`) : **`14/14 PASS`**.
  - Logs DEV (`verify-k8s-logs.py --env dev`) : `ns=unleash` **`PASS`** (`2 033` lignes, `100.0 %` JSON, `invalid=0 leaks=0`), Zero-Secret `0` sur `18 124` lignes, export NDJSON `200` lignes `100 %` valide *(seul écart hors-Unleash : `ns=ovpt-aifm` `invalid=4/3 000`)*.
- **Compose local (`unleash-ovtp-ops`) & Playwright E2E sur `F_m91`** :
  - `ovpt/unleash-runtime:local` aligné sur `F_m91` (`healthy`).
  - `pnpm run test:e2e` : **`17/18 PASS` (`50.6 s`)** (`05-clumsy` test #1 `429/503` sous émulation `amd64` Rosetta).
  - Contre-vérification `05-clumsy` sur exact `F_m91` natif `x86_64` K8s DEV (`7.0 s`) : **`2/3 PASS`** (assertions fonctionnelles test #1 OK, `strictFixture` relève `4× 429 HTTP_TOO_MANY_REQUESTS` `retry-after: 5` / `0× 5xx` sur la rafale HTTP/2, comportement préexistant `max_connections=64` déjà consigné en `V1-SIGN-OFF-REPORT.md` §5).

## 2026-12-17T16:41Z..16:48Z — PR #17 (`5/5`), merge `dev@112a8f27` & qualification live QA (`DEV == QA`)

- **PR #17** (`fix/m91-continuite-cont012@39a9e4c4 → dev`, commits `aa22b298`, `bae62a3c`, `29a76d06`, `39a9e4c4`) : `ci` **`#50090875487` `5/5 success` tentative 1** (`Dossier` `32s`, `cargo-deny` `58s`, `GUI Renderer` `3m19s`, `Rust (ubuntu-latest)` `26m19s`, `Rust (macos-latest)` `53m31s`) → mergée `--merge --delete-branch` dans **`112a8f277f64e716381ba3d8154cae410b5b29d9`** (`MERGE_DIFF_EMPTY=OK`, `BUILD_INPUTS_IDENTICAL=OK`, branche distante supprimée). Run doublon `ci` `#50104113070` annulé pour laisser `container-image` `#50104113249` tourner seul sur le runner NAS.
- **Qualification live QA sur `F_m91` (`--compare-dev`)** :
  - Stack 1 (`unleash`) : **`ALL 11 K8S UNLEASH E2E CHECKS PASSED + 10b`** (`cg4jp → m8k7p`, SSE `75 ms`, NFS `gen-001797525828825-1-000005` `2 203 648 B`, projet `k8s-e2e-qa-7e50f587` survécu au hard-kill, **`DEV == QA == F_m91`**, AC distinctes, cookie DEV refusé `401`, `0` restart).
  - Stack 2 (`unleash-airgap`) : **`ALL K8S UNLEASH AIRGAP CHECKS PASSED`** (`ms8v7`, `0` restart, mTLS `0400`, CA privée seule, SSE `76 ms`, NFS `gen-001797525827072-1-000003`, Nemotron mTLS `validate=OK`, `inventory=911 ms`, `gen_probe=1290 ms`, `chat=895 ms`, `in=5`, `out=11`, workflow `airgap_wf_72f2423f` `run=2f9985a8` `succeeded` `3` étapes, egress `6/6` bloqués, `aifm-airgap:8447 OPEN`, `tool=get_time`, NDJSON `unleashd=35` / `unleash-web=74` `invalid=0 leaks=0`, non-régression Stack 1 `m8k7p`, **`DEV == QA == F_m91`**).
  - `100 %` répertoires `/var/lib/unleash/data/**` en `700 1000:1000` dans les deux stacks QA ; sondes binaires `QA_OPUS_001_FLAG=OK`, `QA_OPUS_031_U2_FLAG=OK`, `QA_OPUS_105_FAIL_CLOSED=OK(rc=1)`.
  - Interconnect QA (`--require-worker-v2`) : **`14/14 PASS`**.
  - HA QA (`verify-k8s-ha.py --audit-only --env qa`) : **`PASS=24, EXEMPT(HA-Warm-Recovery)=5, GAP=0, TOTAL=29`**.
  - Logs QA (`verify-k8s-logs.py --env qa`) : `ns=unleash` **`PASS`** (`2 146` lignes, `100.0 %` JSON, `invalid=0 leaks=0`), Zero-Secret `0` sur `20 146` lignes, export NDJSON `200` lignes (`254 910 B`) `100 %` valide *(seul écart hors-Unleash : `ns=ovpt-aifm` `invalid=5/3 000`)*.
- **Clôture** : mise à jour `docs/audit-closure-matrix.md` (+ miroir identique dans `$UNLEASH_DEMO_DIR/audit-closure-matrix.md`), `docs/V1-SIGN-OFF-REPORT.md`, `HANDOFF.md`, `current-state.md` ; nettoyage worktree `.claude/worktrees/g0048-m91-continuite` & branche locale `fix/m91-continuite-cont012` ; push sur `dev` après fin de `Rust (ubuntu-latest)` sur `#50104113249`, puis promotion `--ff-only` `dev → main`, `0` tag `v*`.
