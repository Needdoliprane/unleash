# M2 — Exécutions, modèles et processus

Le jalon M2 (`F003` `agent-runtime`, `F011` `terminal-pool`, `F012` `model-api-router`) est réévalué sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (schéma courant SQLite ADR-23 `CURRENT_SCHEMA_VERSION = 33`, banc Docker Linux `unleash-bench-m4b-20261125`). Son statut de jalon est rouvert (`blocked`, voir [g0003-m2](../../.claude/state/goals/g0003-m2/goal.md) et `A06-007`) : le clôturé historique `e4b6c70227f4abf2859927760f10fce42e9b9f3f` (publication #7, `CURRENT_SCHEMA_VERSION = 23`, `34/39 passed` produit par l'ancien `gen_m2_evidence.py`) est remplacé par la réconciliation clause par clause des `39` preuves `EV-*` ci-dessous.

## Parcours validés et renforcements `g0011` (Pistes A, B, C)

- **F003 — Exécutions d'agents et ordonnancement durable (`REQ-AGENT-001`..`009`)** :
  - Admission globale partagée par invocations d'agents, workers de replay et sondes fournisseurs (plafond 5 par défaut, 50 max, réserve dure de contrôle, 51ᵉ refusée) ; réveil automatique depuis `unleashd`, séparation `evidence_claims`, liaison tardive de slot et `SIGKILL` du binaire `unleash-agent-worker` dans `t_f003_scheduler_sqlite`.
  - **Renforcements Piste A (`e39d2431`)** : récupération de slots sur checkpoint/SIGKILL/annulation en réconciliation et non-fuite CAS lors de neutralisation rejouée (`t_g0011_b8_worker_checkpoint_and_a01_001_sigkill_and_restart_release_slots`, `t_g0011_a01_001_cancel_run_releases_reconciling_slot_and_wakes_queued`, `t_g0011_neutralization_skipped_or_replayed_never_leaks_cas_pin_or_orphan_ref`), admission prioritaire de contrôle urgent pendant un replay actif (`t_g0011_a01_302_urgent_control_admitted_during_active_replay`), et rafale de 12 probes + `AssignTask` sans blocage (`t_g0011_a01_002_burst_12_connect_probes_and_assign_task_no_stall`).
- **F011 — Hôte processus, PTY et réconciliation (`REQ-TERM-001`..`006`, `008`, `010`)** :
  - Acquisition authentifiée, secret `getrandom` (`RandomSourceUnavailable` sans repli), rattachement au même PTY vivant après `SIGKILL` du daemon, perte d'accusé `C2/C4/C5` sans second effet et `ReconcileProcess` (`t_f011_terminal_allocation` 75/75, `e2e_m2_terminal_recovery` 41/41).
  - **Renforcements Piste B (`e39d2431`)** : exposition IPC de la sortie et d'un descendant détaché par `StopProcess` (`t_a06_214_stop_process_observes_exit_and_detached_descendant`), bornage des poignées de contrôle (`t_eng_async_001_conn_handles_stay_bounded_across_sequential_connections`), nettoyage de bootstrap malformé (`t_audit_track_b_malformed_bootstrap_is_scrubbed_and_removed`), rédaction des secrets `argv`/env et de l'ensemble des `30` formes d'arguments SQLite (`track_b_priv001_*`, `track_b_a02_102_*`).
- **F012 — Routeur modèles, profils, placements et Context v2 (`REQ-MODEL-001`..`018`)** :
  - Profils versionnés immuables, politiques publiées/révoquées, `model_policy=forbidden` refusé avant tout effet, OpenAI Responses / Anthropic Messages sur TLS loopback, `approved_remote` avec réservation worst-case pré-dispatch et `unleash.context.v2` (`t_f012_010_explicit_context`).
  - **Renforcements Piste A (`e39d2431`)** : réconciliation `429`/`503` sur sondes distantes (`t_a01_202_remote_probe_429_retry_exhaustion_reconcile_a`, `t_a01_202_remote_probe_503_reconcile_releases_and_unblocks_b`), refus budget absent/épuisé et libération de réservation sur probe pré-époque non dispatchée (`t_a01_204_*`, `t_g0011_prior_epoch_undispatched_remote_probe_recovery_releases_budget_reservation`), port fermé / `OutcomeUnknown` résolu par réconciliation (`t_g0011_a01_004_*`), échéance `0 ms` fail-closed et libération sans ligne d'autorisation (`t_g0011_a01_301_*`), persistance durées/usage Ollama (`t_b8_a5_02_*`) et élimination de l'expiration murale `1 s` dans `t_f012_connect_store`.

## Vérification Docker locale (`e39d2431`) et CI antérieure (`e4b6c702` / `776fe9b6`)

| Contrôle / Banc | Périmètre | Résultat observé |
| --- | --- | --- |
| Banc Docker Linux (`unleash-bench-m4b-20261125` sur `e39d2431`) | `fmt --check`, `clippy --workspace --all-targets --all-features -- -D warnings`, `doc -D warnings`, campagne `--locked --offline` | **`code 0`** — **`1 893` passés, `0` échec, `82` ignorés** |
| Suite fixture `--ignored` (`e39d2431`, avec `--skip ::track_b_process_host_driver`, sans `live_` / `t_f002_mysql_`) | Binaires `unleash`, `unleashd`, `unleash-process-host`, `unleash-agent-worker` | **`46` passés, `0` échec** |
| CI GitHub Actions historique M2 (`e4b6c702`, exécution `46538405567`) | `ubuntu-latest` + `macos-latest` ARM64 + `cargo-deny` + `gui-renderer` + dossier | Clôture M2 initiale du 30 nov. 2026 (`1 082 + 31` / `1 114`) ; relance `macos-latest` sur `e39d2431` attendue après push sur `dev` |

## Preuves réconciliées `EV-F003 / EV-F011 / EV-F012` sur `e39d2431`

Réconciliées clause par clause dans [qualification/evidence/](../evidence/) (remplaçant le décompte historique `34/39 passed` de `e4b6c702`) :

| Feature | `passed` | `partial` | `not_run` | `failed` | Total | Observations exactes (`e39d2431` + réconciliation `revue-18.md`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F003` (`agent-runtime`) | `2` | `9` | `0` | `0` | `11` | `EV-F003-005, 008` `passed` ; `EV-F003-004` reclassée `partial` (`revue-18.md` : pas de flux modèle réel ouvert maintenu pendant checkpoint parent/enfant/jugement) avec `001, 002, 003, 006, 007, 009, 010, 011` (`A06-001, 103, 104, 208` + `EXT-MODEL`). |
| `F011` (`terminal-pool`) | `2` | `6` | `2` | `0` | `10` | `EV-F011-003, 005` `passed` ; `EV-F011-001, 002, 004, 006, 008, 010` `partial` (`A06-005, 006, 202, 305, 306`, `R7-002`, `EXT-OS`) ; `EV-F011-007, 009` `not_run`. |
| `F012` (`model-api-router`) | `0` | `18` | `0` | `0` | `18` | `EV-F012-004, 005, 010` reclassées `partial` (`revue-18.md` : SSE->broker sans `ActionIntent` avant finale, consommateur harness `0 TaskCompleted`, persistance/rechargement SQLite+CAS post-crash de `unleash.context.v2`) avec `15` `partial` (`A06-115, 116, 210, 307, 311` + `EXT-MODEL`, `EXT-MODEL-LOCAL`, `EXT-LIVE` consolidée sous `EXT-MODEL` `R7-007`). |
| **Total M2 (`3` features)** | **`4`** | **`33`** | **`2`** | **`0`** | **`39`** | **`0 failed`** ; `4` `passed`, `33` `partial`, `2` `not_run`. |

## Limites et portes externes ouvertes (`EXT-*`)

1. **Lignes `not_run` (`2 / 39`)** : `EV-F011-007` (détection concurrente de port entre discovery et readiness) et `EV-F011-009` (matrice de builds multi-langages + `ToolUnavailable`).
2. **Clauses internes des `33` preuves `partial`** : kill mid-action + comparaison d'identités/manifests multi-tentatives (`EV-F003-001`), barrière concurrente 20 leaders + `C=1` + retry/outils (`EV-F003-003`), flux modèle réel maintenu ouvert pendant checkpoint parent/enfant/jugement sans injection `model_calls` (`EV-F003-004`), résultat tardif attempt N après reprise (`EV-F003-006`), claims sur binaire `unleash-agent-worker` empaqueté (`EV-F003-007`), `discovery_trace` (`EV-F011-001`), attente durable libérant le slot sans perdre les réservations processus (`EV-F011-004`), arbre OS automatique sans PID fournis (`EV-F011-006`), neutralisation E2E `CSI`/`OSC-8`/`OSC-52` daemon→clients (`EV-F011-008`), matrice fermeture GUI/stop mission/worktree/reboot (`EV-F011-010`), et clauses ouvertes de `F012` (`EV-F012-001..003, 006, 007` sous `A06-115/116/210/307/311` + `EV-F012-004/005/010` sous `revue-18.md`).
3. **Portes externes** : **`EXT-MODEL-LOCAL`** (Q-19 Ollama/LM Studio/llama.cpp sur machines H1/H2), **`EXT-MODEL`** (profils payants intelligents `gpt-6.1-sol`/`claude-fable-5-2` + live guard `EXT-LIVE` `R7-007`), **`EXT-OS`** (`macos-latest` sur `e39d2431`, `systemd --user` / `launchd` / reboot `EV-F011-010`).
