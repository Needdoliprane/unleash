# Workflows `unleash.workflow.v1.2` : conception, validation & exécution

Unleash exécute des définitions fermées (`schema_version: "unleash.workflow.v1.2"`) validées statiquement avant toute publication et normalisées en JSON canonique **RFC 8785** (`normalized_digest` SHA-256). Une version engagée par un run est strictement immuable.

## Cycle de vie d'un workflow

```mermaid
flowchart LR
    Draft["1. CreateWorkflowDraft\n(Brouillon JSON v1.2)"]
    Val["2. ValidateWorkflowDraft\n(Schéma, bornes, pointeurs, RFC 8785)"]
    Sim["3. SimulateWorkflow (optionnel)\n(Dry-run sans effet externe)"]
    Pub["4. PublishWorkflowVersion\n(Version immuable vN)"]
    Run["5. CreateRun (+ inputs) + StartRun (+ expected_preview_digest)\n(Exécution durable harness)"]
    Done["6. GetRun\n(succeeded / failed / cancelled)"]

    Draft --> Val --> Pub --> Run --> Done
    Val -.-> Sim
```

## Anatomie des nœuds disponibles (`v1.2`)

| Nœud (`kind`) | Rôle | Champs obligatoires clés |
| --- | --- | --- |
| `sequence` | Enchaînement ordonné d'étapes | `id`, `steps` (`[Node, ...]`) |
| `action` | Feuille d'opération qualifiée | `operation` (`{id, version}`), `contract_profile`, `scope_key`, `inputs`, `timeout_seconds`, `max_attempts`, `retry_policy` (les opérations `publication_only` sont refusées `CapabilityDenied` avant engagement au `StartRun`) |
| `choice` | Branchement conditionnel déterministe | `cases` (`[{when, then}]`), `otherwise` (1er cas vrai exclusif ; `otherwise` jamais visité si une branche correspond) |
| `parallel` | Branches concurrentes avec jointure | `branches` (`[Node, ...]`), `join` (`all` \| `any_success` \| `quorum` — `quorum` exige `required_successes`) |
| `for_each` | Itération bornée par lots | `items` (`{"source": "path", "path": "/input/lots"}`), `max_items` (`1..=10000`), `batch_size` (`1..=1000`), `body`, `after_batch?` (paramètres épinglés via `CreateRun.inputs`) |
| `repeat` | Boucle bornée avec garde de sortie | `body`, `until`, `max_iterations` (`1..=100`) |
| `fail` | Échec explicite typé | `code`, `message` |

Les champs racine obligatoires d'un document sont `schema_version` (`"unleash.workflow.v1.2"`), `workflow_id`, `version`, `name`, `description`, `model_policy`, `bindings`, `budget`, `body` et `completion.success_when`. Les échéances `budget.max_duration_seconds` sont armées en base (`workflow_timers`) et consommées de façon déterministe (`RunEvent::DeadlineExceeded`).

### Règle critique sur les pointeurs de projection (`ProjectionPath`)

Tout champ `path` (dans une garde `when`, un `for_each.items.path` ou `ActionInput::Path`) doit commencer par `/` et viser exclusivement les racines autorisées par le compilateur :
- `/input/...` (paramètres épinglés à `CreateRun.inputs`)
- `/results/...` (sorties structurées d'une étape précédente, ex. `/results/ingest/status`)
- `/facts/...` (faits de projection)
- `/items/...` ou `/items` (collection d'itération `for_each` ; dans le corps d'une boucle, l'item courant est résolu via `/item/...`)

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

La fiche joint l’empreinte de l’aperçu à `StartRun`. Si le serveur répond `STALE_EVIDENCE`, elle relit le run et attend votre confirmation avant tout nouvel envoi.

Un nœud `fail` interrompt sa séquence simulée. La règle de jonction détermine si une branche parallèle en échec fait échouer la simulation.

Si la branche retenue n’entre pas dans la boucle, sa clôture libère le worker et sa réservation sans compter de ligne fictive. Un curseur déjà avancé reste soumis aux contrôles de fin.

« Workers de replay observés » inclut aussi les workers terminés. Le détail de chaque état reste dans la projection du run.

Les gardes de simulation dans `for_each` voient l’index, la valeur et l’empreinte de la ligne courante. Une collection absente rend l’exploration partielle.

Le délai d’une action démarre à son envoi. À l’échéance du run ou de l’action, le moteur refuse une réussite tardive. Un effet incertain conserve sa place et son bail jusqu’à réconciliation. Le balayage suivant clôt le run en échec avec `DEADLINE_EXCEEDED`.

Avec `for_each`, le simulateur passe par `after_batch` après chaque lot complet et après le dernier lot incomplet. Les gardes du lot disposent des bornes, du nombre de lignes terminées et de `is_last`. Un tableau vide ne déclenche aucune action. Un échec arrête la boucle et une limite de simulation laisse la trace partielle.
