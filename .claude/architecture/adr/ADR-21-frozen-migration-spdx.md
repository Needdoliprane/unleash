# ADR-21 — Mentions SPDX des migrations SQLite historiques

**Statut : accepté le 26 novembre 2026 (arbitrage technique de réalisation).**

## Contexte

Le point 4 de l’[ADR-14](ADR-14-local-data-oss.md#licence-et-marque-q-06) place la mention SPDX dans chaque fichier source OVPT. Le Store charge les sept migrations ci-dessous avec `include_str!` et enregistre le SHA-256 de leur SQL intégral. À l’ouverture d’une base, il compare l’empreinte du script à celle déjà enregistrée. Ajouter un commentaire dans le SQL modifie l’empreinte et empêche la réouverture d’une base qui a appliqué la migration.

## Décision

Cette décision révise le placement de la mention SPDX pour les sept migrations suivantes, dans `crates/unleash-store/src/migrations/`.

- `v015_provider_probe_transport_contexts.sql`
- `v016_terminal_renewal_intents.sql`
- `v017_terminal_control_refusals.sql`
- `v018_terminal_release_intents.sql`
- `v019_provider_service_launches.sql`
- `v020_workflow_activation_budget.sql`
- `v021_settings_model_policy_history.sql`

Placer à côté de chacun de ces scripts un fichier du même nom suivi de `.license`. Le fichier adjacent contient la mention de copyright OVPT de `NOTICE` et `SPDX-License-Identifier: Apache-2.0`. Préserver les octets des sept scripts. Appliquer la règle d’en-tête d’ADR-14 aux autres sources OVPT. [Convention REUSE 3.3](https://reuse.software/spec-3.3/#comment-headers)

## Vérification

Pour [EXT-OSS](../../plans/readiness-checklist.md), comparer les sept blobs SQL à leur version de référence et vérifier les sept mentions adjacentes dans l’archive source.
