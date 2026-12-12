# g0035-claude-audit-remediation — Remédiation Audit Claude Unleash (Mandat 33 : Vagues 0, 1, 2 & 3 + 12 pistes)

- Statut : done
- Demandé : 2026-12-11T15:34:54Z par l'utilisateur ; outil : Antigravity
- Branches : `goal/g0035-claude-audit-vague-0-1` (Phase A intégrée sur `dev@b003433b`), `goal/g0035-phase-b-vague-2-3` (Phase B intégrée sur `dev@b1c6bc25`) ; base : `dev@56949026`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Vague 0 — Vérité d'exécution, hygiène secrets & confinement local (`AUD-UNL-002`, `014`, `017`, `012`, `013`, `015`, `016`)** :
   - `AUD-UNL-002` (arbitrage **A12 = A**) : vérité stricte du statut terminal `local_run_state` dans `unleash worker run` v2 (`runner.rs`, `worker_bootstrap.rs`, mock `worker_missions_v2.rs`), couverture RED→GREEN des 6 états (`completed`, `failed`, `cancelled`, `timeout`, `running`, `aborted`).
   - `AUD-UNL-014` : `child_tmp` hors `runtime_dir` dans `process-host` (`host.rs`, `manifest.rs`, `daemon`), repli kill vérifié (`OsProcessIdentity`) + alerte bloquante sur `AuthenticationFailed` lors de `Stop`.
   - `AUD-UNL-017` : rédaction des arguments `-passin`, `-passout`, `-pass`, `-k`, préfixes `pass:`, `file:`, `env:`, `fd:` et `bearer` inline avant persistance SQLite ou émission d'événement.
   - `AUD-UNL-012` : remplacement de `--hector-intent` en argv par `--hector-intent-file <path>` (`0600`/`0400`) ou `--hector-intent-stdin` (`-`) dans `unleash worker pair`.
   - `AUD-UNL-013` : lecture streaming bornée (`read_bounded_response(..., MAX_MANIFEST_BYTES)`) dans `pair.rs`.
   - `AUD-UNL-015` : durcissement trousseau macOS dans `unleash-platform/src/keyring.rs` (ACL restrictive sans `unsafe` dans Unleash, compatible `cargo deny check` & macOS/Linux).
   - `AUD-UNL-016` : `RevokeSecretReference` supprime effectivement le secret du coffre (`keyring.delete`) sans avaler d'erreur (traçabilité/alerte/purge pendante reprise au démarrage).
2. **Vague 1 — Boucle Phase 2 AI-Guard v1.1, GuardPort, Model Router, Imputation OIDC & XSS (`AUD-UNL-001`, `004`, `005`, `006`, `007`, `008`, `022`, `021`)** :
   - `AUD-UNL-001`, `004`, `005`, `006` (arbitrage **A1 = A**) : négociation `GET /v1/capabilities` vers `unleash.guard.v1.1` (`approval_v1`), interdiction absolue de repli `GuardOptional` sur `Unauthorized`/HMAC/signature invalide, persistance Phase 1 (`evaluation_id`, `approval_digest`, `expires_at_ms`, `approval_request_id`), Phase 2 réelle `POST /v1/evaluate` (`previous_evaluation_id` + `approval_resolution`) sur `ResolveActionApproval` hors `BrokerOnly`, acceptation `AuthorizationCause::HumanApproval` dans `broker_journal.rs`, tests daemon RED→GREEN + test croisé contre vrai `ai-guard`.
   - `AUD-UNL-007`, `008` : blocage loopback IPv4/IPv6/IPv4-mapped dans tous les transports distants câblés (hors placement `LocalLoopback`) et rejet `local_only` sans `placement_class` pointant hors loopback ; alignement `redteam_sovereignty_and_redirects.rs` (`RT-SEC-01`).
   - `AUD-UNL-022` : propagation et imputation attestée de l'identité opérateur (`oidc:...`, `password:...`, `otp:...`, `proxy:...`) de `unleash-web` vers `unleashd` (`decided_by_actor`, isolation d'idempotence, anti-usurpation navigateur).
   - `AUD-UNL-021` : test XSS réel `renders_hostile_link_nodes_inert` sur `ChatMarkdown` et `DiffAndReportPanel` dans `apps/gui-renderer/src/__tests__/security.test.tsx`.

## Rattachement

Jalon : Remédiation Audit Claude (Phase A : Vague 0 + Vague 1) — Features : F001–F019 — Invariants : INV-003, INV-016, INV-021, INV-027, INV-029, INV-046, INV-052.

## Critères de terminé

