# Exemple 04 — Workflow complet multi-étapes (`parallel` + `choice` + `for_each`) & profils modèles

## Objectif

Orchestrer un workflow avancé combinant branches parallèles (`parallel`, jointure `all`), aiguillage conditionnel (`choice`), boucle bornée par lots (`for_each`), profil fournisseur déclaré (`SetProviderProfile`) et politique de sécurité projet (`SetPolicy`), avec tour de synthèse LLM réel optionnel si `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` ou `GOOGLE_API_KEY` est présent en RAM.

## Lancer en 1 commande

```sh
make example-04-workflow-complete
```

Ou avec appel modèle réel (clé chargée uniquement en RAM) :

```sh
OPENAI_API_KEY="sk-..." sh examples/04-workflow-complete-multi-agents/run.sh
```

## Fichiers clés

- [`workflow.json`](workflow.json) : graphe `unleash.workflow.v1.2` (`parallel` + `choice` + `for_each`).
- [`provider-profile.json`](provider-profile.json) : définition d'un profil local `ollama` enregistré pour la mission (aucun secret).
- [`run.sh`](run.sh) : enregistre politique + profil, valide/publie/exécute le workflow et réalise un tour LLM réel si `OPENAI_API_KEY` est défini.

## Résultat attendu

- Politique projet et profil fournisseur enregistrés sans fuite de secret.
- Workflow multi-étapes exécuté jusqu'à `state: "succeeded"`.
- Si `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` ou `GOOGLE_API_KEY` est fourni en RAM : tour conversationnel réel enregistré puis clé éphémère retirée du trousseau.
