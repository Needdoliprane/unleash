# ADR-28 — Couverture étendue des fournisseurs & modèles (Google/Gemini natif, locaux modernes et auto-hébergés CA/mTLS)

**Statut : accepté le 7 décembre 2026 sur directive de Louis (extension incrémentale d’[ADR-11](ADR-11-model-api-abstraction.md) et d’[ADR-17](ADR-17-local-model-providers.md), alignée avec [ADR-15](ADR-15-interface-parity-and-pragmatic-rust.md) et [ADR-25](ADR-25-universal-aifm-hector-execution.md) ; zéro régression sur OpenAI Responses, Anthropic Messages, Ollama, LM Studio, llama.cpp et `aifm_relay`, aucun invariant `INV-*` modifié).**

## Contexte

ADR-11 a établi les ports natifs OpenAI Responses et Anthropic Messages (clients Rust écrits par Unleash sur `reqwest` + `rustls`, parseur SSE borné, catalogue versionné), et ADR-17 a introduit les trois fournisseurs locaux historiques (`ollama`, `lmstudio`, `llama_cpp`) et un profil générique `openai_compatible`.

Pour couvrir l’écosystème réel de 2026 sans contournement ni liste figée bloquante, Unleash doit supporter en première classe, avec la même rigueur de sécurité, d’observabilité et de parité CLI / TUI / GUI / Web :

1. **API Google / famille Gemini complète** : port natif Google Gemini (générations actuelles et nouvelles — Neon, Carbon, Pro, Flash, Flash-Lite, modèles de raisonnement/thinking, preview et modèles personnalisés) ainsi que les endpoints **Vertex AI** régionaux ou proxies internes.
2. **Modèles locaux modernes élargis** : au-delà d’`ollama`, `lmstudio` et `llama_cpp`, prise en charge native des serveurs locaux modernes (`mlx` Apple Silicon `mlx-lm` / `mlx-vlm`, `vllm` local, `sglang` local, `ramalama`, `localai`, `jan`) sous contrôle strict de localité (`local_only` / anti-faux-local).
3. **Auto-hébergés (LAN / VPC / Kubernetes / On-Premise) & passerelles** : `vllm`, `sglang`, `tgi`, `litellm`, `openrouter`, `mistral`, `openai_compatible`, `anthropic_compatible` et cohérence avec `aifm_relay` (`C14` Zero-Secret) et `local_pro`, avec **TLS obligatoire hors loopback**, **CA privée PEM** (`ca_cert_file`) et **mTLS client natif `rustls`** (`client_cert_file` + `client_key_file`).

Exigences : REQ-MODEL, REQ-UI, REQ-SEC. Invariants : INV-003, INV-004, INV-005, INV-032, INV-046, INV-051, INV-052, INV-053.

## Décisions arrêtées

### 1. Découplage strict Fournisseur / Dialecte filaire / Classe de placement

Les protocoles (`unleash-protocol`) et le routeur (`unleash-model-router`) séparent trois axes orthogonaux :

- **Fournisseur / Preset (`ProviderKind`)** :
  - Cloud natifs : `openai`, `anthropic`, `google_gemini`, `google_vertex`, `mistral`, `openrouter`.
  - Locaux modernes : `ollama`, `lmstudio`, `llama_cpp`, `mlx`, `ramalama`, `localai`, `jan`.
  - Auto-hébergés & routeurs : `vllm`, `sglang`, `tgi`, `litellm`, `openai_compatible`, `anthropic_compatible`, `aifm_relay`.
- **Dialecte filaire (`ProviderDialectKind` / `WireDialect`)** :
  - `openai_responses` (`/v1/responses`),
  - `openai_chat_completions` (`.../chat/completions`, avec tolérance contrôlée et bornée des champs fournisseurs documentés comme `reasoning_content` sur les endpoints compatibles sans relâcher les plafonds mémoire/schéma),
  - `anthropic_messages` (`/v1/messages`, `anthropic-version: 2023-06-01`),
  - `google_gemini_native` (`POST .../models/{model}:streamGenerateContent?alt=sse`, `GET .../models`),
  - `ollama_chat` (`/api/chat`, `/api/tags`, `/api/show`).
