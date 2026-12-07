# HANDOFF — `/Volumes/personal_folder/Unleash`

Document vivant maintenu en continu à chaque étape selon la règle globale permanente [`.claude/rules/handoff-traceability.md`](.claude/rules/handoff-traceability.md) (et reflété dans [`.claude/state/current-state.md`](.claude/state/current-state.md)).

## 1. Identité d'exécution

- **Date / heure (dernière mise à jour)** : `2026-12-08T00:01:30+01:00`
- **Projet** : `OVPT Unleash` (`/Volumes/personal_folder/Unleash`)
- **Branche active** : `goal/g0022-adr28-providers` (worktree `.claude/worktrees/g0022-adr28-providers`)
- **SHA Git de départ** : `5b3bd767` (`dev@5b3bd767`, post-`g0021`)
- **SHA Git courant** : Axes A (`3a534f1f`), C (`6903d4cd`) et B (`03e00f44` fusionné) intégrés sur `goal/g0022-adr28-providers`
- **État `git status`** : Axes A+B+C vérifiés (208/208 tests `unleash-model-router` PASS) ; en attente de fin Axe D (CLI/TUI/GUI/Web)

## 2. Journal chronologique des actions

1. **`2026-12-07T22:45:57+01:00` — Cadrage mandat `g0022-adr28-providers`** :
   - Réception du mandat Agent Neon **ADR-28** + arbitrage de Louis : **1) tests live LLM**, **2) qualification Unleash dans `ai-guard` (Docker Compose uniquement, zéro Kubernetes)**, **3) 4 axes ADR-28**.
2. **`2026-12-07T22:51:48+01:00` — Phase 0 (`DONE`)** :
   - Création `.claude/worktrees/g0022-adr28-providers` (`goal/g0022-adr28-providers`), reconnaissance complète ADR-28 & `ai-guard` Docker Compose, renforcement cadence continue de `.claude/rules/handoff-traceability.md`.
3. **`2026-12-07T22:54:07+01:00` — Phase 1 — Tests live LLM (`DONE`)** :
   - `UNLEASH_LIVE_TESTS=1` (clés `.env` via `dotenvy`, zéro secret exposé, strictement `claude-haiku-5-5` & `gpt-6-luna`) : **5/5 PASS** (`live_cloud_plumbing` 3/3 en 2.47s + `live_cloud_chat_e2e` 2/2 en 2.42s).
4. **`2026-12-07T23:16:41+01:00` — Phase 2 — Qualification Unleash dans `ai-guard` sur Docker Compose (`DONE`)** :
   - Build image `agentsandbox-unleash-worker:ea71f553` depuis `/Volumes/personal_folder/ai-guard` (zéro écriture dans `ai-guard`, zéro Kubernetes) et exécution des suites E2E sans mocks :
     - `neon_full_stack_e2e` : **2/2 PASS** (`e2e_unleash_github_persistent_container_vs_live_ai_guard_mtls_guardport_v1_1` + `e2e_ovtp_ops_oidc_real_stack_web_cli_rbac_cross_realm_refresh_logout`).
     - `persistent_session_unleash_e2e` : **3/3 PASS** (`e2e_real_docker_persistent_session_lifecycle_isolation_and_kill_switch` + `persistent_session_hardening_and_zero_secret_invariants` + `persistent_session_live_kill_switch_watcher_wired_to_guard_v1_revocations`).
5. **`2026-12-07T23:23:19+01:00` — Phase 3 / Axe A — ADR-28 + Protocole + Catalogue + Store + Daemon (`DONE`)** :
   - Rédaction et validation `.claude/architecture/adr/ADR-28-extended-providers-google-local-selfhosted.md`, mise à jour `.claude/specs/{model-routing.md,local-models.md}` (`sync.py` + `regen.py` + `validate.py` → **`0 errors`**).
   - Extension `crates/unleash-protocol/src/{provider_profile.rs,provider_probe.rs,provider_inventory.rs,lib.rs}` : 20 `ProviderKind`, 5 `ProviderDialectKind` (`WireDialect`), `PlacementClass` (`allows_fallback_to`), `ProviderTlsConfig`, `ProviderAuthentication::CustomHeader`, `extra_headers` anti-secret, routes généralisées (`/v1/models`, `/v1beta/models`, `:streamGenerateContent?alt=sse`, préfixes personnalisés), `RemoteProbeDialect::{OpenaiChatCompletions,GoogleGeminiNative}`.
   - Création `crates/unleash-model-router/src/catalog.rs` (catalogue embarqué signé RFC 8785 avec Google Gemini Neon/Carbon/Pro/Flash/Flash-Lite, OpenAI, Anthropic, Mistral, OpenRouter, MLX, Ollama, vLLM + 20 presets avec `allows_custom_model_id=true`) et raccordement dans `unleash-daemon/src/provider_profile_service.rs` + `unleash-store` + `probe_transport`.
   - `cargo clippy -p unleash-protocol -p unleash-store -p unleash-model-router -p unleash-daemon --all-targets --all-features --locked -- -D warnings` → **PASS** ; `cargo test -p unleash-protocol -p unleash-model-router` + `unleash-store -- provider` → **PASS (0 failed)**.
