# Travaux en cours et à venir

Vue générée à partir des fiches `goal.md`. Les décisions et preuves sont conservées dans leurs journaux.

[Programme V1](goals/g0000-v1/goal.md) · 3/8 jalons clos

## Travaux en cours

### M3 — Bloqué

Workflows, contrats, compétences, hiérarchie & automatisations : F005, F008, F006, F007, F004, F019

[Fiche](goals/g0004-m3/goal.md) · [Journal](goals/g0004-m3/journal.md)

Socle technique intégré sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` avec CI GitHub Actions [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) `5/5` verte (`1 526` Ubuntu / `1 558` macOS tests Rust, `73` tests GUI Renderer dont `14` `workflowRun`, `t_v1_ipc_3b_c/d`, `t_v1_store_2d/2f`). Preuves [`qualification/m3/exit.md`](../../qualification/m3/exit.md) : **`14 passed, 34 not_run, 0 failed`** (`F005` `5/10`, `F006` `6/10`, `F007` `1/18`, `F008` `2/10`) ; `F004` (`0/12`) et `F019` (`18/18`) suivies dans [M5](goals/g0006-m5/goal.md).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F005..F008` `not_run` (`34/48`) | Raccordement nominatif `t_fnnn_mmm_*` pour lever les `not_run` malgré les suites globales `t_v1_store_2d/2f` et `t_v1_ipc_3b_c/d` | À compléter / confirmer par ROOT si campagne nominative demandée |
| MySQL distant & E2E `B, I, J, K` | Reprise inter-hôtes MySQL et scénarios complets avec modèles intelligents et serveurs locaux Q-19 | `EXT-OS`, `EXT-MODEL`, `EXT-MODEL-LOCAL` |

### M4 — Bloqué

Travail réel dans les repositories : F010, F009, enrichissement F016

[Fiche](goals/g0005-m4/goal.md) · [Journal](goals/g0005-m4/journal.md)

Socle F009/F010 intégré sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` et vert `5/5` dans l’exécution CI [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009). Preuves [`qualification/m4/exit.md`](../../qualification/m4/exit.md) : **`6 passed, 18 not_run, 0 failed`** (`F009` `2/12`, `F010` `4/12`) avec `t_f009_discovery_receipt_ipc` (`11`), `t_f010_list_worktrees_ipc` (`2`), `t_f010_prepare_integration_ipc` (`3`), `t_v1_store_2c` (`8`), `t_v1_ipc_3b_d` (`7`).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F009/F010` `not_run` (`18/24`) | Raccordement nominatif `t_f009_nnn_*` / `t_f010_nnn_*` des unitaires (`21` `unleash_daemon` (`13 + 8`) + `7` `unleash_protocol`) et suites de vague | Campagne nominative à trancher par ROOT |
| Scénarios polyglottes `A, C..G, L` & FS | Réconciliation crash FS `ext4`, conflits sémantiques multi-dépôts et agents réels | `EXT-OS`, `EXT-MODEL` |

### M5 — Bloqué

Expérience complète & connecteurs : F013, F014 (10 espaces), F015 (10 espaces), F016, parcours guidé Q-20

[Fiche](goals/g0006-m5/goal.md) · [Journal](goals/g0006-m5/journal.md)

Socle complet M5 intégré sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` (`44/87 EV passed`, `43 not_run`, `0 failed` dans [`qualification/m5/exit.md`](../../qualification/m5/exit.md)). Restent bloqués hors périmètre local :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EXT-DOC` (F013) | Bloqué externe | Enregistrement `ovpt_official` Google Drive / OneDrive (ou repli `bring_your_own` Q-08) et comptes/jetons réels Drive, OneDrive, Notion (Q-09). |
| `EXT-BROWSER` (F019 / Q-18) | Bloqué externe | Couple épinglé `Chrome for Testing` + `chromedriver` du même build sur macOS `arm64` et Ubuntu `x86_64`. |
| `EXT-OS` & UX `Q-20` (F014/F015/F019) | Bloqué externe | Tests WebView OS native (`Wry`/WebKit/WebKitGTK), `VoiceOver`/`Orca` (`WCAG 2.2 AA`), et sessions d’observation UX non-développeurs `Q-20` GUI et TUI. |

