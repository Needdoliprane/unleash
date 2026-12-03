# g0006-m5 — Expérience complète, parité GUI/TUI/CLI, connecteurs et automatisations

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (banc Docker `pub16`) ; rapport [`qualification/m5/exit.md`](../../../../qualification/m5/exit.md)

## Objectif

Livrer F004, F013, F014, F015, F016 et F019 : `204/204` opérations IPC routées, parité complète GUI/TUI/CLI (`58` groupes `PAR-…`), connecteurs documentaires, observabilité/rapports et parcours guidé `Q-20` sans agent configuré ni appel modèle sous `model_policy=forbidden`.

## Critères de sortie

- [x] Bijection statique & IPC : `204/204` opérations IPC actives sur vrai `UnleashDaemon` (`t_v1_ipc_204_completeness`) et `58/58 PAR-*` / `200/200` opérations client GUI/TUI/CLI (`t_v1_parity_58_groups`, `108/108` cmds TUI `t_audit_fun002_fun004`), plus égalité exacte `SubscribeEvents` (`DOC-005` dans `e2e_v1_parcours_q20`).
- [x] Renderer React/TS vert (`12` fichiers / `92` tests Vitest dont `uxAuditFixes.test.tsx`, `typecheck`, `eslint`, `prettier`, `vite build`, zéro dérive `ts-rs`), TUI (`t_f015_ten_spaces_parity`, `t_audit_w3e_ux_tui`, `t_audit_fun002_fun004`), `F013` loopback + PKCE `W2D` et `F019` (`model_policy=forbidden`, `AUTO-01..04`).
- [ ] Portes externes `EXT-DOC`, `EXT-BROWSER`, `EXT-OS` (parité gestuelle interactive WebView native + vrai PTY, IME, VoiceOver/Orca) et test UX humain `Q-20` (`GATE-GUIDED`, `5` GUI + `3` TUI + revue esthétique Louis), ainsi que `EV-F004-009, 010` `not_run`.

## Actions de clôture ouvertes

Socle complet M5 intégré sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` (`8 passed, 77 partial, 2 not_run, 0 failed` dans [`qualification/m5/exit.md`](../../../../qualification/m5/exit.md)). Restent bloqués hors périmètre local :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EXT-DOC` (F013) | Bloqué externe | Enregistrement `ovpt_official` Google Drive / OneDrive (ou repli `bring_your_own` Q-08) et comptes/jetons réels Drive, OneDrive, Notion (Q-09). |
| `EXT-BROWSER` (F019 / Q-18) | Bloqué externe | Couple épinglé `Chrome for Testing` + `chromedriver` du même build sur macOS `arm64` et Ubuntu `x86_64`. |
| `EXT-OS` & UX `Q-20` (`GATE-GUIDED`) | Bloqué externe | Parité gestuelle WebView OS native (`Wry`/WebKit/WebKitGTK) + vrai PTY, `VoiceOver`/`Orca` (`WCAG 2.2 AA`), dialogue natif GUI, et `5` sessions GUI + `3` TUI non-développeurs + validation Louis. |
