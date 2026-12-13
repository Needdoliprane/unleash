# M7 — Distribution, packaging, updater, conformité OSS et bilan V1

Évaluation du jalon M7 et bilan consolidé du socle V1 sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (intégration des pistes code A–E après contre-audits croisés Codex/Claude sur `dev@b8b4fe98`, complétée par la piste gouvernance/supply-chain/réconciliation F).

## Composants M7, durcissements `g0011` et AIFM Tranches 1 & 2 livrés et vérifiés

- **Mise à jour signée, post-swap verification & rollback (`unleash-update`, Piste B `UPD-001/002`)** :
  - Pipeline Ed25519/JCS RFC 8785 (`t_update_lifecycle`, `20` tests), ancres compile-time *fail-closed* `GuiUpdaterPolicy::from_compile_time_env` (`SEC-006`), et vérification post-swap bornée + rollback automatique sur dépassement de délai validés en CLI ([`t_audit_track_b_updater_cli.rs`](../../crates/unleash-cli/tests/t_audit_track_b_updater_cli.rs)) et pont GUI ([`t_audit_track_b_updater_gui.rs`](../../crates/unleash-gui/tests/t_audit_track_b_updater_gui.rs)), ainsi que les drapeaux `--version` du binaire GUI (`t_upd_001_gui_binary_supports_version_flags` dans `t_qualif_track_d.rs`).
