# F009 — Interfaces proposées

## Enveloppe commune

Les commandes utilisent l'[enveloppe IPC v2](../../architecture/ipc-and-apis.md#commandenvelope) : protocol_version, request_id, command_id, authority_generation, actor_ref résolu serveur, project_id, aggregate_id, expected_revision, command_type et payload. `command_id` porte l'idempotence ; dans la lignée active, un même identifiant avec un digest différent donne `IdempotencyConflict`. Les exemples ci-dessous sont des fixtures JSON valides et ne décrivent aucune donnée existante. Le schéma discovery V1 est un contrat cible non publié corrigé en R6 puis resserré en R7 (`stream_id` UUID, `namespace_ref` égal à `scope_owner_key`), sans migration V2 ni objets produit supposés.

`DeclareWorkIntent` crée un nouvel agrégat d'intention identifié par l'UUID `aggregate_id` de la commande avec `expected_revision=0`. Son payload fermé contient `category`, `objective`, `mission_id` (UUID ou `null`), `constraints` (tableau de chaînes) et `deadline_at` (date-heure ou `null`). Le serveur dérive et vérifie la portée exacte du projet et de la mission éventuelle depuis l'acteur et son mandat. Un humain peut déclarer une intention sans mission ni dépôt si sa portée l'autorise. Le CommandReceipt retourne l'`aggregate_id` et la `new_revision` engagés. La recherche et la décision ultérieures utilisent cette identité et cette révision.

`DiscoverResources` est une opération explicite du harness. Chaque commande crée un nouvel agrégat de recherche UUID distinct avec `expected_revision=0`, lié à l'intention et à `intent_revision`, sans avancer la révision de l'intention. L'`aggregate_id` engagé identifie la recherche sous `query_id`. Le CommandReceipt porte `result_ref=discovery-query:<UUID>`. L'observation de la page, sa requête et sa couverture sont conservées même si un registre effectivement visité est vide. Un appel de recherche UI sans intention de création reste possible sans produire artificiellement une décision métier.

```json
{
  "command_type": "DiscoverResources",
  "payload": {
    "intent_id": "00000000-0000-4000-8000-000000000101",
    "intent_revision": 1,
    "resource_kinds": ["function", "contract", "test"],
    "query": "normaliser une adresse email pour les comptes clients",
    "scope": {"project_id": "00000000-0000-4000-8000-000000000102", "repo_ids": ["repo-01"], "source_binding_ids": [], "registry_scopes": ["global", "project"]},
    "consumer_context_ref": null,
    "include_unmerged": true,
    "required_freshness": "current_or_explicitly_partial",
    "limit": 20
  }
}
```

Le `consumer_context_ref` peut être `null` lorsque le serveur résout le contexte depuis l'intention et la portée autorisée. Le curseur `opaque_cursor`, facultatif, demande une nouvelle page sous la même intention et sa révision. Chaque page est une nouvelle commande, un nouvel agrégat et une nouvelle observation durable ; elle ne révise pas l'intention. Le nombre de candidats retournés par page est paramétré par `limit`, compris entre 1 et 100. Dans le payload, le projet du scope doit égaler celui de l'enveloppe. Le curseur est lié au projet, au principal, à l’intention/révision, aux filtres et à la collecte d’origine. Un curseur d’une autre portée ou filtres donne `InvalidArgument`. Une collecte ou lignée de ce curseur qui n’est plus servie donne `ContractViolation/DISCOVERY_CURSOR_EXPIRED` avec `retry_class=after_refresh` avant engagement. Pour reprendre, demander la première page avec une nouvelle commande. Une page réapplique les autorisations actuelles et utilise le même catalogue et la même collecte autorisée.

