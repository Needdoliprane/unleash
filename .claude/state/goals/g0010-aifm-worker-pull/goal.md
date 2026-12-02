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
- [x] `RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --workspace --no-deps --locked --offline` → exit 0 (23 crates)
- [x] `cargo +1.94.1 test -p unleash-aifm-bootstrap -p unleash-cli --all-features --locked --offline` → `65 passed, 0 failed` (`7` `unleash-aifm-bootstrap` + `58` `unleash-cli` dont `t_v1_parity_58_groups`)
- [x] `cargo +1.94.1 test -p unleash-daemon --test t_g0010_aifm_worker_pull --test t_f001_008_rust_boundaries_no_claude_writes --all-features --locked --offline` → `9/9 passed` + `1/1` frontières
- [x] `cargo +1.94.1 test --workspace --all-features --locked --offline --no-fail-fast` → `1696 passed, 0 failed, 77 ignored` (`242` suites)
- [x] `python3 -B tools/generate_sbom.py --check` & `python3 -B tools/test_sbom.py` → `1135` composants CycloneDX 1.5, `12/12` OK
- [x] `uv run --offline --no-project --with jsonschema python3 tools/design-package/validate.py .` → `0 errors, 0 warnings` (`34` schémas, `75` documents valides, `33/33` `unittest`) & `current_state.py . --check` → exit 0

## Hors périmètre

- Démarrage automatique métier `CreateRun`/`StartRun` sur endpoint `POST /internal/v1/worker-missions/claim-start` (en attente de livraison côté serveur AIFM et contrat métier v2 `role`/`goal`/`inputs`/`tools`/`budget`/`deadline`).
- Intégration réseau obligatoire d'AIFM ou AI-Guard dans le démarrage par défaut d'`unleashd`, `unleash`, `unleash-tui` et `unleash-gui`.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| slice1 | Crate `unleash-aifm-bootstrap`, CLI `worker bootstrap`, tests E2E `t_g0010_*`, ADR-24, spec, 6 schémas + exemples, SBOM et remise | `.claude/worktrees/g0010-aifm-worker-pull` | — | implementer | frontier | Docker `fmt`, `clippy --workspace`, `doc`, `test --workspace`, `t_g0010_01..09`, `validate.py`, `generate_sbom.py --check` | done |

## Résultat

Tranche 1 livrée sur `task/g0010-aifm-worker-pull/slice1` (base `dev@2cc63595453d02f26cd0a8c17d5e8a61de40f295`, code qualifié au commit `0f1c4602979e6217ffe71593743510f9ee899468`) :
- Crate `crates/unleash-aifm-bootstrap` (`config.rs`, `wire.rs`, `client.rs`, `bootstrap.rs`, `error.rs`, `lib.rs`, `7` tests unitaires) + sous-commande optionnelle `unleash worker bootstrap --aifm-config <chemin> [--json]` (`crates/unleash-cli/src/worker_bootstrap.rs`), sans aucune dépendance sur `rusqlite`, `unleash-store` ou `unleash-daemon` et sans aucun appel réseau ni exigence AIFM/AI-Guard par défaut.
- Suite E2E `crates/unleash-daemon/tests/t_g0010_aifm_worker_pull.rs` (`9/9 passed`) sur double HTTPS `mTLS` (`tokio-rustls`) fidèle à `ovpt-aifm/infra/orchestration/{worker_http.py,missions.py}`, vrai `unleashd` et vrai binaire `unleash`.
- Gouvernance R7 mise à jour : `ADR-24-aifm-worker-pull.md` (`proposé`) + index, `.claude/specs/aifm-worker-pull.md`, `.claude/README.md`, `.claude/architecture/rust-workspace.md`, `6` schémas Draft 2020-12 fermés + `6` exemples `.claude/examples/aifm-worker-*.json`, `qualification/aifm/slice1-handoff.md` et SBOM CycloneDX 1.5 (`1135` composants).
- Vérifications Docker `shared` (`unleash-bench-m4b-20261125`, `CARGO_HOME=/cargo-home/unleash-f002-mysql-locked/cargo-home`) : `fmt`, `clippy --workspace`, `doc --workspace`, `unleash-aifm-bootstrap` (`7/7`), `unleash-cli` (`58/58`), `t_f001_008` (`1/1`), `t_g0010` (`9/9`) et `cargo test --workspace` (`1696 passed, 0 failed, 77 ignored` sur `242` suites) verts à `exit 0`.
