# HANDOFF — `/Volumes/personal_folder/Unleash`

Document vivant maintenu selon la règle globale permanente [`.claude/rules/handoff-traceability.md`](.claude/rules/handoff-traceability.md) (et reflété dans [`.claude/state/current-state.md`](.claude/state/current-state.md)).

## 1. Identité d'exécution

- **Date / heure (dernière mise à jour)** : `2026-12-07T22:02:00+01:00`
- **Projet** : `OVPT Unleash` (`/Volumes/personal_folder/Unleash`)
- **Branche cible d'intégration** : `dev` (développée dans le worktree retiré `.claude/worktrees/g0021-stack-e2e-ovtp-ops`, branche `goal/g0021-stack-e2e-ovtp-ops`)
- **SHA Git de départ** : `ea71f5531bbbba56dbd8bbb09aad6e123d1c8625` (`dev@ea71f553`)
- **Commits intégrés par `g0021`** :
  - `16edb7ad` — `docs(governance): persist permanent handoff-traceability rule and initialize HANDOFF.md [g0021]`
  - `814150f1` — `chore(deps): update serde_json 1.0.154 -> 1.0.157 for RUSTSEC-2026-0649 and RUSTSEC-2026-0650 [REQ-SEC-001]`
  - `23e488da` — `fix(platform,web): accept cross-namespace Linux SO_PEERCRED pid=0 and trailing-slash OIDC logout URI`
  - `e214ac43` — `feat(deploy,e2e): add reproducible ovtp-ops Keycloak stack and full live E2E suites`
  - Commit final de clôture `g0021` (`HANDOFF.md`, `goal.md`, `journal.md`, `current-state.md`, manifest/checksums) + merge `--no-ff` sur `dev`
- **État `git status` visé à la clôture** : arbre de travail propre sur `dev`, synchronisé avec `origin/dev` (zéro modification sur `main`, zéro secret committé, zéro modification effectuée dans `/Volumes/personal_folder/ovtp-ops`).

## 2. Journal chronologique des actions

1. **`2026-12-07T21:03:13+01:00` — Prévol `ovtp-ops` et poste hôte** :
   - `python3 /Volumes/personal_folder/ovtp-ops/scripts/verify.py` → **10/10 PASS**.
   - Lecture lecture-seule du contrat realm `unleash` (`https://sso.ovpt.test:18440/realms/unleash`, client `unleash-web` PKCE S256, origine `https://unleash.ovpt.localhost:17432`, rôle `unleash-operator`, comptes `unleash-operator` et `unleash-viewer`). **Zéro écriture nécessaire dans `ovtp-ops`** (le realm `unleash` pré-provisionné correspond à 100 % à `unleash-web`).
   - Inventaire hôte : `rustc 1.94.1`, `cargo`, `pnpm`, `node`, `python3`, `openssl 4.0.3`, `curl`, `ollama` présents ; `nginx`, `haproxy`, `chromedriver` absents sur l'hôte (`nginx:stable-alpine@sha256:caf4e1e0…` utilisé en conteneur).
