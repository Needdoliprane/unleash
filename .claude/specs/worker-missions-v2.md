# Contrat worker universel `worker-missions.v2` et profil `Hector Local Pro` (`ADR-25`)

Références canoniques : [ADR-26](../architecture/adr/ADR-26-event-scale-redundancy-nats.md) · [ADR-25](../architecture/adr/ADR-25-universal-aifm-hector-execution.md) · [ADR-24](../architecture/adr/ADR-24-aifm-worker-pull.md) · [ADR-10](../architecture/adr/ADR-10-ai-guard-boundary.md) · [aifm-worker-pull.md](aifm-worker-pull.md) · [ai-guard.md](ai-guard.md) · [local-models.md](local-models.md).  
Miroirs de gouvernance externes (lecture seule) : `ovpt-aifm@0a2d7c5c2e3a27ddb61e09cd7e02cf1b5084f5b4` (`docs/adr/0011-socle-execution-ai-guard-unleash.md`, `docs/specs/worker-execution-v2.md`, `AIFM-031`, `AIFM-032`, `docs/agents/prompt-unleash-execution-v2.md`) · `ovpt-hector@b7c015d1a374c9384c84b14ff68029e38408a42e` (`docs/adr/0007-hector-front-b2c-sur-aifm.md`).  
Statut : gouvernance et contrat cible pré-V1 arrêtés le 6 décembre 2026 ; aucune preuve runtime affirmée ici (`product_test_status: not_run`).

## 1. Garantie d’autonomie et confinement opt-in

Pour un webhook `aifm.workflow-execution.v1`, C12 transmet les variables mappées
dans `inputs`. Avant `claim-start`, le worker compare `workflow_sha256` au digest
brut de la publication relue et acquittée. Il copie uniquement l’objet `inputs`
dans `CreateRun.inputs`, y compris depuis l’état matérialisé après interruption.
Un champ absent ou nul laisse les entrées absentes. Une autre forme JSON ou un
digest divergent interrompt le départ. Les pièces CDR restent dans leur espace
confiné. Le moteur épingle ces entrées pour les chemins `/input/…` du run.

- `unleashd`, `unleash-client`, `unleash-tui` et `unleash-gui` demeurent 100 % autonomes open source (Apache-2.0) sans dépendance d’exécution vers `unleash-aifm-bootstrap`, AIFM, Hector ou `AI-Guard` (`F001`, `F005`, `F015`, [ADR-24](../architecture/adr/ADR-24-aifm-worker-pull.md)).
- Toutes les capacités décrites dans cette spécification sont strictement **opt-in** et activées uniquement via :
  - `unleash worker {bootstrap,claim-start,run,resume}` avec `--aifm-config <chemin>` (mode worker confiné AIFM/Hector) ;
  - `unleash worker mission` (`OPUS-027`, Pod `worker-v2*` lancé par AI-Guard sur contrat d’environnement `AIGUARD_*`, supervisant un `unleashd` éphémère avant d’exécuter `initial` ou `resume`) ;
  - `unleash worker pair (--hector-intent-file <chemin> | --hector-intent-stdin)` (mode compagnon appairé `Hector Local Pro`).
- Les invariants de séparation confiance/mission, relecture confinée de `bearer_token_path` à chaque `POST`, interdiction de lecture/écriture sous `.claude/` (`INV-046`) et interdiction de secret en log/Debug/contexte modèle (`INV-052`) s’appliquent à l’ensemble de `worker-missions.v2`.

## 2. Matrice des types de missions (`mission_kind`)

| `mission_kind` | Moteur Unleash mobilisé | Sortie / livrable principal | Contraintes de confinement |
| --- | --- | --- | --- |
| `workflow_run` | Workflow engine `unleash.workflow.v1.2` + hiérarchie agents ([ADR-12](../architecture/adr/ADR-12-hierarchy.md), [ADR-13](../architecture/adr/ADR-13-scheduler-budget.md)) | Artefacts `C07` + événements `C12/C21` | Worker Zero-Secret, relais LLM `C14`, `GuardPort v1.1` |
| `automation_replay` | Procédures réutilisables et supervision par blocs (`F019`) | Rapports / exports `C07` + journal d’exécution | Mode `replay` zéro-LLM ou `supervised` via relais `C14` |
| `code_diagnostic_j05` | `unleash-process-host` sur snapshot lecture/patch isolé | Diagnostics, résultats de tests et patchs `C07` | Isolation noyau `gVisor`/`Kata` (`AIFM-021`, `AIFM-032`), zéro réseau externe |
| `web_research` | `unleash-browser` (WebDriver W3C) | Synthèses et extraits sourcés `C07` | Proxy egress `AI-Guard` (`connect-permits` durables, anti-SSRF strict) |
| `commit_review` | Contrat historique `abc@7` ([aifm-worker-pull.md](aifm-worker-pull.md)) | Rapport Markdown `/review-report` (et/ou artefact `C07`) | Continuité stricte Tranches 1 & 2 |

