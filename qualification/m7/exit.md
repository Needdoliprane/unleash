# M7 — Distribution, packaging, updater, conformité OSS et bilan V1

Évaluation du jalon M7 et bilan consolidé du socle V1 sur `origin/dev@f4122395e4fc45180173c4296d53972e8767bb90` (CI GitHub Actions [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) `5/5` `success`, 1er décembre 2026).

## Composants M7 livrés et vérifiés

- **Mise à jour signée et rollback (`unleash-update`, `20` tests : `6` unitaires + `14` [`t_update_lifecycle`](../../crates/unleash-update/tests/t_update_lifecycle.rs))** :
  - Vérification Ed25519 sur JSON canonique RFC 8785 avec séparation de domaine (`RELEASE_MANIFEST_SIGNATURE_DOMAIN`), politique de canal et anti-downgrade (`UpdatePolicy`), téléchargement borné en streaming avec SHA-256 (`DownloadConfig`), échange atomique avec sauvegarde préalable et retour arrière automatique (`execute_signed_update`), réconciliation des rollbacks orphelins (`inspect_orphan_rollbacks`, `reconcile_orphan_rollbacks`), exécuté hors protocole daemon sur commande utilisateur explicite (`Q-16`, `ADR-14`).
- **Ponts hôte GUI & CLI de mise à jour et d'import de secrets (`crates/unleash-gui/src/{update_bridge,secret_bridge}.rs`, `crates/unleash-cli/tests/t_m7_update_cli.rs`)** :
  - [`GuiUpdaterPolicy`](../../crates/unleash-gui/src/update_bridge.rs) épingle exclusivement côté hôte Rust URL de manifeste HTTPS, trousseau Ed25519, cible, version courante et triple plateforme (`t_m7_gui_bridges` `2` passés, `t_m7_update_cli` `2` passés sur vrai binaire `unleash`).
  - [`secret_bridge`](../../crates/unleash-gui/src/secret_bridge.rs) garantit la capture native hors WebView (`KeyringPort` + tampon `Zeroizing<Vec<u8>> <= 64 Kio`, `INV-052`), avec comportement *fail-closed* `UnavailableOsKeyring` et `NoInteractiveChannel` hors TTY tant que le backend trousseau OS signé (`EXT-DIST`/`EXT-OS`) n'est pas câblé.
- **SBOM CycloneDX 1.5, notices tierces et archive source reproductible (`ADR-14`, `Q-06`)** :
  - [`tools/generate_sbom.py`](../../tools/generate_sbom.py) génère de manière déterministe [`qualification/packaging/sbom.cdx.json`](../packaging/sbom.cdx.json) (`29 999` lignes, `779 466` octets, CycloneDX `1.5`, **`1 134` composants** : `20` workspace Cargo, `672` crates Cargo externes, `442` paquets npm externes ; `generation_mode = lockfile-only-offline`, `third_party_license_resolution = pending-ext-oss`) et [`qualification/packaging/THIRD-PARTY-LICENSES`](../packaging/THIRD-PARTY-LICENSES) (`1 231` lignes, `179 082` octets).
  - [`tools/source-package.py`](../../tools/source-package.py) assemble une archive source `.tar.gz` reproductible octet par octet avec filtrage strict des états locaux (`.claude/state`, `.claude/worktrees`, `.claude/evidence`, `.env` hors `.env.example`, `target`, `node_modules`, `dist`, `.DS_Store`), vérifiée par **`16` tests Python `unittest`** (`tools/test_sbom.py`, `tools/test_source_package.py`) et intégrée dans le workflow [`.github/workflows/release-package.yml`](../../.github/workflows/release-package.yml) (candidats non signés `EXT-DIST`).

## Vérification CI hébergée (`f4122395e4fc45180173c4296d53972e8767bb90`)

Exécution GitHub Actions [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) (`2026-12-01T13:28:50Z` → `2026-12-01T13:56:10Z`, **`5 / 5` jobs `success`**) :

