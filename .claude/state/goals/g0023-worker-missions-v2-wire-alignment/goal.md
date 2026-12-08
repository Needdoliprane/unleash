# g0023-worker-missions-v2-wire-alignment — Alignement filaire canonique OpenAPI 3.1 `worker-missions.v2` (`ADR-25`, `ADR-26`, `AIFM-031`, `AIFM-033`)

- Statut : done
- Demandé : 2026-12-08T19:59:24+01:00 par l'utilisateur (Mandat d'évolution amont — Équipe Unleash, Socle d'exécution universel ADR 0011 : AIFM, Hector B2C/B2B et Local Pro) ; outil : Antigravity
- Terminé : 2026-12-08T21:20:48+01:00
- Branche : `goal/g0023-worker-missions-v2-wire-alignment` → intégrée sur `dev` ; base : `dev@a8bee1c7`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Alignement filaire 1:1 sur `ovpt-aifm/infra/orchestration/worker-missions-v2.openapi.yaml`** pour l'ensemble des **9 routes mTLS `worker-missions.v2`** (6 routes `ADR 0011` : `/llm-relay`, `/artifacts`, `/events`, `/checkpoint`, `/resume-context`, `/tool-proxy/execute` ; 3 routes `ADR 0012` / `AIFM-033` : `/shard-context`, `/item-commit`, `/batch-report`).
2. **En-têtes HTTP v2 et enveloppe d'erreur fermée** : émission systématique de `X-Correlation-Id` (UUID minuscule), `Idempotency-Key` (`^[!-~]{1,128}$`, hors corps JSON), `X-Request-Digest` (`sha256:<64hex>` sur JSON canonique UTF-8 RFC 8785) et `Content-Length` explicite ; vérification systématique de `X-AIFM-Receipt-SHA256`, `Cache-Control: no-store` et `X-Correlation-Id` ; décodage strict de `ErrorResponse` v2 (`code`, `message`, `correlation_id`, `retryable`) couvrant les 10 codes fermés (`SECRET_MATERIAL_FORBIDDEN`, `MISSION_REVOKED`, `APPROVAL_DENIED_OR_REVOKED`, `idempotency_conflict`, `POD1_NOT_TERMINATED`, `TOOL_PROXY_NONCE_ALREADY_CONSUMED`, `TOOL_PROXY_OUTCOME_UNKNOWN`, `STALE_ATTEMPT_FENCED`, `REPORT_DIGEST_CONFLICT`, `provider_unavailable_no_external_fallback`).
3. **Unification `/llm-relay` et suppression des divergences internes** : source unique de vérité `unleash-model-router::aifm_relay` réexportée par `unleash-aifm-bootstrap::wire_v2`, suppression de la duplication divergente entre `wire_v2.rs` et `v2.rs`, et conservation stricte de l'autonomie Apache-2.0 (`unleashd`, `unleash-client`, `unleash-tui`, `unleash-gui` sans dépendance runtime sur `unleash-aifm-bootstrap`, NATS ou PostgreSQL).
4. **Qualification complète** : tests unitaires/intégration Rust, validation croisée directe du binaire `unleash` compilé contre le vrai `ovpt-aifm/infra/orchestration/worker_missions_v2_schema.py` (en lecture seule), suite workspace Linux ARM64 complète (`fmt`, `clippy -D warnings`, `cargo test --workspace --all-features`, `cargo doc -D warnings`), `cargo deny check`, SBOM, dossier `.claude/` (`0 errors`) et binaires Linux ARM64 release (`unleash`, `unleashd`, `unleash-process-host`).

## Rattachement

Jalon : Socle d'exécution universel post-M7 (`ADR-24`, `ADR-25`, `ADR-26`) — Features : F001, F005, F012, F015, F017 — Invariants : INV-003, INV-018, INV-035, INV-046, INV-052, INV-054.

## Résultat

Objectif atteint et prouvé (`2026-12-08T21:20:48+01:00`) :

