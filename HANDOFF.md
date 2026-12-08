# HANDOFF — `/Volumes/personal_folder/Unleash`

Document vivant maintenu en continu à chaque étape selon la règle globale permanente [`.claude/rules/handoff-traceability.md`](.claude/rules/handoff-traceability.md) (et reflété dans [`.claude/state/current-state.md`](.claude/state/current-state.md)).

## 1. Identité d'exécution

- **Date / heure (dernière mise à jour)** : `2026-12-08T22:42:00+01:00`
- **Projet** : `OVPT Unleash` (`/Volumes/personal_folder/Unleash`)
- **Branche active** : `dev` (après intégration `--no-ff` de `goal/g0023-review-fixes` sur `g0023-worker-missions-v2-wire-alignment`, worktree retiré)
- **SHA Git de départ** : `d9a0b8b8` (`dev@d9a0b8b8`, post-intégration initiale `g0023`)
- **SHA Git courant** : intégration complète des correctifs de revue `g0023-review-fixes` sur `dev` (sémantique stateful C12 v2, rejeu idempotent, `403 BUDGET_EXCEEDED`, flottants CPython, bornes UTF-8/OpenAPI, fiabilité CI macOS)
- **État `git status`** : propre (0 fichier non suivi ou modifié hors `.gitignore`)

## 2. Journal chronologique des actions

1. **`2026-12-08T19:59:24+01:00` — Cadrage mandat `g0023-worker-missions-v2-wire-alignment`** :
   - Lecture en lecture seule de la vérité terrain `ovpt-aifm` : `infra/orchestration/worker-missions-v2.openapi.yaml`, `worker_http.py`, `worker_missions_v2.py`, `worker_missions_v2_schema.py`, `worker_missions_v2_service.py`, `test_aifm031_triple_stack_live.py`.
   - Création du worktree isolé `.claude/worktrees/g0023-worker-missions-v2-wire-alignment` sur la branche `goal/g0023-worker-missions-v2-wire-alignment` depuis `dev@a8bee1c7`.
2. **`2026-12-08T20:15:00+01:00` — Unification `/llm-relay` (`unleash-model-router::aifm_relay`)** :
   - Réécriture de `crates/unleash-model-router/src/aifm_relay.rs` en source unique de vérité `aifm.worker.llm-relay.request.v2` / `aifm.worker.llm-relay.response.v2` (`capability: generate|embed|rerank|judge_jev`, `prompt <= 32768`, `documents?`, `max_output_tokens?` 1..=8192, `provider_id?`, `allow_external`, `egress_class`, `accounting_status: OBSERVED|UNKNOWN`, `receipt_id`, `Idempotency-Key` en en-tête HTTP, `X-Correlation-Id`, `X-Request-Digest` RFC 8785 UTF-8, vérification `Cache-Control: no-store`, `X-Correlation-Id`, `X-AIFM-Receipt-SHA256`, `ErrorResponse` v2).
   - Suppression de la duplication divergente dans `crates/unleash-aifm-bootstrap/src/wire_v2.rs` (réexportation directe via dépendance unidirectionnelle `unleash-aifm-bootstrap` → `unleash-model-router`).
