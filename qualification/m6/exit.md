# M6 — Sécurité, confinement `strict`, adaptateur AI-Guard et reprise/sauvegarde

Évaluation du jalon M6 (`F017` `security-sandbox-broker-guard`, `F018` `recovery-backup-maintenance`) sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (banc Docker Linux `pub16`).

## Gates internes vérifiées (Docker `pub16` sur `d68ec0ff`)

- **F017 — Broker d'actions, isolation `strict` Q-05 (`W3A` / `SEC-002`), trousseau & AI-Guard (`W3B` / `SEC-001, SEC-003`)** :
  - Matrice `crates/unleash-action-broker/tests/t_f017_001`..`012` (`14` tests) + `t_f017_regressions` (`36`) + `6` unitaires + [`e2e_m6_security_audit.rs`](../../crates/unleash-daemon/tests/e2e_m6_security_audit.rs) (`6`).
  - **Câblage Linux `bwrap` + `--seccomp <fd>` + pont UDS↔TCP (`SEC-002` / Wave 3A)** : [`QualifiedHostIsolationProbe`](../../crates/unleash-action-broker/src/isolation.rs#L236-L302) ne retourne plus de refus codé en dur ; `unleash-platform` et `unleash-process-host` câblent le filtre `--seccomp <fd>` et le pont `EgressUnixBridge` / `SyncEgressUnixBridge` dans `--unshare-net` avec coupure immédiate sur `revoke()`, vérifiés sur les suites `t_audit_w3a_strict_isolation` (`1` broker + `6` platform + `10` process-host = **`17` tests `passed`**) et `t_f017_strict_isolation_and_egress` (`13`). *(L'exécution en environnement Linux nu autorisant les user namespaces non privilégiés reste sous `EXT-LINUX-ISOLATION`.)*
  - **Adaptateur AI-Guard HTTP/HMAC, rédaction & trousseau OS (`SEC-001`, `SEC-003` / Wave 3B)** :
    - `t_f017_guard_adapter` (`7` + `5` unitaires `unleash-guard-adapter`) et [`t_audit_w3b_guard_redaction.rs`](../../crates/unleash-daemon/tests/t_audit_w3b_guard_redaction.rs) (`3` tests `passed`, exécutés aussi dans `fix-w3b` avec binaire `unleash-process-host`) : câblage `HttpGuardAdapter` dans `unleash-daemon`, `ReadGuardHealth` / `ReadPolicySummary`, `ResolveActionApproval` après `RequireApproval`, masquage des canaris terminal (`canaries.secret`) et rédaction des arguments CLI persistés en SQLite.
    - [`GuiAppState`](../../crates/unleash-gui/src/state.rs#L148-L150) utilise [`OsNativeKeyring::detect_default`](../../crates/unleash-platform/src/keyring.rs) (vérifié sur runners `secret-tool` / `security` dans `t_audit_w3b_keyring` : `4` platform + `1` gui = **`5` passés**, plus `t_m7_gui_bridges` `2`). Côté prompt interactif GUI, [`secret_bridge`](../../crates/unleash-gui/src/secret_bridge.rs#L11-L16) reste fail-closed sur `NoInteractiveChannel` hors TTY tant qu'un dialogue mot de passe natif desktop GUI (`EXT-OS`) n'est pas raccordé (un ancien commentaire doc à la ligne 14 mentionne encore `UnavailableOsKeyring`).
- **F018 — Sauvegarde, rotation physique, restauration et diagnostic `ReadOnlyRecovery`** :
  - Suite `EV-F018-*` : `EV-F018-002`, `004`, `005`, `007`, `009`, `010`, `001` (`t_f018_002_actions_approvals`, `004_reconcile_outcome`, `005_lineage_manifest`, `007_actions_snapshot` `6`, `007_capsule_restore` `1`, `repro_f018_007` `1`, `009_*` `4`, `010_*` `10`, `012..015` `36`).
  - **Remédiations Wave 1A / 1D / 1R** : [`t_audit_w1a_restore_workers.rs`](../../crates/unleash-daemon/tests/t_audit_w1a_restore_workers.rs) (`9` passés : arrêt/drainage des workers avant snapshot de restauration et repli `ReadOnlyRecovery`, réconciliation EOF immédiate `FUN-007`), [`t_audit_w1d_reliability.rs`](../../crates/unleash-daemon/tests/t_audit_w1d_reliability.rs) (`FUN-009` blocage montage réseau avant création de répertoires, `FUN-010` rotation `7+4` avec suppression physique *avant* mise à jour catalogue), et rétention fail-closed de `restore-barrier.json` (`W1-R`, vérifiée aussi en IPC dans `t_v1_ipc_3b_a` `6` + `1`).

## Preuves réconciliées `EV-F017 / EV-F018` (`DOC-001` / `DOC-003`)

| Feature | `passed` | `partial` | `not_run` | `failed` | Total | Observations exactes (`d68ec0ff`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F017` (`security-sandbox-broker-guard`) | `6` | `6` | `0` | `0` | `12` | `EV-F017-001,002,004,006,007,009 passed` ; `EV-F017-003,005,008,010,011,012 partial` (doubles loopback AI-Guard vs `EXT-GUARD`, `011` `EXT-GUARD` & `EXT-MODEL`, trousseau déverrouillé & dialogue GUI / Seatbelt macOS vs `EXT-OS`, hôte userns Linux nu vs `EXT-LINUX-ISOLATION`). |
| `F018` (`recovery-backup-maintenance`) | `3` | `4` | `3` | `0` | `10` | `EV-F018-002,004,007 passed` ; `EV-F018-001,005,009,010 partial` (`001,009` avec `clauses_not_run` internes ; `005,010` sous `EXT-OS` avec `FUN-001/009/010` et `W1-R`) ; `EV-F018-003,006,008 not_run`. |
| **Total M6 (`2` features)** | **`9`** | **`10`** | **`3`** | **`0`** | **`22`** | **`0 failed`** ; fin de la fausse uniformité `12/12 passed` F017 tout en intégrant les vraies suites W3A/W3B/W1A/W1D. |

## Portes externes et limites explicites (`not_run` / ouverts)

1. **`EXT-LINUX-ISOLATION` (`F017`)** : le câblage Linux `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` est testé en banc ; sa qualification en exécution réelle non privilégiée contre des user namespaces restreints (AppArmor Ubuntu 24.04/26.04) requiert un hôte/VM Linux dédié hors conteneur CI/Docker sans userns.
2. **`EXT-GUARD` (`F017`)** : `HttpGuardAdapter` et l'E2E daemon W3B sont qualifiés contre un double HTTP loopback local ; la compatibilité protocolaire, les certificats/identifiants et la latence d'un serveur AI-Guard OVPT réel restent ouverts.
3. **`EXT-OS` & `EXT-DIST` (`F017` / `F018`)** : déverrouillage trousseau réel OS (`Keychain` / `Secret Service` D-Bus), dialogue natif desktop GUI pour `BeginSecretImport` (remplaçant `NoInteractiveChannel` hors TTY), Seatbelt `macos-latest` post-`d68ec0ff`, service utilisateur (`launchd`, `systemd --user` au logout), et les `3` lignes internes `EV-F018-003, 006, 008`.
