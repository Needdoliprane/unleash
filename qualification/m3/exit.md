# M3 — Workflows, contrats, compétences et hiérarchie

Évaluation du jalon M3 (`F005` `workflow-engine`, `F006` `workflow-authoring`, `F007` `skills-registry-studio`, `F008` `contracts-and-checks`) sur `origin/dev@f4122395e4fc45180173c4296d53972e8767bb90` (schéma SQLite courant ADR-23 `CURRENT_SCHEMA_VERSION = 33`, `136` tables applicatives `STRICT` vérifiées par [`t_v1_schema_complete.rs`](../../crates/unleash-store/tests/t_v1_schema_complete.rs)). Note de périmètre : `F004` (`hierarchy-and-missions`) et `F019` (`guided-automations-and-replay`) partagent la couche workflow/orchestration mais sont consignées dans le rapport [M5](../m5/exit.md).

## Parcours et briques vérifiés en CI

- **F005 — Moteur de workflows bornés (`REQ-WF-001`..`004`, `009`)** :
  - Découverte et lecture exactes (`ListRuns`, `GetRun`) avec pagination déterministe par projet, préservation de la version engagée lors de publications ultérieures (`t_f005_create_run_ipc` `11` passés, `t_f005_run_list` `4`, `t_f005_run_list_contract` `5`, `t_f005_001_client_lists_and_opens_the_pinned_run` `1`).
  - Préparation et activation de tâche (`t_f005_run_plan` `13`, `t_f005_task_activation` `19`, `t_f005_worker_skill_delivery` `6`), évaluation de gardes et sélection de branches (`t_f005_003_choice_selection` `1`, `t_f005_003_guard_evaluation` `5`).
  - Côté GUI Renderer (`workflowRun.test.tsx`, `14` tests `passed`) et UDS (`t_v1_ipc_3b_c`, `7` suites pour les `26` opérations `workflows_auto`), préparation, conflits de révision et refus budgétaires tracés sans réémission automatique.
- **F006 — Brouillons, compilation, normalisation et publication (`REQ-COMP-002`..`004`, `007`, `009`, `010`)** :
  - Décodage strict des exemples R7 (`t_f006_002_ast_decodes_the_design_examples_strictly` `22`), références locales (`t_f006_003_local_references` `6`), visibilité des résultats (`t_f006_004_result_visibility` `6`), compilation et normalisation déterministe (`t_f006_007_compiler_normalizes_merge_only` `8`).
  - Brouillons, rapports de validation, filiation, concurrence de publication et simulation sur vrai socket Unix (`t_f006_workflow_draft` `12`, `t_f006_workflow_draft_ipc` `10`, `t_f006_publish_workflow_ipc` `13` campagne + `6` fixture, `t_f006_publication` `2`, `t_f006_publication_ipc` `1`, `t_f006_workflow_validation_contract` `3`).
- **F007 — Studio Skills & Rôles versionnés (`REQ-SKILL-*`, `REQ-ROLE-*`)** :
  - Socle complet des `22` opérations Studio (`t_v1_store_2d::t_f007_registry_studio_22_ops_and_export_bundle`), résolutions sur snapshot publié (`t_f007_validation_registry_snapshot_lists_eligible_published_versions`), rôle unique et contrôle UDS des `39` opérations `skills_reports` (`t_v1_ipc_3b_d`, `7` suites).
- **F008 — Contrats structurels et verdicts (`REQ-CONTRACT-001`, `006`)** :
  - Validation `json_schema` locale fermée (`t_f008_001_json_schema` `3`), verdicts de clôture et révisions ancrées (`t_f008_006_contract_verdict` `4`), persistance `authorization_evaluations` (`t_v1_store_2f`, `t_v1_ipc_3b_d`).

## Vérification CI hébergée (`f4122395e4fc45180173c4296d53972e8767bb90`)

GitHub Actions exécution [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) (1er décembre 2026, `5/5` jobs `success` — voir totaux détaillés dans [M7](../m7/exit.md#vérification-ci-hébergée-f4122395e4fc45180173c4296d53972e8767bb90)) :

| Job CI (`46656756009`) | Runner / Portée | Résultat |
| --- | --- | --- |
| `Rust (ubuntu-latest)` (`142675209238`) | Linux `ubuntu-26.04`, `1.94.1-x86_64-unknown-linux-gnu` | `success` (`1 526` campagne + `43` fixture passés, `0` échec) |
| `Rust (macos-latest)` (`142675209050`) | macOS `macos-26-arm64`, `1.94.1-aarch64-apple-darwin` | `success` (`1 558` campagne + `47` fixture passés, `0` échec) |
| `GUI Renderer (React/TypeScript)` (`142675208413`) | `typecheck`, `lint`, Vitest (`73/73` dont `14` `workflowRun`), `build`, diff `ts-rs` | `success` |
| `Dépendances (cargo-deny)` (`142675209091`) | `advisories`, `bans`, `licenses`, `sources` | `success` |
| `Dossier de conception` (`142675208947`) | `33` unittest + `validate.py` (`0 errors, 0 warnings`) | `success` |

## Preuves `EV-F005 / EV-F006 / EV-F007 / EV-F008` générées

Produites par [tools/qualification/gen_m2_evidence.py](../../tools/qualification/gen_m2_evidence.py) depuis les journaux CI réels `46656756009` sur `f4122395e4fc45180173c4296d53972e8767bb90` (horodatage `2026-12-01T13:56:10Z`, règle stricte de nommage `T-Fnnn-nnn` selon `INV-048` / `INV-026`) :

- **Total M3 (`48` fichiers dans [qualification/evidence/](../evidence/))** : **`14 passed`, `34 not_run`, `0 failed`**.
- **F005** : **`5 / 10 passed`** (`EV-F005-001`..`004`, `009`), `5 not_run` (`005`..`008`, `010`), `0 failed`.
- **F006** : **`6 / 10 passed`** (`EV-F006-002`..`004`, `007`, `009`, `010`), `4 not_run` (`001`, `005`, `006`, `008`), `0 failed`.
- **F007** : **`1 / 18 passed`** (`EV-F007-016`), `17 not_run` (`001`..`015`, `017`, `018`), `0 failed`.
- **F008** : **`2 / 10 passed`** (`EV-F008-001`, `006`), `8 not_run` (`002`..`005`, `007`..`010`), `0 failed`.

## Limites explicites

1. **Écart de granularité entre suites globales et préfixes `EV-*`** : les opérations F005/F006/F007/F008 sont exercées par les suites de vague et de module (`t_v1_store_2d`, `t_v1_store_2f`, `t_v1_ipc_3b_c`, `t_v1_ipc_3b_d`, `t_f005_run_plan`, `t_f005_task_activation`), mais `34 / 48` exigences n'ont pas encore de témoin individuel nommé `t_fnnn_mmm_*` et restent honnêtement `not_run`.
2. **Backend MySQL distant** : le socle SQLite est seul qualifié de bout en bout sur `dev` ; l'exploitation d'un serveur MySQL distant multi-hôtes et les scénarios de recette E2E `B, I, J, K` complets avec modèles réels restent subordonnés aux gates externes (`EXT-MODEL`, `EXT-MODEL-LOCAL`, `EXT-OS`).
