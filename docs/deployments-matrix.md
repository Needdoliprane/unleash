# Matrice E2E des Conditions de Déploiement — OVPT Unleash

> [!NOTE]
> Miroir assaini de la sortie générée par `python3 -B tools/e2e/run_deployments_matrix.py --expected-digest sha256:afc1f708ef38e003dafc36d9f47503ac29df59def88a2a4deb33315de7555809` (`$UNLEASH_DEMO_DIR/deployments-matrix.md`). En condition 9, **100 % des contrôles Unleash sont PASS** (`verify_k8s_unleash` DEV `10/10` & QA `11/11`, `verify_quick_test_pack` DEV & QA, `DEV == QA == F_m86`, `verify-k8s-keycloak` DEV) ; l'unique `FAIL` provient du pod partagé hors-Unleash `keycloak-pg-2` (`ns/ovtp-identity` QA, `1/1 Running`, `restarts=[3]` historique du `2026-12-16T22:11:24Z`).

- **Date (UTC)** : `2026-12-17T05:16:51Z`
- **Commit Git** : `c4f3fdf0`
- **Verdict global** : **9/10 PASS**
- **Script reproductible** : `python3 -B tools/e2e/run_deployments_matrix.py`
- **Politique secrets (`INV-052`)** : Zéro clé API, cookie, mot de passe, jeton ou clé HMAC persisté ni journalisé.

## Synthèse des 10 conditions

