# Remise `ADR-25` / `worker-missions.v2` & `Hector Local Pro` (`Unleash` → `AIFM` / `AI-Guard` / `Hector`)

- **Dépôt** : `OVPT Unleash` (branche `dev`, code qualifié `4f7c4039992c37495230778643a777b0eb7f0322`)
- **Références** : [ADR-25](../../.claude/architecture/adr/ADR-25-universal-aifm-hector-execution.md) · [worker-missions-v2.md](../../.claude/specs/worker-missions-v2.md) · [ADR-24](../../.claude/architecture/adr/ADR-24-aifm-worker-pull.md) · [ADR-10](../../.claude/architecture/adr/ADR-10-ai-guard-boundary.md)
- **Date** : 6 décembre 2026

## 1. Livrables intégrés et vérifiés côté `Unleash`

### Lot 1 — Généralisation `worker-missions.v2` & mode « Worker Zero-Secret »
- **`crates/unleash-aifm-bootstrap`** :
  - `MissionKind` fermé (`workflow_run`, `automation_replay`, `code_diagnostic_j05`, `web_research`, `commit_review`) avec compatibilité stricte `aifm.worker-mission.v1` (`abc@7`) et `aifm.worker-mission.v2`.
  - Routes mTLS bornées avec relecture dynamique de `bearer_token_path` à chaque `POST`, canonisation ASCII JSON + SHA-256, et zéro secret en log/`Debug` :
    - `POST /internal/v1/worker-missions/llm-relay` (refusé avant réseau si `allow_external=false`),
    - `POST /internal/v1/worker-missions/artifacts` + `/artifacts/read` (dépôt idempotent SHA-256 au-delà de 32 KiB jusqu’à 16 MiB avec réconciliation sur perte de réponse),
    - `POST /internal/v1/worker-missions/events` (jalons bornés ≤ 8 KiB expurgés de tout secret ou document brut).
- **`crates/unleash-model-router/src/aifm_relay.rs`** :
  - Backend opt-in autonome `aifm_c14_relay` (trait `AifmRelayTokenProvider`, zéro dépendance vers `unleash-aifm-bootstrap`), refusant `ModelPolicy::Forbidden` et `DataLocality::LocalOnly`/`allow_external=false` avant tout appel réseau, classant toute coupure post-émission en `OutcomeUnknown`.
- **10 schémas JSON fermés (`additionalProperties: false`)** ajoutés dans `.claude/schemas/aifm-*.schema.json` et validés (`validate.py` `0 errors`).

### Lot 2 — `GuardPort v1.1 (approval_v1)` & reprise par Checkpoint inter-Pods
- **`crates/unleash-guard-adapter`** :
  - Maintien par défaut du comportement *fail-closed* `none_accepted` (`unleash.guard.v1`) hors négociation.
  - Support complet du contrat **`unleash.guard.v1.1`** aligné sur `ai-guard` (`origin/feat/unleash-guard-v1@ef876420`) : négociation via `GET /v1/capabilities` (`contract_versions`, `unleash.guard_mapping.approval_v1`, `supports_remote_approval`), en-tête `x-unleash-guard-contract: unleash.guard.v1.1`, requête structurée `GuardEvaluateRequestV1_1` (sans clés sujet dans `attributes`), vérification HMAC-SHA256 sous domaine `unleash.guard.evaluate_response.v1_1\0`, préservation verbatim de `evaluation_id` pour `previous_evaluation_id` inter-Pods, rejet *fail-closed* sur `409 APPROVAL_STATE_CONFLICT` et `SUBJECT_REVOKED`.
- **`crates/unleash-aifm-bootstrap` + `crates/unleash-cli`** :
  - Sur `require_approval`, persistance du checkpoint vérifié vers `POST /internal/v1/worker-missions/checkpoint` et sortie propre `waiting_human_approval` permettant à `AI-Guard` de détruire immédiatement le Pod 1 (`HREQ-28`).
  - Sous-commande opt-in **`unleash worker resume --aifm-config <chemin> [--tool-proxy-endpoint <url>] [--json]`** pour Pod 2 vierge : `bootstrap` + `/claim-start`, lecture/vérification `/resume-context` (SHA-256, `mission_id`, `action_intent_digest`, `previous_evaluation_id`), zéro effet sur `denied`/`revoked`, exécution unique via Tool Proxy `C15` (zéro token OAuth dans le worker) ou `OutcomeUnknown` (`CliExit::Unknown`, code `7`) sur perte de réponse.