| Job CI (`46656756009`) | Environnement / Commandes | Résultat observé |
| --- | --- | --- |
| `Rust (ubuntu-latest)` (`142675209238`) | `ubuntu-26.04`, `1.94.1-x86_64-unknown-linux-gnu` (`fmt`, `clippy -D warnings`, `test`, `doc -D warnings`, `fixture`, check `ts-rs`) | **`success`** — campagne : `1 526 passed, 0 failed, 77 ignored` (`226` suites) ; fixture : `43 passed, 0 failed, 1 560 filtered` (`226` suites) |
| `Rust (macos-latest)` (`142675209050`) | `macos-26-arm64`, `1.94.1-aarch64-apple-darwin` (`fmt`, `clippy -D warnings`, `test`, `doc -D warnings`, `fixture`, check `ts-rs`) | **`success`** — campagne : `1 558 passed, 0 failed, 86 ignored` (`226` suites) ; fixture : `47 passed, 0 failed, 1 597 filtered` (`226` suites) |
| `GUI Renderer (React/TypeScript)` (`142675208413`) | `pnpm install --frozen-lockfile`, `typecheck`, `eslint --max-warnings 0`, `vitest`, `vite build` (`1 399` modules), diff `ts-rs` | **`success`** — **`9` Test Files / `73` Tests `passed`** (`0` échec) |
| `Dépendances (cargo-deny)` (`142675209091`) | `EmbarkStudios/cargo-deny-action@v2` (`Cargo.toml --all-features check`) | **`success`** — `advisories ok, bans ok, licenses ok, sources ok` |
| `Dossier de conception` (`142675208947`) | `unittest discover -s tools/design-package` + `validate.py .` | **`success`** — **`33` tests `OK` (`0.127s`)** ; **`0 errors, 0 warnings`** (`540` checksums, `440` fichiers manifestés, `204` ops, `58` `PAR-*`, `240` `REQ`) |
| Contrôles packaging locaux (`f4122395`) | `python3 -B -m unittest discover -s tools -p 'test_*.py' -v` + `generate_sbom.py --check` | **`16` tests `OK` (`77.049s`)** ; SBOM et `THIRD-PARTY-LICENSES` à jour |

## Bilan consolidé des `240` preuves `qualification/evidence/EV-*.json`

| Feature | Jalon | Commit contrôlé | `passed` | `not_run` | `failed` | Total | Statut honnête (`INV-048`) |
| --- | --- | --- | ---: | ---: | ---: | ---: | --- |
| `F001` | M0 | `54a94288` | `10` | `0` | `0` | `10` | Socle IPC/autorité macOS (`EXT-OS` ext4/systemd ouvert) |
| `F002` | M0 | `54a94288` | `10` | `0` | `0` | `10` | SQLite WAL/backup (`EXT-OS` ext4/MySQL distant ouverts) |
| `F003` | M2 | `e4b6c702` | `8` | `3` | `0` | `11` | Admission/worker (`EV-F003-002,010,011` `not_run`) |
| `F011` | M2 | `e4b6c702` | `8` | `2` | `0` | `10` | Terminal/PTY (`EV-F011-007,009` `not_run`) |
| `F012` | M2 | `e4b6c702` | `18` | `0` | `0` | `18` | Routeur modèles sur doubles (`EXT-MODEL` / `EXT-MODEL-LOCAL` ouverts) |
| `F005` | M3 | `f4122395` | `5` | `5` | `0` | `10` | Workflows IPC/gardes (`t_v1_ipc_3b_c` + `t_f005_*` en appui) |
| `F006` | M3 | `f4122395` | `6` | `4` | `0` | `10` | Brouillons/compilation/publication |
| `F007` | M3 | `f4122395` | `1` | `17` | `0` | `18` | Studio (`22` ops dans `t_v1_store_2d`, `t_v1_ipc_3b_d` en appui) |
| `F008` | M3 | `f4122395` | `2` | `8` | `0` | `10` | `json_schema` / verdicts (`authorization_evaluations` en `t_v1_store_2f`) |
| `F009` | M4 | `f4122395` | `2` | `10` | `0` | `12` | Connaissance (`9` ops `t_v1_store_2c`, `t_f009_discovery_receipt_ipc` en appui) |
| `F010` | M4 | `f4122395` | `4` | `8` | `0` | `12` | Git/worktrees Q-10 (`t_v1_store_2c` + `git_inspector` en appui) |
| `F004` | M5 | `f4122395` | `0` | `12` | `0` | `12` | Couvert par `t_v1_store_2d` et `t_v1_ipc_3b_b` (`34` ops) sans préfixe `t_f004_nnn_*` |
| `F013` | M5 | `f4122395` | `12` | `0` | `0` | `12` | Loopback complet (`EXT-DOC` OAuth/comptes réels ouverts) |
| `F014` | M5 | `f4122395` | `2` | `14` | `0` | `16` | Hôte Tauri (`73/73` Vitest dans job CI GUI en appui ; WebView OS sous `EXT-OS`) |
| `F015` | M5 | `f4122395` | `12` | `5` | `0` | `17` | `58/58` `PAR-*`, `204/204` IPC, `unleash op` + TUI `TestBackend` |
| `F016` | M5 | `f4122395` | `0` | `12` | `0` | `12` | Rapports/activité/preuves couverts par `t_v1_store_2d` / `t_v1_ipc_3b_d` |
| `F017` | M6 | `f4122395` | `12` | `0` | `0` | `12` | Broker/Seatbelt/Egress/`HttpGuardAdapter` (`EXT-GUARD` & bridge Linux ouverts) |
| `F018` | M6 | `f4122395` | `6` | `4` | `0` | `10` | Capsule/RO recovery/purge (`t_f018_012..015` en appui) |
| `F019` | M5 | `f4122395` | `18` | `0` | `0` | `18` | Automatisations/CSV/replay sans modèle/supervision/Q-20 technique |
| **Total V1** | **M0–M7** | `dev@f4122395` | **`136`** | **`104`** | **`0`** | **`240`** | **Socle code/contrats/CI vert `5/5` ; aucune `EV-*` fabriquée** |

