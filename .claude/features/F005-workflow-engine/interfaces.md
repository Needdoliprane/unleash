# F005 — Interfaces proposées

Les libellés d’erreur métier de cette feature sont des `reason_code` dans l’enveloppe canonique [IPC](../../architecture/ipc-and-apis.md), sous une classe commune telle que InvalidArgument, ContractViolation, CapabilityDenied, RevisionConflict ou OutcomeUnknown ; ils ne définissent pas un transport concurrent.
Toutes les mutations utilisent l'enveloppe commune avec `command_id`, `expected_revision` et acteur résolu serveur. Exemple du payload opérationnel avec des empreintes illustratives.

```json
{
  "mission_id": "00000000-0000-4000-8000-000000000120",
  "source": {
    "kind": "workflow_version",
    "id": "workflow.feature",
    "version": 1,
    "digest": "sha256:1111111111111111111111111111111111111111111111111111111111111111"
  },
  "purpose": "operational",
  "predecessor_run_id": null,
  "selection_reason": "Version publiée sélectionnée par le plan de mission",
  "scope_ref": "sha256:2222222222222222222222222222222222222222222222222222222222222222"
}
```

Pour `kind=automation_version`, `source` porte la référence exacte `id`/`version`/`digest` de la version d'automatisation, `data_revision_ref` et `automation_mode` ; paramètres et limites restent dans le payload ([IPC](../../architecture/ipc-and-apis.md)).

