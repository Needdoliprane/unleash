# F006 — Interfaces proposées

Les libellés d’erreur métier de cette feature sont des `reason_code` dans l’enveloppe canonique [IPC](../../architecture/ipc-and-apis.md), sous une classe commune telle que InvalidArgument, ContractViolation, CapabilityDenied, RevisionConflict ou OutcomeUnknown ; ils ne définissent pas un transport concurrent.
`DraftWorkflowFromIntent` reçoit texte, références de contexte, contraintes et base_version éventuelle. Il retourne draft_id, révision, contenu structuré, hypothèses et questions non résolues. Le contexte est un manifest inspectable, sans raisonnement privé du modèle. Une demande vide ou hors scope est refusée avant appel fournisseur.

### Brouillon manuel : texte et lecture

Le parcours manuel de `CreateWorkflowDraft` exige le projet dans l’enveloppe, l’UUID du brouillon dans `aggregate_id` et `expected_revision = 0`. Son payload est fermé pour la variante texte : `{"source":{"kind":"text","text":"…"}}`. Le texte peut être vide, incomplet, comporter des clés dupliquées ou être sémantiquement invalide. Après décodage de la chaîne JSON en Unicode, le serveur conserve ses octets UTF-8 exacts, sans analyse, normalisation ni appel modèle implicite. Les chaînes qui ne peuvent être encodées en UTF-8 sont refusées. Le maximum est de 1 048 576 octets UTF-8, contrôlé par le daemon après décodage ; `maxLength` du schéma compte les caractères et ne suffit pas à appliquer cette borne. L'échappement JSON maximal de ce texte reste sous la limite de trame de 8 Mio avec l'enveloppe. Un texte excessif est refusé `InvalidArgument` avant création.

Le brouillon est propre au projet et non exécutable. À sa création, son texte, son empreinte SHA-256, sa révision et le reçu commun sont engagés selon les garanties IPC et de stockage.

`SaveWorkflowDraft` met à jour le texte d’un brouillon manuel. L’enveloppe exige l’UUID du projet dans `project_id`, l’UUID du brouillon dans `aggregate_id` et la révision courante positive dans `expected_revision`. Le [payload fermé](../../schemas/ipc-command.schema.json) contient uniquement `{"text":"…"}`. Le texte peut être vide, incomplet ou invalide. Le daemon conserve les octets UTF-8 exacts et vérifie la borne de 1 048 576 octets après décodage. Il refuse un texte non encodable en UTF-8 ou trop long avec `InvalidArgument` avant écriture. La sauvegarde ne déclenche ni validation, ni normalisation, ni exécution, ni appel modèle.

L’acteur doit pouvoir modifier le brouillon dans son projet. La sauvegarde compare `expected_revision` à la tête courante. Un écart donne `RevisionConflict`. À la révision maximale du protocole, `9 007 199 254 740 991`, une nouvelle sauvegarde donne `InvalidArgument` et conserve la tête courante. Le texte, son empreinte et la révision suivante sont engagés avec le [reçu commun](../../schemas/ipc-receipt.schema.json) `completed`, dont `new_revision` désigne la nouvelle tête. Le rejeu exact rend le même reçu selon les garanties IPC, sans créer une autre révision. Un rapport déjà engagé reste immuable et lisible. Il ne peut servir à publier une révision différente, même si les octets sont identiques.

La lecture `GetWorkflowDraft` exige le même projet et un payload fermé `{"draft_id":"<uuid>"}`. Pour un brouillon manuel, elle retourne la tête courante avec `project_id`, `draft_id`, `revision`, `text` et `text_hash` au format `sha256:<hex>`, ainsi que le watermark de la transaction de lecture. Le texte et son hash correspondent à la même révision. Le demandeur doit disposer de l’autorité de lecture du projet. Le schéma de réponse de cette tranche est `workflow_text_draft_response`.

Dans un projet autorisé pour l’opération, un brouillon absent de ce projet donne `NotFoundOrHidden`, y compris si son identifiant existe ailleurs. Une lecture ou une sauvegarde dans un projet hors de la portée de l’acteur donne `ScopeDenied`.

Les fixtures de la tranche manuelle couvrent la [création depuis texte](../../examples/ipc-create-workflow-text-draft.json), la [sauvegarde du texte](../../examples/ipc-save-workflow-draft.json), la [lecture](../../examples/ipc-get-workflow-draft-query.json) et sa [réponse](../../examples/ipc-get-workflow-text-draft-response.json). Les tests produit vérifient la conservation des octets, la borne UTF-8 et l’autorisation.

