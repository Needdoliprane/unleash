# ADR-26 — Parallélisation événementielle haute volumétrie, redondance et bus NATS JetStream (`worker-missions.v2`)

**Statut : accepté le 6 décembre 2026 sur décision directe de Louis (arbitrage complet `/grill-me`, 9 branches ; complète [ADR-13](ADR-13-scheduler-budget.md), [ADR-18](ADR-18-bounded-data-iteration.md) et [ADR-25](ADR-25-universal-aifm-hector-execution.md) sans modifier aucun invariant confirmé).**

## Contexte et séparation des responsabilités

Lorsqu’une entreprise soumet un pic massif d’événements déclencheurs (par exemple 10 000 événements `C` sur un workflow `A`), un daemon `unleashd` autonome demeure volontairement mono-writer ([ADR-01](ADR-01-sqlite-persistence.md), [ADR-21](ADR-21-mysql-persistence.md)) et borné au pool local 5/50 (`INV-012`, [ADR-13](ADR-13-scheduler-budget.md)).

Pour absorber la volumétrie, garantir la redondance sans perte et éviter tout effet « noisy neighbor » entre entreprises sans transformer `unleashd` en cluster distribué :

1. **Autonomie locale préservée (`ADR-24` / `ADR-25`)** : `unleashd`, `unleash-client`, `unleash-tui` et `unleash-gui` restent 100 % autonomes open source (Apache-2.0) sans aucune dépendance sur NATS, PostgreSQL ou AIFM. Le worker Pod lui-même ne se connecte jamais directement à NATS ni à PostgreSQL : il consomme exclusivement le contrat HTTPS `mTLS` `worker-missions.v2` sur `AIFM C12` (modèle **Worker Zero-Secret**).
2. **Orchestration distribuée au-dessus d’Unleash** : l’ingestion, la mise en file répliquée, le partitionnement par entreprise, le fair scheduling, les quotas et le failover vivent dans le plan de contrôle externe (`AIFM C12` + `AI-Guard`).

## Décisions arrêtées

### 1. Propriété stricte des workflows et isolation « Noisy Neighbor »
- **1 workflow = 1 entreprise** : aucun partage de définition de workflow entre entreprises distinctes ; chaque entreprise possède ses définitions, secrets, politiques et quotas.
- **File partitionnée par `tenant_id`** + **quota de concurrence (Pods max) et budget `C11` par entreprise** + **fair scheduling pondéré entre entreprises** : un pic de 10 000 événements dans une entreprise C sature uniquement le quota de C sans jamais ralentir ni affamer une entreprise B.

### 2. Deux profils d’exécution (`per_event` et `micro_batch`)
Le contrat `worker-missions.v2` distingue deux profils d’exécution :
- **`per_event`** : `1` événement = `1` tentative / `1` Pod éphémère isolé (workflows agentiques, appels LLM, approbations humaines `GuardPort v1.1`).
- **`micro_batch`** : un shard homogène d’une **seule** entreprise (`50` à `500` événements par défaut, borné `1..=1000` dans l’enveloppe `for_each` v1.2 d’[ADR-18](ADR-18-bounded-data-iteration.md)) exécuté par `1` Pod isolé pour les workflows rapides et déterministes (`automation_replay`), avec résultat individuel par item. Un Pod ne traite jamais deux entreprises différentes.

### 3. Ordonnancement, déduplication et résolution de version au dispatch
- **Déduplication stricte** sur la clé `(tenant_id, workflow_id, event_id)` avant admission.
- **Parallélisme par `ordering_key` optionnelle** : les événements sans clé ou portant des clés distinctes s’exécutent en parallèle ; les événements partageant une même `ordering_key` (ex. même dossier, facture ou branche Git) sont sérialisés pour éviter toute course métier.
- **Résolution de version au dispatch (`INV-018`)** : un run ou shard déjà démarré reste immuablement épinglé à sa version engagée (`v1`), tandis qu’un hotfix (`v2`) publié par l’entreprise s’applique automatiquement aux événements encore en file lors de la reprise.

