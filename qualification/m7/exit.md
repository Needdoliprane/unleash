# M7 — Distribution, packaging, updater, conformité OSS et bilan V1

Évaluation du jalon M7 et bilan consolidé du socle V1 sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (vérifié dans le banc Docker Linux `pub16` et par les contrôles packaging hôtes avant clôture documentaire W3C).

## Composants M7, sécurité (`SEC-006`) et AIFM Tranche 1 livrés et vérifiés

- **Mise à jour signée et rollback (`unleash-update`, `20` tests : `6` unitaires + `14` [`t_update_lifecycle`](../../crates/unleash-update/tests/t_update_lifecycle.rs))** :
  - Vérification Ed25519 sur JSON canonique RFC 8785 avec séparation de domaine (`RELEASE_MANIFEST_SIGNATURE_DOMAIN`), politique de canal et anti-downgrade (`UpdatePolicy`), téléchargement borné en streaming avec SHA-256 (`DownloadConfig`), échange atomique avec sauvegarde préalable et retour arrière automatique (`execute_signed_update`), réconciliation des rollbacks orphelins (`inspect_orphan_rollbacks`, `reconcile_orphan_rollbacks`), exécuté hors protocole daemon sur commande utilisateur explicite (`Q-16`, `ADR-14`).
- **Ancres d'updater compile-time (`SEC-006`), ponts GUI & CLI (`crates/unleash-gui/src/{update_bridge,secret_bridge,state}.rs`)** :
  - [`GuiUpdaterPolicy::from_compile_time_env`](../../crates/unleash-gui/src/update_bridge.rs) lit exclusivement les ancres compile-time `option_env!("UNLEASH_RELEASE_MANIFEST_URL")` et `option_env!("UNLEASH_RELEASE_PUBLIC_KEY_HEX")` (validation stricte HTTPS exclusif + clé publique Ed25519 32 octets / 64 chiffres hex via `parse_ed25519_public_key_hex`, zéro lecture de variable d'environnement runtime non fiable), en restant strictement *fail-closed* `UpdaterNotConfigured` par défaut tant que les ancres de distribution ne sont pas injectées à la compilation (`EXT-DIST`). Vérifié par les `3` tests unitaires dans `unleash_gui::update_bridge::tests` (`unset_compile_time_anchors_remain_fail_closed_updater_not_configured`, `invalid_url_or_malformed_key_fails_closed_updater_not_configured`, `valid_https_url_and_ed25519_hex_key_constructs_verified_policy`), `t_m7_gui_bridges` (`2`) et `t_m7_update_cli` (`2` sur vrai binaire `unleash`).
  - [`GuiAppState`](../../crates/unleash-gui/src/state.rs#L148-L150) câble désormais `OsNativeKeyring::detect_default()` (`t_audit_w3b_keyring` : `4` platform + `1` gui passés), tandis que [`secret_bridge`](../../crates/unleash-gui/src/secret_bridge.rs#L11-L16) reste fail-closed sur `NativeSecretImportState::NoInteractiveChannel` hors TTY jusqu'au câblage d'un dialogue mot de passe natif GUI (`EXT-OS` ; un commentaire obsolète à la ligne 14 de `secret_bridge.rs` cite encore `UnavailableOsKeyring`).
- **Packaging reproductible, SBOM CycloneDX 1.5 et workflow durci (`SEC-006`, `ADR-14`, `Q-06`)** :
  - [`tools/generate_sbom.py`](../../tools/generate_sbom.py) maintient [`qualification/packaging/sbom.cdx.json`](../packaging/sbom.cdx.json) (`30 024` lignes, CycloneDX `1.5`, **`1 135` composants** : `21` crates workspace Cargo incluant `unleash-aifm-bootstrap`, `672` crates Cargo externes, `442` paquets npm externes ; `generation_mode = lockfile-only-offline`, `third_party_license_resolution = pending-ext-oss`) et [`qualification/packaging/THIRD-PARTY-LICENSES`](../packaging/THIRD-PARTY-LICENSES) (`1 231` lignes).
  - [`tools/source-package.py`](../../tools/source-package.py) génère une archive `.tar.gz` reproductible octet par octet ; vérifiée avec `generate_sbom.py --check` (`OK`) et **`16` tests `unittest` `OK`** (`tools/test_sbom.py`, `tools/test_source_package.py`).
  - [`.github/workflows/release-package.yml`](../../.github/workflows/release-package.yml) épingle toutes ses actions (`actions/checkout`, `actions/setup-python`, `actions/upload-artifact`) à des SHAs complets de 40 caractères avec permissions minimales (`contents: read`, `persist-credentials: false`), contrôle SBOM/notices/checksums `SHA256SUMS`, syntaxe validée par `yaml.safe_load`, et porte de signature explicite *fail-closed* sur les secrets `EXT-DIST` / `EXT-OSS` (jamais de fausse signature).
- **AIFM Worker Pull Tranche 1 (`ADR-24`, `unleash-aifm-bootstrap`)** :
  - Crate modulaire autonome par défaut (`14` unitaires `unleash-aifm-bootstrap` + `11` intégration + `1` binaire CLI réel `--ignored` dans [`t_g0010_aifm_worker_pull.rs`](../../crates/unleash-daemon/tests/t_g0010_aifm_worker_pull.rs) = **`26` tests `passed`** sur `d68ec0ff`), validée sur double HTTPS mTLS (`fetch`, `apply`, épinglage `abc@7`/`abc@8`, `503 Retry-After`, refus `403`, conflit `409`, perte `/acknowledge`).

## Vérification exécutée sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255`

| Contrôle / Banc (`d68ec0ff`) | Environnement / Commandes | Résultat observé (réel) |
| --- | --- | --- |
| Docker Rust Gates (`pub16`) | `cargo +1.94.1 fmt --all -- --check`, `clippy --workspace --all-targets --all-features -- -D warnings`, `RUSTDOCFLAGS="-D warnings" doc`, `build` 4 binaires (`unleash`, `unleashd`, `unleash-process-host`, `unleash-agent-worker`) | **`code 0`** sur les 4 contrôles |
| Docker Rust Test Campaign (`pub16`) | `cargo +1.94.1 test --workspace --all-features --locked --offline --no-fail-fast` (`248` suites) | **`1 769 passed, 0 failed, 79 ignored`** |
| Docker Fixture & `--ignored` (`pub16`) | `fix-all` (`--ignored --skip live_ --skip t_f002_mysql_ ...`), `fix-f003`, `fix-g0010`, `fix-w3b` | `fix-all`: **`44 passed, 0 failed`** ; `fix-f003`: **`11 passed`** ; `fix-g0010`: **`1 passed`** ; `fix-w3b`: **`3 passed, 1 ignored`** |
| Docker GUI Renderer (`pub16`) | `pnpm install --frozen-lockfile --offline`, `typecheck`, `eslint --max-warnings 0`, `prettier --check`, `vitest run`, `vite build` | **`code 0`** — **`12` Test Files / `92` Tests `passed`** ; build `vite` vert |
| Packaging & SBOM hôte (`d68ec0ff`) | `generate_sbom.py --check`, `python3 -B -m unittest tools/test_sbom.py tools/test_source_package.py -v`, `yaml.safe_load('.github/workflows/release-package.yml')` | **`OK`** — **`16` tests `OK`**, SBOM à jour, YAML valide |
| `Rust (macos-latest)` & `cargo-deny` | Dernière passe verte sur CI `776fe9b6` ; non rejouées localement sur `d68ec0ff` (absences `cargo-deny` dans Docker et SDK hors ligne hôte) | **`pending`** — exécution attendue sur GitHub Actions après intégration sur `dev` (`actionlint` non installé sur l'hôte) |

## Bilan consolidé des `240` preuves `qualification/evidence/EV-*.json` (`d68ec0ff`)

Chaque fichier `EV-*.json` a été réconcilié contre l'arbre réel et les journaux `d68ec0ff` (`1 500` références uniques vérifiées en Python, `0` référence inexistante, `0` sur-revendication) :

| Feature | Jalon | `passed` | `partial` | `not_run` | `failed` | Total | État sémantique honnête (`d68ec0ff`) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| `F001` | M0 | `7` | `3` | `0` | `0` | `10` | IPC/autorité/backpressure/reconnexion `DOC-005` (`EV-001..003` sous `EXT-OS`). |
| `F002` | M0 | `5` | `5` | `0` | `0` | `10` | SQLite WAL/backup `FUN-001/009/010` + `W1-R` (`EXT-MYSQL` 23 tests & `EXT-OS`). |
| `F003` | M2 | `7` | `4` | `0` | `0` | `11` | Admission 5/50, worker binaire, `FUN-007` EOF (`008` `passed` ; `002,009,010,011` `partial` dont `009` `EXT-MODEL`). |
| `F011` | M2 | `7` | `1` | `2` | `0` | `10` | PTY/reconcile/c5 (`005` `passed` ; `002` `partial` `EXT-OS` ; `007,009` `not_run`). |
| `F012` | M2 | `8` | `10` | `0` | `0` | `18` | Routeur/Context v2/`R01..R05` sur doubles (`EXT-MODEL` / `EXT-MODEL-LOCAL` ouverts). |
| `F005` | M3 | `4` | `5` | `1` | `0` | `10` | Workflows/gardes/Q-20 runtime (`EV-F005-007` `not_run`). |
| `F006` | M3 | `6` | `3` | `1` | `0` | `10` | Compilateur `W2A`/AST/publication (`EV-F006-005` `BoundOverflow` `not_run`). |
| `F007` | M3 | `0` | `14` | `4` | `0` | `18` | Studio 22 ops & `t_f007_016` niveau seul (`004,007,011,015` `not_run`). |
| `F008` | M3 | `4` | `6` | `0` | `0` | `10` | Contrats scellés/`JUnit`/`Go test -json` (`W2C` `27` tests). |
| `F009` | M4 | `1` | `8` | `3` | `0` | `12` | Discovery/indexation/receipts (`006,007,012` `not_run`). |
| `F010` | M4 | `1` | `6` | `5` | `0` | `12` | Worktrees/`FUN-008`/CAS (`002,005,007,008,010` `not_run`). |
| `F004` | M5 | `0` | `10` | `2` | `0` | `12` | Délégation N+2/N, `FUN-011/012` (`009,010` `not_run`). |
| `F013` | M5 | `0` | `12` | `0` | `0` | `12` | Connecteurs HTTP loopback + PKCE `W2D` (`EXT-DOC` ouvert). |
| `F014` | M5 | `0` | `16` | `0` | `0` | `16` | GUI `92/92` Vitest + `unleash-gui` + `SEC-006` (`EXT-OS`, `GATE-GUIDED`, `EXT-DIST` ouverts). |
| `F015` | M5 | `2` | `15` | `0` | `0` | `17` | `58/58 PAR-*`, `204/204` IPC, `108/108` cmds TUI `FUN-004`, `W3E`, CLI réel (`EXT-OS`). |
| `F016` | M5 | `0` | `12` | `0` | `0` | `12` | Rapports/coûts `D016`/Q-12/`DOC-005` (`W3F`, Store 2D/2F, IPC 3B-D). |
| `F017` | M6 | `6` | `6` | `0` | `0` | `12` | Broker/W3A `bwrap+seccomp`/W3B `HttpGuardAdapter` & `OsNativeKeyring` (`EXT-GUARD`/`EXT-OS`/`EXT-LINUX-ISOLATION`). |
| `F018` | M6 | `3` | `4` | `3` | `0` | `10` | Capsule/`FUN-001/009/010`/`W1-R` (`003,006,008` `not_run`). |
| `F019` | M5 | `5` | `13` | `0` | `0` | `18` | Automatisations/replay/`forbidden`/`AUTO-01..04` (`001,003,004,013,015 passed` ; `005` formulaire GUI/TUI & `018` `partial` internes ; `11` `partial` sous `EXT-BROWSER`/`EXT-OS`/`EXT-LINUX-ISOLATION`/`EXT-MODEL-LOCAL`). |
| **Total V1** | **M0–M7** | **`66`** | **`153`** | **`21`** | **`0`** | **`240`** | **`0 failed` ; 100 % des `verified_tests` exécutés et tracés à `d68ec0ff`** |

## Séparation explicite des restes à faire avant release V1

### A. Travaux internes restants (hors portes externes)
1. **Couverture nominative & cas limites (`21` `EV-*` `not_run` + sous-clauses `partial`)** : tests unitaires/E2E dédiés pour `F005-007`, `F006-005` (`BoundOverflow`), `F007-004/007/011/015`, `F009-006/007/012`, `F010-002/005/007/008/010`, `F011-007/009`, `F004-009/010`, `F018-003/006/008`, et compléments internes sur les lignes `partial` (dont `F002-005` table unique manquante & surface d'erreur CLI, `F003-002/010/011`, `F007-016` matrice rôle/skill, `F018-001/009`, `F019-005` formulaire GUI/TUI quantité négative, `F019-018` et sous-clauses internes de `F004`/`F005`/`F006`/`F008`/`F009`/`F010`/`F012`/`F015`/`F016`).
2. **Dialogue natif GUI de saisie de secret** : raccorder un dialogue mot de passe OS natif dans `crates/unleash-gui/src/secret_bridge.rs` hors TTY (levant `NativeSecretImportState::NoInteractiveChannel` sous `EXT-OS`), et nettoyer l'ancien commentaire doc mentionnant `UnavailableOsKeyring`.
3. **Relance CI `dev` post-fusion Pub #16** : vérifier le passage vert de `Rust (macos-latest)` (dont `45` tests `[cfg(target_os = "macos")]` + Seatbelt et stabilité des timeouts élargis CI #15) ainsi que `cargo-deny check` et `actionlint` sur workflows.

### B. Portes externes / humaines / vendeur bloquantes (`EXT-*` et `GATE-GUIDED`)
| Porte / Critère | Propriétaire | Pièces et preuves externes manquantes avant clôture release V1 |
| --- | --- | --- |
| **`EXT-GUARD`** | OVPT / Partenaire AI-Guard | Endpoint AI-Guard réel, contrat/version en production, authentification, révocation, pannes et audit corrélé (`HttpGuardAdapter` qualifié uniquement sur double HTTP loopback). |
| **`EXT-DOC`** | Louis / OVPT | Clients OAuth officiels `ovpt_official` Google Drive et OneDrive (ou décision `bring_your_own` Q-08) et comptes/jetons de test réels Drive, OneDrive et Notion (Q-09). |
| **`EXT-LINUX-ISOLATION`** | Infrastructure Linux dédiée | Exécution non privilégiée réelle `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` sur hôte/VM Ubuntu 24.04/26.04 autorisant les user namespaces (`AppArmor`). |
| **`EXT-MYSQL`** | Infrastructure DB | Serveur MySQL 8.4 TLS dédié pour exécuter les `23` tests `t_f002_mysql_*` actuellement ignorés/sautés en banc hors ligne. |
| **`EXT-OS`** | Louis / CI / Runner matrice | Matrice `ADR-14` (`macOS 15–27 Apple Silicon`, `Ubuntu 24.04/26.04 LTS x86_64`) : trousseau OS déverrouillé + dialogue natif GUI, `launchd`/`systemd --user` au logout, `ext4` `fsync`, WebView OS réelle (`Wry`/WebKit/WebKitGTK), IME système, lecteurs `VoiceOver`/`Orca` (`WCAG 2.2 AA`), et scénarios E2E `A–O, W–Z` sur binaires distribués. |
| **`EXT-DIST`** | Louis / OVPT | Developer ID OVPT, Hardened Runtime + notarisation agrafée DMG, Windows Authenticode, paquets `.deb` Ubuntu, injection compile-time des ancres de production `UNLEASH_RELEASE_MANIFEST_URL` et `UNLEASH_RELEASE_PUBLIC_KEY_HEX` (`GuiUpdaterPolicy` / `release-package.yml`), preuve d'installation/mise à jour signée/rollback/désinstallation (`Q-16`), et accord explicite de tag/push sur `main`. |
| **`EXT-OSS`** | Louis / OVPT | Antériorité marque, raison sociale OVPT, adresse sécurité dédiée (`EXT_OSS_ATTESTED`), résolution complète des licences tierces au-delà du mode `lockfile-only-offline` (`third_party_license_resolution = pending-ext-oss`) et SBOM/notices par artefact binaire distribué (`Q-06`). |
| **`EXT-BROWSER`** | Louis / Runner dédié | Appairage `Chrome for Testing` + `chromedriver` du même build épinglés par SHA-256 (`Q-18`) sur macOS `arm64` et Ubuntu `x86_64`, et exécution réelle `F019` contre DOM hostile / proxy egress / reprise. |
| **`EXT-MODEL`** | OVPT / Louis | Clés coffre CI et qualification payante des profils intelligents `gpt-6.1-sol` et `claude-fable-5-2` confrontés aux factures fournisseur (`Q-07`). |
| **`EXT-MODEL-LOCAL`** | Louis / Machines H1 & H2 | Serveurs et poids épinglés réels `Ollama`, `LM Studio` et `llama-server` (`Qwen3-8B` Q4_K_M + embedding) sur `H1`/`H2` (`Q-19`), OOM, `local_only`, et réactivation du test `generation_ipc` (`RETEX-015`). |
| **`GATE-GUIDED` (UX `Q-20`)** | Louis / Panel utilisateurs | **`5` sessions GUI + `3` sessions TUI** non-développeurs (comptable, particulier, développeur) sur WebView OS native et TUI réelle + validation esthétique finale de Louis, confrontées aux seuils de [guided-automation-experience.md](../../.claude/design/guided-automation-experience.md). |
