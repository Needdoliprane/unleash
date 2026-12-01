# M5 — Expérience complète, parité GUI/TUI/CLI, connecteurs et automatisations

Évaluation du jalon M5 (`F004` `hierarchy-and-missions`, `F013` `document-connectors`, `F014` `desktop-gui-tauri`, `F015` `terminal-ui-and-cli`, `F016` `observability-reports`, `F019` `guided-automations-and-replay`) sur `origin/dev@f4122395e4fc45180173c4296d53972e8767bb90` (CI GitHub Actions [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) `5/5` `success`).

## Gates de complétude IPC et parité inter-surfaces V1

- **204 / 204 opérations IPC actives sur vrai `UnleashDaemon` (`t_v1_ipc_204_completeness`)** : [`crates/unleash-daemon/tests/t_v1_ipc_204_completeness.rs`](../../crates/unleash-daemon/tests/t_v1_ipc_204_completeness.rs) vérifie en CI (Ubuntu et macOS) sur vrai socket Unix contre `.claude/catalog/operations.json` que la totalité des `204` opérations (`1` handshake `Hello`, `1` stream `SubscribeEvents`, `91` queries, `111` commands) est routée sans aucune erreur `unsupported_operation_error`.
- **58 / 58 groupes `PAR-*` et 200 / 200 opérations client à parité (`t_v1_parity_58_groups`)** : [`crates/unleash-cli/tests/t_v1_parity_58_groups.rs`](../../crates/unleash-cli/tests/t_v1_parity_58_groups.rs) vérifie la bijection exacte entre `.claude/catalog/operations.json`, `unleash_protocol::OperationName` (`204/204`), `unleash_gui::registry` + câblage Tauri (`58/58 PAR-*`, `200` commandes `op_*`, `4` internes exclues : `Hello`, `RecordClaim`, `RecordObservation`, `RecordJudgment`), `unleash_tui::spaces::parity` (`58/58 PAR-*`, `200/200`), `apps/gui-renderer/src/spaces/registry.ts` + `tauriBridge.ts` (`10` espaces, `58/58 PAR-*`, `200/200`), et la CLI `unleash op` (200/200 sur double `TestDaemon`).
- **Suites IPC Wave 3B sur vrai socket Unix** : `t_v1_ipc_3b_a` (`6` campagne + `1` fixture), `t_v1_ipc_3b_b` (`7`, `34` ops `missions_conv`), `t_v1_ipc_3b_c` (`7`, `26` ops `workflows_auto`), `t_v1_ipc_3b_d` (`7`, `55` ops `skills_reports` + `connectors`) toutes `passed` sur Linux et macOS.
- **GUI Renderer & `unleash-gui`** : job CI `GUI Renderer (React/TypeScript)` (`142675208413`) vert : `typecheck`, `eslint --max-warnings 0`, `9` fichiers Vitest / **`73` tests `passed`** (dont `spacesParity.test.tsx` `17`, `providerProfiles.test.tsx` `20`, `workflowRun.test.tsx` `14`, `fixtureTransport.test.tsx` `13`, `load.test.tsx` `2` charge `AC-F014-011`, `contract.test.ts` `2`, `appConnection.test.tsx` `2`, `security.test.tsx` `2`, `accessibility.test.tsx` `1`), `vite build` (`1 399` modules) et zéro dérive `ts-rs`. Côté hôte Tauri (`unleash-gui`), `gui_security_and_lifecycle` (`5`), `t_m7_gui_bridges` (`2`) et `1` test unitaire passent sur Linux et macOS.
- **TUI & CLI (`F015`)** : `t_f015_ten_spaces_parity` (`10` tests Ratatui `TestBackend`), `t_f015_001_overview` (`4`), `tui_vertical_slice` (`12`), `cli_binary` (`8`), `t_f015_002_op_watch_backpressure` (`2`, portable macOS XNU `FWRITTEN` — `RETEX-016`), `t_f015_003_op_replays_same_command_id` (`3`), `t_f015_008_op_operations` (`6`), `t_m7_update_cli` (`2`).
- **Connecteurs (`F013`) & Automatisations Q-20 (`F019`)** :
  - `t_f013_connectors` (`13` tests sur doubles HTTP loopback + PKCE + OIDC ECDSA P-256 + `5` unitaires `unleash_connectors`), plus `t_v1_store_2c` (`17` ops connecteurs) et `t_v1_ipc_3b_d` (`16` ops connecteurs UDS).
  - [`t_f019_automations.rs`](../../crates/unleash-harness/tests/t_f019_automations.rs) (`18/18` tests) : profils `workflow-v1.1`/`v1.2`, templates guidés Q-20, import/neutralisation CSV, replay déterministe sans modèle, garde transitif `model_policy=forbidden` (`0` appel modèle, y compris dans les descendants et l'évaluation), supervision par blocs et budgets cumulatifs, plus `t_v1_store_2f` (`5` tests) et `t_v1_store_2d` (préparation guidée Q-20).

## Preuves `EV-*` générées (F004, F013, F014, F015, F016, F019)

Produites par [tools/qualification/gen_m2_evidence.py](../../tools/qualification/gen_m2_evidence.py) depuis les journaux CI `46656756009` (`2026-12-01T13:56:10Z`) :

| Feature | `passed` | `not_run` | `failed` | Total | Observations clés |
| --- | ---: | ---: | ---: | ---: | --- |
| `F004` (`hierarchy-and-missions`) | `0` | `12` | `0` | `12` | Opérations couvertes par `t_v1_store_2d` / `t_v1_ipc_3b_b`, sans témoins individuels `t_f004_nnn_*`. |
| `F013` (`document-connectors`) | **`12`** | `0` | `0` | `12` | `EV-F013-001`..`012` tous `passed` sur doubles loopback (`EXT-DOC` reste ouvert). |
| `F014` (`desktop-gui-tauri`) | `2` | `14` | `0` | `16` | `EV-F014-013`, `014` `passed` en Rust ; Vitest `73/73` hors parseur Cargo `EV-*`. |
| `F015` (`terminal-ui-and-cli`) | `12` | `5` | `0` | `17` | `EV-F015-001..003,005..009,012..015` `passed` (`004,010,011,016,017` `not_run`). |
| `F016` (`observability-reports`) | `0` | `12` | `0` | `12` | Rapports/exports/activité couverts par `t_v1_store_2d` / `t_v1_ipc_3b_d`, sans témoins `t_f016_nnn_*`. |
| `F019` (`guided-automations-and-replay`) | **`18`** | `0` | `0` | `18` | `EV-F019-001`..`018` tous `passed` dans `t_f019_automations` (mode `forbidden` vérifié). |
| **Total M5 (`6` features)** | **`44`** | **`43`** | **`0`** | **`87`** | Zéro échec ; témoins non nommés `T-Fnnn-nnn` non forcés (`INV-012`). |

## Limites explicites

1. **`EXT-DOC` (`F013`)** : les 12 preuves `EV-F013-*` reposent sur des serveurs HTTP loopback synthétiques ; l'enregistrement officiel `ovpt_official` (Google Drive, OneDrive) et les essais sur comptes réels Drive / OneDrive / Notion (Q-08, Q-09) restent ouverts.
2. **`EXT-BROWSER` (`F019` / Q-18)** : les essais navigateur réels avec `chromedriver` appairé à `Chrome for Testing` épinglé par SHA-256 sous confinement et proxy de sortie restent ouverts hors double WebDriver W3C.
3. **`EXT-OS` (`F014` / `F015`)** : le renderer GUI est validé sous `jsdom` + Vitest (`73/73`) et la TUI sous `TestBackend` ; la WebView OS native (`Wry` / WebKit / WebKitGTK), l'IME système et les lecteurs d'écran réels `VoiceOver` et `Orca` restent à qualifier sur la matrice `ADR-14`.
4. **Test UX non-développeur `Q-20` (`GATE-GUIDED`)** : la mécanique de préparation guidée et les 6 templates sont vérifiés techniquement, mais aucune session d'observation avec utilisateurs humains non-développeurs (comptable, particulier, développeur) sur GUI native et TUI réelle n'a encore été exécutée.
