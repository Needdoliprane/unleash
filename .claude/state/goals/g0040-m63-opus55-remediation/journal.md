# Journal — g0040-m63-opus55-remediation (Mandat Actif 63)

## 2026-12-14T22:15:00+01:00 — Cadrage & Prévol (T0)

- **Origine** : Mandat Actif 63 (`Unleash` — Reprise Opus 5.5 · 5/6) lancé via `/goal /boost`.
- **État de départ** : `origin/dev@dd7e6296`, `origin/main@c171328e`, image OCI DEV/QA/prod-ha `sha-5297d17e@sha256:f0663157…`.
- **Périmètre strict** : écritures uniquement dans `/Volumes/personal_folder/Unleash` via un unique worktree `.claude/worktrees/m63-opus55-remediation` sur la branche `feat/m63-opus55-remediation`. Zéro écriture dans les autres dépôts ni dans les sources d'audit.
- **Prévol K8s OPUS-191 L1 (lecture seule)** :
  - `kubectl --context dev -n unleash exec deploy/unleash -c unleashd -- unleash --socket /var/lib/unleash/local/unleashd.sock provider list --json` → `[]` (0 violation).
  - `kubectl --context qa -n unleash exec deploy/unleash -c unleashd -- unleash --socket /var/lib/unleash/local/unleashd.sock provider list --json` → `[]` (0 violation).
  - Gate D3 OPUS-191 levée.

## 2026-12-14T22:20:00..23:50:00+01:00 — Exécution RED → GREEN des 4 Lots (T1..T5)

- **Lot 1 — Rejeu Vague 1 (5/5 RED vérifiés seuls sur `dd7e6296` → GREEN)** :
  1. `44e34aee` (`OPUS-001`, P1) : `--pinned-guard-endpoint` au niveau du processus `unleashd` en mode `persistent-ui`.
  2. `2693e941` (`OPUS-002`, P1) : refus de `RestoreBackup` avant toute barrière sous `--persist-sync-dir` (étendu à `--snapshot-dir` en `05785180`).
  3. `074b2cc4` (`OPUS-102`, P3) : refus au démarrage de `auth.oidc.allowed_roles` vide (et chaînes blanches en `05785180`) + `read_only=true` fail-closed.
  4. `ffd783da` (`OPUS-106`, P3) : `StoreError::SnapshotUnchanged`, ne jamais avaler `StaleFence` sous `--snapshot-dir`.
  5. `931b1d9d` (`OPUS-105`, P3) : garde HA unifiée à la source `ha_leader::validate_daemon_ha_environment` (intégrée dans `49cec924` sans double contrôle).
- **Lot 2 — Clôture M46 & Rejet Vague 1 (3/3 RED → GREEN)** :
  6. `6d0deb25` (`OPUS-026`, P2) : `HydrationOutcome::LocalRetained` + `local_ledger_covers` dans `persist_sync.rs`.
  7. `a4e8616a` (`OPUS-104`, P3) : `head_event_id` dans `SnapshotLineage` + `ensure_snapshot_filiation` anti-fork.
  8. `72f7bb83` (`OPUS-103`, P3) : plafonnement par IP des auto-sessions `trusted_proxy` sur `GET /api/v1/auth/status` + audit post-200 OK.
