# Interfaces F011

Le payload suivant accompagne `AcquireTerminal` dans l'envelope commun. Il est un contrat Unleash proposé, pas une API portable-pty.

```json
{
  "mission_id": "mission-demo",
  "invocation_id": "invocation-demo",
  "purpose_key": "test-runner",
  "reuse_policy": "reuse_compatible",
  "scope_id": "scope-demo",
  "scope_revision": 3,
  "worktree_id": "worktree-demo",
  "cwd": "project-relative/tests",
  "program": "cargo",
  "arguments": ["test", "--locked"],
  "environment_profile_id": "env-demo-v2",
  "pty": {"rows": 30, "cols": 100},
  "readiness": {"kind": "process_started", "timeout_ms": 10000}
}
```

`cwd` est résolu contre une racine autorisée avec contrôle de chemins et symlinks ; un programme peut aussi être python, node, java ou go suivant le projet et la permission. Aucun nom d'exécutable n'accorde à lui seul des droits supplémentaires. Les tokens sont des références injectées seulement si l'action les exige, jamais affichés comme variables dans le manifeste public.

Le résultat métier de l’acquisition est consultable par la lecture causale du reçu. Le parcours de découverte conserve `discovery_trace_id` dans son reçu. Le bail est prolongé de son TTL après une entrée confirmée par un reçu natif sous son lease_id/fence, après un redimensionnement accepté sous ce contrôle ou après une acquisition enregistrée confirmée pour le même titulaire. Le résultat de l’opération indique l’échéance courante `lease_expires_at`. Les lectures `DiscoverTerminals` et `ReadTerminalLog` et la sortie du client CLI laissent le bail suivre son échéance.

Le [payload fermé](../../schemas/ipc-query.schema.json) de `DiscoverTerminals` accepte le filtre optionnel `agent_id`. Avec ce filtre, le daemon retient les terminaux dont cet agent est le propriétaire enregistré et ceux des missions auxquelles il est affecté activement dans le même projet. Les conditions existantes de portée, de mission, d’état et de pagination continuent de s’appliquer. Un terminal correspondant aux deux relations apparaît une seule fois. La lecture conserve `owner_agent_id` tel qu’enregistré et son watermark. Sans filtre, la liste couvre les terminaux visibles dans la portée demandée.

La GUI et la TUI affichent le dernier état observé du processus et son horodatage durable `last_observed_at_ms`. Si l’heure manque, elles indiquent « Heure d’observation inconnue ». Le contrôle du terminal possède son propre état. La fraîcheur affichée correspond à l’observation enregistrée dans le ledger. Après la sortie naturelle de l’enfant, cette lecture peut encore rendre l’observation précédente jusqu’à l’enregistrement de la sortie par le daemon.

`GetProcess`, `ListProcesses` et `DiscoverTerminals` rendent `lease_id` lorsque le terminal est prêt, occupé ou détaché avec un processus observé vivant de la lignée et du boot courants. Le bail de contrôle doit être détenu dans cette lignée, cette époque et ce boot et présenter une échéance strictement future selon l’horloge du daemon. À l’échéance ou lorsque cette horloge est incertaine, le champ est absent. Le terminal reste découvert selon les filtres usuels, avec son fence observé et sa révision de contrôle. Son journal reste lisible et le pointeur du bail est conservé dans le ledger pour l’inspection. Les commandes revalident leurs conditions, dont les contrôles en attente, avant tout effet.

À l’échéance, le terminal perd son contrôle et le processus continue. L’ancien lease_id/fence est refusé avec `StaleFence`. Le client peut demander un nouveau contrôle par `AcquireTerminal` (variante enregistrée). Une CLI non interactive enchaîne `process acquire` et `process input` avant l’échéance. `SendTerminalInput`, `ResizeTerminal` et `ReleaseTerminal` exigent un lease_id et un fence explicites. `ReadTerminalLog` retourne des segments et `durable_log_seq`. `StopProcess` retourne une intention puis des événements d’observation.

