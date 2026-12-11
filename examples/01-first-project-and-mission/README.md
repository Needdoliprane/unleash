# Exemple 01 — Premier projet, mission & reçus durables

## Objectif

Créer un projet OVPT Unleash, y rattacher une mission à politique `mechanical`, inspecter l'instantané d'état (`GetStateSnapshot`) et relire le reçu durable d'opération — le tout en une seule commande avec extraction automatique des UUID.

## Lancer en 1 commande

Depuis la racine du dépôt :

```sh
make example-01-first-project
```

Ou directement :

```sh
sh examples/01-first-project-and-mission/run.sh --check   # Vérification syntaxique
sh examples/01-first-project-and-mission/run.sh           # Exécution réelle
```

## Fichiers clés

- [`payloads.json`](payloads.json) : paramètres de création projet et d'assignation de mission.
- [`run.sh`](run.sh) : orchestre `unleash project create`, `AssignMission`, `snapshot` et `receipt` avec extraction JSON automatique.

## Résultat attendu

- Projet créé (`CreateProject`) et mission activée (`AssignMission`) sur un daemon isolé (ou actif).
- `GetStateSnapshot` confirme la présence du projet et de la mission active.
- `GetCommandReceipt` renvoie l'état terminal du reçu durable sans erreur ni copier-coller manuel.