`CreateRun` accepte source.kind workflow_version ou automation_version, avec référence exacte et données lorsque applicables, puis retourne run, digest de définition, révision initiale, bindings résolus et slots non liés. Un `predecessor_run_id` désigne un successeur unique (Q-03) : CreateRun est refusé `ResourceBusy/PREDECESSOR_NOT_TERMINAL` (retry_class=after_refresh) tant que le prédécesseur n'est pas terminal, et `InvalidArgument/SUCCESSOR_EXISTS` si ce prédécesseur a déjà un successeur direct. `StartRun` vérifie préconditions et réserve les premiers budgets. Pour un Run `automation_version`, `StartRun` porte le digest de l'`EffectPreview` lu par `GetRun` sur le Run `prepared`, ou le `preview_digest` de `GetSetupPreview` pour une préparation guidée ; un changement de version, de données, de mandat ou de fait référencé invalide ce digest et `StartRun` est refusé `ContractViolation/STALE_EVIDENCE` ([aperçu](../../specs/reusable-automations.md#aperçu-autorisation-et-effets)). `PauseRun`, `ResumeRun` et `CancelRun` produisent un reçu avec état, intention et actions encore en réconciliation. `BindRole` exige slot vierge, référence exacte, discovery receipt et justification ; le retour inclut digests et événements RoleBound/SkillBound.

Le parcours IPC de `CreateRun` pour une source `workflow_version` opérationnelle reçoit dans l’enveloppe le projet, l’ID du run et la révision de création zéro. Il reçoit le triplet exact `id`, `version` et `digest` de la source, la mission, le motif de sélection et le digest `scope_ref` du manifeste retenu à la révision courante de la mission. Le serveur résout la clé persistante à partir de la publication unique pour ce digest et vérifie l’ID logique et la version dans les octets de la définition. Un prédécesseur éventuel relève de la même mission. Le reçu commun référence `workflow-run:<run_id>` et couvre `RunCreated`. Le rejeu utilise le digest de l’enveloppe publique.

`GetRun` lit `run_id` dans le projet de l’enveloppe. Il restitue l’état, la révision, la version et le digest de définition, le digest du plan et les slots fixes ou non liés dans `plan`, avec un watermark transactionnel. Les coordonnées d’un ancien run restent lisibles avec `plan: null` lorsqu’aucun plan de ce format n’a été engagé. La source automation, les références séparées d’entrées et de budget ainsi que les détails de progression conservent leurs critères de livraison.

Le parcours opérationnel de `StartRun` cible le run préparé et sa révision dans l’enveloppe, avec un payload vide. Le writer vérifie le projet actif, le mandat courant et le plan retenu. Il suit le premier enfant des séquences jusqu’à la tâche d’entrée et retient le contrat de son skill d’entrée dans le rôle fixé. L’activation initiale exige un budget d’activations positif et des durées bornées dans la définition publiée. Le run passe à `running` dans la même transaction que la tâche et son étape `ready`, les échéances du run et de l’étape, `RunStarted`, `NodeActivated`, l’outbox et le reçu. L’échéance de la tâche respecte aussi celle du run. Le rejeu rend le même reçu et une révision périmée laisse le run intact.

Un nœud `fail` à la racine de la définition épinglée engage le démarrage et l’échec non traité dans la même transaction. Le run termine `failed` à la nouvelle révision, avec le même instant de début et de fin et un débit d’une activation. Les registres de tâches, d’invocations et d’échéances restent vides pour ce run. Après `RunStarted`, `RunTerminated` conserve l’état et la fin du run, les empreintes engagées et le diagnostic du nœud (`definition_node_id`, `code`, `message`). Le reçu `completed` décrit l’engagement de cette commande et son rejeu rend le même reçu. Les profils v1.1 et v1.2 acceptent un plafond d’exécutions agentes nul pour cette entrée.

Les choix, actions et branches initiales relèvent du reducer général. La consommation des échéances, la progression suivante, les sources automation et l’admission du worker restent à raccorder. Une réservation monétaire est attribuée par le writer à l’action et à la requête tarifée bornée avant leur dispatch.

Le port interne de préparation d’un run opérationnel utilise une version de workflow publiée et un manifeste de scopes retenu par la mission à sa révision exacte. Le document de scopes V1 porte `schema_version`, `mission_id`, `mission_revision` et `scopes`. Chaque clé de `scopes` donne `scope_id` et `scope_revision`. La référence d’objet de la mission porte le champ `scope_manifest:<mission_revision>`. Le writer revalide cette révision et la référence avant le commit.

Le plan effectif V1 du run reprend la version et le digest de définition, l’identité et la révision de la mission, le digest du document de scopes, les scopes résolus et les slots. Un slot fixe retient la version et le digest du rôle, de son skill d’entrée, des skills et des profils de contrat déclarés. Le résolveur couvre les entrées publiées de portée globale ou projet. Un slot tardif porte `state=unbound`, son niveau, son plafond et sa référence de profil. Le run `prepared`, le plan et les références des sources, `RunCreated` et le reçu s’engagent ensemble. L’activation d’un run préparé par ce port vérifie le manifeste exact, le binding du nœud, son scope et la version du contrat. L’interpréteur de progression, le raccord IPC et le traitement de `BindRole` restent des étapes distinctes.

`SubmitObservation` est réservé aux adaptateurs authentifiés. Il reçoit action, activation, principal d’exécution agent ou replay_worker, invocation optionnelle selon ce principal, epoch, type d'observation, références de contenu et état de résultat. Un worker ne peut se déclarer adaptateur Git pour fabriquer une observation de merge. `GetRun` retourne définition effective, état, activations, compteurs, bindings et blocages. `SubscribeEvents` avec filtre run doit reprendre depuis stream_id et after_sequence durables sans imposer une resynchronisation par conversation.

Les événements comprennent RunCreated, RunStarted, NodeActivated, EffectRequested, ObservationRecorded, ContractEvaluated, BranchStopRequested, JoinClosed, RunBlocked et RunTerminated. La version d'un payload est portée par son `event_type` : un changement incompatible crée un nouveau type d'événement ([event-model](../../architecture/event-model.md#enveloppe-dévénement)) ; `schema_version` versionne l'enveloppe. Le reducer déduplique les événements entrants ; des noms identiques ne suffisent pas, une identité stable est requise.

Une erreur contient code, run, activation éventuelle, révision courante et action recommandée. `UnresolvedEffect` retourne les références nécessaires à la réconciliation, sans autoriser la répétition. `BindingAlreadyEngaged` retourne la version effective et l'identifiant d'engagement. Les interfaces sont internes proposées ; aucune de ces méthodes n'est annoncée comme API existante d'un fournisseur.

### Liste des runs par projet

`ListRuns` exige l’UUID non nul du projet dans l’enveloppe de lecture. Le payload fermé accepte `page_size` de 1 à 100 (50 par défaut) et `opaque_cursor` (omis ou nul pour la première page). Un curseur non nul comporte de 1 à 512 caractères alphanumériques ASCII, tirets ou underscores. Le daemon applique la même autorisation de lecture et les mêmes règles de visibilité que `GetRun` avant de paginer. Une portée hors mandat rend `ScopeDenied/ACCESS_DENIED` indépendamment de l’existence du projet. Un projet absent dans la portée du demandeur rend `NotFoundOrHidden`.

La page contient `project_id`, `items`, `next_cursor` et `coverage.status=complete`. Chaque entrée donne `run_id`, `mission_id`, `workflow_version_id`, `state`, `revision` et `purpose` du run durable. La version engagée est conservée même après une nouvelle publication. Le plan, ses empreintes et les détails du run restent accessibles via `GetRun` avec les mêmes `project_id` et `run_id`.

Le tri suit l’UUID canonique croissant du run. Le curseur reprend après le dernier run renvoyé dans ce projet et cette lignée d’autorité. `next_cursor` vaut `null` lorsqu’aucune autre entrée autorisée ne suit, y compris pour une page vide. Le watermark de la réponse est celui de la transaction qui lit la page. La couverture porte sur les runs visibles à cette lecture, avec la pagination indiquée. Chaque nouvelle page peut observer des écritures plus récentes. Pour rafraîchir le début de la liste, repartir sans curseur.

Un curseur mal formé ou associé à un autre projet ou à une autre opération rend `InvalidArgument`. Un curseur de la même portée dont la lignée n’est plus servie rend `ResyncRequired/CURSOR_EXPIRED` avec `retry_class=after_refresh`. Le client repart alors de la première page. Le serveur réapplique l’autorisation à chaque page. Aucun total de runs cachés ni effet externe ne découle de la lecture.

Voir les fixtures de [requête](../../examples/ipc-list-runs-query.json) et de [réponse](../../examples/ipc-list-runs-response.json). Ces exemples décrivent le contrat wire. Le raccord au daemon et les parcours clients restent à vérifier.

### Persistance d'une activation de tâche

`ActivateWorkflowTask` est un port interne du Store. Le reducer
fournit les coordonnées de l'activation logique, le contrat et le
scope résolus ainsi que les digests de la définition et du plan
effectif. L'enveloppe cible la révision exacte du run. La disponibilité
de l'étape, le binding et le budget relèvent de la décision du reducer.

Le Store vérifie que le run actif référence les mêmes digests et que
la définition est retenue par la version épinglée. Il vérifie les octets
et le nœud `task` hors transaction, avec sa borne de tentatives. Le
writer revalide la lignée, l'époque, le run, la portée et la référence
active. Il engage dans la même transaction l'étape et la tâche
initiales `ready`, la révision suivante du run, le reçu et
`NodeActivated`. La tâche commence en révision 1.

Pour ce nœud, l'événement appartient à l'agrégat du run. Il porte
`run_id`, `workflow_version_id`, `definition_hash`,
`definition_node_id`, `step_id`, `task_id`, `iteration_vector`,
`step_attempt` et `state`. Le vecteur vient de l'itération
persistante ou vaut `[]` hors boucle. Le reçu référence `task:<task_id>`.
Le rejeu exact relit le reçu. Une autre commande sur la même activation
logique ne duplique pas la tâche. Affectation et admission suivent leurs
propres transitions.

### Collecte d'une sortie de tentative

Le port interne de collecte conserve les octets originaux d'une sortie JSON
bornée pour la tentative en cours. Le Store vérifie le curseur exact
d'`InvocationStarted`, la révision et la réservation de cette tentative.
Le rejeu des mêmes octets retourne le même digest. Une autre sortie pour
cette tentative, ou un objet retenu sous un type incompatible, est refusé.
La collecte seule laisse inchangés l'état de la tentative, l'état du run et
la réservation.

### Snapshot de qualification

Une évaluation F019 utilise le Run commun de source workflow_version avec purpose=evaluation, candidat/digest et cible autorisée. Le snapshot immuable est marqué qualification_only dans les métadonnées de version ; il n’est pas une version publiée sélectionnable en exécution opérationnelle. Le broker vérifie cette visibilité et l’autorité de qualification avant CreateRun/StartRun. Les colonnes purpose/candidate_ref du Run et visibility du snapshot relient les preuves sans modifier les octets exécutés. Le contrat détaillé est dans [F019](../F019-reusable-automations/technical-design.md).

## Projection des étapes observées

`GetRun` retourne toujours `steps`, au plus 1000 éléments, et `steps_coverage={status,limit:1000}`. `status` vaut `complete` ou `truncated` selon la couverture de la lecture transactionnelle. Le tri est déterministe par nœud de définition, vecteur d'itération, tentative et identifiant d'étape.

Chaque élément fermé contient `step_id`, `definition_node_id`, `iteration_vector`, `step_attempt`, `state` et `revision`, avec `iteration_id` optionnel. Les composantes du vecteur et la tentative sont des uint32, la tentative commence à 1. Les états observés sont `ready`, `queued`, `running`, `waiting_evidence`, `awaiting_decision`, `blocked`, `succeeded`, `failed` et `cancelled`. Les références et révisions sont celles des lignes durables du run autorisé dans le projet de l'enveloppe.

Les champs optionnels `duration_ms`, `approval_required` et `failure_code` proviennent de la même lecture transactionnelle. La durée retrace un début et une fin conservés dans le journal pour la même tentative de tâche ou le même bail de worker de rejeu. Elle vaut un entier JSON exact positif ou nul. Un événement absent, élagué ou relié à une autre tentative laisse la durée absente. La lecture omet aussi la durée si l'horloge de fin précède celle de début.

`approval_required` vaut `true` tant qu'une action durable du même projet, run et step attend l'accord humain. L'état `awaiting_decision` décrit la décision d'étape. `failure_code` est le motif durable d'un échec relié à l'activation exacte, par le lien causal de clôture de la tâche ou les identifiants d'étape et de worker du rejeu. Ces champs sont omis en l'absence de preuve.

`terminal_observation` projette l’événement complet `RunTerminated` de ce run et de ce projet lorsqu’il désigne un nœud de la définition engagée. Cette forme fermée porte `event_id`, `event_type=RunTerminated`, `definition_node_id`, `state`, `observed_at_ms` et `revision`, plus `code` et `message` optionnels. Le champ `code` lit le code de l’événement ou son motif en l’absence de code. Un arrêt d’entrée peut ainsi être observé sans activation. Une garde d’achèvement peut fermer le run en échec après une étape réussie.

Le graphe relie les observations à la définition engagée. Les étapes absentes, les observations non appariables et la couverture tronquée restent visibles comme limites. Les temps d'étape qui ne sont pas persistés restent absents.

Chaque action mécanique projetée peut aussi porter `replay_actions[].definition_node_id`. Cette coordonnée provient du `leaf_id` déclaré par le driver dans l'événement durable `ActionDispatchStarted`, pour les mêmes action, run et étape. Elle est absente si l'événement complet n'est plus conservé ou si la coordonnée n'est pas attestée. La clé `provider_idempotency_key` n'est jamais analysée pour fabriquer cette liaison. L'état durable de l'action reste lisible lorsque cette provenance a été élaguée.

`replay_actions[].duration_ms` retrace une paire complète `ActionDispatchStarted` et `ActionObservedSuccess` ou `ActionObservedFailure` de la même action dans le même flux. Une issue réconciliée sans observation appariable laisse le temps absent.


### Sorties observées des actions replay (V2)

`GetRun.replay_actions[].outputs` est optionnel et omis sans objet `outputs` d’un événement complet `ActionObservedSuccess` du même run/action/step. Il n’est jamais `null` et n’est reconstruit ni depuis une clé d’idempotence, ni depuis le seul état `succeeded`/`replayed_confirmed`. Une preuve élaguée ou une ancienne observation dépourvue de sorties laisse les gardes dépendantes en état inconnu.

Les formes publiques actuelles sont fermées et liées au type d’action :

- `demo.data.observe` : exactement `{mutation_count:0}` pour l’observation locale réellement accomplie. Aucun `safe_to_continue`, `effect_state`, artefact ou rapport n’est déduit. Une action `demo.data.render` sans producteur daemon est refusée avant dispatch, sans fausse sortie.
- `demo.data.reconcile` : exactement `{report_complete:true,report_content_hash,report_digest,left_source_digest,right_source_digest,data_revision_id,summary,all_matched,mutation_count:0}`. Les quatre digests sont `sha256:` suivi de 64 hexadécimaux. `summary` est fermé : compteurs entiers non négatifs `left_row_count`, `right_row_count`, `matched_count`, `missing_left_count`, `missing_right_count`, `mismatch_count`, `duplicate_count` et tableau `amount_totals` d’objets fermés `{column,left_total_minor,right_total_minor,delta_minor}`. Les montants sont des chaînes décimales canoniques i128 exactes, de `-170141183460469231731687303715884105728` à `170141183460469231731687303715884105727`, sans conversion en nombre flottant JSON. Le schéma impose les bornes entières JSON sûres aux compteurs, sans borne métier inférée sur le nombre d’écarts.

`report_complete:true` atteste le calcul et la publication du rapport, même avec écarts (`all_matched:false`). `report_content_hash` est le SHA-256 RFC 8785 du rapport JSON complet dans le CAS ; il est distinct du digest métier `report_digest`. La référence possédée par l’action (`source_field=outputs.report_content_hash`) et `ActionObservedSuccess.outputs` sont publiés atomiquement. Sorties événement : au plus 65536 octets RFC 8785 ; rapport CAS : au plus 33554432 octets, refus explicite au-delà. Une reprise conserve les sorties réellement retenues, sans recalcul ni redispatch d’un rapport déjà confirmé.

Autorités wire : `schemas/ipc-query-response.schema.json` (`replay_observation_outputs`, `replay_csv_outputs`, `replay_csv_summary`, `replay_csv_amount_totals`, `decimal_i128`) ; exemple `examples/ipc-get-run-steps-response.json`. Producteurs : `ipc/workflows_auto/replay_reconcile.rs`, port d’observation locale et projection `workflow_run_projection.rs`. Consommateurs GUI/TUI : projection en lecture, sans autorité déduite des sorties.