Événements proposés : `TerminalDiscovered`, `TerminalAcquired`, `ProcessLaunchPrepared`, `ProcessObserved`, `TerminalInputOutcomeUnknown`, `ProcessStopRequested`, `ProcessExited`, `TerminalLogGap`, `TerminalUnavailable`. Erreurs internes : IdentityUnverified, ProcessGone, PortInUse, LogCursorExpired, ActionOutcomeUnknown, CapacityBlocked, LaunchOutcomeUnknown, ToolUnavailable et TerminalUnavailable ; elles sont mappées aux classes communes et reason_code, par exemple ResourceBusy/PORT_IN_USE, OutcomeUnknown/TERMINAL_INPUT_UNKNOWN ou CapabilityDenied/IDENTITY_UNVERIFIED. Projections enregistrées : LaunchOutcomeUnknown → OutcomeUnknown/LAUNCH_OUTCOME_UNKNOWN (after_reconciliation) ; ToolUnavailable → CapabilityDenied/TOOL_UNAVAILABLE (after_human_decision : installation explicite, Q-13) ; TerminalUnavailable → ResourceBusy/TERMINAL_UNAVAILABLE (after_reconciliation : terminal réobservé ou réconcilié par `ReconcileProcess`) ; `TerminalUnavailable` reste aussi le nom de l'événement d'observation. ResourceBusy/ScopeDenied/StaleFence sont déjà communes. Le format d'erreur est uniquement celui d'[ipc-and-apis.md](../../architecture/ipc-and-apis.md). Les états de terminal_sessions (preparing/ready/busy/detached/stopping/exited/suspect/unavailable, [spécification](../../specs/terminal-management.md)) ne sont pas des autorisations : chaque opération revalide sa capacité. L'état d'un processus est celui de `processes.state` ([SQLite](../../architecture/sqlite-design.md) : prepared/live/exited/lost/suspect/identity_mismatch/unknown) ; après reboot, un ancien processus est clos en `lost` (identité de boot différente, processus réputé disparu, effets externes non conclus), sans statut de sortie inventé. `reused` est un booléen distinct de ces états.

Les champs PID/PGID sont des observations, jamais l'identité demandée seule par l'API de stop. Le client vise process_id/génération ; le serveur décide du moyen sûr de l'atteindre.

## Contrôle d’un terminal enregistré et resize

`AcquireTerminal` possède deux variantes fermées et exclusives. Les deux portent un `project_id` non nul dans l’enveloppe. L’allocation figure ci-dessus. `reuse_justification` est requis avec `new_required` et absent avec `reuse_compatible`. Le serveur valide la forme et l’autorisation du critère `readiness` avant le lancement. Il en observe la satisfaction après le lancement avant de déclarer le terminal `ready`.

Le payload enregistré contient `terminal_id`, `process_run_uuid`, `scope_revision` et `control_mode="exclusive"`. `aggregate_id` désigne ce `terminal_id`. `expected_revision` compare la révision du contrôle courant du terminal, initialement 0, sans utiliser ni réécrire la révision de l’allocation de lancement. Le serveur vérifie la génération du processus, le propriétaire, la politique et la disponibilité du bail. Le reçu d’intention n’accorde aucun contrôle avant l’engagement de la preuve de transfert. Un champ de lancement ajouté à cette variante donne `InvalidArgument` et la variante enregistrée ne relance pas le programme. Le titulaire autorisé peut consulter la révision du contrôle courant sur les lectures existantes, même lorsque le bail antérieur est suspect. Cette consultation n’acquiert ni ne prolonge de bail et ne déclenche pas de transfert.

Lorsque le titulaire, le bail encore valide et l’incarnation sont inchangés, la variante enregistrée peut renouveler ce bail après observation du même host. Le reçu n’en prolonge pas immédiatement l’échéance. Le renouvellement confirmé conserve bail, fence, révision, processus et PTY. Un rejeu restitue le reçu et la preuve conservée après vérification de la lignée. La lecture de l’état ou des journaux conserve l’échéance.

À l’échéance du propre bail détenu, une nouvelle acquisition enregistrée peut reprendre le contrôle dans la même incarnation. Le writer vérifie le même acteur et principal autorisés, la lignée, le boot, l’époque, le processus vivant, les réservations initiales détenues et l’absence d’intention de contrôle, retrait, renouvellement, redimensionnement ou entrée en attente. Sous une horloge fiable, il conserve dans le contexte immuable la source d’expiration exacte : ancien bail, époque, fence, échéance stockée et instant où il la constate échue. Aucun champ public ne peut fournir cette source. Ce motif est distinct du retrait qualifié et ne fabrique aucune preuve de retrait. Le host authentifié vérifie la source contre son époque et son fence courants, exige un fence supérieur et une capacité différente, puis effectue une rotation sous son verrou natif. L’ACK attribué au dispatch reprend la source exacte. Après publication et vérification de cet ACK, le writer active atomiquement le nouveau bail et incrémente la révision du contrôle. L’ancien bail est révoqué sans prolongation de son échéance ; le processus, le PTY, les réservations, les journaux et la séquence d’entrée sont conservés. Une issue inconnue reste en réconciliation, sans répétition automatique. La rotation d’un contrôle encore valide ou une reprise après changement d’incarnation conserve ses exigences d’époque supérieure.

Une issue de renouvellement inconnue laisse l’ancien contrôle en attente de réconciliation. Une demande distincte et explicite de transfert dans la même lignée et le même boot reste admissible au successeur autorisé sous une époque et un fence supérieurs. La rotation native qualifiée dispose la barrière du renouvellement lors de l’activation atomique du nouveau contrôle. Jusqu’à cette preuve, l’entrée et un autre renouvellement restent fermés. Une réponse perdue se traite par inspection du transfert exact. Sans preuve attribuable au dispatch, l’état reste en réconciliation. Le seul fence avancé du manifeste ne suffit pas. Le renouvellement antérieur demeure inconnu et ne se réexécute pas.

