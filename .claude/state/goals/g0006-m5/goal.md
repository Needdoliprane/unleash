# g0006-m5 — Expérience complète, parité GUI/TUI/CLI, connecteurs et automatisations

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (banc Docker `unleash-bench-m4b-20261125`) ; rapport [`qualification/m5/exit.md`](../../../../qualification/m5/exit.md)

## Objectif

Livrer F004, F013, F014, F015, F016 et F019 : `204/204` opérations IPC routées, parité complète GUI/TUI/CLI (`58` groupes `PAR-…`), connecteurs documentaires, observabilité/rapports et parcours guidé `Q-20` sans agent configuré ni appel modèle sous `model_policy=forbidden`.

## Critères de sortie

- [x] Bijection statique & IPC : `204/204` opérations IPC actives sur vrai `UnleashDaemon` (`t_v1_ipc_204_completeness`) et `58/58 PAR-*` / `200/200` opérations client GUI/TUI/CLI (`t_v1_parity_58_groups`, `108/108` cmds TUI `t_audit_fun002_fun004`), plus égalité exacte `SubscribeEvents` (`DOC-005`).
- [x] Renderer React/TS vert (`13` fichiers / `103` tests Vitest dont `qualifTrackD.test.tsx`, `format:check`, `typecheck`, `eslint`, `vite build`, zéro dérive `ts-rs`), `unleash-gui` (`t_qualif_track_d`, `t_audit_track_b_updater_gui`), TUI (`t_g0011_track_e_fixes` `27` tests, `t_audit_fun002_fun004`, `t_audit_w3e_ux_tui`), CLI (`t_audit_track_b_updater_cli`), `F013` loopback + PKCE et `F019` (Pistes A/C/D/E dont `t_auto_dryrun_false_green_01_*` & `UX-CSV-001`).
- [ ] Portes externes `EXT-DOC`, `EXT-BROWSER`, `EXT-OS` (WebView OS native + vrai PTY, IME, VoiceOver/Orca, dialogue natif GUI `secret_bridge`), `GATE-GUIDED` (`5` GUI + `3` TUI + revue Louis), `EV-F004-009,010` (`not_run`) et sous-clauses internes `partial` (`EV-F015-002/008`, `EV-F019-001/003/004/005/013/015`).

## Actions de clôture ouvertes

Socle complet M5 intégré sur `e39d2431d29cef6ea9af8c72117d8875360a1044` (**`0 passed, 85 partial, 2 not_run, 0 failed`** dans [`qualification/m5/exit.md`](../../../../qualification/m5/exit.md)). Restent ouverts :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EXT-DOC` (F013) | Bloqué externe | Enregistrement `ovpt_official` Google Drive / OneDrive (ou repli `bring_your_own` Q-08) et comptes/jetons réels Drive, OneDrive, Notion (Q-09). |
| `EXT-BROWSER` (F019 / Q-18) | Bloqué externe | Couple épinglé `Chrome for Testing` + `chromedriver` du même build sur macOS `arm64` et Ubuntu `x86_64`. |
| `EXT-OS` & UX `Q-20` (`GATE-GUIDED`) | Bloqué externe | Parité gestuelle WebView OS native + vrai PTY, `VoiceOver`/`Orca`, dialogue natif GUI (`secret_bridge`), et `5` sessions GUI + `3` TUI non-développeurs + validation Louis. |
| Témoins internes `F004/F015/F019` | Ouvert interne | `EV-F004-009,010` (`not_run`) + sous-clauses internes `EV-F015-002/008` (`R7-005`/`A06-117`), `EV-F019-001/003/004/005/013/015` (`R7-013`/`A06-108/206/209/309/310`). |
