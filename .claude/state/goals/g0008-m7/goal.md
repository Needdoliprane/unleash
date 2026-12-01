# g0008-m7 — Recette V1, distribution, `unleash-update`, SBOM et conformité OSS

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` (CI `46656756009` 5/5 `success`) ; rapport [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md)

## Objectif

Livrer le pipeline d'updater signé `unleash-update` (`Q-16`, `ADR-14`), les ponts hôte `GuiUpdaterPolicy` et `KeyringPort`/`secret_bridge`, le SBOM CycloneDX 1.5, les notices `THIRD-PARTY-LICENSES`, l'archive source reproductible et consolider l'inventaire réel des preuves V1 et des portes externes `EXT-*`.

## Critères de sortie

- [x] `unleash-update` (Ed25519/JCS RFC 8785, rollback, orphelins, `20` tests), `GuiUpdaterPolicy` (`t_m7_gui_bridges`), `unleash update` CLI (`t_m7_update_cli`).
- [x] SBOM CycloneDX 1.5 (`1 134` composants), `THIRD-PARTY-LICENSES`, `tools/source-package.py` reproductible octet par octet (`16` tests packaging/SBOM), workflow candidat `.github/workflows/release-package.yml`.
- [x] Preuves `qualification/evidence/` (`136/240 passed`, `104/240 not_run`, `0 failed`), rapports `m3..m7/exit.md` et `RETEX-016` consignés, dossier `validate.py` (`0 errors`).
- [ ] Clôture des portes externes de release V1 (`EXT-GUARD`, `EXT-DOC`, `EXT-OS`, `EXT-DIST`, `EXT-OSS`, `EXT-BROWSER`, `EXT-MODEL`, `EXT-MODEL-LOCAL`, UX `Q-20`).

## Actions de clôture ouvertes

Socle technique et packaging candidat verts `5/5` en CI [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` ; bilan consolidé et inventaire des `9` portes externes consignés dans [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md#inventaire-exhaustif-des-portes-externes-restantes-avant-release-v1-ext-).

| Porte externe | Statut | Pièces attendues de Louis / OVPT |
| --- | --- | --- |
| `EXT-DIST` & `EXT-OSS` | Bloqué externe | Developer ID OVPT, Hardened Runtime + notarisation DMG, `.deb` Ubuntu, clés Ed25519 production updater, antériorité marque, raison sociale/contact sécurité, SBOM/notices par binaire. |
| `EXT-OS` | Bloqué externe | Relais Linux `bwrap`/`seccomp` dans `unleash-process-host`, backend OS keyring/dialogue natif GUI, matrice `macOS 15–27` & `Ubuntu 24.04/26.04` (`launchd`/`systemd --user`, `VoiceOver`/`Orca`, `ext4`, `A–O/W–Z`). |
| `EXT-GUARD` / `EXT-DOC` / `EXT-BROWSER` / `EXT-MODEL*` / `Q-20` | Bloqué externe | Endpoint AI-Guard réel, clients/comptes OAuth, `chromedriver` appairé, clés `gpt-6.1-sol`/`claude-fable-5-2`, poids locaux `H1`/`H2`, sessions UX humaines `Q-20`. |