Un refus certain avant dispatch concerne le renouvellement ou le redimensionnement. Le writer vérifie l’absence de marqueur et de phase d’effet, puis engage `TerminalControlDispatchRefused` avec la disposition de l’intention. Le payload fermé lie l’opération, l’action, la commande, le reçu, le terminal et le digest du contexte. La cause est `daemon_superseded`, `policy_changed` ou `authorization_denied`. Un successeur qualifié peut disposer une intention jamais envoyée dans la transaction qui prépare son transfert. Le refus conserve l’ancien reçu et l’échéance, interdit tout dispatch ultérieur pour cette intention et libère la barrière de concurrence. Une intention avec marqueur durable conserve sa voie de réconciliation.

Un second refus certain, après dispatch du courtier et avant toute mutation de l’intention, concerne l’acquisition, le transfert, la réactivation, le retrait et la saisie (`REQ-TERM-003`). Le secret de contrôle est tiré de la source d’aléa du système avant la résolution du permis à usage unique ; la saisie vérifie d’abord ses octets contre l’intention acceptée. Un échec de cette seule étape est un échec établi sans effet résiduel. Le journal du daemon en projette l’observation d’exécution avec l’état `observed_failure`, le reçu exact et sans raison : aucun texte d’exécuteur n’est recopié. Le writer l’admet sans preuve OS à la seule condition que le permis de l’intention ne soit pas consommé, et ne modifie pas l’intention. La cause en est une et fermée par construction : `RandomSourceUnavailable` pour les quatre effets qui tirent un secret, des octets différents de l’intention acceptée pour la saisie. Elle n’est pas répétée dans l’événement. Une fois le permis consommé, ce refus n’est pas admis : l’intention est mutée et suit sa voie de réconciliation. Le renouvellement et le redimensionnement ne produisent pas ce refus. Un refus certain n’est jamais suivi d’une exécution de la même action : une nouvelle entrée sur la même allocation n’atteint pas l’exécuteur.

`GetStateSnapshot` retourne `terminals.items` et `terminals.truncated` sous le même curseur que les autres projections. Chaque entrée contient `terminal_id`, `process_run_uuid`, `project_id`, `control_revision`, `terminal_state`, `process_state` et `lease_state`. Le daemon filtre par principal actif et par projets autorisés avant la borne de résultat. La projection exige une identité complète déjà observée, un lancement réussi et enregistré, une réservation PTY active et un bail lié au terminal dans la même lignée et le même boot. Elle expose des faits persistés et ne contacte pas l’hôte. Le client doit obtenir la capacité par la commande de contrôle, qui vérifie séparément l’état de l’hôte et l’autorité courante.

`ResizeTerminal` porte le projet dans l’enveloppe, le terminal comme agrégat et la révision du contrôle courant dans `expected_revision`. Son payload fermé contient `terminal_id`, `process_run_uuid`, `lease_id`, `fence`, `rows` de 1 à 500 et `cols` de 1 à 1000. Le serveur revalide génération, bail, fence et droit de contrôle avant l’appel natif. Le reçu accepte une intention. La taille devient un fait après lecture du PTY par le host et engagement avec la prolongation du bail. L’événement `ActionObserved` du dispatch contient alors `terminal_resize` avec `command_id`, `receipt_id`, `terminal_id`, `process_run_uuid`, `dimensions {rows, cols}` et `lease_expires_at` en millisecondes Unix. Une réponse ambiguë ne prolonge pas le bail et attend la réconciliation. Un rejeu exact rend le reçu initial sans exécuter un second redimensionnement.

`ReleaseTerminal` indique la disposition du lease. Détacher une vue seule ne produit aucun des effets de `ReleaseTerminal` ou `StopProcess`. Les noms de discussion SpawnProcess, WriteTerminal et ReadProcessLog ne sont des alias publics dans aucune version du protocole, y compris `unleash.ipc.v2` (voir [IPC](../../architecture/ipc-and-apis.md)).

## Libération explicite du contrôle

`ReleaseTerminal` exige le projet exact dans l'enveloppe, le terminal comme
agrégat et la révision courante du contrôle dans `expected_revision`. Le payload
fermé contient `terminal_id`, `process_run_uuid`, `lease_id` et `fence`. Le fence
est un entier de 1 à 2⁵³−1. Le writer résout le titulaire authentifié ; aucun champ
client ne peut fournir un principal, une preuve de retrait ou une disposition.

Le reçu accepte une intention de retrait distincte du renouvellement et de
l'arrêt du processus. Il ne constate pas encore la libération. Le writer refuse
une entrée, un transfert ou un renouvellement/redimensionnement préparé,
dispatché ou inconnu qui empêche de qualifier le retrait. La même exclusion
s'applique réciproquement pendant une intention de retrait non disposée.
Le writer refuse avant le reçu une politique effective dont le terminal détenu
ne peut pas appliquer les obligations d’isolation ou de Guard.

