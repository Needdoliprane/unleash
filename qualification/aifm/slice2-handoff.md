# Remise Tranche 2 (`g0010-aifm-worker-pull`) — Équipes AIFM & AI-Guard

Date : 3 décembre 2026  
Branche candidate : `task/g0010-aifm-worker-pull/slice2` (base Tranche 1 `04e09bd1`)  
Alignement contrat AIFM : `ovpt-aifm@a89cd6e13095f1c0ef56651cddb4124138d44164` (`infra/orchestration/{worker_http.py,missions.py,002_missions.sql,review_report.py,review_worker.py,unleash_bootstrap.py}`)  
Autorités Unleash : `.claude/architecture/adr/ADR-24-aifm-worker-pull.md`, `.claude/specs/aifm-worker-pull.md`, 13 schémas fermés `.claude/schemas/aifm-worker-*.v1.schema.json`

---

## 1. Livrables Tranche 2 & Zéro-Drift

1. **Autonomie par défaut inchangée (100 % opt-in)** :
   - `unleash-aifm-bootstrap` n'apparaît dans `[dependencies]` d'aucune crate cœur (`unleashd`, `unleash-client`, `unleash-tui`, `unleash-gui`). Sans `--aifm-config`, Unleash n'émet aucun appel réseau et n'exige ni AIFM ni AI-Guard.
   - `unleash worker bootstrap --aifm-config <chemin> [--json]` conserve à 100 % son contrat Tranche 1 (`business_runs_started = 0`, `start_admission_required = true`).
2. **Correctifs Tranche 1 zéro-drift & CI** :
   - `wire.rs` : `published_by` et `instance_id` contrôlés sur `chars().count() <= 256` (et non les octets UTF-8 bruts), aligné sur `missions.py:217,271`, `002_missions.sql:11` et `maxLength: 256` des schémas JSON.
   - `t_g0010_10` partie C (`t_g0010_aifm_worker_pull.rs`) : démarrage de `daemon_c` préalable à la capture de `now` et `clock_override` sur `MockAifmServer`, supprimant la course d'horloge macOS CI #17 sur `expires_at = now + 1` avant `/acknowledgement` `503`.
3. **Relecture dynamique du jeton porteur à chaque requête `POST` (`config.rs`, `client.rs`)** :
   - Suppression de la mise en cache du jeton Bearer en mémoire dans `AifmHttpClient` pour les configurations par fichier : `bearer_token_path` est relu à chaque `POST` HTTPS avec confinement du répertoire projeté (`rustix::fs::openat2` avec `ResolveFlags::BENEATH | NO_XDEV | NO_MAGICLINKS` sous Linux sans `unsafe` ; contrôle parent/cible canonique + `(st_dev, st_ino)` sous Unix hors Linux), vérification `fstat` (`0400`/`0600`/`0440`/`0640`, fichier régulier, `nlink == 1`, UID propriétaire ou `0`, zéro caractère de contrôle ni espace) en `Zeroizing<String>`.
4. **`claim-start` atomique & journal `0600` at-most-once (`journal.rs`, `runner.rs`, `unleash worker claim-start`)** :
   - Support fermé `aifm.worker-start-claim-request.v1` / `aifm.worker-start-claim.v1` (`X-AIFM-Receipt-SHA256`, `409 START_CLAIM_CONFLICT`).
   - Verrouillage exclusif non bloquant `flock(LOCK_EX | LOCK_NB)` (`O_NOFOLLOW`, UID courant, `nlink == 1`, `0600`) sur `state_file_path` ; machine à états stricte `ack_dispatched -> ack_confirmed -> claiming -> starting -> finished`.
   - Relecture fraîche obligatoire (`GetDaemonStatus`, `GetWorkflowValidation`, `GetWorkflowVersion`) égale à `AppliedWorkflowReport` + contrôle `now < expires_at` avant `/claim-start`, puis contrôle final `now < expires_at` après `emit_once` avant l'unique `AssignMission` + `CreateRun` épinglé (`abc@7` même après publication de `abc@8`) + `StartRun`.
   - Tout état `claiming`/`starting`/`finished`, tout `already_consumed` ou toute perte réseau/expiration après engagement retourne `BootstrapError::UncertainStartState` (code de sortie CLI `7 Unknown`), avec `0` second départ métier.
5. **Contexte approuvé & réconciliation durable de revue (`review-context`, `review-report`, `/read`, `unleash worker run`)** :
   - Types fermés exacts alignés sur `worker_http.py`, `review_report.py` et `review_worker.py` (`aifm.worker-review-context-request.v1`, `aifm.worker-review-context.v1`, `aifm.worker-review-report-request.v1`, `aifm.worker-review-report-read.v1`, `aifm.worker-review-report.v1`, erreurs `REVIEW_REPORT_NOT_RECORDED` et `REVIEW_REPORT_CONFLICT`).
   - Canonicalisation JSON ASCII commune bit-à-bit identique à Python (`sort_keys=True, separators=(",", ":"), ensure_ascii=True, allow_nan=False`), validant `task <= 16 384`, `task_digest`, `report_markdown <= 32 768` et corps `/review-report <= 65 536`.
   - Journal privé verrouillé `<state>.review.json` (`0600`, `reviewing -> ready -> submitting -> finished`) ; `unleash worker run --aifm-config <cfg> --review-report-file <md> [--examined-commit <sha40>]` et `--resume-review` réconcilient `/review-report/read` (et ne réémettent `/review-report` que sur `409 REVIEW_REPORT_NOT_RECORDED`), sans jamais répéter le run local ni la revue.

---

## 2. Points ouverts pour la qualification croisée sur infrastructure commune (AIFM & AI-Guard)

Les briques logicielles Unleash (Tranches 1 & 2) et AIFM (`ovpt-aifm@a89cd6e1`) sont alignées contractuellement ; restent à exécuter sur l'infrastructure commune déployée :
1. **Façade HTTPS privée du gateway AI-Guard & réseau allowlist C12** (admission Pod, politiques `J05`, `/run/c12/pod-enrollment.json`, `TokenReview` réel sur `bearer_token_path` projeté audience `aifm-c12` et stockage local `>= 1 GiB`).
2. **Campagne croisée de bout en bout** contre `ovpt-aifm/infra/orchestration/worker_http.py` + PostgreSQL 17.12 et les binaires Linux qualifiés (`UNLEASH_GIT_REVISION` fixé au commit d'intégration) exerçant en conditions réelles : `bootstrap` -> `claim-start` -> `CreateRun`/`StartRun` (`abc@7`) -> `review-context` -> `review-report` -> `/review-report/read` + rotation de jeton Kubernetes projeté et révocation `pod-two`.
3. **Note Tranche 2 CLI `worker run`** : `unleash worker run --review-report-file <chemin>` dépose un rapport Markdown produit en amont par le runner / workflow de revue ; si un exécuteur agent intégré côté worker doit invoker dynamiquement la revue entre `claim-start` et `review-report`, il utilise l'API Rust `run_worker_pipeline` / `run_worker_review_after_claim_with_options` avec son callback métier `review_fn(&WorkerReviewContext) -> ReviewReportInput`.
