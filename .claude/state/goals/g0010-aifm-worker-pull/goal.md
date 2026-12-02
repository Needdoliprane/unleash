# g0010-aifm-worker-pull — Tranche 1 : Bootstrap opt-in worker AIFM C12 (ADR-24)

- Statut : in_progress
- Demandé : 2026-12-02T21:12:42Z par l'utilisateur ; outil : Antigravity
- Branche : task/g0010-aifm-worker-pull/slice1 ; base : dev@2cc63595453d02f26cd0a8c17d5e8a61de40f295
- Options : merge=non, dry-run=non

## Objectif reformulé

Livrer la tranche 1 du bootstrap worker AIFM C12 strictement opt-in (`unleash worker bootstrap --aifm-config <chemin>`) dans la nouvelle crate `crates/unleash-aifm-bootstrap` sans modifier le fonctionnement 100 % autonome par défaut de `unleashd`, `unleash`, `unleash-tui` et `unleash-gui`, avec séparation stricte entre confiance d'installation et mission attribuée, épinglage `abc@7`/`abc@8`, reprise sur perte de réponse (`/acknowledgement`), gouvernance `.claude/` complète (ADR-24, spécification, 6 schémas Draft 2020-12, 6 exemples) et qualification E2E Docker.

## Rattachement

Jalon : Hors-série (post-M7 / pré-V1 opt-in AIFM) — Décision : ADR-24 (`proposé`) — Spécification : `.claude/specs/aifm-worker-pull.md` — Schémas : `.claude/schemas/aifm-worker-*.v1.schema.json` — Invariants : INV-001..INV-065 inchangés (notamment INV-046, INV-052)

## Critères de terminé

- [ ] `cargo +1.94.1 fmt --all -- --check` → exit 0 dans le banc Docker `shared`
- [ ] `cargo +1.94.1 clippy --workspace --all-targets --all-features --locked --offline -- -D warnings` → exit 0
- [ ] `RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --workspace --no-deps --locked --offline` → exit 0
- [ ] `cargo +1.94.1 test -p unleash-aifm-bootstrap -p unleash-cli --all-features --locked --offline` → 100 % passed
- [ ] `cargo +1.94.1 test -p unleash-daemon --test t_g0010_aifm_worker_pull --test t_f001_008_rust_boundaries_no_claude_writes --all-features --locked --offline` → 9/9 + frontières passed
- [ ] `python3 -B tools/generate_sbom.py --check` & `python3 -B tools/test_sbom.py` → passed
- [ ] `uv run --offline --no-project --with jsonschema python3 tools/design-package/validate.py .` → `0 errors, 0 warnings` & `current_state.py . --check` → exit 0

## Hors périmètre

- Démarrage automatique métier `CreateRun`/`StartRun` sur endpoint `POST /internal/v1/worker-missions/claim-start` (en attente de livraison côté serveur AIFM et contrat métier v2 `role`/`goal`/`inputs`/`tools`/`budget`/`deadline`).
- Intégration réseau obligatoire d'AIFM ou AI-Guard dans le démarrage par défaut d'`unleashd`, `unleash`, `unleash-tui` et `unleash-gui`.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| slice1 | Crate `unleash-aifm-bootstrap`, CLI `worker bootstrap`, tests E2E `t_g0010_*`, ADR-24, spec, 6 schémas + exemples, SBOM et remise | `.claude/worktrees/g0010-aifm-worker-pull` | — | implementer | frontier | Docker `fmt`, `clippy --workspace`, `doc`, `test`, `validate.py`, `generate_sbom.py --check` | in_progress |

### Actions de clôture ouvertes

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| Qualification banc Docker `shared` (`aifm1`) | Exécution complète `fmt`, `clippy --workspace`, `doc`, `test`, `t_g0010_01..09`, `t_f001_008`, `SBOM`, `validate.py` verts sur le commit final | Sous-agent Tranche 1 |
| Clôture AIFM/AI-Guard (`claim-start`, contrat v2) | Endpoint `/internal/v1/worker-missions/claim-start`, mandat métier fermé v2, vérificateur Pod UID réel | Équipes AIFM & AI-Guard (`qualification/aifm/slice1-handoff.md`) |

## Résultat

En cours de finalisation et vérification finale sur le banc Docker `shared`.