- **Classe de placement (`PlacementClass`)** :
  - `local_loopback` : machine locale vérifiée (`127.0.0.1` / `::1` / `localhost`, anti-faux-local, aucune redirection ni proxy silencieux),
  - `self_hosted_private` : serveur LAN / VPC / Kubernetes / On-Premise privé (HTTPS obligatoire, CA privée PEM et/ou mTLS client optionnels ; adresse privée RFC 1918, CGNAT ou ULA vérifiée par le transport, interdite pour les fournisseurs cloud publics),
  - `external_cloud` : API cloud (HTTPS obligatoire, racines plateforme ou CA explicite, PrivateLink / Private Endpoint admis).

### 2. Catalogue signé enrichi et liberté totale d’identifiant modèle

- Le `ModelCatalogSnapshot` versionné et signé par release (ADR-11 / Q-14) est **embarqué et activé** dans le daemon (`ProviderPricing::Catalog`), enrichi avec les familles **Google Gemini** (Neon, Carbon, Pro, Flash, Flash-Lite), OpenAI, Anthropic, Mistral, OpenRouter et des entrées de référence locales/auto-hébergées.
- **Zéro blocage par liste figée** : tout `model_id` valide (découvert par probe d’inventaire `/v1/models`, `/v1beta/models`, `/api/tags`, ou saisi manuellement — nouveau modèle Gemini preview/daté, modèle GGUF/MLX/vLLM maison ou LoRA fine-tuné) peut être déclaré et exécuté sans être bloqué par une liste blanche ou une regex obsolète, avec capacités déclarées/probées et politique tarifaire explicite (`none_local`, `catalog`, `user_import`, `user_declared`).

### 3. Port natif Google API / Gemini (`google_gemini` & `google_vertex`)

Fidèle à ADR-11 (client Rust natif `reqwest` + `rustls`, parseur SSE interne borné, DTO `serde` stricts, zéro SDK externe) :

- **Routes & endpoints** : base URL configurable (`https://generativelanguage.googleapis.com` par défaut pour `google_gemini`, endpoint régional Vertex AI ou proxy interne pour `google_vertex`), génération streaming `POST {base}/v1beta/models/{model}:streamGenerateContent?alt=sse` (et `:generateContent` non-streaming si requis), inventaire `GET {base}/v1beta/models`.
- **Sécurité clé API (`INV-052`)** : authentification **exclusivement** par en-tête HTTP `x-goog-api-key` (Google AI Studio) ou `Authorization: Bearer <token>` (Vertex AI / OAuth2). **Interdiction absolue** de transmettre `?key=...` ou tout secret dans l’URL, les journaux ou les erreurs.
- **Capacités natives complètes** :
  - `context_mode=explicit_unleash_history` (`contents` + `systemInstruction`),
  - Tool calling natif (`functionDeclarations`, `functionCall`, `functionResponse`, `toolConfig`) avec validation stricte des schémas JSON d’outils,
  - Raisonnement / Thinking (`thinkingConfig` avec budget ou niveau d’effort configurable) et **préservation stricte des `thoughtSignature` opaques** à travers les tours multi-outils conformément aux règles de filiation des blocs opaques de [model-routing.md](../../specs/model-routing.md),
  - Sortie structurée (`responseMimeType: "application/json"`, `responseSchema`),
  - Entrées multimodales (`inlineData` / pièces jointes selon capacités du profil),
  - Extraction fidèle de `usageMetadata` (`promptTokenCount`, `candidatesTokenCount`, `cachedContentTokenCount`, `thoughtsTokenCount`),
  - Mapping explicite et distinct des motifs d’arrêt/refus (`STOP`, `MAX_TOKENS`, `SAFETY`, `RECITATION`, `MALFORMED_FUNCTION_CALL`, flux interrompu).

### 4. Locaux élargis, auto-hébergés & transport durci (`rustls` CA PEM / mTLS)

