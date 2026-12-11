# Exemple 08 — Supervision AI-Guard (`GuardPort v1.1` / `approval_v1`)

## Objectif

Démontrer la boucle complète de sécurité **Unleash + AI-Guard** en protocole **`GuardPort v1.1` (`unleash.guard_mapping.approval_v1`)** sur canal HTTPS **mTLS + HMAC-SHA256** :

1. Négociation de capacités `/v1/health` et `/v1/capabilities` (`ReadGuardHealth -> healthy`).
2. Décision `allow` : exécution immédiate d'une sauvegarde (`RequestBackup -> completed`).
3. Décision `deny` : refus fail-closed de l'action par politique AI-Guard.
4. Décision `require_approval` (`approval_v1`) : mise en attente durable (`claimed` / `approval_required`), inspection via `InspectRecovery`, approbation humaine explicite via `ResolveActionApproval(approve)` puis achèvement `completed` + `observed_success`.
5. Révocation d'urgence (**kill-switch**) via `RevokeSecretReference` coupant immédiatement les appels GuardPort suivants.

## Lancer en 1 commande

```sh
make example-08-ai-guard
# ou
make up-guard
```

Ou directement :

```sh
sh examples/08-unleash-with-ai-guard/run.sh --check
sh examples/08-unleash-with-ai-guard/run.sh
```

## Fichiers clés

- [`guard-config.json`](guard-config.json) : modèle `ConfigureGuard` (`guard_required`, `https_mtls`, `unleash.guard_mapping.approval_v1`).
- [`run.sh`](run.sh) : démarre un serveur `GuardPort v1.1` TLS/mTLS+HMAC local (`tools/make/guard_mock.py`), configure `unleashd`, exécute les 4 scénarios et nettoie le trousseau éphémère à la sortie.

## Résultat attendu

- `ReadGuardHealth` passe à `healthy`.
- `allow`, `deny`, `require_approval -> approve -> observed_success` et le kill-switch `RevokeSecretReference` s'exécutent de bout en bout sans exposition de secret.