`GetCommandReceipt`, avec le projet, le `command_id` et ce `result_ref`, relit sous watermark **une page réellement engagée** : `query_id`, `intent_id`, `intent_revision`, `project_id`, `command_id`, `result_ref`, `catalog_revision`, `coverage_ref`, `coverage`, `results`, `warnings` et `next_cursor`. Le serveur vérifie à la résolution et à chaque relecture l'autorisation actuelle du projet, de l'acteur, des causes exactes, de la portée et des sources. La variante fermée `discovery_query_response` rend la page dans le [schéma de réponse IPC](../../schemas/ipc-query-response.schema.json). Il ne réexécute aucune recherche et ne reconstruit pas sa provenance. En l'absence d'engagement ou si la référence est incompatible avec cette commande et ce projet, le premier contrat causal actif retourne `NotFoundOrHidden`. Après tombstone, le suivi peut distinguer les métadonnées de commande d'une observation encore conservée. La disponibilité de la page dépend de sa propre rétention et de son autorisation.

`coverage.status` vaut `complete`, `partial`, `stale` ou `unavailable`. Le paramètre `required_freshness` vaut `current` (refus si une source requise est `stale` ou `unknown`) ou `current_or_explicitly_partial` (réponse partielle admise avec limites listées). Un résultat inclut `resource_id`, `kind`, `owner_mission_id` si pertinent, `source_ref: TypedSourceRef`, `consumer_context_ref`, `annotations_observed_at`, méthode/profil/confiance et les états source/code/travail/intégration/fraîcheur/disponibilité. Les limites de couverture sont exposées dans `coverage.limitations` et les avertissements visibles dans `warnings`. Toute couverture non complète explicite ses limites sans détailler les sources interdites. Les annotations suivent [shared-knowledge](../../specs/shared-knowledge.md) ; hors Git, code et intégration valent `not_applicable`. Le serveur filtre les candidats interdits avant calcul du total et ne retourne aucun identifiant de ressource inaccessible. Un projet sans dépôt envoie `repo_ids: []` et les bindings/registres autorisés ; le contexte consommateur désigne ses racines/affectations plutôt qu'un worktree fictif.

`coverage_ref` résout une observation durable : requête, catégories, scope/révision, catalogues et sources consultés même sans résultat, versions/générations/ACL, contexte de profils, curseurs, limites et candidats réellement retournés. La projection `coverage.scope` désigne la portée autorisée de cette page. `coverage.registry_observations` liste les couples type d’entrée et namespace effectivement consultés, avec leur `scope_owner_key` et la date de la visite. Un registre effectivement consulté peut figurer même s’il ne contient aucun candidat. Le serveur filtre aussi la couverture selon les droits. La réponse entière respecte le budget de trame IPC. Si la couverture durable et la page ne tiennent pas dans ce budget, le daemon retourne une erreur explicite. Cette observation reste vérifiable si l'index est reconstruit. Un curseur de pagination et une révision de catalogue ne remplacent pas cette provenance.

```json
{
  "command_type": "RecordDiscoveryDecision",
  "payload": {
    "intent_id": "00000000-0000-4000-8000-000000000101",
    "intent_revision": 1,
    "query_ids": ["00000000-0000-4000-8000-000000000103"],
    "purpose": "pre_creation",
    "decision": "create",
    "strategy": "copy",
    "candidate_ids": ["symbol-normalize-email-7"],
    "justification": "Le domaine conserve la casse locale et retourne une erreur typée ; le helper trouvé transforme toute la chaîne.",
    "target_resource_id": null,
    "target_version_ref": null,
    "supersedes_receipt_id": null,
    "creation_use_id": null,
    "expected_catalog_revision": 89
  }
}
```

`RecordDiscoveryDecision` crée un nouvel agrégat UUID avec `expected_revision=0` et vérifie, avant engagement, que chaque recherche citée appartient à la même intention, à `intent_revision` et au même projet, que son catalogue correspond à `expected_catalog_revision` et reste applicable, et que les autres gardes d'autorité et de fraîcheur sont satisfaites. La décision n'avance pas la révision de l'intention. Le reçu obtenu contient `origin`, les `source_refs` dérivées des recherches, `validation_basis`, la couverture et la relation temporelle `before_creation/observed_after_creation`. Ni origine, ni principal, ni cause, ni générations, ACL ou dates de validation ne sont des assertions d'autorité acceptées du client. Le serveur les résout depuis le canal/mandat et les objets durables. Les candidats et cibles proposés doivent appartenir aux recherches et au scope autorisés. Une recherche inconnue ou hors de la portée de la commande rend `NotFoundOrHidden` sans divulgation.

