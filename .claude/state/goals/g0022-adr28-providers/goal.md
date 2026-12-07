# g0022-adr28-providers — Tests live LLM, qualification Unleash dans `ai-guard` (Docker Compose) & ADR-28 (Google/Gemini, Locaux & Auto-hébergés)

- Statut : in_progress
- Demandé : 2026-12-07T22:45:57+01:00 par l'utilisateur (1: tests live LLM ; 2: qualification Unleash dans `ai-guard` sur Docker Compose ; Mandat ADR-28 extension couverture Providers & Modèles) ; outil : Antigravity
- Branche : `goal/g0022-adr28-providers` ; base : `dev@5b3bd767`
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

## Actions de clôture ouvertes

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| Phase 1 — Tests live LLM | Exécution réelle `UNLEASH_LIVE_TESTS=1` (`claude-haiku-5-5` / `gpt-6-luna`) | En cours (ROOT) |
| Phase 2 — Unleash dans `ai-guard` (Docker Compose) | Preuve réelle `Unleash` ↔ `ai-guard` GuardPort v1.1 + persistent session Docker Compose | Après Phase 1 (ROOT) |
| Phase 3 — ADR-28 (Axes A, B, C, D) | ADR-28 + Protocol/Store/Catalog + Gemini natif + Locaux/Self-hosted CA/mTLS + Parité CLI/TUI/GUI/Web + suite tests + intégration `dev` | Après Phase 2 (ROOT + sous-agents parallèles) |

## Résultat

En cours d'exécution ; voir [`HANDOFF.md`](../../../HANDOFF.md) et le [journal](journal.md).
