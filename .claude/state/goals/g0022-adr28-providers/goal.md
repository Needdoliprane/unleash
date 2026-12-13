# g0022-adr28-providers — Tests live LLM, qualification Unleash dans `ai-guard` (Docker Compose) & ADR-28 (Google/Gemini, Locaux & Auto-hébergés)

- Statut : done
- Demandé : 2026-12-07T22:45:57+01:00 par l'utilisateur (1: tests live LLM ; 2: qualification Unleash dans `ai-guard` sur Docker Compose ; Mandat ADR-28 extension couverture Providers & Modèles) ; outil : Antigravity
- Terminé : 2026-12-08T00:31:30+01:00
- Branche : `goal/g0022-adr28-providers` → intégrée sur `dev` ; base : `dev@5b3bd767`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Règle Handoff continu** : renforcer `.claude/rules/handoff-traceability.md` avec la cadence continue à chaque étape et maintenir `HANDOFF.md` à jour avant/après chaque phase.
2. **Phase 1 — Tests live LLM (`UNLEASH_LIVE_TESTS=1`)** : exécuter les tests live `#[ignore]` d'Unleash strictement sur les modèles autorisés (`claude-haiku-5-5`, `gpt-6-luna`) dans le plafond `UNLEASH_LIVE_TEST_BUDGET_USD` (clés lues dans `.env` par `dotenvy`, jamais affichées).
3. **Phase 2 — Qualification Unleash dans `ai-guard` (Docker Compose uniquement, zéro Kubernetes)** : tester en conditions réelles l'intégration `Unleash` ↔ `ai-guard` (GuardPort v1.1 mTLS + session persistante Docker + `ovtp-ops` SSO) en lecture seule sur `/Volumes/personal_folder/ai-guard`.
4. **Phase 3 — Mandat ADR-28 (4 axes A, B, C, D)** :
   - **Axe A** : `.claude/architecture/adr/ADR-28-extended-providers-google-local-selfhosted.md`, découplage `ProviderKind` / `WireDialect` / `PlacementClass`, catalogue signé enrichi + modèles arbitraires (découverts ou saisis manuellement) sans blocage de liste figée.
   - **Axe B** : port natif Rust Google Gemini (`gemini.rs`, `gemini_transport.rs`, SSE borné, `x-goog-api-key` / `Authorization: Bearer` sans jamais `?key=`, `/v1beta/models`, `thinkingConfig` + `thoughtSignature`, tool calling, structured output, multimodal, `usageMetadata` avec `thoughtsTokenCount`, Vertex AI / endpoints configurables).
   - **Axe C** : locaux élargis (`mlx`, `vllm`, `sglang`, `ramalama`, `localai`, `jan` en plus de `ollama`/`lmstudio`/`llama_cpp`) et auto-hébergés (`vllm`, `sglang`, `tgi`, `litellm`, `openrouter`, `mistral`, `openai_compatible`, `anthropic_compatible`, `aifm_relay`), transport `rustls` durci (`ca_cert_file` PEM, mTLS client `0600`/`0400`, HTTPS obligatoire hors loopback, auth flexible, en-têtes non-secrets, souveraineté fallback & `local_only` / `model_policy=forbidden`).
   - **Axe D** : parité complète CLI (`provider.rs`), TUI (`settings.rs` / `specs_ops.rs`), GUI/Web (`apps/gui-renderer` + `ts-rs`) et suite de tests exhaustive (fixtures SSE Gemini, serveur HTTPS/mTLS `rustls` éphémère, contre-tests sécurité secrets/souveraineté/faux-local).

## Rattachement

Jalon : Post-M7 Providers & Modèles (`ADR-11`, `ADR-15`, `ADR-17`, `ADR-25`, `ADR-27`, `ADR-28`) — Features : F001, F011, F012, F014, F015, F017 — Invariants : INV-003, INV-032, INV-046, INV-052, INV-054, INV-056, INV-057.

## Résultat

Objectif atteint et prouvé (`2026-12-08T00:31:30+01:00`) :

