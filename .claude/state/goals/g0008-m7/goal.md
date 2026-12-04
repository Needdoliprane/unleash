# g0008-m7 — Recette V1, distribution, `unleash-update`, SBOM et conformité OSS

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (plus Piste F) ; rapport [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md)

## Objectif

Livrer le pipeline d'updater signé `unleash-update` (`Q-16`, `ADR-14`, `UPD-001/002`), les ponts hôte `GuiUpdaterPolicy` (`SEC-006`) et `KeyringPort`/`secret_bridge`, l'intégration modulaire AIFM Tranches 1 & 2 (`ADR-24`), le SBOM CycloneDX 1.5, les notices `THIRD-PARTY-LICENSES`, l'archive source reproductible, `cargo-deny` et `.github/workflows/ci.yml` durci SHA-40, et consolider l'inventaire exact des `240` preuves V1 et des portes externes `EXT-*`.

## Critères de sortie

- [x] `unleash-update` (Ed25519/JCS RFC 8785, rollback post-swap CLI & GUI Piste B `UPD-001/002`, orphelins), `GuiUpdaterPolicy::from_compile_time_env` (`SEC-006`), `unleash update` CLI, et `unleash-aifm-bootstrap` Tranches 1 & 2 (`g0010` + Piste C, invariant standalone vérifié).
- [x] `deny.toml` (`unmaintained = "workspace"`, `cargo-deny check` code `0`), `.github/workflows/ci.yml` (`11` `uses:` SHA-40 + `4` `persist-credentials: false` + `format:check` + `--skip ::track_b_process_host_driver` alignés avec `gates.sh`), SBOM CycloneDX 1.5, `THIRD-PARTY-LICENSES`, `tools/source-package.py` et `release-package.yml` SHA-40 fail-closed.
- [x] Preuves réconciliées clause par clause (`e39d2431` + `revue-18.md` sur `g0013-v1-closure` : `11 passed, 208 partial, 21 not_run, 0 failed = 240`, `240/240` commandes valides `/bin/sh -n` `R7-001`, `0` témoin manquant ou `macos`, `gen_m2_evidence.py` durci `A06-015`), rapports `qualification/m2..m7/exit.md` et `RETEX-018` alignés, `validate.py` (`0 errors, 0 warnings`).
- [ ] Portes externes de release V1 (`EXT-GUARD`, `EXT-DOC`, `EXT-LINUX-ISOLATION`, `EXT-MYSQL`, `EXT-OS`, `EXT-DIST`, `EXT-OSS`, `EXT-BROWSER`, **`EXT-MODEL` incluant `EXT-LIVE` `R7-007`**, `EXT-MODEL-LOCAL`, `GATE-GUIDED`), `21` `EV-*` `not_run` + sous-clauses `partial`, et relance CI `dev` (`Rust (macos-latest)` & `cargo-deny`).

## Actions de clôture ouvertes

Socle V1 complété par `g0012-release-cicd` (`.github/workflows/release.yml` + `tools/release_bundle.py`) et [`g0013-v1-closure`](../g0013-v1-closure/goal.md) ; bilan consolidé des `240` preuves (`11 passed, 208 partial, 21 not_run, 0 failed`) dans [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md#séparation-explicite-des-restes-à-faire-avant-release-v1).

| Porte externe / Suite ouverte | Statut | Pièces attendues de Louis / OVPT |
| --- | --- | --- |
| `EXT-DIST` & `EXT-OSS` | Bloqué externe | Developer ID OVPT, Hardened Runtime + notarisation DMG, Authenticode Windows, `.deb` Ubuntu, ancres compile-time `UNLEASH_RELEASE_MANIFEST_URL` / `UNLEASH_RELEASE_PUBLIC_KEY_HEX`, antériorité marque, contact sécurité, `EXT_OSS_ATTESTED`, SBOM/notices par binaire, inventaire session (`EV-F001-008`). |
| `EXT-LINUX-ISOLATION`, `EXT-MYSQL`, `EXT-OS` | Bloqué infra / CI | Exécution userns AppArmor Ubuntu nu (`bwrap+seccomp`), serveur MySQL 8.4 TLS (`23` tests `t_f002_mysql_*`), dialogue natif GUI (`secret_bridge`), matrice `macOS 15–27` & `Ubuntu 24.04/26.04` (`launchd`/`systemd --user`, inter-boot `C12`/`EV-F011-010`, `VoiceOver`/`Orca`, `ext4`, `A–O/W–Z`), relance CI `Rust (macos-latest)`. |
| `EXT-GUARD`, `EXT-DOC`, `EXT-BROWSER`, `EXT-MODEL` *(incl. `EXT-LIVE`)*, `EXT-MODEL-LOCAL`, `GATE-GUIDED` | Bloqué externe / Humain | Endpoint AI-Guard réel, clients/comptes OAuth, `chromedriver` appairé, clés live Haiku/Luna (`EXT-LIVE` -> `EXT-MODEL`) & `gpt-6.1-sol`/`claude-fable-5-2`, poids locaux `H1`/`H2`, `5` sessions GUI + `3` TUI non-développeurs `Q-20` + validation esthétique de Louis. |
