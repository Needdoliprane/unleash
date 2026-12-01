# M6 — Sécurité, confinement `strict`, adaptateur AI-Guard et reprise/sauvegarde

Évaluation du jalon M6 (`F017` `security-sandbox-broker-guard`, `F018` `recovery-backup-maintenance`) sur `origin/dev@f4122395e4fc45180173c4296d53972e8767bb90` (CI GitHub Actions [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) `5/5` `success`). Ce jalon remplace les preuves partielles de M1 pour `F017` (`11` fichiers) et `F018` (`6` fichiers) par l'ensemble des preuves complètes à la révision courante.

## Parcours et briques vérifiés en CI

- **F017 — Broker d'actions, isolation `strict` Q-05, hygiène secrets `INV-052` et adaptateur AI-Guard (`12/12` `EV-F017-*` `passed`)** :
  - Matrice `crates/unleash-action-broker/tests/t_f017_001`..`012` (`14` tests) + `t_f017_regressions` (`36` tests) + `6` unitaires : couches d'autorité, médiation broker, secrets, capacités IPC, confinement, défense anti-injection, révocation et snapshots initiaux.
  - **Isolation stricte & proxy egress** (`t_f017_strict_isolation_and_egress`, `13` tests dans `unleash-platform` + `process_host_runtime` sous macOS) : profils déterministes Seatbelt `/usr/bin/sandbox-exec` (`WorkspaceCommand`, `LocalManagedService` — `RETEX-016`), plan Linux `build_linux_bwrap_plan` (`--unshare-net`, `LinuxSeccompFilter`), `EgressProxy` bloquant SSRF, redirections `3xx` et mandats révoqués, rédaction d'URL sans fuite et tampon secret zéroïsé `RedactedSecretInput` / `Zeroizing<Vec<u8>>`.
  - **Adaptateur AI-Guard HTTP/HTTPS fail-closed (`unleash-guard-adapter`)** : `t_f017_guard_adapter` (`7` tests d'intégration sur double HTTP loopback + `5` unitaires) vérifiant `HttpGuardAdapter` (vérification `HMAC-SHA-256` des réponses avec `subtle`, refus fail-closed sur panne réseau/timeout/réponse invalide sans retries automatiques, états de santé `CheckHealth`, neutralisation des attributs et zéro fuite de clé/bearer dans `Debug`/`Display`/erreurs).
  - **Frontières IPC & GUI `INV-052`** : `NativeSecretImportSpec` avec `deny_unknown_fields` (`unleash-gui/src/secret_bridge.rs`, `t_m7_gui_bridges`), `t_v1_ipc_3b_a` (`security_recovery` `14` ops) et `t_v1_store_2f` (redaction et autorisations).
- **F018 — Sauvegarde, restauration par capsule complète, diagnostic `ReadOnlyRecovery` et purge Q-12** :
  - Suite `EV-F018-*` : `EV-F018-002`, `004`, `005`, `007`, `009`, `010` `passed` sur `f4122395` (`t_f018_002_actions_approvals`, `t_f018_004_reconcile_outcome`, `t_f018_005_lineage_manifest`, `t_f018_007_actions_snapshot` `6`, `t_f018_007_capsule_restore` `1`, `repro_f018_007` `1`, `t_f018_009_*` `4`, `t_f018_010_*` `10`).
  - Suites complémentaires M6 en CI : `t_f018_012_broker_phases` (`14`), `t_f018_013_backup_request` (`14`), `t_f018_014_maintenance_manifest` (`5`), `t_f018_015_open_classified` (`3` — préflight RO sans initialisation de répertoires), `t_m1_corrupt_diagnostic` (`4`), `t_m1_request_backup_ipc` (`9`), `e2e_m1_corrupt_start` (`1`), `e2e_m1_restore_lineage` (`1`), et isolement strict des écritures sous `DaemonMode::ReadOnlyRecovery` vérifié sur vrai socket (`t_v1_ipc_3b_a` / `t_v1_ipc_3b_b`).

## Preuves `EV-F017 / EV-F018` générées

Produites par [tools/qualification/gen_m2_evidence.py](../../tools/qualification/gen_m2_evidence.py) depuis les journaux CI `46656756009` (`2026-12-01T13:56:10Z`) :

- **Total M6 (`22` fichiers dans [qualification/evidence/](../evidence/))** : **`18 passed`, `4 not_run`, `0 failed`**.
- **F017** : **`12 / 12 passed`** (`EV-F017-001` à `EV-F017-012`), `0 not_run`, `0 failed`.
- **F018** : **`6 / 10 passed`** (`EV-F018-002`, `004`, `005`, `007`, `009`, `010`), `4 not_run` (`EV-F018-001`, `003`, `006`, `008`), `0 failed`.

## Limites explicites (`INV-048`)

1. **Isolation Linux `bwrap` + `seccomp` dans `QualifiedHostIsolationProbe` (fail-closed intentionnel)** : bien que `unleash-platform::isolation::build_linux_bwrap_plan` construise le plan `--unshare-net` et `LinuxSeccompFilter`, [`QualifiedHostIsolationProbe::probe_isolation`](../../crates/unleash-action-broker/src/isolation.rs#L275-L293) retourne explicitement `IsolationBackendStatus::Unenforceable` (`linux_bwrap_seccomp_and_egress_bridge_not_wired_in_host`) sous Linux tant que le relais UDS↔TCP dans `--unshare-net` et le passage effectif du descripteur `--seccomp <fd>` ne sont pas câblés dans `unleash-process-host`. Aucun repli silencieux vers `standard` n'est possible. Qualification Linux/macOS complète sous **`EXT-OS`**.
2. **`EXT-GUARD`** : `HttpGuardAdapter` est qualifié exclusivement contre un double HTTP loopback local ; la compatibilité protocolaire, les certificats/identifiants et la latence d'un serveur AI-Guard OVPT réel restent ouverts jusqu'à livraison de la porte **`EXT-GUARD`**.
3. **Lignes `EV-F018` `not_run` (`001, 003, 006, 008`) & matrice `EXT-OS`/`EXT-DIST`** : `t_f018_012`..`015` et les tests M1 passent en CI sous d'autres préfixes, mais `EV-F018-001, 003, 006, 008` restent `not_run` faute de témoins `t_f018_001/003/006/008_*` ; l'intégration service système (`launchd`, `systemd --user` au logout) et les pannes disque matérielles relèvent de `EXT-OS` / `EXT-DIST`.
