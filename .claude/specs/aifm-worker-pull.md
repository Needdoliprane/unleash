# Worker opt-in AIFM C12 — Spécification Tranche 1 & Tranche 2 (`ADR-24`)

Référence : [ADR-24](../architecture/adr/ADR-24-aifm-worker-pull.md) · Alignement contrat : `ovpt-aifm@a89cd6e1` (`infra/orchestration/{worker_http.py,missions.py,review_report.py,review_worker.py,unleash_bootstrap.py}`).  
Statut : Tranches 1 et 2 implémentées côté Unleash (`crates/unleash-aifm-bootstrap` + `unleash worker {bootstrap,claim-start,run}`), qualification croisée sur infrastructure commune AIFM/AI-Guard ouverte.  
Extension universelle (6 décembre 2026) : voir [ADR-25](../architecture/adr/ADR-25-universal-aifm-hector-execution.md) et [worker-missions-v2.md](worker-missions-v2.md) (généralisation `mission_kind`, relais LLM `C14` Zero-Secret, `GuardPort v1.1 / approval_v1` avec checkpoint/reprise et profil opt-in `Hector Local Pro`).

## 1. Garantie d'autonomie par défaut

OVPT Unleash demeure 100 % autonome par défaut (`F001`, `F005`, `F015`) :

- `unleashd`, `unleash-client`, `unleash-tui` et `unleash-gui` n'ont aucune dépendance vers `unleash-aifm-bootstrap` ni vers AIFM ou AI-Guard, et n'initient aucun appel réseau sortant par défaut.
- Le chemin AIFM n'est exécuté que sur invocation explicite des sous-commandes opt-in `unleash worker bootstrap`, `unleash worker claim-start` ou `unleash worker run` avec `--aifm-config <chemin>`.
- `unleash worker bootstrap --aifm-config <chemin>` conserve intégralement le contrat Tranche 1 : il s'arrête avec `business_runs_started = 0` et `start_admission_required = true`.

## 2. Séparation confiance / mission & relecture dynamique du jeton porteur

