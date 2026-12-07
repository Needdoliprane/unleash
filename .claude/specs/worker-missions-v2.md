# Contrat worker universel `worker-missions.v2` et profil `Hector Local Pro` (`ADR-25`)

Références canoniques : [ADR-26](../architecture/adr/ADR-26-event-scale-redundancy-nats.md) · [ADR-25](../architecture/adr/ADR-25-universal-aifm-hector-execution.md) · [ADR-24](../architecture/adr/ADR-24-aifm-worker-pull.md) · [ADR-10](../architecture/adr/ADR-10-ai-guard-boundary.md) · [aifm-worker-pull.md](aifm-worker-pull.md) · [ai-guard.md](ai-guard.md) · [local-models.md](local-models.md).  
Miroirs de gouvernance externes (lecture seule) : `ovpt-aifm@0a2d7c5c2e3a27ddb61e09cd7e02cf1b5084f5b4` (`docs/adr/0011-socle-execution-ai-guard-unleash.md`, `docs/specs/worker-execution-v2.md`, `AIFM-031`, `AIFM-032`, `docs/agents/prompt-unleash-execution-v2.md`) · `ovpt-hector@b7c015d1a374c9384c84b14ff68029e38408a42e` (`docs/adr/0007-hector-front-b2c-sur-aifm.md`).  
Statut : gouvernance et contrat cible pré-V1 arrêtés le 6 décembre 2026 ; aucune preuve runtime affirmée ici (`product_test_status: not_run`).

## 1. Garantie d’autonomie et confinement opt-in

- `unleashd`, `unleash-client`, `unleash-tui` et `unleash-gui` demeurent 100 % autonomes open source (Apache-2.0) sans dépendance d’exécution vers `unleash-aifm-bootstrap`, AIFM, Hector ou `AI-Guard` (`F001`, `F005`, `F015`, [ADR-24](../architecture/adr/ADR-24-aifm-worker-pull.md)).
- Toutes les capacités décrites dans cette spécification sont strictement **opt-in** et activées uniquement via :
  - `unleash worker {bootstrap,claim-start,run,resume}` avec `--aifm-config <chemin>` (mode worker confiné AIFM/Hector) ;
  - `unleash worker pair --hector-intent <ref>` (mode compagnon appairé `Hector Local Pro`).
- Les invariants de séparation confiance/mission, relecture confinée de `bearer_token_path` à chaque `POST`, interdiction de lecture/écriture sous `.claude/` (`INV-046`) et interdiction de secret en log/Debug/contexte modèle (`INV-052`) s’appliquent à l’ensemble de `worker-missions.v2`.

## 2. Matrice des types de missions (`mission_kind`)

| `mission_kind` | Moteur Unleash mobilisé | Sortie / livrable principal | Contraintes de confinement |
| --- | --- | --- | --- |
| `workflow_run` | Workflow engine `unleash.workflow.v1.2` + hiérarchie agents ([ADR-12](../architecture/adr/ADR-12-hierarchy.md), [ADR-13](../architecture/adr/ADR-13-scheduler-budget.md)) | Artefacts `C07` + événements `C12/C21` | Worker Zero-Secret, relais LLM `C14`, `GuardPort v1.1` |
| `automation_replay` | Procédures réutilisables et supervision par blocs (`F019`) | Rapports / exports `C07` + journal d’exécution | Mode `replay` zéro-LLM ou `supervised` via relais `C14` |
| `code_diagnostic_j05` | `unleash-process-host` sur snapshot lecture/patch isolé | Diagnostics, résultats de tests et patchs `C07` | Isolation noyau `gVisor`/`Kata` (`AIFM-021`, `AIFM-032`), zéro réseau externe |
| `web_research` | `unleash-browser` (WebDriver W3C) | Synthèses et extraits sourcés `C07` | Proxy egress `AI-Guard` (`connect-permits` durables, anti-SSRF strict) |
| `commit_review` | Contrat historique `abc@7` ([aifm-worker-pull.md](aifm-worker-pull.md)) | Rapport Markdown `/review-report` (et/ou artefact `C07`) | Continuité stricte Tranches 1 & 2 |

## 3. Extensions de protocole opt-in sur `AIFM C12` (mTLS + Worker Zero-Secret)

En complément des points de terminaison Tranches 1 & 2 (`/fetch`, `/acknowledge`, `/acknowledgement`, `/claim-start`, `/review-context`, `/review-report`, `/review-report/read`), `worker-missions.v2` définit cinq échanges mTLS bornés (corps JSON strict sans champ inconnu, `bearer_token_path` relu dynamiquement à chaque `POST`) :

