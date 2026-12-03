# g0010-aifm-worker-pull — Tranche 1 & Tranche 2 : Pull, claim-start atomique et revue opt-in worker AIFM C12 (`ADR-24`)

- Statut : done
- Demandé : 2026-12-02T21:12:42Z par l'utilisateur (Tranche 2 + Zéro-Drift : 2026-12-03) ; outil : Antigravity
- Branche : task/g0010-aifm-worker-pull/slice2 ; base : dev@04e09bd1
- Options : merge=non, dry-run=non

## Objectif reformulé

Livrer la Tranche 2 & Zéro-Drift de l'intégration opt-in AIFM C12 (`crates/unleash-aifm-bootstrap` + `crates/unleash-cli`) en préservant à 100 % le fonctionnement autonome par défaut d'Unleash (`unleashd`, `unleash-client`, `unleash-tui`, `unleash-gui` sans dépendance `unleash-aifm-bootstrap`), en corrigeant les deux écarts Tranche 1 (`chars().count() <= 256` pour `published_by`/`instance_id` et horloge déterministe `t_g0010_10` partie C sur macOS), en ajoutant la relecture dynamique du jeton porteur projeté à chaque `POST`, la consommation atomique `/claim-start` (`emit_once`) avec journal verrouillé `flock`/`0600` et démarrage unique `CreateRun`/`StartRun` épinglé, `review-context` + `review-report` + réconciliation `/review-report/read`, la gouvernance `.claude/` complète (13 schémas + exemples, `ADR-24`, `specs/aifm-worker-pull.md`, `slice2-handoff.md`) et la qualification E2E Docker.

## Rattachement

Jalon : Hors-série (post-M7 / pré-V1 opt-in AIFM) — Décision : ADR-24 (`proposé`) — Spécification : `.claude/specs/aifm-worker-pull.md` — Schémas : `.claude/schemas/aifm-worker-*.v1.schema.json` — Invariants : INV-001..INV-065 inchangés (notamment INV-046, INV-052)

## Critères de terminé

- [x] `cargo +1.94.1 fmt --all -- --check` → exit 0 dans le banc Docker `unleash-bench-m4b-20261125`
- [x] `cargo +1.94.1 clippy --workspace --all-targets --all-features --locked --offline -- -D warnings` → exit 0
- [x] `RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --workspace --no-deps --locked --offline` → exit 0
- [x] `cargo +1.94.1 test -p unleash-aifm-bootstrap -p unleash-cli --all-features --locked --offline` → `80 passed, 0 failed` (`21` `unleash-aifm-bootstrap` + `59` `unleash-cli` dont `t_v1_parity_58_groups`)
- [x] `cargo +1.94.1 test -p unleash-daemon --test t_g0010_aifm_worker_pull --test t_f001_008_rust_boundaries_no_claude_writes --all-features --locked --offline` → `15/15 passed` (+ `2 ignored`) et `1/1` frontières
- [x] `UNLEASH_TEST_CLI_BIN=/cargo-target/aifm2/debug/unleash cargo +1.94.1 test -p unleash-daemon --test t_g0010_aifm_worker_pull --all-features --locked --offline -- --ignored` → `2/2 passed` (`t_g0010_cli_binary_entrypoint_abc_v7_and_v8_pinning` & `t_g0010_cli_binary_tranche2_claim_start_run_and_resume_review`)
- [x] `cargo +1.94.1 test --workspace --all-features --locked --offline --no-fail-fast -- --test-threads=4` → `1781 passed, 0 failed, 80 ignored` (`248` suites)
- [x] `python3 -B tools/generate_sbom.py --check` & `python3 -B tools/test_sbom.py` → à jour (`12/12` OK)
- [x] `uv run --offline --no-project --with jsonschema python3 -B tools/design-package/validate.py .` → `0 errors, 0 warnings` (`41` schémas, `82` documents valides, `33/33` `unittest`) & `current_state.py .` à jour

