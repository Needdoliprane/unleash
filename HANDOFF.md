# HANDOFF — `/Volumes/personal_folder/Unleash`

Document vivant maintenu en continu à chaque étape selon la règle globale permanente [`.claude/rules/handoff-traceability.md`](.claude/rules/handoff-traceability.md) (et reflété dans [`.claude/state/current-state.md`](.claude/state/current-state.md)).

## 1. Identité d'exécution

- **Date / heure (dernière mise à jour)** : `2026-12-08T21:20:48+01:00`
- **Projet** : `OVPT Unleash` (`/Volumes/personal_folder/Unleash`)
- **Branche active** : `dev` (après intégration `--no-ff` de `goal/g0023-worker-missions-v2-wire-alignment`, worktree retiré)
- **SHA Git de départ** : `a8bee1c7` (`dev@a8bee1c7`, post-`g0022`)
- **SHA Git courant** : intégration complète `g0023-worker-missions-v2-wire-alignment` sur `dev` (alignement filaire canonique OpenAPI 3.1 des 9 routes `worker-missions.v2`)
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
5. **`2026-12-08T21:20:48+01:00` — Vérification multi-plateformes complète, binaires Linux ARM64 & clôture `g0023`** :
   - Banc Docker Linux ARM64 (`unleash-bench-m4b-20261125`) : `fmt`, `clippy --workspace --all-targets --all-features -D warnings`, **2 343 passed / 0 failed / 103 ignored (315 suites)**, `cargo doc -D warnings`, et compilation release des 3 binaires Linux ARM64 (`unleash`, `unleashd`, `unleash-process-host`).
   - Dossier `.claude/` mis à jour (`.claude/specs/worker-missions-v2.md`, `.claude/architecture/rust-workspace.md`, `.claude/state/goals/g0023-worker-missions-v2-wire-alignment/goal.md`) et validé (`0 errors`), SBOM régénéré et vérifié, `cargo deny check` OK, autonomie Apache-2.0 vérifiée.

## 3. Preuves vérifiées

| Phase | Commande exacte | Statut | Résultat |
| --- | --- | --- | --- |
| Cross-check binaire `unleash` ↔ vrai `ovpt-aifm/worker_missions_v2_schema.py` | Serveur mTLS Python chargeant `worker_missions_v2_schema.py` + `unleash worker run --artifact-file` / `--step-action-file` / `worker resume` + validation 4 routes restantes | **PASS** | **0 erreur** sur les 9 routes v2 (`X-Request-Digest` UTF-8, `X-Correlation-Id`, `Idempotency-Key`, `X-AIFM-Receipt-SHA256`, `Cache-Control: no-store`) |
| Host macOS (`model-router`, `aifm-bootstrap`, `cli`) | `cargo fmt --all -- --check && cargo clippy --offline --locked -p unleash-model-router -p unleash-aifm-bootstrap -p unleash-cli --all-targets --all-features -- -D warnings && cargo test --offline -p unleash-model-router -p unleash-aifm-bootstrap -p unleash-cli --all-features` | **PASS** | 0 warning clippy, 100 % PASS (`worker_missions_v2` 7/7, `worker_missions_v2_batch` 2/2, `worker_v2_cli` 1/1, `t_adr25_aifm_relay` 3/3, `t_adr25_local_pro` 3/3, unitaires 42/42) |
| Dépendances, SBOM & Autonomie Apache-2.0 | `cargo deny check && python3 tools/generate_sbom.py --check` + contrôle `[dependencies]` des crates cœur | **PASS** | `advisories ok, bans ok, licenses ok, sources ok`, SBOM à jour (1 141 composants), `0` dépendance runtime `unleash-aifm-bootstrap`/NATS/Postgres dans `unleash-daemon`, `unleash-client`, `unleash-tui`, `unleash-gui`, `unleash-model-router`, `unleash-web` |
| Banc Docker Linux ARM64 (`unleash-bench-m4b-20261125`) | `cargo fmt --all -- --check && cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings && cargo test --workspace --all-features --locked --offline && RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --offline` | **PASS** | 0 warning clippy, **2 343 passed / 0 failed / 103 ignored (315 suites)**, `rustdoc` 0 warning |
| Binaires release Linux ARM64 | `cargo build --release --locked --offline --bin unleash --bin unleashd --bin unleash-process-host` | **PASS** | `unleash` `sha256:18a6db1c1e15f81fc5dbf3ceac6807e05b443ed83ce28b500b53c0ee3fde70a9` (16M) ; `unleashd` `sha256:033a1494a624ee4022cd3bff1846dcd2c8e112afd0da35ba55465a79354aa696` (48M) ; `unleash-process-host` `sha256:df1dc0ec72472636f6a27785b9fce3dbc6d1270aa46ee4d8c398d681164aad8c` (2.3M) |
| Dossier `.claude/` | `python3 tools/design-package/sync.py . && current_state.py . && regen.py . && validate.py . && current_state.py --check .` | **PASS** | `0 errors` (499 fichiers, 599 checksums) |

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
