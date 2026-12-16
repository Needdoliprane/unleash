# Intégration AI-Guard (`GuardPort v1.1` / `approval_v1`) & Worker Zero-Secret

AI-Guard forme avec Unleash une frontière de contrôle fail-closed sur les effets externes (sauvegardes, exécutions, connecteurs, écritures hors périmètre) grâce au contrat versionné **`GuardPort v1.1` (`unleash.guard_mapping.approval_v1`)**.

## 1. Architecture et canal sécurisé

Quand un contexte de trace OVPT est actif, l’adaptateur transmet `X-Request-ID` et `traceparent` à AI-Guard. Il conserve séparément `x-unleash-request-id`, propre à l’appel GuardPort.

- **Transport** : HTTPS TLS 1.2+ avec authentification mutuelle (**`https_mtls`**) et signature canonique **HMAC-SHA256** (RFC 8785) sur `/v1/health`, `/v1/capabilities` et `/v1/evaluate` (obligatoire lorsque le profil Guard configure une clé HMAC ou rotation multi-clés par `kid` ; 13 vecteurs officiels épinglés SHA-256 dans `crates/unleash-guard-adapter/tests/fixtures/guard-v1-jcs-hmac-vectors.json`).
- **Zéro redirection / zéro proxy implicite** : `HttpGuardAdapter` désactive redirections, proxies et retries automatiques sur effet incertain.
- **Modes `ConfigureGuard`** :
  - `broker_only` : courtier interne seul sans Guard externe.
  - `guard_optional` : Guard externe avec repli pré-autorisé explicite uniquement sur indisponibilité/timeout (`Unavailable`/`Timeout`) ; un refus d'authentification ou de signature (`Unauthorized`, HTTP 401/403) reste **strictement fail-closed** sans repli local.
  - `guard_required` : fail-closed total — aucune action sensible ne s'exécute si AI-Guard est indisponible ou sa référence secrète révoquée.
  - Épingle de processus : `unleashd --pinned-guard-endpoint <url>`, posée par `unleash worker persistent-ui` avec `UNLEASH_GUARD_URL`, n'admet que `guard_required` vers cet endpoint. Tout autre `ConfigureGuard` est refusé (`InvalidArgument`). Une configuration non conforme en base (fenêtre de démarrage, édition SQLite, restauration) bloque chaque action (`GuardUnavailable`) jusqu'au réalignement.

## 2. Les 3 décisions & boucle d'approbation humaine (`approval_v1`)

```mermaid
sequenceDiagram
    participant Op as Opérateur / Workflow
    participant U as unleashd (ActionBroker)
    participant G as AI-Guard (POST /v1/evaluate)

    Op->>U: RequestBackup / Action externe
    U->>G: Intention + digest + contexte (mTLS + HMAC)
    alt allow
        G-->>U: decision=allow
        U-->>Op: Action exécutée (completed)
    else deny
        G-->>U: decision=deny
        U-->>Op: Refus fail-closed
    else require_approval (approval_v1)
        G-->>U: decision=require_approval + approval_request_id
        U-->>Op: État claimed / approval_required (InspectRecovery)
        Op->>U: ResolveActionApproval(approve, payload_digest)
        U-->>Op: Reprise sécurisée -> completed (observed_success)
    end
```

