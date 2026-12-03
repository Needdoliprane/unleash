# g0005-m4 — Travail réel dans les repositories

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (banc Docker `pub16`) ; rapport [`qualification/m4/exit.md`](../../../../qualification/m4/exit.md)

## Objectif

Livrer F010 et F009 et enrichir F016. Le [plan M4](../../../plans/v1-implementation-plan.md#m4--travail-réel-dans-les-repositories) couvre l’isolation des worktrees, la coordination Git, l’intégration protégée par comparaison de la cible et le contexte du dépôt.

## Critères de sortie

- [x] Inventaire lecture seule, worktrees isolés, refus Q-10 `blocked_target_checkout`, `FUN-008` `GetWorkspaceDiff` (`t_audit_w1d_reliability`), CAS `PublishIntegration` et connaissance/indexation F009 vérifiés en Docker `pub16` (`t_v1_store_2c`, `t_v1_ipc_3b_d`, `git_inspector`, `worktree_inventory`).
- [ ] Couverture nominative `EV-*` des `8/24` lignes encore `not_run` (`F009-006/007/012`, `F010-002/005/007/008/010`) et scénarios E2E `A, C..G, L` complets sur matrice `EXT-OS` (`ext4` Ubuntu 24.04/26.04 LTS et macOS 15–27).

## Actions de clôture ouvertes

Socle F009/F010 intégré sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` et vert dans le banc Docker `pub16`. Preuves réconciliées [`qualification/m4/exit.md`](../../../../qualification/m4/exit.md) : **`2 passed, 14 partial, 8 not_run, 0 failed`** (`F009` `1/8/3`, `F010` `1/6/5`) avec `t_f009_discovery_receipt_ipc` (`11`), `t_f010_list_worktrees_ipc` (`2`), `t_f010_prepare_integration_ipc` (`3`), `t_v1_store_2c` (`8`), `t_v1_ipc_3b_d` (`7`) et `t_audit_w1d_reliability` (`3`).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F009/F010` `not_run` (`8/24`) | Tests dédiés pour `F009-006/007/012` et `F010-002/005/007/008/010` | Campagne nominative restante |
| Scénarios polyglottes `A, C..G, L` & FS | Réconciliation crash FS `ext4`, conflits sémantiques multi-dépôts et agents réels | `EXT-OS`, `EXT-MODEL` |
