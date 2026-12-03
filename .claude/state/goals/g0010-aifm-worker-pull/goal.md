# g0010-aifm-worker-pull — Tranche 1 : Bootstrap opt-in worker AIFM C12 (ADR-24)

- Statut : done
- Demandé : 2026-12-02T21:12:42Z par l'utilisateur ; outil : Antigravity
- Branche : task/g0010-aifm-worker-pull/slice1 ; base : dev@2cc63595453d02f26cd0a8c17d5e8a61de40f295
- Options : merge=non, dry-run=non

## Objectif reformulé

Livrer la tranche 1 du bootstrap worker AIFM C12 strictement opt-in (`unleash worker bootstrap --aifm-config <chemin>`) dans la nouvelle crate `crates/unleash-aifm-bootstrap` sans modifier le fonctionnement 100 % autonome par défaut de `unleashd`, `unleash`, `unleash-tui` et `unleash-gui`, avec séparation stricte entre confiance d'installation et mission attribuée, épinglage `abc@7`/`abc@8`, reprise sur perte de réponse (`/acknowledgement`), gouvernance `.claude/` complète (ADR-24, spécification, 6 schémas Draft 2020-12, 6 exemples) et qualification E2E Docker.

## Rattachement

Jalon : Hors-série (post-M7 / pré-V1 opt-in AIFM) — Décision : ADR-24 (`proposé`) — Spécification : `.claude/specs/aifm-worker-pull.md` — Schémas : `.claude/schemas/aifm-worker-*.v1.schema.json` — Invariants : INV-001..INV-065 inchangés (notamment INV-046, INV-052)

## Critères de terminé

- [x] `cargo +1.94.1 fmt --all -- --check` → exit 0 dans le banc Docker `shared`
- [x] `cargo +1.94.1 clippy --workspace --all-targets --all-features --locked --offline -- -D warnings` → exit 0 (`unleash-gui` avec renderer construit)
- [x] `RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --workspace --no-deps --locked --offline` → exit 0 (`21` crates du workspace)
- [x] `cargo +1.94.1 test -p unleash-aifm-bootstrap -p unleash-cli --all-features --locked --offline` → `72 passed, 0 failed` (`14` `unleash-aifm-bootstrap` + `58` `unleash-cli` dont `t_v1_parity_58_groups`)
- [x] `cargo +1.94.1 test -p unleash-daemon --test t_g0010_aifm_worker_pull --test t_f001_008_rust_boundaries_no_claude_writes --all-features --locked --offline` → `11/11 passed` (+ `1 ignored`) et `1/1` frontières
- [x] `UNLEASH_TEST_CLI_BIN=/cargo-target/debug/unleash cargo +1.94.1 test -p unleash-daemon --test t_g0010_aifm_worker_pull --all-features --locked --offline -- --ignored` → `1/1 passed` (`t_g0010_cli_binary_entrypoint_abc_v7_and_v8_pinning`)
- [x] `cargo +1.94.1 test --workspace --all-features --locked --offline --no-fail-fast` → `1705 passed, 0 failed, 78 ignored` (`242` suites)
- [x] `pnpm --dir apps/gui-renderer` (`install --frozen-lockfile --offline`, `typecheck`, `lint`, `test`, `build`) → `11` fichiers, `81/81` tests, exit 0
- [x] `python3 -B tools/generate_sbom.py --check` & `python3 -B tools/test_sbom.py` → `1135` composants CycloneDX 1.5, `12/12` OK
- [x] `uv run --offline --no-project --with jsonschema python3 tools/design-package/validate.py .` → `0 errors, 0 warnings` (`34` schémas, `75` documents valides, `33/33` `unittest`) & `current_state.py . --check` → exit 0

## Hors périmètre