- **Unification `/llm-relay` (`unleash-model-router/src/aifm_relay.rs` + `unleash-aifm-bootstrap/src/wire_v2.rs`)** : contrat unique `aifm.worker.llm-relay.request.v2` / `aifm.worker.llm-relay.response.v2` (`capability`, `prompt`, `documents?`, `max_output_tokens?`, `provider_id?`, `allow_external`, `egress_class`, `accounting_status`, `receipt_id`, `Idempotency-Key` en en-tête HTTP) ; zéro duplication divergente.
- **Alignement 1:1 des 9 routes v2 (`crates/unleash-aifm-bootstrap/src/{wire,wire_v2,v2,client,config,journal,runner,pair,lib}.rs` + `crates/unleash-cli/src/worker_bootstrap.rs`)** :
  - Séparation canonique UTF-8 (`X-Request-Digest` RFC 8785) vs ASCII (`payload_sha256` / `report_sha256`).
  - `/artifacts` (`aifm.worker.artifact.submit.v2` / `aifm.worker.artifact.v2`, `4 MiB`, `201 Created` + `200 OK` idempotent, suppression de `/artifacts/read`).
  - `/events` (`aifm.worker.event.publish.v2` / `aifm.worker.event.v2`, `sequence`, `event_kind`, `progress_percent`, `counters <= 8`).
  - `/checkpoint` (`aifm.worker.checkpoint.save.v2` / `aifm.worker.checkpoint.v2`, `WAITING_HUMAN_APPROVAL` avec les 3 identifiants distincts + `PAUSED_RETRYABLE` omettant strictement les 6 champs d'approbation).
  - `/resume-context` (`aifm.worker.resume.request.v2` avec `pod_uid` + `checkpoint_digest` / `aifm.worker.resume.v2` avec `approval_resolution` `ApprovalResolutionV1_1` imbriqué, `approval_receipt_digest`, `tool_proxy_execution_nonce`, gestion `403 APPROVAL_DENIED_OR_REVOKED` / `403 MISSION_REVOKED` avec `0` appel Tool Proxy).
  - `/tool-proxy/execute` (`aifm.worker.tool-proxy.execute.request.v2` / `.response.v2`, `outcome: EXECUTED|UNKNOWN|NOT_EXECUTED`, `UNKNOWN` / `409 TOOL_PROXY_OUTCOME_UNKNOWN` jamais traités en succès ni réessayés).
  - `/shard-context`, `/item-commit` (`409 STALE_ATTEMPT_FENCED`) et `/batch-report` (`409 REPORT_DIGEST_CONFLICT`) tous dotés des 3 en-têtes v2 obligatoires.
- **Preuves exécutées** :
  - Banc Docker Linux ARM64 (`unleash-bench-m4b-20261125`) : `cargo fmt --all -- --check` PASS ; `cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings` PASS ; `cargo test --workspace --all-features --locked --offline` **2 345 passed / 0 failed / 103 ignored (315 suites)** ; `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --offline` PASS.
  - Binaires Linux ARM64 release compilés (`--release --locked --offline`) : `unleash` (`sha256:fce95bed5cf495ca395dc8570682a1781e64c3a9f75cfdd17fd2de226a0554a0`, 16M), `unleashd` (`sha256:1902aa0175413b3e8e1e56e8578320f2fe3aa7fe6551665f4eacbaa42b6a51b1`, 48M), `unleash-process-host` (`sha256:f3e90353e68b9a0466fbed57c1de89610400178a5c2496caa676fdb440f27d69`, 2.3M).
  - Revue indépendante & correctifs stateful C12 (`goal/g0023-review-fixes`) : séquence monotone `/events` par `mission_id` entre Pod 1 et Pod 2 (`last_event_sequence` dans `SuspendedCheckpointBlob` + appel `/resume-context` avant `RESUMED` + gestion `403 MISSION_REVOKED`), tolérance du `correlation_id` original mis en cache sur rejeu idempotent (`200 OK` `/artifacts`, `replayed: true` `/tool-proxy/execute`), classification `403 BUDGET_EXCEEDED` → `BudgetExceeded`, formatage flottant CPython exact dans `aifm_relay`, bornes UTF-8 `chars().count()`, rejet `nats_stream_seq == Some(0)`, `WorkerBatchReportRequest::validate()` avant envoi, et durcissement du test CLI `worker_v2_cli` sur macOS CI.
  - Validation croisée directe (lecture seule) contre le vrai `ovpt-aifm/infra/orchestration/worker_missions_v2_schema.py` : binaire `unleash` compilé validé sur `/events`, `/artifacts`, `/checkpoint`, `/resume-context`, `/tool-proxy/execute` (0 erreur, accents UTF-8 inclus) + validation des 4 autres routes (`/llm-relay` x4 capacités, `/shard-context`, `/item-commit`, `/batch-report`).
  - Host macOS : `cargo clippy -p unleash-model-router -p unleash-aifm-bootstrap -p unleash-cli --all-targets --all-features -- -D warnings` PASS ; `cargo test` sur les 3 crates PASS ; `cargo deny check` (`advisories ok, bans ok, licenses ok, sources ok`) ; `generate_sbom.py --check` PASS ; autonomie Apache-2.0 vérifiée (`0` dépendance runtime `unleash-aifm-bootstrap`/NATS/PostgreSQL dans les crates cœur).
