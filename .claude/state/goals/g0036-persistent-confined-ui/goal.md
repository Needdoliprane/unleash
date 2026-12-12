# g0036-persistent-confined-ui — Profil Worker Persistant avec Web UI Confinée pour AI-Guard (Mandat 42)

- Statut : done
- Demandé : 2026-12-12T02:38:00+01:00 par l'utilisateur ; outil : Antigravity
- Branche : `goal/g0036-persistent-confined-ui` (fusionnée `--no-ff` dans `dev@d7879cd9`, supprimée) ; base : `dev@ea3021d1`
- Options : merge=oui, dry-run=non

## Objectif reformulé

Implémenter le profil opt-in **`persistent_confined_ui`** (`aifm.persistent-workspace.v1`, aligné 1:1 sur `ai-guard` Mandat 41 `src/api/ui_proxy.rs` & `src/aifm/persistent_workspaces.rs`) permettant d'exécuter `unleashd` + `unleash-web` en worker persistant confiné sous `readOnlyRootFilesystem: true` (`UID/GID 1000:1000`) avec :

1. **Lot 1 (`crates/unleash-web` + `crates/unleash-daemon/src/auth.rs`)** :
   - Profil `AuthMode::PersistentConfinedUi` (opt-in explicite, jamais par défaut), vérification cryptographique HMAC-SHA256 en temps constant des en-têtes `x-aiguard-*` (`aiguard.ui_proxy.identity.v1\0`), refus fail-closed (`401` sans signature / invalide / expirée, `403` mauvais `owner_principal_id` / `workspace_id` / `tenant_id`), imputation `aiguard:<owner>` côté daemon (`AUD-UNL-022`), CSRF sans cookie (`X-Unleash-CSRF` compatible avec le strip `Cookie`/`Set-Cookie` d'AI-Guard).
   - Préfixe inverse-proxy `UNLEASH_WEB_BASE_PATH` (`/ui-proxy/workspaces/<uuid>`) : routage transparent (préfixé ou strippé), réécriture CSP-safe (`base-uri 'none'`, `script-src 'self'`) de `index.html` + `<meta name="unleash-base-path">`, métadonnées `persistent_workspace` dans `/api/v1/auth/status`.
2. **Lot 2 (`crates/unleash-cli`, `deploy/k8s/Dockerfile`)** :
   - Sous-commande `unleash worker persistent-ui` et dispatch automatique `auto-entrypoint` lorsque `UNLEASH_MODE=persistent_confined_ui` (compatibilité 1:1 avec `build_docker_run_args` et `build_kubernetes_workspace_pod` d'`ai-guard`).
   - État SQLite `0700` dans `/workspace/.unleash-state` (`PRAGMA integrity_check` au boot), socket UDS `0600` dans `/tmp`, garde Zero-Secret (refus clés LLM dans env), **GuardPort v1.1 obligatoire `GuardRequired`** (refus `GuardOptional`/`BrokerOnly`), auto-configuration idempotente du profil Relais LLM AIFM C14, arrêt gracieux `SIGTERM` `< 3 s` (`WAL checkpoint` + arrêt enfants + exit `0`).
3. **Lot 3 (`apps/gui-renderer`)** :
   - Support complet `base: "./"` et `readWebBasePath()` sur tous les appels API, SSE et assets (0 URL codée en dur à `/`).
   - Bandeau discret **« Workspace persistant · Confiné par AI-Guard · Modèles via AIFM »** (label, santé GuardPort/C14, lien `Retour vers Hector / AIFM` validé `https://`) et masquage propre de la saisie de clés API locales (`« Modèles gérés par votre organisation via AIFM »`).
4. **Lot 4 (Qualification réelle, gates, OCI & intégration `dev`)** :
   - Tests Rust RED→GREEN (`unleash-web`, `unleash-cli` cycle complet `start → projet + /workspace/tache-x.txt + workflow → SIGTERM < 3s → resume → intégrité SQLite`), Vitest + Playwright Chromium réel sous préfixe `/ui-proxy/workspaces/<uuid>` (0 404, 0 console error, 0 CSP violation), gates complètes (`fmt`, `clippy -D warnings`, `doc -D warnings`, `cargo deny`, `validate.py`), CI `container-image.yml` (`0C/0H fixable` Docker Scout) + miroir Harbor DEV.

## Rattachement

Mandat 42 (`aifm.persistent-workspace.v1`, coordonné avec Mandats 41 `ai-guard`, 43 `ovpt-aifm`, 44 `ovpt-hector`) — Invariants : `INV-032`, `INV-046`, `INV-052`, `ADR-25`, `ADR-27`, `AUD-UNL-001/014/022`.

## Critères de terminé

- [x] Lot 1 : `unleash-web` mode `persistent_confined_ui`, HMAC `x-aiguard-*`, préfixe `UNLEASH_WEB_BASE_PATH`, imputation `aiguard:<owner>`.
- [x] Lot 2 : `unleash worker persistent-ui` + `Dockerfile` `auto-entrypoint`, `/workspace/.unleash-state` `0700` + `PRAGMA integrity_check`, `GuardRequired` v1.1, C14 auto-config, `SIGTERM < 3 s` + reprise intacte.
- [x] Lot 3 : `apps/gui-renderer` prefix-aware (`base: "./"` + `webBridge`), bandeau Workspace Persistant Confiné + `UNLEASH_RETURN_URL` `https://` + masquage clés API locales.
- [x] Lot 4 : Qualification réelle Rust + Vitest + Playwright sous préfixe proxy, gates workspace, merge `--no-ff` sur `dev@d7879cd9`, CI `ci.yml` (`48920378947`, 5/5 jobs `success`), CI `container-image` (`48920378868`, Docker Scout `0C/0H fixable`, `docker.io/dolicorp/unleash:sha-d7879cd9@sha256:fd362265…`) + miroir Harbor DEV bit-à-bit.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T0 | Recon contrat `ai-guard` (`ui_proxy.rs`, `persistent_workspaces.rs`), branche & `HANDOFF.md` | `.claude/state/goals/g0036-*/`, `HANDOFF.md` | — | `coordinator` | `frontier` | Branche `goal/g0036-persistent-confined-ui` sur `ea3021d1` | done |
| T1 | Lot 1 — `unleash-web` (`persistent_confined_ui`, HMAC `x-aiguard-*`, `base_path`, CSRF, `aiguard:` actor) | `crates/unleash-web/`, `crates/unleash-gui-core/src/state.rs`, `crates/unleash-daemon/src/auth.rs` | T0 | `implementer` | `frontier` | `unleash-web` 43/43 + `unleash-gui-core` 11/11 | done |
| T2 | Lot 2 — `unleash worker persistent-ui`, `auto-entrypoint`, `GuardRequired`, C14 auto-config, `SIGTERM < 3 s`, `Dockerfile` | `crates/unleash-cli/`, `crates/unleash-daemon/src/main.rs`, `crates/unleash-store/src/persist_sync.rs`, `deploy/k8s/Dockerfile` | T1 | `implementer` | `frontier` | `persistent_ui_lifecycle` 1/1 (pause 92 ms / 50 ms) + `test_container_hardening` 11/11 | done |
| T3 | Lot 3 — `apps/gui-renderer` (`base: "./"`, `webBridge`, `PersistentWorkspaceBanner`, masquage clés locales) | `apps/gui-renderer/` | T1 | `implementer` | `frontier` | `format:check`/`typecheck`/`lint` 0 err + Vitest 67/67 (545/545) + `vite build` 4.90s | done |
| T4 | Lot 4 — Playwright sous préfixe proxy, gates complètes, CI OCI & Harbor DEV, clôture `dev` | `apps/gui-renderer/e2e/`, `HANDOFF.md`, `.claude/state/` | T2, T3 | `verifier` | `frontier` | Playwright 1/1 (3.2s), `ci.yml` 5/5 `success`, `container-image` Scout `0C/0H` & Harbor DEV `sha256:fd362265…` | done |
