# M6 — Sécurité, confinement `strict`, adaptateur AI-Guard et reprise/sauvegarde

Évaluation du jalon M6 (`F017` `security-sandbox-broker-guard`, `F018` `recovery-backup-maintenance`) sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (banc Docker Linux `unleash-bench-m4b-20261125`).

## Gates internes vérifiées (`e39d2431`, Pistes A, B, C, D)

- **F017 — Broker d'actions, isolation `strict` Q-05 (`W3A` / `SEC-002`), confidentialité & AI-Guard (`W3B` + Piste B + Piste C)** :
  - Socle `t_f017_001..012`, `t_f017_regressions` (`36`), `e2e_m6_security_audit` (`6`), `t_audit_w3a_strict_isolation` (`17` + `t_audit_track_b_malformed_bootstrap_is_scrubbed_and_removed`), `t_f017_guard_adapter` (`7`), `t_audit_w3b_guard_redaction` (`3`) et `t_audit_w3b_keyring` (`5`).
  - **Renforcements Piste B (`e39d2431`)** : rédaction et suppression bootstrap `argv`/env du daemon par défaut (`track_b_priv001_*`), rejet de sauvegarde avec arguments non expurgés et restauration propre de toutes les `30` formes d'arguments SQLite (`track_b_a02_102_*`), échec fermé HTTPS mTLS sans certificat client et connexion mTLS réelle (`track_b_priv003_*`), expiration TTL/capacité de session dans `secret_bridge` (`t_priv_002_*`), et révocation/expiration atomique d'approbation terminal libérant les réservations du pool en transaction unique (`track_b_a04_105_*`, `track_b_a04_106_*`, `store_a04_105_*`, `store_a04_106_*`).
  - **Renforcements Piste C (`e39d2431`)** : contrôles exacts `nlink`/`mode`/`uid` des clés mTLS (`client_key_pem_enforces_nlink_exact_modes_and_owner_checks`) et rejet strict hors enum des `11` codes d'erreur AIFM (`error_decoder_rejects_unknown_error_code_outside_11_contract_codes`, `R7-011`).
  - **Rattachement `R7-008`** : `T-F017-013` est rattachée explicitement à `EV-F017-007` dans [.claude/features/F017-ai-guard-integration/tests.md](../../.claude/features/F017-ai-guard-integration/tests.md) (ligne 19), avec ses témoins (`t_m1_request_backup_ipc`, `e2e_m2_terminal_recovery::...::c5_scenarios`, `t_f012_connect_ipc`, `provider_probe_mandates`).
- **F018 — Sauvegarde, rotation physique, restauration et diagnostic `ReadOnlyRecovery`** :
  - Campagne `t_f018_*`, `t_audit_w1a_restore_workers` (`9`, dont `fun007_worker_channel_eof_*`), `t_audit_w1d_reliability` (`3`), `t_v1_ipc_3b_a`, **renforcements Piste A** (`t_a01_103_*`, `t_g0011_a01_003_*`, `t_g0011_corrupt_ledger_process_identity_returns_none_conservatively`) et **Piste D** (`qualifTrackD::GUI-003` bloquant la restauration d'une sauvegarde invalide).

## Preuves réconciliées `EV-F017 / EV-F018` (`e39d2431` + `revue-18.md`)

| Feature | `passed` | `partial` | `not_run` | `failed` | Total | Observations exactes (`e39d2431` + `revue-18.md`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F017` (`security-sandbox-broker-guard`) | `0` | `12` | `0` | `0` | `12` | `EV-F017-001, 002` reclassées `partial` (`revue-18.md` : skill contradictoire + invocation réelle proposant une action interdite via broker ; médiation issue d'un worker + scellement structurel hors broker sur `GitLocalWrite`/`ProcessExec`/`NetworkEgress`/`TerminalInput`) ; `EV-F017-004, 006, 007, 009` `partial` (`A06-105, 106, 207, 311`, `R7-008`, `EXT-GUARD` sur `007,009`) ; `003,005,008,010,011,012` `partial` (`EXT-GUARD`/`EXT-OS`/`EXT-LINUX-ISOLATION`). |
| `F018` (`recovery-backup-maintenance`) | `0` | `7` | `3` | `0` | `10` | `EV-F018-004` reclassée `partial` (`revue-18.md` : parcours E2E daemon unique compteur=1 -> reçu perdu -> `InspectRecovery(unknown)` -> `RecordObservation` -> `ReconcileAction`/`ResolveActionOutcome` -> reprise `WorkflowRun` bloqué sans injection Store) ; `EV-F018-002, 007` `partial` (`R7-002`, `A06-107, 203`, `EXT-OS` sur `002`) ; `001,005,009,010` `partial` ; `EV-F018-003, 006, 008` `not_run`. |
| **Total M6 (`2` features)** | **`0`** | **`19`** | **`3`** | **`0`** | **`22`** | **`0 failed`** ; `0` `passed`, `19` `partial`, `3` `not_run`. |

## Portes externes et scénarios internes distincts (`R7-006`)

1. **Scénario interne `not_run` indépendant des portes OS/distribution (`R7-006`)** :
   - **`EV-F018-006`** (`T-F018-006`, `external_gates: []`) : réconciliation locale `AccountingMismatch` sur divergences de coûts et fournisseurs inconnus jusqu'à neutralisation locale (à rédiger et exécuter localement sans dépendre d'`EXT-OS` ni d'`EXT-DIST`).
2. **Autres lignes `EV-F018` `not_run` et clauses `partial` internes** :
   - `EV-F018-003` (redémarrage hôte / séparation poignées locales vs distantes inter-boot, `EXT-OS`), `EV-F018-008` (mise en veille / hibernation OS réelle, `EXT-OS`), clauses ouvertes de `EV-F017-001, 002` (`revue-18.md`), `EV-F017-004, 006, 007` (UID OS distinct, expiration horloge daemon, injection de prompt E2E avec `SecretResolutionSpy`, mutation `T-F017-013`) et `EV-F018-001, 002, 004, 007, 009` (`revue-18.md`, `C7`, `C8`, `C12`, `StartRun(K)` perdu post-restauration, `CapsuleCoverage::Partial`/supprimée).
3. **Portes externes bloquantes (`EXT-*`)** :
   - **`EXT-LINUX-ISOLATION` (`F017`)** : exécution non privilégiée réelle `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` sur hôte/VM Linux nu autorisant les user namespaces (`AppArmor`).
   - **`EXT-GUARD` (`F017`)** : endpoint AI-Guard OVPT réel (TLS, contrat/révocation, latence, audit corrélé pour `EV-F017-007..012`).
   - **`EXT-OS` & `EXT-DIST` (`F017` / `F018`)** : trousseau OS déverrouillé (`Keychain` / `Secret Service` D-Bus), dialogue natif desktop GUI remplaçant `NoInteractiveChannel` hors TTY, `Rust (macos-latest)` Seatbelt sur `e39d2431`, service utilisateur `launchd` / `systemd --user` au logout, et `EV-F018-003,008`.
