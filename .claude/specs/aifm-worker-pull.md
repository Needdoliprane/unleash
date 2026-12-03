# Bootstrap worker AIFM C12 — Spécification tranche 1

Référence : [ADR-24](../architecture/adr/ADR-24-aifm-worker-pull.md) · Statut : tranche 1 implémentée côté Unleash (`unleash-aifm-bootstrap` + `unleash worker bootstrap`), contrat de démarrage métier et qualification croisée AIFM/AI-Guard ouverts.

## 1. Garantie d'autonomie par défaut

OVPT Unleash demeure 100 % autonome par défaut (`F001`, `F005`, `F015`) :

- `unleashd`, `unleash` (toutes les commandes existantes), `unleash-tui` et `unleash-gui` n'initient aucun appel réseau sortant et n'exigent ni configuration AIFM ni service AI-Guard.
- Le chemin AIFM n'est exécuté que sur invocation explicite de `unleash worker bootstrap --aifm-config <chemin>` avec une configuration de confiance fournie par l'installation.

## 2. Séparation confiance / mission

| Catégorie | Source autorisée | Champs | Règle d'isolation |
| --- | --- | --- | --- |
| Confiance & réseau d'installation | Fichier JSON local (`--aifm-config`) | `base_url`, `allowed_bootstrap_origins`, `server_ca_pem_path`, `client_cert_pem_path`, `client_key_pem_path`, `bearer_token_path`, `expected_installation_id`, `expected_policy_digest`, `expected_image_digest`, `unleash_revision` | Jamais surchargé par les réponses AIFM ; `base_url` obligatoirement `https://hote[:port]` nu, sans `userinfo`, query ni fragment, présent dans `allowed_bootstrap_origins` ; `tls_certs_only` sans racines système ; `fstat` avant lecture sur clé privée et jeton Bearer (`mode & 0o027 == 0`, interdisant tout accès public ou écriture groupe) chargés en `Zeroizing` sans contrôle ASCII ni espace ; aucune écriture/lecture sous `.claude/` (`INV-046`), aucun secret journalisé, transmis en clair dans `Authorization` sans marquage sensible ou exposé dans `Debug` (`INV-052`). |
| Coordonnées de mission | Fichier JSON local (`--aifm-config`) | `mission_id`, `attempt_id` | UUID canoniques minuscules comparés bit-à-bit aux coordonnées retournées par AIFM. |
| Coordonnées daemon local | Fichier JSON local (`--aifm-config`) | `rendezvous_dir`, `data_root`, `state_file_path` (optionnel `0600`), `min_free_bytes` (défaut `1 GiB`) | `data_root` qualifié sur volume local, testé inscriptible et vérifié via `statvfs` (`>= min_free_bytes`) avant toute mutation IPC. |

## 3. Correspondance révision AIFM ↔ identité locale `unleashd`

Lors du premier démarrage d'un daemon vierge (aucun projet ni version de workflow publiée) :

| Notion | Source | Exemple `abc@7` | Rôle |
| --- | --- | --- | --- |
| Révision AIFM (`revision`) | Catalogue C12 AIFM (`manifest.mission.revision` / `manifest.workflow.revision`) | `7` | Révision immuable attribuée dans AIFM. La publication ultérieure d'une révision `8` dans AIFM laisse l'attribution de la tentative figée sur `7`. |
| Identifiant logique (`workflow_id`) | `manifest.workflow.name` == champ `workflow_id` du document décodé | `"abc"` | Nom logique dans AIFM et dans le catalogue local du daemon. |
| Octets bruts & digest brut (`digest`, `draft_digest`) | Base64 standard de `manifest.workflow.content_base64` (`1..=1 MiB`) | `sha256:47b8b4ac6ba49097d669aaa4856c7ca886422b8797260c3da623cf1411b47e73` | Octets UTF-8 bruts créés via `CreateWorkflowDraft` et relus exacts via `GetWorkflowDraft` (`text` + `text_hash`). |
| Digest normalisé (`normalized_digest`, `content_hash`) | Canonisation RFC 8785 (JCS) effectuée par `ValidateWorkflowDraft` puis publiée par `PublishWorkflowVersion` | `sha256:6023892fc2e316a13c44758dbc965fb51af40fa04543999222fad1028b003b35` | Empreinte d'exécution immuable relue sur `GetWorkflowValidation` puis `GetWorkflowVersion`. |
| Version locale (`version`, `workflow_version_id`) | `PublishWorkflowVersion` + `GetWorkflowVersion` dans `unleashd` (`F006`) | `version = 1` sur daemon vierge, `workflow_version_id` UUID local, `publication_project_id = mission.project_id` | Numéro séquentiel local attribué par le daemon (doit correspondre au champ `"version"` du document JSON ; ex. `1` sur un daemon vierge, `2` si la v1 existe déjà et que le document porte `"version": 2`). |