### Brouillon dérivé d’une version publiée

La [création depuis version](../../examples/ipc-create-workflow-version-draft.json) transmet la même référence exacte `{kind: workflow_version, id, version, digest}` que `CreateRun`. Le writer vérifie le droit de créer le brouillon dans le projet cible et l’accès de l’acteur à la définition exacte. Le projet cible doit être autorisé à réutiliser cette version par sa portée de publication. Le droit personnel de lire un autre projet ne permet pas d’y prendre une source pour le projet cible. Une référence absente, dont le digest diffère ou qui est masquée dans le projet donne `NotFoundOrHidden`. Une version publiée ou dépréciée encore autorisée et disponible peut servir de source d’édition. Une version révoquée visible est refusée `CapabilityDenied/DEFINITION_REVOKED`. Si son contenu n’est plus disponible, la création ne substitue aucune autre version.

La révision initiale engage les octets UTF-8 exacts de la définition publiée, leur digest et la référence immuable `base_version` dans le nouveau brouillon. La borne d’entrée du texte manuel ne s’applique pas à la copie de ces octets déjà stockés. Les sauvegardes autorisées engagent le texte de la nouvelle révision, même invalide, et son propre hash. La filiation initiale reste lisible. Elle ne confère de droit ni sur la version d’origine ni sur son exécution. La validation et la publication restent des opérations distinctes.

