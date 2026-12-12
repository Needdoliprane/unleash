# g0037-ovpt-json-logging-trace — Uniformisation Logs JSON OVPT & Traçabilité Bout-en-Bout (Mandat 45)

- Statut : done
- Demandé : 2026-12-12T12:41:00+01:00 par l'utilisateur ; outil : Antigravity
- Terminé : 2026-12-12T13:57:00+01:00
- Branche : `goal/g0037-ovpt-json-logging-trace` (fusionnée `--no-ff` sur `dev@62547824` et supprimée) ; base : `dev@b760ba0a`
- Options : merge=oui, dry-run=non

## Objectif reformulé

Amener 100 % des conteneurs applicatifs Unleash (`unleashd`, `unleash-web`, `init-unleashd-dirs`, `unleash-worker`) au contrat canonique OVPT (`/Volumes/personal_folder/ovtp-ops/docs/logging-contract.md`, Mandat 45) avec traçabilité bout-en-bout (`X-Request-ID` + `traceparent` W3C) vérifiée en live dans `ovtp-logging` / VictoriaLogs sur K8s DEV et QA :

1. **Lot 1 (`crates/unleash-platform/src/logging.rs`)** :
   - Formateur JSON NDJSON natif piloté par `UNLEASH_LOG_FORMAT=json|pretty` (auto-`json` sous K8s, `stdout` pour services/daemons hors `--ready-json`/CLI `--json`, `stderr` préservé pour CLI/panics), champs canoniques `timestamp` (RFC 3339 UTC millisecondes `Z`), `level` (minuscules), `service` (`UNLEASH_LOG_SERVICE` ou nom canonique), `message`, héritage automatique des champs de spans `tracing` actifs, rédaction Zero-Secret renforcée `INV-052`.
   - Module `TraceContext` (`request_id`, `trace_id`, `span_id`, `parent_span_id`, `tenant_id`), validation stricte anti-injection (`^[A-Za-z0-9._-]{8,64}$`, W3C `traceparent`), `tokio::task_local!` (`scope_trace_context` / `current_trace_context`).
2. **Lot 2 (`unleash-web`, `unleash-protocol`, `unleash-client`, `unleash-daemon`, `unleash-cli`, sortants HTTP)** :
   - Middleware HTTP d'entrée/sortie sur `unleash-web` : lit/valide/génère `X-Request-ID` + `traceparent`, attache span & `TraceContext`, renvoie `X-Request-ID` + `traceparent` sur toutes les réponses, loggue `http.request.completed` (`http_method`, `http_path` sans query string, `http_status`, `duration_ms`, `actor_type`, `tenant_id`, `error_code` si 4xx/5xx ; sondes `kube-probe/*` `200 OK` sur `/api/v1/healthz` sans `X-Request-ID` en `debug`).
   - Propagation IPC UDS `unleash-client` → `unleashd` via trame de transport opt-in négociée (`trace_context_v1` dans `HelloResponse.capabilities`, zéro rupture `ipc-query`/`ipc-command`/`ts-rs`), spans + `ipc.query.completed`/`ipc.command.completed` dans `unleashd`.
   - Propagation `X-Request-ID` + `traceparent` sur les appels HTTP sortants (`unleash-guard-adapter`, `unleash-aifm-bootstrap`, `unleash-model-router`).
   - Suppression de tous les `writeln!(stderr, ...)` texte brut au démarrage (`unleash-cli/src/{web,persistent_ui}.rs`, `unleashd/main.rs`) au profit d'événements `tracing`.
3. **Lot 3 (`deploy/k8s/base/deployment.yaml` & tests TDD)** :
   - `UNLEASH_LOG_FORMAT=json` + `UNLEASH_LOG_SERVICE` dans `deploy/k8s/base/deployment.yaml` (`init-unleashd-dirs`, `unleashd`, `unleash-web`).
   - Tests unitaires JSON/Zero-Secret/spans dans `unleash-platform` + test E2E `crates/unleash-web/tests/logging_trace_propagation.rs` contre vrais binaires `unleashd` + `unleash-web`.