Pour une nouvelle décision, `RecordDiscoveryDecision` attribue au commit un UUID `receipt_id` F009. Le `CommandReceipt.result_ref` porte cet UUID ; il est distinct du `receipt_id` propre au CommandReceipt. Dans la fenêtre idempotente, un retry de la même commande engagée restitue le même CommandReceipt et la même référence F009 ; après expiration, les règles communes de tombstone s'appliquent sans nouvelle création. La décision, ses octets immuables et leur référence vivante sont engagés selon le stockage d'objets et la rétention Q-12 : échec de préparation ou d'engagement sans référence durable ne produit pas de succès.

| `origin.origin_kind` | Champs requis en plus de `principal_id` et de la cause durable | Champs exclus |
|---|---|---|
| `invocation` | `invocation_id`, `attempt_id` ; `run_id` et `step_id` ensemble lorsqu'applicables | `replay_worker_id`, `control_principal_id`, `source_run_id` |
| `replay` | `replay_worker_id`, `run_id`, `step_id` | `invocation_id`, `attempt_id`, `control_principal_id`, `source_run_id` |
| `control_plane` | `control_principal_id` ; `source_run_id` si le mandat dérive d'un run | `invocation_id`, `attempt_id`, `replay_worker_id`, `run_id`, `step_id` |

Pour `control_plane`, le serveur projette le run de l'action ou de sa cause en `source_run_id` et n'inclut pas `step_id` ; c'est la seule différence admise avec les contraintes de `actions`.

Le principal control_plane égale le principal authentifié ou service autorisé résolu ; une référence de cause vaut receipt de commande, action, timer ou événement existant et autorisé. Les appartenances tentative/invocation, worker/step/run et projets suivent [sqlite-design](../../architecture/sqlite-design.md). Une origine ne peut effacer la lignée de mandat ni contourner une politique de modèle. Le schéma vérifie la forme ; ces relations et la dérivation d'autorité sont des contrôles domaine obligatoires.

`AttachDiscoveryReceipt` reçoit `receipt_id`, la référence d'une opération structurée préparée et ses révisions attendues. Le serveur résout l'intention/scope, calcule le digest du payload réel, vérifie ou réserve la cible et enregistre une autorisation durable avant effet. Le demandeur ne choisit pas un digest à la place de l'opération. L'attachement est exclusif à cette opération logique ; un retry utilise son idempotence, une nouvelle création demande un nouveau reçu.

`validation_basis` fixe `intent_revision`, `scope_ref/scope_revision`, `policy_version_ref`, `validator_version`, `event_cursor`, `checked_at`, `max_age_ms` et `valid_until`. La borne positive est choisie par la politique serveur et réduite aux échéances des observations/ACL. Autorisation puis dispatch vérifient les sources/cible/version, révisions, bornes et fences ; une expiration exige une validation mécanique renouvelée si les références sont identiques, sinon nouvelle discovery. Horloge/stream incertains ou historique incomplet ne sont pas assimilés à une absence de changement.