`GetWorkflowDraft` conserve le résultat manuel existant. La [requête](../../examples/ipc-get-workflow-version-draft-query.json) utilise le même payload de lecture. La [réponse pour un brouillon dérivé](../../examples/ipc-get-workflow-version-draft-response.json) porte `project_id`, `draft_id`, `revision`, `text_hash`, `base_version` et `text_artifact` au même watermark. `text_artifact` identifie la révision immuable lue, avec `kind=workflow_draft_revision`, `draft_id`, `revision`, `digest`, `size_bytes` et `media_type`. Le digest de l’artefact est celui du texte de cette révision. À la création, il est aussi celui de la définition d’origine. Le format de la projection est `text/plain; charset=utf-8` pour accepter les éditions invalides. La définition publiée conserve son propre format. Toutes les révisions dérivées utilisent cette référence, quelle que soit leur taille. Elle est engagée avec la révision selon le [stockage d’objets](../../architecture/storage-model.md#écriture-dobjets-volumineux). La requête de lecture ne crée ni brouillon, ni artefact.

`ReadArtifact` reprend le même projet et la référence complète. Le daemon recontrôle le droit de lecture du projet et du brouillon à chaque bloc. Il résout une version retenue de ce texte en combinant projet, brouillon, révision et digest. La taille doit correspondre à l’objet retenu et le format à la projection de la révision. Une référence inconnue, masquée, périmée par la rétention ou portant sur un autre projet autorisé donne `NotFoundOrHidden`. Une perte du droit sur le projet donne `ScopeDenied`. La lecture ne substitue ni la dernière révision ni un objet d’un autre scope qui aurait le même hash. Une révocation de la version source empêche les nouvelles dérivations et suit son propre effet sur l’exécution. Le brouillon déjà engagé relève de sa propre politique d’accès et de rétention.

Le [payload de lecture](../../examples/ipc-read-workflow-draft-artifact-query.json) porte `artifact_ref`, `offset_bytes` à partir de zéro et `limit_bytes` de 1 à 1 048 576. La [réponse](../../examples/ipc-read-workflow-draft-artifact-response.json) rend le projet, la même référence, l’offset, `data_base64` et `next_offset_bytes` au watermark de lecture. Elle encode les octets contigus jusqu’à la limite ou la fin de l’objet. Un bloc peut couper un caractère UTF-8. Le client assemble les octets et vérifie le digest avant de décoder le texte. À la fin, `next_offset_bytes` vaut `null`. Un offset égal à la taille rend un bloc vide terminal. Un offset supérieur est refusé `InvalidArgument` après résolution autorisée. Le texte et les offsets sont indépendants de l’ordre des requêtes.

### Catalogue descriptif pour l'édition visuelle

La lecture existante `ListWorkflows` avec `visibility: "draft"` expose le champ
optionnel `action_catalogue`, y compris quand `items` est vide. Sa pagination ne
filtre pas ce catalogue. Chaque entrée fermée porte `operation_id`, le numéro
exact `operation_version` et `execution_support`. Cette projection est produite
par Rust à partir du catalogue accepté à la publication, croisé avec les capacités
du replay intégré et le contrôle de disponibilité de son implémentation. Le client
ne dérive pas les actions disponibles du texte d'un brouillon et ne maintient pas
une liste de repli.

`qualified_local_replay` indique que l'opération exacte appartient aux capacités
du replay local et dispose de son implémentation ; `publication_only` signifie
que la publication la reconnaît, sans qualification sur ce chemin de replay ;
`unavailable` indique une implémentation indisponible et exige
`unavailable_reason`. Aucun de ces états ne confère une autorisation d'exécution,
ne prouve un run réussi ni ne dispense de validation du brouillon. En particulier,
`demo.data.render` v1 reste indisponible faute de producteur de rendu local.

Les autorités actuelles ne relient pas chaque opération à un profil de contrat
et à ses schémas : ces informations ne sont pas inventées par la projection.
Le contrat exact et les entrées/sorties engagées restent des choix explicites à
partir du registre ou de la définition, avec leur disponibilité visible. Le
[schéma de réponse](../../schemas/ipc-query-response.schema.json) distingue
`list_workflows_response` et `workflow_action_catalogue_entry`. Cette lecture
est commune aux clients GUI, TUI et CLI et n'écrit aucun état durable.

## Rapport de validation

`ValidateWorkflowDraft` exige le projet dans l’enveloppe, un nouvel UUID de rapport dans `aggregate_id` et `expected_revision = 0`. Le [payload fermé](../../schemas/ipc-command.schema.json) porte `draft_id`, `draft_revision` et `catalogue_snapshot_ref`. La révision du brouillon est positive et distincte de celle du rapport. La clé `catalogue_snapshot_ref` est obligatoire. Avec `null`, le daemon fige le catalogue local applicable et autorisé pour le projet avant de compiler. Avec une référence fermée `{schema_version: 1, digest}`, il résout exactement ce catalogue et contrôle son éligibilité dans le projet, sans utiliser un autre catalogue en cas de refus.

Le digest SHA-256 du catalogue identifie la représentation RFC 8785 du manifeste figé par le daemon. Le manifeste lie les profils disponibles et les entrées résolues du [registre](../../architecture/skills-contract-model.md) et du [catalogue d’opérations](../../architecture/automation-execution-profile.md) avec leurs versions, portées et digests. Il épingle les schémas et les évaluateurs requis par le compilateur. Le daemon conserve ce manifeste et les références nécessaires à la relecture du rapport. Le client ne fournit aucun contenu de catalogue. La compilation mécanique est locale et déterministe, avec le même texte, le même catalogue et la même version du compilateur. Elle n’exécute aucune opération du workflow et n’appelle aucun modèle.

Le daemon compile à partir des octets exacts du brouillon. Lors de l’engagement du rapport, le writer vérifie à nouveau le projet, la révision et le digest de cette entrée. Un brouillon modifié avant l’engagement donne `RevisionConflict`. Le rapport engagé est immuable, reste lisible après une correction du brouillon et porte le digest des octets effectivement compilés. Le reçu commun `completed` porte la référence `workflow-validation:<validation_report_id>` pour un rapport `valid` ou `invalid`. Le rejeu exact d’une commande engagée rend le reçu existant sans refixer de catalogue. Une erreur d’autorité, de coordonnées ou de stockage empêche l’engagement et suit l’enveloppe IPC commune.

`GetWorkflowValidation` reçoit `{validation_report_id}` et le projet exact dans l’enveloppe. Le [résultat fermé](../../schemas/ipc-query-response.schema.json) retourne le rapport et le watermark de lecture. Les mêmes règles `NotFoundOrHidden` et `ScopeDenied` que pour le brouillon s’appliquent. Le rapport expose sa version de schéma, son identité, l’identité, la révision et le digest du brouillon, le catalogue exact, la version du compilateur, le profil, le statut, les diagnostics, les bornes et les capacités nécessaires. Un rapport invalide contient au moins un diagnostic d’erreur. Le profil, les bornes ou les capacités peuvent valoir `null` si la passe correspondante ne les établit pas. Un rapport valide établit ces trois éléments, expose le digest des octets normalisés et n’a aucun diagnostic d’erreur.

Les bornes distinguent `activation_upper_bound`, calculée selon le [DSL](../../architecture/workflow-dsl.md), et `max_step_activations`, budget du run. `max_agent_executions` et `max_concurrent_action_executions` sont des sous-plafonds de simultanéité séparés. Le profil v1 a un plafond d’actions de 0. Les capacités nécessaires sont des identifiants de permissions applicatives, présentés dans un ordre stable. Elles ne confèrent aucune autorisation d’exécution.

Les diagnostics sont ordonnés de façon déterministe. Pour respecter la taille maximale de trame IPC, le compilateur borne la collecte et le rendu des diagnostics, conserve au moins une erreur pour un rapport invalide et indique une liste incomplète avec `diagnostics_truncated: true`. Un pointeur JSON vide désigne le document entier.

Un diagnostic de lecture interbranche peut prendre cette forme.

```json
{
  "code": "CrossBranchRead",
  "severity": "error",
  "pointer": "/body/branches/1/body/until/path",
  "message": "Le guard lit le résultat d'une autre branche avant jointure",
  "related_node_ids": ["branch-a", "branch-b"],
  "source_span_ref": "intent-span-4",
  "suggestion": "Déplacer la décision après le bloc parallel ou utiliser une entrée immuable"
}
```

Les fixtures de [commande](../../examples/ipc-validate-workflow-draft.json), de [lecture](../../examples/ipc-get-workflow-validation-query.json) et de réponse [valide](../../examples/ipc-get-workflow-validation-valid-response.json) et [invalide](../../examples/ipc-get-workflow-validation-invalid-response.json) couvrent la forme documentée. Le catalogue et le rapport des fixtures sont synthétiques. `NormalizeWorkflowDraft` retourne le diff explicite. `SimulateWorkflow` exige un rapport valide, un jeu d’événements fictifs et une borne d’exploration.

## Publication d’une version

`PublishWorkflowVersion` cible le brouillon par `aggregate_id` et `expected_revision`. Son [payload fermé](../../schemas/ipc-command.schema.json) porte `draft_id` et `draft_revision` pour ce même brouillon, l’UUID `validation_report_id`, `normalized_digest` au format `sha256:<hex>`, l’identifiant logique `workflow_id` et `expected_previous_version`. Ce dernier vaut 0 pour une première publication ou le dernier numéro attribué attendu, même si la version correspondante est dépréciée ou révoquée. La [commande de fixture](../../examples/ipc-publish-workflow-version.json) référence la [définition merge-only](../../examples/merge-only-workflow.json).

Le serveur résout le rapport valide dans le même projet et vérifie sa liaison au brouillon, à sa révision et à ses octets. Le digest de la commande doit être celui du rapport durable. Le writer vérifie que les dépendances épinglées restent éligibles et que les octets normalisés correspondent au digest. Le document normalisé doit porter le même `workflow_id` que la commande et `version = expected_previous_version + 1`. Le serveur refuse une divergence ou un numéro hors de la borne de `CreateRun` opérationnel avant toute publication. Le writer compare le dernier numéro et attribue le suivant dans la même transaction. Il publie exactement les octets validés et leur digest.

La référence de résultat du reçu permet de relire la version et son digest. La plage d’événements du reçu couvre la publication. La nouvelle version est immuable et les runs et bindings déjà engagés conservent leurs références.

Les erreurs de publication sont distinguées des diagnostics de compilation. Un client reçoit `PublicationConflict` s'il publie depuis une base ancienne ; il peut comparer et créer un nouveau draft. Le même command_id avec payload identique retourne le même reçu ; un payload différent produit IdempotencyConflict. Les API sont proposées pour le backend partagé, sans présumer un SDK fournisseur ni un protocole AI-Guard existant.

## V1.1 et procédures

Le rapport de validation indique le profil v1/v1.1/v1.2 établi et le catalogue épinglé. Les diagnostics de définition comprennent `UnsupportedWorkflowProfile`, `ModelForbidden`, `OperationVersionUnavailable`, `RetryClassMismatch` et `InputBindingUnavailable`. Un refus de capacité portant sur l’admission d’une demande d’appel modèle utilise l’erreur IPC `CapabilityDenied/MODEL_CALLS_FORBIDDEN`, comme F019. Les opérations de draft et d’évaluation de F019 réutilisent le même service de compilation.