## Inventaire exhaustif des portes externes restantes avant release V1 (`EXT-*`)

Conformément à `.claude/plans/readiness-checklist.md` et `INV-048`, le code interne, les contrats IPC (`204/204`), la parité (`58/58` `PAR-*`) et le packaging candidat non signé sont implémentés et verts en CI (`5/5`), mais la publication release V1 reste conditionnée aux portes externes suivantes :

| Porte / Critère | Propriétaire | Pièces et preuves manquantes avant clôture release V1 |
| --- | --- | --- |
| **`EXT-GUARD`** | OVPT / Partenaire AI-Guard | Endpoint AI-Guard réel, contrat/version en production, authentification, révocation, pannes et corrélation d'audit (`HttpGuardAdapter` n'est testé que sur double loopback). |
| **`EXT-DOC`** | Louis / OVPT | Enregistrement clients OAuth officiels `ovpt_official` Google Drive et OneDrive (sinon bascule documentée `bring_your_own` Q-08) et comptes/jetons de test réels Drive, OneDrive et Notion (Q-09). |
| **`EXT-OS`** | Louis / CI / Runner matrice | (1) Câblage relais UDS↔TCP dans `--unshare-net` et `--seccomp <fd>` dans `unleash-process-host` afin de lever le refus *fail-closed* `linux_bwrap_seccomp_and_egress_bridge_not_wired_in_host` de [`QualifiedHostIsolationProbe`](../../crates/unleash-action-broker/src/isolation.rs#L275-L293) ; (2) dialogue natif OS + backend trousseau OS réel dans `secret_bridge` (levant `UnavailableOsKeyring` / `NoInteractiveChannel`) ; (3) essais sur toute la matrice `ADR-14` (`macOS 15/26/27 Apple Silicon` et `Ubuntu 24.04/26.04 LTS x86_64`) : `systemd --user` / `launchd` au logout, `ext4` `fsync`, WebView OS réelle (`Wry`/WebKit/WebKitGTK), IME natif, `VoiceOver`/`Orca` (`WCAG 2.2 AA`), et scénarios E2E `A–O, W–Z` sur binaires distribués. |
| **`EXT-DIST`** | Louis / OVPT | Adhésion Apple Developer OVPT et certificats Developer ID, Hardened Runtime + notarisation agrafée DMG, paquets `.deb` Ubuntu, clés publiques Ed25519 de production pour `unleash-update` / `GuiUpdaterPolicy`, preuve d'installation/mise à jour signée/rollback/désinstallation sur matrice `ADR-14` (`Q-16`), et autorisation explicite de tag/push sur `main`. |
| **`EXT-OSS`** | Louis / OVPT | Recherche d'antériorité de marque, raison sociale OVPT et adresse de sécurité dédiée ; résolution complète des licences tierces au-delà du mode `lockfile-only-offline` (`third_party_license_resolution = pending-ext-oss`) et génération SBOM + notices pour chaque binaire distribué (`.deb`, `.dmg` — `Q-06`). |
| **`EXT-BROWSER`** | Louis / Runner dédié | Appairage `Chrome for Testing` + `chromedriver` du même build épinglés par SHA-256 (`Q-18`) sur macOS `arm64` et Ubuntu `x86_64`, et exécution réelle `F019` contre DOM hostile / proxy egress / reprise. |
| **`EXT-MODEL`** | OVPT / Louis | Provisioning clés de coffre CI et qualification payante finale des profils intelligents `gpt-6.1-sol` et `claude-fable-5-2` avec confrontation des coûts catalogue aux factures fournisseur (`Q-07`). |
| **`EXT-MODEL-LOCAL`** | Louis / Machines H1 & H2 | Serveurs et poids épinglés réels `Ollama`, `LM Studio` et `llama-server` (`llama.cpp`) avec `Qwen3-8B` Q4_K_M et embedding sur profils de référence `H1`/`H2` (`Q-19`), OOM, `local_only`, et réactivation du test fixture `generation_ipc` (`RETEX-015`). |
| **Test UX non-développeur `Q-20` (`GATE-GUIDED`)** | Louis / Panel utilisateurs | Sessions d'observation humaines (profils comptable, particulier, développeur) sur build réel GUI WebView et TUI réelle confrontées aux seuils de compréhension et de durée de [guided-automation-experience.md](../../.claude/design/guided-automation-experience.md). |
