# Workflows `unleash.workflow.v1.2` : conception, validation & exécution

Unleash exécute des définitions fermées (`schema_version: "unleash.workflow.v1.2"`) validées statiquement avant toute publication et normalisées en JSON canonique **RFC 8785** (`normalized_digest` SHA-256). Une version engagée par un run est strictement immuable.

## Cycle de vie d'un workflow

Le rejeu de `DraftWorkflowFromIntent` par l’API Rust du Store restitue le texte, l’empreinte, la révision et la date de la création, même après une normalisation ou une sauvegarde. Pour lire la dernière révision, utilisez `get_workflow_draft_snapshot`.

Lors du rejeu de `NormalizeWorkflowDraft`, l’API Rust du Store ne restitue le texte que si son empreinte et sa taille correspondent à la normalisation enregistrée. Une modification de mise en forme compatible conserve le résultat initial. Si une édition a remplacé ce contenu, le Store signale `EvidenceUnavailable`. Le reçu d’origine et la version courante du brouillon restent inchangés.

Dans le graphe d’un run, une action qui porte un `definition_node_id` apparaît
sur sa feuille. Une étape parente peut avoir le même `step_id` et conserver son
propre état de traitement. Elle ne comptabilise cette action qu’en l’absence
d’un identifiant de feuille. Les exécutions répétées d’une même feuille restent
distinctes dans son détail.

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

Les champs racine obligatoires d'un document sont `schema_version` (`"unleash.workflow.v1.2"`), `workflow_id`, `version`, `name`, `description`, `model_policy`, `bindings`, `budget`, `body` et `completion.success_when`. Le moteur enregistre dans `workflow_timers` la limite du run (`budget.max_duration_seconds`) au démarrage et le délai de chaque action (`timeout_seconds`) à son envoi. Une action ignorée ne raccourcit pas le run. Une garde de `choice`/`repeat` indéterminée renvoie `GUARD_UNKNOWN`, une boucle `repeat` épuisée renvoie `LOOP_EXHAUSTED`. Une empreinte d’aperçu périmée à `StartRun` exige une nouvelle lecture avant confirmation. Le moteur vérifie aussi les fichiers de rapprochement à leur première utilisation.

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

Les démonstrations lisent et initialisent uniquement la base locale
`unleash-authority.db` du daemon. Si elle manque ou désigne un lien symbolique,
vérifiez la racine des données avant de reprendre. Les instantanés et les index
restent exclus de cette sélection.

La sonde lit les compteurs dans une même transaction SQLite. Un zéro exige
une lecture réussie. Si une table est inaccessible, la sonde échoue et le
scénario ne peut pas conclure à la libération des workers.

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

Le simulateur transmet les résultats connus du dernier enfant réussi d’une `sequence` et de la branche retenue par un `choice`. Pour `parallel`, il regroupe les résultats connus des branches réussies sous `outputs.branches`. Pour `repeat`, il expose `outputs.iterations` et, si la sortie du corps est disponible, `outputs.last_outputs`. Les valeurs métier des actions proviennent du scénario.

Une garde consulte le résultat calculé du bloc en priorité. Une valeur fournie pour le bloc ne peut pas faire réapparaître une branche écartée. Les sorties fictives d’une branche sont prises en compte uniquement si elle a été parcourue avec succès.

Les faits du scénario peuvent arriver en plusieurs fois. Si une garde `exists` attend un fait encore absent, le simulateur laisse le choix en suspens, même si d’autres faits sont fournis. Une clé présente avec la valeur `null` compte comme observée.

La simulation d’un bloc `parallel` s’arrête dès que le seuil de jointure est atteint ou que les branches restantes et indéterminées ne suffisent plus à l’atteindre. Elle conserve le premier code d’échec quand la jointure échoue.

En rejeu, une branche suspendue sur une garde peut encore réussir. Tant que les réussites acquises et les branches en attente peuvent atteindre le seuil, la jointure incomplète demande les faits manquants. Si le seuil devient impossible, le premier échec définitif est conservé.

Dès l’échéance du run ou de l’action, le moteur enregistre l’expiration dans la transaction qui refuse une admission, un démarrage, une observation ou une clôture tardive. Sans effet en attente, le run échoue avec `DEADLINE_EXCEEDED`. Un effet incertain bloque le run et conserve sa place et son bail jusqu’à réconciliation.

Avec `for_each`, le simulateur passe par `after_batch` après chaque lot complet et après le dernier lot incomplet. Les gardes du lot disposent des bornes, du nombre de lignes terminées et de `is_last`. Un tableau vide ne déclenche aucune action. Un échec arrête la boucle et une limite de simulation laisse la trace partielle.

Après la dernière ligne et son éventuel `after_batch`, les choix suivants et la condition de fin lisent le bilan simulé dans `/results/<id>/outputs`. Les valeurs calculées de `item_count`, `completed_count`, `batch_count` et `all_items_completed` remplacent celles du scénario. Un tableau vide donne trois zéros et `all_items_completed=true`. Pour exiger au moins une ligne, utilisez `completed_count > 0`.

Une séquence simulée s’arrête si une étape reste partielle. Chaque ligne et chaque fin de lot disposent de leurs propres résultats de boucles imbriquées.

En replay, un rapprochement CSV dans `after_batch` vérifie les sources épinglées et publie le rapport avant la clôture du lot. Les étapes suivantes du hook peuvent lire ses sorties. Si une source a changé, le rapprochement échoue avec `STALE_EVIDENCE`.

À la reprise d’un rapprochement CSV avec `retry_policy: never`, le moteur restitue l’échec déjà observé et son code de cause lorsqu’il est disponible.

Quand une opération tardive déclenche l’expiration, le pilote diffuse l’événement déjà enregistré aux abonnés. Ils peuvent observer le blocage ou la fin du run sans attendre une nouvelle écriture.

Si le manifeste épinglé est indisponible ou endommagé, le pilote journalise le défaut de lecture et diffère la reprise. Après restauration du manifeste, un nouveau réveil peut poursuivre le même run sous les contrôles de délai, de bail et de réconciliation habituels.

## Lire un rapport dans le terminal

Dans **Reports**, ouvrez le rapport sélectionné avec `GetReportSnapshot`. Son statut reflète cette lecture, même si le catalogue l’indiquait complet. Le panneau des preuves indique le nombre de sources manquantes. Si une actualisation change le statut, rouvrez le rapport pour charger ses lignes à jour.