### 4. Redondance et bus durable : NATS JetStream dès maintenant + PostgreSQL HA
Sur décision explicite de Louis, **NATS JetStream** est intégré **dès maintenant** (développement, tests de qualification et production) dans le plan de contrôle externe, en complément de PostgreSQL HA :
- **NATS JetStream répliqué** : bus d’ingestion et file distribuée haute volumétrie partitionnée par entreprise (`tenant_id`), avec acquittement explicite, redelivery borné, backpressure et flux DLQ — remplaçant un simple réveil Redis pour rendre le développement et les tests de charge/failover réalistes dès le premier jour.
- **PostgreSQL HA (primaire + failover réplica)** : demeure l’autorité durable des décisions, transitions, tables de déduplication `(tenant_id, workflow_id, event_id)`, verrous d’`ordering_key`, quotas/budgets `C11`, état du circuit-breaker, reçus de réconciliation et audit.
- **Dispatchers `C12` stateless en actif/actif** (leases + fencing) et **nœuds K8s / `AI-Guard` redondants** avec warm-pool de Pods vierges.

### 5. Tolérance aux pannes, isolation par item, DLQ et circuit-breaker (`INV-035`)
Chaque item d’un shard ou d’une file produit une issue fermée parmi :
- `succeeded` (avec digest de résultat),
- `retryable_error` (erreur transitoire sans effet externe émis, réessayée avec backoff borné),
- `failed_dlq` (poison pill isolé dans la DLQ de l’entreprise sans bloquer les 9 999 autres items),
- `outcome_unknown` (effet externe d’issue incertaine : **jamais réessayé aveuglément**, basculé en réconciliation explicite conformément à `INV-035`),
- `skipped_circuit_open` (items restants non exécutés lorsque le circuit-breaker s’ouvre).

Si le taux d’échecs (`failed_dlq + outcome_unknown`) dépasse le seuil configuré (ex. `20 %` après un échantillon minimal) sur `(tenant_id, workflow_id)`, un **circuit-breaker** met en pause proprement la file concernée pour stopper l’hémorragie avant de consommer le reste du lot et permettre la publication d’un hotfix `v2`. En cas de crash d’un Pod, la reprise repart après le dernier `item_index` commité (`at-most-once` sur les items déjà validés).

### 6. Backpressure à l’ingestion, protection budget `C11` et supervision UI agrégée
- **Backpressure** : l’API d’ingestion répond `HTTP 202 Accepted` tant que la file de l’entreprise reste sous son plafond (défaut `50 000` événements en attente), puis `HTTP 429 Too Many Requests` avec `Retry-After`.
- **Budget `C11`** : si le budget de l’entreprise atteint `100 %`, la file passe en pause propre (zéro perte, reprise dès recharge budget).
- **Supervision UI agrégée** : les pics de 10 000 événements sont projetés par file/déclencheur sous forme de compteurs temps réel (`queued`, `running`, `succeeded`, `failed_dlq`, `outcome_unknown`, état circuit-breaker et budget) avec drill-down paginé sur les anomalies, sans saturer les flux SSE.

## Conséquences côté Unleash et mandat AIFM

- Côté **Unleash**, `crates/unleash-aifm-bootstrap` étend son contrat wire `worker-missions.v2` (strictement opt-in, zéro dépendance NATS/PostgreSQL dans les crates Unleash) avec `MissionKind`, `ExecutionProfile` (`per_event` / `micro_batch`), la validation et l’exécution déterministe bornée de shards (`BatchShardSpec` / `BatchShardReport` / `ItemDisposition` / circuit-breaker / reprise `resume_after_index`) ainsi que les méthodes client mTLS `v2` (`/events`, `/artifacts`, `/checkpoint`, `/resume-context`, `/batch-report`).
- Côté **AIFM (`ovpt-aifm`)**, un mandat d’évolution amont dédié porte l’intégration immédiate de NATS JetStream, le couplage PostgreSQL HA + dispatchers actif/actif, le fair scheduler par tenant, les endpoints `worker-missions.v2` correspondants et la vue agrégée de supervision.
- Les contrats détaillés sont consignés dans [worker-missions-v2.md](../../specs/worker-missions-v2.md) ; aucune preuve runtime n’est revendiquée tant que la qualification croisée sans mocks (`AIFM-031` / `AIFM-032`) n’est pas exécutée.