2. **`2026-12-07T21:08:40+01:00` — Ancrage de la règle globale permanente Handoff & Traçabilité (`16edb7ad`)** :
   - Création de [`.claude/rules/handoff-traceability.md`](.claude/rules/handoff-traceability.md), référencement dans `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, initialisation de `HANDOFF.md` et `.claude/state/goals/g0021-stack-e2e-ovtp-ops/{goal.md,journal.md}`.
3. **`2026-12-07T21:14:00+01:00` — Correctif sécurité dépendances (`814150f1`)** :
   - `cargo deny check` a détecté `RUSTSEC-2026-0649` et `RUSTSEC-2026-0650` sur `serde_json 1.0.154` ; mise à jour vers `serde_json 1.0.157`, mise à jour SBOM (`qualification/packaging/sbom.cdx.json` + `THIRD-PARTY-LICENSES`), synchronisation du crate et de son index dans le cache hors-ligne `/cargo-home/registry` du banc Docker `unleash-bench-m4b-20261125`.
4. **`2026-12-07T21:18:00+01:00` — Baseline builds complets** :
   - Frontend `apps/gui-renderer` (`format:check`, `typecheck`, `lint`, `test`, `build`) dans `$UNLEASH_HOST_GUI_WORK_DIR` → **PASS**.
   - Binaires hôte macOS (`unleashd`, `unleash`, `unleash-process-host`, `unleash-agent-worker`, `unleash-gui`) → **PASS**.
   - Binaires Linux ARM64 (`unleashd`, `unleash`, `unleash-process-host`, `unleash-agent-worker`) dans `unleash-bench-m4b-20261125` (`/cargo-target/shared`) → **PASS**.
5. **`2026-12-07T21:20:00+01:00` — Montage stack reproductible `ovtp-ops` & diagnostic de 2 défauts réels** :
   - Création de `deploy/web/unleash-web.ovtp-ops.example.toml`, `deploy/web/nginx-ovtp-ops.conf` (validé via `nginx -t` natif), `deploy/web/compose.ovtp-ops.yaml` (validé via `docker compose config --quiet`), `tools/e2e/stage_ovtp_ops_stack.py` et `tools/e2e/run_ovtp_ops_e2e.py`.
   - **Défaut #1 trouvé en E2E réel** : en déploiement multi-conteneurs Linux (PID namespaces distincts, `shareProcessNamespace: false`), `rustix::net::sockopt::socket_peercred` renvoyait `os error -1000` lorsque le noyau retourne `ucred.pid == 0`, bloquant la connexion Unix `0600` entre `unleash-web` et `unleashd` (`HTTP 503`).
   - **Défaut #2 trouvé en audit/E2E** : `post_logout_redirect_uri` dans `crates/unleash-web/src/server.rs:1273` omettait le `/` final exigé par `post.logout.redirect.uris` (`https://unleash.ovpt.localhost:17432/`) dans Keycloak 26.8.2 (`ovtp-ops`).
6. **`2026-12-07T21:30:00+01:00` — Correctifs ciblés + tests de non-régression (`23e488da`)** :
   - `crates/unleash-platform/src/peer_cred.rs` : lecture `SO_PEERCRED` via `libc::getsockopt` (`#[allow(unsafe_code)]`, aligné avec macOS) retournant `pid: None` quand `ucred.pid == 0` tout en vérifiant strictement `uid`/`gid` authentifiés par le noyau + test unitaire `linux_so_peercred_accepts_zero_pid_across_pid_namespaces_while_preserving_uid`.
   - `crates/unleash-web/src/server.rs` & `tests/oidc_pkce_jwks.rs` : ajout du `/` canonique sur `post_logout_redirect_uri` + assertion exacte.
   - `crates/unleash-gui-core/src/inputs.rs` : alias `PreparedCommandPayload` pour `clippy::type_complexity`.
