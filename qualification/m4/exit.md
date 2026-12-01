# M4 — Travail réel dans les dépôts Git et connaissance

Évaluation du jalon M4 (`F009` `knowledge-index`, `F010` `git-worktree-orchestrator`) sur `origin/dev@f4122395e4fc45180173c4296d53972e8767bb90` (CI GitHub Actions [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) `5/5` `success`).

## Parcours et briques vérifiés en CI

- **F009 — Moteur de connaissances, discovery et provenance (`REQ-KNOW-005`, `009`)** :
  - Visite de registre projet, pagination bornée par curseur, expiration explicite (`ResyncRequired`), lecture de reçu volumineux par blocs (`ReadArtifact`) et révocation d'accès (`t_f009_discovery_receipt_ipc` `11` passés sur UDS, `t_f009_009_decision_preparation` `1`).
  - `9` opérations de connaissance et d'indexation (`knowledge_index.rs` : `AttachDiscoveryReceipt`, `RequestDependency`, `RebuildIndex`, `SearchKnowledge`, `ListDependencies`, `ListWorkspaces` et gardes de fraîcheur) vérifiées dans [`t_v1_store_2c.rs`](../../crates/unleash-store/tests/t_v1_store_2c.rs) (`8` tests au total dans la suite) et via IPC UDS dans [`t_v1_ipc_3b_d.rs`](../../crates/unleash-daemon/tests/t_v1_ipc_3b_d.rs) (`7` tests, `39` opérations `skills_reports` dont le volet connaissance).
- **F010 — Worktrees isolés et intégration Git protégée (`REQ-GIT-001`, `004`, `006`, `009`)** :
  - Inventaire lecture seule sans altération du worktree dirty, neutralisation des pilotes de filtre, scanning nul-terminé et blocage Q-10 d'une cible déjà en checkout (`blocked_target_checkout` dans `git_inspector::tests` + `worktree_inventory::tests`, `21` unitaires (`13 + 8`) en `unleash_daemon`, plus `7` unitaires `unleash_protocol::worktrees::tests`, `t_f010_list_worktrees_ipc` `2` passés).
  - Préparation `ff_only`, arbitrage CAS à deux concurrents sans écrasement de cible avancée et conservation d'issue inconnue sans retry automatique (`t_f010_prepare_integration_ipc` `3`, `t_f010_integration_candidate_store` `3`, et `4` opérations `integration_publication.rs` — `PublishIntegration`, `GetWorkspaceDiff`, `RetireWorktree`, réconciliation — dans `t_v1_store_2c` et `t_v1_ipc_3b_d`).

## Vérification CI hébergée (`f4122395e4fc45180173c4296d53972e8767bb90`)

Les `5/5` jobs de l'exécution [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) sont verts sur Linux (`ubuntu-26.04`) et macOS (`macos-26-arm64`) :

| Suite ciblée M4 en CI (`46656756009`) | Ubuntu (`142675209238`) | macOS (`142675209050`) |
| --- | --- | --- |
| `unleash-daemon::t_f009_discovery_receipt_ipc` | `11 passed, 0 failed` | `11 passed, 0 failed` |
| `unleash-daemon::t_f010_list_worktrees_ipc` | `2 passed, 0 failed` | `2 passed, 0 failed` |
| `unleash-daemon::t_f010_prepare_integration_ipc` | `3 passed, 0 failed` | `3 passed, 0 failed` |
| `unleash-store::t_f009_009_decision_preparation` | `1 passed, 0 failed` | `1 passed, 0 failed` |
| `unleash-store::t_f010_integration_candidate_store` | `3 passed, 0 failed` | `3 passed, 0 failed` |
| `unleash-store::t_v1_store_2c` (inclut F009 + F010 + F013) | `8 passed, 0 failed` | `8 passed, 0 failed` |
| `unleash-daemon::t_v1_ipc_3b_d` (`skills_reports` + `connectors`) | `7 passed, 0 failed` | `7 passed, 0 failed` |

## Preuves `EV-F009 / EV-F010` générées

Produites par [tools/qualification/gen_m2_evidence.py](../../tools/qualification/gen_m2_evidence.py) depuis les journaux CI `46656756009` (`2026-12-01T13:56:10Z`) :

- **Total M4 (`24` fichiers dans [qualification/evidence/](../evidence/))** : **`6 passed`, `18 not_run`, `0 failed`**.
- **F009** : **`2 / 12 passed`** (`EV-F009-005`, `EV-F009-009`), `10 not_run` (`001`..`004`, `006`..`008`, `010`..`012`), `0 failed`.
- **F010** : **`4 / 12 passed`** (`EV-F010-001`, `EV-F010-004`, `EV-F010-006`, `EV-F010-009`), `8 not_run` (`002`, `003`, `005`, `007`, `008`, `010`..`012`), `0 failed`.

## Limites explicites

1. **Lignes `EV-*` sans témoin strictement préfixé (`18 / 24` `not_run`)** : de nombreux contrôles unitaires (`git_inspector::tests`, `worktree_inventory::tests`, `worktrees::tests`) et de vague (`t_v1_store_2c`, `t_v1_ipc_3b_d`) sont listés en « rattachements proposés, non comptés » dans le rapport latéral généré par `gen_m2_evidence.py`. Ils attestent le fonctionnement sur fixtures sans remplacer des tests unitaires/E2E dédiés `t_f009_nnn_*` / `t_f010_nnn_*`.
2. **Scénarios de dépôts multi-langages et matrice `EXT-OS`** : la recette complète de conflits fonctionnels sur dépôts polyglottes, la réconciliation après crash FS sur `ext4` Ubuntu 24.04/26.04 réel et les scénarios E2E `A, C..G, L` en exécution complète avec workers agents réels relèvent de `EXT-OS` et `EXT-MODEL`.