- **Lot 4 — Confinement Processus, OIDC & SSRF Round 3 (7/7 RED → GREEN)** :
  9. `7147d208` (`OPUS-190`, P3) : `is_forbidden_remote_ip` couvrant NAT64 (`64:ff9b::/96`, `64:ff9b:1::/48`), 6to4 (`2002::/16`), SIIT, plages réservées et IMDS IPv6/Alibaba (`fd00:ec2::254`, `fd20:ce::254`, `100.100.100.200`).
  10. `6d35e6b5` (`OPUS-189`, P3) : interdiction de redirection/re-ciblage des secrets fournisseurs write-only (`provider_profiles.rs`, `policies_secrets.rs`).
  11. `6e9c241e` (`OPUS-184`, P3) : Seccomp Strict cBPF `clone3 -> ENOSYS`, `clone(CLONE_NEW*) -> EPERM`, nouvelle API mount, `io_uring_*`, `perf_event_open`, `pidfd_getfd`, `name_to_handle_at`, `kcmp`, `iopl`/`ioperm`, `--disable-userns` & `--assert-userns-disabled`.
  12. `fb9ed1cc` (`OPUS-185`, P3) : `--tmpfs /run`, `--tmpfs /tmp`, `--tmpfs /var/tmp` systématiques dans `build_base_bwrap_args`.
  13. `6e171692` (`OPUS-186`, P3) : Seatbelt Strict macOS `(deny mach-lookup)` LaunchServices/`lsd`/`appleevents`, `(deny appleevent-send)`, `(deny signal)` hors `same-sandbox`, retrait `/dev/ttys*` (prouvé sous vrai `sandbox-exec`).
  14. `9c119742` (`OPUS-187`, P3) : 36 sous-chemins sensibles `$HOME` + masquage complet `$HOME` en `LocalManagedService` (bwrap `--tmpfs $HOME` + SBPL regex avec ré-autorisation stricte des `write_roots` et de l'exécutable hors `.claude`).
  15. `381fcc94` (`OPUS-188`, P3) : cookie de transaction OIDC renommé en `__Host-unleash_oidc_tx` (`Path=/`, sans `Domain`, `HttpOnly; Secure; SameSite=Lax`).
- **Lot 3 — 5 Plans Architecturaux Neon (5/5 RED → GREEN)** :
  16. `4e70bdd6` (`OPUS-191`, P3) : application bout en bout de `PlacementClass::SelfHostedPrivate` + `ADR-28`.
  17. `db6ab6b6` (`OPUS-023`, P2) : co-localisation `unleashd` + `unleash-web` dans `deploy/k8s/overlays/prod-ha/`, suppression `deployment-daemon-ha.yaml`, ajout PVC RWX, `NetworkPolicy`, `IngressRoute`, `Certificate` et 5 tests `ProdHaOverlayTopologyTests`.
  18. `b4c2be60` (`OPUS-025`, P2) : transaction OIDC stateless scellée en `AES-256-GCM` (`HKDF-SHA256` depuis `session_signing_key_file`, zéro `HashMap` RAM) dans `crates/unleash-web/src/auth/oidc_tx.rs`.
  19. `168dfc1f` (`OPUS-024`, P2) : jeton porteur 256 bits par lancement en mode loopback `none` (`unleash-web`, `--launch-token-file` `0600` dans `unleash-cli`, `webBridge.ts` + `RemoteAuthGate.tsx` + Vitest, scripts `tools/make/`, harnais E2E & docs).
  20. `e9cffbfe` (`OPUS-027`, P2, côté Unleash U-1..U-4) : `unleash worker mission` (`crates/unleash-cli/src/worker_mission.rs`, contrat 15/16 env `AIGUARD_*` fail-closed code `2`, supervision `unleashd` UDS privé `0700`, journalisation `guard_mode=broker_only` dans `/events`, tests unitaires + CLI + E2E `initial`/`resume` + export `VCS_REF -> UNLEASH_GIT_REVISION` dans `deploy/k8s/Dockerfile`). `U-5` (pont automatique `ActionBroker` `RequireApproval` → `POST /checkpoint` C12) reste un arbitrage de conception dédié, et les lots `ai-guard` (`G-1..G-3b`) / `ovtp-ops` (`O-1`) sont hors périmètre de ce dépôt.

## 2026-12-15T00:01:00..01:35:00+01:00 — Revue Indépendante, Durcissement & Portes Complètes (T6)

- **Revue indépendante en lecture seule** (subagent `research` `852e2de2-48be-42cf-b229-edc7bc7d0135` sur `frontier`) :
  - 20/20 items et invariants confirmés (`.github/workflows/` zéro diff, `INV-032`, `INV-046`, `INV-052`, `ADR-24`/`ADR-26`, zéro dérive `ts-rs`).
  - **1 blocage sécurité détecté sur `OPUS-189`** : contournement en 2 étapes `v1(S1, A) -> v2(S2, B) -> v3(S1, B)` (car `verify_secret_destination_binding` ne consultait que la version `expected`) + statut `locked` et portée `scope_kind/scope_id` dans `policies_secrets.rs`.
  - **Reproduit RED puis corrigé GREEN (`05785180`)** : `verify_secret_destination_binding` vérifie désormais tout l'historique `provider_profiles` de `profile_id` ; `tx_set_secret_reference` impose `status == "active"` et l'immutabilité complète `(namespace, purpose, target_kind, target_id, scope_kind, scope_id)` ; ajout de `enforce_zero_secret_env` dans `worker_mission.rs`, extension `--snapshot-dir` pour `OPUS-002`, rejet des rôles blancs pour `OPUS-102`, et résolution des lints Clippy pédantiques (`too_many_lines`, `match_same_arms`).
- **Synchronisation upstream** : fusion propre sans conflit de `origin/dev@920a38da` (PR #5 M58 v3) → `ced624b5`.
- **Portes locales complètes (100 % PASS post-fusion)** :
  - `cargo fmt --all -- --check` : PASS.
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` : PASS (`0` avertissement).
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked` : PASS (`0` avertissement).
  - `cargo deny --all-features check` : `advisories ok, bans ok, licenses ok, sources ok`.
  - `cargo test --workspace --all-features --locked` + `--doc` + tests binaires de fixture `--ignored` : **`2 804` tests PASS, `0` FAIL** (`2 428` crates `action-broker..store` + `376` `testkit`/`tui`/`update`/`web`/`--doc`/`--ignored` fixtures ; zéro test live).
  - GUI (`$UNLEASH_HOST_GUI_WORK_DIR/apps/gui-renderer`) : `format:check`, `typecheck`, `lint` (`0` warning), `vitest` (`75/75` fichiers, `589/589` tests), `vite build` (`0` warning), `git diff --exit-code src/generated src/generated-gui`.
  - Python & K8s : `unittest discover -s tools` (`93/93 OK`, `1 skipped`), `generate_sbom.py --root . --check-spdx --check` (`1 322/1 322`, `missing: 0`), `kubectl kustomize` (`dev`, `qa`, `prod-ha` : OK), `current_state.py --check`, `validate.py .` (`0 errors`).
  - `.github/workflows/` : **`0` diff** (8 invariants CI NAS préservés).
- **Suite** : push `feat/m63-opus55-remediation` + ouverture PR vers `dev` (`EN ATTENTE CI`, zéro attente passive).

## 2026-12-15T06:41:00..10:55:00+01:00 — CI NAS, Fusion PR #7, Publication OCI, Qualification K8s DEV/QA & Promotion `dev → main`

- **CI PR #7 (`feat/m63-opus55-remediation`)** :
  - Run #1 (`49432203321`) : `Dossier`, `GUI`, `cargo-deny` et `Rust (macos-latest)` PASS ; Clippy Ubuntu a signalé un import `render_macos_seatbelt_profile_with_program` inutilisé hors macOS dans `crates/unleash-process-host/src/isolation.rs:31`.
  - Correctif `962cbd444` (`#[cfg(any(target_os = "macos", test))]`) + sync `origin/dev` (PR #6 `059aa892`, PR #8 `417e77cb`) → `be2c64bf`.
  - Run #2 (`49481338938`, https://github.com/Needdoliprane/unleash/actions/runs/49481338938) : **5/5 PASS** (`Dossier`, `GUI`, `cargo-deny`, `Rust (ubuntu-latest)` 26m51s, `Rust (macos-latest)` 50m52s).
- **Fusion PR #7 & Nettoyage Git post-merge** :
  - `gh pr merge 7 --merge --delete-branch` → `dev@d3760d1fc020d008aa9d65e8f1dbadd9f6a37db9`.
  - Branche distante `origin/feat/m63-opus55-remediation` supprimée, branche locale `feat/m63-opus55-remediation` supprimée (`git branch -d`), `git worktree prune` effectué (`m63-opus55-remediation` absent de `git worktree list`), `git fetch --prune` exécuté. (Note SMB macOS : 25 fichiers `.claude/schemas/*.json` du répertoire résiduel restent en `Resource busy` côté serveur SMB hors index/worktree Git.)
  - `ci` (`49489606084`, https://github.com/Needdoliprane/unleash/actions/runs/49489606084) sur `dev@d3760d1f` : **5/5 PASS**.
- **Image OCI & Qualification Live K8s DEV + QA (`dev@642a153e`, incluant PR #7 M63 + PR #9 M74)** :
  - **`container-image` (`49499593672`, https://github.com/Needdoliprane/unleash/actions/runs/49499593672)** : **6/6 PASS** (`CI Gate (exact SHA)` 5/5 Ubuntu + macOS + GUI + cargo-deny + Dossier ; build `linux/amd64` Debian 13 Trixie sans `git`, SBOM + SLSA `mode=max` ; Docker Scout **`0C 0H 0M 0L`** pré- et post-push) → `docker.io/dolicorp/unleash:sha-642a153e@sha256:9bc2b9db74469addd14746088cdc8577496246eabc155b6a58c45d4eab67258d` et `ghcr.io/needdoliprane/unleash:sha-642a153e@sha256:9bc2b9db74469addd14746088cdc8577496246eabc155b6a58c45d4eab67258d`.
  - **Miroir bit-à-bit Harbor DEV** : `docker buildx imagetools create -t registry.k8s.home.arpa/dev/unleash:sha-642a153e docker.io/dolicorp/unleash@sha256:9bc2b9db74469addd14746088cdc8577496246eabc155b6a58c45d4eab67258d` (digest identique vérifié par `imagetools inspect`).
  - **Pins K8s** : `deploy/k8s/overlays/{dev,qa,prod-ha}/kustomization.yaml` épinglés sur `sha-642a153e@sha256:9bc2b9db74469addd14746088cdc8577496246eabc155b6a58c45d4eab67258d`, `kubectl kustomize` 3/3 OK, `unittest discover -s tools` `93/93 OK`.
  - **K8s DEV** (`kubectl --context dev apply -k deploy/k8s/overlays/dev` + `verify_k8s_unleash.py --env dev --expected-digest sha256:9bc2b9db…`) : **`10/10 + 10b PASS`** (`unleash-5d6f86997-bqkr9 -> unleash-5d6f86997-tzvp4`, OIDC PKCE S256 + `__Host-unleash_oidc_tx` OPUS-188 + stateless AES-256-GCM OPUS-025, RBAC `unleash-viewer` 403 OPUS-102, API/SQLite/NFS, SSE 79 ms, Logout, 0 fuite logs, survie hard-kill `--force --grace-period=0`).
  - **K8s QA** (`kubectl --context qa apply -k deploy/k8s/overlays/qa` + `verify_k8s_unleash.py --env qa --compare-dev --expected-digest sha256:9bc2b9db…`) : **`11/11 + 10b PASS`** (`unleash-6ffb79b8d9-jfdqc -> unleash-6ffb79b8d9-f5xjf`, 0 `imagePullSecret`, parité stricte `imageID` DEV == QA, CA distinctes, rejet strict cookie DEV sur QA `401`).
- **Résidus explicites hors périmètre M63** : `OPUS-027 U-5` (pont automatique `ActionBroker` `RequireApproval` → `POST /checkpoint` C12, arbitrage architecture dédié) + lots aval `ai-guard` (`G-1..G-3b`) et `ovtp-ops` (`O-1`).
- **Promotion** : `ci` (`49499593614`, tentative 2) **5/5 PASS** sur `dev@642a153e` ; pins K8s + `HANDOFF.md` + clôture `g0040` committés sur `dev`, poussés sur `origin/dev`, puis promus `--ff-only` vers `main` (**0 tag `v*`**).
