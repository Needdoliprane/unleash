# g0021-stack-e2e-ovtp-ops — Montage de la stack complète Unleash & tests E2E sur Keycloak mutualisé `ovtp-ops`

- Statut : in_progress
- Demandé : 2026-12-07T21:02:12+01:00 par l'utilisateur (Mandat Agent Neon Unleash + Mandat générique migration Keycloak `ovtp-ops`) ; outil : Antigravity
- Branche : `goal/g0021-stack-e2e-ovtp-ops` ; base : `dev@ea71f553`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Règle globale permanente Handoff & Traçabilité** : ancrer `.claude/rules/handoff-traceability.md` dans `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, maintenir `HANDOFF.md` à la racine et le refléter dans `.claude/state/current-state.md`.
2. **Prévol & build complet reproductible** : compiler tous les binaires Rust (`unleashd`, `unleash`, `unleash-process-host`, `unleash-agent-worker`, `unleash-tui`) et le bundle `apps/gui-renderer/dist`, établir la baseline unitaire/intégration/frontend.
3. **Montage complet & migration vers `ovtp-ops`** : livrer et démarrer la stack locale reproductible `unleashd` (socket Unix `0600`, zéro TCP, `INV-032`) + `unleash-web` derrière Nginx TLS (`https://unleash.ovpt.localhost:17432`) raccordée au realm `unleash` du Keycloak 26.8.2 mutualisé `/Volumes/personal_folder/ovtp-ops` (`https://sso.ovpt.test:18440/realms/unleash`, réseau Docker `ovtp-identity`, CA `ovtp_ops_public_ca:ro`), ainsi que les composants d'exécution (`unleash-process-host`, `unleash-model-router` local/stub sans budget payant, vérification `unleash-browser`).
4. **Campagne E2E complète (nominal + adversarial)** :
   - Auth & BFF (`unleash-web`) : OIDC PKCE S256 (`unleash-operator` → cookie `__Host-unleash_session`, zéro token navigateur), refus `unleash-viewer` (`403`), refus jeton cross-realm d'un autre realm `ovtp-ops`, refus CA invalide, CSRF/Host/Origin/Sec-Fetch-Site/SSE/logout, modes `password` Argon2id, `one_time_code`, refus `none` distant.
   - Parcours métier Unleash : workflow versionné `v1.1`/`v1.2` (création/publication/exécution/reprise + traçabilité ledger SQLite), `ActionBroker` + `GuardPort` fail-closed (indisponible / `deny` / `require_approval`), automatisations supervisées (`F019`) + cohérence SSE temps réel.
5. **Correctifs ciblés + vérification complète** : corriger tout défaut bloquant découvert avec test de non-régression dédié, re-vérifier `ovtp-ops/scripts/verify.py`, intégrer sur `dev`, livrer `HANDOFF.md` complet et vérifier la CI.

## Rattachement

Jalon : Post-M7 E2E & intégration `ovtp-ops` (`ADR-25`, `ADR-27`) — Features : F001, F003, F005, F011, F012, F014, F015, F017, F019 — Invariants : INV-003, INV-032, INV-046, INV-052, INV-054, INV-056, INV-057.

## Actions de clôture ouvertes

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| Gouvernance Handoff & Traçabilité | `.claude/rules/handoff-traceability.md`, `AGENTS.md`/`CLAUDE.md`/`GEMINI.md` et [`HANDOFF.md`](../../../HANDOFF.md) validés à `0 errors` | En cours sur `goal/g0021-stack-e2e-ovtp-ops` (ROOT) |
| Stack locale reproductible `ovtp-ops` | `deploy/web/compose.ovtp-ops.yaml` + Nginx TLS `https://unleash.ovpt.localhost:17432` + `unleashd` + `unleash-web` sur `ovtp-identity` + `ovtp_ops_public_ca:ro` | À déployer et qualifier (ROOT) |
| Campagne E2E Auth/BFF & Métier | Preuves réelles OIDC (`unleash-operator`/`unleash-viewer`/cross-realm/CA/logout), Argon2id/OTP/`none` distant, Workflow `v1.2` + ledger, `ActionBroker`+`GuardPort` fail-closed, `F019` + SSE temps réel | À exécuter après démarrage stack (ROOT) |

## Résultat

En cours d'exécution ; voir [`HANDOFF.md`](../../../HANDOFF.md) et le [journal](journal.md).
