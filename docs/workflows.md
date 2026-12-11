# Workflows `unleash.workflow.v1.2` : conception, validation & exécution

Unleash exécute des définitions fermées (`schema_version: "unleash.workflow.v1.2"`) validées statiquement avant toute publication et normalisées en JSON canonique **RFC 8785** (`normalized_digest` SHA-256). Une version engagée par un run est strictement immuable.

## Cycle de vie d'un workflow

```mermaid
flowchart LR
    Draft["1. CreateWorkflowDraft\n(Brouillon JSON v1.2)"]
    Val["2. ValidateWorkflowDraft\n(Schéma, bornes, pointeurs, RFC 8785)"]
    Sim["3. SimulateWorkflow\n(Dry-run sans effet externe)"]
    Pub["4. PublishWorkflowVersion\n(Version immuable vN)"]
    Run["5. CreateRun + StartRun\n(Exécution durable harness)"]
    Done["6. GetRun\n(succeeded / failed / stopped)"]

    Draft --> Val --> Sim --> Pub --> Run --> Done
```

## Anatomie des nœuds disponibles (`v1.2`)

| Nœud (`kind`) | Rôle | Champs obligatoires clés |
| --- | --- | --- |
| `sequence` | Enchaînement ordonné d'étapes | `id`, `steps` (`[Node, ...]`) |
| `action` | Feuille d'opération qualifiée | `operation` (`{id, version}`), `contract_profile`, `scope_key`, `inputs`, `timeout_seconds`, `max_attempts`, `retry_policy` |
| `choice` | Branchement conditionnel déterministe | `cases` (`[{when, then}]`), `otherwise` |
| `parallel` | Branches concurrentes avec jointure | `branches` (`[Node, ...]`), `join` (`all` \| `any_success` \| `quorum`) |
| `for_each` | Itération bornée par lots | `items` (`{"source": "path", "path": "/input/lots"}`), `max_items` (`1..=10000`), `batch_size` (`1..=1000`), `body`, `after_batch?` |
| `repeat` | Boucle bornée avec garde de sortie | `body`, `until`, `max_iterations` (`1..=100`) |
| `fail` | Échec explicite typé | `code`, `message` |

Les champs racine obligatoires d'un document sont `schema_version` (`"unleash.workflow.v1.2"`), `workflow_id`, `version`, `name`, `description`, `model_policy`, `bindings`, `budget`, `body` et `completion.success_when`.

### Règle critique sur les pointeurs de projection (`ProjectionPath`)

Tout champ `path` (dans une garde `when`, un `for_each.items.path` ou `ActionInput::Path`) doit commencer par `/` et viser exclusivement l'une des **4 racines autorisées** :
- `/input/...` (paramètres d'entrée du run)
- `/results/...` (sorties structurées d'une étape précédente, ex. `/results/ingest/status`)
- `/facts/...` (faits de projection)
- `/items/...` ou `/items` (collection d'itération `for_each`)

## Politique modèles & garde-fous

- `model_policy: "forbidden"` : garantit qu'aucun appel LLM ne peut être émis transitivement pendant l'exécution (rejeu purement mécanique et auditable).
- `model_policy: "allowed_bounded"` : autorise des étapes assistées par modèle dans les bornes de budget, jetons et politiques d'isolation actives.

## Tester immédiatement les 4 paliers

```sh
make demo-workflow LEVEL=simple         # Exemple linéaire 3 étapes
make demo-workflow LEVEL=intermediate   # Branchement choice
make demo-workflow LEVEL=complete       # parallel + choice + for_each
make demo-workflow LEVEL=complex        # Multi-branches complet
```

Pour les payloads complets et prêts à l'emploi, consultez :
- [`examples/02-workflow-simple/`](../examples/02-workflow-simple/README.md)
- [`examples/03-workflow-intermediate-branching/`](../examples/03-workflow-intermediate-branching/README.md)
- [`examples/04-workflow-complete-multi-agents/`](../examples/04-workflow-complete-multi-agents/README.md)

![Atelier Workflows jusqu'à 26 étapes](assets/workflow-26-steps-workbench.png)
