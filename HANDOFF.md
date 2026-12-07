# HANDOFF — `/Volumes/personal_folder/Unleash`

Document vivant maintenu en continu à chaque étape selon la règle globale permanente [`.claude/rules/handoff-traceability.md`](.claude/rules/handoff-traceability.md) (et reflété dans [`.claude/state/current-state.md`](.claude/state/current-state.md)).

## 1. Identité d'exécution

- **Date / heure (dernière mise à jour)** : `2026-12-08T00:31:30+01:00`
- **Projet** : `OVPT Unleash` (`/Volumes/personal_folder/Unleash`)
- **Branche active** : `dev` (après intégration `--no-ff` de `goal/g0022-adr28-providers`, worktree retiré)
- **SHA Git de départ** : `5b3bd767` (`dev@5b3bd767`, post-`g0021`)
- **SHA Git courant** : intégration complète `g0022-adr28-providers` (Axes A `3a534f1f`, C `6903d4cd`, B `03e00f44` + `6294b987`, D `9857e31d` + clôture) sur `dev` et push `origin/dev`
- **État `git status`** : propre (0 fichier non suivi ou modifié hors `.gitignore`)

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
5. **`2026-12-07T23:23:19+01:00` — Phase 3 / Axe A — ADR-28 + Protocole + Catalogue + Store + Daemon (`DONE`, `3a534f1f`)** :
   - Rédaction et validation `.claude/architecture/adr/ADR-28-extended-providers-google-local-selfhosted.md`, mise à jour `.claude/specs/{model-routing.md,local-models.md}`.
   - Extension `crates/unleash-protocol/src/{provider_profile.rs,provider_probe.rs,provider_inventory.rs,lib.rs}` : 20 `ProviderKind`, 5 `ProviderDialectKind` (`WireDialect`), `PlacementClass` (`allows_fallback_to`), `ProviderTlsConfig`, `ProviderAuthentication::CustomHeader`, `extra_headers` anti-secret, routes généralisées (`/v1/models`, `/v1beta/models`, `:streamGenerateContent?alt=sse`, préfixes personnalisés), `RemoteProbeDialect::{OpenaiChatCompletions,GoogleGeminiNative}`.
   - Création `crates/unleash-model-router/src/catalog.rs` (catalogue embarqué signé RFC 8785 avec Google Gemini Neon/Carbon/Pro/Flash/Flash-Lite, OpenAI, Anthropic, Mistral, OpenRouter, MLX, Ollama, vLLM + 20 presets avec `allows_custom_model_id=true`) et raccordement dans `unleash-daemon/src/provider_profile_service.rs` + `unleash-store` + `probe_transport`.
6. **`2026-12-07T23:46:30+01:00` — Phase 3 / Axe C — Locaux élargis, Auto-hébergés TLS/mTLS & Souveraineté (`DONE`, `6903d4cd`)** :
   - Création `crates/unleash-model-router/src/tls.rs` (CA privée PEM + mTLS `rustls` avec contrôle permissions clé privée `0600`/`0400`, HTTPS obligatoire hors loopback, DNS resolver anti-faux-local par `PlacementClass`, découverte passive `/v1/models` et `/v1beta/models` via `x-goog-api-key` ou Bearer, zéro `?key=`, `validate_fallback_sovereignty`).
   - Extension `crates/unleash-model-router/src/local_pro.rs` (`Mlx`, `VllmLocal`, `SglangLocal`, `Ramalama`, `Localai`, `Jan`), `conversation_transport/decoder.rs` et `crates/unleash-store/src/role_model_policy.rs` (`effective_placement_class().allows_fallback_to(...)`).
   - Suite d’intégration réelle `crates/unleash-model-router/tests/adr28_selfhosted_tls_mtls_and_sovereignty.rs` (serveur HTTPS/mTLS `tokio-rustls` éphémère, CA privée/mauvaise/absente, mTLS valide/absent, `0644` rejeté, `/v1beta/models`, anti-`?key=`, souveraineté, `model_policy=forbidden`, `extra_headers` anti-secret, 6 backends `LocalProBackendKind`).
