# M3 — Workflows, contrats, compétences et hiérarchie

Évaluation du jalon M3 (`F005` `workflow-engine`, `F006` `workflow-authoring`, `F007` `skills-registry-studio`, `F008` `contracts-and-checks`) sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (banc Docker Linux `unleash-bench-m4b-20261125`, schéma SQLite courant ADR-23 `CURRENT_SCHEMA_VERSION = 33`, `136` tables applicatives `STRICT`). `F004` (`hierarchy-and-missions`) et `F019` (`guided-automations-and-replay`) restent suivies dans le rapport [M5](../m5/exit.md).

## Gates internes vérifiées (Docker `e39d2431`)

- **F005 — Moteur de workflows bornés (`REQ-WF-001`..`004`, `006`, `008`..`010`)** :
  - Création épinglée, lecture/pagination (`ListRuns`, `GetRun`), activation de tâches et livraison de skill (`t_f005_*`, `t_v1_ipc_3b_c`), évaluation de gardes (`t_f005_003_*`), épuisement immédiat du budget d'activations (`t_func_auto_join_01_stops_immediately_on_activation_budget_exhausted`, Piste A), épinglage `abc@7` après publication `abc@8` (`t_g0010_cli_binary_aifm001_restart_and_a03_002_recovery`, Piste C / `--ignored` 46/46), et inspection/invalidation côté GUI Renderer (`qualifTrackD::GUI-008`, `workflowRun.test.tsx`).
- **F006 — Brouillons, compilation, normalisation et publication (`REQ-COMP-001`..`004`, `006`..`010`)** :
  - Compilateur d'intention (`t_audit_w2a_intent_compiler` `7/7`), décodage strict R7 (`t_f006_002` `22`), références locales (`t_f006_003` `6`), visibilité résultats (`t_f006_004` `6`), normalisation RFC 8785 (`t_f006_007` `8`), et publication ignorable des versions non indexées (`t_r7_009_publish_workflow_version_ignores_unindexed_workflow_versions`, Piste A).
- **F007 — Studio Skills & Rôles versionnés (`REQ-SKILL-*`, `REQ-ROLE-*`)** :
  - Socle des `22` opérations Studio (`t_v1_store_2d::t_f007_registry_studio_22_ops_and_export_bundle`), compatibilité de niveau (`t_f007_016`) et `39` opérations `skills_reports` (`t_v1_ipc_3b_d`).
- **F008 — Contrats structurels, parseurs et verdicts (`REQ-CONTRACT-001`..`010`)** :
  - Validation `json_schema` locale (`t_f008_001` `3`), verdicts (`t_f008_006` `4`), séparation claims/observations/jugements et parseurs `JUnit` XML / `Go test -json` (`t_audit_w2c_contract_truth` `17/17`, `t_audit_w2c_worker_contracts` `10/10`, `t_v1_store_2f` `5`, `t_v1_ipc_3b_d` `7`).

## Vérification Docker locale (`e39d2431`)

| Exécution / Banc | Portée | Résultat observé |
| --- | --- | --- |
| Banc Docker `e39d2431` (Linux) | `fmt --check`, `clippy -D warnings`, `doc -D warnings`, campagne `--locked --offline` + fixture `--ignored` | **`code 0`** — Rust campagne **`1 893` passés, `0` échec, `82` ignorés** ; fixture `--ignored` **`46` passés, `0` échec** |
| GUI Renderer (`e39d2431`) | `format:check`, `typecheck`, `lint`, `build`, `vitest run` | **`code 0`** — **`13` fichiers / `103` tests `passed`**, `build` `1405` modules |
| CI hébergée (`Rust (macos-latest)`) | Dernière passe verte sur `776fe9b6` | En attente de poussée sur `dev` (`goal/g0011-v1-qualif/integration` intégré) |

## Preuves réconciliées `EV-F005 / EV-F006 / EV-F007 / EV-F008` (`e39d2431`)

Réconciliées clause par clause sur `e39d2431d29cef6ea9af8c72117d8875360a1044` dans [qualification/evidence/](../evidence/) :

| Feature | `passed` | `partial` | `not_run` | `failed` | Total | Observations exactes (`e39d2431`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F005` (`workflow-engine`) | `0` | `9` | `1` | `0` | `10` | `0` `passed` : `EV-F005-001..004` reclassées `partial` (`A06-002`, `R7-012`/`A06-003`, `A06-110`, `A06-211`) ; `EV-F005-007` `not_run`. |
| `F006` (`workflow-compiler`) | `1` | `8` | `1` | `0` | `10` | `EV-F006-004` `passed` ; `EV-F006-002,003,007,009,010` reclassées `partial` (`A06-301, 111, 302, 112, 201, 213`, complétées par `t_r7_009` & `GUI-008`) ; `EV-F006-005` `not_run`. |
| `F007` (`skills-registry-studio`) | `0` | `14` | `4` | `0` | `18` | `14` `partial` (`22` ops Studio, `t_f007_016` niveau seul) ; `EV-F007-004,007,011,015` `not_run`. |
| `F008` (`contracts-and-checks`) | `0` | `10` | `0` | `0` | `10` | `0` `passed` : `EV-F008-004..007` reclassées `partial` (`A06-303, 113, 204, 304`) avec `clauses_not_run` explicites. |
| **Total M3 (`4` features)** | **`1`** | **`41`** | **`6`** | **`0`** | **`48`** | **`0 failed`** ; `1` `passed`, `41` `partial`, `6` `not_run`. |

## Portes externes et limites explicites (`not_run` / ouverts)

1. **Témoins `EV-*` internes encore `not_run` (`6`) ou `partial` (`41`)** : `EV-F005-007`, `EV-F006-005` (`BoundOverflow`), `EV-F007-004/007/011/015`, déterminisme deux processus sans E/S (`EV-F005-002`), boucle/cardinalités `for_each` R6 (`EV-F005-003`), budgets cumulatifs multi-axes (`EV-F005-004`), `ReadArtifact` `workflow_draft_revision` (`EV-F006-010`, `A06-213`), matrice `T-F007-016` rôle/skill, 6 axes + dual-observation `F008-005`, prédicat/version inconnus `F008-004`, zéro cas `F008-007` et `Unknown` sur purge/indisponibilité `F008-006`.
2. **Backend MySQL distant & modèles réels (`EXT-MYSQL`, `EXT-MODEL`, `EXT-MODEL-LOCAL`, `EXT-OS`)** : `t_f002_mysql_*` (`23` tests) sous `EXT-MYSQL` ; scénarios E2E complets `B, I, J, K` avec modèles intelligents (`EXT-MODEL`), moteurs locaux Q-19 (`EXT-MODEL-LOCAL`) et runner `macos-latest` sur `e39d2431` (`EXT-OS`).