| # | Condition / Mode | Auth & Isolation | Stockage & Bus | Vérification exécutée | Verdict |
| --- | --- | --- | --- | --- | --- |
| 1 | Local natif — auth_mode = none (loopback) | Loopback sans auth + refus fail-closed hors loopback | SQLite local + SSE natif | GET /, /api/v1/auth/status, CreateProject/ListProjects, SSE, refus 0.0.0.0 | **PASS** — PASS (HTTP 200, SSE frame OK, refus 0.0.0.0 fail-closed) |
| 2 | Local natif — auth_mode = password (Argon2id) | Argon2id 0600 + CSRF + révocation session | SQLite local | hash 0600, mauvais pw 401, login 200, CSRF 403/200, logout -> 401 | **PASS** — PASS (401 bad pw -> 200 login -> 403 no CSRF -> 200 mutation -> 401 post-logout) |
| 3 | Local natif — auth_mode = one_time_code | OTP usage unique (0600, zéro fuite stdout/stderr) | SQLite local | output_file 0600, login 200, rejeu OTP 401, logout 200, 0 fuite logs | **PASS** — PASS (0600 vérifié, login 200, rejeu OTP refusé 401, zéro fuite stderr) |
| 4 | Local natif — auth_mode = oidc (Keycloak ovtp-ops TLS) | OIDC PKCE S256 (rustls TLS + allowed_roles) | SQLite local | unleash-web rustls (https://unleash-native.ovpt.localhost:27432) <-> sso.ovpt.test:18440, operator OK, viewer 403 | **PASS** — PASS (PKCE S256 TLS natif : operator 200/ListProjects OK, viewer 403) |
| 5 | Docker Compose local (3 stacks multi-instances) | OIDC Keycloak PKCE + isolation INV-032 | SQLite isolés (:17432 / :17434 / :17435) | verify_quick_test_pack.py --env local (Principale, Entreprise A, Entreprise B) | **PASS** — PASS (23/23 contrôles OK) |
| 6 | Stockage SQLite (défaut) | Autorité OS unique (flock + JournalLock) | SQLite WAL embarqué (writer unique) | Refus 2e daemon + SIGTERM propre + redémarrage & persistance | **PASS** — PASS (2e daemon refusé, SIGTERM + persistance projet vérifiée) |
| 7 | Stockage MySQL (ADR-21 — frontière implémentée) | Refus fail-closed StorageBackendUnavailable | SQLite seul actif V1 (MySQL 8.4 derrière feature mysql) | t_f001_006_startup_barrier + inspection daemon.rs + feature mysql | **PASS** — PASS frontière V1 (4 barrier tests OK, 0 ignored; 8 tests feature mysql exigeant serveur MySQL 8.4 TLS) |
| 8 | Bus d'événements NATS (ADR-26) | Autonomie Unleash sans NATS + worker-missions.v2 | SSE Last-Event-ID + contrats per_event/micro_batch | SSE reprise/ResyncRequired + Cargo.toml clean + worker_missions_v2_batch + sonde AIFM :8443 | **PASS** — PASS (SSE reprise & resync SnapshotLoaded OK; worker_missions_v2_batch 3 passed; AIFM :8443 HTTP 200) |
| 9 | Kubernetes Homelab DEV & QA | OIDC Keycloak K8s + PSS restricted + isolation QA | PVC truenas-nfs-dev / truenas-nfs-qa | verify-k8s-keycloak + verify_k8s_unleash + verify_quick_test_pack (DEV & QA) | **FAIL** — FAIL |
| 10 | Modes d'intégration (Autonome / AI-Guard / AIFM & Local Pro) | Broker seul / GuardPort v1.1 (approval_v1) / Zero-Secret Worker | SQLite local + relais C14 / local_only | Autonome + GuardPort v1.1 live allow/deny/require_approval/kill-switch + 6 suites Cargo | **PASS** — PASS (Autonome + GuardPort v1.1 live 4 cas + 6 suites Cargo) |

## Détails factuels par condition

### 1. Local natif — auth_mode = none (loopback) — **PASS**

- `GET /` (200 HTML) et `GET /api/v1/auth/status` (`auth_mode=none`, `authenticated=true`) vérifiés.
- Mutation `CreateProject` + lecture `ListProjects` + flux SSE `/api/v1/events` (`id:` + `data:`) vérifiés.
- Refus fail-closed `listen_addr=0.0.0.0` sans `--allow-unauthenticated-remote` (code retour `2`).

### 2. Local natif — auth_mode = password (Argon2id) — **PASS**

- Fichier PHC Argon2id `0600` généré dynamiquement (`m=19456,t=2,p=1`).
- Refus non authentifié `401`, mauvais mot de passe `401`, login valide `200` (`actor_label=password:operator`).
- Mutation sans `X-Unleash-CSRF` rejetée (`403`), avec CSRF acceptée (`200`), session révoquée après `/api/v1/auth/logout` (`401`).

### 3. Local natif — auth_mode = one_time_code — **PASS**

- Fichier OTP créé en permissions strictes `0o600` et absent de `stdout`/`stderr`.
- Échange OTP valide (`200`), rejeu immédiat du même code refusé (`401` single-use), déconnexion vérifiée.

### 4. Local natif — auth_mode = oidc (Keycloak ovtp-ops TLS) — **PASS**

- Serveur natif `unleash-web` en TLS `rustls` sur `https://unleash-native.ovpt.localhost:27432` raccordé à `https://sso.ovpt.test:18440/realms/unleash` (CA `ovtp-ops`).
- `unleash-operator` authentifié via PKCE S256 (`actor_label` `oidc:...`, `ListProjects` `200`).
- `unleash-viewer` refusé fail-closed au callback (`403`, absent de `allowed_roles`).

### 5. Docker Compose local (3 stacks multi-instances) — **PASS**

- Sortie `verify_quick_test_pack.py --env local` (exit `0`) :   [PASS] local:principal: `user5` fail-closed refused (403, 0 cookie, API 401) | === Quick Test Pack (--env local) 23/23 PASS ===

### 6. Stockage SQLite (défaut) — **PASS**

- Lancement concurrent d'un 2e `unleashd` sur le même `data-root` refusé (`exit 1`).
- Projet `776b590c-de29-496e-acb1-02a49511088b` relu après `SIGTERM` propre et redémarrage sur le même `data-root`.

### 7. Stockage MySQL (ADR-21 — frontière implémentée) — **PASS**

- `crates/unleash-daemon/src/daemon.rs:811-815` : `StorageBackend::MySql` retourne `DaemonError::StorageBackendUnavailable` avant toute ouverture SQLite (`t_f002_001_explicit_mysql_does_not_open_sqlite`).
- `cargo test -p unleash-daemon --test t_f001_006_startup_barrier` : `4` passed, `0` ignored, exit `0`.
- `crates/unleash-daemon/src/daemon/mysql_startup.rs` (`#[cfg(all(test, feature = "mysql"))]`) : `8` tests compilables (`EXT-MYSQL`, non exécutables sans serveur MySQL 8.4 TLS dédié ; statut ADR-21 : proposé hors périmètre runtime V1).

### 8. Bus d'événements NATS (ADR-26) — **PASS**

- Zéro dépendance NATS/PostgreSQL dans `unleash-daemon/Cargo.toml` et `unleash-web/Cargo.toml`.
- Flux SSE `/api/v1/events` : reprise par `Last-Event-ID` après reconnexion sans arrêt `unleashd` + resynchronisation automatique `SnapshotLoaded` (`resync_reason=stream_id changé (après restauration)`) sur curseur étranger.
- `cargo test -p unleash-aifm-bootstrap --test worker_missions_v2_batch` : `3` passed (`per_event`/`micro_batch`, `nats_stream_seq`, circuit-breaker, DLQ, `resume_after_index`).
- Sonde lecture seule `https://127.0.0.1:8443/healthz` (`aifm-v1-local`) : `HTTP 200`.

### 9. Kubernetes Homelab DEV & QA — **FAIL**

- `verify-k8s-keycloak --env dev` : **PASS** (`=== ALL K8S KEYCLOAK VERIFICATION CHECKS PASSED (env=dev) ===`)
- `verify-k8s-keycloak --env qa --compare-dev` : **FAIL** (`AssertionError: Pod keycloak-pg-2 has restarts: [3]`)
- `verify_k8s_unleash --env dev` : **PASS** (`=== ALL 10 K8S UNLEASH E2E CHECKS PASSED (env=dev) ===`)
- `verify_k8s_unleash --env qa --compare-dev` : **PASS** (`=== ALL 11 K8S UNLEASH E2E CHECKS PASSED (env=qa) ===`)
- `verify_quick_test_pack --env dev` : **PASS** (`=== Quick Test Pack (--env dev) 100 % PASS ===`)
- `verify_quick_test_pack --env qa` : **PASS** (`=== Quick Test Pack (--env qa) 100 % PASS ===`)
- Invariants cluster : digest `sha256:afc1f708ef38e00...` (`DEV==QA`=True, candidate=sha256:afc1f708ef38e003dafc36d9f47503ac29df59def88a2a4deb33315de7555809), PSS `restricted/restricted`, PVC `truenas-nfs-dev/truenas-nfs-qa`, `imagePullSecrets` QA vide (`True`).

### 10. Modes d'intégration (Autonome / AI-Guard / AIFM & Local Pro) — **PASS**

- **10a Autonome open-source** : `unleashd` + `unleash-web` (`broker_only`) sans AIFM ni AI-Guard -> `SetPolicy` + `RequestBackup` acceptés.
- **10b Gouverné par AI-Guard (`GuardPort v1.1` HTTPS + HMAC RFC 8785)** : `unleashd` live vérifié (`/v1/health` + `/v1/capabilities` -> `allow` exécuté, `deny` bloqué, `require_approval` suspendu dans `InspectRecovery` -> `ResolveActionApproval(approve)` -> exécution unique vérifiée via `GetBackupManifest`, kill-switch fail-closed serveur arrêté ; et Phase 2 distante `approval_resolution` vérifiée par `t_adr25_guard_v1_1` + `t_f017_remote_approval`) ; pile `ai-guard-live` active (:14000->HTTP 200, :18444->HTTPS 200, :18787->HTTP 200).
- **10c Appairé AIFM / Hector Local Pro (`worker-missions.v2`) & contrat Guard** : `t_adr25_guard_v1_1` (PASS 6), `t_f017_remote_approval` (PASS 3), `worker_missions_v2` (PASS 17), `t_adr25_aifm_relay` (PASS 5), `t_adr25_local_pro` (PASS 3), `worker_v2_cli` (PASS 2).

## Note complémentaire — OpenBao + ESO (Phase 1 Staging & Phase 2 Cutover)

> [!NOTE]
> Les verdicts historiques du `2026-12-17` ci-dessus restent inchangés. Depuis l'activation du socle OpenBao + External Secrets Operator (`ovtp-secrets`, vague `v2`), les miroirs Phase 1 `SecretStore/openbao-unleash` et `ExternalSecret/*-eso-staging` ([`deploy/k8s/eso/staging/`](../deploy/k8s/eso/staging/dev/cloud/kustomization.yaml)) sont actifs (`Ready=True`, `SecretSynced`) sur **DEV** et **QA** pour `unleash` (Cloud) et `unleash-airgap` (Airgap, invariant `ARB-2` respecté) avec `0` redémarrage de pod. Les bundles Phase 2 prêts-à-appliquer ([`deploy/k8s/eso/cutover/`](../deploy/k8s/eso/cutover/dev/cloud/kustomization.yaml)) sont validés par `kubectl apply --dry-run=server` (8/8 cibles DEV & QA) et par la suite offline `python3 -B -m unittest discover -v -s tools -p "test_eso_manifests.py"`. Le durcissement **M299 Lot B (`B1..B5`)** ajoute l'image runtime **distroless `cc-debian13:nonroot`** (zéro shell, commandes natives `unleash runtime`, porte CI zéro-shell dans `tools/ci/oci_promote.py`), les `CiliumNetworkPolicy` L7 `toFQDNs` (`unleash-cloud-egress-cnp`, `unleash-web-ha-egress-cnp`), `runtimeClassName: gvisor` sur `prod-ha` + overlay opt-in `dev-gvisor` (exception `runc` documentée sur `base`), et `0` warning VAP `ovpt-pod-runtime-hardening` validé par `--dry-run=server --validate=strict` sur les 17/17 cibles Kustomize. Voir [`deploy/k8s/README.md`](../deploy/k8s/README.md).
