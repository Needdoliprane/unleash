# Journal — g0041-m73-opus070-u1-u2 (Mandat Actif 73)

## 2026-12-15T11:34:00+01:00 — Cadrage (T0)

- **Origine** : Mandat Actif 73 (`Unleash` — Vague 1C · Arbitrage Verrouillé C1) lancé via `/goal /boost`.
- **Constat de départ vérifié** :
  - Lot 1 (rebase PR #7 `feat/m63-opus55-remediation` sur `417e77cb` + correctif Linux `crates/unleash-process-host/src/isolation.rs:31` `962cbd444`) est **déjà intégré et promu** dans `origin/dev == origin/main == 02ce505f` (PR #7 `d3760d1f`, PR #9 M74 `642a153e`, CI `49481338938` / `49489606084` / `49499593614` 5/5 PASS).
  - Référence lecture seule relue intégralement : `/Volumes/Home/MacStudioData/tmp/opus-55-global-audit/lots/lot7b/plans/OPUS-070.md` et `OPUS-070.sketch.patch`.
- **Worktree dédié créé** : `.claude/worktrees/m73-opus070-u1-u2` sur branche `feat/m73-opus070-u1-u2` depuis `origin/dev@02ce505f`. Zéro écriture hors `/Volumes/personal_folder/Unleash`.

## 2026-12-15T11:34:00..12:28:00+01:00 — OPUS-070 U1 + U2 RED → GREEN, Validation Locale & Revue Indépendante (T1..T3)

- **T1 (`OPUS-070 U1`, `2b44fefe`)** :
  - **RED observé** : `cargo test --locked --offline -p unleash-aifm-bootstrap --lib opus_070_checkpoint_request_admits_c15_display_fields` → `Err(Error("unknown field action_summary, ..."))`.
  - **Implémentation** : ajout des 3 champs `connector_id`, `tool_name`, `action_summary` sur `WorkerCheckpointRequest` (`crates/unleash-aifm-bootstrap/src/wire_v2.rs`), `with_c15_action_display(&SuspendedCheckpointBlob)` (refus fail-closed `IntegrityViolation` de toute forme incomplète, vide, blanche, hors grammaire C12, `> 512` caractères, caractère de contrôle, JSON brut ou marqueur de secret ; normalisation `.trim()` après contrôle des caractères de contrôle), `validate_c15_action_display` (interdit les 3 champs en `PAUSED_RETRYABLE`), câblage systématique dans `runner.rs` (`build_checkpoint_request_from_pending`) + assertions mTLS `saved_ckpt["connector_id"|"tool_name"|"action_summary"]` dans `worker_missions_v2.rs`.
  - **GREEN** : `unleash-aifm-bootstrap` `--lib` `66/66`, `worker_missions_v2` `14/14`.
- **T2 (`OPUS-070 U2`, `b29db71e`)** :
  - **RED observé** : `t_opus_070_u2_resume_binds_connector_to_sealed_checkpoint_fail_closed` reproduit l'exploit réel : Pod 2 avec `--connector-id crm` détournait un checkpoint scellé sur `"erp"` et exécutait Tool Proxy (`status: "executed", connector_id: Some("crm")`).
  - **Implémentation** : `resolve_sealed_connector_id` dans `crates/unleash-aifm-bootstrap/src/runner.rs` appelé **avant** `claim-start` et **avant** `/tool-proxy/execute` (exige `blob.connector_id` scellé et valide ; `--connector-id` et le journal local peuvent uniquement confirmer, sinon `IntegrityViolation` → sortie `6`), test unitaire `opus_070_resume_connector_is_the_sealed_one`, test mTLS `t_opus_070_u2_resume_binds_connector_to_sealed_checkpoint_fail_closed` (incl. refus Pod 1 `connector_id: None` avec `0` `/checkpoint`), test binaire CLI `crates/unleash-cli/tests/worker_v2_cli.rs` (`--connector-id crm` → sortie `6`, nonce intact ; `--connector-id erp-mail` → sortie `0`), aide clap `crates/unleash-cli/src/worker_bootstrap.rs:153`, specs `.claude/specs/worker-missions-v2.md:48,50` + `docs/ai-guard-integration.md:73` + `regen.py` (`package-manifest.json` & `CHECKSUMS.sha256`).
  - **GREEN** : `unleash-aifm-bootstrap` (`67/67` lib, `15/15` `worker_missions_v2`, `3/3` batch, `5/5` bundle), `worker_v2_cli` (`2/2`).
- **T3 — Portes locales complètes & Revue indépendante** :
  - `cargo fmt --all -- --check` : PASS.
  - `cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings` : PASS (`0` avertissement).
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --offline` : PASS (`0` avertissement).
  - `cargo deny --all-features check` : PASS.
  - `cargo test --workspace --all-features --locked --offline` (avec `TERM=xterm-256color LC_ALL=en_US.UTF-8` pour les 7 cibles TUI) : **100 % PASS**, `git diff --exit-code src/generated src/generated-gui` = `0` dérive `ts-rs`.
  - Frontend (`$UNLEASH_HOST_GUI_WORK_DIR/apps/gui-renderer`) : `format:check`, `typecheck`, `lint`, `vitest`, `vite build` : **100 % PASS**.
  - Python & Dossier : `current_state.py --check`, `validate.py .` **`0 errors`**, `generate_sbom.py --root . --check-spdx --check` (`1 323/1 323`, `missing: 0`), `test_container_hardening.py` `13/13 OK`, `test_sbom.py` `14/14 OK`, `test_markdown_links.py` `1/1 OK`, `0` diff `.github/workflows/`.
  - Note banc Docker local : conteneur `unleash-bench-m4b-20261125` absent sur ce poste (règle `.claude/rules/rust.md` : aucun conteneur jetable créé) ; compatibilité Linux auditée (0 `#[cfg(target_os)]` dans le diff) et validée par le job `Rust (ubuntu-latest)` de la CI NAS sur la PR.
  - **Revue indépendante en lecture seule** (subagent `research` `d125ff99-935c-4ae1-9650-cdfa4a0bd257` sur `frontier`) : **PASS** (`0` défaut bloquant sur U1, U2, compatibilité Linux/Clippy et invariants).
- **Suite (T4)** : push `feat/m73-opus070-u1-u2` + ouverture PR vers `dev` (`EN ATTENTE CI`).

## 2026-12-15T12:30:00..16:22:00+01:00 — PR #10, CI NAS, OCI `0C/0H/0M/0L`, K8s DEV & QA & Promotion `dev → main` (T4..T5)

- **T4 — PR #10, CI NAS & Nettoyage Git post-merge** :
  - PR #10 (`https://github.com/Needdoliprane/unleash/pull/10`) : run `ci` `49530205734` (tentative 2 après aléa transitoire macOS `daemon.sock non créé sous 10 s`) → **`5/5 PASS`** (`Rust (ubuntu-latest)` Linux, `Rust (macos-latest)`, `GUI Renderer`, `Dépendances (cargo-deny)`, `Dossier de conception`).
  - Fusion via `gh pr merge 10 --merge --delete-branch` → `dev@2c1faaed96d4a6c7b0f1a36bf16bb03fd455a61f`.
  - Nettoyage Git systématique : branche distante supprimée, branche locale `feat/m73-opus070-u1-u2` supprimée (`git branch -d`), `git worktree prune` + `git fetch --prune origin` effectués (`git worktree list` propre ; note SMB macOS : 21 fichiers lecture seule `.claude/schemas/*.json` dans le répertoire résiduel `.claude/worktrees/m73-opus070-u1-u2/` restent en `Resource busy` côté serveur SMB hors suivi Git).
- **T5 — Supply Chain OCI (`0C/0H/0M/0L`), Miroir Harbor DEV, Qualification Live K8s DEV & QA & Promotion** :
  - **`ci` (`49551119478`, https://github.com/Needdoliprane/unleash/actions/runs/49551119478)** sur `dev@2c1faaed` : **`5/5 PASS`** (`Rust (ubuntu-latest)` 26m50s, `Rust (macos-latest)` 59m34s, `GUI`, `cargo-deny`, `Dossier`).
  - **`container-image` (`49551119219`, https://github.com/Needdoliprane/unleash/actions/runs/49551119219)** sur `dev@2c1faaed` (tentative 2 après course transitoire runner NAS `ENOTEMPTY rmdir /home/ci-unleash/setup-pnpm` sur `CI Gate / Rust (ubuntu-latest)`) : **`6/6 PASS`** (`CI Gate (exact SHA)` 5/5 + `Container Image` 6m47s, Debian 13 Trixie sans `git`, SBOM + SLSA `mode=max`, Docker Scout **`0C 0H 0M 0L`** pré- et post-push) → **`docker.io/dolicorp/unleash:sha-2c1faaed@sha256:e6cb252d43bf814c05c2b632c4ef2052e8784ece9307439292df0af3ca1d3697`** & `ghcr.io/needdoliprane/unleash:sha-2c1faaed@sha256:e6cb252d43bf814c05c2b632c4ef2052e8784ece9307439292df0af3ca1d3697` (manifeste `linux/amd64` `sha256:9c7ffa7bc42d17ea1fb192b074f0104c37997980cb18d771d32b5bd4b8cc8a70`, attestation `sha256:7d0166460e40cf7e3e068a9fac4c1e0d23a87ad4852c47e76a66f07c7d724ecf`).
  - **Miroir bit-à-bit Harbor DEV** : `docker buildx imagetools create -t registry.k8s.home.arpa/dev/unleash:sha-2c1faaed docker.io/dolicorp/unleash@sha256:e6cb252d43bf814c05c2b632c4ef2052e8784ece9307439292df0af3ca1d3697` (digest identique vérifié par `imagetools inspect`).
  - **Pins K8s** : `deploy/k8s/overlays/{dev,qa,prod-ha}/kustomization.yaml` épinglés sur `sha-2c1faaed@sha256:e6cb252d43bf814c05c2b632c4ef2052e8784ece9307439292df0af3ca1d3697` (`kubectl kustomize` `3/3` OK, `unittest discover -s tools` **`93/93 OK`**, `1 skipped`).
  - **Qualification K8s DEV (`--context dev`)** : `verify_k8s_unleash.py --env dev --expected-digest sha256:e6cb252d43bf814c05c2b632c4ef2052e8784ece9307439292df0af3ca1d3697` → **`10/10 + 10b PASS`** (`unleash-bcf67688f-wd2tz → unleash-bcf67688f-fcv6f`, SSE `77 ms`, NFS atomique `gen-001797348009310-1-000005`, hard-kill survival) + contrôle `kubectl exec` dans le conteneur `unleashd` confirmant le binaire `OPUS-070 U2` (`--connector-id` scellé au checkpoint).
  - **Qualification K8s QA (`--context qa --compare-dev`)** : `verify_k8s_unleash.py --env qa --compare-dev --expected-digest sha256:e6cb252d43bf814c05c2b632c4ef2052e8784ece9307439292df0af3ca1d3697` → **`11/11 + 10b PASS`** (`unleash-7d5495cff9-8566v → unleash-7d5495cff9-cpb5q`, `0` `imagePullSecret`, parité stricte `imageID` `DEV == QA`, CA distinctes, rejet strict cookie DEV `401` sur QA, SSE `77 ms`, hard-kill survival).
  - **Déblocage Vagues 2 & 3 (`ovtp-ops` M71 & `ovpt-aifm` M70 `OPUS-070 A5`)** : digest immuable publié dans `HANDOFF.md`.
  - **Clôture & Promotion** : dossier validé (`current_state.py --check`, `validate.py .` `0 errors`, SPDX `1 323/1 323`), commit & push sur `dev`, puis promotion `--ff-only` vers `main` (**`0` tag `v*`**).
