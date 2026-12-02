# Remise Tranche 1 (`g0010-aifm-worker-pull`) — Équipes AIFM & AI-Guard

Date : 2 décembre 2026  
Branche candidate : `task/g0010-aifm-worker-pull/slice1` (base `dev` `2cc63595453d02f26cd0a8c17d5e8a61de40f295`)  
Autorités Unleash : `.claude/architecture/adr/ADR-24-aifm-worker-pull.md`, `.claude/specs/aifm-worker-pull.md`, schémas fermés `.claude/schemas/aifm-worker-*.schema.json`

---

## 1. Comparaison de compatibilité : image AIFM `f4e8b716` (`c6ce57da`) vs `dev` courant (`2cc63595`)

### Références observées
- **Image de recette AIFM** : `aifm-recipe/unleash-worker:c6ce57da-a023-1202`, ID de configuration `sha256:f4e8b7162d65486a75ba404bcbe7f243e8d1028ee43b3e48ebbfd9b8470bdce9` (Linux ARM64), embarquant les exécutables `unleash` et `unleashd` au commit Unleash `c6ce57da13b8626c8ad310326b3fb9da221190a5`.
- **Comparaison Git (`git diff c6ce57da13b8626c8ad310326b3fb9da221190a5..2cc63595453d02f26cd0a8c17d5e8a61de40f295`)** sur les surfaces IPC/workflow utilisées par le bootstrap :
  - `crates/unleash-protocol/src/workflow_draft.rs` : **0 changement**
  - `crates/unleash-protocol/src/workflow_validation.rs` : **0 changement**
  - `crates/unleash-protocol/src/workflow_publication.rs` : **0 changement**
  - `crates/unleash-protocol/src/workflow_run.rs` : **0 changement**
  - `crates/unleash-protocol/src/envelopes.rs` : **0 changement**
  - `crates/unleash-daemon/src/ipc/workflows_auto/workflows.rs` : seuls `DraftWorkflowFromIntent` (compilateur d'intention) et l'ordonnancement de publication des événements ont évolué ; **0 changement cassant** sur `CreateWorkflowDraft`, `GetWorkflowDraft`, `ValidateWorkflowDraft`, `GetWorkflowValidation`, `PublishWorkflowVersion`, `GetWorkflowVersion`, `CreateRun` et `StartRun`.
  - `crates/unleash-store/src/workflow_publication/catalogue.rs` : ajout du contrôle `ensure_intent_questions_resolved` et du registre d'opérations locales qualifiées pour `DraftWorkflowFromIntent` ; les workflows manuels JSON `unleash.workflow.v1.1` (tels que la fixture `abc` sans questions ouvertes) conservent exactement le même comportement de validation et de publication.
- **Empreintes exactes vérifiées pour la fixture `abc` (681 octets de `ovpt-aifm/infra/orchestration/test_worker_http.py`)** :
  - Digest brut UTF-8 (`workflow.digest` / `text_hash` / `draft_digest`) :  
    `sha256:47b8b4ac6ba49097d669aaa4856c7ca886422b8797260c3da623cf1411b47e73`
  - Digest normalisé RFC 8785 / JCS (`normalized_digest` / `content_hash`) :  
    `sha256:6023892fc2e316a13c44758dbc965fb51af40fa04543999222fad1028b003b35`

### Correspondance révision AIFM ↔ identité locale sur daemon vierge
Sur un daemon vierge :
1. AIFM attribue la révision globale de publication (`revision = 7` pour `abc@7`).
2. `unleash worker bootstrap` crée le projet `mission.project_id`, enregistre le brouillon UTF-8 exact (`CreateWorkflowDraft` + relecture `GetWorkflowDraft`), le valide (`ValidateWorkflowDraft` + relecture `GetWorkflowValidation`) et le publie localement (`PublishWorkflowVersion` + relecture `GetWorkflowVersion`), ce qui attribue la **version locale `version = 1`** et un `workflow_version_id` local UUID, tout en liant `normalized_digest == content_hash`.
3. Les deux identités restent distinctes : `revision` désigne la révision AIFM dans `AppliedWorkflowReport`, tandis que `version` et `workflow_version_id` désignent la publication épinglée dans le daemon local du worker.

---

## 2. Livrable Tranche 1 côté Unleash et garantie d'autonomie

- **Nouvelle crate opt-in** : `crates/unleash-aifm-bootstrap` (`unleash worker bootstrap --aifm-config <chemin> [--json]`).
- **100 % autonome par défaut** : sans `--aifm-config`, `unleashd`, `unleash`, `unleash-tui` et `unleash-gui` n'émettent aucun appel réseau et n'exigent ni AIFM ni AI-Guard.
- **Séparation stricte confiance vs mission** : l'origine HTTPS autorisée (`allowed_bootstrap_origins`), la CA serveur épinglée sans racines système, le couple cert/clé mTLS, le bearer optionnel (`Zeroizing`), `expected_installation_id`, `expected_policy_digest`, `expected_image_digest`, `unleash_revision` et les chemins locaux (`rendezvous_dir`, `data_root`, `state_file_path`) sont lus exclusivement depuis la configuration locale d'installation.
- **Zéro exécution métier implicite** : la tranche 1 s'arrête après relecture dans `unleashd` et vérification du reçu `WORKER_DECLARATION_RECORDED` (`business_runs_started = 0`, `start_admission_required = true`).

---

## 3. Exigences et contrats ouverts pour l'intégration tranche 2 (AIFM & AI-Guard)

### A. Côté AIFM (`ovpt-aifm` déjà implémenté vs tranche 2 Unleash)
1. **Intégration Unleash du contrat métier post-acquittement déjà livré (`review-context` & `review-report`)** : le manifeste `aifm.worker-mission.v1` (`/fetch`) ne véhicule volontairement que `mission`, `workflow` et `admission_id`. Le mandat métier fermé et versionné (`task: {agent_role, objective, inputs, tools, limits}`, empreinte canonique `task_digest`, `dispatch_operation_id`, `ticket_ref`, `source_commit`) est **déjà livré** côté `ovpt-aifm` via `POST /internal/v1/worker-missions/review-context` (`aifm.worker-review-context.v1`), ainsi que l'envoi et la relecture de rapport (`POST /internal/v1/worker-missions/review-report` et `/review-report/read`) dans `ovpt-aifm/infra/orchestration/{worker_http.py,review_report.py}`. Son intégration côté client Unleash relève de la **tranche 2**.
2. **Intégration Unleash de la confirmation atomique au départ déjà livrée (`claim-start`)** : l'acquittement `/acknowledge` enregistre uniquement la déclaration du worker (`WORKER_DECLARATION_RECORDED`) et n'autorise pas le premier effet métier. La route atomique `POST /internal/v1/worker-missions/claim-start` (`aifm.worker-start-claim-request.v1` / `aifm.worker-start-claim.v1`, adossée à `c12_mission.start_claim` dans `ovpt-aifm/infra/orchestration/002_missions.sql`) est **déjà livrée et câblée** dans `ovpt-aifm/infra/orchestration/worker_http.py` ; son appel explicite avant `CreateRun`/`StartRun` automatique reste à intégrer côté Unleash en **tranche 2**.
3. **Provenance `unleash_revision` dans l'image de release** : les binaires `unleash` / `unleashd` construits pour l'image worker doivent fixer `UNLEASH_GIT_REVISION=<40 hex minuscules>` à la compilation (ou fournir `unleash_revision` exact dans la configuration d'installation fournie au Pod) afin que le rapport de 18 champs transmis à `/acknowledge` corresponde exactement aux digests ELF/OCI de l'image admise.
4. **Règle d'évolution sur le champ `version` du JSON workflow** : `unleashd` vérifie que `PublishWorkflowVersionPayload.expected_previous_version + 1 == workflow_json.version`. Pour un démarrage vierge (`local_version = 1`), le JSON publié par AIFM porte `"version": 1`. Si un même daemon persistant doit publier une seconde version locale du même `workflow_id`, le document doit porter le numéro local suivant (`"version": 2`), ou s'exécuter dans un daemon vierge dédié à la tentative.

### B. Pour l'équipe AI-Guard et l'infrastructure Pod
1. **Stockage privé inscriptible `>= 1 GiB` sur `--data-root` (profil gVisor `J05`)** : contrairement à la sonde de disponibilité `f4e8b716` (qui utilisait `/home/agent` tmpfs 64 MiB), les commandes mutantes de workflow et l'exécution de runs requièrent un montage local (`ext4`/`xfs`/`tmpfs`, jamais NFS/SMB/FUSE) inscriptible par UID non privilégié avec au moins `1 073 741 824` octets libres, vérifiés avant toute mutation par `unleash worker bootstrap`.
2. **Façade HTTPS privée du gateway & profil réseau allowlist C12** : l'egress du contexte de bootstrap du Pod doit autoriser uniquement l'origine HTTPS exacte déclarée dans `allowed_bootstrap_origins` (et sa résolution DNS/TLS), sans accès au cluster Kubernetes ni aux secrets admin (`automountServiceAccountToken: false`, projection dédiée du seul jeton d'audience `"aifm-c12"`). Côté AI-Guard (`ovpt-aifm/docs/agents/prompt-ai-guard-workers-aifm.md` §2-§3), la façade HTTPS privée du gateway (`/policy-revisions/{rev}`, `/policy-activations`, `/policy-observation`, `/mission-operations`, `/mission-operations/{id}`, `/missions/{id}/admission`, `/cancel`, `/remove`) reste à finaliser pour la qualification croisée.
3. **Vérification Pod UID & exécuteur Job/Pod Kubernetes** : côté `ovpt-aifm/infra/orchestration/installation_reader.py`, `_PodVerifier` et `MissionReader` implémentent déjà la vérification Kubernetes `TokenReview` + `/run/c12/pod-enrollment.json` (`aifm.c12-pod-enrollment.v1` liant `certificate_sha256` et `pod_uid`). Côté exécuteur/broker Pod AI-Guard, le provisionnement réel par Pod UID (certificat/clé mTLS dédiés en `0400`/`0600`/`0440`/`0640`, document d'enrôlement par Pod et invalidation immédiate d'un Pod remplacé sur `/fetch`, `/acknowledge` et `/acknowledgement`) reste à raccorder en environnement commun.
4. **Manifeste OCI multi-architecture qualifié** : la recette actuelle `f4e8b716` cible Linux ARM64 ; fournir le manifeste multi-architecture (ou un artefact AMD64 qualifié si les nœuds cibles sont x86_64) avant l'essai transverse.

---

## 4. Runbook de qualification conjointe séparée contre `/Volumes/personal_folder/ovpt-aifm`

> Ne pas exécuter en CI : ce runbook suppose un environnement de recette PostgreSQL 17.12 + serveur `infra.orchestration.worker_http` démarré par les propriétaires AIFM.

1. **Préparer les binaires Unleash qualifiés (Linux cible ARM64 ou AMD64)** avec `UNLEASH_GIT_REVISION` fixé au SHA exact du commit intégré :
   ```sh
   UNLEASH_GIT_REVISION="$(git rev-parse HEAD)" cargo build --release --locked --bin unleash --bin unleashd
   ```
2. **Démarrer PostgreSQL 17.12 et le service privé AIFM** (cf. `/Volumes/personal_folder/ovpt-aifm/infra/orchestration/README.md` et `worker-http.md`) avec le `MissionReader` d'installation (`server.crt`, `server.key`, `client-ca.crt`). Publier `abc@7`, créer la clôture C12 `run_fence`, puis assigner `(mission_id, attempt_id)` avec `expected_installation_id`, `expected_policy_digest` et `expected_image_digest` alignés.
3. **Démarrer `unleashd` isolé sur stockage local `>= 1 GiB` et rendez-vous `0700`** :
   ```sh
   mkdir -p /var/lib/unleash-worker/data && chmod 0700 /var/lib/unleash-worker/data
   mkdir -p /tmp/unleash-rdv && chmod 0700 /tmp/unleash-rdv
   unleashd --data-root /var/lib/unleash-worker/data --rendezvous-dir /tmp/unleash-rdv --foreground --ready-json
   ```
4. **Exécuter le bootstrap réel** avec un fichier `aifm-bootstrap.json` de confiance (`0600`, hors `.claude/`, avec clé privée et jeton porteur en `0400`/`0600`/`0440`/`0640`) :
   ```sh
   unleash --json worker bootstrap --aifm-config /run/unleash/aifm-bootstrap.json
   ```
5. **Vérifications attendues sur la sortie JSON et côté serveur AIFM** :
   - Sortie CLI : code de sortie `0`, `status == "bootstrapped"`, `aifm_revision == 7`, `pinned_workflow.local_version == 1`, `pinned_workflow.normalized_digest == "sha256:6023892fc2e316a13c44758dbc965fb51af40fa04543999222fad1028b003b35"`, `business_runs_started == 0`, `start_admission_required == true`, `acknowledgement.status == "WORKER_DECLARATION_RECORDED"`.
   - En base AIFM (`c12_mission.acknowledgement`) : une unique ligne immuable stockant `(mission_id, acknowledgement_id, receipt, receipt_digest)` où `receipt_digest` est le SHA-256 du JSON de reçu (`X-AIFM-Receipt-SHA256`), `server_verified.publication_digest` égale le SHA-256 des octets publiés et `server_verified.identity.instance_id` identifie le Pod admis ; publication ultérieure de `abc@8` sans effet sur la tentative `abc@7` ; refus `403` pour un autre Pod UID (`pod-two`).
   - Reprise de perte de réponse : après coupure réseau sur `/acknowledge`, relancer `unleash worker bootstrap --aifm-config ...` (avec `state_file_path` `0600`) ou observer l'appel `/acknowledgement` et vérifier l'identité du `acknowledgement_id` conservé.