6. **`2026-12-07T23:24:00+01:00` — Démarrage parallèle Axes B, C et D** :
   - Lancement en parallèle de **Axe B** (`.claude/worktrees/g0022-axe-b`, port natif Google Gemini + Vertex + `thoughtSignature`), **Axe C** (`.claude/worktrees/g0022-adr28-providers`, TLS CA PEM / mTLS `rustls`, locaux élargis, souveraineté/fallback & contre-tests) et **Axe D** (`.claude/worktrees/g0022-axe-d-ui`, parité complète CLI/TUI/GUI/Web).
7. **`2026-12-07T23:46:30+01:00` — Phase 3 / Axe C — Locaux élargis, Auto-hébergés TLS/mTLS & Souveraineté (`DONE`, `6903d4cd`)** :
   - Création `crates/unleash-model-router/src/tls.rs` (CA privée PEM + mTLS `rustls` avec contrôle permissions clé privée `0600`/`0400`, HTTPS obligatoire hors loopback, DNS resolver anti-faux-local par `PlacementClass`, découverte passive `/v1/models` et `/v1beta/models` via `x-goog-api-key` ou Bearer, zéro `?key=`, `validate_fallback_sovereignty`).
   - Extension `crates/unleash-model-router/src/local_pro.rs` (`Mlx`, `VllmLocal`, `SglangLocal`, `Ramalama`, `Localai`, `Jan`), `conversation_transport/decoder.rs` (tolérance champs fournisseurs `reasoning_content`, `reasoning`, `provider`) et `crates/unleash-store/src/role_model_policy.rs` (`effective_placement_class().allows_fallback_to(...)`).
   - Suite d’intégration réelle `crates/unleash-model-router/tests/adr28_selfhosted_tls_mtls_and_sovereignty.rs` (serveur HTTPS/mTLS `tokio-rustls` éphémère, CA privée, mauvaise CA, CA absente, mTLS valide/absent, permissions `0644`, `/v1beta/models`, anti-`?key=`, souveraineté, `model_policy=forbidden`, `extra_headers` anti-secret, 6 backends `LocalProBackendKind`).
   - Vérification : `cargo clippy -p unleash-model-router -p unleash-store --all-targets --all-features --locked -- -D warnings` → **PASS (0 warning)** ; `cargo test -p unleash-model-router --all-features --locked` → **190 passed, 0 failed** (7 live/local ignorés) ; `unleash-store` (`role_model_policy` 1/1 + `t_f012_model_policy_versions` 5/5) → **PASS**.
8. **`2026-12-08T00:01:30+01:00` — Phase 3 / Axe B — Port natif Google Gemini & Vertex AI (`DONE`, `03e00f44` fusionné sans conflit)** :
   - Livraison `crates/unleash-model-router/src/{gemini.rs,gemini_transport.rs,gemini_tests.rs,gemini_transport_tests.rs}` : streaming SSE borné `:streamGenerateContent?alt=sse`, non-streaming `:generateContent`, `x-goog-api-key` & `Authorization: Bearer` Vertex AI, garde `INV-052` anti-`?key=` pré-réseau, préservation `thoughtSignature` multi-tools, `thinkingConfig`, outils natifs + validation `jsonschema`, multimodal `inlineData`, structured output, `usageMetadata` (`thoughtsTokenCount`, `cachedContentTokenCount`), inventaire passif `/v1beta/models`, zéro liste figée de modèles.
   - Fusion `task/g0022-axe-b` → `goal/g0022-adr28-providers`, retrait worktree `.claude/worktrees/g0022-axe-b` & branche `task/g0022-axe-b`, vérification combinée Axes A+B+C : `cargo clippy -p unleash-model-router --all-targets --all-features --locked -- -D warnings` → **0 warning**, `cargo test -p unleash-model-router --all-features --locked` → **208 passed, 0 failed** (184 unit + 24 int).

## 3. Preuves vérifiées