- Intégration côté Unleash du parcours post-acquittement (`POST /internal/v1/worker-missions/claim-start`, `review-context`, `review-report` — déjà livrés côté `ovpt-aifm` dans `worker_http.py`, `review_report.py` et `002_missions.sql`) et démarrage automatique `CreateRun`/`StartRun`, reportés à la tranche 2.
- Finalisation côté AI-Guard / infrastructure Pod : façade HTTPS privée du gateway, exécuteur Kubernetes Job/Pod (gVisor `J05`, `--data-root >= 1 GiB`, `automountServiceAccountToken: false`, projection `audience: "aifm-c12"`, enrôlement par Pod UID) et qualification croisée sur infrastructure commune.
- Intégration réseau obligatoire d'AIFM ou AI-Guard dans le démarrage par défaut d'`unleashd`, `unleash`, `unleash-tui` et `unleash-gui`.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| slice1 | Crate `unleash-aifm-bootstrap`, CLI `worker bootstrap`, tests E2E `t_g0010_*`, ADR-24, spec, 6 schémas + exemples, SBOM et remise | `.claude/worktrees/g0010-aifm-worker-pull` | — | implementer | frontier | Docker `fmt`, `clippy --workspace`, `doc`, `test --workspace`, `t_g0010_01..11`, fixture `UNLEASH_TEST_CLI_BIN`, `validate.py`, `generate_sbom.py --check` | done |

## Résultat

Tranche 1 livrée sur `task/g0010-aifm-worker-pull/slice1` (base `dev@2cc63595453d02f26cd0a8c17d5e8a61de40f295`, code qualifié au commit `3fd86918a3c38761bc5fd2f75e7a8bab7bbc42fe`) :
- Crate `crates/unleash-aifm-bootstrap` (`config.rs`, `wire.rs`, `client.rs`, `bootstrap.rs`, `error.rs`, `lib.rs`, `14` tests unitaires) + sous-commande optionnelle `unleash worker bootstrap --aifm-config <chemin> [--json]` (`crates/unleash-cli/src/worker_bootstrap.rs`), sans aucune dépendance sur `rusqlite`, `unleash-store` ou `unleash-daemon` et sans aucun appel réseau ni exigence AIFM/AI-Guard par défaut.
- Durcissement post-revue appliqué : `fstat` avant lecture sur clé privée et jeton Bearer (`mode & 0o027 == 0`), refus des caractères de contrôle ASCII dans le jeton, `O_NOFOLLOW` + `fstat` UID/`0600`/`<= 64 KiB` avant lecture de `state_file_path`, `HeaderValue::set_sensitive(true)` + expurgation complète des erreurs de chunks, gestion des corps d'erreur vides, `503` réessayable limité à `MISSION_UNAVAILABLE` / `retryable: true`, sonde `/acknowledgement` prioritaire si `ack_dispatched && !ack_confirmed`, rejeu `/acknowledge` pré-commit distinct de `max_503_retries` et validation `1..=512` sur `issuer`/`subject`.
- Suite E2E `crates/unleash-daemon/tests/t_g0010_aifm_worker_pull.rs` (`11/11 passed` par défaut + `1/1` test de fixture binaire `#[ignore]` avec `UNLEASH_TEST_CLI_BIN` selon `RETEX-002`) sur double HTTPS `mTLS` (`tokio-rustls`) fidèle à `ovpt-aifm/infra/orchestration/{worker_http.py,missions.py}` et vrai daemon `unleashd`.
- Gouvernance R7 mise à jour : `ADR-24-aifm-worker-pull.md` (`proposé`) + index, `.claude/specs/aifm-worker-pull.md`, `.claude/README.md`, `.claude/architecture/rust-workspace.md`, `6` schémas Draft 2020-12 fermés + `6` exemples `.claude/examples/aifm-worker-*.json`, `qualification/aifm/slice1-handoff.md` et SBOM CycloneDX 1.5 (`1135` composants).
- Vérifications Docker `shared` (`unleash-bench-m4b-20261125`, `CARGO_HOME=/cargo-home/unleash-f002-mysql-locked/cargo-home`) : `fmt`, `clippy --workspace`, `doc --workspace`, `unleash-aifm-bootstrap` (`14/14`), `unleash-cli` (`58/58`), `t_f001_008` (`1/1`), `t_g0010` (`11/11` + `1/1` fixture CLI) et `cargo test --workspace` (`1705 passed, 0 failed, 78 ignored` sur `242` suites) verts à `exit 0`.
