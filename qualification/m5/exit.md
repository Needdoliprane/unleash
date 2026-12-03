# M5 — Expérience complète, parité GUI/TUI/CLI, connecteurs et automatisations

Évaluation du jalon M5 (`F004` `hierarchy-and-missions`, `F013` `document-connectors`, `F014` `desktop-gui-tauri`, `F015` `terminal-ui-and-cli`, `F016` `observability-reports`, `F019` `guided-automations-and-replay`) sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (banc Docker Linux `pub16`).

## Gates internes vérifiées (Docker `pub16` sur `d68ec0ff`)

- **Bijection statique & complétude IPC (`204 / 204` ops, `58 / 58` `PAR-*`)** :
  - [`t_v1_ipc_204_completeness.rs`](../../crates/unleash-daemon/tests/t_v1_ipc_204_completeness.rs) vérifie sur vrai `UnleashDaemon` (socket UDS) la prise en charge des `204` opérations de `.claude/catalog/operations.json`.
  - [`t_v1_parity_58_groups.rs`](../../crates/unleash-cli/tests/t_v1_parity_58_groups.rs) vérifie la bijection statique et l'enregistrement des `58/58` groupes `PAR-*` / `200` opérations client entre catalogue, `unleash-protocol`, `unleash-gui` (`tauriBridge.ts`), `unleash-tui`, `apps/gui-renderer/src/spaces/registry.ts` et `unleash op`. Note `DOC-002` : cette bijection garantit l'exposition et le routage des opérations, sans remplacer les essais gestuels interactifs multi-surfaces sous OS natif (`EXT-OS` / `GATE-GUIDED`).
- **Hiérarchie F004 & remédiation Wave 2B (`t_audit_w2b_hierarchy_progress.rs` `9` passés)** :
  - Délégation directe N+2→N sans auto-élévation (`FUN-011`), borne de 8 tours de chaîne décisionnelle / `DecisionStalled` (`FUN-012`), cap global d'admission à 5 places sous réveil manager (`INV-012`), plus `t_v1_store_2d` (`11`) et `t_v1_ipc_3b_b` (`7`, `34` ops `missions_conv`).
