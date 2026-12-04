# g0014-v1-deep-closure — Remédiations approfondies V1 (Lots A & B : Q15, Q10, Q09, CI/Bench & dossier F012)

- Statut : done
- Demandé : 2026-12-04 par l'utilisateur ; outil : Antigravity
- Branche : `task/g0014-v1-deep-closure` ; base : `dev@503d7a5ca7fde3afe8e5ad7f19d864d1da03bb7b` -> `audit/astra-6.2-v1-deep-qualif@637a942ce99` -> Lot A (`73fb27d8..b1718397`) -> Lot B (`dd5a594f..8c5e02cc`)
- Options : merge=non (intégration sur `dev` pilotée par le coordinateur après revue), dry-run=non

## Objectif reformulé

Traiter et qualifier de bout en bout les défauts profonds relevés lors de la qualification `astra-6.2-v1-deep-qualif` après `dev@503d7a5c` : Lots A (normalisation agrégats préfixés, durcissement release bundle/Apple Info.plist/SHA256SUMS, TUI Settings/RecordDeclassificationDecision, curseurs `GetOverview`, bornage `InspectRecovery` et Q16 timeout) et B (`Q15` santé WAL SQLite et intégrité `OutcomeUnknown`, `Q10` expiration durable des probes et projection `latest_probe_outcome`, `Q09` inspection OS multiplateforme du pair loopback et vérif passive `POST /api/show` conforme à `REQ-MODEL-015`, mise à jour contractuelle F012 et parité `--skip ownership_listener_fixture_child` CI/banc), puis valider la composition combinée (GUI Renderer, banc Docker Rust + `--ignored`, macOS `unleash-platform`, `cargo-deny`, sondes réelles standalone, stress WAL `1`/`5` places, sonde réelle relais loopback Python Q09 et dossier `.claude/`).

## Rattachement

Programme : `g0000-v1` — Jalons impactés : `M0..M7` (`F001`, `F002`, `F005`, `F012`, `F014`, `F015`, `F018`) — Invariants : `INV-001..INV-065` inchangés (`REQ-MODEL-015` « localhost ne prouve pas la localité » strictement préservé).

## Critères de terminé

