# g0050-m118-post-reboot-cld011 — Mandat Actif 118 : Reprise Consolidée Post-Reboot (16/12 → 18/12) & Alignement DNS L7 Airgap `CLD-011`

- Statut : done
- Demandé : 2026-12-18T03:22:10Z par l'utilisateur ; outil : Antigravity (`/goal /boost`)
- Branche : `fix/m118-cld011-airgap-dns-l7` ; base : `origin/dev@0804c70f5b06da437ca2ab4c776116d32978a0c3`
- Worktree : `.claude/worktrees/g0050-m118-cld011`
- Périmètre exclusif : `/Volumes/personal_folder/Unleash` uniquement (overlays `homelab-{dev,qa}-airgap/networkpolicy-airgap.yaml`, `deploy/k8s/README.md`, `tools/test_container_hardening.py`, `tools/e2e/verify_k8s_unleash_airgap.py`, `docs/V1-SIGN-OFF-REPORT.md`, `HANDOFF.md`, fiche/journal `g0050`). Zéro écriture croisée, zéro secret, zéro tag `v*`, PR #18 (`feat/m110-cve-watch-6h`) intacte, `0` modification `.github/workflows/` / `crates/` / `apps/` / `Dockerfile`.

## Critères de terminé (Mandat 118)

- [x] **Étape 1 — Contrôle historique 16/12** : `M76`, `M79`, `M83`, `M86`, `M88`, `M91` tous confirmés `DÉJÀ DONE` avec preuves exactes ; `M108` `0` constat au-dessus du seuil.
- [x] **Étape 2 — Confirmation M104 & DEV/QA live post-reboot** : `main@0804c70f` `ci` `#50165665574` (`5/5`) et `container-image` `#50192364322` (`6/6`, Scout `0C/0H`) verts ; pods `DEV` & `QA` (`unleash` + `unleash-airgap`) `2/2 Running`, `0` restart, même digest `F_m91`.
- [x] **Étape 3 — Alignement `CLD-011` (DNS L7 Airgap), hygiène & clôture** : retrait L4 port `53` de `unleash-airgap-egress-netpol` DEV & QA (`RED → GREEN`), déploiement `kubectl apply -k` (`11/12` ressources inchangées, `0` restart), preuves live BEFORE→AFTER sur DEV & QA (interne OK, `api.openai.com`/`openrouter.ai`/`exfil-cld011.openrouter.ai` `BLOCKED_RC=2`), `verify_k8s_unleash_airgap.py` DEV & QA `--compare-dev` `PASS`, `HANDOFF.md` & `docs/V1-SIGN-OFF-REPORT.md` mis à jour (`Unleash prêt pour signature git tag -s v1.0.0 par Louis`), CI `dev → main` séquentielle suivie au vert, nettoyage Git/worktree complet, `0` tag `v*` posé.