7. **`2026-12-07T21:31:00+01:00` – `2026-12-07T22:00:00+01:00` — Campagnes E2E complètes (`e214ac43`) & gates complets** :
   - Restaging `ovpt/unleash-runtime:local`, redémarrage `unleash-ovtp-ops` (`unleashd` + `unleash-web` + `unleash-proxy` tous `healthy`).
   - Exécution `E2E-01`..`E2E-09` (`run_ovtp_ops_e2e.py`) → **9/9 PASS**.
   - Exécution `E2E-10`..`E2E-13` (`run_business_and_modes_e2e.py`) → **4/4 PASS**.
   - Vérification complète workspace Linux dans Docker (`fmt`, `clippy --workspace -D warnings`, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`), `cargo deny check`, `generate_sbom.py --check`, `unittest discover -s tools`, et `ovtp-ops/scripts/verify.py` → **100 % PASS**.
   - Nettoyage `/work/g0021` dans `unleash-bench-m4b-20261125`.

## 3. Preuves vérifiées

Toutes les commandes ci-dessous ont été exécutées réellement (`UNLEASH_LIVE_TESTS=0`, zéro appel LLM payant) et leurs sorties vérifiées :

| Vérification | Commande / périmètre | Résultat exact |
| --- | --- | --- |
| Socle mutualisé `ovtp-ops` (prévol + post-tests) | `python3 /Volumes/personal_folder/ovtp-ops/scripts/verify.py` | **PASS (10/10)** — 4 realms (`ai-guard`, `unleash`, `aifm`, `hector`) isolés, zéro impact |
| Nginx config syntaxe | `nginx -t -c /etc/nginx/unleash/unleash-ovtp-ops.conf` (`nginx:stable-alpine`) | **PASS** (`syntax is ok`, `test is successful`) |
| Docker Compose validation | `docker compose -f deploy/web/compose.ovtp-ops.yaml config --quiet` | **PASS** |
| **E2E-01..09** (live `ovtp-ops` Keycloak 26.8.2) | `python3 -B tools/e2e/run_ovtp_ops_e2e.py` | **PASS (9/9)** — SPA/CSP/HSTS, OIDC PKCE S256 (`unleash-operator`, `__Host-unleash_session`), RBAC `unleash-viewer` `403`, cross-realm `aifm` `401`, CA invalide fail-closed, Host `421`/Origin/SFS/CSRF/4-ops `403`/unknown `404`/`actor_ref` `400`/replay `401`, `CreateProject`+SQLite+SSE+9e SSE `429`, logout réel Keycloak `HTTP 200` (zéro `id_token_hint`, session révoquée `401`), zéro fuite logs |
| **E2E-10..13** (live métier, multi-realm & modes auth) | `python3 -B tools/e2e/run_business_and_modes_e2e.py` | **PASS (4/4)** — CLI (`status`/`health`/`project list`) sur UDS `0600` (`network_mode=none`) + `unleash dev seed`, Workflow v1.1 (`draft`→`validate`→`publish`) + `ListWorkflows`/`ListRuns`/`SearchAutomations`/`ReadGuardHealth` + SSE `Last-Event-ID` resume, isolation JWKS RS256 (`unleash` vs `aifm`, 0 `kid` partagé), modes `unleash web serve` (`none` distant refusé fail-closed, `one_time_code` usage unique `200`/`401`, `password` Argon2id valide `200` / faux `401` / lockout `429`) |
| Formatage Rust | `cargo fmt --all -- --check` (macOS + Linux) | **PASS** |
| Clippy workspace complet | `cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings` (Linux) | **PASS (0 warning, 0 error)** |
| Tests workspace complet (Linux ARM64) | `UNLEASH_LIVE_TESTS=0 cargo test --workspace --all-features --locked --offline` | **PASS : 314 suites, 2 311 passed, 0 failed, 103 ignored** (couvre `unleash-action-broker`, `unleash-guard-adapter`, `unleash-process-host`, `unleash-model-router`, `unleash-aifm-bootstrap`, `unleash-browser`, `unleash-daemon`, `unleash-harness`, `unleash-scheduler`, `unleash-platform`, `unleash-web`, `unleash-gui-core`, `unleash-gui`, `unleash-tui`, `unleash-cli`, etc.) |
| Tests ciblés macOS natif | `cargo test -p unleash-platform -p unleash-web --all-features --locked` | **PASS (0 failed)** |
| Documentation Rust | `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --offline` | **PASS (25 crates, 0 warning)** |
| Audit dépendances & licences | `cargo deny check` | **PASS** (`advisories ok, bans ok, licenses ok, sources ok`) |
| SBOM & licences tierces | `python3 tools/generate_sbom.py --check` | **PASS** (`sbom.cdx.json` 1 141 composants + `THIRD-PARTY-LICENSES` à jour) |
| Outillage Python dépôt | `python3 -m unittest discover -s tools` | **PASS (37 tests, 1 skipped, 0 failed)** |
| Frontend `apps/gui-renderer` | `pnpm run format:check && typecheck && lint && test && build` | **PASS** |
| Validation dossier `.claude/` | `current_state.py`, `regen.py`, `validate.py`, `current_state.py --check` | **PASS (`0 errors`)** (vérifié au commit final) |

### Périmètres honnêtement `not_run` / prérequis opérateur hôte

- **Navigation WebDriver live Chrome (`chromedriver`)** : `not_run` sur ce poste car `chromedriver` n'est pas installé sur l'hôte (les suites unitaires et d'intégration de `unleash-browser` ont toutes passé dans `cargo test --workspace`).
- **Tests LLM cloud payants (`#[ignore]`, `UNLEASH_LIVE_TESTS=1`)** : `not_run` volontairement (interdit par le mandat, `UNLEASH_LIVE_TESTS=0`).
- **Connexion navigateur interactif sur l'hôte macOS** : `unleash.ovpt.localhost` se résout nativement vers `127.0.0.1`, mais `sso.ovpt.test` n'est pas encore dans `/etc/hosts` (modification système non autorisée sans `sudo`). Pour ouvrir `https://unleash.ovpt.localhost:17432` dans un navigateur hôte, ajouter `127.0.0.1 sso.ovpt.test` dans `/etc/hosts` et faire confiance à `/Volumes/personal_folder/ovtp-ops/.state/public/ca.crt` + `/tmp/unleash-e2e-certs/proxy.crt`.

## 4. État des tâches

- **Terminées et prouvées (`[DONE]`)** :
  - Règle globale permanente Handoff & Traçabilité (`.claude/rules/handoff-traceability.md`, `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `HANDOFF.md`, `current-state.md`).
  - Correctif sécurité `serde_json 1.0.157` (`RUSTSEC-2026-0649`, `RUSTSEC-2026-0650`) + SBOM + sync cache Docker.
  - Build reproductible des binaires Rust (macOS + Linux ARM64) et du bundle `apps/gui-renderer/dist`.
  - Stack locale reproductible `deploy/web/compose.ovtp-ops.yaml` raccordée au Keycloak mutualisé `ovtp-ops` (realm `unleash`, `ovtp-identity`, `ovtp_ops_public_ca:ro`, `unleashd` en `network_mode=none` UDS `0600`).
  - Correctifs ciblés + tests de non-régression pour `SO_PEERCRED` cross-PID-namespace (`unleash-platform`) et `post_logout_redirect_uri` `/` final (`unleash-web`).
  - Campagnes E2E complètes `E2E-01`..`E2E-13` (13/13 PASS) + suite complète workspace Linux (2 311 tests PASS, 0 échec) + re-validation `ovtp-ops` (10/10 PASS).
- **En cours (`[IN PROGRESS]`)** : aucune.
- **Restantes / Bloquées (`[TODO]` / `[BLOCKED]`)** :
  - `[TODO]` (opérateur humain uniquement, `sudo` requis) : si accès navigateur interactif souhaité sur l'hôte macOS, ajouter `127.0.0.1 sso.ovpt.test` dans `/etc/hosts`.
  - `[TODO]` (hors périmètre immédiat / sans `chromedriver` sur l'hôte) : qualification WebDriver live Chrome for Testing lorsque `chromedriver` sera disponible.

## 5. Ressources actives

### Stack locale Unleash (`unleash-ovtp-ops` — démarrée et saine)

- **Conteneurs actifs** :
  - `unleash-ovtp-ops-unleashd-1` (`Up (healthy)`, image `ovpt/unleash-runtime:local`, `network_mode=none`, zéro port TCP, UDS `/run/unleash/rdv/daemon.sock` en `0600`).
  - `unleash-ovtp-ops-unleash-web-1` (`Up (healthy)`, image `ovpt/unleash-runtime:local`, réseaux `unleash-ovtp-ops_unleash_internal` + `ovtp-identity`, volume `ovtp_ops_public_ca:ro`).
  - `unleash-ovtp-ops-unleash-proxy-1` (`Up (healthy)`, image `nginx:stable-alpine@sha256:caf4e1e0…`, port publié **`127.0.0.1:17432->17432/tcp`** → `https://unleash.ovpt.localhost:17432`).
- **Volumes Docker créés par la stack** : `unleash-ovtp-ops_unleash_data`, `unleash-ovtp-ops_unleash_rdv`, `unleash-ovtp-ops_unleash_web_config`, `unleash-ovtp-ops_unleash_web_secrets` (`0400`), `unleash-ovtp-ops_unleash_proxy_config`, `unleash-ovtp-ops_unleash_proxy_tls`.
- **Réseaux Docker créés par la stack** : `unleash-ovtp-ops_unleash_internal` (`10.240.20.0/28`), `unleash-ovtp-ops_unleash_ingress` (`10.240.20.16/28`).
- **Certificat feuille public exporté (non secret)** : `/tmp/unleash-e2e-certs/proxy.crt`.
- **Arrêt propre de la stack** (sans toucher `ovtp-ops`) :
  ```sh
  docker compose -f deploy/web/compose.ovtp-ops.yaml down
  ```

### Services préexistants préservés intacts

- **Keycloak mutualisé `ovtp-ops`** : `ovtp-ops-postgres-1`, `ovtp-ops-keycloak-1`, `ovtp-ops-sso-proxy-1` (`127.0.0.1:18440`), `ovtp-ops-sso-admin-1` (`127.0.0.1:18441`), réseau `ovtp-identity`, volume `ovtp_ops_public_ca`.
- **Banc Docker Unleash** : `unleash-bench-m4b-20261125` (cache unique `/cargo-target/shared`, `/work/g0021` nettoyé).
- **Autre conteneur préexistant non touché** : `unleash-preview` (`127.0.0.1:16080->6080/tcp`).
- **Worktrees Unleash** : seul `/Volumes/personal_folder/Unleash` (`dev`) reste actif après retrait de `.claude/worktrees/g0021-stack-e2e-ovtp-ops`.
