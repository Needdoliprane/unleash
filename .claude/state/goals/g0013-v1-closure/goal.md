# g0013-v1-closure — Clôture technique V1, polissage `revue-18.md` et réconciliation R7

- Statut : done
- Demandé : 2026-12-04 par l'utilisateur ; outil : Antigravity
- Branche : `task/g0013-v1-closure` ; base : `dev@d5ed90abeade0ead80de0af2b4d9ca262c4f837e`
- Options : merge=oui, dry-run=non

## Objectif reformulé

Clôturer les défauts et écarts de parité identifiés lors de la phase de finition V1 (`JOURNEY-001`, `GUI-001`, `CSV-001` / `CSV-002`, `OLL-001`, `TUI-001` / `TUI-002`, `FIXTURE-001`, `GUARD-001` rattaché à `EXT-GUARD`), intégrer les corrections issues de la revue indépendante d'Astra 6.2 (`revue-18.md`), réconcilier honnêtement les `7` fiches `EV-*.json` sur-revendiquées (`11 passed / 208 partial / 21 not_run / 0 failed`), aligner `qualification/m2/exit.md`, `qualification/m6/exit.md`, `qualification/m7/exit.md` et `.claude/`, et valider le workspace combiné (GUI Renderer + banc Docker Rust complet + sondes Python).

## Rattachement

Programme : `g0000-v1` — Jalons impactés : `M2..M7` — Prérequis CI/Release : `dev@d5ed90ab` (`g0012-release-cicd`) — Invariants : `INV-001..INV-065` inchangés (`INV-012`, `INV-046`, `INV-048`, `INV-052`).

## Critères de terminé

- [x] **Clôture technique des parcours et sondes** : `JOURNEY-001` (neutralisation pré-start du worker admis lors d'annulation/pause dans `replay_driver.rs` & `mechanical_replay.rs`), `GUI-001` (conservation de `setupDraftRevision` sauvée avant `ValidateGuidedSetup` et blocage sur `formValidationError`), `CSV-001` / `CSV-002` (parité stricte RFC 4180 GUI `csvEditor.ts` + TUI `csv_repair.rs`), `OLL-001` (projection inventaire natif Ollama), `TUI-001` / `TUI-002` (multi-graphèmes UTF-8 et cadrage projet `Knowledge` palette + `'r'`), `FIXTURE-001` (`HostDropGuard` avec `OsProcessIdentity` sur tous les tests `TrackBHostLauncher`), `g0012-release-cicd` (`.github/workflows/release.yml` + `tools/release_bundle.py`), `GUARD-001` (`check_partner_decision_route.py` sous mandat `EXT-GUARD` + mandat complet V1 remis à l'utilisateur), et portabilité + `README.md` des `9` scripts `qualification/probes/`.
- [x] **Réconciliation honnête `revue-18.md` (`11 passed / 208 partial / 21 not_run / 0 failed`)** : déclassement factuel des `7` fiches `EV-F003-004`, `EV-F012-004`, `EV-F012-005`, `EV-F012-010`, `EV-F017-001`, `EV-F017-002` (en conservant les 4 classes `EffectsClass::*` exercées pour `check_broker_evidence_scope.py` et en retirant `"direct adapter bypass fails"`) et `EV-F018-004`, avec mise à jour de `qualification/m2/exit.md`, `qualification/m6/exit.md`, `qualification/m7/exit.md` et `.claude/state/goals/`.
- [x] **Validation combinée finale & double revue indépendante (`2/2 APPROUVER`)** : GUI Renderer (`format:check`, `typecheck`, `lint`, `119/119` Vitest, `build`, zéro dérive `ts-rs`), banc Docker Rust complet (`fmt`, `clippy -D warnings`, `1 920/1 920` tests `--all-features`, `doc -D warnings`, `46/46` fixtures `--ignored` CI, `cargo-deny check`, sondes `check_broker_evidence_scope.py`, `check_standalone_dependencies.py`, `check_terminal_fixture_teardown.py`, `check_partner_decision_route.py` skipped sans `AI_GUARD_REPOSITORY`), `tools/test_*.py` (`30/30`), `tools/design-package` (`33/33`), `generate_sbom.py --check`, `validate.py` (`0 errors, 0 warnings`), et double revue indépendante (`445e30cd` + `8798cada` = `2/2 APPROUVER`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| closure-fixes | Correctifs `JOURNEY-001`, `GUI-001`, `CSV-001/002`, `OLL-001`, `TUI-001/002`, `FIXTURE-001`, `GUARD-001`, flakes CI macOS | `.claude/worktrees/g0013-v1-closure` | `dev@d5ed90ab` | implementer | frontier | Vitest, probes Python, `t_journey_001_*`, `reproduce_cancel_race.py` (10/10) | done (`44e59d39`) |
| lot1-revue18-polish | Polissage `FIXTURE-001`, `TUI-002`, `GUI-001`, parité CSV TUI, sondes `qualification/probes/`, `cargo fmt` & Prettier | `.claude/worktrees/g0013-v1-closure` | `44e59d39` | implementer | frontier | Prettier/Vitest/Probes/Docker `fmt` | done (`e19fd9a4`) |
| lot2-ev-dossier-sync | Réconciliation `7` `EV-*.json` (`revue-18.md`), `m2`/`m6`/`m7/exit.md`, fiches `.claude/state/goals/`, `sync`/`index`/`current_state`/`regen`/`validate` | `.claude/worktrees/g0013-v1-closure` | `e19fd9a4` | implementer | strong | `validate.py` (`0 errors, 0 warnings`), `generate_sbom.py --check`, `unittest` | done (`4aca3be4`) |
| lot3-combined-validation | Validation combinée GUI APFS + banc Docker Rust complet + sondes Linux + zéro dérive `ts-rs` + double revue indépendante | Banc Docker + `/tmp/unleash-g0013-gui` | lot2 | verifier | standard | Gates GUI (119/119) + Docker Rust (1920/1920 + 46/46) + `2/2 APPROUVER` | done |

## Actions de clôture ouvertes

Réconciliation `revue-18.md` + clôture technique `g0013-v1-closure` (`11 passed, 208 partial, 21 not_run, 0 failed`) consignée dans [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md#bilan-consolidé-des-240-preuves-qualificationevidenceev-json-e39d2431--réconciliation-revue-18md--g0013-v1-closure). Les portes externes (`EXT-GUARD`, `EXT-MODEL`, `EXT-MODEL-LOCAL`, `EXT-DOC`, `EXT-BROWSER`, `EXT-OS`, `EXT-DIST`, `EXT-OSS`, `GATE-GUIDED`) restent suivies dans `g0000-v1` ; le mandat technique complet V1 AI-Guard (`MANDAT-AI-GUARD-V1.md`) est livré à l'utilisateur.

## Résultat

Clôturé avec double revue indépendante (`2/2 APPROUVER`), intégré sur `dev` et poussé sur `origin/dev`. Voir [journal.md](journal.md).
