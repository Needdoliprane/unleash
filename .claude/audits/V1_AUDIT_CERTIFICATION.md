# Rapport d'Audit Exhaustif V1 & Certification — OVPT Unleash (`g0025-v1-audit-ui-cert`)

> **TAMPON V1 : GO** — Certifié après audit zéro-confiance sur les 6 axes, remédiation test-first de 100 % des constats P0/P1, et **contre-audit indépendant complet Phase 2 100 % PASS** par `verifier-browser` (Rust Linux ARM64 2 364/2 364, Frontend 513/513 + 0 vulnérabilité `pnpm audit`, Supply Chain `cargo deny`/SBOM/dossier `0 errors`, stack live reconstruite + E2E durcis 9/9 + 4/4 + `ovtp-ops` 10/10, et inspection visuelle réelle de 50 captures navigateur APRÈS).

---

## 1. Verdict Exécutif — TAMPON V1

| Champ | Valeur |
| --- | --- |
| **Verdict global** | **`TAMPON V1 : GO`** (**0 P0 restant, 0 P1 restant**) |
| **Sign-off indépendant Phase 2** | `verifier-browser` (#43, `2026-12-09T18:17:40+01:00`) — **100 % PASS** + revue visuelle directe par `coordinator` (#44) sur 8 captures clés APRÈS (`01_rbac_viewer_rejected`, `02_chat` desktop+mobile, `03_overview_desktop_full`, `13_settings_desktop_full`, `19_settings_budgets`, `22_overview_dark_mode`, `14_command_palette`) |
| **Goal & branche** | `g0025-v1-audit-ui-cert` (`goal/g0025-v1-audit-ui-cert`) |
| **Worktree isolé** | `.claude/worktrees/g0025-v1-audit-ui-cert` |
| **SHA de départ (`dev`)** | `8aad71dc5c778a646cd39859a7bf54a72de726bd` (`dev@8aad71dc`) |
| **Date de certification (ISO-8601)** | `2026-12-09T18:18:00+01:00` (`2026-12-09T17:18:00Z`) |
| **Binaires Linux ARM64 release qualifiés** | `unleash` (`sha256:827f6f1c…`, 16M) · `unleashd` (`sha256:5e217c97…`, 48M) · `unleash-process-host` (`sha256:364150a1…`, 2.3M) · `unleash-agent-worker` (`sha256:52b63719…`, 984K) |
| **Périmètre parallèle intouché** | `.claude/worktrees/g0024-k8s-dev-qa` et `deploy/k8s/` (0 modification) |
| **Politique de test payant** | `UNLEASH_LIVE_TESTS=0` strict (0 appel modèle payant, 0 secret committé/affiché) |

---

## 2. Synthèse par Axe (Axes 1 à 6)

| Axe | Périmètre | Auditeur / Auteur | Constats initiaux | Remédiation | Verdict Contre-Audit Phase 2 |
| --- | --- | --- | --- | --- | --- |
| **Axe 1** | Sécurité zéro compromis (`INV-032`, `INV-052`, `unleash-web` BFF, souveraineté `ADR-11/17/28`, `ActionBroker ↔ GuardPort`) | `sec-auditor` | 1 P0 (`F-SEC-01`), 4 P1 (`F-SEC-02..05`), 1 P2 (`F-SEC-06`) + `P0-UI-01/02`, `F-OPS-01` | **100 % CORRIGÉ** (353 tests crates sécurité PASS) | **PASS** (workspace 2 364/2 364, `E2E-01..09` 9/9, live `413` `Connection: close`, `403` HTML OVPT) |
| **Axe 2** | Fonctionnalités, fournisseurs étendus (`ADR-28`), parité CLI/TUI/GUI/Web (58 `PAR-…`, 204 IPC) | `func-resilience` + `sec-auditor` | 2 P0 (`F-FUNC-01`, `F-FUNC-02`), 1 P1 (`F-FUNC-03`), 1 P2 (`F-FUNC-04`) | **100 % CORRIGÉ** (P0/P1 résolus ; 2 frontières V1 fail-closed documentées) | **PASS** (204/204 IPC, 1 176 tests daemon/store/client/gui-core + 218 `model-router`, `E2E-10..13` 4/4) |
| **Axe 3** | Robustesse & résilience (chaos testing réel `SIGKILL`, `Last-Event-ID`, pannes amont, plafonds, zombies) | `func-resilience` + `sec-auditor` | 1 P0 (`F-RES-01`), 3 P1 (`F-RES-02`, `F-RES-03`, `F-RES-04`), `CHAOS-4c` PASS (`285 ms`) | **100 % CORRIGÉ** (deadlock Ollama, UDS stale, zombies `<defunct>`, `413` clos) | **PASS** (tests de régression workspace + `E2E-11` `Last-Event-ID` incrémental + `F-SEC-05` live) |
| **Axe 4** | Refonte & polissage UI/UX 2026 (`apps/gui-renderer`, Tailwind v4, `lucide-react`, `recharts`, WCAG 2.2 AA, zéro UUID) | `ui-2026` + `sec-auditor` | 3 P0 (`P0-UI-01..03`), 2 P1 (`P1-UI-04..05`) sur 51 captures AVANT + 3 retouches CSS Phase 2 (#41) | **100 % CORRIGÉ** (itération #21 puis polish #42 sur les 3 pixels rejetés en #41) | **PASS** (64/64 suites, 513/513 tests, 0 warn, 0 vuln `pnpm audit`, 50 captures APRÈS validées 5/5 critères `ovtp-ui-2026`) |
| **Axe 5** | Soudures inter-produits (`ovtp-ops`, `ai-guard`, `ovpt-aifm`, `ovpt-hector`), Day-0/Day-2 & Supply Chain | `scribe-seams` | `ovtp-ops` 10/10, `ovpt-aifm`/`ovpt-hector` 1:1, 1 P1 (`F-SC-01`), 2 P2 (`F-OPS-01`, `F-SC-02`) | **100 % CORRIGÉ** (`F-SC-01` 0 vuln, SBOM 1 209 composants, `F-OPS-01` 0 warn Nginx, `deploy/web/README.md` Day-0/Day-2) | **PASS** (`cargo deny` OK, `generate_sbom.py --check` OK, `validate.py` 0 errors, `ovtp-ops` 10/10, 0 warn Nginx live) |
| **Axe 6** | Chasse aux faux verts & faux câblages (`crates/`, `apps/gui-renderer/src/`, `tools/e2e/`) | `scribe-seams` + `func-resilience` | 0 stub/panic/TODO prod Rust/TS ; 2 P1 (`F-FV-01`, `F-FV-02`), 2 P2 (`F-FV-03`, `F-FV-04`) | **100 % CORRIGÉ** (tautologies/replis E2E éliminés, `tracing::warn!` backup/restore) | **PASS** (`run_ovtp_ops_e2e.py` 9/9 + `run_business_and_modes_e2e.py` 4/4 durcis PASS en live, 37/37 tests `tools`) |

---

## 3. Registre Complet Constats → Correctifs → Preuves de Contre-Audit

### 3.1 Bloquants P0 (7/7 corrigés test-first & contre-audités PASS)

| ID | Axe | Constat exact (`fichier:ligne`) & impact | Correctif appliqué & propriétaire | Preuve de régression & Contre-Audit Phase 2 |
| --- | --- | --- | --- | --- |
| **F-SEC-01** | 1 & 5 | `crates/unleash-guard-adapter/src/adapter.rs:562-588,1498,1566`, `crates/unleash-action-broker/src/broker.rs:2359,3362-3411`, `crates/unleash-daemon/src/guard_runtime.rs:624-628` — En-tête `x-unleash-guard-mapping-profile` absent (downgrade silencieux vers `NoneAccepted` côté vrai `ai-guard`), rejet des `constraints` `unleash.approval_v1.request` sur `RequireApproval`, synthèse locale divergente d'`approval_digest`, et `.allow_approval_v1(true)` non activé côté daemon. | `sec-auditor` (`unleash-guard-adapter` + `unleash-action-broker`) + `func-resilience` (`guard_runtime.rs`) : émission de `x-unleash-guard-mapping-profile`, validation du contrat signé `unleash.approval_v1.request`, cache et propagation canonique de `phase1_approval_digest` (`GuardPort::lookup_approval_correlation`), activation `CONTRACT_VERSION_V1_1` + `allow_approval_v1(true)` uniquement pour `approval_v1` avec `supports_remote_approval`. | `t_adr25_sec01_approval_v1_header_and_signed_correlation_constraint`, `t_adr25_sec01_broker_propagates_ai_guard_canonical_approval_digest_in_phase2`, `t_sec01_guard_runtime_enables_v1_1_and_approval_v1_only_for_async_approval_profile` — **PASS Phase 2 (Linux ARM64 workspace 2 364/2 364)**. |
| **F-RES-01** | 3 | `crates/unleash-model-router/src/{ollama_transport.rs:669,681,741,833-839, inventory_transport/http.rs:38-40}` — Refus de connexion, HTTP `404`/`500`/OOM et `OllamaOutcome::Failed` classés en `OutcomeUnknown`, verrouillant définitivement `capacity_reservations.state = 'reconciling'` et provoquant un deadlock permanent de toutes les conversations suivantes (prouvé en chaos live). | `sec-auditor` (`unleash-model-router`) + `func-resilience` (`conversation_turns/lifecycle.rs`) : classification en `ActionExecutionFailure::ConfirmedFailureNoEffect` (`ActionState::ObservedFailure`, libération immédiate des réservations/baux), en réservant strictement `OutcomeUnknown` aux timeouts et déconnexions/troncatures post-écriture. | `t_f_res_01_ollama_http_404_500_and_failed_ndjson_confirm_no_effect` — **PASS Phase 2 (Linux ARM64 workspace 2 364/2 364)**. |
| **F-FUNC-01** | 2 | `crates/unleash-model-router/src/{probe_transport.rs:122,125, probe_transport/exchange.rs:104-117}` + `crates/unleash-daemon/src/provider_probe_generation_service/decision.rs` — Sondes de génération distantes rejetées pré-réseau pour Google Gemini (`.../v1beta/models/<model>:streamGenerateContent?alt=sse`) et OpenRouter (`/api/v1/chat/completions`), et `CustomHeader` écrasé par `Authorization`. | `sec-auditor` + `func-resilience` : préfixes sûrs (anti-`..`/userinfo/fragment), autorisation stricte de `?alt=sse` sur Gemini (en bloquant `?key=`/`?api_key=`/`?token=`/`?secret=` pré-réseau), ajout de `FrozenProbeRequest::with_custom_auth_header` câblé depuis le daemon. | `t_f_func_01_*` — **PASS Phase 2 (Linux ARM64 workspace 2 364/2 364)**. |
| **F-FUNC-02** | 2 | `crates/unleash-model-router/src/conversation_transport/{mod.rs,remote.rs,decoder.rs}` + `crates/unleash-daemon/src/conversation_service.rs` — Fournisseurs `ADR-28` incapables d'exécuter `SendHumanMessage` : absence de `ConversationDialect::GoogleGeminiNative`, rejet `/api/v1/chat/completions`, absence de `ProviderTlsConfig` (CA privée/mTLS) et de `CustomHeader`. | `sec-auditor` + `func-resilience` : ajout `ConversationDialect::GoogleGeminiNative` (`x-goog-api-key`, SSE `GeminiStream`), préfixes sûrs OpenRouter, builders `with_custom_auth_header`, `with_bearer_auth` (Vertex AI) et `with_tls_config` (rustls CA/mTLS, zéro bypass) câblés end-to-end dans `conversation_service.rs`. | `t_f_func_02_*` + `t_func_02_prepare_remote_request_supports_gemini_openrouter_and_custom_header_tls` — **PASS Phase 2 (Linux ARM64 workspace 2 364/2 364)**. |
| **P0-UI-01** | 4 & 1 | `crates/unleash-web/src/auth/oidc.rs:392` + `apps/gui-renderer/src/components/TopBar.tsx` — UUID brut `oidc:<sub-uuid>` affiché dans la barre supérieure sur tous les écrans authentifiés (prouvé sur 51 captures AVANT). | `sec-auditor` (`display_name: Option<String>` depuis OIDC `name -> preferred_username -> email` ou username dans `WebAuthStatus`, `actor_label` préservé pour l'audit/E2E) + `ui-2026` (`HumanUserChip` + `TechnicalDetails` replié avec `Copier l'ID`, 0 UUID sur surfaces principales). | **PASS Phase 2** : `unleash-web` 34/34 + `vitest` 513/513 + **50/50 captures APRÈS** confirmant `OU Opérateur Unleash` dans la TopBar et **0 UUID brut** sur toutes les surfaces primaires. |
| **P0-UI-02** | 4 & 1 | `crates/unleash-web/src/server.rs` — Rejet OIDC RBAC `403` (`unleash-viewer`) rendait du JSON brut non stylé dans le navigateur (`before/01_rbac_viewer_rejected_desktop_1440x900.png`). | `sec-auditor` (`unleash-web`) : page d'erreur HTML OVPT stylée sur `/api/v1/auth/oidc/callback` quand `Accept` préfère `text/html` (statut 403/401 conservé, CSP stricte épinglée par hash sans JS inline, bouton `Retour à la connexion`) tout en conservant le JSON pour les clients API/E2E. | **PASS Phase 2** : `t_adr27_sec03_and_ui02_*` + capture réelle `after/01_rbac_viewer_rejected_desktop_1440x900.png` (`403 · Accès refusé` stylé OVPT, 0 cookie, `authenticated: false`). |
| **P0-UI-03** | 4 | `apps/gui-renderer` — 0 graphique (`charts: 0`) sur les 13 espaces, pile CSS/HTML datée (sans Tailwind v4 / `lucide-react` / `recharts`), `<meter>` et formulaires HTML bruts, écrans `Activité` vides avec libellés debug. | `ui-2026` : migration vers Tailwind CSS v4 (`4.3.5`) + `lucide-react` (`1.89.0`) + `recharts` (`3.11.3`) (100 % bundlé hors-ligne, 0 CDN, 0 `<style>` inline), 5 graphiques métier WCAG 2.2 AA (`CapacityGaugeChart`, `OverviewActivityChart`, `BudgetAllocationChart`, `ProviderFleetChart`, `WorkflowRunFlowChart`), `PlacementBadge` & `TlsSecurityBadge`. | **PASS Phase 2** : 64/64 suites (513/513 tests) + **50 captures APRÈS** confirmant le rendu Recharts net en mode Clair & Sombre sous CSP stricte `style-src 'self'` avec **0 erreur CSP**. |

### 3.2 Majeurs P1 & Retouches Visuelles Phase 2 (100 % corrigés & contre-audités PASS)

| ID | Axe | Constat exact (`fichier:ligne`) | Correctif & propriétaire | Preuve Phase 2 |
| --- | --- | --- | --- | --- |
| **F-SEC-02** | 1 | `crates/unleash-web/src/{config.rs:550-560, server.rs:694-714}` — `auth_mode=none` (`allow_unauthenticated_remote=false`) contournable hors loopback via `X-Forwarded-For`/`Forwarded`/`X-Real-IP`. | `sec-auditor` : rejet fail-closed `403`, zéro cookie, refus des sessions actives si peer non-loopback ou en-têtes proxy présents. | **PASS** (`t_adr27_sec02_*`, workspace 2 364/2 364) |
| **F-SEC-03** | 1 | `crates/unleash-web/src/auth/oidc.rs:52-60,307-364` — Callback OIDC ignorait `iss` (RFC 9207) et échangeait le code avant validation. | `sec-auditor` : validation stricte RFC 9207 `iss` (discordant, dupliqué, ou manquant si annoncé) avant `exchange_code_for_tokens`. | **PASS** (`t_adr27_sec03_*`, `E2E-04` live) |
| **F-SEC-04** | 1 | `crates/unleash-web/src/auth/oidc.rs:191-198,1105-1147` — Client HTTP OIDC sans garde DNS anti-IMDS/SSRF ni `min_tls_version(TLS_1_2)` / `retry(never())`. | `sec-auditor` : `OidcDnsResolver` + blocage `169.254.169.254`/`fe80::`/`0.0.0.0`/`::`/multicast/broadcast + TLS 1.2+ + `retry(never())`. | **PASS** (workspace 2 364/2 364) |
| **F-SEC-05 / F-RES-04** | 1 & 3 | `crates/unleash-web/src/server.rs:1587-1623` — Réponse `413 Payload Too Large` sans `Connection: close` (provoquant `BrokenPipeError` client sur flux non drainé). | `sec-auditor` : ajout `Connection: close` conforme RFC 9112 §9.6. | **PASS** (`t_adr27_sec05_*` + probe live `>1 MiB` sur `unleash-web:7432` : `HTTP/1.1 413` + `connection: close`) |
| **F-FUNC-03** | 2 | `crates/unleash-daemon/src/conversation_service.rs:700-719`, `crates/unleash-store/src/conversation_turns/lifecycle.rs:328-335` — Tours échoués/inconnus persistaient `reason = "conversation_finished"`. | `func-resilience` : propagation de raisons fermées (`conversation_rate_limited`, `ProviderRefusal::reason()`, `conversation_{local,remote}_{provider_failed,outcome_unknown}`). | **PASS** (`t_func_03_*`, workspace 2 364/2 364) |
| **F-RES-02** | 3 | `crates/unleash-gui-core/src/state.rs:170-388`, `crates/unleash-client` — Socket UDS stale mis en cache après restart `unleashd` causait un `503` sur 1re lecture et un faux `504 CommandOutcomeUnknown` sur 1re commande. | `func-resilience` : sonde non-bloquante `is_peer_closed()` avant dispatch + reconnexion transparente unique sur lectures pures (`INV-026` préservé sur déconnexion en plein vol). | **PASS** (`t_resilience_f_res_02_*`, workspace 2 364/2 364) |
| **F-RES-03** | 3 | `crates/unleash-daemon/src/terminal_service.rs:1224` — Enfants `unleash-process-host` crashés restaient zombies `<defunct>` jusqu'au spawn suivant. | `func-resilience` : récolte non-bloquante `reap_exited_terminal_children` + ring buffer 64 entrées sur `SIGCHLD`, tick 500ms, arrêt et listing. | **PASS** (`t_resilience_f_res_03_*`, workspace 2 364/2 364) |
| **P1-UI-04** | 4 | `apps/gui-renderer` — `GET /favicon.ico -> 404` + `POST /api/v1/query/BrowseResources -> 403` automatique sur `Connaissances` sans connecteur. | `ui-2026` : `public/favicon.{svg,ico}` hors-ligne + `BrowseResources` gaté derrière la disclosure `Documents connectés`. | **PASS Phase 2** (`GET /favicon.{svg,ico}` 200, **0 erreur console/HTTP/CSP** sur 50 vues) |
| **P1-UI-05 (+ rejet visuel #41)** | 4 | TopBar mobile 6 lignes (~320px), sidebar coupée à 900px, rail Inspecteur 260px fixe, puis 3 défauts capturés sur la 1re passe visuelle APRÈS (#41 : bouton `Historique` empilé verticalement, TopBar desktop `1440px` coupant `État Git inconn / u` et `⌘K`, padding gauche mobile `h2` + axe Y `BudgetAllocationChart`). | `ui-2026` (#21 + retouches chirurgicales #42 dans `chat.css`, `ui2026.css`, `dashboard.css`, `BudgetAllocationChart.tsx`) : `[||] Historique` horizontal, TopBar desktop mono-ligne `65px`, TopBar mobile compacte `160px`, marges mobiles `16px` homogènes, sidebar pleine hauteur, tiroir Inspecteur flottant. | **PASS Phase 2 (#43)** : vérifié visuellement pixel par pixel sur les **50 PNGs APRÈS**, `0px` overflow horizontal |
| **F-SC-01** | 5 | `apps/gui-renderer/pnpm-lock.yaml` — 4 vulnérabilités `pnpm audit` devDeps (`cross-spawn` 1 critical + 2 high via `eslint`, `minimatch` 1 low via `typescript-eslint`). | `ui-2026` (`pnpm.overrides`) + `scribe-seams` (régénération SBOM `1 209` composants & `THIRD-PARTY-LICENSES`). | **PASS Phase 2** (`pnpm audit` **0 vulnérabilité**, `generate_sbom.py --check` **PASS**, 0 licence copyleft) |
| **F-FV-01** | 6 | `tools/e2e/run_business_and_modes_e2e.py:152` — Assertion tautologique `... or seed_json` passant sur tout JSON non vide. | `scribe-seams` : assertions strictes sur `dataset == "unleash-dev-seed-v1"`, `mode`, `steps >= 1`, `fixture.commit`. | **PASS Phase 2** (`run_business_and_modes_e2e.py` 4/4 PASS sur stack release) |
| **F-FV-02** | 6 | `tools/e2e/run_business_and_modes_e2e.py:333-354` — Test `Last-Event-ID` acceptait `snapshot_loaded`/`resync_required` sans prouver l'événement incrémental. | `scribe-seams` : parsing JSON SSE strict, interdiction du repli `snapshot_loaded`, preuve de l'événement incrémental `CreateProject` (`seq` croissant). | **PASS Phase 2** (`run_business_and_modes_e2e.py` 4/4 PASS sur stack release) |

### 3.3 Améliorations P2, P3 & P4 — 100 % Soldées (`g0026-p2-p3-p4-polish`)

| ID | Axe | Constat | Résolution / Statut |
| --- | --- | --- | --- |
| **F-SEC-06** | 1 | Durcissements `local_pro.rs`, `tls.rs`, `aifm_relay.rs`, `guard-adapter/config.rs`, `deploy/web/{nginx,haproxy}` (`Forwarded`/`X-Forwarded-Email`, TLS 1.2+, SSRF IMDS). | **CORRIGÉ & PASS Phase 2** (`sec-auditor`, #26 / #43). |
| **F-OPS-01** | 5 | Warnings Nginx `an upstream response is buffered to a temporary file` sur `location /`. | **CORRIGÉ & PASS Phase 2** (`proxy_buffer_size 16k; proxy_buffers 16 64k;` + guide Day-2 `deploy/web/README.md` ; **0 warning** observé dans les logs live `unleash-proxy`). |
| **F-FV-03** | 6 | `E2E-07` sans vérification de livraison SSE `CreateProject`, `E2E-09` sans logs `unleashd`, en-têtes SPDX manquants sur 2 scripts `tools/e2e/`. | **CORRIGÉ & PASS Phase 2** (`scribe-seams`, #15 ; `run_ovtp_ops_e2e.py` **9/9 PASS** sur stack release). |
| **F-FV-04** | 6 | Erreurs silencieuses sans log dans `unleash-store/src/restore.rs:1058-1084` et `unleash-daemon/src/backup_service.rs:710`. | **CORRIGÉ & PASS Phase 2** (`func-resilience`, #33 : `tracing::warn!` explicites). |
| **F-FUNC-04a** | 2 | Sonde passive `TestProviderProfile(phase=Inventory)` limitée à Ollama `/api/tags`. | **CORRIGÉ & PASS (`g0026-p2-p3-p4-polish`, `rust-p2` #66 / `qa-p2` #73)** : étendue dans `unleash-{protocol,model-router,store,daemon}` à OpenAI-compat local/auto-hébergé/cloud (`.../v1/models`, OpenRouter `/api/v1/models`, `ProviderTlsConfig` CA PEM/mTLS, anti-IMDS/SSRF, `SecretRef` Bearer/`CustomHeader`/`None` auto-hébergé) et Google Gemini natif (`/v1beta/models` strictement via en-tête `x-goog-api-key`, zéro `?key=`), souveraineté `model_policy=forbidden`/`local_only` & Ollama `/api/tags` préservés (`inventory_transport::extended::tests` 5/5 + `t_f_func_04a_extended_inventory` PASS, `ts-rs` **0 drift**). |
| **F-FUNC-04b** | 2 & 3 | Absence d'initialisation `tracing` par défaut sur `unleashd`/`unleash`. | **CORRIGÉ & PASS (`g0026-p2-p3-p4-polish`, `rust-p2` #66 / `qa-p2` #73)** : subscriber `StderrTracingSubscriber` zéro-dépendance dans `unleash-platform::logging` (`stderr` uniquement, respect `RUST_LOG`, rédaction `INV-052` intégrée, zéro ajout `Cargo.toml`/`Cargo.lock`), câblé dans `unleashd` (défaut `info`, logs démarrage/store/prêt/arrêt zéro secret) et `unleash` (défaut `warn`, `info` sur `web serve`, `stdout` `--json` pur) ; vérifié en tests (`logging::tests` 3/3, `t_f_func_04b_{tracing_stderr,cli_tracing}`) et en live (`docker logs unleash-ovtp-ops-unleashd-1` : `stdout` vide, 3 lignes `INFO` UTC ISO-8601 sur `stderr`, **0 fuite de secret** pré/post-E2E). |
| **F-SC-02** | 5 | Couverture SPDX source incomplète (`610/1190` fichiers historiques sans en-tête individuel). | **CORRIGÉ & PASS (`g0026-p2-p3-p4-polish`, `rust-p2` #66 + `ui-p3` #58 / `qa-p2` #73)** : `SPDX-License-Identifier: Apache-2.0` ajouté sur les `552` fichiers manquants (`crates/`, `tools/design-package/`) et `22` TS/TSX (`apps/gui-renderer/src/`) → `python3 -B tools/generate_sbom.py --check-spdx` **100 % PASS (`1212/1212`, 0 manquant)**. |
| **P3-UI-01..03 & P4-UI-04** | 4 | Polissage visuel post-V1 (`BudgetAllocationChart` labels 1 ligne, chevron unique `TechnicalDetails`, TopBar `1440px` lisible sans bruit `État Git inconnu`, contraste Dark mode de la jauge radiale). | **CORRIGÉ & PASS (`g0026-p2-p3-p4-polish`, `ui-p3` #58 / `qa-p2` #73 + revue `coordinator` #74)** : Frontend 64/64 suites / 513/513 tests (0 warn, 0 vuln), **50 captures `screenshots/after-p3/`** 0 défaut (`OVPT Plateforme V1` & `Racine du projet` non tronqués, `Critique (90 %)` sur 1 ligne, chevron unique `> Détails techniques`, piste Dark mode `#2b3028` nette, 0 erreur console/HTTP/CSP, 0px overflow). |

---

## 4. Frontières V1 Fail-Closed Explicitement Documentées (Zéro Illusion)

1. **Sondes de génération HTTPS distantes sans authentification** : `ProviderAuthentication::None` fonctionne de bout en bout pour les profils et conversations `SelfHostedPrivate` (`vLLM`, `SGLang`, `TGI`, `LiteLLM`, `AifmRelay`), tandis que les sondes de génération distantes exigent un `SecretRef` ou `CustomHeader` conformément au contrat fermé `unleash-protocol::RemoteProbeRequestBinding.secret_ref_digest` (refus fail-closed explicite, zéro panique).
2. **Moteurs locaux OpenAI-compat hors Ollama en chat daemon `LocalOnly` loopback HTTP** : les 9 moteurs locaux (`ollama`, `llama_cpp`, `lmstudio`, `mlx`, `vllm_local`, `sglang_local`, `ramalama`, `localai`, `jan`) sont pris en charge dans `Hector Local Pro` (`unleash-model-router/src/local_pro.rs`) ainsi qu'en HTTPS `SelfHostedPrivate`, tandis que le chat daemon `LocalOnly` en HTTP loopback exige l'attestation OS-peer Ollama (`/api/show` selon `local-models.md`) et refuse fail-closed (`inference_locality_unknown`, zéro repli cloud silencieux) les serveurs loopback OpenAI-compat non attestés.
3. **Intégrations inter-produits (lecture seule vérifiée)** :
   - **`ovtp-ops`** (`https://sso.ovpt.test:18440`) : **10/10 PASS** (`scripts/verify.py`), isolation cryptographique RS256 entre les 4 realms (`ai-guard`, `unleash`, `aifm`, `hector`).
   - **`ai-guard`** (`main@96343e62`) : schémas JSON v1/v1.1 + 6 vecteurs RFC 8785 JCS+HMAC alignés, correction `F-SEC-01` appliquée (`x-unleash-guard-mapping-profile` + `unleash.approval_v1.request` + `phase1_approval_digest`).
   - **`ovpt-aifm`** (`integration/private-preview@a154c930`) : 9/9 routes `worker-missions.v2` alignées (preuve live mTLS `g0023`, aucun changement de schéma filaire depuis).
   - **`ovpt-hector`** (`integration/first-mission@86622689`) : alignement 1:1 sur `POST /v1/account/personal-workers/pairings/claim` (`allow_external=false`, `Cache-Control: no-store`, Ed25519 X.509v3 + PKCS#8, CLI `unleash worker pair`).
   - **Autonomie Apache-2.0** : **100 % préservée** (`unleash-aifm-bootstrap` uniquement en `[dev-dependencies]` côté `unleash-daemon`, zéro dépendance NATS/PostgreSQL dans les crates cœur).

---

## 5. Preuves de Contre-Audit Indépendant Phase 2 & Captures AVANT / APRÈS

### 5.1 Matrice des Gates Indépendantes (`verifier-browser`, #43)

| Gate | Commande exacte exécutée | Statut | Sortie réelle observée |
| --- | --- | --- | --- |
| **Frontend complet** | `pnpm format:check && pnpm lint && pnpm typecheck && pnpm audit && pnpm test && pnpm build` (SSD APFS, 0 diff vs worktree, post-#42) | **PASS** | `format:check` OK, `lint` 0 error / 0 warning, `tsc --noEmit` OK, `pnpm audit` **0 vulnérabilité**, `vitest` **64/64 suites, 513/513 tests PASS**, `vite build` OK (0 CDN, `favicon.{svg,ico}`) |
| **Rust `fmt`** | `cargo +1.94.1 fmt --all -- --check` (`unleash-bench-m4b-20261125`) | **PASS** | 0 diff |
| **Rust `clippy`** | `cargo +1.94.1 clippy --locked --workspace --all-targets --all-features -- -D warnings` | **PASS** | 0 error, 0 warning |
| **Rust `rustdoc`** | `RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --workspace --no-deps` | **PASS** | 0 warning |
| **Rust `test` workspace** | `TERM=xterm-256color UNLEASH_LIVE_TESTS=0 cargo +1.94.1 test --locked --workspace --all-features` | **PASS** | **315 suites, 2 364 passed, 0 failed, 103 ignored** |
| **Binaires release Linux ARM64** | `cargo +1.94.1 build --release --locked --bin unleash --bin unleashd --bin unleash-process-host --bin unleash-agent-worker` | **PASS** | `unleash` `sha256:827f6f1c8a1a42bb978e9b87854d1db5b79ca32ac9a317bcb6a938e8b23c43b9` (16M) ; `unleashd` `sha256:5e217c97251a476e03b4deea8d3929c22622c323b5db6360cb189e5e8a18dab8` (48M) ; `unleash-process-host` `sha256:364150a15c4186da1ee282909dc497680e8c2f7c76ec5b5db660f8d981c4bb32` (2.3M) ; `unleash-agent-worker` `sha256:52b63719c5f2665061bf47c1e6b62bb723d1e2ddeb286c42c1fccd34e4889160` (984K) |
| **Supply Chain & SBOM** | `cargo deny --all-features check && python3 -B tools/generate_sbom.py --check` | **PASS** | `advisories ok, bans ok, licenses ok, sources ok` (`cargo-audit` absent localement ; RustSec vérifié par `cargo-deny`), SBOM `1 209` composants & `THIRD-PARTY-LICENSES` à jour |
| **Outillage & Dossier `.claude/`** | `python3 -B -m unittest discover -s tools && python3 -B tools/design-package/validate.py . && python3 -B tools/design-package/current_state.py --check .` | **PASS** | 37 tests OK (1 skipped) ; `validate.py` **0 errors** (1 warn optionnel `jsonschema`) ; `current-state.md` à jour |
| **Socle `ovtp-ops`** | `python3 /Volumes/personal_folder/ovtp-ops/scripts/verify.py` | **PASS** | **10/10 PASS** |
| **Live E2E Sécurité (durci)** | `python3 -B tools/e2e/run_ovtp_ops_e2e.py` (stack reconstruite `--profile release`) | **PASS** | **9/9 PASS** (`E2E-01`..`E2E-09`, incl. livraison SSE `CreateProject` + logs `unleashd`/`web`/`proxy` 0 fuite) |
| **Live E2E Métier & Modes (durci)** | `python3 -B tools/e2e/run_business_and_modes_e2e.py` (stack reconstruite `--profile release`) | **PASS** | **4/4 PASS** (`E2E-10`..`E2E-13`, incl. schéma strict `dev seed` + reprise incrémentale `Last-Event-ID`) |
| **Probes live `F-SEC-05`, `F-OPS-01`, `P0-UI-02`, favicons** | POST `>1 MiB` sur `unleash-web:7432`, logs `unleash-proxy`, navigateur `unleash-viewer`, `GET /favicon.{svg,ico}` | **PASS** | `HTTP/1.1 413` + `connection: close` ; **0** warning buffering Nginx ; page HTML OVPT `403 · Accès refusé` stylée ; favicons `200 OK` |
| **QA Visuelle Navigateur APRÈS** | Chrome Headless + Keycloak 26.8.2 OIDC PKCE S256 (`1440×900`, `768×1024`, `390×844` + Dark mode) — **50 PNGs inspectés visuellement** | **PASS (5/5 `ovtp-ui-2026`)** | **0 UUID brut / 0 JSON brut / 0 erreur JS console / 0 erreur HTTP 4xx-5xx / 0 erreur CSP / 0px overflow horizontal** ; TopBar `OU Opérateur Unleash` mono-ligne `65px` desktop & compacte `160px` mobile ; graphiques Recharts nets Clair & Sombre |

### 5.2 Inventaire des Captures Navigateur AVANT vs APRÈS

- **AVANT (51 PNGs — Verdict initial : REJECT)** :
  `/Users/louis/.gemini/antigravity/brain/12e27931-a073-4513-8f91-2f50e551363c/screenshots/before/`
  - Auth & RBAC : `00_login_{desktop,mobile}.png`, `01_rbac_viewer_rejected_desktop_1440x900.png` (JSON brut avant correctif)
  - 12 espaces × 3 viewports (`1440×900`, `768×1024`, `390×844`) : `02_chat`..`13_settings`, `03_overview_desktop_full.png`, `08_activity_desktop_full.png`
  - Vues avancées & thème sombre : `14_command_palette_desktop_1440x900.png`, `15_automations_desktop_1440x900.png`, `16`..`23`
- **APRÈS (50 PNGs — Verdict final : PASS 5/5 critères `ovtp-ui-2026`)** :
  `/Users/louis/.gemini/antigravity/brain/12e27931-a073-4513-8f91-2f50e551363c/screenshots/after/`
  - Auth & RBAC HTML OVPT : `00_login_desktop_1440x900.png`, `00_login_mobile_390x844.png`, `01_rbac_viewer_rejected_desktop_1440x900.png`
  - 12 espaces × 3 viewports (`1440×900`, `768×1024`, `390×844`) : `02_chat_*`, `03_overview_*` (incl. `desktop_full`), `04_workflows_*`, `05_conversations_*`, `06_agents_*`, `07_knowledge_*`, `08_activity_*` (incl. `desktop_full`), `09_reports_*`, `10_skills_*`, `11_connectors_*`, `12_workspaces_*`, `13_settings_*` (incl. `desktop_full`)
  - Vues avancées & thème sombre : `14_command_palette_desktop_1440x900.png`, `15_automations_desktop_1440x900.png`, `17_workflows_drafts_desktop_1440x900.png`, `18_settings_guard_desktop_1440x900.png`, `19_settings_budgets_desktop_1440x900.png`, `20_settings_system_desktop_1440x900.png`, `22_overview_dark_mode_desktop_1440x900.png`, `23_settings_models_dark_mode_desktop_1440x900.png`

### 5.3 Addendum `g0026-p2-p3-p4-polish` — Contre-Audit Indépendant Final (`qa-p2`, #73)

**Verdict post-polish `g0026` (`2026-12-09T21:36:26+01:00`)** : **0 P0 · 0 P1 · 0 P2 · 0 P3 · 0 P4 restant — 100 % PASS (`qa-p2` #73 + inspection visuelle directe `coordinator` #74)**.

| Gate `g0026` | Commande / périmètre | Statut | Sortie réelle vérifiée |
| --- | --- | --- | --- |
| **Rust workspace complet** | `fmt --check` + `clippy --locked --workspace --all-targets --all-features -- -D warnings` + `doc --locked --workspace --no-deps` (`-D warnings`) + `test --locked --workspace --all-features` + `build --release --locked` (4 binaires) | **PASS** | **318 suites, 2 375 passed, 0 failed, 103 ignored** (`UNLEASH_LIVE_TESTS=0`), 0 diff `fmt`, 0 warning `clippy`/`rustdoc`, 4 binaires release compilés |
| **Parité `ts-rs` & Frontend** | `git diff --exit-code apps/gui-renderer/src/generated{,-gui}` post-tests + `pnpm format:check/lint/typecheck/audit/test/build` | **PASS** | **`ts-rs` 0 drift** ; Frontend **64/64 suites, 513/513 tests**, 0 warn, 0 vuln `pnpm audit`, `vite build` 0 warn |
| **SPDX 100 %, SBOM, Supply Chain & Dossier** | `generate_sbom.py --check-spdx` + `--check` + `cargo deny --all-features check` + `unittest discover -s tools` + `validate.py .` | **PASS** | **SPDX `1212/1212` (0 manquant)** ; SBOM & licences OK ; `cargo deny` 4/4 OK ; `tools` 37 tests OK (1 skipped) ; dossier `0 errors` |
| **Stack live `unleash-ovtp-ops`, `unleashd` `stderr` & E2E** | `stage_ovtp_ops_stack.py --profile release` + `docker compose up --force-recreate --wait` + `docker logs unleashd` + `ovtp-ops/scripts/verify.py` + `run_ovtp_ops_e2e.py` + `run_business_and_modes_e2e.py` | **PASS** | 3/3 Healthy ; `unleashd` `stdout` vide + 3 lignes `INFO` UTC ISO-8601 sur `stderr` (**0 secret** pré/post-E2E `INV-052`) ; `ovtp-ops` ALL PASS ; `E2E-01..09` **9/9** ; `E2E-10..13` **4/4** |
| **QA Navigateur `after-p3/`** | 50 PNGs capturés sous `/Users/louis/.gemini/antigravity/brain/12e27931-a073-4513-8f91-2f50e551363c/screenshots/after-p3/` (7 obligatoires + 2 bonus inspectés) | **PASS** | **0 erreur console/page/HTTP/CSP, 0px overflow, 0 UUID brut** ; TopBar `1440px` sans troncature, `BudgetAllocationChart` 1 ligne, chevron unique `TechnicalDetails`, Dark mode `#2b3028` contrasté |

### 5.4 Addendum Wave 2 `g0028-ux-craft-redteam-e2e` — UX Intelligente, Red-Team Sécurité & Garantie E2E (`qa-v2` #120 & `coordinator` #121 — **PRODUCT A++**)

**Verdict Wave 2 (`2026-12-10T02:17:51+01:00`)** : **100 % PASS — PRODUCT A++** (`qa-v2` #120 contre-audit indépendant complet + revue visuelle directe `coordinator` #121 sur 6 captures phares `03`, `07`, `08`, `09`, `13`, `20` dans `/Users/louis/.gemini/antigravity/brain/12e27931-a073-4513-8f91-2f50e551363c/screenshots/after-v2/` ; **0 P0 · 0 P1 · 0 P2 · 0 défaut visuel restant**).

#### Scorecard Friction & Clics BEFORE (`#93`) → AFTER (`#120`) — Mission A (`@ux-craft`)

| Parcours critique | BEFORE (`dev@433428e4`, `#93`) | AFTER Wave 2 (`#120`, 25 PNGs `after-v2/`) | Gain mesuré |
| --- | --- | --- | --- |
| **Ajouter & tester un fournisseur + choisir un modèle** | `7–8+ clics` + saisie manuelle libre de l'ID modèle | **3 étapes guidées** (`ProviderSetupWizard`) + détection 1-clic auto-avance + `ModelCombobox` filtrable (badges `Détecté`/`Local`/`Outils`/`Vision`, fallback `Saisir un ID personnalisé` replié) | **−55 % clics, 0 saisie libre obligatoire** |
| **Changer de modèle en plein chat** | `4 clics` (aucun accès `⌘K`) | **2 clics** (`ChatModelPicker` inline) ou **`⌘K`** (`Changer de modèle…`) | **−50 % clics + clavier natif** |
| **Créer un workflow / automatisation** | `7–8+ clics` + édition JSON | **2 étapes guidées** (`WorkflowCreationWizard`, 4 modèles prêts à l'emploi) + **Dupliquer 1-clic** + **Exporter `.md`** | **−70 % clics, 0 JSON brut** |
| **Sauter vers Diff / Terminal / Garde** | `4–5 clics` entre espaces | **1 clic** depuis `Vue d'ensemble`, pastille TopBar **`Santé`** ou **`⌘K`** | **−75 % clics** |
| **Surfaces primaires & hygiène DOM** | `9 <pre>` JSON bruts, jargon interne (`daemon`/`IPC`/`PTY`/`AIFM`/`OIDC`), panneaux non adaptatifs web | **0 `<pre>` JSON brut** (`StructuredDetailModal`), **0 UUID / OIDC `sub`**, **0 jargon interne**, panneaux natifs cachés en mode web + `RemoteAccessWizard` + `AiLogicAssistModal` opt-in zéro-secret + `ModelCostComparisonChart` | **100 % humain, adaptatif & accessible** |

#### Garantie E2E Reproductible 100 % Live (`0` mock backend) — Mission B (`@e2e-playwright`)

- **Registre versionné** : [`apps/gui-renderer/e2e/interactive-coverage.json`](../../apps/gui-renderer/e2e/interactive-coverage.json) & [`apps/gui-renderer/e2e/interactive-coverage.md`](../../apps/gui-renderer/e2e/interactive-coverage.md) — **68/68** contrôles interactifs mappés et vérifiés verbatim sur les 5 specs (`01-auth-and-rbac`, `02-model-combobox-and-wizards`, `03-chat-and-quick-switch`, `04-spaces-health-terminals-ai-assist`, `05-clumsy-user-and-resilience`), `0` manquant, `0` mock backend (1 seule interruption SSE transitoire avec `route.fallback()`).
- **Commande reproductible unique** : `UNLEASH_LIVE_TESTS=0 pnpm test:e2e` (Chromium local hors-ligne, vrai OIDC PKCE S256 `ovtp-ops`, sidecar fixture modèle éphémère `--network=container:unleash-ovtp-ops-unleashd-1` 127.0.0.1 zéro egress, garde stricte 0 erreur JS/HTTP/CSP/overflow/UUID/jargon/secret navigateur + garde TopBar anti-chevauchement `1440×900`).
- **Preuve d'idempotence `×2` back-to-back (`@qa-v2`, #120)** : **Run #1 `15 passed (21.5s)`** puis **Run #2 `15 passed (20.9s)`** immédiatement après les 4 suites Python (`0` HTTP `429`, `4` flux OIDC/passe).

#### Matrice Red-Team Sécurité & Chaos (`RED → GREEN`) — Mission C (`@redteam-backend`)

| ID | Gravité | Vecteur / constat découvert | Remédiation test-first (`RED → GREEN`) & preuve |
| --- | --- | --- | --- |
| **RT-SEC-01** | **P1** | IP littérales IMDS/link-local (`169.254.169.254`, `[::ffff:169.254.169.254]`, `[fe80::1]`, `0.0.0.0`, `[::]`, multicast, `:0`) contournaient `reqwest::dns::Resolve` dans `unleash-model-router::tls` ; loopback littéral non bloqué hors test dans `discover_{openai,gemini}_models` ; `read_bounded_pem_file` sans contrôle explicite `..`/`.claude`. | Filtrage pré-réseau IP interdites + port `0` dans `validate_endpoint_url_for_placement`, garde loopback dans `discover_*`, rejet `..`/`.claude` (`INV-046`) dans `read_bounded_pem_file` (`redteam_sovereignty_and_redirects` **5/5 PASS**). |
| **RT-SEC-02** | **P1** | En-têtes proxy-spoofing (`X-Forwarded-*`, `X-Real-IP`, `Forwarded`, `Via`) et hop-by-hop (`Upgrade`, `TE`, `Trailer`, `Keep-Alive`) acceptés dans `extra_headers` (`unleash-protocol` + `tls::build_provider_http_client`). | Export `unleash_protocol::is_forbidden_extra_header_name` étendu (secrets, auth, framing, hop-by-hop, proxy) et appliqué uniformément dans `tls.rs` (`redteam_sovereignty_and_redirects` **5/5 PASS**). |
| **RT-SEC-03** | **P1** | `unleash-aifm-bootstrap` (`wire_v2.rs`, `config.rs`, `client.rs`, `pair.rs`) acceptait les IP littérales IMDS/link-local/`:0` et n'imposait pas `.min_tls_version(TLS_1_2)` ni résolveur DNS anti-IMDS. | Rejet IP interdites/`:0` dans `validate_strict_https_endpoint_url` & `normalize_strict_https_origin` ; ajout `.min_tls_version(TLS_1_2)` + `AifmBootstrapDnsResolver` sur `AifmHttpClient` & `build_outbound_pairing_client` (`redteam_bootstrap_ssrf` **1/1 PASS**). |
| **RT-SEC-04** | **P1** | Profils fournisseur révoqués/suspendus non exposés (`subject_status`) ni libellés `extra_headers` non-secrets dans `ListProviderProfiles`, et encore utilisables par `SendHumanMessage` et `SetPolicy(provider_probe_mandate)`. | Exposition rétro-compatible `subject_status?` & `extra_headers` (omis si vides, **0 drift `ts-rs`**, `t_f012_profile_service_ipc` **8/8 PASS**) + blocage fail-closed `ensure_subject_not_blocked_tx(SubjectKind::ProviderAccount)` (`t_redteam_revoked_profile_and_sovereignty` **1/1 PASS**). |
| **RT-SEC-05** | **P2** | URL Markdown avec antislash d'autorité (`https://evil.com\trusted.com`) acceptée par `sanitize_external_url` ; `extract_cookie` vulnérable aux cookies dupliqués conflictuels (`cookie-tossing`). | Rejet `\` dans `unleash-gui-core/src/markdown.rs` (`markdown` **2/2 PASS**) ; refus fail-closed (`None`) sur cookies dupliqués conflictuels/vides dans `unleash-web/src/security.rs` (`unleash-web` **36/36 PASS**). |
| **RT-01..RT-06** | **Live** | Matrice complète `unleash-web` (anon/viewer/operator/realms `aifm`/`hector`/`ai-guard`/Host/Origin/SFS/CSRF/ops interdites/traversée/0 TCP `unleashd`), XSS/`413 Connection: close`/IMDS/`model_policy=forbidden`, `302 Found -> sentinelle` (`hits == 0`) en `local_only` & sur tous transports (`ollama`/`openai`/`LocalPro`/`AifmRelay`/`GuardPort`/`OIDC`), burst SSE `8→9e 429`, `SIGKILL unleashd` mid-SSE (`WAL ok`, `0 zombie`, Keycloak coupé fail-closed), logout `401` + 0 fuite logs. | Suite permanente `tools/e2e/run_redteam_v2_e2e.py` (**6/6 PASS** en live, `UNLEASH_LIVE_TESTS=0`) + suites Rust (`redteam_guard_fail_closed` **1/1**, `redteam_injection_and_traversal` **2/2**, `oidc_pkce_jwks` **5/5**). |

| Gate Wave 2 (`qa-v2`, #120) | Commande / périmètre | Statut | Sortie réelle vérifiée |
| --- | --- | --- | --- |
| **Rust workspace complet** | `fmt --check` + `clippy --locked --workspace --all-targets --all-features -- -D warnings` + `doc --locked --workspace --no-deps` (`-D warnings`) + `test --locked --workspace --all-features` + `ts-rs` 0-drift + `cargo deny --all-features check` + 4 binaires `--release` | **PASS** | **323 suites, 2 388 passed, 0 failed, 103 ignored** (`UNLEASH_LIVE_TESTS=0`), `fmt`/`clippy`/`doc` 0 warn, **`ts-rs` 0 drift**, `cargo deny` 4/4 OK ; 4 binaires `--release` bit-à-bit (`unleash` `933dbda4…`, `unleashd` `f243ea5e…`, `process-host` `6677af2c…`, `agent-worker` `52b63719…`) |
| **Frontend complet** | `pnpm format:check && pnpm lint --max-warnings 0 && pnpm typecheck && pnpm audit && pnpm test && pnpm build` | **PASS** | **65/65 suites, 526/526 tests**, 0 warn, **0 vulnérabilité** `pnpm audit`, `vite build` OK |
| **SPDX, SBOM, Outils & Dossier** | `generate_sbom.py --check-spdx` + `--check` + `unittest discover -s tools` + `validate.py .` + `git diff dev -- deploy/k8s/` | **PASS** | **SPDX `1232/1232` (0 manquant)** ; SBOM `1 214` composants & `THIRD-PARTY-LICENSES` OK ; `tools` 37 tests OK (1 skipped) ; dossier **`0 errors`** ; 0 diff `deploy/k8s/` |
| **Série live continue 0-mock (6 suites d'affilée)** | `ovtp-ops/scripts/verify.py` + `run_ovtp_ops_e2e.py` + `run_business_and_modes_e2e.py` + `run_redteam_v2_e2e.py` + `UNLEASH_LIVE_TESTS=0 pnpm test:e2e` ×2 back-to-back | **PASS** | `ovtp-ops` **10/10** · `E2E-01..09` **9/9** · `E2E-10..13` **4/4** · `RT-01..06` **6/6** (`sentinel_hits=0`, `SIGKILL WAL ok`, 0 zombie, 0 TCP `unleashd`, 0 fuite) · **Playwright Run #1 `15/15 (21.5s)`** · **Playwright Run #2 `15/15 (20.9s)`** (0 HTTP 429, idempotence 100 %, `68/68` contrôles) |
| **QA Navigateur `after-v2/`** | **25/25 PNGs** inspectés visuellement (`1440×900` Clair/Sombre, `1280×800`, `768×1024`, `390×844` Clair/Sombre) sous `/Users/louis/.gemini/antigravity/brain/12e27931-a073-4513-8f91-2f50e551363c/screenshots/after-v2/` (+ 6 captures phares validées par `coordinator` #121) | **PASS** | **0 overlap TopBar** (`+16px`/`+12px`), **0 erreur console/page/HTTP/CSP**, **0px overflow**, **0 UUID brut**, **0 `<pre>` JSON brut**, **0 champ texte libre de modèle**, **0 jargon interne** |

---

## 6. Guide de recette — Louis en 15 minutes

Ce guide permet à Louis de vérifier personnellement l'ensemble du produit certifié (sécurité SSO, nouvelle interface 2026, graphiques, zéro UUID, fonctionnalités métier et résilience) en 15 minutes chrono, sans aucune dépense API payante (`UNLEASH_LIVE_TESTS=0`).

### Étape 1 — Contrôle du socle & de la stack live (2 min)

```sh
# 1. Socle Keycloak mutualisé ovtp-ops (attendu : 10/10 PASS)
python3 /Volumes/personal_folder/ovtp-ops/scripts/verify.py

# 2. Santé des 3 conteneurs Unleash (unleashd en network_mode=none, zéro port TCP)
docker ps --filter 'name=unleash-ovtp-ops' --format 'table {{.Names}}\t{{.Status}}\t{{.Ports}}'
docker inspect -f '{{.HostConfig.NetworkMode}}' unleash-ovtp-ops-unleashd-1   # attendu : none
```

### Étape 2 — Campagnes E2E automatisées durcies (3 min)

```sh
# Depuis la racine du worktree (ou de dev après intégration)
python3 -B tools/e2e/run_ovtp_ops_e2e.py             # attendu : 9/9 PASS (incl. SSE CreateProject réel & logs 0 secret)
python3 -B tools/e2e/run_business_and_modes_e2e.py   # attendu : 4/4 PASS (incl. dev seed, workflow v1.1, Last-Event-ID, OTP & Argon2id)
python3 -B tools/e2e/run_redteam_v2_e2e.py           # attendu : 6/6 PASS (matrice d'accès, XSS/413/IMDS, 302 anti-redirect, burst SSE 429, SIGKILL WAL)
# Depuis le cache SSD APFS (apps/gui-renderer) :
UNLEASH_LIVE_TESTS=0 pnpm test:e2e                   # attendu : 15/15 PASS (68 contrôles interactifs en live sans mocks)
```

### Étape 3 — Visite guidée Navigateur & UI 2026 en conditions réelles (6 min)

**Pré-requis poste local** : vérifier `127.0.0.1 sso.ovpt.test` dans `/etc/hosts` et la confiance TLS locale sur `/Volumes/personal_folder/ovtp-ops/.state/public/ca.crt` + `/tmp/unleash-e2e-certs/proxy.crt`. Les comptes de test (`unleash-operator` et `unleash-viewer`) sont disponibles dans `/Volumes/personal_folder/ovtp-ops/.state/clients/unleash/handoff.json` (aucun mot de passe reproduit ici conformément à `INV-052`).

Ouvrir **`https://unleash.ovpt.localhost:17432`** :

1. **Écran de connexion SSO** : vérifier le design épuré 2026, le `favicon` d'onglet, et `0` erreur dans DevTools Console / Network (ni 404 ni 403 ni CSP).
2. **Contrôle RBAC `403` (`unleash-viewer`)** : se connecter avec `unleash-viewer` → vérifier la **page HTML OVPT `403 · Accès refusé` stylée** (zéro JSON brut) avec bouton `Retour à la connexion`, et confirmer dans DevTools Application → Cookies qu'aucun cookie `__Host-unleash_session` n'est émis.
3. **Connexion opérateur (`unleash-operator`), Pastille `Santé` & Espace `Chat`** : se reconnecter en `unleash-operator` → vérifier dans la TopBar mono-ligne (`65px`, zéro chevauchement) la pastille humaine **`OU Opérateur Unleash`** (zéro UUID brut), cliquer la pastille globale **`Santé`** (popover Unleash / Garde / Modèles avec sauts directs), et dans `Chat` tester le sélecteur rapide de modèle en **2 clics** (`ChatModelPicker`) ainsi que **`Exporter .md`** hors-ligne.
4. **Vue d'ensemble (`Overview`) & graphiques Recharts** : vérifier la jauge de capacité d'admission (`5/50`), les sauts 1-clic (Diff / Terminal / Garde), le graphique d'activité Recharts, la barre latérale sombre pleine hauteur et l'Inspecteur en tiroir latéral replié.
5. **Réglages → Modèles IA (`ProviderSetupWizard` + `ModelCombobox` + `ModelCostComparisonChart`)** : cliquer **`+ Ajouter un fournisseur IA`** pour parcourir l'assistant guidé en 3 étapes (12 présets propres, détection 1-clic live remplissant `ModelCombobox` filtrable avec badges `Détecté`/`Local`/`Outils`/`Vision` et fallback `Saisir un ID personnalisé` replié), ouvrir **`Fiche complète`** (`StructuredDetailModal`, zéro JSON brut/UUID, `Source technique` repliée), tester **`Dupliquer`** 1-clic & **`Retirer`**, et contrôler le graphique comparatif coûts local (`0,00 $`) vs cloud.
6. **Réglages → Budgets & Système (`RemoteAccessWizard` + affichage adaptatif web)** : vérifier `BudgetAllocationChart` sur 1 ligne, vérifier que les boutons d'import coffre OS natif sont masqués en mode navigateur distant, et ouvrir **`Système & Sauvegardes`** pour consulter l'assistant **`Accès distant`** (statut HTTPS/SSO/SSE en direct).
7. **Workflows (`WorkflowCreationWizard` + `AiLogicAssistModal`) & Connaissances** : cliquer **`Nouveau workflow guidé`** (4 modèles prêts à l'emploi en 2 étapes sans JSON brut), tester **`Dupliquer`**, **`Exporter .md`** et le bouton opt-in **`Expliquer & corriger avec l'IA`** (badge Zéro-Secret, diff Avant/Après visuel, garde fail-closed `model_policy=forbidden`), puis ouvrir `Connaissances` (zéro `403 BrowseResources` automatique).
8. **Palette de commandes (`⌘K` / `Ctrl+K`), Thème Sombre (`Dark mode`) & Responsive (`768×1024` / `390×844`)** : ouvrir `⌘K` (tester `Changer de modèle…` + sauts directs), basculer en **mode Sombre** et re-contrôler `Overview` et `ModelCostComparisonChart`, puis passer DevTools en `768×1024` et `390×844` (pastille `Santé` distincte, marges `16px`, `0px` de débordement horizontal).

### Étape 4 — Hygiène Supply Chain, Logs & Mode Local Day-0 (4 min)

```sh
# 1. Vérifier 0 secret et 0 warning buffering dans les logs des 3 services (INV-052 / F-OPS-01)
docker logs unleash-ovtp-ops-unleashd-1
docker logs unleash-ovtp-ops-unleash-web-1
docker logs unleash-ovtp-ops-unleash-proxy-1

# 2. Vérifier Supply Chain, SBOM et dossier de conception
cargo deny --all-features check
python3 -B tools/generate_sbom.py --check
python3 -B tools/design-package/validate.py .
```

Pour un essai local **Day-0 sans Docker ni IdP**, suivre les 3 commandes de la section 0 de [`deploy/web/README.md`](../../deploy/web/README.md).
