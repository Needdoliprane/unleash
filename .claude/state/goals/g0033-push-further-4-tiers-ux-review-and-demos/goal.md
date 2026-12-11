# g0033-push-further-4-tiers-ux-review-and-demos — Pousser Unleash Plus Loin (4 Paliers jusqu'à la « Config de l'Enfer » 26 Étapes, Critique Visuelle Anti-Vide-Mort, Enrichissement Produit & Reset/Seed Automatisé)

- Statut : done
- Demandé : 2026-12-11T08:06:08Z par l'utilisateur ; outil : Antigravity
- Branche : goal/g0033-push-further-4-tiers-ux-review-and-demos ; base : dev@4741affb
- Worktree isolé : `.claude/worktrees/g0033-push-further-4-tiers-ux-review-and-demos`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Mission A — Reset Propre & Seed Réaliste Automatisés (`tools/e2e/run-demo-suite.sh` + `tools/e2e/run_demo_suite.py`)** :
   - Point d'entrée exécutable en 1 commande (`Clean -> Seed -> Auth storageState -> Record -> Export -> Zero-Leak Check`) avec réinitialisation SQLite vierge, option `--reset-compose` ciblant uniquement les volumes applicatifs Unleash (`unleash_data`, `unleash_a_data`, `unleash_b_data`) en vérifiant explicitement que `ovtp_ops_pg_data` n'est jamais touché, seed métier multi-jalons réaliste (2 à 26 étapes), et session pré-authentifiée.
2. **Mission B — Critique Visuelle Autonome de CHAQUE Écran (`1440×900` & `390×844`)** :
   - Capture Avant de tous les écrans, onglets, modales et états (`peuplé`, `vide`, `26 étapes`), inspection visuelle PNG via `read_file`, correction des défauts (`GuardSettings` sans UUID brut ni `state:approval_required` / `not dispatched`, blocs vides 50–75 %, auto-sélection, états vides actionnables en 1 clic, focus visible, responsive `390×844`), captures Après, et journal structuré Avant → Constat critique → Correctif → Après dans `.claude/audits/DEMO_UX_REVIEW.md`.
3. **Mission C — Enrichissement Produit Grande Échelle & 4 Paliers de Complexité** :
   - Galerie 1-clic de 4 presets de workflows (`Débutant` 2 étapes, `Pro` conditionnel + outil, `Avancé` multi-branches, `Config de l'Enfer` 26 étapes) dans `WorkflowsSpace` / `WorkflowCreationWizard`.
   - Outils grande échelle dans `WorkflowDraftsSection` : synthèse compacte, recherche/filtre d'étapes par texte et type, plier/déplier individuel + Tout replier / Tout déplier, duplication 1-clic, réordonnancement Monter/Descendre, clonage 1-clic, Import/Export JSON validé via `ValidateWorkflowDraft`, simulation Dry-Run pré-exécution, tests unitaires Vitest dédiés.
   - 4 specs Playwright progressives (`apps/gui-renderer/e2e/demos/level-1-*.spec.ts` à `level-4-*.spec.ts`) avec vrais LLMs `gpt-4o-mini` & `claude-haiku-4-5-20251001`.
4. **Mission D — Bibliothèque Vidéo (`/Volumes/Home/MacStudioData/demo/unleash/`, 15/15) & Clôture** :
   - Exécution complète `tools/e2e/run-demo-suite.sh` (`level-1..level-4` + `01..11`), `INDEX.md` en parcours progressif + catalogue complet, audit Zero-Leak, vérifications `ffmpeg-mac` / EBML / captures PNG, gates complètes Frontend/Rust/SPDX/`tools`/`design-package`, intégration `--no-ff` sur `dev` et push `origin/dev`.

## Rattachement

Jalon : Consolidation UX Grande Échelle & Parcours Démo 4 Paliers — Features : F001–F019 — Invariants : INV-032, INV-046, INV-052.

## Critères de terminé