| Catégorie | Source autorisée | Champs / contrôles | Règle d'isolation |
| --- | --- | --- | --- |
| Confiance & réseau d'installation | Fichier JSON local (`--aifm-config`) | `base_url`, `allowed_bootstrap_origins`, `server_ca_pem_path`, `client_cert_pem_path`, `client_key_pem_path`, `bearer_token_path`, `expected_installation_id`, `expected_policy_digest`, `expected_image_digest`, `unleash_revision` | Jamais surchargé par les réponses AIFM ; `base_url` obligatoirement `https://hote[:port]` nu, sans `userinfo`, query ni fragment, présent dans `allowed_bootstrap_origins` ; `tls_certs_only` sans racines système ; `fstat` avant lecture sur clé privée et jeton Bearer (`0400`/`0600`/`0440`/`0640`, fichier régulier, `nlink == 1`, propriétaire UID courant ou `0`, zéro contrôle ASCII ni espace) chargés en `Zeroizing` ; aucune écriture/lecture sous `.claude/` (`INV-046`), aucun secret journalisé ou exposé dans `Debug` (`INV-052`). |
| Relecture dynamique du jeton porteur | `bearer_token_path` | Relecture à chaque requête `POST` HTTPS (sans mise en cache en mémoire) | Confinement du chemin projeté Kubernetes (`..data` autorisé à l'intérieur du répertoire racine `bearer_token_path.parent()` sans évasion ni lien matériel) : sous Linux `rustix::fs::openat2` (`ResolveFlags::BENEATH \| NO_XDEV \| NO_MAGICLINKS`) sans `unsafe` ; sur Unix hors Linux, résolution canonique du parent/cible + contrôle `(st_dev, st_ino)` entre ouverture et vérification `fstat`. Rotation transparente entre `/fetch`, `/acknowledge`, `/claim-start`, `/review-context` et `/review-report`. |
| Coordonnées de mission | Fichier JSON local (`--aifm-config`) | `mission_id`, `attempt_id` | UUID canoniques minuscules comparés bit-à-bit aux coordonnées retournées par AIFM. |
| Coordonnées daemon & journaux locaux | Fichier JSON local (`--aifm-config`) + `--review-journal` | `rendezvous_dir`, `data_root`, `state_file_path` (`0600`), `<state>.review.json` (`0600`), `min_free_bytes` (défaut `1 GiB`) | `data_root` qualifié sur volume local, testé inscriptible et vérifié via `statvfs` (`>= min_free_bytes`) avant toute mutation IPC ; journaux verrouillés via fichier `<path>.lock` (`O_NOFOLLOW`, `0600`, `flock(LOCK_EX \| LOCK_NB)`), écrits atomiquement en `0600` et relus sous `O_NOFOLLOW` + `fstat` (`nlink == 1`, UID courant, `0600`, `<= 256 KiB`). |

## 3. Correspondance révision AIFM ↔ identité locale `unleashd`

| Notion | Source | Exemple `abc@7` | Rôle |
| --- | --- | --- | --- |
| Révision AIFM (`revision`) | Catalogue C12 AIFM (`manifest.mission.revision` / `manifest.workflow.revision`) | `7` | Révision immuable attribuée dans AIFM. La publication ultérieure d'une révision `8` dans AIFM laisse l'attribution de la tentative figée sur `7`. |
| Identifiant logique (`workflow_id`) | `manifest.workflow.name` == champ `workflow_id` du document décodé | `"abc"` | Nom logique dans AIFM et dans le catalogue local du daemon (`[a-z0-9][a-z0-9._-]{0,127}` ; `published_by` et `instance_id` bornés à `1..=256` caractères Unicode). |
| Octets bruts & digest brut (`digest`, `draft_digest`) | Base64 standard de `manifest.workflow.content_base64` (`1..=1 MiB`) | `sha256:47b8b4ac6ba49097d669aaa4856c7ca886422b8797260c3da623cf1411b47e73` | Octets UTF-8 bruts créés via `CreateWorkflowDraft` et relus exacts via `GetWorkflowDraft` (`text` + `text_hash`). |
| Digest normalisé (`normalized_digest`, `content_hash`) | Canonisation RFC 8785 (JCS) effectuée par `ValidateWorkflowDraft` puis publiée par `PublishWorkflowVersion` | `sha256:6023892fc2e316a13c44758dbc965fb51af40fa04543999222fad1028b003b35` | Empreinte d'exécution immuable relue sur `GetWorkflowValidation` puis `GetWorkflowVersion`. |
| Version locale (`version`, `workflow_version_id`) | `PublishWorkflowVersion` + `GetWorkflowVersion` dans `unleashd` (`F006`) | `version = 1` sur daemon vierge, `workflow_version_id` UUID local, `publication_project_id = mission.project_id` | Numéro séquentiel local attribué par le daemon (`expected_previous_version + 1 == workflow_json.version`). |

Pour démarrer un run après `claim-start` (`emit_once`), `CreateRun` épingle le trio local exact `{ "kind": "workflow_version", "id": workflow_id, "version": local_version, "digest": normalized_digest }`, même si `abc@8` (`version = 2`) a été publié entre-temps dans AIFM ou sur le même daemon.

## 4. Protocole HTTP mTLS, bornes & canonicalisation commune

1. **En-têtes et bornes HTTP** : `POST` uniquement sans query string, `Content-Type: application/json`, un seul `Content-Length` explicite sans `Transfer-Encoding`, sans redirection ni proxy :
   - Requêtes `/fetch`, `/acknowledge`, `/acknowledgement`, `/claim-start`, `/review-context`, `/review-report/read` : corps `1..=4 096` octets.
   - Requête `/review-report` : corps `1..=65 536` octets ; représentation JSON ASCII canonique de `report_markdown` (guillemets compris) bornée à `<= 32 768` octets.
   - Réponse `/fetch` : `<= 2 MiB`, `X-AIFM-Manifest-SHA256` ; réponses `/acknowledge` et `/acknowledgement` : `<= 16 KiB`, `X-AIFM-Receipt-SHA256` ; réponse `/claim-start` : `<= 16 KiB`, `X-AIFM-Receipt-SHA256` ; réponses `/review-context`, `/review-report`, `/review-report/read` : `<= 65 536` octets, `X-AIFM-Receipt-SHA256`.
   - Décodage strict rejetant toute clé dupliquée et tout champ inconnu ([schémas](../schemas/README.md)).
2. **Canonicalisation JSON ASCII commune (`task_digest` & bornes)** : identique bit-à-bit à `json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True, allow_nan=False).encode("ascii")` (échappement ASCII strict des caractères `>= 0x7F`, tri lexicographique des clés, rejet de tout float non fini). `task` est borné à `<= 16 384` octets canoniques et vérifié contre `task_digest == sha256(canonical_ascii_json(task))`.
3. **Codes d'erreur HTTP/JSON** (`aifm.worker-mission-error.v1`) :
   - `400 INVALID_REQUEST`, `403 MISSION_NOT_ADMITTED`, `404 NOT_FOUND`, `405 METHOD_NOT_ALLOWED`, `413 BODY_TOO_LARGE`, `415 UNSUPPORTED_MEDIA_TYPE`, `503 MISSION_UNAVAILABLE` (`retryable: true`, `Retry-After: 1`).
   - `409 ACKNOWLEDGEMENT_CONFLICT`, `409 START_CLAIM_CONFLICT`, `409 REVIEW_REPORT_NOT_RECORDED`, `409 REVIEW_REPORT_CONFLICT`.

## 5. Séquence Tranche 1 (`bootstrap`) et Tranche 2 (`claim-start` & `run`)

1. **Bootstrap & acquittement durable (Tranche 1)** :
   - Prévol disque + `Hello` (`ClientKind::Cli`) + `GetDaemonStatus == ready`.
   - Sonde prioritaire `POST /acknowledgement` si l'état `0600` est en `ack_dispatched && !ack_confirmed` ; sinon `POST /fetch` (backoff `503` borné par `expires_at`), contrôle des digests et application idempotente sur `unleashd` (`CreateProject`, `CreateWorkflowDraft`/`GetWorkflowDraft`, `ValidateWorkflowDraft`/`GetWorkflowValidation`, `PublishWorkflowVersion`/`GetWorkflowVersion`).
   - Émission `POST /acknowledge` avec `acknowledgement_id` déterministe persisté avant envoi (`ack_dispatched` → `ack_confirmed`), réconciliation sur `/acknowledgement` et rejeu borné uniquement après `409` sur `/acknowledgement` pré-commit. `business_runs_started = 0`.
2. **Confirmation atomique au départ (`claim-start`) & journal at-most-once** :
   - Verrouillage exclusif `flock` de `state_file_path` (`0600`, obligatoire en Tranche 2). Refus immédiat par `BootstrapError::UncertainStartState` (exit CLI `7`) si le journal est déjà en `claiming`, `starting` ou `finished`.
   - Relecture fraîche obligatoire `GetDaemonStatus` + `GetWorkflowValidation` + `GetWorkflowVersion` et égalité stricte avec l'`AppliedWorkflowReport` acquitté + contrôle `clock_now_secs() < expires_at` avant toute écriture de réclamation.
   - Passage atomique à `stage = claiming` avec `claim_id` déterministe, puis un unique appel `POST /internal/v1/worker-missions/claim-start` (aucun rejeu automatique sur erreur ou `503`).
   - Seul `disposition == "emit_once"` après contrôle d'égalité des quatre IDs et second contrôle `clock_now_secs() < expires_at` autorise `stage = starting`, `AssignMission`, `CreateRun` épinglé et `StartRun`, suivi de `stage = finished`. Tout `already_consumed`, coupure réseau ou expiration post-`emit_once` échoue en `UncertainStartState` avec `0` second départ.
3. **Contexte, exécution de revue et réconciliation durable (`review-context`, `review-report`, `/read`)** :
   - Après `stage == finished`, vérifie `clock_now_secs() > 0` puis appelle `POST /review-context`, vérifie les 17 faits attendus de bootstrap/claim-start (et `dispatch_operation_id` s'il est configuré) ainsi que `ticket_ref` (`[!-~]{1,128}`), `source_commit` (`[0-9a-f]{40}`) et `task_digest`.
   - Enregistre le journal privé `<state>.review.json` (`0600`, verrou `flock`) au stade `reviewing` avant d'appeler au plus une fois le callback métier de revue ; refuse la revue si le journal existe déjà ou si le `source_commit` retourné diffère de `context.source_commit`.
   - Sauvegarde la requête canonique complète (`report_id` déterministe, `stage = ready`), passe à `stage = submitting`, puis émet `POST /review-report`. Sur perte de réponse, indisponibilité ou timeout, réconcilie par `POST /review-report/read` sans jamais relancer le callback ni `claim-start`. Sur interruption persistée en `submitting`, `unleash worker run --resume-review` (ou `resume_worker_review_with_options`) sonde `/review-report/read` et, uniquement sur `409 REVIEW_REPORT_NOT_RECORDED`, réémet la même requête conservée. Une interruption en `reviewing` reste en `UncertainStartState` sans répétition implicite.
