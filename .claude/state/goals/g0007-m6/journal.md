# Journal g0007-m6

## 1er décembre 2026 — Consolidation M6 et rapport de sortie sur `dev@f4122395`

- Vérification CI [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) (`5/5` `success`) sur `HttpGuardAdapter` (`t_f017_guard_adapter`), isolation Seatbelt / plan `bwrap+seccomp` / `EgressProxy` (`t_f017_strict_isolation_and_egress`), `F017` (`12/12` EV) et `F018` (`6/10` EV + `t_f018_012..015` + `ReadOnlyRecovery`).
- Limite documentée sans contournement (`INV-012`) : `QualifiedHostIsolationProbe` échoue *fail-closed* sous Linux (`linux_bwrap_seccomp_and_egress_bridge_not_wired_in_host`) tant que le relais UDS↔TCP et `--seccomp <fd>` ne sont pas câblés dans `unleash-process-host`.
- Rapport [`qualification/m6/exit.md`](../../../../qualification/m6/exit.md) établi ; jalon marqué `blocked` dans l'attente d'`EXT-GUARD` et `EXT-OS`.
