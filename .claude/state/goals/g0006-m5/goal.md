# g0006-m5 — Expérience complète, parité GUI/TUI/CLI, connecteurs et automatisations

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` (CI `46656756009` 5/5 `success`) ; rapport [`qualification/m5/exit.md`](../../../../qualification/m5/exit.md)

## Objectif

Livrer F004, F013, F014, F015, F016 et F019 : `204/204` opérations IPC routées, parité complète GUI/TUI/CLI (`58` groupes `PAR-…`), connecteurs documentaires, observabilité/rapports et parcours guidé `Q-20` sans agent configuré ni appel modèle sous `model_policy=forbidden`.

## Critères de sortie

- [x] `204/204` opérations IPC actives sur vrai `UnleashDaemon` UDS (`t_v1_ipc_204_completeness`) et parité `58/58 PAR-*` / `200/200` opérations client GUI/TUI/CLI (`t_v1_parity_58_groups`).
- [x] Renderer React/TS vert (`9` fichiers / `73` tests Vitest, `typecheck`, `eslint`, `vite build`, zéro dérive `ts-rs`), TUI 10 espaces (`t_f015_ten_spaces_parity`), `F013` loopback (`12/12` EV) et `F019` (`18/18` EV, `model_policy=forbidden` zéro appel modèle).
- [ ] Portes externes `EXT-DOC`, `EXT-BROWSER`, `EXT-OS` (WebView native, IME, VoiceOver/Orca) et test UX humain `Q-20` (`GATE-GUIDED`), ainsi que les `43/87` `EV-*` encore `not_run` (`F004`, `F014`, `F015`, `F016`).

## Actions de clôture ouvertes

Socle complet M5 intégré sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` (`44/87 EV passed`, `43 not_run`, `0 failed` dans [`qualification/m5/exit.md`](../../../../qualification/m5/exit.md)). Restent bloqués hors périmètre local :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EXT-DOC` (F013) | Bloqué externe | Enregistrement `ovpt_official` Google Drive / OneDrive (ou repli `bring_your_own` Q-08) et comptes/jetons réels Drive, OneDrive, Notion (Q-09). |
| `EXT-BROWSER` (F019 / Q-18) | Bloqué externe | Couple épinglé `Chrome for Testing` + `chromedriver` du même build sur macOS `arm64` et Ubuntu `x86_64`. |
| `EXT-OS` & UX `Q-20` (F014/F015/F019) | Bloqué externe | Tests WebView OS native (`Wry`/WebKit/WebKitGTK), `VoiceOver`/`Orca` (`WCAG 2.2 AA`), et sessions d’observation UX non-développeurs `Q-20` GUI et TUI. |
