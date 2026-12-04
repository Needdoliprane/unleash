# g0013-v1-closure — Clôture technique V1, polissage `revue-18.md` et réconciliation R7

- Statut : in_progress
- Demandé : 2026-12-04 par l'utilisateur ; outil : Antigravity
- Branche : `task/g0013-v1-closure` ; base : `dev@d5ed90abeade0ead80de0af2b4d9ca262c4f837e`
- Options : merge=oui, dry-run=non

## Objectif reformulé

Clôturer les défauts et écarts de parité identifiés lors de la phase de finition V1 (`JOURNEY-001`, `GUI-001`, `CSV-001` / `CSV-002`, `OLL-001`, `TUI-001` / `TUI-002`, `FIXTURE-001`, `GUARD-001` rattaché à `EXT-GUARD`), intégrer les corrections issues de la revue indépendante d'Astra 6.2 (`revue-18.md`), réconcilier honnêtement les `7` fiches `EV-*.json` sur-revendiquées (`11 passed / 208 partial / 21 not_run / 0 failed`), aligner `qualification/m2/exit.md`, `qualification/m6/exit.md`, `qualification/m7/exit.md` et `.claude/`, et valider le workspace combiné (GUI Renderer + banc Docker Rust complet + sondes Python).

## Rattachement

Programme : `g0000-v1` — Jalons impactés : `M2..M7` — Prérequis CI/Release : `dev@d5ed90ab` (`g0012-release-cicd`) — Invariants : `INV-001..INV-065` inchangés (`INV-012`, `INV-046`, `INV-048`, `INV-052`).

## Critères de terminé

- [x] **Clôture technique des parcours et sondes** : `JOURNEY-001` (neutralisation pré-start du worker admis lors d'annulation/pause dans `replay_driver.rs` & `mechanical_replay.rs`), `GUI-001` (conservation de `setupDraftRevision` sauvée avant `ValidateGuidedSetup` et blocage sur `formValidationError`), `CSV-001` / `CSV-002` (parité stricte RFC 4180 GUI `csvEditor.ts` + TUI `csv_repair.rs`), `OLL-001` (projection inventaire natif Ollama), `TUI-001` / `TUI-002` (multi-graphèmes UTF-8 et cadrage projet `Knowledge` palette + `'r'`), `FIXTURE-001` (`HostDropGuard` avec `OsProcessIdentity` sur tous les tests `TrackBHostLauncher`), `g0012-release-cicd` (`.github/workflows/release.yml` + `tools/release_bundle.py`), `GUARD-001` (`check_partner_decision_route.py` sous mandat `EXT-GUARD`), et portabilité + `README.md` des `9` scripts `qualification/probes/`.
- [x] **Réconciliation honnête `revue-18.md` (`11 passed / 208 partial / 21 not_run / 0 failed`)** : déclassement factuel des `7` fiches `EV-F003-004`, `EV-F012-004`, `EV-F012-005`, `EV-F012-010`, `EV-F017-001`, `EV-F017-002` (en conservant les 4 classes `EffectsClass::*` exercées pour `check_broker_evidence_scope.py` et en retirant `"direct adapter bypass fails"`) et `EV-F018-004`, avec mise à jour de `qualification/m2/exit.md`, `qualification/m6/exit.md`, `qualification/m7/exit.md` et `.claude/state/goals/`.
- [ ] **Validation combinée finale & intégration `dev`** : validation GUI Renderer (`format:check`, `typecheck`, `lint`, `test`, `build`) + banc Docker Rust complet (`fmt`, `clippy -D warnings`, `test --all-features`, `doc -D warnings`, suite `--ignored` fixture CI, `check_standalone_dependencies.py`, `check_terminal_fixture_teardown.py`) + dossier `validate.py`, puis intégration sur `dev` et observation de la CI `origin/dev`.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| closure-fixes | Correctifs `JOURNEY-001`, `GUI-001`, `CSV-001/002`, `OLL-001`, `TUI-001/002`, `FIXTURE-001`, `GUARD-001` | `.claude/worktrees/g0013-v1-closure` | `dev@d5ed90ab` | implementer | frontier | Vitest, probes Python, `t_journey_001_*` | done (`44e59d39`) |
| lot1-revue18-polish | Polissage `FIXTURE-001`, `TUI-002`, `GUI-001`, parité CSV TUI, sondes `qualification/probes/`, `cargo fmt` & Prettier | `.claude/worktrees/g0013-v1-closure` | `44e59d39` | implementer | frontier | Prettier/Vitest/Probes/Docker `fmt` | done (`e19fd9a4`) |
| lot2-ev-dossier-sync | Réconciliation `7` `EV-*.json` (`revue-18.md`), `m2`/`m6`/`m7/exit.md`, fiches `.claude/state/goals/`, `sync`/`index`/`current_state`/`regen`/`validate` | `.claude/worktrees/g0013-v1-closure` | `e19fd9a4` | implementer | strong | `validate.py`, `generate_sbom.py --check`, `unittest` | in_progress |
| lot3-combined-validation | Validation combinée GUI APFS + banc Docker Rust complet + sondes Linux + zéro dérive `ts-rs` | Banc Docker + `/tmp/unleash-g0013-gui` | lot2 | verifier | standard | Gates GUI + Docker Rust + sondes | pending |

## Actions de clôture ouvertes

Réconciliation `revue-18.md` + clôture technique `g0013-v1-closure` (`11 passed, 208 partial, 21 not_run, 0 failed`) dans [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md#bilan-consolidé-des-240-preuves-qualificationevidenceev-json-e39d2431--réconciliation-revue-18md--g0013-v1-closure). Reste avant clôture du goal `g0013-v1-closure` :

| Étape | État | Action attendue |
| --- | --- | --- |
| Validation combinée Lot 3 & intégration `dev` | En cours | Exécuter la passe combinée GUI + banc Docker Rust complet sur `task/g0013-v1-closure`, intégrer sur `dev`, pousser `origin/dev` et observer la CI multiplateforme verte. |

## Résultat

En cours sur `task/g0013-v1-closure` (Lot 1 committé jusqu'à `e19fd9a4`, Lot 2 en validation, Lot 3 à suivre). Voir [journal.md](journal.md).
