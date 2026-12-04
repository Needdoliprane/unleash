# g0005-m4 — Travail réel dans les repositories

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (banc Docker `unleash-bench-m4b-20261125`) ; rapport [`qualification/m4/exit.md`](../../../../qualification/m4/exit.md)

## Objectif

Livrer F010 et F009 et enrichir F016. Le [plan M4](../../../plans/v1-implementation-plan.md#m4--travail-réel-dans-les-repositories) couvre l’isolation des worktrees, la coordination Git, l’intégration protégée par comparaison de la cible et le contexte du dépôt.

## Critères de sortie

- [x] Inventaire lecture seule, worktrees isolés, refus Q-10 `blocked_target_checkout`, `FUN-008` `GetWorkspaceDiff` (`t_audit_w1d_reliability`), CAS `PublishIntegration` + durcissements Piste A (`t_a01_203_*`), et connaissance/indexation F009 vérifiés en Docker `e39d2431`.
- [ ] Couverture nominative `EV-*` des `8/24` lignes encore `not_run` (`F009-006/007/012`, `F010-002/005/007/008/010`), clauses temporelles `T-F009-005` (`R7-003`/`A06-004`), déplacement refs post-préparation `T-F010-004` (`R7-004`/`A06-114`) et scénarios E2E `A, C..G, L` complets sur matrice `EXT-OS`.

## Actions de clôture ouvertes

Socle F009/F010 intégré sur `e39d2431d29cef6ea9af8c72117d8875360a1044` et vert dans le banc Docker. Preuves réconciliées [`qualification/m4/exit.md`](../../../../qualification/m4/exit.md) : **`0 passed, 16 partial, 8 not_run, 0 failed`** (`F009` `0/9/3`, `F010` `0/7/5`) avec ajouts Piste A (`t_a01_203_reconcile_outcome_unknown_integration_*`, `t_a01_203_cas_pre_update_race_*`).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F009/F010` `not_run` (`8/24`) & sous-clauses `R7-003/004` | Tests dédiés pour `F009-006/007/012`, `F010-002/005/007/008/010`, algorithme temporel `T-F009-005` et déplacement de branches `T-F010-004` | Campagne nominative restante |
| Scénarios polyglottes `A, C..G, L` & FS | Réconciliation crash FS `ext4`, conflits sémantiques multi-dépôts et agents réels | `EXT-OS`, `EXT-MODEL` |
