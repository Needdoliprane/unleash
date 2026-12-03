# g0008-m7 — Recette V1, distribution, `unleash-update`, SBOM et conformité OSS

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (banc Docker `pub16`) ; rapport [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md)

## Objectif

Livrer le pipeline d'updater signé `unleash-update` (`Q-16`, `ADR-14`), les ponts hôte `GuiUpdaterPolicy` (ancres compile-time `SEC-006`) et `KeyringPort`/`secret_bridge`, le bootstrap modulaire AIFM Tranche 1 (`ADR-24`), le SBOM CycloneDX 1.5, les notices `THIRD-PARTY-LICENSES`, l'archive source reproductible et consolider l'inventaire réel des preuves V1 et des portes externes `EXT-*`.

## Critères de sortie

- [x] `unleash-update` (Ed25519/JCS RFC 8785, rollback, orphelins, `20` tests), `GuiUpdaterPolicy::from_compile_time_env` (`SEC-006`, `3` unitaires + `t_m7_gui_bridges`), `unleash update` CLI (`t_m7_update_cli`) et `unleash-aifm-bootstrap` (`14` unitaires + `12` tests `t_g0010_aifm_worker_pull`).
- [x] SBOM CycloneDX 1.5 (`1 135` composants dont `21` crates workspace), `THIRD-PARTY-LICENSES`, `tools/source-package.py` reproductible octet par octet (`16` tests `unittest` packaging/SBOM) et [`.github/workflows/release-package.yml`](../../../../.github/workflows/release-package.yml) épinglé SHA-40 fail-closed.
- [x] Preuves réconciliées `qualification/evidence/` (`67 passed, 152 partial, 21 not_run, 0 failed` ; `1 500` références de tests uniques vérifiées), rapports `m3..m7/exit.md` et `RETEX-017` consignés, dossier `validate.py` (`0 errors, 0 warnings`).
- [ ] Portes externes de release V1 (`EXT-GUARD`, `EXT-DOC`, `EXT-LINUX-ISOLATION`, `EXT-MYSQL`, `EXT-OS`, `EXT-DIST`, `EXT-OSS`, `EXT-BROWSER`, `EXT-MODEL`, `EXT-MODEL-LOCAL`, `GATE-GUIDED`), `21` `EV-*` `not_run` + relance CI `Rust (macos-latest)` & `cargo-deny` sur `dev`.

## Actions de clôture ouvertes

Socle technique, remédiations d'audit W1–W3, `SEC-006`, AIFM Tranche 1 et packaging candidat verts localement en Docker `pub16` et packaging hôte sur `d68ec0ffb6ec76f8132fa4f43492fec42805d255` ; bilan consolidé et séparation travaux internes vs portes externes dans [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md#séparation-explicite-des-restes-à-faire-avant-release-v1).

| Porte externe / Suite ouverte | Statut | Pièces attendues de Louis / OVPT |
| --- | --- | --- |
| `EXT-DIST` & `EXT-OSS` | Bloqué externe | Developer ID OVPT, Hardened Runtime + notarisation DMG, Authenticode Windows, `.deb` Ubuntu, ancres compile-time `UNLEASH_RELEASE_MANIFEST_URL` / `UNLEASH_RELEASE_PUBLIC_KEY_HEX`, antériorité marque, contact sécurité, `EXT_OSS_ATTESTED`, SBOM/notices par binaire. |
| `EXT-LINUX-ISOLATION`, `EXT-MYSQL`, `EXT-OS` | Bloqué infra / CI | Exécution userns AppArmor Ubuntu nu (`bwrap+seccomp`), serveur MySQL 8.4 TLS (`23` tests `t_f002_mysql_*`), dialogue natif GUI (`secret_bridge`), matrice `macOS 15–27` & `Ubuntu 24.04/26.04` (`launchd`/`systemd --user`, `VoiceOver`/`Orca`, `ext4`, `A–O/W–Z`), relance `Rust (macos-latest)` & `cargo-deny`. |
| `EXT-GUARD`, `EXT-DOC`, `EXT-BROWSER`, `EXT-MODEL*`, `GATE-GUIDED` | Bloqué externe / Humain | Endpoint AI-Guard réel, clients/comptes OAuth, `chromedriver` appairé, clés `gpt-6.1-sol`/`claude-fable-5-2`, poids locaux `H1`/`H2`, `5` sessions GUI + `3` TUI non-développeurs `Q-20` + validation esthétique de Louis. |