Le profil de création depuis le registre technique vide fixe le curseur à celui de la visite et applique la règle de fraîcheur du serveur. [Politique de validation](../../specs/shared-knowledge.md#validation-avant-effet-et-preuve-historique)

Après effet, `DiscoveryUseObservation` conserve `use_id`, reçu et autorisation, opération/cause, intention/révision, cible/version/digest effectivement créés ou consommés, sources, curseurs et dates avant/après. L'autorisation est déjà durable avant cette observation ; une issue inconnue ne fabrique pas l'observation de succès. `GetDiscoveryReceipt` restitue le reçu immuable et une projection distincte `current_freshness`, `use_state`, invalidations et observations de validation autorisées. Le champ historique `freshness` n'est pas réécrit.

Pour `purpose=completion_revalidation`, `RecordDiscoveryDecision` exige `creation_use_id`, `supersedes_receipt_id` et cible/version livrées ; il conserve `observed_after_creation`. Cette nouvelle recherche est requise après changement extérieur pertinent selon [l'algorithme de clôture](../../specs/shared-knowledge.md). Elle ne remplace pas l'usage préalable. `posthoc_reconciliation` désigne une recherche tardive sans cet usage et ne satisfait jamais normalement l'antériorité. Les [fixtures agente](../../examples/discovery-receipt.json), [humaine sans Git](../../examples/discovery-human.json), [replay](../../examples/discovery-replay.json) et [clôture](../../examples/discovery-completion.json) illustrent ces formes.

## Lecture bornée GetDiscoveryReceipt

`GetDiscoveryReceipt` utilise QueryEnvelope : `project_id` non nul, `payload.receipt_id` opaque conforme au schéma du reçu, `page_size` entre 1 et 100 (50 par défaut) et `opaque_cursor` facultatif ou nul, de 1 à 512 caractères ASCII alphanumériques, tirets ou underscores. Les autres champs de payload sont refusés. Le serveur authentifie et autorise le projet, le reçu, ses sources et les événements avant collecte, rendu ou comptage ; un identifiant ne confère aucun accès. Si le reçu n’est pas intégralement autorisé, le serveur n’en fabrique pas une copie expurgée : il retourne `NotFoundOrHidden` sans détails révélateurs. L’autorisation est réappliquée à chaque page. Une révocation invalide la poursuite et ne renvoie aucun contenu devenu interdit.

La réponse commune porte un watermark non nul et, dans `result`, `project_id`, exactement l'un de `receipt` ou `receipt_artifact`, `current_freshness` (`valid/stale/unknown`), `use_state` (`unused/authorized/consumed/outcome_unknown`) et `history`. `receipt` contient le reçu immuable conforme à discovery-receipt.v1. Le serveur choisit sa forme pour la collecte : inline seulement s'il peut garantir que chaque réponse entière de cette collecte tient dans la limite de trame IPC, enveloppe et page bornée comprises ; sinon `receipt_artifact`. Si même la forme référencée ne permet pas de restituer une page dans la limite, le serveur retourne une erreur commune explicite, sans tronquer ni changer de forme en cours de collecte. Le même reçu ou la même référence et le même watermark sont restitués sur chaque page de cette collecte. Les états et l'historique relèvent de cette même collecte ; la fraîcheur historique du reçu ne change jamais. La projection ne constitue ni une décision d’autorisation ni une preuve de succès lorsque l’issue est inconnue. Les [exemples](../../examples/ipc-get-discovery-receipt-valid-response.json) et [contrepartie après invalidation](../../examples/ipc-get-discovery-receipt-stale-response.json) conservent le même reçu et exposent une fraîcheur courante distincte.

`receipt_artifact` est l'objet fermé `{kind: "discovery_receipt", receipt_id: UUID, schema_version: "unleash.discovery.v1", digest: "sha256:…", size_bytes, media_type: "application/json"}`. Il identifie les octets JSON UTF-8 canoniques RFC 8785 du reçu exact, leur taille en octets et leur SHA-256 ; il est stable indépendamment du watermark. Les anciennes fixtures inline conservent leurs identifiants historiques non UUID. Des métadonnées ou un hash anciens ne suffisent pas à reconstruire des octets non conservés : aucune référence d'artefact ni lecture de contenu n'est fabriquée pour eux.

`ReadArtifact` reçoit le même `project_id`, la référence d’artefact complète, `offset_bytes` et `limit_bytes` entre 1 et 1 048 576. La réponse au watermark de lecture restitue le projet, la même référence, l’offset et les octets contigus sous `data_base64`. `next_offset_bytes` vaut l’offset plus le nombre d’octets rendus lorsque du contenu reste à lire. Il vaut `null` à la fin, y compris pour le bloc vide à `offset_bytes == size_bytes`. Un offset supérieur donne `InvalidArgument` après résolution autorisée.

À chaque bloc, le serveur vérifie les droits actuels sur le projet, le reçu et ses sources, puis résout la référence exacte, sa taille et son digest. Il retourne `NotFoundOrHidden` sans détails révélateurs pour une référence inconnue, masquée, purgée ou rendue inaccessible par une révocation sur le reçu ou une source. La perte du droit sur le projet suit l’erreur commune de scope. Le client assemble les blocs et vérifie la taille et le SHA-256 avant de décoder le JSON. L’expiration de la collecte paginée et la rétention Q-12 de l’artefact sont indépendantes.

Les fixtures relient la [requête du reçu](../../examples/ipc-get-discovery-receipt-artifact-query.json), sa [réponse par référence](../../examples/ipc-get-discovery-receipt-artifact-response.json) et la lecture du même objet par [requête](../../examples/ipc-read-discovery-receipt-artifact-query.json) et [réponse](../../examples/ipc-read-discovery-receipt-artifact-response.json) de bloc.

`history.items` contient au plus `page_size` références autorisées d’événements `DiscoveryReceiptInvalidated` ou `DiscoveryValidationObserved` : identité `event_id`, `event_type`, curseur `stream_id` et `sequence`, sans payload. Elles sont triées de manière stable par `stream_id` (ordre lexical UUID canonique), `sequence`, puis `event_id` (ordre lexical UUID canonique) ; leur appartenance au reçu et l’autorisation sont vérifiées par le serveur. Les références peuvent être rapprochées du flux autorisé et du port interne F002 selon leur politique et leur rétention ; elles ne promettent ni accès direct par `event_id` ni disponibilité du payload. Une séquence de courant autre que celui du watermark ne lui est jamais comparée.

`history.coverage.status=complete` signifie que la collecte de l’historique **visible et autorisé** est complète à ce watermark ; `incomplete` signale une lacune ou une rétention empêchant cette garantie, sans révéler les événements interdits. Une liste vide seule ne prouve jamais l’absence globale d’invalidation ou de validation. `next_cursor` est nul à la dernière page ; autrement il est opaque et lie projet, reçu, watermark, portée d’autorité et collecte bornée. Il ne constitue pas une autorisation. Toute page relit la même collecte, dont le reçu et les états restent identiques ; elle ne promet pas un snapshot atomique des systèmes externes. Une collecte encore disponible dont l’historique visible présente une lacune ou un trou de rétention expose `incomplete` lorsque sa restitution bornée est possible ; un historique illisible ou trop volumineux qui ne peut être restitué produit une erreur commune explicite. Un curseur bien formé de la même portée dont la collecte ou la lignée n’est plus servie retourne `ResyncRequired/CURSOR_EXPIRED` avec `retry_class=after_refresh` ; le client reprend depuis une nouvelle première page, sans poursuivre sur une autre collecte. Un curseur mal formé, d’un autre projet, reçu ou opération donne `InvalidArgument` ; scope non autorisé `ScopeDenied/ACCESS_DENIED`, et collection locale irréalisable `ResourceBusy/LOCAL_RESOURCE_EXHAUSTED` avec `retry_class=after_human_decision`. La limite de frame IPC commune s'applique à chaque réponse entière ; le reçu et les blocs ne sont jamais tronqués silencieusement.

## Types de domaine

`SnapshotId`, `RepoId`, `WorktreeId`, `ReceiptId` et `IntentId` sont des identifiants opaques sérialisés en chaînes. `TypedSourceRef` est l'union fermée `git_snapshot/resource_snapshot/file_snapshot/registry_version` du schéma commun. `version_id` résout le snapshot/version exact ; `source_id` porte la lignée de fraîcheur. `Generation` et `CatalogRevision` sont des entiers non négatifs comparés par le serveur dans leur source/stream, jamais entre worktrees sans identité. `ObjectId` porte format et représentation validée ; `ContentDigest` porte algorithme et hexadécimal, dont algorithme/longueur sont vérifiés par le domaine. `ResourceLocation` contient chemin canonique encodé, nom affichable, offsets d'octets et encodage des positions d'origine. Un chemin affichable ne sert jamais de clé d'accès.

`RequestDependency` accepte source mission, cible mission, `wake_condition`, délai métier et receipt_id. La réponse est une arête acceptée ou `dependency_cycle` avec le cycle de missions autorisées à voir par le demandeur. Si les ACL ne permettent pas d'en révéler tous les détails, le système indique le blocage sans divulgation des noms.

## Erreurs

| Code | Sens | Récupération autorisée |
|---|---|---|
| `snapshot_inconsistent` | Mutation détectée pendant capture | Recapture ou usage provisoire explicitement permis |
| `profile_unavailable` | Serveur ou contexte de build inutilisable | Profil dégradé déclaré ; configuration (`SetSettings`) ou installation assistée (`AcquireTerminal` catalogué, [Q-13](../../specs/shared-knowledge.md#couverture-des-langages-v1)) |
| `source_missing` | Source ou version référencée absente, purgée ou non résolue | Réconciliation de la source ou nouvelle sélection ; aucun résultat vide présenté comme complet |
| `index_stale` | Génération d'index en retard sur la source requise | Attente de publication ou recherche partielle déclarée selon `required_freshness` |
| `discovery_cursor_expired` | Collecte ou lignée d’un curseur valide qui n’est plus servie | Reprendre depuis la première page avec une nouvelle commande |
| `source_advanced` | Génération changée avant publication | Nouvelle préparation de l'index |
| `receipt_stale` | Préconditions pertinentes changées avant effet ou à la clôture | Nouvelle recherche/décision ; l'usage historique reste conservé |
| `receipt_validation_expired` | Borne écoulée sans préconditions actuelles prouvées | Contrôle mécanique borné et nouvelle observation si références identiques ; sinon nouvelle discovery |
| `discovery_origin_mismatch` | Origine/attribution incompatible avec le canal, les FKs ou le mandat | Refus avant effet, pas d'invocation fictive |
| `discovery_history_unknown` | Chronologie ou réconciliation insuffisante | Réconciliation bornée ; pas de pass automatique |
| `discovery_evidence_missing` | Création identifiable sans trace admissible | Réconciliation ; pas d'antidatage |
| `access_denied` | Source hors autorisation actuelle | Aucun extrait ni détail sensible |
| `budget_exhausted` | Limite atteinte | Réponse partielle et curseur si possible |

Les événements `SourceSnapshotCaptured`, `IndexGenerationPublished`, `SourceFreshnessChanged`, `WorkIntentDeclared`, `DiscoveryQueryRecorded`, `DiscoveryReceiptRecorded`, `DiscoveryReceiptInvalidated`, `DiscoveryUseAuthorized`, `DiscoveryUseObserved`, `DiscoveryValidationObserved`, `DiscoveryClosureChecked`, `DependencyAdded` et `DependencySatisfied` portent leurs identifiants et séquences. Invalidated désigne l'éligibilité courante, pas la réécriture d'une preuve passée. Les payloads complets de code/documents ne sont pas diffusés sur le bus général.

Les fixtures IPC lient [intention](../../examples/ipc-declare-work-intent.json), [nouvelle recherche](../../examples/ipc-discover-resources.json), [lecture causale](../../examples/ipc-get-discovery-query-receipt-query.json), [page durable](../../examples/ipc-get-discovery-query-receipt-response.json) et [décision](../../examples/ipc-record-discovery-decision.json) pour un registre de projet vide.

## Décision de découverte canonique — FINAL-02

La décision reuse|create indique si la ressource logique cible existe déjà. La stratégie indique la manière : pour reuse, use_existing/coordinate/wait/adapt ; pour create, copy/adapt/new. adapt exige candidate_ids ; target_resource_id et target_version_ref sont obligatoires pour reuse et résolvent une identité/version existante autorisée. Pour create/pre_creation ils sont nuls ; l'autorisation réserve l'identité et l'observation relie la version résultante. À la clôture ou en réconciliation tardive, ils désignent la cible effectivement examinée même si la décision historique est create. Une nouvelle identité issue d'adaptation vaut create/adapt ; une nouvelle version de la même ressource peut valoir reuse/adapt. La validation vérifie ces références et ces couples, sans juger l'équivalence métier. Le schéma partagé [discovery-receipt](../../schemas/discovery-receipt.schema.json) fait autorité sur l'enveloppe du reçu.

Les erreurs spécifiques snake_case de ce document sont des reason_code normalisés en UPPER_SNAKE lors de la sérialisation IPC. Le champ code utilise la classe commune : ContractViolation pour DISCOVERY_CURSOR_EXPIRED/DISCOVERY_EVIDENCE_MISSING/RECEIPT_STALE/RECEIPT_VALIDATION_EXPIRED/DISCOVERY_HISTORY_UNKNOWN, ScopeDenied pour ACCESS_DENIED/DISCOVERY_ORIGIN_MISMATCH, ResourceBusy pour SOURCE_ADVANCED, BudgetExceeded pour BUDGET_EXHAUSTED. NotFoundOrHidden porte SOURCE_MISSING ; ResourceBusy porte INDEX_STALE et SNAPSHOT_INCONSISTENT ; CapabilityDenied porte PROFILE_UNAVAILABLE ; ContractViolation porte DEPENDENCY_CYCLE. Aucune raison ne reçoit deux classes, et aucun second format Error n'est créé.

## Adoption explicite d'un espace local

`ReviseProject.adopt_workspace` est un objet fermé optionnel contenant `root_path`. Le daemon valide le chemin absolu lisible, refuse les traversées `..` et les chemins `.claude` d'origine ou résolus, puis compare sa racine canonique à une racine du même payload validé du projet. Les origines admissibles sont `primary_root_path`, une source locale `directory`, `git` ou `local`, ou un repository déclaré. Les sources annoncées modifiables exigent les droits d'écriture. L'autorisation et la révision attendue du projet restent celles de `ReviseProject`.

Le writer engage la révision et l'adoption dans une même transaction. Une racine active déjà associée au même projet réutilise son identité. Une réadoption conserve les états observés existants. Un espace retiré n'est pas réactivé implicitement. Une nouvelle identité, si nécessaire, est un UUID alloué par le serveur. Le retry exact rend le même reçu et le même identifiant.

Le reçu porte `result_ref=workspace:<workspace_id>`. L'événement `ProjectRevised` indique `adopted_workspace_id`. Le nouvel espace a `kind=directory`, une racine canonique, un état initial `active` et une révision initiale 1, sans `worktree_id`. Son ajout ne prétend à aucune observation de propreté Git. `GetWorkspace` et `ListWorkspaces` rendent la portée et l'état persistés. L'absence ou `null` du champ d'adoption conserve les effets habituels de la révision.

Pour un espace `directory`, `repo_id` peut être projeté depuis un unique repository déclaré du même projet dont la racine canonique correspond à `root_path`. L'association de registre d'un worktree, lorsqu'elle existe, reste prioritaire. La résolution d'un alias déclaré est observée au moment de la lecture. Une disparition, une réorientation ou une ambiguïté garde `repo_id` absent. Cette liaison ne prouve ni validité Git ni propreté. `GetWorkspaceDiff` vérifie séparément le dépôt et son état natif.