## Hors périmètre

- Finalisation côté AI-Guard / infrastructure Pod : façade HTTPS privée du gateway, exécuteur Kubernetes Job/Pod (gVisor `J05`, `--data-root >= 1 GiB`, `automountServiceAccountToken: false`, projection `audience: "aifm-c12"`, enrôlement par Pod UID) et qualification croisée sur infrastructure commune contre PostgreSQL 17.12 + `ovpt-aifm`.
- Intégration réseau obligatoire d'AIFM ou AI-Guard dans le démarrage par défaut d'`unleashd`, `unleash`, `unleash-tui` et `unleash-gui`.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| slice1 | Tranche 1 bootstrap opt-in, CLI `worker bootstrap`, `t_g0010_01..11`, 6 schémas + exemples | `.claude/worktrees/g0010-aifm-worker-pull` | — | implementer | frontier | Docker `fmt`, `clippy`, `doc`, `test --workspace`, `validate.py` | done |
| slice2 | Tranche 2 & zéro-drift (`ovpt-aifm@a89cd6e1`) : correctifs `wire.rs`/`t_g0010_10`, rotation Bearer, `claim-start` atomique + `CreateRun`/`StartRun`, `review-context`/`review-report`/`--resume-review`, 7 schémas + exemples, `slice2-handoff.md` | `.claude/worktrees/g0010-aifm-slice2` | slice1 | implementer | frontier | Docker `fmt`, `clippy`, `doc`, `unleash-aifm-bootstrap` (`21/21`), `unleash-cli` (`59/59`), `t_g0010` (`15/15` + `2/2` CLI), `test --workspace -- --test-threads=4` (`1781/1781`), `validate.py`, `generate_sbom.py --check` | done |

## Résultat

Tranches 1 & 2 livrées sur `task/g0010-aifm-worker-pull/slice2` (base `04e09bd1`), alignées sans dérive sur `/Volumes/personal_folder/ovpt-aifm@a89cd6e1` :
- **Correctifs Tranche 1** : `crates/unleash-aifm-bootstrap/src/wire.rs` contrôle `published_by` et `instance_id` en caractères Unicode (`chars().count() <= 256`) ; `t_g0010_10` partie C capture `now` après `start_in_proc_daemon()` avec `clock_override` sur le mock afin d'éliminer la course d'horloge macOS CI #17.
- **Tranche 2 bibliothèque & CLI opt-in** : `config.rs`/`client.rs` relisent `bearer_token_path` à chaque `POST` HTTPS avec confinement (`openat2` `BENEATH|NO_XDEV|NO_MAGICLINKS` sous Linux sans `unsafe`, `(st_dev, st_ino)` canonique ailleurs) et `Zeroizing<String>` ; `journal.rs` & `runner.rs` implémentent `flock`/`0600`, relecture fraîche daemon pré-`claim-start`, `emit_once` -> unique `AssignMission`/`CreateRun` épinglé (`abc@7` même après `abc@8`)/`StartRun`, `UncertainStartState` (`CliExit::Unknown = 7`), `review-context` (`task_digest` JSON ASCII canonique) et réconciliation durable `review-report` / `/review-report/read`. `unleash worker bootstrap` conserve 100 % son contrat Tranche 1 (`business_runs_started = 0`), complété par `unleash worker claim-start` et `unleash worker run [--review-report-file | --resume-review]`.
- **Gouvernance & qualification** : `ADR-24-aifm-worker-pull.md`, `.claude/specs/aifm-worker-pull.md`, `.claude/schemas/aifm-worker-mission-error.v1.schema.json`, 7 nouveaux schémas fermés + 7 exemples `.claude/examples/aifm-worker-*.json`, `qualification/aifm/slice2-handoff.md` et `tools/design-package/validate.py` (`41` schémas, `82` documents, `0 errors, 0 warnings`).
