# g0042-m75-opus-astra-closure — Mandat Actif 75 : Vérification & Clôture Croisée Audits Opus 5.5 + Astra 6.3 (M69), Qualification Chaos/HA/Live & Retournage Intégral 1080p

- Statut : done
- Demandé : 2026-12-15T21:14:48+01:00 par l'utilisateur ; outil : Antigravity
- Terminé : 2026-12-16T09:05:00+01:00
- Branche : `feat/m75-opus-astra-closure-and-full-e2e` (mergée PR #11 `bdc70f19` et supprimée locale + distante ; `ASTRA-120` layout OCI local `786e1505`) ; base : `dev@4ed43ece`
- Worktree unique : `.claude/worktrees/m75-opus-astra-closure-and-full-e2e` (désenregistré `git worktree prune`)
- Options : merge=oui (sur `dev` si 100 % tests locaux + CI NAS + vidéos ffprobe + DEV PASS ; promotion `dev → main` uniquement si CI verte + Docker Scout 0C/0H fixable sur le même index OCI + QA PASS GAP=0 ; 0 tag `v*` sans accord explicite de Louis), dry-run=non

## Objectif reformulé

Clôturer à 100 % sur le dépôt Unleash les constats des deux audits croisés **Claude Opus 5.5** (`OPUS-001..203`, 31 constats touchant Unleash) et **Codex Astra 6.3 — Mandat 69** (`ASTRA-001..200`, 32 constats touchant Unleash : rapatriement des 13 commits privés `920a38da..7b701e05` + traitement en `RED → GREEN` des plans bloquants `PLAN_NEON` des Groupes 4, 10 et 11 ainsi que les gardes Unleash `OPUS-180`, `OPUS-164`, `OPUS-178`, `ASTRA-075`, `ASTRA-177`, `ASTRA-182`), qualifier la robustesse globale (local + Chaos/Concurrence + K8s DEV/QA + HA Pod-Kill + VictoriaLogs + chaînes inter-produits), retourner 100 % fraîchement la campagne vidéo 1080p (`/Volumes/Home/MacStudioData/demo/unleash/`), et rendre un verdict de Tampon V1 honnête et prouvé avec nettoyage Git/worktree complet post-merge.

## Critères de terminé

- [x] **Lot 0** : Worktree unique `.claude/worktrees/m75-opus-astra-closure-and-full-e2e`, empreintes SHA-256 vérifiées des 2 packs Astra (`f7e6c3ce…`, `ab6b55b4…`), suivi `g0042` & `HANDOFF.md` à jour (`ffecb1c0`).
- [x] **Lot 1** : Rapatriement et qualification des 13 commits privés Astra (`ASTRA-025, 024, 026, 032, 036, 119, 136, 195, 139, 138, 137, 194, 134` + tests in-repo `ASTRA-134/138`) + fermeture des derniers écarts Opus/transverses côté Unleash (`OPUS-180` fail-closed `allow_external`, `ASTRA-075` strict v2 sans repli v1, `OPUS-164` doc HA, `OPUS-178` `trusted_proxies` workers DEV/QA) (`52890d47`).
- [x] **Lot 2A** : Plans Groupe 4 moteur & ordonnanceur en `RED → GREEN` (`ASTRA-023` double boucle v1.2, `ASTRA-034` suspension garde intermédiaire `NeedEvidence`, `ASTRA-035` `data_revision_ref` + `item_results_ref` durables/paginables, `ASTRA-033` observations checkpoint préemptibles + escalade monotone) (`e086b2b6`).
- [x] **Lot 2B** : Plans Groupe 4 worker batch (`ASTRA-030` persistance atomique octets canoniques > 256 Kio + réconciliation reçu lecture seule ; durcissement contrats Unleash `ASTRA-027/028/029`) (`cae00d50`).
- [x] **Lot 2C** : Plans Groupe 10 stockage, connecteurs & sessions Web multi-réplicas en `RED → GREEN` (`ASTRA-135` vérification objets ledger `persist_sync`, `ASTRA-140` rétention copies connectées depuis fin d'affectation, `ASTRA-141` `RefreshResource` sur port `DocumentConnector`, `ASTRA-142` surveillance périodique `list_changes`, `ASTRA-143` activité partagée multi-réplicas, `ASTRA-144` confirmation locale vs propagation déconnexion + reprise durable) (`8cbf2b57`).
- [x] **Lot 2D** : Plan Groupe 11 publication OCI par digest exact (`ASTRA-120` build unique attesté + staging digest + scan exact `M` + promotion index `F` + tests unitaires `tools/ci/test_oci_promote.py` + 8 invariants CI NAS préservés) (`d260fce2`).
- [x] **Lot 3** : Portes locales complètes (fmt, clippy `-D warnings`, doc `-D warnings`, cargo deny, `cargo test --workspace --all-features --locked` + `--doc` + fixtures, Frontend prettier/tsc/eslint/vitest/build, Python `unittest`, SPDX/SBOM, `regen.py`/`validate.py` `0 errors`, `kubectl kustomize`) + revue indépendante `verifier` PASS (`870b1f01`).
- [x] **Lot 4** : Pilier 3 — Retournage 100 % frais de toute la campagne vidéo 1080p (`53/53` vidéos dont Demo 48 M75 sur `e02ba5dc`, `BUG-M75-01`/`02` corrigés `RED → GREEN`, 0 recyclée, 0 `.webm`, 0 dossier horodaté, 0 `test.skip`, 0 mock `page.route`, `ffprobe` PASS, revue photo `read_file`, 10 fichiers maîtres à jour dont `docs/audit-closure-matrix.md` & `/Volumes/Home/MacStudioData/demo/unleash/audit-closure-matrix.md`).
- [x] **Lot 5** : PR #11 (`ci` `49707522064` `5/5`) → merge `dev@bdc70f19` → fix `ASTRA-120` layout OCI local + `skopeo` (`786e1505`, `ci` `49726429044` `5/5`, `container-image` `49726429128` `6/6` Scout `0C/0H` fixable sur `@M`, index `F = sha256:e1cc48fa…`) → miroir Harbor DEV bit-à-bit → Compose local `23/23` & matrice `10/10 PASS` → déploiement & qualification live DEV (`10/10+10b`) & QA (`11/11+10b`, `DEV == QA`), HA (`GAP=0`, `--pod-kill` `conn_err=0`), Logs (`ns=unleash` `invalid=0, leaks=0`), Interconnect DEV/QA `PASS` → re-tournage `Demo 20` sur digest `F` (`53/53 PASS`) → verdict Tampon V1 honnête (`Global REFUSÉ`) → promotion `dev → main` (`0` tag `v*`) → nettoyage Git/worktree complet.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T0 | Worktree, vérification packs SHA-256, suivi `g0042` & `HANDOFF.md` | `.claude/state/goals/g0042-*/`, `HANDOFF.md` | — | `coordinator` | `frontier` | Worktree propre sur `dev@4ed43ece` + SHA-256 packs vérifiés | done |
| T1 | Rapatriement 13 commits Astra + `OPUS-180`, `ASTRA-075`, `OPUS-164/178` | Worktree M75 | T0 | `systems-implementer` | `frontier` | Tests ciblés Rust + Python + `validate.py` | done |
| T2A | Plans Groupe 4 (`ASTRA-023`, `034`, `035`, `033`) | `crates/unleash-{store,harness,daemon,scheduler}/` | T1 | `systems-implementer` | `frontier` | Tests RED → GREEN + clippy | done |
| T2B | Plans Worker v2/Batch (`ASTRA-030`, `027/028/029`) | `crates/unleash-{aifm-bootstrap,cli}/` | T1 | `systems-implementer` | `frontier` | Tests RED → GREEN (>256 Kio, perte réponse/disque) | done |
| T2C | Plans Groupe 10 (`ASTRA-135`, `140`, `141`, `142`, `143`, `144`) | `crates/unleash-{store,daemon,web}/`, `apps/gui-renderer/` | T2A | `systems-implementer` | `frontier` | Tests RED → GREEN Rust + Vitest | done |
| T2D | Plan Groupe 11 (`ASTRA-120`) publication OCI par digest exact | `.github/workflows/container-image.yml`, `tools/ci/`, `tools/test_container_hardening.py` | T1 | `systems-implementer` | `frontier` | `unittest` + 8 invariants NAS | done |
| T3 | Portes locales complètes + `docs/audit-closure-matrix.md` + revue indépendante | Worktree M75 | T2A..T2D | `verifier` | `frontier` | 100 % PASS local + revue `verifier` PASS | done |
| T4 | Campagne vidéo 1080p 100 % fraîche (53/53) + `BUG-M75-01`/`02` + revue visuelle | `/Volumes/Home/MacStudioData/demo/unleash/`, `apps/gui-renderer/e2e/`, `tools/e2e/` | T3 | `test-engineer` | `frontier` | `verify_demo_campaign.py` PASS + `read_file` PNG | done |
| T5 | PR, CI NAS, OCI Scout `0C/0H`, Compose `10/10`, K8s DEV & QA live, HA/Logs/Interconnect, Tampon V1, nettoyage Git | `deploy/k8s/overlays/`, `HANDOFF.md`, Git | T4 | `integrator` | `frontier` | CI verte + DEV/QA PASS + worktree/branches retirés | done |