Le host retire le contrôle sous le même verrou que ses mutations natives. Il
invalide les anciens canaux et l'ancien secret et enregistre l'absence de
contrôleur. Il ne ferme ni le PTY ni le processus. Un ancien secret sur une
nouvelle connexion n'autorise pas davantage d'entrée ou de redimensionnement.
Les lectures autorisées et l'arrêt explicitement autorisé conservent leur
contrat propre. Un ancien manifeste sans qualification de ce protocole est
refusé avant tout effet par `PROTOCOL_INCOMPATIBLE` ([contrat courant](../../architecture/process-supervision.md#protocole-de-lancement)) ; il n'est pas relu et ne déclenche aucun repli.

Après ACK natif attribuable et observation engagée, `ActionObserved` contient
`terminal_release` : `command_id`, `receipt_id`, `terminal_id`,
`process_run_uuid`, `lease_id`, `fence`, `control_revision` et
`disposition="released"`. Le lease et le fence sont ceux du contrôle retiré,
pas une capacité nouvelle. Le writer engage ensemble la preuve, la phase du
broker, la révision du contrôle et le bail `released`. L'échéance reste inchangée.
Les trois réservations du host, de l'enfant et du PTY restent détenues tant que
ces ressources vivent. Le reçu initial reste identique au rejeu ; aucune seconde
rotation ni seconde observation n'est produite.

Une erreur après dispatch sans ACK qualifié conserve une issue inconnue et la
barrière de concurrence. Le retrait n'est ni réémis ni déclaré réussi d'après
un UPDATE SQLite ou le seul changement du manifeste. L'inspection native doit
viser exactement l'ancien header, son dispatch et sa preuve de retrait ; une
preuve absente ou divergente ferme la reprise. Une inspection historique ne
réactive aucun bail d'une ancienne époque.

En reprise, une intention de retrait préparée dans une époque précédente de
la même lignée devient `not_dispatched` si le writer établit l’absence de
marqueur de dispatch ou d’observation. La transaction engage
`TerminalControlDispatchRefused` avec `operation=release` et
`reason=daemon_superseded` avant `Ready`. Le reçu original, son contexte et
les réservations physiques sont conservés. Le bail suit la règle de reprise
ordinaire et le PTY conserve son état natif.

### Attestation d’un retrait historique

La variante `attest_terminal_release` de `ReconcileProcess` exige le projet
exact et utilise le terminal comme agrégat. `expected_revision` désigne la
révision de contrôle inscrite dans le retrait historique. Le
[schéma de commande](../../schemas/ipc-command.schema.json) ferme le payload à
`kind`, `terminal_id`, `process_run_uuid`, `source_action_id` et
`source_dispatch_id`. Le daemon rattache cette cible au principal authentifié,
au reçu d’origine et à son unique dispatch.

Le host doit présenter l’accusé historique complet et la génération physique
attendue. L’inspection n’accorde aucun contrôle. Le writer engage ensemble le
fait historique, la liaison causale et le nouveau reçu `Completed`.
`TerminalReleaseHistoryObserved` garde pour cause le reçu de
`ReleaseTerminal`. `TerminalReleaseHistoryReferenced` lie le reçu de
`ReconcileProcess` au premier fait, y compris si une autre commande l’a déjà
scellé. L’attestation seule laisse l’action source en `OutcomeUnknown`. Le
bail, les réservations, la révision de contrôle et la barrière de concurrence
sont conservés jusqu’à une éventuelle transition distincte de disposition.

Le reçu porte `terminal-release-history:<action_id>:<dispatch_id>`. Le rejeu
exact restitue le même reçu depuis SQLite. Une commande divergente sous la
même clé retourne `IdempotencyConflict` avant toute inspection du host.
`GetCommandReceipt` avec le `command_id` de `ReconcileProcess`, la référence
exacte du reçu et son projet lit le
[résultat fermé](../../schemas/ipc-query-response.schema.json#/$defs/terminal_release_history_response).
Le `cursor` du résultat situe le fait historique et celui du reçu situe
l’événement de liaison. Le `watermark` appartient au snapshot de lecture.
Les deux versions du reçu et les coordonnées du retrait sont des faits
consultables. L’attestation laisse une éventuelle disposition à sa propre
transition.

### Disposition du contrôle dont le retrait est attesté

La variante distincte `dispose_terminal_release` de `ReconcileProcess` est une
route spécialisée de réconciliation factuelle [F018](../F018-reliability-recovery/interfaces.md).
Elle constate au ledger le retrait déjà attesté comme `confirmed_success`, selon
la [machine d’action](../../architecture/failure-recovery.md#machine-détat-daction).
Elle ne prépare ni ne résout un dispatch, ne contacte aucun host et ne produit
aucun permis d’effet. Aucun repli ne réémet le retrait, une entrée, une rotation
de secret, un arrêt ou une activation. Elle n’accorde pas `accept_risk_retry`.
Le daemon produit l’attestation. Une preuve synthétique est réservée à une
fixture.

L’enveloppe v2 porte le projet exact, le terminal dans `aggregate_id` et la
lignée active. `expected_revision` est la révision actuelle du contrôle et doit
encore égaler la révision source du retrait attesté. Le payload fermé exige
tous les champs du tableau.

| Champ | Valeur et liaison requises |
|---|---|
| `kind` | Constante `dispose_terminal_release`. |
| `terminal_id`, `process_run_uuid` | UUID non nuls de la génération physique source. `terminal_id` égale l’agrégat. |
| `source_action_id`, `source_dispatch_id`, `source_receipt_id` | UUID non nuls de l’action `ReleaseTerminal`, de son unique dispatch consommé et de son reçu d’acceptation original. |
| `history_command_id`, `history_receipt_id` | UUID non nuls de la commande d’attestation et de son reçu `Completed`. |
| `history_result_ref` | Référence exacte `terminal-release-history:<source_action_id>:<source_dispatch_id>` portée par ce reçu. |
| `observation_object_hash` | Digest `sha256:` suivi de 64 chiffres hexadécimaux minuscules, égal à l’objet du premier fait scellé. |

Le writer résout l’acteur, le principal actif et le rôle effectif depuis la
session authentifiée. Il vérifie l’habilitation et le mandat de réconciliation
sur ce projet et cet effet selon la [chaîne d’autorité](../../architecture/security-boundaries.md#chaîne-dautorité),
les permissions du broker et F018, avec les liens de propriété de la source.
Un nom de rôle, une commande cliente ou une référence à une preuve ne confère
aucun mandat. Le [coordinateur Rust interne](../F018-reliability-recovery/technical-design.md#coordinateur-de-reprise)
agit dans le périmètre de son plan F018 qualifié et de son autorité existante.
Les politiques, portées et révocations effectives sont revalidées par le writer.
Les [modes du daemon](../../architecture/runtime-lifecycle.md#machine-détat-du-daemon)
restent opposables. Le daemon refuse cette écriture en `read_only_recovery`.
En `recovering`, seules les écritures internes prévues par le plan sont admises.

La chaîne scellée doit lier exactement reçu source, contexte immuable, action,
unique marqueur de dispatch, fait `TerminalReleaseHistoryObserved`, liaison du
reçu d’attestation et objet publié disponible et vérifié. Elle conserve projet,
lignée, terminal, génération physique, allocation initiale et son digest, host,
identité OS complète, bail/fence/révision sources et header natif entier. Le
reçu d’attestation et la source appartiennent à la lignée active. L’époque du
retrait peut précéder celle du daemon. Le boot, le digest de l’ACK et l’époque
d’inspection décrivent l’observation historique du retrait.

Pour une première application, action et intention sources sont
`outcome_unknown`. Le ledger pointe encore vers la génération et le bail
sources, avec le fence courant égal au fence source et sans révision ultérieure.
Le bail exact est `reconciling` ou `suspect`. Le writer applique les mêmes
gardes de preuve et conserve l’échéance, y compris si elle est passée.
Bail `held`, `released` ou `revoked`, contrôleur successeur,
intention incompatible concurrente ou identité divergente ferment la première
application. Aucun état de fin du terminal ou du processus n’est réécrit.

Le writer engage les écritures suivantes dans une seule transaction.

- la référence au fait déjà scellé et la réconciliation de l’action source en
  `observed_success`, avec `ActionReconciled` sur l’agrégat action à sa propre
  révision suivante et avec le même dispatch.
- l’intention de retrait en `disposed`, sa révision suivante et sa preuve de
  disposition (`observation_object_hash`, `disposition_event_id`), distincte de
  la voie native `retire_resolved` vers `observed`.
- le seul bail de contrôle source en `released`, une seule incrémentation de la
  révision de contrôle et la clôture de la seule barrière portée par ce retrait.
- `TerminalReleaseDispositionRecorded` sur l’agrégat terminal à cette nouvelle
  révision de contrôle, avec reçu/action/dispatch sources, reçu d’attestation et
  hash scellé exacts. Le [schéma d’événement](../../schemas/event.schema.json)
  ferme son payload de disposition.
- `EffectOutcomeResolved` sur chaque Run effectivement bloqué par cette action
  selon un lien persistant F018. Le reducer conserve les autres barrières et applique les gardes
  de [ResolveBlock](../../architecture/state-machines.md#progression-de-diagnostic-sous-blocage-deffet--r6),
  avant toute reprise.
- le reçu de disposition `Completed` et l’outbox de ces événements.

Selon le [modèle d’événements](../../architecture/event-model.md#enveloppe-dévénement),
`ActionReconciled` a pour cause `{kind:"command", id:<receipt_id de disposition>}`.
La trace terminal et les événements des Runs ont pour cause cet événement
`ActionReconciled`, et portent le même `command_id`. La chaîne référence aussi
les reçus source et d’attestation, sans réécrire leurs événements. Le nouveau
reçu vise l’agrégat terminal. `new_revision` vaut la révision de contrôle source
plus un et `event_cursor` désigne `TerminalReleaseDispositionRecorded`, même si
d’autres événements de la transaction ont une séquence supérieure. Il porte
`terminal-release-disposition:<source_action_id>:<source_dispatch_id>`.
La lecture ordinaire par `GetCommandReceipt` renvoie le reçu. La relecture
causale référence l’événement terminal au curseur du reçu.
Lorsque `GetStateSnapshot` projette le terminal selon ses gardes de portée,
d’identité et de ressources, la vue et son watermark exposent le bail
`released` et la nouvelle `control_revision`, avec les états du terminal et
du processus conservés.

Le [sens de `detached`](../../specs/terminal-management.md#états-et-commandes)
est l’absence de client UI. La transaction conserve `terminal_sessions.state`.
Le pointeur vers le bail historique peut rester présent sans capacité active.
Le writer conserve l’échéance, le fence monotone, le processus, le host, le PTY,
les séquences d’entrée, les trois réservations et les slots éventuels.
La fin d’une ressource exige son observation et sa transition propres. Toute réacquisition reste une
nouvelle commande, un nouveau bail/fence et une observation d’activation.

L’ordre de contrôle et la rétention suivent le
[contrat IPC](../../architecture/ipc-and-apis.md#commandenvelope). Le writer
vérifie la lignée avant la recherche idempotente. Pour le même acteur, la même
clé et le même digest rendent le reçu initial. Une même clé divergente donne
`IdempotencyConflict`. Après la fenêtre
complète, le tombstone impose `ContractViolation/IDEMPOTENCY_WINDOW_EXPIRED`.
Une nouvelle clé n’est pas un rejeu et échoue sur la révision source après
disposition, sans nouvel événement, révision ou dispatch.

| Condition de refus | Erreur IPC |
|---|---|
| Forme ouverte ou mal typée | `InvalidArgument` |
| Source ou reçu étranger | `NotFoundOrHidden` |
| Autorité effective insuffisante | `CapabilityDenied/OPERATION_NOT_AUTHORIZED` |
| Lignée obsolète | `StaleFence/STALE_AUTHORITY_GENERATION` |
| Révision différente | `RevisionConflict` |
| Bail, fence ou génération remplacés | `StaleFence` |
| Objet absent ou invérifiable | `ContractViolation/EVIDENCE_UNAVAILABLE` |
| Chaîne contradictoire | `ContractViolation` |
| Opération incompatible non disposée | `ResourceBusy` |

Chaque refus préserve l’action, le bail, les ressources et la barrière.

Les reçus et faits historiques conservent octets, curseurs et provenance après
disposition. Leur lecture autorisée ne dépend pas de l’éligibilité
`outcome_unknown` à une nouvelle mutation. Un reçu d’ancienne lignée reste
`historical` sans droit d’agir. La lecture conserve les curseurs du fait et de
sa liaison, avec le watermark du snapshot. Aucune lecture ne rétablit le contrôle.
Les liens et tombstones suivent
[la rétention Q-12](../../architecture/storage-model.md).

Le schéma courant qualifie directement les deux voies de clôture du retrait
([ADR-23](../../architecture/adr/ADR-23-current-database-schema.md)) : la voie
normale `retire_resolved` vers `observed`, et la voie de disposition factuelle
(`retire_resolved` après reprise sur crash ou `outcome_unknown` avec action
source `outcome_unknown`) vers `disposed` adossée à
`TerminalReleaseHistoryObserved`, `TerminalReleaseHistoryReferenced`,
`TerminalReleaseDispositionRecorded` et à l’action source passée à
`observed_success`. Aucune migration additive ni forme
historique antérieure n’est maintenue avant la V1. La reconnaissance d’un
retrait `disposed` par une réacquisition `AcquireTerminal` exige la preuve de
disposition engagée par cette transaction et l’action source `observed_success`.

L’oracle reste une fixture SQLite synthétique utilisant les ports Store de
preuve, d’attestation et de commande, du décodage de `ReconcileProcess` au reçu.
Il vérifie ensemble intention `disposed`, action réconciliée, seul bail libéré,
révision/curseur causaux et réservations intactes, avec états UI distincts
conservés. Il distingue un Run lié, un Run sans lien et d’autres barrières.
Les refus couvrent autorité/mandat et mode, projet/lignée, source/reçu/dispatch/hash,
révision et bail remplacés, preuve absente, expiration et `suspect` sans preuve.
Coupure avant commit, reçu perdu après commit, rejeu et lectures historiques
vérifient atomicité et absence de seconde application. Les ports natifs et
outils sont des sentinelles à zéro appel ; aucun UPDATE SQL isolé ou test de
retraite d’allocation physique ne remplace cet oracle.

Une nouvelle commande enregistrée `AcquireTerminal` peut reprendre le même PTY
après un retrait qualifié. Cette branche est distincte du renouvellement : elle
crée un nouveau bail et un fence strictement supérieur, même dans la même époque.
Elle lie explicitement la preuve du retrait antérieur. Seule l'observation
d'activation engage ce contrôle. L'ancienne commande et son ancien bail ne
retrouvent aucun droit par rejeu. Le transfert d'un contrôle encore détenu garde
sa règle d'époque strictement supérieure.

## Entrée binaire du terminal

`SendTerminalInput` exige l’UUID du projet dans l’enveloppe. L’agrégat est le terminal visé et `expected_revision` vise sa révision de contrôle. Le [schéma de commande](../../schemas/ipc-command.schema.json) ferme le payload à `terminal_id`, `process_run_uuid`, `lease_id`, `fence`, `input_seq` et `payload_bytes`. Les trois identifiants sont des UUID. Le fence et la séquence sont des entiers de 1 à 2⁵³−1. `payload_bytes` contient 1 à 65 536 entiers de 0 à 255 et accepte les octets non textuels.

Pour une nouvelle entrée, le writer revalide le principal authentifié, la portée, la politique, le gel, le bail courant et son fence. Il vérifie la génération, la révision de contrôle et la séquence suivante. L’intention, les diagnostics et les preuves d’action représentent la charge par son digest et sa longueur. La sortie du PTY, y compris un écho éventuel, suit les règles de capture et de masquage des journaux du terminal. Le reçu d’intention peut être relu sans répétition de l’effet. Le renouvellement du bail exige un reçu natif corrélé et un bail encore valide au moment de la projection. Une issue inconnue conserve la dernière séquence confirmée.

## Lecture causale de l’acquisition

Le client lit le reçu de commande ordinaire avec `GetCommandReceipt` et un payload fermé `{command_id}`. Pour obtenir les faits du contrôle observé, il transmet `{command_id, result_ref}` avec l’identifiant du projet exact dans l’enveloppe. Il reprend la référence exacte du reçu d’`AcquireTerminal`. Une allocation porte `terminal-allocation:<terminal_id>` et un transfert porte `terminal-control:<action_id>`. La référence comporte de 1 à 128 octets UTF-8 sans caractère de contrôle. La requête est soumise aux restrictions d’autorité de `GetCommandReceipt`.

Le [schéma de réponse](../../schemas/ipc-query-response.schema.json) définit `terminal_acquisition_response`. Son résultat fermé porte les identifiants du reçu, de la commande, de la lignée, du daemon et du terminal, les identités de processus, `reused`, l’état `ready`, `busy` ou `detached` et les faits du bail et du contrôle. `cursor` identifie l’événement causal de contrôle observé. `watermark` donne le curseur du snapshot de lecture. `lease_expires_at` est l’échéance en millisecondes Unix. `input_seq` est la dernière séquence confirmée par un reçu natif durable. Pour un PTY neuf, la valeur zéro vient de l’observation native capturée lors du lancement.

La lecture vérifie la propriété du reçu, la portée du projet, la lignée et le bail courant, ainsi que la preuve publiée du dispatch et de son observation. Le snapshot SQLite et les preuves déjà enregistrées suffisent à cette lecture. Les champs se limitent aux faits du contrôle observé. Chaque action vérifie séparément la capacité, le gel, la politique et le bail avant d’engager un effet.

Une forme invalide retourne `InvalidArgument`. Un reçu ou une référence étrangère retourne `NotFoundOrHidden`. Un contrôle sans observation qualifiée ou un bail expiré ou remplacé retourne `StaleFence`. Une preuve indisponible renvoie `ContractViolation/EVIDENCE_UNAVAILABLE`, y compris un ancien objet de lancement dont la séquence native manque. Le reçu ordinaire reste inspectable selon son contrat.

## Préparation durable de l’allocation

Dans la variante de création par un opérateur humain, le service obtient le principal depuis la session authentifiée. Il résout la mission, la portée et la commande effective avant de passer au writer. Le port initial V010 couvre un programme absolu, un répertoire qualifié dans la racine principale du projet et une référence d’environnement versionnée et épinglée par digest. Le service reste responsable de vérifier cette référence et de résoudre chemins et symlinks. Les chaînes fournies par le client n’attestent aucune de ces vérifications.

Le bootstrap privé déposé pour le host déclare toujours le mode d'environnement qualifié du lancement, l'empreinte attendue de l'environnement effectif et l'empreinte de l'allocation ; le manifeste du host et l'accusé de handshake rendent les empreintes appliquées et l'état de contrôle natif. Un document amputé d'un de ces champs est refusé avant tout effet ([contrat courant](../../architecture/process-supervision.md#protocole-de-lancement)) ; aucun terminal ne reçoit l'environnement de son lanceur.

Le writer revalide acteur, principal, révisions de mission et de projet et politique. Il engage ensemble le reçu, le bail et les réservations auxiliaires du host, de l’enfant et du PTY, distinctes du pool d’exécution. Un rejeu rend le même reçu et la même préparation. L’événement d’allocation décrit l’état `preparing`. La propriété active est vérifiée aussi contre le registre des terminaux et processus au moment du dispatch et lors de sa résolution.

La résolution du lancement vérifie le marqueur durable exact du broker, le digest figé, les propriétaires et réservations, la lignée, le boot, l’époque, le fence et le délai du bail. Elle consomme une fois la préparation avant tout lancement. Une issue inconnue passe par la réconciliation. Un état `launch_resolved` ne suffit pas à constater qu’un processus est parti ou qu’un PTY est prêt. Ces constats attendent le producteur OS et le handshake du host.

Le writer engage la preuve du lancement et les lignes processus/terminal avec la phase d’observation du broker. L’instant de capture de l’identité peut précéder celui du reçu. La preuve doit appartenir au dispatch exact et satisfaire l’ordre temporel du [contrat SQLite](../../architecture/sqlite-design.md#actions-processus-et-preuves). Une identité observée puis une sortie confirmée par le même host peuvent former une observation valable même pour un processus bref.

Le retrait de la préparation conserve son historique. Le writer exige une observation interne attribuable à la même incarnation et liée causalement au marqueur ou à l’absence vérifiée de dispatch. Il vérifie toute ligne de terminal ou de processus déjà inscrite. Une ressource inconnue, un bail expiré, un redémarrage ou une restauration ne libèrent pas la propriété à eux seuls. L’opération de disposition reste interne. L’API publique ne permet pas au client de produire cette preuve. Voir le [contrat SQLite](../../architecture/sqlite-design.md#actions-processus-et-preuves).

## Configuration du terminal

`SetSettings` accepte `patch.terminal_runtime` sur le singleton `user/default`. La demande porte `project_id=null` et utilise les mêmes contrôles d’authentification et de révision que les autres paramètres utilisateur. L’omission du champ conserve la configuration existante. Une valeur explicite `null` est invalide. La version 1 configure séparément les plafonds de hosts, de processus et de PTY entre 1 et 50 et la durée de bail entre 1 000 et 300 000 ms.

Chaque configuration porte entre un et seize profils. Un profil contient `profile_id`, `version` et une table non vide `variables`. Le profil est qualifié par le serveur et son contenu est épinglé. Un couple identifiant/version reste lié au même digest et la version effective d’un profil ne recule pas. Le writer contrôle l’unicité des identifiants dans la liste. La version 1 accepte uniquement les valeurs de locale, de terminal et de fuseau énumérées dans le [schéma de commande](../../schemas/ipc-command.schema.json). Les secrets suivent le coffre F017 et n’entrent ni dans cette table ni dans le manifeste de lancement.

Le service résout `environment_profile_id` à partir de cette configuration avant la préparation durable. Un profil absent, une configuration invalide ou un contrôle d’autorité insuffisant ferme l’acquisition avant effet. Lorsque `terminal_runtime` est présent, le schéma refuse les champs inconnus dans `payload`, `patch` et les profils. Les champs de patch déjà admis restent utilisables avec lui. Les tests de la voie produit doivent aussi vérifier la persistance, la configuration effective des pools et l’observation du PTY.

## Fin du processus et restitution des capacités auxiliaires

`StopProcess` conserve son payload fermé avec les champs optionnels `terminal_id`, `process_id`, `process_run_uuid`, `lease_id`, `fence`, `reason` et `grace_timeout_ms`. Le projet de l'enveloppe est explicite et le délai de grâce va de 0 à 3 600 000 millisecondes. Le serveur résout et vérifie l'identité exacte du processus. Le reçu constate l'intention. Les observations d'arrêt déterminent le résultat atteint.

Après une observation `ProcessStopObserved` attestant `direct_exit=true`, `confirmed_group_clear=true`, aucun survivant ni descendant détaché et l'état `exited` du processus exact, le daemon peut achever le cycle de l'hôte auxiliaire. Il vérifie l'identité OS par boot, instant de démarrage, UID et pair socket, puis demande `Shutdown` authentifié sous le fence courant. La fin OS et le reap doivent être observés avant la restitution transactionnelle des réservations de cet hôte, de l'enfant et du PTY. L'événement `TerminalCapacityReleased` lie le contexte, le `process_run_uuid` et l'identité d'hôte concernés. Une observation partielle, inconnue ou divergente conserve les réservations et sa condition de réconciliation.

La reprise peut achever ce même nettoyage pour un processus déjà sorti dont les preuves exactes subsistent. Les allocations, identités de processus, reçus et journaux restent consultables selon leur rétention. Après la fin qualifiée du host, les logs retenus se lisent depuis le spool autorisé. `ReleaseTerminal` suit toujours son contrat de retrait du contrôle, avec l'ACK natif et la disposition de lease propres à cette opération.
