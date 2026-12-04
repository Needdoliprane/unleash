# g0004-m3 — Workflows, contrats, compétences, hiérarchie et automatisations

- Statut : blocked
- Responsable : ROOT, programme V1
- Branche : intégrée sur `goal/g0011-v1-qualif/integration@e39d2431d29cef6ea9af8c72117d8875360a1044` (banc Docker `unleash-bench-m4b-20261125`) ; rapport [`qualification/m3/exit.md`](../../../../qualification/m3/exit.md)

## Objectif

Adapter le moteur durable et les clients aux contrats F005, F008, F006, F007, F004 et F019. Le [plan M3](../../../plans/v1-implementation-plan.md#m3--workflows-compétences-et-équipes) fixe l’ordre des livraisons et la campagne de sortie.

## Critères de sortie

- [x] Workflows bornés sur les profils v1, v1.1 et v1.2, compilateur d'intention (`W2A`), contrats versionnés/parseurs (`W2C`), compétences et rôles résolus (vérifiés en Docker `e39d2431` sur SQLite et UDS, incluant `t_r7_009_*`, `t_func_auto_join_01_*`, `t_g0010_cli_binary_aifm001_*` et `qualifTrackD::GUI-008`).
- [x] Replay sans modèle (`model_policy=forbidden`), supervision bornée par checkpoints, publication immuable et révision causale.
- [ ] Couverture nominative `EV-*` des lignes encore `not_run` (`6/48`) / `partial` (`41/48` suite aux reclassements `A06-002/003/110/111/112/113/201/204/211/213/301/302/303/304`, `R7-012`), `EXT-MYSQL` (`23` tests `t_f002_mysql_*`) et scénarios E2E `B, I, J, K` complets sur gates externes (`EXT-OS`, `EXT-MODEL`, `EXT-MODEL-LOCAL`).

## Actions de clôture ouvertes

Socle technique intégré sur `e39d2431d29cef6ea9af8c72117d8875360a1044` avec banc Docker vert (`1 893` campagne + `46` `--ignored` + `103` Vitest GUI). Preuves réconciliées [`qualification/m3/exit.md`](../../../../qualification/m3/exit.md) : **`1 passed, 41 partial, 6 not_run, 0 failed`** (`F005` `0/9/1`, `F006` `1/8/1`, `F007` `0/14/4`, `F008` `0/10/0`) ; `F004` (`0/10/2`) et `F019` (`0/18/0`) suivies dans [M5](../g0006-m5/goal.md).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F005..F008` `not_run`/`partial` (`6` + `41`) | Tests dédiés pour `EV-F005-007`, `EV-F006-005` (`BoundOverflow`), `EV-F007-004/007/011/015`, `ReadArtifact` `workflow_draft_revision` (`EV-F006-010`, `A06-213`), déterminisme deux processus `EV-F005-002`, corpus `for_each` R6, matrice `T-F007-016` et cas négatifs `F006`/`F008` | À compléter avant clôture V1 |
| MySQL distant, macOS & E2E `B, I, J, K` | `t_f002_mysql_*` (`EXT-MYSQL`), `Rust (macos-latest)` sur `e39d2431` et scénarios complets modèles réels | `EXT-MYSQL`, `EXT-OS`, `EXT-MODEL`, `EXT-MODEL-LOCAL` |

## État au 23 novembre

La consultation par identifiant dans Workflows est intégrée localement en `87f47ec`. Elle relit le projet choisi et affiche l’état durable, la version engagée, la révision et les empreintes du run exact. Deux tests Workflows passent sur le candidat final. Les 20 tests Settings restent applicables après vérification des entrées inchangées. Chrome confirme la lecture sur fixture IPC aux deux thèmes et quatre largeurs, le refus, le changement de projet et la relecture explicite. Les deux revues et l’intégrateur ont accepté cette tranche.

Le contrat `ListRuns` est intégré localement en `6f33247`. Il fixe la pagination par projet, la version engagée et la reprise par curseur. Les quatre contrôles de schéma et les trois régressions documentaires passent. Les deux revues et l’intégrateur acceptent la validation du dossier exact, avec zéro erreur et zéro avertissement.

Le démarrage d’un run préparé depuis Workflows est intégré localement en `f50d3d8`. Le renderer transmet le run, son projet et sa révision à `StartRun`, puis relit l’état et la version engagée. Une perte de reçu n’entraîne aucun renvoi automatique et un budget épuisé est affiché comme un refus. Le candidat `65c1f8a` passe sept tests Vitest, TypeScript, Prettier et ESLint strict. Le build et dix cas Chrome sur fixture IPC couvrent les mêmes entrées produit. Les deux revues et l’intégrateur acceptent la tranche.

Le candidat renderer `58a5364` ouvre une liste paginée dans le projet choisi et permet de consulter le run exact et sa version engagée. Les deux revues sont rendues. Dix cas Vitest, Prettier, TypeScript, ESLint strict, Vite et neuf parcours Chrome sur fixture IPC passent sur son arbre. Le candidat est conservé sur `task/g0004-m3/list-runs-renderer`. Le raccord du daemon, la composition avec le test IPC, le parcours Tauri et la parité TUI restent ouverts.

Le contrat de `PublishWorkflowVersion` est intégré localement en `aef9f36`. Le brouillon, le rapport et les octets validés portent l’identité et le numéro qui seront publiés. La fixture fournit à `CreateRun` l’identité, la version et le digest exacts. Les 13 tests documentaires passent. Le validateur du dossier rend zéro erreur et zéro avertissement. Les deux revues et l’intégrateur acceptent ces preuves.

La préparation manuelle d’un run dans Workflows est intégrée localement en `167fcf9`. Le formulaire transmet les références exactes de la mission et d’une version publiée, puis relit l’identité du run et sa version engagée avant confirmation. Le candidat `6fc8522` passe dix tests Vitest, dix parcours Chrome sur fixture IPC, le lint strict, le typage, le formatage et le build. Les deux revues et l’intégrateur acceptent les preuves. La découverte guidée et la qualification des clients natifs restent ouvertes.

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| F005 · Préparation, lecture et démarrage de run | Depuis Tauri et depuis la TUI, préparer un run sur une version publiée, retrouver le même run, demander son démarrage et relire l’état et la version engagée sur le vrai daemon. | ROOT. `ListProjects`, `CreateRun`, `GetRun` et `StartRun` sont raccordés côté daemon. La composition Tauri, la parité TUI et les gates Rust attendent un banc disponible. |
| F005 · Découverte des runs | Sur le socket, parcourir les pages d’un projet puis ouvrir le run choisi par `GetRun`. Vérifier la version engagée, la fin de liste et le refus hors mandat. | ROOT. Le candidat de test `f952523` couvre la pagination, le projet vide, le curseur d’un autre projet et la relecture du run v1 après publication de v2. La préparation SQL passe sur SQLite. Les deux revues statiques sont rendues. Compilation et premier essai IPC `not_run`. Dès que les commandes et écritures du banc Docker sont observées, exécuter le filtre du journal avant de raccorder le Store et le daemon. |
| F006 · Publication de workflow | Publier un brouillon validé sur l’IPC, relire les octets, la version et le digest, puis préparer un run avec ces références. Deux publications concurrentes ne créent qu’une version et un run déjà engagé garde la sienne. | ROOT. Le contrat et la fixture sont acquis en `aef9f36`. Le raccord du writer, la relecture réelle et les essais T-F006-009 attendent le banc Rust. |
| Moteur et contrats | Rejouer la première procédure publiée sans Git, agent ni modèle, avec conditions de terminaison et preuves durables. | ROOT. Les contrats F005 et F008 précèdent la composition F006/F007/F004/F019. Les compilations et essais de la chaîne attendent un banc Docker fonctionnel. |

## Réconciliation du 29 novembre 2026

La lignée M3 (`goal/g0004-m3@42b39952`) est fusionnée dans la lignée intégrée (`task/g0000-v1/integrate-m2@70d38d62`, `dev` + lignée M2) sur la branche `task/g0000-v1/reconcile-m3` (worktree `.claude/worktrees/g0000-v1-reconcile-m3`, étiquette de source `r3` au banc commun), par l'intégrateur-expert `r3`. Fusion `--no-ff` `d7bf88ee` après résolution manuelle des 34 fichiers en conflit, puis corrections à une intention chacune jusqu'à `96cb5ba6`. Tableau « fichier → décision → motif », tests réécrits, rouges diagnostiqués et questions `Q-R3-n` : `.claude/evidence/g0000-v1/reconcile-m3/REMISE.md`.

- Schéma courant, seul (ADR-23) : `schema.sql` est le catalogue de M3 (version 30). La comparaison sémantique des deux catalogues montre que les 366 objets de la lignée M2 s'y retrouvent, dont deux en sur-ensemble strict. L'adaptateur MySQL est conservé sans changement.
- Store d'admission et politique de rôle : structure du tronc, la plus stricte (politique de rôle épinglée obligatoire pour tout bundle de tâche ; inventaires contrôlés avant chaque décision). Les points d'entrée de M3 sont conservés par-dessus : tour du scheduler avec renouvellement des observations, admissions natives, verdict d'entrée du run, échec racine, sélection du backend au démarrage.
- Contrat de compétence : le skill v1 est validé par le schéma publié avant le démarrage du run et pour l'observation d'une affectation.
- Tests : aucun supprimé ni affaibli. La suite d'affectation de M3 est conservée intégralement dans `start_assignment_attestation_tests.rs` ; les fixtures contredites par le dossier (schémas de rôle et de compétence) sont réécrites en commits séparés, listés dans la remise.

Les gates de la tête et ce qui reste `not_run` figurent dans la remise ; `cargo deny check` est porté par ROOT. Le statut du jalon ne change pas avec la réconciliation : il attend l'intégration de la branche.