- [x] **Q15 (`dd5a594f`) — Santé WAL SQLite & intégrité `OutcomeUnknown`** : ticks périodiques de maintenance WAL + `checkpoint_truncate()` à l'arrêt propre dans `unleash-daemon`, checkpoints `PASSIVE` / `RESTART` / `TRUNCATE` gradués avant `WalPressureStop` dans `writer.rs`, suppression des écritures redondantes `evidence`/`admission_eligibility_observations` pour workers en attente sur pool plein, promotion `Critical` vers `outcome_unknown` sans libération de réservation si une action reste irrésolue (`dispatching`/`in_flight`/`cancel_requested`/`outcome_unknown` sans disposition). Validation stress temporaire `stress_replay_pools.py` à `capacity=1` (`3/3` burst `succeeded`, `evidence=17`, `adm_obs=17`, `post_stop_wal_bytes=0`) et `capacity=5` (`7/7` burst `succeeded`, `observed_peak=5`, `final_pool=[5,50,0]`, `evidence=36`, `adm_obs=36`, `post_stop_wal_bytes=0`, `0` erreur WAL, `0` action orpheline).
- [x] **Q10 (`994fe646`) — Expiration durable des probes & projection `latest_probe_outcome`** : balayage d'expiration au démarrage (`daemon_recovery`) et périodique clôturant tout probe `queued`/`admitted` échu sans dispatch (`provider_probe_queue_deadline_expired` / `inference_locality_unknown`), et exposition optionnelle `GetProviderProfile.latest_probe_outcome` (Store `provider_profile_validation`, GUI `ProviderProfilesPanel`, TUI `spaces/settings.rs`) sans polluer `observations`.
- [x] **Q09 (`a8a0a989`, `d446d4a0`, `f834975e`, `8c5e02cc`) — Pair OS loopback + `/api/show` pour `user_managed + local_only + OllamaChat/1`** : inspection OS sur Linux (`/proc/net/tcp{,6}` + `/proc/<pid>/fd` + `/proc/<pid>/exe`, sans `unsafe`) et macOS (`darwin.rs` / `process_identity.rs` `proc_pidinfo`, avec `#[allow(unsafe_code)]` + `// SAFETY:`), vérification liste blanche exécutable Ollama local + même UID, client `no_proxy()` sans redirection, contrôle passif `POST /api/show` refusant `remote_host`/`remote_model`, attestation `UserManagedLocalOsPeerAndShowV1` et génération NDJSON native ; refus immédiat *fail-closed* `inference_locality_unknown` (`0` requête `/api/show` ou `/api/chat`) vérifié aussi contre un vrai binaire `unleashd` et serveur Python loopback (`127.0.0.1` en `246.2 ms`, `localhost` en `262.2 ms`), dossier `F012` et manifest `.claude/` synchronisés (`0 errors`), et `--skip ownership_listener_fixture_child` aligné entre `.github/workflows/ci.yml` et `tools/bench/gates.sh`.
- [x] **Validation combinée complète** : GUI Renderer (`format:check`, `typecheck`, `lint`, `17/17` fichiers / `121/121` tests Vitest, `vite build` `1405` modules), macOS natif `unleash-platform` (`tcp_connection_macos` `6/6`, `tcp_listener_macos` `5/5`, `tcp_listener_ownership` `3/3`, `cargo-deny --offline check` code `0`), Docker Linux (`fmt`, `clippy -D warnings`, **`267` suites / `1 954` passés / `0` échec / `88` ignorés**, `doc -D warnings`, **`46` `--ignored` fixtures passés / `0` échec**, `test_release_bundle.py` Linux `17/17`, sondes `journey_probe.py`, `restart_paused_cancel.py`, `reproduce_cancel_race.py`, `project_concurrency.py`, `check_broker_evidence_scope.py`, `check_standalone_dependencies.py`, `check_terminal_fixture_teardown.py`, `check_partner_decision_route.py` skipped sans `AI_GUARD_REPOSITORY`), outillage `tools/test_*.py` (`35` exécutés, `1` skip Linux sur macOS ; `17/17` sous Linux), `tools/design-package` (`test_common` + `test_current_state` `12/12`), `generate_sbom.py --check`, `current_state.py --check .` et `validate.py .` (`0 errors`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| lot-a-fixes | Correctifs pré-Lot B (`73fb27d8..b1718397` sur `audit/astra-6.2-v1-deep-qualif@637a942c`) | `.claude/worktrees/g0014-v1-deep-closure` | `dev@503d7a5c` | implementer | frontier | Intégrés avant Lot B (`b1718397`) | done (`b1718397`) |
| q15-wal-replay | Maintenance WAL SQLite sous charge 5 places & intégrité `OutcomeUnknown` | `.claude/worktrees/g0014-v1-deep-closure` | `b1718397` | implementer | frontier | Store/daemon TDD + stress temporaire `cap=1` & `cap=5` (`0` WAL error, `0` orphan) | done (`dd5a594f`) |
| q09-os-platform | Inspection OS multiplateforme propriétaire socket loopback & exécutable | `.claude/worktrees/g0014-v1-deep-closure` | `dd5a594f` | implementer | frontier | `tcp_listener_ownership` (`3/3` macOS & Docker Linux) | done (`a8a0a989`) |
| q10-probe-expiry | Expiration durable des probes échus & projection `latest_probe_outcome` | `.claude/worktrees/g0014-v1-deep-closure` | `a8a0a989` | implementer | frontier | `t_q10_*`, GUI/TUI parity, Vitest `providerProfiles` | done (`994fe646`) |
| q09-local-ollama | Pair OS + `/api/show` pour `user_managed + local_only + OllamaChat/1` & synchro `F012` | `.claude/worktrees/g0014-v1-deep-closure` | `994fe646` | implementer | frontier | `t_q09_*` (Store/Router/Daemon/IPC), sonde réelle relais Python, `validate.py` (`0 errors`) | done (`d446d4a0`, `f834975e`) |
| ci-skip-and-closure | Parité `--skip ownership_listener_fixture_child`, validation combinée & clôture état/`m7/exit.md` | `.claude/worktrees/g0014-v1-deep-closure` | `f834975e` | implementer | frontier | Docker `1954` + `46` `--ignored`, GUI `121/121`, macOS platform, probes, `validate.py` (`0 errors`) | done (`8c5e02cc` + clôture) |

## Actions de clôture ouvertes

Les remédiations techniques `g0014-v1-deep-closure` (Lots A & B : `Q15`, `Q10`, `Q09`, documentation `F012` et parité CI/banc) sont terminées sur `task/g0014-v1-deep-closure` et prêtes pour revue/intégration sur `dev` par le coordinateur. Les `240` preuves `qualification/evidence/EV-*.json` conservent leur bilan honnête (`11 passed, 208 partial, 21 not_run, 0 failed`) et les portes externes (`EXT-*`, `GATE-GUIDED`) ainsi que les `21` témoins `not_run` restent suivies dans [g0000-v1](../g0000-v1/goal.md) et [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md).

## Résultat

Clôturé sur `task/g0014-v1-deep-closure` après validation combinée complète (voir [journal.md](journal.md) et [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md)).