4. **Lot 4 (Gates, OCI, Déploiement K8s DEV & QA, Qualification Live VictoriaLogs & Clôture)** :
   - Portes complètes (`fmt`, `clippy -D warnings`, `doc -D warnings`, `cargo deny`, `cargo test`, `unittest` Python, SPDX/SBOM, `validate.py .`), merge `--no-ff` sur `dev`, CI OCI `docker.io/dolicorp/unleash` (`0C/0H fixable`) + miroir Harbor DEV, déploiement DEV + QA, `verify-k8s-logs.py --env dev|qa`, preuve live `request_id:="req-trace-proof-unleash-..."` corrélant `unleash-web` + `unleashd` dans VictoriaLogs DEV & QA, clôture `HANDOFF.md`.

## Rattachement

Mandat 45 (`/Volumes/personal_folder/ovtp-ops/docs/logging-contract.md`, `reports/k8s-logs-qualification-dev-qa.md`) — Invariants : `INV-032`, `INV-046`, `INV-052`, `ADR-27`.

## Critères de terminé

- [x] Lot 1 : `unleash-platform::logging` JSON NDJSON OVPT + spans + `TraceContext` + tests unitaires (`5/5 PASS`).
- [x] Lot 2 : Middleware HTTP `unleash-web`, propagation IPC `trace_context_v1` `unleash-client` ↔ `unleashd`, propagation HTTP sortante (`unleash-guard-adapter`, `unleash-aifm-bootstrap`, `unleash-model-router`), zéro texte brut K8s.
- [x] Lot 3 : `deploy/k8s/base/deployment.yaml` configuré JSON + test E2E `crates/unleash-cli/tests/logging_trace_propagation.rs` (`1/1 PASS`, 100 % NDJSON + corrélation + Zero-Secret + filtrage `kube-probe`).
- [x] Lot 4 : Gates + CI `ci.yml` (`48973208870` `5/5 success`) + CI OCI `container-image` (`48973208837` `success`, `0C/0H fixable`, `sha256:9668e7b7…`) + miroir Harbor DEV + déploiement K8s DEV & QA (`verify_k8s_unleash.py` 10/10 DEV & 11/11 QA) + VictoriaLogs (`100.0 %` JSON sur pods post-déploiement DEV `83/83` & QA `79/79`, `0` fuite, preuve corrélation `unleash-web` → `unleashd` DEV & QA) + clôture `HANDOFF.md`.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T0 | Recon contrat OVPT & audit logging Unleash, branche & `HANDOFF.md` | `.claude/state/goals/g0037-*/`, `HANDOFF.md` | — | `coordinator` | `frontier` | Branche `goal/g0037-ovpt-json-logging-trace` sur `b760ba0a` | done |
| T1 | Lot 1 — `unleash-platform::logging` (JSON NDJSON, spans, `TraceContext`, Zero-Secret) | `crates/unleash-platform/` | T0 | `implementer` | `frontier` | `cargo test -p unleash-platform --lib logging` (`5/5 PASS`) | done |
| T2 | Lot 2 — Middleware HTTP `unleash-web`, IPC `trace_context_v1` `client ↔ daemon`, sortants HTTP, suppression prints bruts | `crates/unleash-{protocol,client,daemon,web,cli,guard-adapter,aifm-bootstrap,model-router}/` | T1 | `implementer` | `frontier` | `logging_trace_propagation` (`1/1 PASS`), `healthz_daemon_probe` (`2/2 PASS`), 8 crates + daemon IPC `0` échec | done |
| T3 | Lot 3 — `deploy/k8s/base/deployment.yaml` + tests K8s/workspace | `deploy/k8s/`, `tools/` | T2 | `implementer` | `frontier` | `fmt`/`clippy`/`doc`/`deny`/`test`/`unittest` (`20/20`)/SBOM/SPDX (`1266/1266`)/`validate.py` (`0 errors`) | done |
| T4 | Lot 4 — Intégration `dev`, CI OCI `0C/0H` + Harbor DEV, déploiement DEV & QA, `verify-k8s-logs.py` & preuve VictoriaLogs | `deploy/k8s/overlays/`, `HANDOFF.md`, `.claude/state/` | T3 | `verifier` | `frontier` | CI `48973208870` (`5/5`) + OCI `48973208837` (`sha256:9668e7b7…`), `verify_k8s_unleash.py` DEV (`10/10`) & QA (`11/11`), VictoriaLogs `100.0 %` JSON + trace `unleash-web`→`unleashd` DEV & QA | done |