## 3. Extensions de protocole opt-in sur `AIFM C12` (mTLS + Worker Zero-Secret, OpenAPI 3.1 canonique)

En complément des routes historiques Tranches 1 & 2 (`/fetch`, `/acknowledge`, `/acknowledgement`, `/claim-start`, `/review-context`, `/review-report`, `/review-report/read`), `worker-missions.v2` aligne **neuf routes mTLS fermées** sur le contrat canonique `ovpt-aifm/infra/orchestration/worker-missions-v2.openapi.yaml` (6 routes `ADR 0011` + 3 routes `ADR 0012` / `AIFM-033`) :

- **En-têtes HTTP obligatoires sur les 9 routes v2** :
  - Requête `POST` : `Authorization: Bearer <pod_token>` (relu dynamiquement depuis `bearer_token_path` à chaque appel), `Content-Type: application/json`, `Content-Length` explicite, `X-Correlation-Id` (UUID canonique minuscule), `Idempotency-Key` (`^[!-~]{1,128}$`, hors corps JSON), `X-Request-Digest` (`sha256:<64hex>` sur le JSON canonique UTF-8 RFC 8785 du corps exact).
  - Réponse `2xx` : vérification systématique de `X-AIFM-Receipt-SHA256` (`sha256:<64hex>` des octets JSON exacts), `Cache-Control: no-store` et `X-Correlation-Id` (sur `/fetch` v1/v2, `X-AIFM-Manifest-SHA256` reste en vigueur).
  - Enveloppe d’erreur fermée `ErrorResponse` (`code`, `message`, `correlation_id`, `retryable`, sans champ inconnu), couvrant `400 SECRET_MATERIAL_FORBIDDEN`, `403 MISSION_REVOKED`, `403 APPROVAL_DENIED_OR_REVOKED`, `409 idempotency_conflict`, `409 POD1_NOT_TERMINATED`, `409 TOOL_PROXY_NONCE_ALREADY_CONSUMED`, `409 TOOL_PROXY_OUTCOME_UNKNOWN`, `409 STALE_ATTEMPT_FENCED`, `409 REPORT_DIGEST_CONFLICT` et `503 provider_unavailable_no_external_fallback` (`retryable: false`).

1. **`POST /internal/v1/worker-missions/llm-relay`** (`aifm.worker.llm-relay.request.v2` / `aifm.worker.llm-relay.response.v2`, source unique partagée entre `unleash-model-router::aifm_relay` et `unleash-aifm-bootstrap::wire_v2`) : relaie une requête d’inférence bornée (`capability`: `generate|embed|rerank|judge_jev`, `prompt <= 32768`, `documents?`, `max_output_tokens?` 1..=8192, `provider_id?`, `allow_external`, `<= 256 KiB`) vers `AIFM C14` sous le budget `C11`. Aucune clé API ni secret BYOM n’est connu du worker ; en mode `allow_external=false` (`Hector Local Pro`), tout appel externe est refusé pré-réseau.
   Sur le relais C14, C12 renvoie notamment `429 BUDGET_EXHAUSTED` pour les plafonds C11 du locataire et du run. Distinguer cet épuisement d’une limitation de débit. Aucun de ces refus ne permet au transport de réémettre la requête.
2. **`POST /internal/v1/worker-missions/artifacts`** (`aifm.worker.artifact.submit.v2` / `aifm.worker.artifact.v2`) : dépose un livrable structuré (`<= 4 MiB` bruts inline, `content_base64 <= 5 592 408`, 5 types MIME fermés, `artifact_kind`, `filename`, `sha256`, `provenance?`) vers la quarantaine `C07`. Retourne `201 Created` (création) ou `200 OK` (rejeu idempotent sur même `Idempotency-Key` + `X-Request-Digest`, sans route `/artifacts/read`).
3. **`POST /internal/v1/worker-missions/events`** (`aifm.worker.event.publish.v2` / `aifm.worker.event.v2`) : publie un jalon borné (`<= 16 KiB`, `sequence`, `event_kind`, `step_id`, `status`, `progress_percent`, `approval_request_id?`, `counters? <= 8`) sans jamais inclure de secret ni de contenu documentaire brut.
   Pour `RunCompleted`, conserver les nombres d’étapes fournis par le gestionnaire, y compris zéro. Si `steps_completed` dépasse `steps_total`, refuser la clôture avant le premier dépôt d’artefact.
