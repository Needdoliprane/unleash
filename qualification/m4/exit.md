# M4 — Travail réel dans les dépôts Git et connaissance

Évaluation du jalon M4 (`F009` `knowledge-index`, `F010` `git-worktree-orchestrator`) sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (banc Docker Linux `pub16`, schéma SQLite courant ADR-23 `CURRENT_SCHEMA_VERSION = 33`).

## Gates internes vérifiées (Docker `pub16` sur `d68ec0ff`)

- **F009 — Moteur de connaissances, discovery et provenance (`REQ-KNOW-001`..`005`, `008`..`011`)** :
  - Visite de registre projet, pagination bornée par curseur, expiration explicite (`ResyncRequired`), lecture de reçu volumineux par blocs (`ReadArtifact`) et révocation d'accès (`t_f009_discovery_receipt_ipc` `11` passés sur UDS, `t_f009_009_decision_preparation` `1`).
  - `9` opérations de connaissance et d'indexation (`AttachDiscoveryReceipt`, `RequestDependency`, `RebuildIndex`, `SearchKnowledge`, `ListDependencies`, `ListWorkspaces` et gardes de fraîcheur) vérifiées dans [`t_v1_store_2c.rs`](../../crates/unleash-store/tests/t_v1_store_2c.rs) (`8` tests), [`t_v1_ipc_3b_d.rs`](../../crates/unleash-daemon/tests/t_v1_ipc_3b_d.rs) (`7` tests sur vrai socket Unix), [`t_audit_w2a_intent_compiler.rs`](../../crates/unleash-daemon/tests/t_audit_w2a_intent_compiler.rs) et [`t_audit_w2c_worker_contracts.rs`](../../crates/unleash-daemon/tests/t_audit_w2c_worker_contracts.rs).
- **F010 — Worktrees isolés et intégration Git protégée (`REQ-GIT-001`, `003`, `004`, `006`, `009`, `011`, `012`)** :
  - Inventaire lecture seule sans altération du worktree dirty, neutralisation des pilotes de filtre, scanning nul-terminé et blocage Q-10 d'une cible déjà en checkout (`blocked_target_checkout` dans `git_inspector::tests` + `worktree_inventory::tests` `unleash_daemon`, `worktrees::tests` `unleash_protocol`, `t_f010_list_worktrees_ipc` `2` passés).
  - Remédiation `FUN-008` (`GetWorkspaceDiff`) dans [`t_audit_w1d_reliability.rs`](../../crates/unleash-daemon/tests/t_audit_w1d_reliability.rs) : distinction stricte entre diff propre vide, diff tronqué/non tronqué, référence Git absente/en échec et timeout.
  - Préparation `ff_only`, arbitrage CAS à deux concurrents sans écrasement de cible avancée et conservation d'issue inconnue sans retry automatique (`t_f010_prepare_integration_ipc` `3`, `t_f010_integration_candidate_store` `3`, `t_v1_store_2c`, `t_v1_ipc_3b_d`).

## Vérification Docker locale (`d68ec0ff`)

- **Rust workspace (`pub16`)** : `fmt --check`, `clippy -D warnings`, `doc -D warnings` et campagne `1 769 passed, 0 failed, 79 ignored` + `--ignored` (`44 passed, 0 failed`), incluant l'ensemble des suites Store et Daemon F009/F010/W1D/W2A/W2C ci-dessus.
- **Validation macOS ARM64** : dernière CI verte sur `776fe9b6` ; réexécution `Rust (macos-latest)` et `cargo-deny` attendue après intégration sur `dev`.

## Preuves réconciliées `EV-F009 / EV-F010` (`DOC-001` / `DOC-003`)

Réconciliées sémantiquement sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` dans [qualification/evidence/](../evidence/) :

| Feature | `passed` | `partial` | `not_run` | `failed` | Total | Observations exactes (`d68ec0ff`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F009` (`knowledge-index`) | `1` | `8` | `3` | `0` | `12` | `EV-F009-005 passed` ; `001..004, 008..011 partial` (Store 2C / IPC 3B-D / W2A / W2C) ; `EV-F009-006,007,012 not_run`. |
| `F010` (`git-worktree-orchestrator`) | `1` | `6` | `5` | `0` | `12` | `EV-F010-004 passed` (`PrepareIntegration` CAS/reopen) ; `001,003,006,009,011,012 partial` (dont `001` avec `FUN-008` `t_audit_w1d_reliability` ; `EXT-OS` sur `001,006,012`) ; `EV-F010-002,005,007,008,010 not_run`. |
| **Total M4 (`2` features)** | **`2`** | **`14`** | **`8`** | **`0`** | **`24`** | **`0 failed`** ; promotion honnête de `12` lignes couvertes partiellement (`t_v1_store_2c`, `t_v1_ipc_3b_d`, `W1D`, `git_inspector`) sans effacer les `8` trous réels. |

## Portes externes et limites explicites (`not_run` / ouverts)

1. **Témoins internes encore `not_run` (`8 / 24`)** : `EV-F009-006` (corpus d'ambiguïté multi-références / Unicode spans), `EV-F009-007` (synonymes multi-missions avec ACL mixtes), `EV-F009-012` (épuisement borné / analyseur bloqué), `EV-F010-002` (course parallèle à deux écrivains), `EV-F010-005` (timeout sous-processus Git + expiration de bail), `EV-F010-007` (arbitrage conflit textuel), `EV-F010-008` (conflit sémantique non textuel) et `EV-F010-010` (chaîne d'invalidation post-rebase).
2. **Matrice `EXT-OS` / `EXT-MODEL`** : réconciliation après crash FS sur `ext4` Ubuntu 24.04/26.04 LTS et macOS Apple Silicon (15–27), ainsi que les scénarios polyglottes `A, C..G, L` complets avec workers agents réels restent ouverts.