### Lot 3 — Profil opt-in appairé `Hector Local Pro` (`allow_external=false`)
- **`unleash worker pair --hector-intent <ref> --endpoint <https-url> --state-dir <dir> [--ca-pem <path>] [--json]`** (`crates/unleash-aifm-bootstrap/src/pair.rs` + `crates/unleash-cli`) : consommation sortante uniquement (`POST /v1/account/personal-workers/pairings/claim`, zéro port d’écoute entrant), persistance `0600` (sans `.claude/`, `INV-046`), identité mTLS locale et profil `allow_external=false` / `model_policy=local_only`.
- **`crates/unleash-model-router/src/local_pro.rs`** : support local loopback `Ollama`, `llama.cpp` et `LM Studio` (`StrictLoopbackDnsResolver`, sans redirection, refus fermé `LocalOnlyViolation` / `CloudFallbackForbidden` / `LocalModelUnavailable`, zéro repli cloud).

## 2. Garantie d’autonomie open source et résultats vérifiés (`4f7c4039`)

- **Autonomie Apache-2.0 vérifiée** : `python3 -B qualification/probes/check_standalone_dependencies.py` → **`OK`** (`unleash-aifm-bootstrap` totalement absent des dépendances normales de `unleash-daemon`, `unleash-client`, `unleash-tui` et `unleash-gui`, même sous `--all-features`).
- **Suites `ADR-25` dédiées** :
  - `crates/unleash-model-router/tests/t_adr25_aifm_relay.rs` : `3/3` passés (mTLS loopback, rotation bearer dynamique, `Forbidden`/`LocalOnly`, `OutcomeUnknown`).
  - `crates/unleash-model-router/tests/t_adr25_local_pro.rs` : `3/3` passés (loopback `Ollama`/`llama.cpp`/`LM Studio`, rejet non-loopback, zéro repli cloud).
  - `crates/unleash-guard-adapter/tests/t_adr25_guard_v1_1.rs` : `3/3` passés (`none_accepted` par défaut, négociation `v1.1`/`approval_v1` inter-Pods, `409`, `SUBJECT_REVOKED`, HMAC `v1_1`).
  - `crates/unleash-aifm-bootstrap/tests/worker_missions_v2.rs` : `6/6` passés (5 `MissionKind` + `v1`, `/llm-relay`, `/artifacts` >32 KiB + reprise idempotente, `/events`, cycle Pod 1 checkpoint → Pod 2 `resume` + `UNKNOWN` + révocation, `Hector Local Pro` pairing `0600`).
  - `crates/unleash-cli/tests/worker_v2_cli.rs` : `1/1` passé (binaire CLI `unleash worker pair/run/resume` E2E).
- **Non-régression globale** : Docker Linux (`2 254` workspace + `54` fixtures, `fmt`/`clippy`/`rustdoc -D warnings`, `TS_RS_DRIFT=0`), macOS Apple Silicon (`2 279` workspace + `58` fixtures, `cargo-deny` OK), Live Cloud (`5/5` `claude-haiku-5-5` & `gpt-6-luna`), GUI Renderer (`487/487` tests).

## 3. État transparent des prérequis partenaires pour le banc croisé sans mocks (`AIFM-031` / `AIFM-032`)

Les tests ci-dessus qualifient intégralement la face `Unleash` contre des harnais mTLS/HTTP fidèles au contrat wire. L’exécution du **banc croisé réel sans mocks** (`EXT-GUARD`) reste en attente des fusions partenaires suivantes (vérifiées en lecture seule le 6 décembre 2026) :
1. **`ai-guard`** (`main@c4c4d2a7`) : fusionner `origin/feat/unleash-guard-v1@ef876420` (qui porte `/v1/*` `GuardPort v1.1`, `approval_v1`, `/api/v1/egress/*`, toolchain `1.99.1`) et implémenter le hook cycle de vie Pod `SUSPENDED_FOR_APPROVAL` → reprise Pod 2 (`prompt-ai-guard-execution-v2.md`).
2. **`ovpt-aifm`** (`integration/private-preview@0a2d7c5c`) : implémenter côté serveur les 5 routes `worker-missions.v2` (`/llm-relay`, `/artifacts`, `/events`, `/checkpoint`, `/resume-context`), `mission_kind` et la corrélation d’approbation `C15` (actuellement seules les routes Tranches 1 & 2 `abc@7` existent dans `infra/orchestration/worker_http.py`).
3. **`ovpt-hector`** (`integration/first-mission@b7c015d1`) : fusionner `ticket/HCT-098-personal-worker-pairing@1811fa82` et exposer la tranche 2 de consommation `pairing_ref` (`POST /v1/account/personal-workers/pairings/claim`).
