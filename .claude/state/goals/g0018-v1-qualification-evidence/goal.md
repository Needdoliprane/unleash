# g0018-v1-qualification-evidence — Campagne pré-tag V1, comblement des 19 `not_run` internes et rafraîchissement des 240 `EV-*.json`

- Statut : done
- Demandé par Louis le 6 décembre 2026 (séquence « 2, 1 et 3 »).
- Branche locale `goal/g0018-v1-qualification-evidence`, code qualifié `4f7c4039992c37495230778643a777b0eb7f0322`.

## Objectif reformulé

1. Écrire des tests d’intégration réels, déterministes et portables Linux/macOS pour les **19 exigences internes `not_run`** restantes (`F004`, `F005`, `F006`, `F007`, `F009`, `F010`, `F011`, `F018`) et corriger tout écart de production découvert en TDD.
2. Exécuter la campagne multi-bancs complète (Docker Linux, macOS Apple Silicon, 5/5 tests live cloud `claude-haiku-5-5` & `gpt-6-luna`, GUI Renderer, outillage & standalone) sur un SHA verrouillé et régénérer mécaniquement les **240 `qualification/evidence/EV-*.json`** avec audit strict (`0` artefact manquant, `0` témoin absent des journaux, `240/240` `/bin/sh -n` rc `0`, zéro promotion indue).

## Résultats vérifiés (`4f7c4039`)

- **Nouveaux tests & correctifs** : `22` nouveaux tests contractuels (`12` Lot A + `10` Lot B) + correctifs production (`accounting_reconciliation.rs`, résolution multi-namespaces `repository > project > global`, `ExecutionVersionsAvailability`, `StorageLowSpace` dans `rebuild_index`, `ReasonCode::ToolUnavailable` dans `terminal_service.rs`, `Box::pin(run_worker)`, `ESRCH` procfs Linux dans `process_identity.rs`).
- **Multi-bancs** : Docker Linux (`2 254` workspace + `54` fixtures, `fmt`/`clippy`/`rustdoc -D warnings`, `TS_RS_DRIFT=0`), macOS Apple Silicon (`2 279` workspace + `58` fixtures dont `t_f001_001_macos_default_rendezvous_starts_the_real_daemon`, `cargo-deny` OK), Live Cloud (`5/5`), GUI Renderer (`61/61` fichiers, `487/487` tests), `tools/` (`37/37`), `check_standalone_dependencies.py` OK.
- **240 `EV-*.json`** : **`22 passed` (+11), `216 partial`, `2 not_run` (0 interne, uniquement `EXT-OS` `EV-F018-003` & `EV-F018-008`), `0 failed`** ; `qualification/m7/exit.md` mis à jour.
