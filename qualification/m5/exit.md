# M5 — Expérience complète, parité GUI/TUI/CLI, connecteurs et automatisations

Évaluation du jalon M5 (`F004` `hierarchy-and-missions`, `F013` `document-connectors`, `F014` `desktop-gui-tauri`, `F015` `terminal-ui-and-cli`, `F016` `observability-reports`, `F019` `guided-automations-and-replay`) sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (banc Docker Linux `unleash-bench-m4b-20261125`).

## Gates internes vérifiées (`e39d2431`, Pistes A, B, D, E)

- **Bijection statique & complétude IPC (`204 / 204` ops, `58 / 58` `PAR-*`)** :
  - [`t_v1_ipc_204_completeness.rs`](../../crates/unleash-daemon/tests/t_v1_ipc_204_completeness.rs) et [`t_v1_parity_58_groups.rs`](../../crates/unleash-cli/tests/t_v1_parity_58_groups.rs) vérifient le routage UDS des `204` opérations et l'enregistrement des `58/58` groupes `PAR-*` / `200` opérations client (`DOC-002` : sans remplacer l'essai gestuel natif OS sous `EXT-OS` / `GATE-GUIDED`).
- **GUI Renderer & hôte Tauri (`F014`, Piste D + Piste B)** :
  - Vitest (`jsdom`, `e39d2431`) : **`13` fichiers / `103` tests `passed`**, `format:check` (`prettier --check`), `typecheck`, `eslint --max-warnings 0`, `vite build` (`1405` modules) et `0` dérive `ts-rs`. Ajouts Piste D dans [`qualifTrackD.test.tsx`](../../apps/gui-renderer/src/__tests__/qualifTrackD.test.tsx) (`11` tests `GUI-001/002/003/005/007/008`, `NATIVE-GUI-001/002/003`, `UX-CSV-001`, `A04-108/011/110`) et correction du libellé `Workflows et Paramètres` dans [`appConnection.test.tsx`](../../apps/gui-renderer/src/__tests__/appConnection.test.tsx).
  - Hôte `unleash-gui` : [`t_qualif_track_d.rs`](../../crates/unleash-gui/tests/t_qualif_track_d.rs) (`6` tests dont `t_native_gui_001/002`, `t_a04_201_concurrent_subscribe_events`, `t_a04_110_a04_204_tauri_conf_zoom_and_csp_hardened`, `t_ux_csv_001`, `t_upd_001`), [`t_audit_track_b_updater_gui.rs`](../../crates/unleash-gui/tests/t_audit_track_b_updater_gui.rs) (vérification post-swap + rollback timeout), [`missions_conv.rs`](../../crates/unleash-daemon/src/ipc/missions_conv.rs) (`t_gui_002_save_guided_draft_clears_optional_fields`) et [`secret_bridge.rs`](../../crates/unleash-gui/src/secret_bridge.rs) (`t_priv_002_session_ttl_expiry_and_capacity_reclamation`).
- **TUI & CLI (`F015`, Piste E + Piste B + Piste C)** :
  - [`t_g0011_track_e_fixes.rs`](../../crates/unleash-tui/tests/t_g0011_track_e_fixes.rs) (`27` tests : conflits CAS Q-20, brouillon froid, formulaire 8/9 champs, isolation PTY detach, entrée secret fail-closed sans coffre / verrouillé / RAII `zeroize`, réconciliation `OutcomeUnknown`, ASCII / `TERM=dumb`, graphèmes UTF-8, éditeur modal CSV sans altérer le fichier disque, reconnexion flux live) et extensions [`t_audit_fun002_fun004.rs`](../../crates/unleash-tui/tests/t_audit_fun002_fun004.rs) (`fun004_drawer_clears_error_on_resubmit_outcome_unknown_clamps_and_linear_status`, `fun004_edited_target_ids_sync_aggregate_id_and_automations_settings_contracts`).
  - CLI : [`t_audit_track_b_updater_cli.rs`](../../crates/unleash-cli/tests/t_audit_track_b_updater_cli.rs) (post-swap exec + rollback timeout) et reprise `/acknowledgement` multi-redémarrages Piste C (`t_g0010_16`).
