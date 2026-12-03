# Travaux en cours et à venir

Vue générée à partir des fiches `goal.md`. Les décisions et preuves sont conservées dans leurs journaux.

[Programme V1](goals/g0000-v1/goal.md) · 3/8 jalons clos

## Travaux en cours

### M3 — Bloqué

Workflows, contrats, compétences, hiérarchie & automatisations : F005, F008, F006, F007, F004, F019

[Fiche](goals/g0004-m3/goal.md) · [Journal](goals/g0004-m3/journal.md)

Socle technique intégré sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` avec banc Docker `pub16` vert (`1 769` campagne + `44` `--ignored` + `92` Vitest GUI dont `14` `workflowRun`, `t_audit_w2a_intent_compiler` `7`, `t_audit_w2c_contract_truth` `17`, `t_audit_w2c_worker_contracts` `10`, `t_v1_ipc_3b_c/d`, `t_v1_store_2d/2f`). Preuves réconciliées [`qualification/m3/exit.md`](../../qualification/m3/exit.md) : **`14 passed, 28 partial, 6 not_run, 0 failed`** (`F005` `4/5/1`, `F006` `6/3/1`, `F007` `0/14/4`, `F008` `4/6/0`) ; `F004` (`0/10/2`) et `F019` (`6/12/0`) suivies dans [M5](goals/g0006-m5/goal.md).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F005..F008` `not_run`/`partial` (`6` + `28`) | Tests dédiés pour `EV-F005-007`, `EV-F006-005` (`BoundOverflow`), `EV-F007-004/007/011/015` et matrice complète `T-F007-016` | À compléter avant clôture V1 |
| MySQL distant, macOS & E2E `B, I, J, K` | `t_f002_mysql_*` (`EXT-MYSQL`), `Rust (macos-latest)` sur `d68ec0ff` et scénarios complets modèles réels | `EXT-MYSQL`, `EXT-OS`, `EXT-MODEL`, `EXT-MODEL-LOCAL` |

### M4 — Bloqué

Travail réel dans les repositories : F010, F009, enrichissement F016

[Fiche](goals/g0005-m4/goal.md) · [Journal](goals/g0005-m4/journal.md)

Socle F009/F010 intégré sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` et vert dans le banc Docker `pub16`. Preuves réconciliées [`qualification/m4/exit.md`](../../qualification/m4/exit.md) : **`2 passed, 14 partial, 8 not_run, 0 failed`** (`F009` `1/8/3`, `F010` `1/6/5`) avec `t_f009_discovery_receipt_ipc` (`11`), `t_f010_list_worktrees_ipc` (`2`), `t_f010_prepare_integration_ipc` (`3`), `t_v1_store_2c` (`8`), `t_v1_ipc_3b_d` (`7`) et `t_audit_w1d_reliability` (`3`).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F009/F010` `not_run` (`8/24`) | Tests dédiés pour `F009-006/007/012` et `F010-002/005/007/008/010` | Campagne nominative restante |
| Scénarios polyglottes `A, C..G, L` & FS | Réconciliation crash FS `ext4`, conflits sémantiques multi-dépôts et agents réels | `EXT-OS`, `EXT-MODEL` |

### M5 — Bloqué

Expérience complète & connecteurs : F013, F014 (10 espaces), F015 (10 espaces), F016, parcours guidé Q-20

[Fiche](goals/g0006-m5/goal.md) · [Journal](goals/g0006-m5/journal.md)

Socle complet M5 intégré sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` (`8 passed, 77 partial, 2 not_run, 0 failed` dans [`qualification/m5/exit.md`](../../qualification/m5/exit.md)). Restent bloqués hors périmètre local :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EXT-DOC` (F013) | Bloqué externe | Enregistrement `ovpt_official` Google Drive / OneDrive (ou repli `bring_your_own` Q-08) et comptes/jetons réels Drive, OneDrive, Notion (Q-09). |
| `EXT-BROWSER` (F019 / Q-18) | Bloqué externe | Couple épinglé `Chrome for Testing` + `chromedriver` du même build sur macOS `arm64` et Ubuntu `x86_64`. |
| `EXT-OS` & UX `Q-20` (`GATE-GUIDED`) | Bloqué externe | Parité gestuelle WebView OS native (`Wry`/WebKit/WebKitGTK) + vrai PTY, `VoiceOver`/`Orca` (`WCAG 2.2 AA`), dialogue natif GUI, et `5` sessions GUI + `3` TUI non-développeurs + validation Louis. |