7. **`2026-12-08T00:01:30+01:00` — Phase 3 / Axe B — Port natif Google Gemini & Vertex AI (`DONE`, `03e00f44` + `6294b987`)** :
   - Livraison `crates/unleash-model-router/src/{gemini.rs,gemini_transport.rs,gemini_tests.rs,gemini_transport_tests.rs}` : streaming SSE borné `:streamGenerateContent?alt=sse`, non-streaming `:generateContent`, `x-goog-api-key` & `Authorization: Bearer` Vertex AI, garde `INV-052` anti-`?key=` pré-réseau, préservation `thoughtSignature` multi-tools, `thinkingConfig`, outils natifs + validation `jsonschema`, multimodal `inlineData`, structured output, `usageMetadata` (`thoughtsTokenCount`, `cachedContentTokenCount`), inventaire passif `/v1beta/models`, zéro liste figée de modèles (18 tests).
   - Raccordement direct de `GeminiStream` dans `probe_transport/exchange.rs` (`6294b987`) et retrait du worktree `g0022-axe-b`.
8. **`2026-12-08T00:08:30+01:00` — Phase 3 / Axe D — Parité complète CLI, TUI, GUI & Web (`DONE`, `9857e31d`)** :
   - CLI : `unleash provider presets [--json]` (20 presets ADR-28), `provider list/show` avec `placement_class`, indicateurs TLS (`ca_cert`/`mtls` sans fuite de chemin/secret), `max_inflight` et diagnostics de sonde explicites (**79/79 PASS**).
   - TUI : 20 presets dans `SetProviderProfile` / `TestProviderProfile` (4 phases), badges `[local]`/`[self-hosted]`/`[cloud]`, champs TLS CA/mTLS, `max_inflight` (**152/152 PASS**).
   - GUI & Web (`apps/gui-renderer`) : 13 presets Cloud/Auto-hébergés + 9 moteurs locaux, section repliable TLS privé (CA PEM / mTLS / `extra_headers`), `ChatModelPicker`, `ProviderProfilesPanel`, `adr28ProviderUi.test.tsx` (**63/63 fichiers, 508/508 tests PASS**). Retrait du worktree `g0022-axe-d-ui`.
9. **`2026-12-08T00:31:30+01:00` — Validation finale multi-plateforme & clôture `g0022-adr28-providers` (`DONE`)** :
   - Validation complète Frontend + Host macOS + Banc Docker Linux (workspace complet 2 338 tests PASS, 0 warning clippy/rustdoc) + `ovtp-ops/scripts/verify.py` (10/10 PASS) + dossier `.claude/` (`0 errors`), puis intégration sur `dev`, retrait du worktree `g0022-adr28-providers` et push `origin/dev`.

## 3. Preuves vérifiées

| Phase | Commande exacte | Statut | Résultat |
| --- | --- | --- | --- |
| Phase 1 — Live Cloud Plumbing | `UNLEASH_LIVE_TESTS=1 cargo test -p unleash-model-router --test live_cloud_plumbing -- --ignored` | **PASS** | 3/3 en 2.47s (`claude-haiku-5-5`, `gpt-6-luna`) |
| Phase 1 — Live Daemon Chat E2E | `UNLEASH_LIVE_TESTS=1 cargo test -p unleash-daemon --test live_cloud_chat_e2e -- --ignored` | **PASS** | 2/2 en 2.42s (`gpt-6-luna`, `claude-haiku-5-5`) |
| Phase 2 — `ai-guard` + Unleash Full Stack (Docker Compose) | `CARGO_INCREMENTAL=0 cargo test --test neon_full_stack_e2e -- --ignored --test-threads=1` (sous `/Volumes/personal_folder/ai-guard`) | **PASS** | 2/2 (GuardPort v1.1 mTLS + `approval_v1` + kill-switch + Docker Compose SSO `ovtp-ops`) |
| Phase 2 — `ai-guard` Persistent Sessions (Docker Compose) | `CARGO_INCREMENTAL=0 cargo test --test persistent_session_unleash_e2e` (normaux + `--ignored`) | **PASS** | 3/3 (cycle de vie persistant, Zero-Secret, kill-switch) |
| Frontend (`apps/gui-renderer`) | `pnpm run format:check && pnpm run typecheck && pnpm run lint && pnpm test && pnpm run build` | **PASS** | 0 warning, **63/63 fichiers / 508/508 tests PASS**, build prod `1.95s` |
| Host macOS | `cargo fmt --all -- --check && cargo clippy --workspace --all-targets --all-features --locked -- -D warnings && cargo deny check && python3 tools/generate_sbom.py --check && TERM=xterm-256color UNLEASH_LIVE_TESTS=0 cargo test -p unleash-protocol -p unleash-model-router -p unleash-cli -p unleash-tui -p unleash-web --all-features --locked` | **PASS** | 0 warning clippy (23 crates), `cargo deny` OK, SBOM OK, **578 passed / 0 failed / 7 ignored** |
| Banc Docker Linux (`unleash-bench-m4b-20261125`) | `cargo fmt --all -- --check && cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings && cargo test --workspace --all-features --locked --offline && RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --offline` | **PASS** | 0 warning clippy, **2 338 passed / 0 failed / 103 ignored**, `rustdoc` 0 warning (25 cibles) |
| Keycloak mutualisé `ovtp-ops` | `python3 /Volumes/personal_folder/ovtp-ops/scripts/verify.py` | **PASS** | **10/10 PASS** (4 realms isolés RS256, mTLS PostgreSQL, proxies durcis) |
| Dossier `.claude/` | `python3 tools/design-package/sync.py . && current_state.py . && regen.py . && validate.py . && current_state.py --check .` | **PASS** | `0 errors` (`ADR=27`, manifest & checksums synchronisés) |