- **Connecteurs (`F013`), Observabilité (`F016`) et Automatisations Q-20 (`F019`, Piste A/C/D/E)** :
  - `F019` Piste A : pauses/crash/annulation sans course (`t_g0011_b8_auto_pause_active_and_a01_103_crash_recover_paused_cancel`, `t_b8_auto_pause_active_control_revision_does_not_race_item_progress`, `t_a01_103_*`), barrière inter-runs `OutcomeUnknown` (`t_a01_102_*`), court-circuit join & budgets (`t_func_auto_join_01_*`), garde de complétion (`t_func_auto_done_02_*`), dry-run strict sans faux vert (`t_auto_dryrun_false_green_01_*`) et non-fuite CAS (`t_a01_306_*`).
  - `F019` Pistes C/D/E : canonisation ASCII CPython (`t_g0010_17_*`, `canonical_ascii_json_matches_cpython_float_and_int_matrix`, `python_whitespace_rejects_ascii_group_separators_001c_to_001f`) et réparation CSV intégrée GUI/TUI (`UX-CSV-001`) tout en conservant `EV-F019-005` en `partial` sur les clauses restantes.
  - `F016` Piste A : déduplication des coûts `OutcomeUnknown` en mode partiel (`t_b8_a5_01_cost_report_marks_outcome_unknown_held_reservations_as_partial_and_deduped`).

## Preuves réconciliées `EV-*` (F004, F013, F014, F015, F016, F019) sur `e39d2431`

| Feature | `passed` | `partial` | `not_run` | `failed` | Total | Observations exactes (`e39d2431`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F004` (`hierarchy-and-missions`) | `0` | `10` | `2` | `0` | `12` | `EV-F004-001..008,011,012 partial` ; `EV-F004-009,010 not_run`. |
| `F013` (`document-connectors`) | `0` | `12` | `0` | `0` | `12` | `12 partial` (doubles loopback/PKCE ; comptes réels & `ovpt_official` sous `EXT-DOC`). |
| `F014` (`desktop-gui-tauri`) | `0` | `16` | `0` | `0` | `16` | `16 partial` (`13/13 / 103/103` Vitest + `t_qualif_track_d` + `updater_gui` ; témoins `EV-F014-004/008` corrigés `Workflows et Paramètres` ; `EXT-OS`/`EXT-DIST`/`GATE-GUIDED` ouverts). |
| `F015` (`terminal-ui-and-cli`) | `0` | `17` | `0` | `0` | `17` | `0 passed` (`EV-F015-002` reclassée `partial` `R7-005`/`A06-308`, `EV-F015-008` reclassée `partial` `A06-117` avec `op_harness` explicité + `t_f015_002` + Track B updater CLI ; `Track E` `27` tests intégrés ; `EXT-OS`/`GATE-GUIDED` ouverts). |
| `F016` (`observability-reports`) | `0` | `12` | `0` | `0` | `12` | `12 partial` (Store 2D/2F, IPC 3B-D, W2C, W3F `t_d016_*`, Q-12, `DOC-005` et Track A `t_b8_a5_01`). |
| `F019` (`guided-automations-and-replay`) | `0` | `18` | `0` | `0` | `18` | `0 passed` (`EV-F019-001,003,004,013,015` reclassées `partial` `R7-013`/`A06-108,206,209,309,310` ; Track A/C/D/E intégrés sur `002,005,008,011,015` ; `EXT-BROWSER`/`EXT-OS`/`EXT-LINUX-ISOLATION`/`EXT-MODEL-LOCAL`). |
| **Total M5 (`6` features)** | **`0`** | **`85`** | **`2`** | **`0`** | **`87`** | **`0 failed`** ; `0 passed`, `85 partial`, `2 not_run`. |

## Portes externes et limites explicites (`not_run` / ouverts)

1. **`EXT-DOC` (`F013`)** : enregistrement `ovpt_official` Google Drive / OneDrive (ou repli `bring_your_own` Q-08) et comptes réels Drive, OneDrive et Notion (Q-09).
2. **`EXT-BROWSER` (`F019` / Q-18)** : couple `Chrome for Testing` + `chromedriver` du même build épinglé par SHA-256 contre DOM hostile, crash en vol et proxy egress réel (`EV-F019-006/009/010/011/012/017`).
3. **`EXT-OS` (`F014` / `F015`)** : qualification WebView OS native (`Wry` / WebKit / WebKitGTK), IME natif, `VoiceOver` / `Orca` (`WCAG 2.2 AA`), vraie matrice terminaux PTY multi-OS (`ADR-14`), dialogue natif GUI hors TTY (`secret_bridge`), et validation `macos-latest` sur `e39d2431`.
4. **Test UX humain `Q-20` (`GATE-GUIDED`)** : `5` sessions GUI + `3` TUI non-développeurs et validation esthétique finale de Louis selon [guided-automation-experience.md](../../.claude/design/guided-automation-experience.md).
5. **Témoins internes `EV-F004-009, 010`** (`not_run`) et clauses `partial` listées dans chaque `EV-*` (dont `T-F019-005` réordonnancement CSV / annulation live, `T-F015-002` pagination/erreur fournisseur CLI, `T-F015-008` matrice codes sur daemon réel, `T-F019-001/003/004/013/015`).
