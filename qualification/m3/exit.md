# M3 — Workflows, contrats, compétences et hiérarchie

Évaluation du jalon M3 (`F005` `workflow-engine`, `F006` `workflow-authoring`, `F007` `skills-registry-studio`, `F008` `contracts-and-checks`) sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (banc Docker Linux `pub16`, schéma SQLite courant ADR-23 `CURRENT_SCHEMA_VERSION = 33`, `136` tables applicatives `STRICT` vérifiées par [`t_v1_schema_complete.rs`](../../crates/unleash-store/tests/t_v1_schema_complete.rs)). Note de périmètre : `F004` (`hierarchy-and-missions`) et `F019` (`guided-automations-and-replay`) partagent la couche workflow/orchestration mais sont consignées dans le rapport [M5](../m5/exit.md).

## Gates internes vérifiées (Docker `pub16` sur `d68ec0ff`)

- **F005 — Moteur de workflows bornés (`REQ-WF-001`..`004`, `006`, `008`..`010`)** :
  - Découverte et lecture exactes (`ListRuns`, `GetRun`) avec pagination déterministe par projet, préservation de la version engagée lors de publications ultérieures (`t_f005_create_run_ipc` `11` passés, `t_f005_run_list` `4`, `t_f005_run_list_contract` `5`, `t_f005_001_client_lists_and_opens_the_pinned_run` `1`).
  - Préparation et activation de tâche (`t_f005_run_plan` `13`, `t_f005_task_activation` `19`, `t_f005_worker_skill_delivery` `6`), évaluation de gardes et sélection de branches (`t_f005_003_choice_selection` `1`, `t_f005_003_guard_evaluation` `5`), reprise après interruption sans réémission sur `t_f006_publish_workflow_ipc` (`13` campagne + `6` fixture).
  - Côté GUI Renderer (`workflowRun.test.tsx`, `14` tests `passed`) et UDS (`t_v1_ipc_3b_c`, `7` suites pour les `26` opérations `workflows_auto`), préparation, conflits de révision et refus budgétaires tracés sans réémission automatique.
- **F006 — Brouillons, compilation, normalisation et publication (`REQ-COMP-001`..`004`, `006`..`010`)** :
  - Compilateur d'intention audit Wave 2A ([`t_audit_w2a_intent_compiler.rs`](../../crates/unleash-daemon/tests/t_audit_w2a_intent_compiler.rs), `7` tests `passed`) : génération de DAG distincts FR/EN, refus fail-closed des actions non qualifiées et des lectures inter-branches, conservation des questions ouvertes avant publication et traçabilité du contexte source.
  - Décodage strict des exemples R7 (`t_f006_002_ast_decodes_the_design_examples_strictly` `22`), références locales (`t_f006_003_local_references` `6`), visibilité des résultats (`t_f006_004_result_visibility` `6`), compilation et normalisation déterministe (`t_f006_007_compiler_normalizes_merge_only` `8`).
  - Brouillons, validation, filiation, concurrence de publication et simulation sur vrai socket Unix (`t_f006_workflow_draft` `12`, `t_f006_workflow_draft_ipc` `10`, `t_f006_publish_workflow_ipc` `13` + `6` fixture, `t_f006_publication` `2`, `t_f006_publication_ipc` `1`, `t_f006_workflow_validation_contract` `3`).
- **F007 — Studio Skills & Rôles versionnés (`REQ-SKILL-*`, `REQ-ROLE-*`)** :
  - Socle des `22` opérations Studio (`t_v1_store_2d::t_f007_registry_studio_22_ops_and_export_bundle`), éligibilité sur snapshot publié, refus d'incompatibilité de niveau rôle/exécution (`t_f007_016_refuses_a_leader_role_for_an_execution_agent`) et contrôle UDS des `39` opérations `skills_reports` (`t_v1_ipc_3b_d`, `7` suites).
- **F008 — Contrats structurels, parseurs et verdicts (`REQ-CONTRACT-001`..`010`)** :
  - Validation `json_schema` locale fermée (`t_f008_001_json_schema` `3`), verdicts de clôture et révisions ancrées (`t_f008_006_contract_verdict` `4`), vérité contractuelle & séparation claims/observations/jugements audit Wave 2C ([`t_audit_w2c_contract_truth.rs`](../../crates/unleash-harness/tests/t_audit_w2c_contract_truth.rs) `17` tests `passed` ; [`t_audit_w2c_worker_contracts.rs`](../../crates/unleash-daemon/tests/t_audit_w2c_worker_contracts.rs) `10` tests `passed` dont parseurs `JUnit` XML, `Go test -json`, rejet XXE, ancrage run/snapshot et relecture `ReadEvidence`), plus `t_v1_store_2f` (`5`) et `t_v1_ipc_3b_d` (`7`).