4. **`POST /internal/v1/worker-missions/checkpoint`** (`aifm.worker.checkpoint.save.v2` / `aifm.worker.checkpoint.v2`) : persiste un checkpoint (`WAITING_HUMAN_APPROVAL` ou `PAUSED_RETRYABLE`, `checkpoint_payload_b64 <= 256 KiB` bruts, `checkpoint_digest`) ; en `WAITING_HUMAN_APPROVAL`, transporte distinctement `approval_request_id` (`appr_v1_<32hex>` ou UUID == `action_id`), `action_id`, `previous_evaluation_id` (strictement distinct), `action_canonical_digest`, `guard_approval_digest?` et `approval_expires_at?`, plus `connector_id`, `tool_name` (`action_verb`) et `action_summary` (`target_scope`) recopiés du blob scellé (`OPUS-070`) ; en `PAUSED_RETRYABLE`, omet ces 9 champs.
5. **`POST /internal/v1/worker-missions/resume-context`** (`aifm.worker.resume.request.v2` avec `pod_uid` + `checkpoint_digest` / `aifm.worker.resume.v2`) : fournit au Pod 2 (`unleash worker resume`) le checkpoint vérifié, `approval_resolution` (`ApprovalResolutionV1_1` verbatim `ai-guard`), `approval_receipt_digest` et `tool_proxy_execution_nonce` à usage unique. Un refus/révocation renvoie `403 APPROVAL_DENIED_OR_REVOKED` ou `403 MISSION_REVOKED` (`0` effet externe).
6. **`POST /internal/v1/worker-missions/tool-proxy/execute`** (`aifm.worker.tool-proxy.execute.request.v2` / `aifm.worker.tool-proxy.execute.response.v2`) : émis au plus une fois par Pod 2 avec `pod_uid`, `action_id`, `tool_proxy_execution_nonce`, `approval_receipt_digest`, `connector_id` (celui du blob scellé ; `--connector-id` ne peut que le confirmer, sinon sortie `6` avant `claim-start`) et `action_payload` expurgé (`<= 64 KiB`, zéro secret OAuth). Retourne `outcome` (`EXECUTED` | `UNKNOWN` | `NOT_EXECUTED`), `execution_id`, `replayed`, `reconcilable`, `summary` ; `UNKNOWN` ou `409 TOOL_PROXY_OUTCOME_UNKNOWN` bascule en état incertain sans jamais être traité comme un succès ni réessayé (`INV-035`).
7. **`POST /internal/v1/worker-missions/shard-context`** (`aifm.worker-shard-context-request.v2` / `aifm.worker-shard-context.v2`, `ADR-26` / `ADR 0012`) : récupère un shard `per_event` ou `micro_batch` et son curseur optionnel `resume_after_index`.
   C12 fait autorité sur le curseur. Un index local supérieur à celui de C12 ou fourni face à `null` bloque la reprise pour réconciliation avant le premier item. Une indication locale en retard ne rejoue aucun item confirmé.
8. **`POST /internal/v1/worker-missions/item-commit`** (`aifm.worker-item-commit-request.v2` / `aifm.worker-item-commit-receipt.v2`, `ADR-26` / `ADR 0012`) : commite immédiatement l’issue d’un item pré-crash (avec fencing `409 STALE_ATTEMPT_FENCED` contre tout Pod zombie).
9. **`POST /internal/v1/worker-missions/batch-report`** (`aifm.worker-batch-report-request.v2` / `aifm.worker-batch-report-receipt.v2`, `ADR-26` / `ADR 0012`) : soumet le rapport final canonique ASCII (`report_sha256`, `409 REPORT_DIGEST_CONFLICT` en cas de divergence) avec les 3 en-têtes v2 obligatoires.
10. **`GET /internal/v1/worker-missions/shards/{shard_id}/attempts/{attempt_id}/receipt?mission_id={mission_id}`** (`aifm.worker-attempt-receipt-status.v2`, `ASTRA-030`) : consultation strictement lecture seule (`SET LOCAL transaction_read_only = on` côté C12, réponse bornée `<= 64 KiB`, `X-AIFM-Receipt-SHA256`, `Cache-Control: no-store`, `X-Correlation-Id`) cléée exactement par `(tenant_id, mission_id, shard_id, attempt_id)` sans jamais substituer `current_attempt_id`. Retourne `CONFIRMED_COMPLETED` (`attempt_state == "COMPLETED"` + `report_sha256` + `receipt`), `PENDING_RECONCILIATION`, `RECEIPT_INCONSISTENT` ou `ATTEMPT_NOT_COMPLETED` (`EXPIRED_FENCED`).