### M6 — Bloqué

Sécurité, isolation `strict` Q-05 et adaptateur AI-Guard F017

[Fiche](goals/g0007-m6/goal.md) · [Journal](goals/g0007-m6/journal.md)

Socle F017/F018 intégré sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` (`18 passed, 4 not_run, 0 failed` dans [`qualification/m6/exit.md`](../../qualification/m6/exit.md)). Restent ouverts :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| Relais Linux `bwrap`/`seccomp` (`QualifiedHostIsolationProbe`) | Fail-closed intentionnel | Câbler relais UDS↔TCP dans `--unshare-net` et descripteur `--seccomp <fd>` dans `unleash-process-host`, puis qualifier sur Ubuntu (`EXT-OS`). |
| `EXT-GUARD` (F017) | Bloqué externe | Connecter `HttpGuardAdapter` à un endpoint AI-Guard réel OVPT (contrat/TLS/révocation/pannes). |
| `EXT-OS` / `EXT-DIST` (F018) | Bloqué externe | Qualifier `launchd`/`systemd --user` au logout, matrice pannes disque et compléter les `4` lignes `EV-F018` (`001,003,006,008`). |

### M7 — Bloqué

Recette A–Z, F018 pannes/restauration, `unleash-update`, packaging macOS/Ubuntu, SBOM, OSS

[Fiche](goals/g0008-m7/goal.md) · [Journal](goals/g0008-m7/journal.md)

Socle technique et packaging candidat verts `5/5` en CI [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` ; bilan consolidé et inventaire des `9` portes externes consignés dans [`qualification/m7/exit.md`](../../qualification/m7/exit.md#inventaire-exhaustif-des-portes-externes-restantes-avant-release-v1-ext-).

| Porte externe | Statut | Pièces attendues de Louis / OVPT |
| --- | --- | --- |
| `EXT-DIST` & `EXT-OSS` | Bloqué externe | Developer ID OVPT, Hardened Runtime + notarisation DMG, `.deb` Ubuntu, clés Ed25519 production updater, antériorité marque, raison sociale/contact sécurité, SBOM/notices par binaire. |
| `EXT-OS` | Bloqué externe | Relais Linux `bwrap`/`seccomp` dans `unleash-process-host`, backend OS keyring/dialogue natif GUI, matrice `macOS 15–27` & `Ubuntu 24.04/26.04` (`launchd`/`systemd --user`, `VoiceOver`/`Orca`, `ext4`, `A–O/W–Z`). |
| `EXT-GUARD` / `EXT-DOC` / `EXT-BROWSER` / `EXT-MODEL*` / `Q-20` | Bloqué externe | Endpoint AI-Guard réel, clients/comptes OAuth, `chromedriver` appairé, clés `gpt-6.1-sol`/`claude-fable-5-2`, poids locaux `H1`/`H2`, sessions UX humaines `Q-20`. |

### g0010-aifm-worker-pull — Tranche 1 : Bootstrap opt-in worker AIFM C12 (ADR-24) — En cours

[Fiche](goals/g0010-aifm-worker-pull/goal.md) · [Journal](goals/g0010-aifm-worker-pull/journal.md)

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| Qualification banc Docker `shared` (`aifm1`) | Exécution complète `fmt`, `clippy --workspace`, `doc`, `test`, `t_g0010_01..09`, `t_f001_008`, `SBOM`, `validate.py` verts sur le commit final | Sous-agent Tranche 1 |
| Clôture AIFM/AI-Guard (`claim-start`, contrat v2) | Endpoint `/internal/v1/worker-missions/claim-start`, mandat métier fermé v2, vérificateur Pod UID réel | Équipes AIFM & AI-Guard (`qualification/aifm/slice1-handoff.md`) |

## Travaux à venir