- [x] Mission A : `tools/e2e/run-demo-suite.sh` (`chmod +x`, SPDX) + `run_demo_suite.py` enrichi (reset propre, `--reset-compose` sûr vis-à-vis `ovtp_ops_pg_data` avec re-staging `1000:1000` mode `0700`, seed multi-jalons 2/pro/avancé/26 étapes sans échec, `storageState` auth).
- [x] Mission B : Captures AVANT (`1440×900` + `390×844`) inspectées, correction `GuardSettings`/`shared.tsx`/`OverviewSpace`/`ChatModelPicker` (0 UUID brut en façade, `2/4 modèles prêts`, zéro chevauchement, suppression du contour focus `.settings-tabs[data-focus-visible]`) + zéro bloc vide + responsive `390×844`, captures APRÈS (`42/42`, 0 anomalie DOM) inspectées, `.claude/audits/DEMO_UX_REVIEW.md` rédigé (§1–§9).
- [x] Mission C : Galerie presets 4 paliers (`demo.data.observe` exécutables) + outils grande échelle (recherche/filtre, plier/déplier `[hidden]`, duplication, réordonnancement, clonage, import/export, dry-run) + Vitest dédiés (`66/66`, `538/538`) + `level-1..level-4` Playwright live PASS.
- [x] Mission D : `15/15` vidéos > 50 KiB VP9 `1440×900` (`2143–18569 KiB`) + `INDEX.md` mis à jour + Zero-Leak `0` fuite + gates Frontend/Rust/SPDX/`tools`/`design-package` vertes + `--no-ff` `dev` poussé & piles voisines intactes.

## Hors périmètre

- Suppression ou altération de `ovtp_ops_pg_data`, `.state/` dans `ovtp-ops`, ou des stacks `aifm`, `hector`, `ai-guard` et K8s DEV/QA.
- Secrets en clair dans vidéos, captures, Git, logs ou traces ; push sur `main`, force-push, modèles payants lourds.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Mission A | Script 1-commande `run-demo-suite.sh` + reset/seed `run_demo_suite.py` | `tools/e2e/run-demo-suite.sh`, `tools/e2e/run_demo_suite.py`, `tools/test_demo_suite_safety.py` | — | `implementer` | `standard` | `test_demo_suite_safety.py` 5/5 OK (re-staging `--reset-compose` vérifié statiquement) | done |
| Mission B | Audit visuel AVANT (`1440×900` + `390×844`), correctifs UX/GuardPort, APRÈS & `DEMO_UX_REVIEW.md` | `apps/gui-renderer/src/**`, `.claude/audits/DEMO_UX_REVIEW.md` | Mission A | `ui-implementer` | `strong` | `42/42` PNG inspectées (`0` erreur DOM), `.settings-tabs[data-focus-visible]`, `Serveur MCP` / `Knowledge` / `Budget` | done |
| Mission C | Presets 4 paliers, outils 26 étapes, Vitest & specs `level-1..4` | `apps/gui-renderer/src/**`, `apps/gui-renderer/e2e/demos/level-*.spec.ts` | Mission B | `implementer` | `strong` | `pnpm test` 66/66 (538/538), Prettier, `level-1..4` live 4/4 PASS | done |
| Mission D | Enregistrement 15/15 via `run-demo-suite.sh`, `INDEX.md`, Zero-Leak & gates | `/Volumes/Home/MacStudioData/demo/unleash/**`, `HANDOFF.md`, `.claude/**` | Mission C | `integrator` | `standard` | 15/15 WebM `ffmpeg-mac` (`2143–18569 KiB`), Zero-Leak 0, gates vertes | done |

### Actions de clôture ouvertes

- Aucune (Missions A, B, C, D + revue indépendante consolidée `goal/g0033-review-fixes` intégrées et vérifiées ; réserve honnête : `--reset-compose` testé uniquement par test unitaire sur macOS hôte car `docker compose ps` en timeout pendant les builds Docker actifs).