## 3bis. Parallélisation haute volumétrie, micro-batching et redondance NATS JetStream (`ADR-26`)

- **Rôle de NATS JetStream et PostgreSQL HA (plan de contrôle `AIFM C12`)** :
  - **NATS JetStream** est qualifié dès la phase de développement comme bus durable répliqué d’ingestion et de dispatch des événements déclencheurs, partitionné par `tenant_id`, avec acquittement explicite, backpressure (`HTTP 202` jusqu’au plafond par entreprise, défaut `50 000`, puis `HTTP 429 Retry-After`) et flux DLQ.
  - **PostgreSQL HA** conserve l’autorité durable sur la déduplication `(tenant_id, workflow_id, event_id)`, les verrous d’`ordering_key` optionnelle, les quotas/budgets `C11`, les états de circuit-breaker, les reçus et l’audit.
  - Le worker Unleash ne se connecte jamais directement à NATS ni à PostgreSQL : `nats_stream_seq` ne circule qu’en métadonnée de corrélation d’audit dans les payloads `C12`.
- **Étanchéité entreprise** : **1 workflow appartient à une seule entreprise** (aucun partage inter-entreprises) ; **1 Pod / 1 shard appartient à une seule entreprise** (`tenant_id` unique contrôlé côté worker).
- **Profils d’exécution** :
  - `execution_profile = "per_event"` : exactement `1` item par shard/Pod (`workflow_run`, `code_diagnostic_j05`, `web_research`, `commit_review`, workflows agentiques ou à approbation humaine).
  - `execution_profile = "micro_batch"` : `1..=1000` items homogènes (recommandé `50..=500`) de la même entreprise pour `automation_replay`, exécutés séquentiellement dans le Pod avec curseur par item et reprise après `last_committed_index` en cas de crash Pod.
- **Isolation par item, DLQ, `INV-035` et circuit-breaker** :
  - Pour `worker batch` et `worker run --shard-id`, chaque item à exécuter exige une disposition explicite dans `--item-outcomes-file`. Une disposition absente arrête le traitement avant son acquittement et le rapport final. Les reçus précédents restent acquis. L’empreinte d’entrée ne vaut jamais preuve de sortie.
  - Un item corrompu passe en `failed_dlq` sans bloquer les autres items du shard.
  - Le rapport énumère sans trou les dispositions du suffixe après le curseur de reprise. Ses cinq compteurs en sont le décompte exact. Le dernier acquittement inclut les items `skipped_circuit_open`, exclus des échantillons du coupe-circuit. Après acquittement du dernier item, le suffixe est vide et ses compteurs sont nuls.
  - Un effet externe d’issue incertaine passe cet item en `outcome_unknown` (`INV-035`, jamais réessayé aveuglément).
  - Chaque reçu séquentiel lie le curseur aux compteurs du coupe-circuit dans le même point de contrôle. Seul un premier départ sans curseur ni état antérieur commence à zéro. En reprise, si C12 fournit l’objet durable optionnel `circuit_breaker_state` (`last_committed_index`, `executed_samples`, `hard_failures`, `tripped`) aligné sur `resume_after_index`, un Pod de remplacement sans fichier local peut reprendre directement ; sinon, un état local absent, illisible ou désaligné impose une réconciliation avant tout effet.
  - Les compteurs `steps_completed` / `steps_total` publiés sur `RUN_COMPLETED` reflètent exclusivement les actions/étapes DAG observées sur le run local (`GetRun`), distinctement de `callback_operations_completed`.
  - Si `(failed_dlq + outcome_unknown)` atteint le ratio de circuit-breaker configuré (défaut `20 %` après échantillon minimal), le worker cesse immédiatement d’exécuter les items restants (`skipped_circuit_open`) et remonte `circuit_breaker_tripped = true` à `C12`, qui met la file `(tenant_id, workflow)` en pause.
  - La version du workflow est résolue **au dispatch** : un hotfix `v2` publié pendant la pause s’applique aux événements encore en file, tandis que les runs/shards déjà engagés restent immuables (`INV-018`).
  - La supervision UI expose des **compteurs agrégés** par file/déclencheur (`queued`, `running`, `succeeded`, `failed_dlq`, `outcome_unknown`, état circuit-breaker & budget `C11`) avec drill-down paginé sur les anomalies.

