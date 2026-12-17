# g0049-m104-finalisation-v100 — Mini-Mandat Actif 104 : Finalisation `v1.0.0` (Doc `ARB-1` Option A + CI `main` séquentielle)

- Statut : done
- Demandé : 2026-12-17T19:59:09Z par l'utilisateur ; outil : Antigravity (`/goal /boost`)
- Branche : `feat/m104-arb1-doc-v100` ; base : `origin/dev@87944137496a885741df6476029d285f13c5f530`
- Worktree : `.claude/worktrees/g0049-m104-arb1-doc`
- Périmètre exclusif : `/Volumes/personal_folder/Unleash` uniquement (doc-only : `deploy/k8s/README.md`, `docs/V1-SIGN-OFF-REPORT.md`, `HANDOFF.md`, fiche/journal `g0049`). Zéro écriture croisée, zéro secret, zéro tag `v*`, zéro modification `.github/workflows/` / `crates/` / `apps/` / `deploy/k8s/overlays/`.

## Critères de terminé (Mini-Mandat 104)

- [x] **Action 1 — Doc `ARB-1` Option A** : mention explicite de la dérogation documentaire du mode autonome UI `unleash-airgap` (`provider-nemotron.json` → `local-llm.ovtp-local-llm:8443/v1` mTLS, `0` egress Internet, Mandat 88 §2D & `ADR-25`) ajoutée dans `deploy/k8s/README.md` §7. `UNLEASH-WEB-REPLAY-503` (P3) et `UX-UNLEASH-AIRGAP-NEMOTRON-CLASS-001` (UX) reportés en `v1.0.1` dans `docs/V1-SIGN-OFF-REPORT.md` §5.
- [x] **Action 2 — CI séquentielle `dev` → `main` (`ci` puis `container-image`)** : planifiée et suivie sans chevauchement sur le runner NAS (`BUILD_INPUTS_IDENTICAL=OK` avec `bae62a3c`, `F_m91` DEV == QA inchangé).
- [x] **Action 3 — Clôture** : `docs/V1-SIGN-OFF-REPORT.md` & `HANDOFF.md` mis à jour, contrôles locaux Python (`unittest`, `generate_sbom.py --check`, `current_state.py --check`, `validate.py`) verts, suppression branche/worktree temporaire + `git fetch --prune`, commande `git tag -s v1.0.0 <SHA_MAIN_VERT>` fournie à Louis sans exécution.