3. **`2026-12-08T20:32:00+01:00` — Alignement filaire 1:1 des 9 routes v2 & CLI** :
   - `crates/unleash-aifm-bootstrap/src/wire.rs` : ajout de `canonical_utf8_json_bytes` (`ensure_ascii=False`, identique à `worker_missions_v2_schema.py::canonical_json_bytes` pour `X-Request-Digest`) tout en conservant `canonical_ascii_json_bytes` (`ensure_ascii=True`) pour les routes v1 et `payload_sha256` / `report_sha256`.
   - `crates/unleash-aifm-bootstrap/src/{wire_v2,v2,client,config,journal,runner,pair,lib}.rs` : alignement 1:1 de `/artifacts` (`4 MiB`, `201`/`200` idempotent, suppression `/artifacts/read`), `/events` (`sequence`, `event_kind`, `progress_percent`, `counters <= 8`), `/checkpoint` (`WAITING_HUMAN_APPROVAL` à 3 identifiants distincts + `PAUSED_RETRYABLE` omettant les 6 champs d'approbation), `/resume-context` (`pod_uid`, `checkpoint_digest`, `ApprovalResolutionV1_1` imbriqué, `approval_receipt_digest`, `tool_proxy_execution_nonce`, gestion `403 APPROVAL_DENIED_OR_REVOKED` / `403 MISSION_REVOKED`), `/tool-proxy/execute` (`outcome: EXECUTED|UNKNOWN|NOT_EXECUTED`, `UNKNOWN` / `409 TOOL_PROXY_OUTCOME_UNKNOWN` basculés en `UncertainStartState`), et des 3 routes `ADR 0012` (`/shard-context`, `/item-commit` + `409 STALE_ATTEMPT_FENCED`, `/batch-report` + `409 REPORT_DIGEST_CONFLICT`) toutes munies des 3 en-têtes v2 obligatoires.
   - `crates/unleash-cli/src/worker_bootstrap.rs` : ajout des options `--artifact-kind`, `--artifact-filename`, `--pod-uid`, `--checkpoint-digest`, `--connector-id` et alignement de `CliStepActionDescriptor::RequireApproval`.
   - Suppression de la duplication divergente dans `v2.rs` et alignement des tests `t_adr25_aifm_relay.rs`, `t_adr25_local_pro.rs`, `adr28_selfhosted_tls_mtls_and_sovereignty.rs`, `worker_missions_v2.rs`, `worker_missions_v2_batch.rs`, `worker_v2_cli.rs`.
4. **`2026-12-08T20:47:36+01:00` — Qualification croisée réelle contre `ovpt-aifm/infra/orchestration/worker_missions_v2_schema.py`** :
   - Exécution du binaire `unleash` compilé face à un serveur mTLS adossé directement aux validateurs réels de `ovpt-aifm` (`assert_headers_zero_secret`, `validate_request_headers`, `validate_publish_event_request`, `validate_submit_artifact_request`, `validate_save_checkpoint_request`, `validate_resume_context_request`, `validate_tool_proxy_execute_request`, `validate_response_contract`) : **PASS (0 erreur)** incluant accents UTF-8 (`café`, `éàü`) dans `X-Request-Digest`.
   - Validation directe des 4 routes restantes (`/llm-relay` x4 capacités, `/shard-context`, `/item-commit`, `/batch-report`) contre les validateurs réels de `worker_missions_v2_schema.py` : **PASS (0 erreur)**.
5. **`2026-12-08T21:20:48+01:00` — Vérification multi-plateformes complète, binaires Linux ARM64 & clôture initiale `g0023`** :
   - Banc Docker Linux ARM64 (`unleash-bench-m4b-20261125`) : `fmt`, `clippy --workspace --all-targets --all-features -D warnings`, **2 343 passed / 0 failed / 103 ignored (315 suites)**, `cargo doc -D warnings`, et compilation release des 3 binaires Linux ARM64 (`unleash`, `unleashd`, `unleash-process-host`).
   - Dossier `.claude/` mis à jour (`.claude/specs/worker-missions-v2.md`, `.claude/architecture/rust-workspace.md`, `.claude/state/goals/g0023-worker-missions-v2-wire-alignment/goal.md`) et validé (`0 errors`), SBOM régénéré et vérifié, `cargo deny check` OK, autonomie Apache-2.0 vérifiée.
6. **`2026-12-08T22:42:00+01:00` — Revue critique indépendante & correctifs stateful C12 (`goal/g0023-review-fixes`)** :
   - **Correctif critique #1 (Pod 2 `/events` + `403 MISSION_REVOKED`)** : `runner.rs` / `wire_v2.rs` / `journal.rs` — persistance de `last_event_sequence` dans `SuspendedCheckpointBlob` et `PersistedCheckpointState` ; appel `/resume-context` exécuté **avant** l'émission de `RESUMED` avec séquences strictement monotones par `mission_id` (`seq = base + 1`, `base + 2`), éliminant `409 EVENT_SEQUENCE_CONFLICT` contre le vrai C12 et préservant la journalisation propre `DeniedOrRevoked` sur `403 MISSION_REVOKED`.
   - **Correctif critique #2 (Rejeu idempotent C12 `correlation_id`)** : `client.rs` / `runner.rs` — réutilisation du `correlation_id` dans les boucles de retry (`deposit_artifact_with_recovery`, `save_checkpoint_with_retry`, `fetch_resume_context_with_retry`) et acceptation du `correlation_id` original mis en cache dans le corps JSON sur HTTP `200 OK` `/artifacts` et sur `replayed == true` `/tool-proxy/execute` (l'en-tête HTTP `X-Correlation-Id` courant reste strictement vérifié). Suppression de la triche du mock dans `worker_missions_v2.rs`.
   - **Correctifs #3, #4, #5** : `aifm_relay.rs` — classification `403 BUDGET_EXCEEDED`/`BUDGET_EXHAUSTED` en `BudgetExceeded`, formatage flottant CPython exact (`1e-05`, `1e+16`, `1e+20`, `-0.0`) dans `canonical_utf8_json_bytes_for`, contrôle en caractères Unicode (`chars().count()`) de `ErrorResponse.message` ; `v2.rs` / `wire_v2.rs` / `client.rs` — rejet `nats_stream_seq == Some(0)`, `chars().count()` dans `validate_bounded_clean_str`, validation locale `WorkerBatchReportRequest::validate()` avant `POST /batch-report`, contrôle des UUID canoniques dans tous les `validate()`.
   - **Correctif #6 (échec CI réel `Rust (macos-latest)` sur run `48155303035`)** : `worker_v2_cli.rs` — capture du `stderr` du serveur mock Python, détection de sortie précoce (`try_wait`) et relèvement du délai de démarrage de `5s` à `20s`.
   - **Re-qualification complète** : Linux ARM64 Docker **2 345 passed / 0 failed / 103 ignored (315 suites)**, `fmt`, `clippy -D warnings`, `rustdoc -D warnings`, macOS (`t_adr25_aifm_relay` 4/4, `unleash-aifm-bootstrap` 53/53, `worker_v2_cli` 1/1), `cargo deny check`, SBOM, autonomie Apache-2.0 et cross-check réel contre `ovpt-aifm/infra/orchestration/worker_missions_v2_schema.py` (flottants CPython + 11 cas de schémas).

## 3. Preuves vérifiées

| Phase | Commande exacte | Statut | Résultat |
| --- | --- | --- | --- |
| Cross-check contre vrai `ovpt-aifm/worker_missions_v2_schema.py` | Import Python lecture seule `infra.orchestration.worker_missions_v2_schema` (`canonical_json_bytes` flottants CPython + 11 cas de validation schémas/en-têtes v2) | **PASS** | **0 erreur** (`1e-05`, `1e+16`, `1e+20`, `-0.0`, `🚀`, `é`, `\x7f`, 9 routes v2) |
| Host macOS (`model-router`, `aifm-bootstrap`, `cli`) | `cargo fmt --all -- --check && cargo clippy -p unleash-model-router -p unleash-aifm-bootstrap -p unleash-cli --all-targets --all-features -- -D warnings && cargo test -p unleash-model-router --test t_adr25_aifm_relay && cargo test -p unleash-aifm-bootstrap && cargo test -p unleash-cli --test worker_v2_cli` | **PASS** | 0 warning clippy, 100 % PASS (`t_adr25_aifm_relay` 4/4, unitaires `aifm-bootstrap` 42/42, `cpython_numeric_limits` 1/1, `worker_missions_v2` 8/8, `worker_missions_v2_batch` 2/2, `worker_v2_cli` 1/1) |
| Dépendances, SBOM & Autonomie Apache-2.0 | `cargo deny check && python3 tools/generate_sbom.py --check` + contrôle transitif `cargo metadata` des crates cœur | **PASS** | `advisories ok, bans ok, licenses ok, sources ok`, SBOM à jour, `0` dépendance runtime `unleash-aifm-bootstrap`/NATS/Postgres dans `unleash-daemon`, `unleash-client`, `unleash-tui`, `unleash-gui`, `unleash-model-router`, `unleash-web` |
| Banc Docker Linux ARM64 (`unleash-bench-m4b-20261125`) | `cargo fmt --all -- --check && cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings && cargo test --workspace --all-features --locked --offline && RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --offline` | **PASS** | 0 warning clippy, **2 345 passed / 0 failed / 103 ignored (315 suites)**, `rustdoc` 0 warning |
| Binaires release Linux ARM64 | `cargo build --release --locked --offline --bin unleash --bin unleashd --bin unleash-process-host` | **PASS** | `unleash` `sha256:fce95bed5cf495ca395dc8570682a1781e64c3a9f75cfdd17fd2de226a0554a0` (16M) ; `unleashd` `sha256:1902aa0175413b3e8e1e56e8578320f2fe3aa7fe6551665f4eacbaa42b6a51b1` (48M) ; `unleash-process-host` `sha256:f3e90353e68b9a0466fbed57c1de89610400178a5c2496caa676fdb440f27d69` (2.3M) |
| Dossier `.claude/` | `python3 tools/design-package/sync.py . && current_state.py . && regen.py . && validate.py . && current_state.py --check .` | **PASS** | `0 errors` |

## 4. État des tâches

- **`[DONE]`** :
  - Alignement filaire canonique OpenAPI 3.1 des 9 routes `worker-missions.v2` (`ADR 0011` + `ADR 0012` / `AIFM-033`).
  - Unification `/llm-relay` entre `unleash-model-router` et `unleash-aifm-bootstrap` (zéro duplication divergente).
  - Suppression de la duplication `wire_v2.rs` / `v2.rs` et de `/artifacts/read`.
  - Préservation 100 % de l'autonomie Apache-2.0 et de la souveraineté `Hector Local Pro` (`allow_external=false`).
  - Qualification complète Linux ARM64 (2 343 tests) + macOS + cross-check contre le vrai `ovpt-aifm/worker_missions_v2_schema.py` + binaires Linux ARM64 release.
- **`[EN COURS]`** : Aucune tâche active ; prêt pour Couture 4 triple-pile live (`AIFM C12` + `ai-guard` + `unleash-worker`).
- **`[TODO / Hors périmètre de ce goal]`** :
  - Cross-compilation Linux `x86_64` : `not_run` localement (`unleash-bench-m4b-20261125` n'embarque que la cible `aarch64-unknown-linux-gnu` hors ligne ; construite par la CI multi-arch).
  - Exécution triple-pile live `test_aifm031_triple_stack_live.py` dans `ovpt-aifm` : hors périmètre d'écriture de ce dépôt (`ovpt-aifm` strictement en lecture seule ; à lancer par l'équipe `ovpt-aifm` sur le nouveau SHA `dev`).

## 5. Ressources actives

- **Worktrees Unleash** : `/Volumes/personal_folder/Unleash` uniquement (branche `dev`, worktree `g0023-worker-missions-v2-wire-alignment` retiré après intégration).
- **Stack locale Unleash (`unleash-ovtp-ops`, inchangée)** : `unleash-ovtp-ops-{unleashd,unleash-web,unleash-proxy}-1`.
- **Keycloak mutualisé `ovtp-ops` (inchangé)** : `ovtp-ops-{postgres,keycloak,sso-proxy,sso-admin}-1`.
- **Banc Docker Unleash** : `unleash-bench-m4b-20261125` (`/cargo-target/shared`, répertoire temporaire `/work/g0023` supprimé).