### M6 — Bloqué

Sécurité, isolation `strict` Q-05 et adaptateur AI-Guard F017

[Fiche](goals/g0007-m6/goal.md) · [Journal](goals/g0007-m6/journal.md)

Socle F017/F018 intégré sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` (`9 passed, 10 partial, 3 not_run, 0 failed` dans [`qualification/m6/exit.md`](../../qualification/m6/exit.md)). Restent ouverts :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EXT-LINUX-ISOLATION` (F017 `bwrap`/`seccomp`) | Bloqué infra Linux | Exécuter réellement `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` sur hôte/VM Linux autorisant les user namespaces (câblage déjà vérifié en banc par `W3A`). |
| `EXT-GUARD` (F017) | Bloqué externe | Connecter `HttpGuardAdapter` à un endpoint AI-Guard réel OVPT (contrat/TLS/révocation/pannes). |
| `EXT-OS` / `EXT-DIST` (F017/F018) | Bloqué externe | Dialogue natif GUI (`secret_bridge`), trousseau OS déverrouillé, `Rust (macos-latest)` Seatbelt post-`d68ec0ff`, `launchd`/`systemd --user` au logout, et `3` lignes `EV-F018` (`003,006,008`). |

### M7 — Bloqué

Recette A–Z, F018 pannes/restauration, `unleash-update`, packaging macOS/Ubuntu, SBOM, OSS

[Fiche](goals/g0008-m7/goal.md) · [Journal](goals/g0008-m7/journal.md)

Socle technique, remédiations d'audit W1–W3, `SEC-006`, AIFM Tranche 1 et packaging candidat verts localement en Docker `pub16` et packaging hôte sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` ; bilan consolidé et séparation travaux internes vs portes externes dans [`qualification/m7/exit.md`](../../qualification/m7/exit.md#séparation-explicite-des-restes-à-faire-avant-release-v1).

| Porte externe / Suite ouverte | Statut | Pièces attendues de Louis / OVPT |
| --- | --- | --- |
| `EXT-DIST` & `EXT-OSS` | Bloqué externe | Developer ID OVPT, Hardened Runtime + notarisation DMG, Authenticode Windows, `.deb` Ubuntu, ancres compile-time `UNLEASH_RELEASE_MANIFEST_URL` / `UNLEASH_RELEASE_PUBLIC_KEY_HEX`, antériorité marque, contact sécurité, `EXT_OSS_ATTESTED`, SBOM/notices par binaire. |
| `EXT-LINUX-ISOLATION`, `EXT-MYSQL`, `EXT-OS` | Bloqué infra / CI | Exécution userns AppArmor Ubuntu nu (`bwrap+seccomp`), serveur MySQL 8.4 TLS (`23` tests `t_f002_mysql_*`), dialogue natif GUI (`secret_bridge`), matrice `macOS 15–27` & `Ubuntu 24.04/26.04` (`launchd`/`systemd --user`, `VoiceOver`/`Orca`, `ext4`, `A–O/W–Z`), relance `Rust (macos-latest)` & `cargo-deny`. |
| `EXT-GUARD`, `EXT-DOC`, `EXT-BROWSER`, `EXT-MODEL*`, `GATE-GUIDED` | Bloqué externe / Humain | Endpoint AI-Guard réel, clients/comptes OAuth, `chromedriver` appairé, clés `gpt-6.1-sol`/`claude-fable-5-2`, poids locaux `H1`/`H2`, `5` sessions GUI + `3` TUI non-développeurs `Q-20` + validation esthétique de Louis. |

## Travaux à venir