| Phase | Commande exacte | Statut | Résultat |
| --- | --- | --- | --- |
| Phase 1 — Live Cloud Plumbing | `UNLEASH_LIVE_TESTS=1 cargo test -p unleash-model-router --test live_cloud_plumbing -- --ignored` | **PASS** | 3/3 en 2.47s (`claude-haiku-5-5`, `gpt-6-luna`) |
| Phase 1 — Live Daemon Chat E2E | `UNLEASH_LIVE_TESTS=1 cargo test -p unleash-daemon --test live_cloud_chat_e2e -- --ignored` | **PASS** | 2/2 en 2.42s (`gpt-6-luna`, `claude-haiku-5-5`) |
| Phase 2 — `ai-guard` + Unleash Full Stack | `CARGO_INCREMENTAL=0 cargo test --test neon_full_stack_e2e -- --ignored --test-threads=1` (sous `/Volumes/personal_folder/ai-guard`) | **PASS** | 2/2 (GuardPort v1.1 mTLS + `approval_v1` + kill-switch + Docker Compose SSO `ovtp-ops`) |
| Phase 2 — `ai-guard` Persistent Sessions | `CARGO_INCREMENTAL=0 cargo test --test persistent_session_unleash_e2e` (normaux + `--ignored`) | **PASS** | 3/3 (cycle de vie persistant, Zero-Secret, kill-switch) |
| Phase 3 / Axe A — Dossier `.claude/` | `sync.py . && current_state.py . && regen.py . && validate.py .` | **PASS** | `0 errors, 1 warnings` (`ADR=27`, 499 files, 599 checksums) |
| Phase 3 / Axe A — Clippy & Tests | `cargo clippy -p unleash-protocol -p unleash-store -p unleash-model-router -p unleash-daemon --all-targets --all-features --locked -- -D warnings` + `cargo test -p unleash-protocol -p unleash-model-router` + `unleash-store -- provider` | **PASS** | 0 warning, 0 failed (`166` unit + `22` int `unleash-model-router`, tous `unleash-protocol` & `unleash-store` provider tests OK) |
| Phase 3 / Axe C — TLS/mTLS, Locaux & Souveraineté | `cargo clippy -p unleash-model-router -p unleash-store --all-targets --all-features --locked -- -D warnings && cargo test -p unleash-model-router --all-features --locked && cargo test -p unleash-store --lib role_model_policy --locked && cargo test -p unleash-store --test t_f012_model_policy_versions --locked` | **PASS** | 0 warning, `190 passed / 0 failed` (`unleash-model-router` dont `adr28_selfhosted_tls_mtls_and_sovereignty` 2/2), `unleash-store` `6/6` |
| Phase 3 / Axes A+B+C fusionnés | `cargo clippy -p unleash-model-router --all-targets --all-features --locked -- -D warnings && cargo test -p unleash-model-router --all-features --locked` | **PASS** | 0 warning, `208 passed / 0 failed` (184 unit dont 18 Gemini/Vertex + 24 int ; 7 live/local ignorés) |

## 4. État des tâches

- **`[DONE]`** : Phase 0 (worktree + règle handoff continu), **Phase 1** (tests live LLM 5/5), **Phase 2** (`Unleash` dans `ai-guard` Docker Compose 5/5), **Phase 3 / Axe A** (`ADR-28` + protocole/catalogue/store/daemon, `3a534f1f`), **Phase 3 / Axe B** (Google Gemini & Vertex AI natif, `03e00f44` fusionné), **Phase 3 / Axe C** (TLS CA PEM/mTLS `rustls`, locaux élargis `local_pro`, souveraineté/fallback, `6903d4cd`).
- **`[EN COURS]`** :
  - **Phase 3 / Axe D** (worktree `.claude/worktrees/g0022-axe-d-ui`) : parité complète CLI (`provider.rs`), TUI (`settings.rs`/`specs_ops.rs`), GUI/Web (`apps/gui-renderer`).
- **`[TODO]`** : Intégration de `task/g0022-axe-d-ui`, vérification workspace complet Linux + macOS + frontend + `.claude/`, consolidation `HANDOFF.md`, merge `dev` et push `origin/dev`.

## 5. Ressources actives

- **Worktrees Unleash** :
  - `/Volumes/personal_folder/Unleash` (`dev@5b3bd767`)
  - `.claude/worktrees/g0022-adr28-providers` (`goal/g0022-adr28-providers`, actif — ROOT)
  - `.claude/worktrees/g0022-axe-d-ui` (`task/g0022-axe-d-ui`, actif — Subagent D)
- **Stack locale Unleash (`unleash-ovtp-ops`, saine)** : `unleash-ovtp-ops-{unleashd,unleash-web,unleash-proxy}-1` (`127.0.0.1:17432`).
- **Keycloak mutualisé `ovtp-ops` (intact)** : `ovtp-ops-{postgres,keycloak,sso-proxy,sso-admin}-1`, réseau `ovtp-identity`, volume `ovtp_ops_public_ca`.
- **Images Docker `ai-guard` construites** : `agentsandbox-control:neon`, `agentsandbox-unleash-worker:ea71f553`.
- **Banc Docker Unleash** : `unleash-bench-m4b-20261125` (`/cargo-target/shared`).