## 4. Boucle `GuardPort v1.1 (approval_v1)` et reprise par Checkpoint

- Tant que `approval_v1` n’est pas explicitement négocié et qualifié, `unleash-guard-adapter` maintient le comportement fail-closed `none_accepted` d’[ADR-10](../architecture/adr/ADR-10-ai-guard-boundary.md).
- Lorsque `GuardPort v1.1 (approval_v1)` est négocié et renvoie `require_approval` avec un `approval_request_id` lié au digest canonique de l’action :
  1. `ActionBroker` interdit tout dispatch et passe l’action en attente d’approbation.
  2. Le worker sérialise son checkpoint dans `C12` (`/checkpoint`) et sort proprement avec le statut JSON autoritaire `"status": "waiting_human_approval"` (code de sortie processus `0` pour libérer immédiatement le Pod 1 sans déclencher un `CrashLoopBackOff` Kubernetes ; `C12` arbitre l'état métier sur le statut JSON et le checkpoint durable, jamais sur le seul code de sortie).
  3. À la reprise sur un **Pod 2 vierge** (`unleash worker resume`), le worker valide `/resume-context` (intégrité du checkpoint, fraîcheur de la génération et correspondance exacte du digest canonique approuvé) **avant** tout `claim-start` ou exécution locale, puis appelle au plus une fois le `Tool Proxy C15/Hector` (seul détenteur des tokens OAuth externes). Toute coupure réseau après émission bascule explicitement en `UNKNOWN` réconciliable, sans jamais réémettre silencieusement.
  4. En cas de refus humain ou de révocation (`C04` / `/v1/revocations`), le run se clôt sans aucun effet externe.

## 5. Profil opt-in `Hector Local Pro` (poste utilisateur)

- **Activation** : `unleash worker pair (--hector-intent-file <chemin> | --hector-intent-stdin)` consomme l’intention à usage unique (`HCT-098`) et provisionne une identité mTLS locale liée au `(account, tenant, generation)`.
- **Transport** : pull mTLS sortant uniquement vers le point d’entrée `worker-missions.v2` autorisé ; aucun port d’écoute entrant exposé sur le réseau local ou Internet.
- **Inférence locale stricte** : `unleash-model-router` impose `model_policy = local_only` (`allow_external=false`, [ADR-17](../architecture/adr/ADR-17-local-model-providers.md) : `Ollama`, `llama.cpp`, `LM Studio`). Toute absence de modèle local rend un refus fermé sans jamais basculer sur un fournisseur externe.
- **Confinement** : exécution encadrée par `AI-Guard` local (Docker/Podman rootless ou confinement OS strict Seatbelt/bubblewrap).

## 6. Critères de qualification croisée sans mocks (`AIFM-031` / `AIFM-032` / `EXT-GUARD`)

Les preuves réelles attendues (consignées à terme sous `qualification/evidence/` sans altérer les statuts `not_run` du dossier) couvrent :

1. **Non-régression autonome** : suite `cargo test --workspace --all-features` sans `--aifm-config` 100 % verte hors réseau.
2. **Lot `AIFM-031` (premier banc réel sans mocks)** : binaires Linux ARM64/x86_64 qualifiés contre le vrai serveur `AIFM C12` + vrai `ai-guard` (`main` fusionné) sur :
   - `workflow_run` utilisant le relais `C14` (zéro clé LLM dans le Pod) et déposant un artefact SHA-256 `C07` ;
   - `require_approval` (`GuardPort v1.1 / approval_v1`) → checkpoint `C12` → destruction prouvée du Pod 1 → approbation `C15` → reprise Pod 2 (`unleash worker resume`) → exécution unique (et cas `UNKNOWN`) ;
   - kill-switch réel sur révocation interrompant le run et rejetant toute requête tardive.
3. **Lot `AIFM-032`** : `web_research` via `unleash-browser` sous `connect-permits` egress `AI-Guard` (avec refus SSRF/hors-politique) et qualification complète du mode appairé `Hector Local Pro` (`allow_external=false`, zéro port entrant).