- **Locaux élargis** : presets prêts à l’emploi et probes séparés (`validate_config`, `connect`, `inventory`, `generation_probe` borné — jamais de chargement silencieux de poids à l’ouverture de l’UI) pour `ollama`, `lmstudio`, `llama_cpp`, `mlx`, `vllm`, `sglang`, `ramalama`, `localai`, `jan`. `max_inflight` configurable par profil (défaut `1` pour local mono-GPU, relevable explicitement sur cluster auto-hébergé multi-GPU).
- **Transport auto-hébergé durci (`rustls`)** :
  - **HTTPS obligatoire hors loopback** (exception HTTP strictement bornée au loopback qualifié),
  - **Zéro désactivation TLS** (`danger_accept_invalid_certs` interdit en permanence),
  - **`ca_cert_file`** optionnel : bundle PEM d’autorité de certification privée (ex. PKI interne ou `ovtp-ops`) chargé dans `rustls`,
  - **mTLS client optionnel** : `client_cert_file` + `client_key_file` avec vérification stricte des permissions POSIX (`0600`/`0400` sur la clé privée, zéro lecture si trop permissif),
  - **Authentification flexible** : `bearer` (`SecretRef`), en-tête API key nommé (`x-api-key`, `x-goog-api-key` ou nom autorisé via `SecretRef`), ou `none` uniquement si la classe de placement est `local_loopback` ou `self_hosted_private`,
  - **En-têtes non-secrets optionnels** (`extra_headers`, ex. `HTTP-Referer` / `X-Title` pour OpenRouter ou routage interne), avec rejet fail-closed de tout en-tête portant un secret (`authorization`, `x-api-key`, `x-goog-api-key`, `cookie`, `proxy-authorization`, etc.).
- **Souveraineté & politique de fallback** :
  - Fallback vide par défaut ; repli autorisé uniquement sur une liste explicite compatible avec la classe de placement :
    - `local_loopback` (`local_only`) ne bascule **jamais** vers `self_hosted_private` ni `external_cloud`,
    - `self_hosted_private` ne bascule **jamais silencieusement** vers `external_cloud`,
    - `model_policy=forbidden` bloque toute inférence (locale, auto-hébergée ou cloud, y compris embeddings et probes).
  - Cohérence maintenue avec `aifm_relay` (`C14` Zero-Secret) et `local_pro` (`allow_external=false`, étendu aux nouveaux moteurs locaux `mlx`, `vllm`, `sglang`, `ramalama`, `localai`, `jan`).

### 5. Parité complète CLI / TUI / GUI / Web (ADR-15)

- `unleash-cli` (`provider.rs`), `unleash-tui`, `unleash-gui` / `unleash-gui-core`, `unleash-web` et `apps/gui-renderer` exposent de manière paritaire :
  - tous les presets fournisseurs (Google Gemini, Vertex, locaux modernes, auto-hébergés CA/mTLS, OpenRouter, Mistral, compatibles génériques),
  - la saisie libre d’ID de modèle et la sélection depuis le catalogue ou l’inventaire probé,
  - les réglages TLS privés (`ca_cert_file`, mTLS) et `max_inflight`,
  - les probes `connect` / `inventory` / `generation_probe`, l’affichage du placement attesté (`local_loopback` / `self_hosted_private` / `external_cloud`), des capacités et des diagnostics explicites (OOM, auth, CA TLS, modèle absent, quota).

## Conséquences et vérification

- Aucune rupture SQLite pre-V1 (`provider_profiles.provider_id` reste `TEXT` sans contrainte `CHECK` fermée ; les nouveaux champs de configuration TLS/mTLS/placement/en-têtes sont sérialisés dans `config_json` canonique avec `deny_unknown_fields`).
- Qualification attendue : fixtures SSE déterministes Google Gemini (texte, tool calls + `thoughtSignature`, structured output, `SAFETY`/`MAX_TOKENS`, flux coupé, `usageMetadata` avec `thoughtsTokenCount`, 401/429/500), tests transport HTTPS/CA privée/mTLS sur serveur `rustls` local éphémère, contre-tests secrets (`?key=` interdit), souveraineté fallback, `model_policy=forbidden`, anti-faux-local, et parité complète CLI/TUI/GUI/Web.
