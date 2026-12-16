# g0044-m79-barb008-opus-recheck — Mandat Actif 79 : Reprise Mandat 77 (`BARB-008`) & Clôture Prouvée des 5 `ABSENT_REJEU` Opus

- Statut : in_progress
- Demandé : 2026-12-16T10:02:37+01:00 par l'utilisateur ; outil : Antigravity (`/goal /boost`)
- Branche : `feat/m79-barb008-opus-recheck` ; base : `dev@20914951` (`main@20914951`)
- Worktree unique : `.claude/worktrees/g0044-m79-barb008`
- Source M77 (lecture seule stricte) : `/Volumes/Home/MacStudioData/tmp/astra-63-barbare-audit/series/unleash/BARB-008.patch` (`SHA-256: cc9211df647fa2e7781cbb0d16c0a372a1885bd626405d7e851d901760d3e73c`)
- Options : merge=oui sur `dev`, nouvelle image OCI mono-build `ASTRA-120` (`0C/0H` fixable) déployée et qualifiée à digest identique sur K8s DEV et K8s QA, promotion conditionnelle `dev → main` (`0` tag `v*` sans feu vert explicite de Louis), nettoyage Git/worktree systématique post-merge.

## Critères de terminé (Mandat 79 §2A & §2)

- [ ] **BARB-008 (`RED → GREEN`)** : appliquer exactement le delta `series/unleash/BARB-008.patch` (`workflows.rs` + `docs/workflows.md`), observer l'échec RED puis le passage GREEN des tests de régression + suite complète Rust workspace (`fmt`, `clippy -D warnings`, `cargo test --workspace --all-features`, `doc`, `deny`) et `pnpm run test:e2e` depuis `apps/gui-renderer/`.
- [ ] **Preuve des 5 `ABSENT_REJEU` Opus (`OPUS-001`, `OPUS-002`, `OPUS-102`, `OPUS-105`, `OPUS-106`)** : prouver en code, tests ciblés exécutés, CI NAS (`5/5`), et en direct dans l'image déployée K8s DEV & QA (`DEV == QA` exact `imageID`, `0C/0H` fixable Docker Scout).
- [ ] **Traçabilité & Clôture** : section **« Clôture Mandat 77 (BARB-001..021) »** ajoutée dans `docs/audit-closure-matrix.md` (+ miroir `/Volumes/Home/MacStudioData/demo/unleash/audit-closure-matrix.md`) et `HANDOFF.md`, mise à jour `docs/V1-SIGN-OFF-REPORT.md` & `deploy/k8s/overlays/{dev,qa,prod-ha}/kustomization.yaml` avec le nouvel index OCI `F`, `validate.py` `0 errors`, SPDX `0 missing`.
- [ ] **CI, Promotion & Nettoyage Git** : PR mergée sur `dev` (`--delete-branch`), branche locale supprimée (`git branch -d`), worktree retiré + `git worktree prune` + `git fetch --prune`, CI `dev` `5/5` + `container-image` `6/6` (`0C/0H`) + DEV `10/10+10b` & QA `11/11+10b` (`DEV == QA`) PASS, promotion `--ff-only` `dev → main` (`0` tag `v*`).