![Approbation humaine GuardPort v1.1 dans l'interface Web](assets/guardport-human-approval.png)

## 3. Démonstration locale vs qualification croisée réelle contre `agentsandbox`

### Démonstration locale (`make up-guard`, pair simulé)
```sh
make up-guard
# ou
make example-08-ai-guard
```

[`examples/08-unleash-with-ai-guard/run.sh`](../examples/08-unleash-with-ai-guard/run.sh) est une **recette locale autonome** démarrant un pair simulé `GuardPort v1.1` mTLS + HMAC (`tools/make/guard_mock.py`), configure `unleashd` avec `guard_required`, puis vérifie successivement :
1. `ReadGuardHealth` → `healthy` ;
2. `allow` → sauvegarde immédiate `completed` ;
3. `deny` → blocage ;
4. `require_approval` → attente durable → `ResolveActionApproval(approve)` → Phase 2 `POST /v1/evaluate` (`approval_v1`) → `observed_success` ;
5. Kill-switch `RevokeSecretReference` → suppression réelle du coffre et blocage immédiat de toute nouvelle action.

### Qualification croisée réelle contre le vrai binaire `agentsandbox` (`ai-guard`)
Pour qualifier la boucle Phase 1 → décision opérateur réelle `/api/v1/human/approvals/{id}/decide` → `ResolveActionApproval` → Phase 2 `POST /v1/evaluate` (`Approve ⇒ dispatch_count == 1`, `Deny ⇒ dispatch_count == 0`) contre le vrai binaire `ai-guard` :

```sh
UNLEASH_TEST_AIGUARD_BIN=/chemin/vers/agentsandbox \
  cargo test -p unleash-daemon --test t_aiguard_live_cross_v1_1 --locked -- --ignored --nocapture
```

## 4. Mode Worker opt-in Zero-Secret (`ADR-25`)

Le relais C12/C14 compte les octets UTF-8 avant envoi. Le plafond du prompt est de 16 384 pour `generate`, 4 096 pour `judge_jev`, 2 048 pour `rerank` et 4 096 pour `embed` sans documents. Avec documents, `embed` transmet ceux-ci à la place du prompt (plafond C12 du prompt de 32 768 octets). Chaque document est limité à 4 096 octets, avec 8 documents au plus pour `embed` et 32 pour `rerank`.

Lorsqu'Unleash est lancé en mode worker confiné (`unleash worker {bootstrap,claim-start,run,resume,pair}`), **aucune clé LLM ni jeton OAuth** ne réside dans le pod worker :
- les appels modèles passent par le relais mTLS `C14` (`worker-missions.v2`) ;
- sur `require_approval`, le worker dépose un checkpoint durable portant `connector_id`, `tool_name` et `action_summary` scellés et validés (`OPUS-070` U1) et libère immédiatement son pod avant reprise sur un autre pod après approbation humaine (`--pod-uid`, `--checkpoint-digest` ; `--connector-id` ne peut que confirmer le connecteur scellé, sinon refus fail-closed sortie `6` avant `claim-start` et avant `/tool-proxy/execute`, `OPUS-070` U2).

En reprise, `NOT_EXECUTED` produit `RUN_FAILED` avec une progression de 0 %, zéro étape accomplie et zéro appel comptabilisé. Seul `EXECUTED` confirme cette étape.

Après un résultat connu du proxy, le journal conserve l’événement final et sa clé jusqu’à l’accusé de réception. La reprise du même Pod peut renvoyer cet événement à C12 sans rappeler le proxy. Une issue incertaine exige toujours une réconciliation.

`resume_after_index` désigne un élément du shard reçu. Dès le décodage, un index supérieur ou égal à sa longueur est refusé.

Avec `worker batch` ou `worker run --shard-id`, fournissez `--item-outcomes-file` pour les items à exécuter. Ce fichier JSON utilise les index décimaux sans zéro initial comme clés. Une disposition `succeeded` doit fournir le `result_sha256` calculé sur la sortie réelle. Un résultat absent suspend le lot avant le commit de cet item et avant le rapport final. Réconciliez les reçus du préfixe et les résultats manquants avant la reprise. Un item déjà acquitté ou ignoré par le coupe-circuit ne demande aucune entrée. Seul le coupe-circuit produit `skipped_circuit_open`. Le fichier d’entrée refuse cette disposition.

Le worker reprend après le dernier élément confirmé par C12. Si `--resume-after-index` dépasse ce curseur ou si C12 n’a encore rien confirmé, une avance locale suspend la reprise avant tout appel à l’exécuteur. Réconciliez les reçus avec C12 avant de relancer le shard.

Pour une page CDR, `X-AIFM-Receipt-SHA256` couvre la réponse JSON. Le manifeste engage séparément les octets PNG décodés. Les deux contrôles doivent réussir.

La réponse `shard-context` doit contenir `resume_after_index`. C12 indique explicitement `null` pour une première exécution. Si le champ manque, le worker refuse le contexte avant de traiter le lot.

Le rapport couvre les index consécutifs qui suivent le dernier reçu initial. Les éléments ignorés par le coupe-circuit sont acquittés et comptés séparément. Si tous les éléments ont déjà été acquittés, les cinq compteurs du rapport valent zéro et la liste est vide. C12 contrôle le premier index, la taille et la correspondance avec les événements du shard.

Si C12 acquitte un élément mais signale un curseur plus avancé, le worker séquentiel arrête la passe avant l’élément suivant et le rapport final. Réconciliez l’élément déjà invoqué et le curseur côté C12 avant toute reprise.

Conservez le point de contrôle privé du shard sur un stockage durable accessible au worker de remplacement. Le curseur doit correspondre au dernier reçu C12 et les compteurs doivent couvrir les éléments exécutés. En cas de perte du fichier, de désaccord ou de panne après acquittement, la reprise reste suspendue jusqu’à réconciliation. Le curseur seul ne permet pas de reconstituer les échecs.

Si C12 a reçu l’événement final mais que sa confirmation locale échoue, la reprise sur le même journal réémet cet événement avec le même identifiant. Une fois la confirmation enregistrée, une nouvelle ouverture ne publie rien.

Après chaque reçu C12 conforme, le worker enregistre les compteurs du coupe-circuit par écriture atomique locale. Si l’écriture échoue, il s’arrête avant l’élément suivant et le rapport final. C12 a déjà acquitté l’élément. Réconciliez le curseur et les compteurs avant reprise. Lorsque C12 fournit le champ optionnel `circuit_breaker_state` (`last_committed_index`, `executed_samples`, `hard_failures`, `tripped`) dans `shard-context`, un Pod de remplacement sans fichier local peut reprendre en toute sécurité dès que cet état est cohérent avec `resume_after_index` (et non contradictoire avec un fichier local résiduel).

Pour les callbacks CLI `unleash worker run` (`--llm-relay-prompt`, `--artifact-file`, `--step-action-file`), les compteurs `steps_completed` / `steps_total` publiés sur `RUN_COMPLETED` reflètent exactement les actions/étapes DAG observées via `GetRun`, tandis que `callback_operations_completed` comptabilise séparément l’opération callback worker.

Lors d’une révocation `GuardPort v1` (`POST /v1/revocations` ou `GET /v1/revocations/{revocation_id}`), Unleash accepte le champ optionnel signé `"audit": "unavailable"` (en excluant strictement `null`, toute autre valeur et tout champ inconnu), vérifie la signature HMAC-SHA256 sur cette projection et signale l’audit différé via `audit_deferred` / incident `guard_revocation_audit_deferred`.

Pour reprendre une simulation de shard avec ses compteurs, passez l’état conservé à `execute_batch_shard_with_state`. La variante `execute_batch_shard` repart avec des compteurs nuls. Le test `adr26_m16_reopened_breaker_matches_uninterrupted_shard` compare le suffixe et l’état final après dix points de reprise locale.

### Pod `worker-v2*` lancé par AI-Guard (`unleash worker mission`, `OPUS-027`)

Lorsque le contrôleur Kubernetes `ai-guard` instancie un Job éphémère `worker-v2*` avec `args: ["worker", "mission"]` (sans passer par `auto-entrypoint`, qui reste fail-closed code `2` dès que `AIGUARD_EXECUTION_MODE` est défini) :
- `unleash worker mission` valide l'ensemble du contrat d'environnement `AIGUARD_*` (15 variables en `initial`, 16 avec `AIGUARD_CHECKPOINT_SHA256` en `resume`) avant de créer `/workspace/.unleash-mission` ou de démarrer `unleashd` ;
- le superviseur démarre un `unleashd` éphémère (`--verify-integrity-on-boot`, UDS privé `0700`) puis exécute `run_worker_v2_with_options` (mode `initial`, clôture autonome `Complete` une fois l'état local terminal réussi observé, posture `guard_mode=broker_only` journalisée dans `/events`) ou `run_worker_resume_with_options` (mode `resume`, appel Tool Proxy `C15` au plus une fois) avant arrêt gracieux du daemon ;
- **limite documentée (`OPUS-027` U-5 / `RC4(b)`)** : le pont automatique entre une approbation `ActionBroker` en attente dans un daemon `GuardRequired` et le dépôt `POST /checkpoint` (`waiting_human_approval`) relève d'un lot dédié (requête IPC dédiée + couture GuardPort `c12-only`).

### Egress Web médié `web_research` (`OPUS-031` Phase 2, `U1`/`U2`)

Pour les missions `MissionKind::WebResearch` (`worker-v2-web`), le worker ne réalise **jamais** de connexion TCP directe vers une cible Web publique :
- **Proxy local chaîné (`unleash-platform`, `U1`)** : `EgressProxy::start_with_upstream` accepte une configuration `UpstreamProxyConfig` (adresse du médiateur `AI-Guard` + jeton `Proxy-Authorization: Bearer` optionnel jamais journalisé). En mode amont, toutes les requêtes `CONNECT` et HTTP sont chaînées vers le proxy amont sans résolution DNS locale de la cible ni `TcpStream::connect` direct ; les refus amont (`403` / `407`) sont relayés fidèlement sans ouvrir de tunnel.
- **Exécuteur `web_research` fail-closed (`unleash-cli`, `U2`)** : `unleash worker run --web-fetch-url <URL>` valide **avant toute I/O** que `AIGUARD_WORKER_EGRESS_MODE=c12-and-web-permits` et que `HTTPS_PROXY` est présent et valide (avec jeton projeté optionnel via `AIGUARD_WEB_EGRESS_TOKEN_FILE`). La requête `web_fetch` passe exclusivement par le proxy local chaîné. Sur refus `403` du médiateur amont, l'exécuteur produit un artefact JSON `unleash.worker.web-fetch-artifact.v1` avec `"status": "egress_denied"` et `"sources": []` sans jamais inventer de source.

## 5. Moindre privilège par Workspace Métier (`ovpt.workspaces.v1`, Mandat 55)

Un worker éphémère (`worker-v2` / C12 / Relais C14) ou un Atelier persistant (`persistent_confined_ui`) démarré pour un workspace métier `B` ne peut jamais consulter, modifier ou exfiltrer des données d'un autre workspace `D` ou `C` (même si l'utilisateur humain possède des droits sur `B` et `D`).

- **Zéro collision terminologique** : `AIGUARD_WORKSPACE_ID` / `X-AIGuard-Workspace-Id` désigne exclusivement l'identifiant du conteneur d'Atelier persistant ; `AIFM_DATA_WORKSPACE_ID` / `AIGUARD_DATA_WORKSPACE_ID` / `X-AIGuard-Data-Workspace-Id` désigne le Workspace métier/données (`ovpt.workspaces.v1`).
- **Verrouillage fail-closed au démarrage (C12)** : en mode `UNLEASH_MODE=aifm_workflow`, `DataWorkspaceScope` exige un `data_workspace_id` UUID non-nil cohérent entre le bundle d'auto-provisioning C12 et l'environnement AI-Guard (refus immédiat en cas d'absence, d'UUID nil/invalide ou de divergence).
- **Relais LLM/RAG C14 & défense en profondeur locale** : chaque appel C14 / RAG / lecture documentaire AIFM attache systématiquement l'en-tête `X-OVPT-Workspace-Id: <data_workspace_id>` et `workspace_id` dans le corps JSON. Toute tentative d'un prompt ou outil de cibler un autre workspace (hors `public` en lecture seule si `allow_public_workspace_read = true`) est rejetée **localement avant tout appel réseau** (`WorkspaceScopeViolation`).
- **Checkpoints, store SQLite & GuardPort v1.1** : `data_workspace_id` est persisté dans `workflow_runs`, `supervision_checkpoints` et `report_snapshots` (schéma SQLite v35), projeté dans les `attributes` de `GuardEvaluateRequest` / `GuardEvaluateRequestV1_1` (`data_workspace_id`, `data_workspace_slug`, compatible `#[serde(deny_unknown_fields)]`) et dans `TraceContext` (`workspace_id` des logs JSON `ovtp-logging`). Toute reprise de checkpoint vérifie strictement le couple `(tenant_id, data_workspace_id)` et refuse toute reprise croisée entre workspaces.