- **Gouvernance Handoff continu** : `.claude/rules/handoff-traceability.md` renforcé avec cadence continue à chaque étape et `HANDOFF.md` maintenu à jour en continu.
- **Phase 1 — Tests live LLM (`UNLEASH_LIVE_TESTS=1`)** : **5/5 PASS** (`live_cloud_plumbing` 3/3 en 2.47s + `live_cloud_chat_e2e` 2/2 en 2.42s, strictement sur `claude-haiku-5-5` et `gpt-6-luna`, zéro secret exposé).
- **Phase 2 — Qualification Unleash dans `ai-guard` (Docker Compose uniquement, zéro Kubernetes)** : image `agentsandbox-unleash-worker:ea71f553` construite sans modifier `/Volumes/personal_folder/ai-guard` ; **5/5 PASS** (`neon_full_stack_e2e` 2/2 GuardPort v1.1 mTLS + `approval_v1` + kill-switch + SSO `ovtp-ops` ; `persistent_session_unleash_e2e` 3/3 cycle de vie persistant, Zero-Secret, kill-switch).
- **Phase 3 — Mandat ADR-28 (Axes A, B, C, D)** :
  - **Axe A (`3a534f1f`)** : `.claude/architecture/adr/ADR-28-extended-providers-google-local-selfhosted.md`, `.claude/specs/{model-routing.md,local-models.md}`, `unleash-protocol` (20 `ProviderKind`, 5 `ProviderDialectKind`, `PlacementClass`, `ProviderTlsConfig`, `CustomHeader`, `extra_headers` anti-secret, routes généralisées), `unleash-model-router/src/catalog.rs` (catalogue signé RFC 8785 + 20 presets avec saisie libre de `model_id`), `unleash-store` & `unleash-daemon` (`ProviderPricing::Catalog` raccordé).
  - **Axe B (`03e00f44` + `6294b987`)** : port natif Google Gemini & Vertex AI (`gemini.rs`, `gemini_transport.rs`, SSE borné `:streamGenerateContent?alt=sse`, `:generateContent`, `x-goog-api-key` / `Authorization: Bearer`, garde `INV-052` anti-`?key=` pré-réseau, `thinkingConfig` + `thoughtSignature` multi-tools, outils natifs + `jsonschema`, multimodal `inlineData`, structured output, `usageMetadata`, `/v1beta/models`, raccordé à `probe_transport/exchange.rs`, 18 nouveaux tests).
  - **Axe C (`6903d4cd`)** : `tls.rs` (CA PEM privée + mTLS `rustls` avec vérification `0600`/`0400`, HTTPS obligatoire hors loopback, DNS anti-faux-local par `PlacementClass`, découverte `/v1/models` & `/v1beta/models`, `validate_fallback_sovereignty`), 6 nouveaux backends `local_pro.rs` (`mlx`, `vllm_local`, `sglang_local`, `ramalama`, `localai`, `jan`), contrôle de souveraineté fallback dans `unleash-store/src/role_model_policy.rs`, et suite d'intégration réelle `adr28_selfhosted_tls_mtls_and_sovereignty.rs` sur serveur HTTPS/mTLS `tokio-rustls` éphémère.
  - **Axe D (`9857e31d`)** : parité complète CLI (`unleash provider presets [--json]`, `list`/`show` avec placement/TLS/diagnostics, 79/79), TUI (20 presets, formulaire CA/mTLS, 4 phases de sonde, badges `[local]`/`[self-hosted]`/`[cloud]`, 152/152) et GUI/Web (`apps/gui-renderer` : 13 presets Cloud/Auto-hébergés + 9 moteurs locaux, section TLS privé, `ChatModelPicker`, `adr28ProviderUi.test.tsx`, 63/63 fichiers / 508/508 tests).
- **Preuves multi-plateformes complètes** : Banc Docker Linux (`fmt`, `clippy --workspace -D warnings`, **2 338 passed / 0 failed / 103 ignored**, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace`), Host macOS (`fmt`, `clippy --workspace -D warnings`, `cargo deny check`, `generate_sbom.py --check`, **578 passed / 0 failed** sur 5 crates clés), Frontend (`format:check`, `typecheck`, `lint`, **508/508 tests**, `build` en 1.95s), `ovtp-ops/scripts/verify.py` (**10/10 PASS**), dossier `.claude/` (`0 errors`). Voir [`HANDOFF.md`](../../../../HANDOFF.md) et le [journal](journal.md).
