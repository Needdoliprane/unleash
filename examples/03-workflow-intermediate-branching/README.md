# Exemple 03 — Workflow intermédiaire avec branchement conditionnel (`choice`) & simulation

## Objectif

Construire un workflow `unleash.workflow.v1.2` comportant un branchement conditionnel (`choice` sur `/results/ingest/status`), des politiques de réessai bornées (`read_only`) et la transmission d'entrées entre étapes, puis exécuter à la fois la simulation à blanc (`SimulateWorkflow`) et le run réel sur `unleashd`.

## Lancer en 1 commande

```sh
make example-03-workflow-intermediate
```

Ou directement :

```sh
sh examples/03-workflow-intermediate-branching/run.sh --check
sh examples/03-workflow-intermediate-branching/run.sh
```

## Fichiers clés

- [`workflow.json`](workflow.json) : graphe avec nœud `choice` évaluant `/results/ingest/status` (et alternative `otherwise`).
- [`run.sh`](run.sh) : valide, simule via `SimulateWorkflow` (2 scénarios de fixtures), publie `v1` et exécute sur `unleashd`.

## Résultat attendu

- Validation `status: "valid"` + empreinte canonique RFC 8785.
- Simulation `SimulateWorkflow` vérifiant les chemins atteignables sans effet externe.
- Exécution réelle terminée à `state: "succeeded"`.