Pour démarrer un run après confirmation d'admission, `CreateRun` épingle le trio local exact `{ "kind": "workflow_version", "id": workflow_id, "version": local_version, "digest": normalized_digest }` (le couple `(revision AIFM, normalized_digest, workflow_version_id, local_version)` reste tracé dans `BootstrapOutcome`).

## 4. Protocole HTTP mTLS et séquence de bootstrap

1. **En-têtes et bornes HTTP** : `POST` uniquement, `Content-Type: application/json`, un seul `Content-Length` explicite de `1` à `4 096` octets, sans `Transfer-Encoding`, sans redirection, sans proxy. Réponse `/fetch` bornée à `2 MiB` avec vérification stricte de `X-AIFM-Manifest-SHA256` sur les octets bruts ; réponses `/acknowledge` et `/acknowledgement` bornées à `16 KiB` avec vérification stricte de `X-AIFM-Receipt-SHA256`. Décodage JSON rejetant toute clé dupliquée et tout champ inconnu ([schémas](../schemas/README.md)).
2. **Fetch (`/internal/v1/worker-missions/fetch`)** : réessaie de façon bornée uniquement sur `503` lorsque le corps structuré indique `code == "MISSION_UNAVAILABLE"` ou `retryable == true`, en respectant `Retry-After` dans la limite de `expires_at` ; échoue immédiatement sur `403 MISSION_NOT_ADMITTED`, `503` non réessayable ou toute divergence (`mission_id`, `attempt_id`, `installation_id`, `policy_digest`, `image_digest`, `expires_at <= now`, `sha256(decoded_bytes) != workflow.digest`) avant de toucher au daemon.
3. **Application et relecture daemon (`ClientKind::Cli`)** : obtient `authority_generation`, `daemon_epoch`, `daemon_instance_id` via `Hello`, vérifie `GetDaemonStatus` == `ready`, puis enchaîne avec `CommandId` déterministes (dérivés de `mission_id`, `attempt_id`, `admission_id`) :
   - `CreateProject` (si `GetProject` absent)
   - `CreateWorkflowDraft` -> `GetWorkflowDraft` (`text == decoded_utf8 && text_hash == workflow.digest`)
   - `ValidateWorkflowDraft` -> `GetWorkflowValidation` (`status == valid && draft_digest == workflow.digest`)
   - `PublishWorkflowVersion` -> `GetWorkflowVersion` (`workflow_id`, `version`, `visibility == "published"`, `content_hash == normalized_digest`, `validation_report_id`, `publication_project_id`)
4. **Acquittement et reprise sur perte de réponse** : dérive (et persiste en `0600` si `state_file_path` est configuré, relu avant envoi sous `O_NOFOLLOW` + `fstat` UID/`0600`/`<= 64 KiB` avant toute lecture mémoire) un `acknowledgement_id` déterministe avant d'appeler `POST /internal/v1/worker-missions/acknowledge` avec les 18 champs d'`AppliedWorkflowReport`. Si l'état déjà persisté indique `ack_dispatched && !ack_confirmed`, sonde `POST /internal/v1/worker-missions/acknowledgement` en premier ; de même en cas de perte de réponse après envoi de `/acknowledge`. Sur `503` de `/acknowledgement`, vérifie `expires_at` avant backoff et retente `/acknowledgement`. Si `/acknowledgement` répond `409 ACKNOWLEDGEMENT_CONFLICT` après une coupure avant persistance serveur, autorise un rejeu borné de `/acknowledge` avec le même `acknowledgement_id` déterministe (indépendamment de `max_503_retries`) tant que `expires_at` n'est pas atteint ; un `409` direct sur `/acknowledge` échoue immédiatement sans régénérer un nouvel `acknowledgement_id`. Vérifie `status == "WORKER_DECLARATION_RECORDED"`, `server_verified` et l'égalité complète de `worker_report`.
5. **Zéro démarrage métier implicite** : la commande s'achève avec `business_runs_started = 0` et `start_admission_required = true`. Aucun `CreateRun` ni `StartRun` n'est émis avant l'intégration explicite du parcours de confirmation au départ.

## 5. Éléments ouverts pour les tranches suivantes

Les points ouverts pour l'intégration tranche 2 côté Unleash et la qualification croisée sur infrastructure commune (intégration côté Unleash des routes déjà livrées dans `ovpt-aifm/infra/orchestration/{worker_http.py,review_report.py}` : `POST /internal/v1/worker-missions/claim-start`, `review-context`, `review-report` ; provenance `UNLEASH_GIT_REVISION` des binaires de release ; façade HTTPS gateway, profil gVisor `J05` `>= 1 GiB` et enrôlement Pod AI-Guard) sont consignés dans le dossier de remise `qualification/aifm/slice1-handoff.md`.