1. **`POST /internal/v1/worker-missions/llm-relay`** (consommé par le backend opt-in `aifm_c14_relay` de `unleash-model-router`) : relaie une requête d’inférence bornée vers `AIFM C14` sous le budget `C11` du run courant. Aucune clé API OpenRouter ni aucun secret BYOM n’est connu du worker.
2. **`POST /internal/v1/worker-missions/artifacts`** : dépose de manière idempotente (clé déterministe + empreinte SHA-256 + métadonnées fermées) les livrables structurés du worker vers la quarantaine `C07` (au-delà des 32 KiB du seul rapport Markdown `abc@7`), avec lecture/réconciliation sur perte de réponse.
3. **`POST /internal/v1/worker-missions/events`** : publie des jalons d’exécution bornés et expurgés (statut, étape, pourcentage, compteurs) vers `C12/C21` sans jamais inclure de secret ni de contenu documentaire brut.
4. **`POST /internal/v1/worker-missions/checkpoint`** : persiste l’état sérialisé vérifié d’un run suspendu (`waiting_human_approval`) lié à son `approval_request_id` et à l’empreinte canonique de l’action avant arrêt propre du Pod 1.
5. **`POST /internal/v1/worker-missions/resume-context`** : fournit au Pod 2 (via `unleash worker resume --aifm-config <chemin>`) le checkpoint vérifié et le reçu d’approbation `C15`/`GuardPort v1.1` signés pour l’exécution unique de l’effet approuvé.
6. **`POST /internal/v1/worker-missions/batch-report`** (`ADR-26`) : soumet de manière idempotente et vérifiée par SHA-256 le rapport fermé d’un shard `per_event` ou `micro_batch` (`aifm.worker-batch-report.v2`), incluant l’issue individuelle de chaque item (`succeeded`, `retryable_error`, `failed_dlq`, `outcome_unknown`, `skipped_circuit_open`), le dernier `item_index` commité et l’indicateur `circuit_breaker_tripped`.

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
  - Un item corrompu passe en `failed_dlq` sans bloquer les autres items du shard.
  - Un effet externe d’issue incertaine passe cet item en `outcome_unknown` (`INV-035`, jamais réessayé aveuglément).
  - Si `(failed_dlq + outcome_unknown)` atteint le ratio de circuit-breaker configuré (défaut `20 %` après échantillon minimal), le worker cesse immédiatement d’exécuter les items restants (`skipped_circuit_open`) et remonte `circuit_breaker_tripped = true` à `C12`, qui met la file `(tenant_id, workflow)` en pause.
  - La version du workflow est résolue **au dispatch** : un hotfix `v2` publié pendant la pause s’applique aux événements encore en file, tandis que les runs/shards déjà engagés restent immuables (`INV-018`).
  - La supervision UI expose des **compteurs agrégés** par file/déclencheur (`queued`, `running`, `succeeded`, `failed_dlq`, `outcome_unknown`, état circuit-breaker & budget `C11`) avec drill-down paginé sur les anomalies.

## 4. Boucle `GuardPort v1.1 (approval_v1)` et reprise par Checkpoint

- Tant que `approval_v1` n’est pas explicitement négocié et qualifié, `unleash-guard-adapter` maintient le comportement fail-closed `none_accepted` d’[ADR-10](../architecture/adr/ADR-10-ai-guard-boundary.md).
- Lorsque `GuardPort v1.1 (approval_v1)` est négocié et renvoie `require_approval` avec un `approval_request_id` lié au digest canonique de l’action :
  1. `ActionBroker` interdit tout dispatch et passe l’action en attente d’approbation.
  2. Le worker sérialise son checkpoint dans `C12` (`/checkpoint`) et sort proprement (`waiting_human_approval`, code de sortie dédié distinct d’une erreur) afin qu’`AI-Guard` détruise immédiatement le Pod 1 et libère les quotas du tenant.
  3. À la reprise sur un **Pod 2 vierge** (`unleash worker resume`), le worker vérifie intégrité du checkpoint, fraîcheur de la génération et correspondance exacte du digest canonique approuvé avant d’appeler au plus une fois le `Tool Proxy C15/Hector` (seul détenteur des tokens OAuth externes). Toute coupure réseau après émission bascule explicitement en `UNKNOWN` réconciliable, sans jamais réémettre silencieusement.
  4. En cas de refus humain ou de révocation (`C04` / `/v1/revocations`), le run se clôt sans aucun effet externe.

## 5. Profil opt-in `Hector Local Pro` (poste utilisateur)

- **Activation** : `unleash worker pair --hector-intent <ref>` consomme l’intention à usage unique (`HCT-098`) et provisionne une identité mTLS locale liée au `(account, tenant, generation)`.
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
