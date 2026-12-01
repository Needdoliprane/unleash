# g0005-m4 — Travail réel dans les repositories

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` (CI `46656756009` 5/5 `success`) ; rapport [`qualification/m4/exit.md`](../../../../qualification/m4/exit.md)

## Objectif

Livrer F010 et F009 et enrichir F016. Le [plan M4](../../../plans/v1-implementation-plan.md#m4--travail-réel-dans-les-repositories) couvre l’isolation des worktrees, la coordination Git, l’intégration protégée par comparaison de la cible et le contexte du dépôt.

## Critères de sortie

- [x] Inventaire lecture seule, worktrees isolés, refus Q-10 `blocked_target_checkout` sans toucher un checkout humain, CAS `PublishIntegration` et connaissance/indexation F009 vérifiés en CI (`t_v1_store_2c`, `t_v1_ipc_3b_d`, `git_inspector`, `worktree_inventory`).
- [ ] Couverture nominative `EV-*` des `18/24` lignes encore `not_run` (`F009`, `F010`) et scénarios E2E `A, C..G, L` complets sur matrice `EXT-OS` (`ext4` Ubuntu 24.04/26.04 LTS et macOS 15–27).

## Actions de clôture ouvertes

Socle F009/F010 intégré sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` et vert `5/5` dans l’exécution CI [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009). Preuves [`qualification/m4/exit.md`](../../../../qualification/m4/exit.md) : **`6 passed, 18 not_run, 0 failed`** (`F009` `2/12`, `F010` `4/12`) avec `t_f009_discovery_receipt_ipc` (`11`), `t_f010_list_worktrees_ipc` (`2`), `t_f010_prepare_integration_ipc` (`3`), `t_v1_store_2c` (`8`), `t_v1_ipc_3b_d` (`7`).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F009/F010` `not_run` (`18/24`) | Raccordement nominatif `t_f009_nnn_*` / `t_f010_nnn_*` des unitaires (`21` `unleash_daemon` (`13 + 8`) + `7` `unleash_protocol`) et suites de vague | Campagne nominative à trancher par ROOT |
| Scénarios polyglottes `A, C..G, L` & FS | Réconciliation crash FS `ext4`, conflits sémantiques multi-dépôts et agents réels | `EXT-OS`, `EXT-MODEL` |
