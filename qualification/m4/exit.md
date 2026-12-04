# M4 — Travail réel dans les dépôts Git et connaissance

Évaluation du jalon M4 (`F009` `knowledge-index`, `F010` `git-worktree-orchestrator`) sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (banc Docker Linux `unleash-bench-m4b-20261125`, schéma SQLite courant ADR-23 `CURRENT_SCHEMA_VERSION = 33`).

## Gates internes vérifiées (Docker `e39d2431`)

- **F009 — Moteur de connaissances, discovery et provenance (`REQ-KNOW-001`..`005`, `008`..`011`)** :
  - Visite de registre projet, pagination bornée par curseur, expiration explicite (`ResyncRequired`), lecture de reçu volumineux par blocs (`ReadArtifact`) et révocation d'accès (`t_f009_discovery_receipt_ipc` `11`, `t_f009_009_decision_preparation` `1`, `t_v1_store_2c`, `t_v1_ipc_3b_d`).
- **F010 — Worktrees isolés et intégration Git protégée (`REQ-GIT-001`, `003`, `004`, `006`, `009`, `011`, `012`)** :
  - Inventaire lecture seule, neutralisation des pilotes de filtre, blocage `blocked_target_checkout`, `FUN-008` (`t_audit_w1d_reliability`), préparation `ff_only` (`t_f010_prepare_integration_ipc`), et **renforcements Piste A (`e39d2431`)** : libération du bail après réconciliation d'`OutcomeUnknown` sur publication suivante (`t_a01_203_reconcile_outcome_unknown_integration_releases_lease_and_unblocks_next_publish`) et détection de course CAS pré-update (`t_a01_203_cas_pre_update_race_returns_target_moved_and_r4_desired_state_present`).

## Vérification Docker locale (`e39d2431`)

- **Rust workspace (`e39d2431`)** : `fmt --check`, `clippy -D warnings`, `doc -D warnings`, campagne **`1 893` passés, `0` échec, `82` ignorés** + `--ignored` fixture **`46` passés, `0` échec**.
- **Validation macOS ARM64** : dernière CI verte sur `776fe9b6` ; réexécution `Rust (macos-latest)` sur `e39d2431` attendue après poussée sur `dev`.

## Preuves réconciliées `EV-F009 / EV-F010` (`e39d2431`)

Réconciliées clause par clause sur `e39d2431d29cef6ea9af8c72117d8875360a1044` dans [qualification/evidence/](../evidence/) :

| Feature | `passed` | `partial` | `not_run` | `failed` | Total | Observations exactes (`e39d2431`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F009` (`knowledge-index`) | `0` | `9` | `3` | `0` | `12` | `0` `passed` : `EV-F009-005` reclassée `partial` (`R7-003`, `A06-004` : algorithme temporel de fraîcheur & redécouverte de clôture) ; `EV-F009-006,007,012` `not_run`. |
| `F010` (`git-worktree-orchestrator`) | `0` | `7` | `5` | `0` | `12` | `0` `passed` : `EV-F010-004` reclassée `partial` (`R7-004`, `A06-114` : déplacement externe de branches après `PrepareIntegration`) ; `EV-F010-009` enrichie Piste A (`t_a01_203_*`) ; `EV-F010-002,005,007,008,010` `not_run`. |
| **Total M4 (`2` features)** | **`0`** | **`16`** | **`8`** | **`0`** | **`24`** | **`0 failed`** ; `0` `passed`, `16` `partial`, `8` `not_run`. |

## Portes externes et limites explicites (`not_run` / ouverts)

1. **Témoins internes encore `not_run` (`8 / 24`)** : `EV-F009-006`, `EV-F009-007`, `EV-F009-012`, `EV-F010-002`, `EV-F010-005`, `EV-F010-007`, `EV-F010-008`, `EV-F010-010`, plus l'algorithme temporel complet de fraîcheur `T-F009-005` (`R7-003`, `A06-004`) et le déplacement externe de branches post-préparation `T-F010-004` (`R7-004`, `A06-114`).
2. **Matrice `EXT-OS` / `EXT-MODEL`** : réconciliation après crash FS sur `ext4` Ubuntu 24.04/26.04 LTS et macOS Apple Silicon (15–27), ainsi que les scénarios polyglottes `A, C..G, L` complets avec workers agents réels restent ouverts.
