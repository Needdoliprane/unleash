# Exemple 05 — Automatisations F019 & déclenchement planifié externe (Q-21)

## Objectif

Déployer une automatisation mécanique **zéro-LLM** (`model_policy = forbidden`) via le template `template.replay-rows` : import CSV versionné (`ImportAutomationData`), validation statique, évaluation de qualification, publication immuable (`PublishAutomationVersion`), puis rejeu déterministe ligne à ligne (`StartRun`).

Conformément à la décision **Q-21 (V1)**, `unleashd` n'embarque aucun ordonnanceur calendaire interne (`cron`) : la planification récurrente repose sur votre ordonnanceur OS (`cron`, `systemd timer`, CI) appelant la CLI non interactive [`run_scheduled_cli.sh`](run_scheduled_cli.sh).

## Lancer en 1 commande

```sh
make example-05-automation
```

Ou directement :

```sh
sh examples/05-automation-and-schedules/run.sh --check
sh examples/05-automation-and-schedules/run.sh
```

## Fichiers clés

- [`automation-draft.json`](automation-draft.json) : paramètres du template déterministe `template.replay-rows`.
- [`data/rows.csv`](data/rows.csv) : jeu d'entrée CSV importé de façon immuable dans SQLite.
- [`run_scheduled_cli.sh`](run_scheduled_cli.sh) : wrapper CLI non interactif prêt pour `crontab` ou `systemd`.
- [`run.sh`](run.sh) : exécute tout le cycle F019 et contrôle la terminaison `succeeded`.

## Résultat attendu

- Données CSV scellées par SHA-256 (`ImportAutomationData`).
- Brouillon `template.replay-rows` validé, évalué en mode `replay` sous `model_policy=forbidden` et publié en version `1`.
- Exécution mécanique terminée avec `state: "succeeded"` et curseur par lot consigné dans le journal.
