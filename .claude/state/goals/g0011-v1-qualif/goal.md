# g0011-v1-qualif — Qualification V1 croisée : remédiation A–E, CI SHA-40, supply-chain et réconciliation honnête des 240 EV

- Statut : in_progress
- Demandé : 2026-12-03T18:00:00Z par l'utilisateur (post-audits `dev@b8b4fe98`) ; outil : Antigravity
- Branche : `goal/g0011-v1-qualif/integration` ; base : `dev@b8b4fe98`
- Options : merge=oui, dry-run=non

## Objectif reformulé

Traiter les constats issus des deux contre-audits croisés sur `origin/dev@b8b4fe98` (qualification V1 Codex `R7-001..013` et audit complet Claude `A01..A06`), intégrer les six pistes de remédiation (`A` moteurs/replay/scheduler, `B` sécurité/process-host/updater, `C` AIFM Tranche 2 & zéro-drift, `D` GUI Tauri & renderer, `E` TUI/CLI ergonomique, `F` gouvernance/CI/supply-chain/réconciliation des `240` `EV-*.json`), vérifier l'ensemble des gates Docker, renderer, `cargo-deny` et dossier `.claude/`, puis valider la CI `dev` post-fusion (y compris `Rust (macos-latest)`).

## Rattachement

Programme : `g0000-v1` — Jalons impactés : `M2..M7` + `g0010-aifm-worker-pull` — Références audits : `R7-001..013`, `A01..A06` (`A06-001..311`) — Invariants : `INV-001..INV-065` inchangés.

## Critères de terminé

- [x] Pistes code A–E intégrées sans conflit sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (+ correctif flake `t_f012_connect_store`) avec doubles revues `APPROUVER`.
- [x] Socle Docker & Renderer sur `e39d2431` : `fmt`, `clippy -D warnings`, `doc -D warnings` (`code 0`), campagne Rust **`1 893` passés, `0` échec, `82` ignorés**, fixture `--ignored` **`46` passés, `0` échec**, GUI Renderer **`13` fichiers / `103` tests `passed`**, `format:check`, `typecheck`, `eslint`, `vite build` (`1405` modules) et `0` dérive `ts-rs`, invariant standalone `unleash-aifm-bootstrap` vérifié.
- [x] Piste F (gouvernance, CI & preuves) : `.github/workflows/ci.yml` (`11` `uses:` SHA-40, `4` `persist-credentials: false`, `format:check`, `--skip ::track_b_process_host_driver`), `deny.toml` (`cargo-deny check` `0`), `tools/qualification/gen_m2_evidence.py` (`A06-015`), `ADR-23`/`ADR-24`/`F017/tests.md`/`testing.md`, `qualification/m2..m7/exit.md`, réouverture `g0003-m2` (`A06-007`), consolidation `EXT-LIVE -> EXT-MODEL` (`R7-007`), isolation `EV-F018-006` (`R7-006`), `RETEX-018` et réconciliation des `240` `EV-*.json` (**`18 passed, 201 partial, 21 not_run, 0 failed`**, `240/240` `/bin/sh -n` rc `0`, `0` témoin manquant).
- [ ] Intégration finale de `goal/g0011-v1-qualif/integration` sur `dev`, push sur `origin/dev` et observation de la CI GitHub Actions `5/5` verte (dont `Rust (macos-latest)` et `Dépendances (cargo-deny)`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| track-a-engines | Correctifs replay, scheduler, probes, Git CAS & recovery (`A01-*`, `R7-009`) | `.claude/worktrees/g0011-track-a` | — | implementer | frontier | Docker Rust + double revue `APPROUVER` | done (`8a65b2af`) |
| track-b-sec-upd | Confidentialité, `StopProcess`, `HttpGuardAdapter` mTLS, approvals atomiques, `UPD-001/002` | `.claude/worktrees/g0011-track-b` | — | implementer | frontier | Docker Rust + double revue `APPROUVER` | done (`f9f16c9b`) |
| track-c-aifm | AIFM Tranche 2 & durcissement `ACK` multi-redémarrage, canonisation CPython, enum fermé (`R7-011`) | `.claude/worktrees/g0011-track-c` | — | implementer | frontier | Docker Rust + double revue `APPROUVER` | done (`c31bad62`) |
| track-d-gui | GUI Renderer `qualifTrackD`, Tauri `t_qualif_track_d`, `missions_conv`, `Paramètres`, Prettier | `.claude/worktrees/g0011-track-d` | — | implementer | frontier | Vitest `103/103`, `format:check`, Docker Rust + double revue `APPROUVER` | done (`2c1bf75d`) |
| track-e-tui | TUI `t_g0011_track_e_fixes` (`27` tests), `FUN-002/004`, CSV modal, PTY detach, RAII `zeroize`, UTF-8 | `.claude/worktrees/g0011-track-e` | — | implementer | frontier | Docker Rust + double revue `APPROUVER` | done (`3f5d02ea`) |
| track-f-gov-ev | Gouvernance R7, `ci.yml` SHA-40, `deny.toml`, `gen_m2_evidence.py`, réconciliation `240` EV & `m2..m7/exit.md` | `.claude/worktrees/g0011-int-track-f` | `e39d2431` | implementer | strong | `cargo-deny`, `validate.py`, `unittest`, `/bin/sh -n` `240/240`, témoins AST | done (intégré branche) |
| push-and-ci | Fusion sur `dev`, push `origin/dev`, observation CI `5/5` (Linux + `macos-latest`) & nettoyage worktrees | Checkout racine `dev` | `track-f-gov-ev` | root | strong | GitHub Actions `success` sur `dev` | pending |

## Actions de clôture ouvertes

Pistes A–F vérifiées sur `goal/g0011-v1-qualif/integration` (`e39d2431` pour le code + commit Track F pour gouvernance/supply-chain/`EV-*`). Reste avant clôture du goal `g0011-v1-qualif` :

| Étape | État | Action attendue |
| --- | --- | --- |
| Intégration `dev` & CI GitHub Actions | En attente | Vérification finale par ROOT, fusion `goal/g0011-v1-qualif/integration` -> `dev`, push `origin/dev`, observation verte des `5` jobs CI (dont `Rust (macos-latest)` et `cargo-deny`) et nettoyage des worktrees `g0011-*`. |

## Résultat

En cours : pistes A–E intégrées et vérifiées sur `e39d2431d29cef6ea9af8c72117d8875360a1044` (`1 893` campagne + `46` `--ignored` Rust, `13/13 / 103/103` Vitest) et piste F réconciliée (`18 passed, 201 partial, 21 not_run, 0 failed` sur `240` `EV-*.json`, `cargo-deny check` `0`, `.github/workflows/ci.yml` SHA-40). Voir [journal.md](journal.md).