## Vérification Docker locale (`d68ec0ff`) et CI antérieure (`776fe9b6`)

| Exécution / Banc | Portée | Résultat observé |
| --- | --- | --- |
| Banc Docker `pub16` (`d68ec0ff`, Linux) | `fmt --check`, `clippy -D warnings`, `doc -D warnings`, `test --workspace --all-features` + `fix-all`/`fix-f003`/`fix-g0010`/`fix-w3b` + renderer | **`code 0`** — Rust campagne `1 769 passed, 0 failed, 79 ignored` (`248` suites) + `--ignored` `44 passed, 0 failed` ; GUI Renderer `12` fichiers / `92` tests `passed` |
| CI hébergée antérieure sur `776fe9b6` (pré-W3C/CI#15) | `cargo-deny`, `Dossier de conception`, `GUI Renderer` | Vert hors timeout CI #15 (`t_f012_connect_ipc` / `t_f006_publish_workflow_ipc`, désormais élargis dans `d68ec0ff`) ; rejouage `macos-latest` et `cargo-deny` en attente d'intégration sur `dev` |

## Preuves réconciliées `EV-F005 / EV-F006 / EV-F007 / EV-F008` (`DOC-001` / `DOC-003`)

Réconciliées sémantiquement sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` dans [qualification/evidence/](../evidence/) sans surestimation des clauses couvertes ni préfixes fabriqués (`INV-048`, `INV-026`) :

| Feature | `passed` | `partial` | `not_run` | `failed` | Total | Observations exactes (`d68ec0ff`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F005` (`workflow-engine`) | `4` | `5` | `1` | `0` | `10` | `EV-F005-001,002,003,004 passed` ; `EV-F005-005,006,008,009,010 partial` ; `EV-F005-007 not_run` (cas combiné merge-only + permission révoquée). |
| `F006` (`workflow-compiler`) | `6` | `3` | `1` | `0` | `10` | `EV-F006-002,003,004,007,009,010 passed` ; `EV-F006-001,006,008 partial` ; `EV-F006-005 not_run` (`BoundOverflow` présent dans le compilateur sans test de multiplication en débordement). |
| `F007` (`skills-registry-studio`) | `0` | `14` | `4` | `0` | `18` | Studio (`22` ops), `t_v1_ipc_3b_d`, `t_f005_worker_skill_delivery` & `t_f007_016` (retrogradé `passed -> partial` : vérifie la compatibilité de niveau seul) ; `EV-F007-004,007,011,015 not_run`. |
| `F008` (`contracts-and-checks`) | `4` | `6` | `0` | `0` | `10` | `EV-F008-004,005,006,007 passed` (portés par `t_audit_w2c_contract_truth` `17` & `t_audit_w2c_worker_contracts` `10`) ; `001,002,003,008,009,010 partial`. |
| **Total M3 (`4` features)** | **`14`** | **`28`** | **`6`** | **`0`** | **`48`** | **`0 failed`** ; chaque fichier `EV-*` ne référence que des fonctions de test vérifiées dans `d68ec0ff`. |

## Portes externes et limites explicites (`not_run` / ouverts)

1. **Témoins `EV-*` internes encore `not_run` ou `partial`** : `EV-F005-007`, `EV-F006-005` (`BoundOverflow` non exercé en test), `EV-F007-004/007/011/015` et les clauses résiduelles des `28` preuves `partial` (matrice complète de compatibilité compositionnelle `T-F007-016`, cas complets multi-scopes `F005`/`F007`, parseurs multi-langages additionnels `F008`).
2. **Backend MySQL distant & modèles réels (`EXT-MYSQL`, `EXT-MODEL`, `EXT-MODEL-LOCAL`, `EXT-OS`)** : `t_f002_mysql_*` (`23` tests) non exécutés hors serveur MySQL 8.4 TLS dédié (`EXT-MYSQL`) ; scénarios E2E complets `B, I, J, K` avec modèles intelligents (`EXT-MODEL`), moteurs locaux Q-19 (`EXT-MODEL-LOCAL`) et runner `macos-latest` post-`d68ec0ff` (`EXT-OS`) restent ouverts.
