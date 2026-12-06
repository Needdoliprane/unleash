# Journal — g0017-audit-2026

## 2026-12-06 — Cadrage et Lot 1 (Tests live cloud)

- Configuration locale de `.env` (`chmod 600`, ignoré par Git) avec `UNLEASH_LIVE_TESTS=0`, allowlist stricte `claude-haiku-5-5,gpt-6-luna`, budget plafonné.
- Découverte et correction de 4 bugs P0 réels sur les API 2026 d'Anthropic et OpenAI + broker de conversation (`4b6f42c3`) :
  - `anthropic.rs` : champs 2026 (`cache_creation`, `service_tier`, `inference_geo`, `speed`, `output_tokens_details`, `stop_details`, `container`, `diagnostics`) avec `deny_unknown_fields` conservé.
  - `openai.rs` : `Item::Reasoning`, `phase`, `obfuscation`, `cache_write_tokens_details`, métadonnées 2026.
  - `conversation_transport.rs` / `decoder.rs` : passage `max_tokens` → `max_completion_tokens` sur OpenAI Chat Completions, `obfuscation` et `cache_write_tokens`.
  - `broker_writer.rs` : autorisation de `secret_refs` vérifiés sur `model.conversation.remote`.
- Résultats Lot 1 : `unleash-model-router` 155/155 offline + 3/3 live (`live_cloud_plumbing`), `unleash-daemon` 2/2 live E2E (`live_cloud_chat_e2e`).

## 2026-12-06 — Audit complet 4 axes (agents `research` niveau `pro`)

- **Auditeur A (Sécurité)** : 0 P0, 0 P1, 4 P2 (`dead_letter` inter-projets, DNS rebinding connecteurs/remote, `.tls_certs_only`), 6 P3 (`GIT_CONFIG_GLOBAL`, `BindRoleDoc` `deny_unknown_fields`, `secret-tool`, URL userinfo + `on_new_window`).
- **Auditeur B (Bughunt/Concurrence/Perf)** : 4 P0 (fuite slot admission 5/50 sur `outcome_unknown` réconcilié, `OpenAiStream` `incomplete`/`content_filter`, `CompletionStream` `usage` sur chunk final, TUI `CommandOutcomeUnknown` envoyant `command_id` comme `action_id`), 11 P1 (timeouts streaming, Ollama `done_reason`/`thinking`, tolérance post-persistance, permis `in_flight_mutations` détachés, starvation probe local, 8 index SQLite + pushdown + suppression N+1, TUI scroll octets/lignes + `GetStateSnapshot` avant `SubscribeEvents` + filtrage `project_id`).
- **Auditeur C (UI/UX 2026 & Frontend)** : 5 P0 (code splitting cassé sur `AutomationsSpace`/`ConnectorsSpace`, 0 `ErrorBoundary`, `setState` synchrone au rendu, tokens/contraste `#8a8a84` 3.32:1 & Arial/hover noir, `<dl> > <div>` + 25 styles inline CSP), 3 P1 (WKWebView/thème persistant/popover clic extérieur, squelettes, onboarding 3 étapes), 2 P2 (jargon `v1.1`/`Q-05`/`unleash.ipc.v2`, inspecteur rail droit sticky, nœuds graphe 12 px).
- **Auditeur D (Angles morts, premier lancement & Spec/CI/Doc)** : 1 P0 (preuves `EV-*.json` à rafraîchir avant tag V1, consigné explicitement), 9 P1 (`unleash-gui --socket`/`UNLEASH_SOCKET_PATH`, `HomeConnectionNotice` + `isTransportDisconnectError`, erreur `NotFound` rendezvous, `README.md`, `ipc-and-apis.md`, durcissement `ci.yml` & `gates.sh`), 4 P2 (`schema.sql` 137 tables, dead code `settings.rs`).

## 2026-12-06 — Exécution Lots 2 & 3 en parallèle (agents `self` niveau `strong`/`pro`)

- **Lot 3 (`task/g0017-ui-2026` @ `166b2cb0`)** : 52 fichiers, `484/484` tests Vitest (`61/61` fichiers), `format:check`/`typecheck`/`lint` 0 warning, `vite build` `-118,01 kB` (`-27,8 %`, `index` `424,29 kB` → `306,28 kB`, `AutomationsSpace` `69,10 kB`, `ConnectorsSpace` `13,91 kB`). Inspection Playwright Chromium headless Light & Dark (`1440×900` & `390×844`) : 0 erreur JS, 0 débordement, persistance thème sombre et fermeture popover clic extérieur confirmées.
- **Lot 2 (`task/g0017-rust-hardening` @ `2e2287c2`)** : 75 fichiers, `2 228/2 228` tests workspace + `58/58` fixtures `--ignored`, `fmt`, `clippy -D warnings`, `rustdoc -D warnings`, `cargo deny check` OK, `validate.py` 0 erreurs, `generate_sbom.py --check` OK, `unittest discover -s tools` 35 OK.
- Fusion sans conflit dans `goal/g0017-audit-2026` (`a1bfcac9`).

## 2026-12-06 — Gates finales et double revue sur `4fef849b`

- **Banc Docker Linux Rust (`/cargo-target/shared`)** : `cargo +1.94.1 fmt --check`, `clippy --workspace --all-targets --all-features --locked --offline -- -D warnings`, `2 203` tests workspace (`0` échec, `103` ignorés), `TS_RS_DRIFT=0`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`, `54` fixtures `--ignored` (`0` échec).
- **Contrôles hôte** : `cargo-deny --offline check` OK (`advisories`, `bans`, `licenses`, `sources`) ; **5/5 tests live cloud** (`claude-haiku-5-5` & `gpt-6-luna` : `3/3` `live_cloud_plumbing` en `2,26 s` + `2/2` `live_cloud_chat_e2e` en `2,38 s`) ; GUI Renderer SSD APFS (`format:check`, `typecheck`, `lint`, `61/61` fichiers / `484/484` tests, `vite build` `1,51 s`, `index` `306,28 kB`, `AutomationsSpace` `69,10 kB`, `ConnectorsSpace` `13,91 kB`).
- **Dossier & outillage** : `validate.py` `0 errors`, `current_state.py --check` OK, `generate_sbom.py --check` OK, `unittest discover -s tools` `35/35` OK (`1` skip).
- **Double relecture indépendante (`pro`)** : **2/2 `APPROUVER`** (`0` constat bloquant ; 4 pistes mineures non bloquantes consignées).
- **Clôture** : fast-forward sur `dev`, push `origin/dev`, retrait des 3 worktrees/branches `g0017`, contrôle CI GitHub Actions.
