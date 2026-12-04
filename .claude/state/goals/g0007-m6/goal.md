# g0007-m6 — Sécurité, confinement `strict`, adaptateur AI-Guard et reprise/sauvegarde

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (banc Docker `unleash-bench-m4b-20261125`) ; rapport [`qualification/m6/exit.md`](../../../../qualification/m6/exit.md)

## Objectif

Livrer F017 complet (broker, confinement `strict` Q-05, hygiène secrets `INV-052`, adaptateur HTTP/HTTPS AI-Guard `unleash-guard-adapter`) et F018 complet (capsule de restauration, diagnostic `ReadOnlyRecovery`, purge Q-12).

## Critères de sortie

- [x] `F017` interne : `0 passed, 12 partial, 0 not_run` (après réconciliation `revue-18.md` sur `EV-F017-001, 002`) — broker, isolation Linux `bwrap`/`seccomp` (`t_audit_w3a_strict_isolation` + Piste B bootstrap scrub), `HttpGuardAdapter` HMAC + mTLS réel (`track_b_priv003_*`), rédaction `30` formes d'args SQLite & `argv` (`track_b_priv001_*`, `track_b_a02_102_*`), TTL `secret_bridge` (`t_priv_002_*`), révocation/expiration atomique (`track_b_a04_*`, `store_a04_*` + `HostDropGuard` `FIXTURE-001`), enum fermé AIFM (`R7-011`) et rattachement `T-F017-013 -> EV-F017-007` (`R7-008`).
- [x] `F018` interne : `0 passed, 7 partial, 3 not_run` (après réconciliation `revue-18.md` sur `EV-F018-004`) — drainage workers, rotation `FUN-010`, barrière `W1-R`, reprise Piste A (`t_a01_103_*`, `t_g0011_corrupt_ledger_*`), et garde GUI restauration (`qualifTrackD`).
- [ ] Portes externes `EXT-LINUX-ISOLATION`, `EXT-GUARD` (`GUARD-001` inclus sous mandat complet AI-Guard), `EXT-OS` (`macos-latest`, dialogue natif GUI, trousseau déverrouillé, `launchd`/`systemd --user`, `EV-F018-003,008`), plus scénario interne `EV-F018-006` (`R7-006`) et sous-clauses `EV-F017-001/002/004/006/007` & `EV-F018-001/002/004/007/009`.

## Actions de clôture ouvertes

Socle F017/F018 intégré et réconcilié selon `revue-18.md` (**`0 passed, 19 partial, 3 not_run, 0 failed`** dans [`qualification/m6/exit.md`](../../../../qualification/m6/exit.md)). Restent ouverts :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EV-F018-006` (`AccountingMismatch`, `R7-006`) | Ouvert interne | Rédiger et exécuter localement la réconciliation `AccountingMismatch` (multi-fournisseurs/coûts divergents, sans dépendance `EXT-OS` ni `EXT-DIST`) + compléments `EV-F017-004/006/007` & `EV-F018-001/002/007/009`. |
| `EXT-LINUX-ISOLATION` (F017 `bwrap`/`seccomp`) | Bloqué infra Linux | Exécuter réellement `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` sur hôte/VM Linux autorisant les user namespaces (câblage déjà vérifié en banc par `W3A`). |
| `EXT-GUARD` (F017 `EV-F017-007..012`) | Bloqué externe | Connecter `HttpGuardAdapter` à un endpoint AI-Guard réel OVPT (contrat/TLS/révocation/cohérence cache/pannes). |
| `EXT-OS` (`F017`/`F018` `EV-F018-002,003,008`) | Bloqué externe | Dialogue natif GUI (`secret_bridge`), trousseau OS déverrouillé, `Rust (macos-latest)` Seatbelt sur `e39d2431`, `launchd`/`systemd --user` au logout, `C12` inter-boot et hibernation OS `EV-F018-003,008`. |
