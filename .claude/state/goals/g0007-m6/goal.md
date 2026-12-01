# g0007-m6 — Sécurité, confinement `strict`, adaptateur AI-Guard et reprise/sauvegarde

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` (CI `46656756009` 5/5 `success`) ; rapport [`qualification/m6/exit.md`](../../../../qualification/m6/exit.md)

## Objectif

Livrer F017 complet (broker, confinement `strict` Q-05, hygiène secrets `INV-048`, adaptateur HTTP/HTTPS AI-Guard `unleash-guard-adapter`) et F018 complet (capsule de restauration, diagnostic `ReadOnlyRecovery`, purge Q-12).

## Critères de sortie

- [x] `F017` : `12/12` `EV-F017-*` `passed` en CI (`t_f017_001..012`, `t_f017_regressions` `36`, `t_f017_strict_isolation_and_egress` `13`, `t_f017_guard_adapter` `7` + `5` unitaires `HttpGuardAdapter` HMAC fail-closed).
- [x] `F018` : `6/10` `EV-F018-*` `passed` + suites `t_f018_012..015` et isolement `ReadOnlyRecovery` sur UDS (`t_v1_ipc_3b_a/b`).
- [ ] Câblage du relais Linux UDS↔TCP / `--seccomp <fd>` dans `unleash-process-host` (levant `Unenforceable` dans `QualifiedHostIsolationProbe`), qualification réelle `EXT-GUARD` et matrice `EXT-OS`.

## Actions de clôture ouvertes

Socle F017/F018 intégré sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` (`18 passed, 4 not_run, 0 failed` dans [`qualification/m6/exit.md`](../../../../qualification/m6/exit.md)). Restent ouverts :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| Relais Linux `bwrap`/`seccomp` (`QualifiedHostIsolationProbe`) | Fail-closed intentionnel | Câbler relais UDS↔TCP dans `--unshare-net` et descripteur `--seccomp <fd>` dans `unleash-process-host`, puis qualifier sur Ubuntu (`EXT-OS`). |
| `EXT-GUARD` (F017) | Bloqué externe | Connecter `HttpGuardAdapter` à un endpoint AI-Guard réel OVPT (contrat/TLS/révocation/pannes). |
| `EXT-OS` / `EXT-DIST` (F018) | Bloqué externe | Qualifier `launchd`/`systemd --user` au logout, matrice pannes disque et compléter les `4` lignes `EV-F018` (`001,003,006,008`). |