- [x] Vague 0 : `AUD-UNL-002`, `014`, `017`, `012`, `013`, `015`, `016` reproduits en rouge (`RED`), corrigés et passés au vert (`GREEN`).
- [x] Vague 1 : `AUD-UNL-001`, `004`, `005`, `006`, `007`, `008`, `022`, `021` reproduits en rouge (`RED`), corrigés et passés au vert (`GREEN`), incluant test croisé contre vrai `ai-guard`.
- [x] Gates complètes : `cargo fmt`, `clippy -- -D warnings`, `cargo test --workspace --all-features --locked` (`0 failed` en `--test-threads=4`), `RUSTDOCFLAGS="-D warnings" cargo doc`, `cargo deny check`, `ts-rs` drift (`0`), `generate_sbom.py --check-spdx`/`--check`, frontend `format:check`/`typecheck`/`lint`/`test`/`build`, `design-package/validate.py` (`0 errors`).
- [x] Vague 2 & Vague 3 + 12 pistes §6 : `AUD-UNL-003` (`≡ AUD-X-016`), `009`, `010`, `011`, `018`, `019`, `020`, `AUD-X-010`, `AUD-X-011` et pistes 1–12 vérifiés/corrigés en RED→GREEN (`316 suites, 2 452 passed, 0 failed, 113 ignored`).
- [x] Image OCI `linux/amd64` `sha-b1c6bc25@sha256:97c47037…` (Docker Scout `0C/0H fixable`, SBOM + SLSA `mode=max`) publiée CI `48911218872`, miroitée Harbor DEV, déployée & qualifiée en réel sur K8s DEV (`10/10` + `Check 10b` hard-kill) et K8s QA (`11/11` `--compare-dev` + `Check 10b` hard-kill).
- [x] `HANDOFF.md` mis à jour en continu ; intégration `--no-ff` sur `dev` & push `origin/dev`.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T0 | Cadrage, worktree isolé, journal & `HANDOFF.md` pré-Vague 0 | `.claude/state/goals/g0035-*/`, `HANDOFF.md` | — | `coordinator` | `frontier` | Worktree propre sur `56949026` | done |
| T1 | Vague 0 (`AUD-UNL-002`, `014`, `017`, `012`, `013`, `015`, `016`) + `HANDOFF.md` post-Vague 0 | `crates/unleash-{aifm-bootstrap,cli,process-host,daemon,store,platform}/` | T0 | `implementer` | `frontier` | RED→GREEN ciblés + compile workspace | done |
| T2 | Vague 1 (`AUD-UNL-001`, `004`, `005`, `006`, `007`, `008`, `022`, `021`) + test croisé `ai-guard` + `HANDOFF.md` post-Vague 1 | `crates/unleash-{action-broker,guard-adapter,store,daemon,model-router,protocol,gui-core,web,platform}/`, `apps/gui-renderer/` | T1 | `implementer` | `frontier` | RED→GREEN ciblés + live `agentsandbox` `t_aiguard_live_cross_v1_1` & `t_f017_aiguard_bin` | done |
| T3 | Vérification complète Phase A, dossier, `HANDOFF.md` final & intégration `dev` | `HANDOFF.md`, `.claude/**`, `qualification/packaging/` | T2 | `verifier` | `frontier` | Toutes gates vertes (`324 suites, 2 435 passed, 0 failed`), merge `--no-ff` & push | done |
| T4 | Revue critique indépendante & remédiation (`AUD-UNL-002`, `015`, `022`) | `crates/unleash-{aifm-bootstrap,cli,platform,tui,gui-core,web}/`, `HANDOFF.md`, `.claude/state/` | T3 | `verifier` | `frontier` | RED→GREEN + `324 suites, 2 439 passed, 0 failed`, `agentsandbox` `2/2`, frontend `539/539`, `design-package` `0 errors` | done |
| T5 | Vague 2 (`AUD-UNL-003` ≡ `AUD-X-016`, `AUD-UNL-019`, `AUD-UNL-020`, Piste 12) | `crates/unleash-{store,daemon,gui-core,web}/`, `deploy/k8s/base/deployment.yaml`, `tools/{test_k8s_persistence.py,e2e/verify_k8s_unleash.py}` | T4 | `implementer` | `frontier` | `t_aud_unl_003_persist_sync` 5/5, `healthz_daemon_probe` 2/2, `test_k8s_persistence.py` 3/3 (vrai `unleashd` + SIGKILL) | done |
| T6 | Vague 3 (`AUD-UNL-009`, `010`, `011`, `018`, `AUD-X-010`, `AUD-X-011`, Pistes 1–12) | `crates/unleash-{aifm-bootstrap,cli,model-router,guard-adapter,daemon,tui}/`, `deploy/k8s/base/networkpolicy.yaml`, `docs/automations-and-agents.md` | T5 | `implementer` | `frontier` | `t_aud_unl_010_c14_preset` 2/2, `t_aud_x_011_hmac_off_loopback` 2/2, `t_aud_unl_018_browser_wiring` 1/1, `worker_missions_v2` 12/12, `cli_binary` 15/15 | done |
| T7 | Gates finales, intégration `--no-ff` `dev`, build OCI & E2E K8s DEV/QA (`--force --grace-period=0`) | `HANDOFF.md`, `.claude/state/`, `deploy/k8s/overlays/{dev,qa}/` | T6 | `verifier` | `frontier` | `container-image` `48911218872` SUCCESS (`sha256:97c47037…`), K8s DEV `10/10` + `Check 10b` PASS, K8s QA `11/11` (`--compare-dev`) + `Check 10b` PASS | done |
