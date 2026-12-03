# g0007-m6 — Sécurité, confinement `strict`, adaptateur AI-Guard et reprise/sauvegarde

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (banc Docker `pub16`) ; rapport [`qualification/m6/exit.md`](../../../../qualification/m6/exit.md)

## Objectif

Livrer F017 complet (broker, confinement `strict` Q-05, hygiène secrets `INV-052`, adaptateur HTTP/HTTPS AI-Guard `unleash-guard-adapter`) et F018 complet (capsule de restauration, diagnostic `ReadOnlyRecovery`, purge Q-12).

## Critères de sortie

- [x] `F017` interne : `6 passed, 6 partial, 0 not_run` en Docker `pub16` — broker (`t_f017_001..012`, `t_f017_regressions` `36`), câblage Linux `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` (`t_audit_w3a_strict_isolation` `17`), `HttpGuardAdapter` HMAC + daemon W3B (`t_f017_guard_adapter` `7`, `t_audit_w3b_guard_redaction` `3`) et `OsNativeKeyring::detect_default()` (`t_audit_w3b_keyring` `5`).
- [x] `F018` interne : `3 passed, 4 partial, 3 not_run` + `t_f018_012..015`, drainage/arrêt workers & EOF (`t_audit_w1a_restore_workers` `9`), rotation physique-avant-catalogue `FUN-010`/`W1-B` & rétention fail-closed `restore-barrier.json` (`W1-R`).
- [ ] Portes externes `EXT-LINUX-ISOLATION` (exécution Linux nue userns AppArmor), `EXT-GUARD` (endpoint réel AI-Guard), `EXT-OS` (dialogue natif GUI, trousseau déverrouillé, Seatbelt macOS post-`d68ec0ff`, `launchd`/`systemd --user`) et `EV-F018-003,006,008`.

## Actions de clôture ouvertes

Socle F017/F018 intégré sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` (`9 passed, 10 partial, 3 not_run, 0 failed` dans [`qualification/m6/exit.md`](../../../../qualification/m6/exit.md)). Restent ouverts :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EXT-LINUX-ISOLATION` (F017 `bwrap`/`seccomp`) | Bloqué infra Linux | Exécuter réellement `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` sur hôte/VM Linux autorisant les user namespaces (câblage déjà vérifié en banc par `W3A`). |
| `EXT-GUARD` (F017) | Bloqué externe | Connecter `HttpGuardAdapter` à un endpoint AI-Guard réel OVPT (contrat/TLS/révocation/pannes). |
| `EXT-OS` / `EXT-DIST` (F017/F018) | Bloqué externe | Dialogue natif GUI (`secret_bridge`), trousseau OS déverrouillé, `Rust (macos-latest)` Seatbelt post-`d68ec0ff`, `launchd`/`systemd --user` au logout, et `3` lignes `EV-F018` (`003,006,008`). |