## 4. État des tâches

- **`[DONE]`** :
  - Renforcement continu `.claude/rules/handoff-traceability.md`.
  - **Phase 1** : Tests live LLM (`UNLEASH_LIVE_TESTS=1`, 5/5 PASS sur `claude-haiku-5-5` & `gpt-6-luna`).
  - **Phase 2** : Qualification Unleash dans `ai-guard` strictement sur Docker Compose (5/5 PASS, zéro Kubernetes, zéro écriture dans `ai-guard`).
  - **Phase 3 (`g0022-adr28-providers`)** : Axes A (`ADR-28` + protocole/catalogue/store/daemon), B (Google Gemini & Vertex AI natif + `thoughtSignature`), C (locaux élargis + TLS CA PEM / mTLS `rustls` + souveraineté fallback), D (parité complète CLI/TUI/GUI/Web) et validation multi-plateforme intégrale.
- **`[EN COURS]`** : Aucune tâche active ; prêt pour la suite des travaux ou un prochain goal.
- **`[TODO / Hors périmètre de ce goal]`** :
  - Live tests Google Gemini réels (`UNLEASH_DEV_GEMINI_API_KEY`) : `not_run` (non configurés dans `.env` / hors liste payante `claude-haiku-5-5` + `gpt-6-luna` d'`AGENTS.md` §8-9 ; toute la pile Gemini/Vertex/CA/mTLS est qualifiée sans mocks contre un serveur HTTPS/mTLS `tokio-rustls` réel).
  - Rédaction éventuelle de futurs mandats d'écriture `ai-guard` ou déploiement K8s : non requis (Docker Compose seul retenu par Louis).

## 5. Ressources actives

- **Worktrees Unleash** : `/Volumes/personal_folder/Unleash` uniquement (branche `dev`, worktrees `g0022-*` tous retirés).
- **Stack locale Unleash (`unleash-ovtp-ops`, saine)** : `unleash-ovtp-ops-{unleashd,unleash-web,unleash-proxy}-1` (`https://unleash.ovpt.localhost:17432`, UDS `0600`, `network_mode=none` sur `unleashd`).
- **Keycloak mutualisé `ovtp-ops` (intact)** : `ovtp-ops-{postgres,keycloak,sso-proxy,sso-admin}-1` (`127.0.0.1:18440`, `127.0.0.1:18441`), réseau `ovtp-identity`, volume `ovtp_ops_public_ca`.
- **Images Docker `ai-guard` construites** : `agentsandbox-control:neon`, `agentsandbox-unleash-worker:ea71f553`.
- **Banc Docker Unleash** : `unleash-bench-m4b-20261125` (`/cargo-target/shared`, répertoire temporaire `/work/g0022` supprimé).