- **GUI Renderer & hôte Tauri (`F014`)** :
  - Vitest (`jsdom` en Docker `pub16`) : **`12` fichiers / `92` tests `passed`** (dont `spacesParity.test.tsx` `17`, `providerProfiles.test.tsx` `20`, `workflowRun.test.tsx` `14`, `fixtureTransport.test.tsx` `13`, `uxAuditFixes.test.tsx` `11` couvrant `V1-00..V1-09` & `S-01..S-03`, `guidedSetup.test.tsx` `5`, `connectedHome.test.tsx` `3` isolant `m0Fixtures` derrière le mode démo explicite, `load.test.tsx` `2`, `contract.test.ts` `2`, `appConnection.test.tsx` `2`, `security.test.tsx` `2`, `accessibility.test.tsx` `1`), avec `typecheck`, `eslint --max-warnings 0`, `prettier --check` et `vite build` verts (`SEC-006` intégré dans `unleash-gui`).
  - Hôte `unleash-gui` (`d68ec0ff`) : `4` unitaires (dont `3` nouveaux tests `update_bridge::tests` d'ancres compile-time `SEC-006`) + `gui_security_and_lifecycle` (`5`) + `t_m7_gui_bridges` (`2`) + `t_audit_w3b_keyring` (`1`).
- **TUI & CLI (`F015`)** :
  - `t_f015_ten_spaces_parity` (`10` tests `TestBackend`), `t_f015_001_overview` (`4`), `tui_vertical_slice` (`12`), `cli_binary` (`9`), `t_f015_002_op_watch_backpressure` (`2`), `t_f015_003_op_replays_same_command_id` (`3`), `t_f015_008_op_operations` (`6`), `t_m7_update_cli` (`2`), plus [`t_audit_fun002_fun004.rs`](../../crates/unleash-tui/tests/t_audit_fun002_fun004.rs) (`9` passés : exécution clavier de toutes les `108` commandes client TUI, Q-20 fail-closed) et [`t_audit_w3e_ux_tui.rs`](../../crates/unleash-tui/tests/t_audit_w3e_ux_tui.rs) (`7` passés : UTF-8 `80×24`, raccourcis `1..0`, `NO_COLOR`, éditions projet/goal, approbations/AI-Guard, connecteurs/Activity).
- **Connecteurs (`F013`), Observabilité (`F016`) et Automatisations Q-20 (`F019`)** :
  - `F013` : `t_f013_connectors` (`13`) + `unleash_connectors` unitaires (`11`) + `t_v1_store_2c` (`8`) + `t_v1_ipc_3b_d` (`7`) + [`t_audit_w2d_connectors_oauth.rs`](../../crates/unleash-daemon/tests/t_audit_w2d_connectors_oauth.rs) (`4` passés : PKCE S256 loopback et revalidation `TestConnectorAccount` multi-fournisseurs).
  - `F016` : `t_v1_store_2d::t_f016_reports_activity_evidence_events_9_ops`, `t_audit_w3f_bughunt` (`11` passés dont `t_d016_01_*` sur budgets multi-comptes et attribution des coûts par mission), `t_f018_010_retention_q12` (`1`), et `e2e_v1_acceptance::e2e_v1_parcours_q20_client_upload_segment_and_parity_204` (`DOC-005` corrigé par assertion d'égalité exacte pré/post-reconnexion sur le flux `SubscribeEvents`).
  - `F019` : `t_f019_automations` (`22` passés : profils `v1.1`/`v1.2`, itération données, `model_policy=forbidden`, `AUTO-04` barrière `OutcomeUnknown` persistée), `t_auto01_mechanical_replay` (`2`), `t_audit_w3f_bughunt` (`5` tests `t_auto01_*`), `t_v1_ipc_3b_c` (`7`).

## Preuves réconciliées `EV-*` (F004, F013, F014, F015, F016, F019) (`DOC-001`, `DOC-002`, `DOC-005`)

| Feature | `passed` | `partial` | `not_run` | `failed` | Total | Observations exactes (`d68ec0ff`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F004` (`hierarchy-and-missions`) | `0` | `10` | `2` | `0` | `12` | `EV-F004-001..008,011,012 partial` (Store 2D / IPC 3B-B / W2B / TUI/GUI Q-20) ; `EV-F004-009,010 not_run`. |
| `F013` (`document-connectors`) | `0` | `12` | `0` | `0` | `12` | Reclassée `passed -> partial` : `t_f013_connectors` & W2D utilisent des doubles loopback/PKCE ; comptes réels & `ovpt_official` sous `EXT-DOC`. |
| `F014` (`desktop-gui-tauri`) | `0` | `16` | `0` | `0` | `16` | Promue `not_run -> partial` (`92/92` Vitest + `unleash-gui` Rust + `SEC-006`) ; WebView OS, `VoiceOver`/`Orca`, signature & `GATE-GUIDED` ouverts. |
| `F015` (`terminal-ui-and-cli`) | `2` | `15` | `0` | `0` | `17` | `EV-F015-002,008 passed` (`unleash` / `unleash op` CLI) ; `15` `partial` (`003` avec `EXT-OS`, `TestBackend` vs vrai PTY multi-OS / `EXT-OS` / `EXT-DOC` / `EXT-GUARD` / `GATE-GUIDED`). |
| `F016` (`observability-reports`) | `0` | `12` | `0` | `0` | `12` | Promue `not_run -> partial` via Store 2D/2F, IPC 3B-D, W2C, W3F `t_d016_*`, Q-12 & `DOC-005` `e2e_v1_parcours_q20`. |
| `F019` (`guided-automations-and-replay`) | `5` | `13` | `0` | `0` | `18` | `5` `passed` purs (`001,003,004,013,015`) ; `13` `partial` (`005` formulaire GUI/TUI & `018` internes ; `007` sous `EXT-BROWSER` ; `EV-F019-006,012,016` expurgées `DOC-001` ; `11` sous `EXT-BROWSER`/`EXT-OS`/`EXT-LINUX-ISOLATION`/`EXT-MODEL-LOCAL`). |
| **Total M5 (`6` features)** | **`7`** | **`78`** | **`2`** | **`0`** | **`87`** | **`0 failed`** ; parité statique acquise, parité interactive native et gates externes maintenues ouvertes sans dissimulation. |

## Portes externes et limites explicites (`not_run` / ouverts)

1. **`EXT-DOC` (`F013`)** : enregistrement `ovpt_official` Google Drive / OneDrive (ou mode `bring_your_own` Q-08) et essais sur comptes réels Drive, OneDrive et Notion (Q-09).
2. **`EXT-BROWSER` (`F019` / Q-18)** : couple `Chrome for Testing` + `chromedriver` du même build épinglé par SHA-256 contre DOM hostile, crash en vol et proxy egress réel (`EV-F019-006/009/010/011/012/017`).
3. **`EXT-OS` (`F014` / `F015`)** : qualification WebView OS native (`Wry` / WebKit / WebKitGTK), IME natif, `VoiceOver` / `Orca` (`WCAG 2.2 AA`), vraie matrice terminaux PTY Linux/macOS/Windows (`ADR-14`) et dialogue natif GUI de saisie de secret remplaçant `NoInteractiveChannel` hors TTY.
4. **Test UX humain `Q-20` (`GATE-GUIDED`)** : sessions d'observation humaines (comptable, particulier, développeur) sur GUI native et TUI réelle selon les seuils de [guided-automation-experience.md](../../.claude/design/guided-automation-experience.md).
5. **Témoins internes `EV-F004-009, 010`** : agents de même rôle concurrents à scopes distincts (`009`) et création de mission d'arbitrage sur vrai conflit Git (`010`).
