# Exemples exécutables OVPT Unleash

Ce répertoire regroupe 8 parcours prêts à exécuter contre les vrais binaires `unleash` et `unleashd` (sans mocks métier).

## Prérequis rapides

1. Compiler les binaires et les assets Web (ou vérifier votre poste) :
   ```sh
   make doctor
   make build
   ```
2. Chaque exemple fonctionne de deux façons :
   - **Validation statique (`--check`)** : vérifie les fichiers JSON/TOML/CSV et la présence des binaires sans lancer de flux coûteux (`make examples-check`).
   - **Exécution réelle (`run.sh` ou `make example-<nom>`)** : exécute le scénario de bout en bout sur un daemon isolé (ou actif), nettoie ses ressources temporaires à la fin et n'affiche aucun secret (`INV-052`).

## Catalogue des 8 exemples

| # | Dossier | Commande `make` | Ce que vous apprenez |
| --- | --- | --- | --- |
| 01 | [01-first-project-and-mission/](01-first-project-and-mission/README.md) | `make example-01-first-project` | Créer un projet, assigner une mission et lire les reçus durables sans copier-coller d'UUID |
| 02 | [02-workflow-simple/](02-workflow-simple/README.md) | `make example-02-workflow-simple` | Brouillon `unleash.workflow.v1.2` linéaire (3 étapes), validation, publication et run `succeeded` |
| 03 | [03-workflow-intermediate-branching/](03-workflow-intermediate-branching/README.md) | `make example-03-workflow-intermediate` | Branchement conditionnel `choice`, dry-run multi-chemins et politique `retry_policy` |
| 04 | [04-workflow-complete-multi-agents/](04-workflow-complete-multi-agents/README.md) | `make example-04-workflow-complete` | Orchestration `parallel` + `choice` + `for_each`, politique de sécurité et tour LLM optionnel |
| 05 | [05-automation-and-schedules/](05-automation-and-schedules/README.md) | `make example-05-automation` | Automatisation F019 CSV (`template.replay-rows`), `model_policy=forbidden` et frontière Q-21 (cron externe) |
| 06 | [06-providers-configuration/](06-providers-configuration/README.md) | `make example-06-providers` | Tous les presets ADR-28 (OpenAI, Anthropic, Gemini `x-goog-api-key`, Ollama, LM Studio, llama.cpp, MLX, vLLM, mTLS) |
| 07 | [07-web-ui-and-oidc/](07-web-ui-and-oidc/README.md) | `make example-07-web-oidc` | Configs TOML `unleash-web` (`none` local et `oidc` Keycloak `ovtp-ops`), CSRF/Origin et santé `/api/v1/auth/status` |
| 08 | [08-unleash-with-ai-guard/](08-unleash-with-ai-guard/README.md) | `make example-08-ai-guard` | Protocole `GuardPort v1.1` mTLS+HMAC (`allow`, `deny`, `approval_v1` humain et kill-switch) |

## Tout vérifier ou tout lancer d'un coup

```sh
make examples-check   # Contrôle syntaxique + prérequis sur les 8 exemples
make examples-all     # Exécute réellement les 8 scénarios bout en bout
```
