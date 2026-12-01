# Journal g0008-m7

## 1er décembre 2026 — Packaging V1, preuves M3–M7, `RETEX-016` et clôture sur portes externes

- Packaging & updater vérifiés sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` : `unleash-update` (`20` tests), `t_m7_gui_bridges`, `t_m7_update_cli`, SBOM CycloneDX 1.5 (`1 134` composants) et `THIRD-PARTY-LICENSES`, `tools/source-package.py` (`16` tests packaging/SBOM), CI `46656756009` `5/5` `success`.
- Preuves `EV-*.json` M3–M7 générées sans falsification depuis les vrais journaux CI `46656756009` (`82 passed, 99 not_run, 0 failed` sur `181` lignes ; total programme `136 passed, 104 not_run, 0 failed` sur `240` lignes), `qualification/m3..m7/exit.md` et `RETEX-016` rédigés.
- Jalon marqué `blocked` dans l'attente des pièces externes `EXT-DIST`, `EXT-OSS`, `EXT-OS`, `EXT-GUARD`, `EXT-DOC`, `EXT-BROWSER`, `EXT-MODEL`, `EXT-MODEL-LOCAL` et du test UX humain `Q-20`.
