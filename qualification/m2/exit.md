# M2 — Exécutions, modèles et processus

Le jalon M2 (F003 `agent-runtime`, F011 `terminal-pool`, F012 `model-api-router`) est qualifié sur la publication #7 `origin/dev@e4b6c70227f4abf2859927760f10fce42e9b9f3f` (schéma courant SQLite ADR-23 `CURRENT_SCHEMA_VERSION = 23`, zéro couche legacy ni chaîne de migrations pré-V1).

## Parcours validés

- **F003 — Exécutions d'agents et ordonnancement durable (`REQ-AGENT-001`..`009`)** :
  - Admission globale partagée par les invocations d'agents, les workers de replay et les sondes fournisseurs (plafond 5 par défaut, 50 au maximum, réserve de contrôle respectée, jamais de 6ᵉ place cachée, 51ᵉ place refusée par test de propriété).
  - Réveil automatique du tour d'ordonnancement depuis `unleashd` après `AssignTask`, redémarrage (`DaemonReady`) et libération d'une place par invocation, worker de replay ou sonde ; réessais coalescés ; séparation durable claims / observations / jugements (`evidence_claims`) et liaison tardive de slot (`workflow_late_binding`) vérifiées contre contournements (`E1`–`E5`).
  - Point de contrôle bloqué en vol d'appel modèle, drainage mixte 50→5 et mort brutale `SIGKILL` du binaire `unleash-agent-worker` réel conservant les décomptes durables sans libération non prouvée.
- **F011 — Hôte processus, PTY et réconciliation (`REQ-TERM-001`..`006`, `008`, `010`)** :
  - Acquisition authentifiée, secret de contrôle issu de `getrandom` (`RandomSourceUnavailable` sans repli), liaison au même hôte PTY vivant après `SIGKILL` du daemon, rotation de capacité, refus d'ancienne capacité et d'autre lignée, `ResizeTerminal`, `ReleaseTerminal`, perte d'accusé (C2/C4/C5) sans second effet.
  - Disposition factuelle `dispose_terminal_release` sur schéma courant ADR-23 (`ReconcileProcess`), alignée sur `HOST_PROTOCOL_VERSION = 2`, avec déblocage causal du run lié et conservation des autres barrières (`t_f011_terminal_allocation` 75/75, `e2e_m2_terminal_recovery` 41/41 sur le vrai daemon/host).
- **F012 — Routeur modèles, profils, placements et Context v2 (`REQ-MODEL-001`..`018`, 18/18 lignes `passed`)** :
  - Profils versionnés immuables, politiques de modèle publiées/révoquées, `model_policy=forbidden` refusé avant tout effet (`CapabilityDenied` / `ModelCallsForbidden`), chemin cloud OpenAI Responses et Anthropic Messages derrière le writer et le broker sur TLS loopback réel (usage, 429, flux interrompu, timeout, résultat tardif, issue inconnue conservant réservation et budget).
  - Placement distant approuvé (`approved_remote`) avec réservation budgétaire multi-comptes avant réseau, tarification USD exigée et relâchement sur refus pré-dispatch (`t_f012_remote_placement` 13/13, `t_f012_remote_placement_ipc` 1/1).
  - `unleash.context.v2` (`REQ-MODEL-010` / `T-F012-010`) : validation et reconstruction déterministes, garde anti-continuation (`RemoteContextReferenceForbidden`) câblée sur Responses et Messages, contrôles d'opaque/lignée/compaction/localité/dialecte et défenses DoS DAG/JSON (`t_f012_010_explicit_context` 13/13 + tests transport TLS).

## Vérification Docker locale et CI hébergée (`e4b6c70227f4abf2859927760f10fce42e9b9f3f`)