- **Durcissements des pistes A–E intégrés sur `e39d2431`** :
  - **Piste A** (moteurs, admission, replay, sondes, Git CAS, reprise) : `11` tests `t_audit_w3f_bughunt` (`t_g0011_*`), `t_f012_remote_placement_ipc` (`t_a01_202/204`), `t_v1_ipc_3b_c/d` (`t_auto_dryrun_false_green_01_*`, `t_a01_203_*`, `t_a01_203_cas_pre_update_race_*`), `t_f019_automations` (`t_func_auto_join_01_*`, `t_func_auto_done_02_*`, `t_a01_101_*`), `t_auto01_mechanical_replay` (`t_b8_*`, `t_a01_102/103/306`), `t_f003_admission`, `t_f006_publication::t_r7_009_*`, `t_f012_remote_placement`, `t_v1_store_2d::t_b8_a5_01_*`, `provider_probe_connect_service::admission` (`t_g0011_a01_301_*`), `provider_probe_generation_service` (`t_b8_a5_02_*`, `t_g0011_remote_probe_zero_remaining_ms_*`), `recovery` (`t_g0011_corrupt_ledger_*`), et correction du flake `t_f012_connect_store`.
  - **Piste B** (confidentialité, hôte processus, AI-Guard, approbations) : `t_audit_track_b_privacy_guard` (`6` tests exécutés dont `30` formes d'arguments SQLite et mTLS réel, `track_b_process_host_driver` exclu par `--skip`), `t_audit_track_b_approvals` (`3`), `t_v1_ipc_3b_a::t_a06_214_stop_process_observes_exit_and_detached_descendant`, `t_audit_w3a_strict_isolation::t_audit_track_b_malformed_bootstrap_*`, `host_control_tests::t_eng_async_001_*`, `secret_bridge::tests::t_priv_002_*`.
  - **Piste C (`ADR-24`, `unleash-aifm-bootstrap` Tranches 1 & 2 + durcissement `g0011`)** : récupération `/acknowledgement` multi-redémarrages sur le même `data_root` (`t_g0010_16`), canonisation ASCII alignée sur CPython (`t_g0010_17` & matrice flottants/séparateurs `wire.rs`), binaire CLI réel `aifm001` (`t_g0010_cli_binary_aifm001_restart_and_a03_002_recovery`, `--ignored`), contrôles `nlink`/permissions clés mTLS et enum fermé des `11` `aifm_error_code` (`R7-011`). **Invariant standalone vérifié** : `unleash-aifm-bootstrap` reste absent des `[dependencies]` runtime de `unleashd`, `unleash-client`, `unleash-tui` et `unleash-gui`.
  - **Piste D** (GUI Renderer & `unleash-gui`) : `13` fichiers / `103` tests Vitest passés (dont `11` tests dans [`qualifTrackD.test.tsx`](../../apps/gui-renderer/src/__tests__/qualifTrackD.test.tsx) et libellé `Workflows et Paramètres` corrigé dans `appConnection.test.tsx`), `format:check` + `typecheck` + `lint` + `vite build` (`1405` modules) + `0` dérive `ts-rs`, plus `6` tests [`t_qualif_track_d.rs`](../../crates/unleash-gui/tests/t_qualif_track_d.rs) et `t_gui_002_save_guided_draft_clears_optional_fields`.
  - **Piste E** (TUI & CLI) : [`t_g0011_track_e_fixes.rs`](../../crates/unleash-tui/tests/t_g0011_track_e_fixes.rs) (`27` tests : CAS Q-20, PTY detach, coffre/RAII `zeroize`, CSV modal sans mutation disque, UTF-8/ASCII/`TERM=dumb`, flux live) et extensions `t_audit_fun002_fun004.rs`.
- **Gouvernance CI SHA-40, `cargo-deny`, packaging & outil `gen_m2_evidence.py` (Piste F)** :
  - [`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) : les `11` occurrences `uses:` épinglées par SHA-40, `persist-credentials: false` sur les `4` checkouts, ajout de `pnpm --dir apps/gui-renderer run format:check` et de `--skip ::track_b_process_host_driver` (également alignés dans [`tools/bench/gates.sh`](../../tools/bench/gates.sh)).
  - [`deny.toml`](../../deny.toml) : `unmaintained = "workspace"` explicite sous `[advisories]` pour le transitif Tauri/WebKitGTK `proc-macro-error 1.0.4` (`RUSTSEC-2024-0370`) sans affaiblir `yanked`/`wildcards`/licences ; `/Users/louis/.cargo/bin/cargo-deny check` (`0.21.0`) passe à code `0`.
  - [`tools/qualification/gen_m2_evidence.py`](../../tools/qualification/gen_m2_evidence.py) (`A06-015`) : marqué obsolète pour la qualification V1 et durci pour ne plus jamais promouvoir `"passed"` sans attestation explicite `full_clauses_verified = true`, `gaps` et `external_gates` vides et zéro témoin ignoré sur `--sha`.
  - [`tools/generate_sbom.py`](../../tools/generate_sbom.py), [`tools/source-package.py`](../../tools/source-package.py) et [`.github/workflows/release-package.yml`](../../.github/workflows/release-package.yml) : SBOM CycloneDX `1.5`, notices `THIRD-PARTY-LICENSES`, archive `.tar.gz` reproductible octet par octet et workflow release SHA-40 fail-closed.

## Vérification exécutée sur `e39d2431` (et contrôles Piste F)

| Contrôle / Banc | Environnement / Commandes | Résultat observé (réel) |
| --- | --- | --- |
| Docker Rust Gates (`e39d2431`) | `cargo +1.94.1 fmt --all -- --check`, `clippy --workspace --all-targets --all-features --locked --offline -- -D warnings`, `RUSTDOCFLAGS="-D warnings" doc` | **`code 0`** |
| Docker Rust Test Campaign (`e39d2431`) | `cargo +1.94.1 test --workspace --all-features --locked --offline` | **`1 893` passés, `0` échec, `82` ignorés** |
| Docker Fixture `--ignored` (`e39d2431`) | `--ignored` avec `--skip live_ --skip t_f002_mysql_ --skip ::track_b_process_host_driver ...` | **`46` passés, `0` échec** |
| GUI Renderer (`e39d2431`) | `pnpm --dir apps/gui-renderer run format:check && typecheck && lint && build` (`1405` modules) + `vitest run` (`0` dérive `ts-rs`) | **`code 0`** — **`13` fichiers / `103` tests `passed`** |
| Supply-Chain & Packaging (`Track F`) | `/Users/louis/.cargo/bin/cargo-deny check`, `generate_sbom.py --check`, `unittest` `tools/test_*.py` | **`code 0`** (`cargo-deny` + SBOM + tests packaging/CI SHA-40/`gen_m2_evidence`) |
| Dossier & Preuves (`Track F`) | `validate.py .`, `current_state.py --check .`, `/bin/sh -n` sur `bench.sh`/`gates.sh`/240 `EV-*.json`, vérification AST témoins | **`0 errors, 0 warnings`**, `240/240` `/bin/sh -n` rc `0`, `0` témoin manquant ou `macos`, `0` `track_b_process_host_driver` |
| `Rust (macos-latest)` CI | Dernière passe verte sur `776fe9b6` ; relance sur `goal/g0011-v1-qualif/integration` | **`pending`** — exécution attendue sur GitHub Actions après poussée sur `dev` |

## Bilan consolidé des `240` preuves `qualification/evidence/EV-*.json` (`e39d2431` + réconciliation `revue-18.md` & `g0013-v1-closure`)

Chaque fiche `EV-*.json` a été réconciliée clause par clause contre `.claude/features/*/tests.md` & `acceptance.md`, `R7-001..013`, `A06-001..311`, `revue-18.md` d'Astra 6.2 et les suites exécutées (toute exigence comportant au moins une sous-clause ouverte, une vérification limitée à un double ou une porte externe `EXT-*` reste strictement classée en `"partial"`) :

| Feature | Jalon | `passed` | `partial` | `not_run` | `failed` | Total | État sémantique honnête |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F001` | M0 | `3` | `7` | `0` | `0` | `10` | `005,006,010` `passed` ; `001..003` (`EXT-OS`), `004` (`A06-101`), `007` (`A06-102`), `008` (`A06-212`, `EXT-DIST`, standalone AIFM vérifié), `009` (`A06-311` + Piste A/B) `partial`. |
| `F002` | M0 | `3` | `7` | `0` | `0` | `10` | `004,008,009` `passed` (`008` + Piste A `t_b8_a5_01`) ; `001,002,005,007,010` (`EXT-MYSQL`/`EXT-OS`), `003` (`A06-205`), `006` (`A06-109`) `partial`. |
| `F003` | M2 | `2` | `9` | `0` | `0` | `11` | `005,008` `passed` ; `004` reclassée `partial` (`revue-18.md` : pas de flux modèle réel ouvert maintenu pendant checkpoint) avec `001,003,006,007` (`A06-001,103,104,208`), `002,009..011` (`EXT-MODEL`) `partial`. |
| `F011` | M2 | `2` | `6` | `2` | `0` | `10` | `003,005` `passed` ; `001,002,004,006,008,010` `partial` (`A06-005,006,202,305,306`, `R7-002`, `EXT-OS`, + Piste B + `FIXTURE-001`) ; `007,009` `not_run`. |
| `F012` | M2 | `0` | `18` | `0` | `0` | `18` | `004,005,010` reclassées `partial` (`revue-18.md` : SSE→broker `ActionIntent`, consommateur harness `0 TaskCompleted`, SQLite+CAS+crash `unleash.context.v2`) avec `15` `partial` (`A06-115,116,210,307,311`, `OLL-001`, `EXT-MODEL`/`EXT-MODEL-LOCAL`). |
| `F005` | M3 | `0` | `9` | `1` | `0` | `10` | `001..004,005,006,008..010` `partial` (`A06-002,003,110,211`, `R7-012`, + `JOURNEY-001` replay/cancel/pause) ; `007` `not_run`. |
| `F006` | M3 | `1` | `8` | `1` | `0` | `10` | `004` `passed` ; `001..003,006..010` `partial` (`A06-111,112,201,213,301,302` + Piste A `t_r7_009` & `GUI-008`) ; `005` `not_run`. |
| `F007` | M3 | `0` | `14` | `4` | `0` | `18` | Studio (`22` ops), `t_f007_016` (niveau seul) & `t_v1_ipc_3b_d` ; `004,007,011,015` `not_run`. |
| `F008` | M3 | `0` | `10` | `0` | `0` | `10` | `004..007` reclassées `partial` (`A06-113,204,303,304`) ; `001..003,008..010` `partial`. |
| `F009` | M4 | `0` | `9` | `3` | `0` | `12` | `005` reclassée `partial` (`R7-003`, `A06-004` : fraîcheur temporelle & redécouverte de clôture) ; `001..004,008..011` `partial` ; `006,007,012` `not_run`. |
| `F010` | M4 | `0` | `7` | `5` | `0` | `12` | `004` reclassée `partial` (`R7-004`, `A06-114` : déplacement refs post-préparation) ; `009` enrichie Piste A `t_a01_203_*` ; `002,005,007,008,010` `not_run`. |
| `F004` | M5 | `0` | `10` | `2` | `0` | `12` | Hiérarchie N+2/N, `FUN-011/012` ; `009,010` `not_run`. |
| `F013` | M5 | `0` | `12` | `0` | `0` | `12` | Connecteurs HTTP loopback + PKCE (`EXT-DOC` ouvert). |
| `F014` | M5 | `0` | `16` | `0` | `0` | `16` | GUI Renderer (`GUI-001`, `CSV-001/002`, `t_qualif_track_d`, updater Piste B ; `EXT-OS`/`GATE-GUIDED`/`EXT-DIST`). |
| `F015` | M5 | `0` | `17` | `0` | `0` | `17` | `002,008` reclassées `partial` (`R7-005`, `A06-117,308`), Track E + `TUI-001/002` + `CSV-001/002` + updater CLI (`EXT-OS`/`GATE-GUIDED`). |
| `F016` | M5 | `0` | `12` | `0` | `0` | `12` | Rapports/coûts `D016`/Q-12/`DOC-005` + Piste A `t_b8_a5_01` dédup `OutcomeUnknown`. |
| `F017` | M6 | `0` | `12` | `0` | `0` | `12` | `001,002` reclassées `partial` (`revue-18.md` : skill contradictoire+invocation broker ; médiation worker+scellement hors broker, `4` classes `EffectsClass` conservées dans `EV-F017-002`) ; `004,006,007,009` `partial`, `GUARD-001` sous mandat `EXT-GUARD` (`EXT-GUARD`/`EXT-OS`/`EXT-LINUX-ISOLATION`). |
| `F018` | M6 | `0` | `7` | `3` | `0` | `10` | `004` reclassée `partial` (`revue-18.md` : parcours E2E daemon unique compteur=1→`WorkflowRun` bloqué sans injection Store) ; `002,007` `partial` (`R7-002`, `A06-107,203`) ; `003,006,008` `not_run` (`006` interne `R7-006`). |
| `F019` | M5 | `0` | `18` | `0` | `0` | `18` | `001,003,004,013,015` reclassées `partial` (`R7-013`, `A06-108,206,209,309,310`) + Piste A/C/D/E (`005` `CSV-001/002`, `002,008,011,015`) ; `EXT-BROWSER`/`EXT-OS`/`EXT-LINUX-ISOLATION`/`EXT-MODEL-LOCAL`. |
| **Total V1** | **M0–M7** | **`11`** | **`208`** | **`21`** | **`0`** | **`240`** | **`0 failed` ; `7` preuves reclassées `passed -> partial` suite à `revue-18.md` ; `240/240` commandes `/bin/sh -n` rc `0`** |

## Réconciliation `revue-18.md` et clôture `g0013-v1-closure`

- **Réconciliation honnête `revue-18.md` (Astra 6.2)** : `7` fiches reclassées `"passed" -> "partial"` (`18 -> 11 passed`, `201 -> 208 partial`, `21 not_run`, `0 failed`) sans altérer leurs `artifacts` ni `verified_tests` réels :
  - `EV-F003-004` (pas de producteur `model_calls` d'invocation gardant un stream modèle réellement ouvert pendant checkpoint parent/enfant/jugement),
  - `EV-F012-004` (flux SSE outil fragmenté câblé jusqu'au broker prouvant `0` `ActionIntent` avant trame finale et `1` après duplication terminale),
  - `EV-F012-005` (consommateur harness prouvant `0` `TaskCompleted` émis sur `refusal`/`max_tokens`/JSON invalide),
  - `EV-F012-010` (persistance SQLite + CAS et rechargement post-crash réel de `unleash.context.v2` vers le transport modèle),
  - `EV-F017-001` (publication d'un skill contradictoire + invocation réelle proposant une action interdite au projet via `ActionBroker`),
  - `EV-F017-002` (médiation issue d'un worker pour `GitLocalWrite`/`ProcessExec`/`NetworkEgress`/`TerminalInput` et scellement structurel interdisant tout appel direct aux adaptateurs hors broker ; retrait de `"direct adapter bypass fails"` des `clauses_verified`),
  - `EV-F018-004` (parcours E2E daemon unique compteur=1 -> reçu perdu -> reprise -> `InspectRecovery(unknown)` -> `RecordObservation` -> `ReconcileAction`/`ResolveActionOutcome` -> continuation, et effet externe réel déclenchant `WorkflowRun` bloqué sans injection Store).
- **Clôtures techniques `g0012-release-cicd` et [`g0013-v1-closure`](../../.claude/state/goals/g0013-v1-closure/goal.md)** :
  - `JOURNEY-001` (neutralisation du worker admis avant démarrage sur annulation et pause dans `replay_driver.rs` & `mechanical_replay.rs`, `t_journey_001_cancel_*`),
  - `GUI-001` (`AutomationsSpace.tsx` : sauvegarde/màj immédiate de `setupDraftRevision` avant `ValidateGuidedSetup` lors de `handleRecoverStaleSetup` et blocage local si `formValidationError`),
  - `CSV-001` / `CSV-002` (parité stricte RFC 4180 GUI `csvEditor.ts` + TUI `csv_repair.rs` : rejet des guillemets mal placés, `\r` isolés hors guillemets, en-têtes vides et largeurs incohérentes sans troncature ni complétion silencieuse),
  - `OLL-001` (projection de l'inventaire natif Ollama dans `inventory_transport/native.rs`),
  - `TUI-001` / `TUI-002` (édition/suppression UTF-8 multi-graphèmes et cadrage projet obligatoire sur tous les points d'entrée `Knowledge`, y compris palette et `'r'`),
  - `FIXTURE-001` (`HostDropGuard` vérifiant l'identité OS du processus sur l'ensemble des 5 tests `TrackBHostLauncher` + portabilité `check_terminal_fixture_teardown.py`),
  - `g0012-release-cicd` ([`.github/workflows/release.yml`](../../.github/workflows/release.yml) et [`tools/release_bundle.py`](../../tools/release_bundle.py), archive/bundle multiplateforme non signée),
  - `GUARD-001` (contrôle de route native `check_partner_decision_route.py` rattaché au mandat complet AI-Guard sous la porte externe `EXT-GUARD`).

## Séparation explicite des restes à faire avant release V1

### A. Travaux internes restants (hors portes externes)
1. **Couverture nominative des `21` `EV-*` `not_run` et sous-clauses internes des `208` `partial`** : tests dédiés pour `F005-007`, `F006-005` (`BoundOverflow`), `F007-004/007/011/015`, `F009-006/007/012`, `F010-002/005/007/008/010`, `F011-007/009`, `F004-009/010`, **`F018-006`** (`AccountingMismatch` interne isolé des portes OS/DIST par `R7-006`), `F018-003/008` (`EXT-OS`), et les sous-clauses internes ouvertes par `R7-002..013`, `A06-001..311` et `revue-18.md` (notamment `A06-213` `ReadArtifact` sur `workflow_draft_revision`, `A06-306` neutralisation E2E `CSI`/`OSC` dans `TerminalPanel.tsx`, `A06-005` `discovery_trace`, `A06-101/102/104/107/108/206`).
2. **Dialogue natif GUI de saisie de secret** : raccorder un dialogue mot de passe OS natif dans `crates/unleash-gui/src/secret_bridge.rs` hors TTY (`EXT-OS`).
3. **Relance CI `dev` post-fusion `g0011`** : vérifier le passage vert des `5` jobs dont `Rust (macos-latest)` (`e39d2431` + Track F) et `Dépendances (cargo-deny)`.

### B. Portes externes / humaines / vendeur bloquantes (`EXT-*` et `GATE-GUIDED`)
| Porte / Critère | Propriétaire | Pièces et preuves externes manquantes avant clôture release V1 |
| --- | --- | --- |
| **`EXT-GUARD`** | OVPT / Partenaire AI-Guard | Endpoint AI-Guard réel, contrat/version en production, authentification, révocation (incl. cohérence cache `EV-F017-007` & propagation `EV-F017-009`), pannes et audit corrélé (`HttpGuardAdapter` qualifié uniquement sur double HTTP loopback). |
| **`EXT-DOC`** | Louis / OVPT | Clients OAuth officiels `ovpt_official` Google Drive et OneDrive (ou décision `bring_your_own` Q-08) et comptes/jetons de test réels Drive, OneDrive et Notion (Q-09). |
| **`EXT-LINUX-ISOLATION`** | Infrastructure Linux dédiée | Exécution non privilégiée réelle `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` sur hôte/VM Ubuntu 24.04/26.04 autorisant les user namespaces (`AppArmor`). |
| **`EXT-MYSQL`** | Infrastructure DB | Serveur MySQL 8.4 TLS dédié pour exécuter les `23` tests `t_f002_mysql_*` actuellement ignorés/sautés en banc hors ligne. |
| **`EXT-OS`** | Louis / CI / Runner matrice | Matrice `ADR-14` (`macOS 15–27 Apple Silicon`, `Ubuntu 24.04/26.04 LTS x86_64`) : trousseau OS déverrouillé + dialogue natif GUI, `launchd`/`systemd --user` au logout, reboot inter-boot `C12` / `T-F011-010`, `ext4` `fsync`, WebView OS réelle (`Wry`/WebKit/WebKitGTK), IME système, lecteurs `VoiceOver`/`Orca` (`WCAG 2.2 AA`), et scénarios E2E `A–O, W–Z` sur binaires distribués. |
| **`EXT-DIST`** | Louis / OVPT | Developer ID OVPT, Hardened Runtime + notarisation agrafée DMG, Windows Authenticode, paquets `.deb` Ubuntu, injection compile-time des ancres de production `UNLEASH_RELEASE_MANIFEST_URL` et `UNLEASH_RELEASE_PUBLIC_KEY_HEX` (`GuiUpdaterPolicy` / `release-package.yml`), preuve d'installation/mise à jour signée/rollback/désinstallation (`Q-16`), inventaire d'écritures de session installée (`EV-F001-008`), et accord explicite de tag/push sur `main`. |
| **`EXT-OSS`** | Louis / OVPT | Antériorité marque, raison sociale OVPT, adresse sécurité dédiée (`EXT_OSS_ATTESTED`), résolution complète des licences tierces au-delà du mode `lockfile-only-offline` (`third_party_license_resolution = pending-ext-oss`) et SBOM/notices par artefact binaire distribué (`Q-06`). |
| **`EXT-BROWSER`** | Louis / Runner dédié | Appairage `Chrome for Testing` + `chromedriver` du même build épinglés par SHA-256 (`Q-18`) sur macOS `arm64` et Ubuntu `x86_64`, et exécution réelle `F019` contre DOM hostile / proxy egress / reprise. |
| **`EXT-MODEL`** *(inclut **`EXT-LIVE`**, consolidée per `R7-007`)* | OVPT / Louis | Clés coffre CI et qualification payante réelle : **(a)** essais live développement bornés `UNLEASH_LIVE_TESTS=1` sur `claude-haiku-5-5` / `gpt-6-luna` (`EV-F012-012`, ancienne étiquette dérivée `EXT-LIVE` consolidée ici sous `EXT-MODEL`), et **(b)** qualification finale des profils intelligents `gpt-6.1-sol` et `claude-fable-5-2` confrontée aux factures fournisseur (`Q-07`). |
| **`EXT-MODEL-LOCAL`** | Louis / Machines H1 & H2 | Serveurs et poids épinglés réels `Ollama`, `LM Studio` et `llama-server` (`Qwen3-8B` Q4_K_M + embedding) sur `H1`/`H2` (`Q-19`), OOM, `local_only`, et réactivation du test `generation_ipc` (`RETEX-015`). |
| **`GATE-GUIDED` (UX `Q-20`)** | Louis / Panel utilisateurs | **`5` sessions GUI + `3` sessions TUI** non-développeurs (comptable, particulier, développeur) sur WebView OS native et TUI réelle + validation esthétique finale de Louis, confrontées aux seuils de [guided-automation-experience.md](../../.claude/design/guided-automation-experience.md). |

## Clôture approfondie `g0014-v1-deep-closure` (4 décembre 2026)

Sur la branche `task/g0014-v1-deep-closure` (issue de `dev@503d7a5c` via `audit/astra-6.2-v1-deep-qualif@637a942c`, Lots A `73fb27d8..b1718397` et Lot B `dd5a594f..8c5e02cc` ; voir [`.claude/state/goals/g0014-v1-deep-closure/goal.md`](../../.claude/state/goals/g0014-v1-deep-closure/goal.md)), les remédiations approfondies ci-dessous ont été intégrées et vérifiées sans affaiblir `INV-001..INV-065`, `REQ-MODEL-015` ni le bilan honnête des `240` `EV-*.json` (`11 passed, 208 partial, 21 not_run, 0 failed`, portes `EXT-*` inchangées) :

- **Lots A & B livrés** :
  - **Lot A (`73fb27d8..b1718397`)** : normalisation des identifiants préfixés (`SubscribeEvents`), ordre numérique Apple `Info.plist` et allowlist/SHA256SUMS de release, paires `RecordDeclassificationDecision` & rafraîchissement `Settings` TUI, curseurs `GetOverview` liés au scope/génération, actions actives & bornage `InspectRecovery`, timeout Q16.
  - **`Q15` (`dd5a594f`)** : maintenance périodique WAL + `checkpoint_truncate()` à l'arrêt du daemon, seuils progressifs de checkpoint avant `WalPressureStop`, élimination de l'amplification d'observations d'admission sur pool plein et garde stricte `Critical` empêchant tout classement `failed`/libération de slot tant qu'une action reste irrésolue (`outcome_unknown`).
  - **`Q09` (`a8a0a989`, `d446d4a0`, `f834975e`, `8c5e02cc`)** : primitives multiplateformes `observe_loopback_listener_owner` / `inspect_process_executable` (Linux `/proc` sans `unsafe`, macOS `darwin.rs` / `process_identity.rs` avec `#[allow(unsafe_code)]` + `// SAFETY:`), vérification stricte exécutable Ollama + contrôle passif `POST /api/show` refusant tout offload `remote_host`/`remote_model` (`no_proxy()`, sans redirection) avant génération native NDJSON pour `user_managed + local_only + OllamaChat/1`, synchronisation dossier `F012` (`4da6de93...`), et `--skip ownership_listener_fixture_child` dans CI/banc.
  - **`Q10` (`994fe646`)** : balayage durable d'expiration des probes échus (`daemon_recovery` et périodique) et projection `GetProviderProfile.latest_probe_outcome` sans polluer `observations` (Store `provider_profile_validation`, GUI et TUI).
- **Vérification combinée observée (`f834975e` + `8c5e02cc` CI/banc ; le commit final ne touche que `.claude/state/` et `qualification/m7/exit.md`)** :

| Contrôle / Banc | Périmètre & SHA vérifié | Résultat observé (réel) |
| --- | --- | --- |
| GUI Renderer (`f834975e`) | `pnpm --dir apps/gui-renderer run format:check && typecheck && lint && test && build` (`1405` modules, zéro dérive `ts-rs`) | **`code 0`** — **`17` fichiers / `121` tests Vitest `passed`** |
| Docker Rust Gates (`f834975e`) | `cargo fmt --check`, `clippy --workspace --all-targets --all-features --locked --offline -- -D warnings`, `RUSTDOCFLAGS="-D warnings" doc` | **`code 0`** |
| Docker Rust Test Campaign (`f834975e`) | `cargo test --workspace --all-features --locked --offline --no-fail-fast` (`unleash-bench-m4b-20261125`) | **`267` suites, `1 954` passés, `0` échec, `88` ignorés** |
| Docker Fixture `--ignored` (`f834975e` + `--skip ownership_listener_fixture_child`) | 4 binaires construits (`unleash`, `unleashd`, `unleash-process-host`, `unleash-agent-worker`), sans `live_`/`t_f002_mysql_`/drivers enfants | **`267` suites, `46` passés, `0` échec** |
| macOS hôte Apple Silicon (`f834975e`) | `cargo-deny --offline check` + `cargo +1.94.1 test -p unleash-platform --locked --offline --test tcp_listener_macos --test tcp_connection_macos --test tcp_listener_ownership` | **`code 0`** (`advisories/bans/licenses/sources ok`) — **`14` passés (`6+5+3`), `0` échec** |
| Sondes standalone & Python (`f834975e` / `8c5e02cc`) | `test_release_bundle.py` Linux (`17/17`), `check_{broker_evidence_scope,standalone_dependencies,terminal_fixture_teardown}` (`3/3`, `partner` skipped, `gui_demobanner` Playwright hors unittest), `journey_probe.py`, `restart_paused_cancel.py`, `reproduce_cancel_race.py`, `project_concurrency.py` (`9` ok / `7` backpressure / `8/8`) | **`code 0`** |
| Stress Q15 (`f834975e`, copie `/tmp/` Docker supprimée) | `stress_replay_pools.py` à `AUDIT_REPLAY_CAPACITY=1` et `5` + audit SQLite/stderr | **`3/3` & `7/7` burst `succeeded`**, **`final_pool=[1,50,0]` / `[5,50,0]`**, `next_replay_state=succeeded`, `evidence=17`/`36`, **`post_stop_wal_bytes=0`**, **`0` WAL error / `0` action orpheline** |
| Sonde réelle Q09+Q10 (`f834975e`, script `/tmp/` Docker supprimé) | Vrais binaires `unleashd`/`unleash` contre relais HTTP Python loopback (`127.0.0.1` & `localhost`) | Refus immédiat **`246.2 ms` / `262.2 ms`** (`ended`, `refused`, `inference_locality_unknown`, **`0` `/api/show`**, **`0` `/api/chat`**, `observations=[]`, `active_slots=0`) |
| Dossier & Outillage (`HEAD` final) | `validate.py .` (sans `jsonschema` local -> 1 warning attendu), `current_state.py --check .`, `generate_sbom.py --check`, `tools` & `design-package` unit tests | Vérifiés après le commit final de clôture |

## Campagne pré-tag V1 (`g0018`) et socle universel `ADR-25 / worker-missions.v2` (`g0019`) — 6 décembre 2026

Campagne exécutée sur `goal/g0018-v1-qualification-evidence@4f7c4039992c37495230778643a777b0eb7f0322` (intégrant `g0015` AI-Guard v1, `g0016` Chat/V2-71, `g0017` Live Cloud/Audit 4 axes/UI 2026, `/boost` découpage `skills_reports` & `command_form` + icônes OVPT + ancres `release.yml`, `g0018` comblement des `19` `not_run` internes, et `g0019` `ADR-25` Lots 1, 2 et 3).

| Contrôle / Banc (`4f7c4039`) | Commandes / Périmètre | Résultat observé (réel) |
| --- | --- | --- |
| Docker Linux Rust Gates | `fmt --check`, `clippy --workspace --all-targets --all-features --locked --offline -- -D warnings`, `RUSTDOCFLAGS="-D warnings" doc`, `TS_RS_DRIFT=0` | **`code 0`** |
| Docker Linux Test Campaign | `cargo +1.94.1 test --workspace --all-features --locked --offline --no-fail-fast` | **`2 254` passés, `0` échec, `103` ignorés** |
| Docker Linux Fixture `--ignored` | `unleash`, `unleash-process-host`, `unleash-agent-worker` (hors `live_`/`t_f002_mysql_`/enfants) | **`54` passés, `0` échec** |
| macOS Apple Silicon hôte | `cargo-deny --offline check` + `cargo +1.94.1 test --workspace --all-features --locked --offline` | **`2 279` passés, `0` échec, `112` ignorés** |
| macOS Fixture `--ignored` | Inclut `t_f001_001_macos_default_rendezvous_starts_the_real_daemon` & Seatbelt | **`58` passés, `0` échec** |
| Tests live cloud bornés | `UNLEASH_LIVE_TESTS=1` (`claude-haiku-5-5` & `gpt-6-luna`) : `live_cloud_plumbing` + `live_cloud_chat_e2e` | **`5` passés (`3+2`), `0` échec**, zéro octet secret dans SQLite/WAL/IPC |
| GUI Renderer + Chromium | `format:check`, `typecheck`, `lint`, `vitest run`, `vite build` (`index` `306,41 kB`) + Playwright `320/390/768/1440 px` clair/sombre | **`61` fichiers / `487` tests passés**, `0` erreur JS, `0` débordement |
| Outillage, SBOM & Standalone | `tools/test_*.py`, `generate_sbom.py --check`, `check_standalone_dependencies.py`, `validate.py .`, audit `240` `EV-*.json` | **`37` OK (`1` skip `dpkg`), SBOM OK, Standalone OK, `0 errors`, `0` artefact/témoin manquant** |

### Bilan réconcilié des `240` preuves `qualification/evidence/EV-*.json` (`4f7c4039`)

- **`22 passed`** (`+11` vs `e39d2431` : `EV-F005-007`, `EV-F006-005`, `EV-F007-004`, `EV-F007-007`, `EV-F007-011`, `EV-F007-015`, `EV-F010-002`, `EV-F010-005`, `EV-F010-008`, `EV-F011-009`, `EV-F018-006` promues après exécution réelle Linux + macOS avec `clauses_not_run = []` et `external_gates = []`).
- **`216 partial`** (`+8` ex-`not_run` internes désormais exécutées avec limites V1 honnêtes documentées : `EV-F004-009/010`, `EV-F009-006/007/012`, `EV-F010-007/010`, `EV-F011-007` ; `EV-F001-001` enrichie du témoin natif macOS ; `EV-F012-012` enrichie des `5/5` tests live `claude-haiku-5-5` / `gpt-6-luna` tout en conservant `gpt-6.1-sol` / `claude-fable-5-2` sous `EXT-MODEL` ; `EV-F001-008`, `EV-F012-001`, `EV-F017-001/006` enrichies des suites `ADR-25`).
- **`2 not_run`** (`-19` : **`0` `not_run` interne restant** ; seules subsistent les `2` exigences matérielles `EXT-OS` `EV-F018-003` [reboot inter-boot] et `EV-F018-008` [mise en veille/hibernation OS]).
- **`0 failed`** ; **`0`** chemin d’artefact brisé ; **`0`** témoin absent des journaux réels ; **`240/240`** commandes `/bin/sh -n` rc `0`.
- Remise croisée `ADR-25` / `worker-missions.v2` consignée dans [`qualification/aifm/v2-handoff.md`](../aifm/v2-handoff.md).
