# Exemple 02 — Workflow linéaire simple (`unleash.workflow.v1.2`)

## Objectif

Définir un workflow déterministe simple à 3 étapes séquentielles (`observation` → `synthèse` → `vérification`), le valider (`ValidateWorkflowDraft`), le publier en version immuable (`PublishWorkflowVersion`) puis l'exécuter réellement (`CreateRun` → `StartRun`) jusqu'à l'état terminal `succeeded`.

## Lancer en 1 commande

```sh
make example-02-workflow-simple
```

Ou directement :

```sh
sh examples/02-workflow-simple/run.sh --check
sh examples/02-workflow-simple/run.sh
```

## Fichiers clés

- [`workflow.json`](workflow.json) : définition `unleash.workflow.v1.2` (`sequence` à 3 nœuds `demo.data.observe`).
- [`run.sh`](run.sh) : enregistre le brouillon, vérifie la normalisation RFC 8785, publie `v1` et suit le run.

## Résultat attendu

- Validation réussie (`status: "valid"`) avec empreinte `normalized_digest` SHA-256.
- Publication immuable version `1`.
- Exécution réelle terminée sur `state: "succeeded"` et 3 étapes observées.