Banc Docker Linux partagé (`unleash-bench-m4b-20261125`, `--network none`, Rust 1.94.1, SQLite embarquée) et GitHub Actions exécution [`46538405567`](https://github.com/Needdoliprane/unleash/actions/runs/46538405567) (30 novembre 2026) :

| Contrôle exécuté | Environnement | Résultat |
| --- | --- | --- |
| `renderer-install`, `typecheck`, `lint`, `test`, `build` | Banc Docker (`intm2@e4b6c702`) | Vert (5/5 `code 0`) |
| `cargo fmt --all -- --check` | Banc Docker + CI Ubuntu + CI macOS | Vert (`code 0`) |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings` | Banc Docker + CI Ubuntu + CI macOS | Vert (`code 0`) |
| `cargo test --workspace --all-features --no-fail-fast` | Banc Docker (`intm2-test.log`) | **1 082 passés, 0 échec, 42 ignorés** (169 suites) |
| `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` | Banc Docker + CI Ubuntu + CI macOS | Vert (`code 0`) |
| `fixture-build` + `fixture-test` (`gates.sh`) | Banc Docker (`intm2-fixture-test.log`) | **31 passés, 0 échec** (169 suites) |
| `docker top unleash-bench-m4b-20261125` | Banc Docker post-campagne | Propre (zéro daemon/worker orphelin) |
| CI `GUI Renderer (React/TypeScript)` (`142270374574`) | GitHub Actions (`ubuntu-latest`) | `success` (50 s) |
| CI `Dépendances (cargo-deny)` (`142270375031`) | GitHub Actions (`ubuntu-latest`) | `success` (53 s) |
| CI `Dossier de conception` (`142270375082`) | GitHub Actions (`ubuntu-latest`) | `success` (17 s ; `0 errors, 0 warnings`) |
| CI `Rust (ubuntu-latest)` (`142270375052`) | GitHub Actions (`ubuntu-latest`) | `success` (12 m 11 s ; 1 082 + 31 fixture passés, 0 échec) |
| CI `Rust (macos-latest)` (`142270375165`) | GitHub Actions (`macos-latest` ARM64) | `success` (17 m 24 s ; 1 114 campagne passés, 0 échec ; voir limite `RETEX-015` sur `fixture`) |

## Preuves `EV-F003 / EV-F011 / EV-F012` générées

Produites de manière déterministe par [tools/qualification/gen_m2_evidence.py](../../tools/qualification/gen_m2_evidence.py) depuis les journaux réels Docker + Ubuntu CI + macOS CI au commit `e4b6c70227f4abf2859927760f10fce42e9b9f3f` (horodatage `2026-11-30T23:56:18Z`) :

- **39 fichiers** écrits dans [qualification/evidence/](../evidence/) : **34 `passed`, 0 `failed`, 5 `not_run`**.
- **F012** : **18 / 18 `passed`** (`EV-F012-001` à `EV-F012-018`).
- **F011** : **8 / 10 `passed`** (`EV-F011-001`..`006`, `008`, `010`), 2 `not_run` (`EV-F011-007`, `EV-F011-009`).
- **F003** : **8 / 11 `passed`** (`EV-F003-001`, `003`..`009`), 3 `not_run` (`EV-F003-002`, `010`, `011`).

## Revues, RETEX et limites explicites

1. **Double revue indépendante (`code-review` Standards + Spécification/Avocat du Diable)** : exécutée sur chacune des tranches de clôture M2 (`remote-placement`, `f011-close`, `f003-close`, `f012-context-v2`) ; tous les blocages et écarts (`E1`–`E5` sur `f003-close` et `f012-context-v2`, `B1`–`B4`, `HOST_PROTOCOL_VERSION`, `DeferToPrimarySkill`) ont été corrigés et vérifiés avant fusion.
2. **`RETEX-015` (masquage `| tee` en CI sur macOS)** : la lecture directe du journal `Rust (macos-latest)` par `gen_m2_evidence.py` a révélé que `provider_service_evaluation::tests::generation_ipc::t_f012_generation_active_mandate_persists_one_result_and_replays_after_restart` (test macOS hors convention `T-F012-NNN`, non compté dans les 34 preuves) avait échoué sur `InsecurePermissions` (`0o755` vs `0o700` sur `/tmp/f012-gen-ipc-*`), masqué par `| tee` sans `set -o pipefail` dans `.github/workflows/ci.yml`. Correctif appliqué dans le commit de clôture : `set -o pipefail` obligatoire dans `.github/workflows/ci.yml`, `rendezvous.path().join("run")` dans `generation_ipc.rs`, et exclusion explicite de ce test Q-19 en CI jusqu'à qualification `EXT-MODEL-LOCAL`.
3. **Lignes `not_run` tracées sans dissimulation (5 / 39)** :
   - `T-F003-002` et `T-F003-011` : des témoins réels passent déjà dans la campagne (`start_assignment_tests::*`, `t_f003_assign_task_ipc`, `e2e_f003_wakeup_unleashd`), mais hors préfixe strict `t_f003_002_` / `t_f003_011_` (le repli multi-scope complet relève du harness M3/M5).
   - `T-F003-010` : barrière de compaction de session — portée par les jalons M3/M4.
   - `T-F011-007` : détection concurrente de port entre discovery et readiness — portée par M4/M5.
   - `T-F011-009` : matrice de builds multi-langages (`Python/TS/Java/Go/Rust` + `ToolUnavailable`) — portée par M4/M7.
4. **Limites externes hors périmètre local (`EXT-*`)** :
   - **`EXT-MODEL-LOCAL` (Q-19)** : les essais sur moteurs locaux réels LM Studio, Ollama et llama.cpp avec poids épinglés Qwen3-8B / Nomic sur machines de référence H1/H2 (16 Gio / x86_64) restent `not_run` hors banc externe.
   - **`EXT-MODEL`** : appels payants vers profils intelligents (`gpt-6.1-sol`, `claude-fable-5-2`) non exécutés sans mandat explicite.
   - **Scénario CLI/PTY interactif suspendu** : reste non vérifié (hors périmètre automatisé).
   - **Tests de mutation `REQ-SEC-007` / `REQ-TERM-003`** et **qualification `systemd --user` / `SMAppService` natif (`EXT-OS`)** : traités en M6/M7.
