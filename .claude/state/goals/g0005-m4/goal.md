# g0005-m4 — Travail réel dans les repositories

- Statut : in_progress
- Responsable : ROOT, programme V1
- Branche : `goal/g0005-m4@85bc805`, base initiale `goal/g0004-m3@966fa7d`, cascade `262f1bd`

## Objectif

Livrer F010 et F009 et enrichir F016. Le [plan M4](../../../plans/v1-implementation-plan.md#m4--travail-réel-dans-les-repositories) couvre l’isolation des worktrees, la coordination Git, l’intégration protégée par comparaison de la cible et le contexte du dépôt. Le [protocole de goal](../../../dev/goal-protocol.md) fixe les gates et le budget de reprise du jalon.

## Critères de sortie

- [ ] Inventaire autorisé et borné, worktrees isolés, découverte préalable obligatoire et réconciliation de l’index après rebase, crash ou suppression.
- [ ] Intégration conditionnée à la cible Git examinée et refus `blocked_target_checkout` sans toucher un checkout humain, selon Q-10 et T-F010-001/006.
- [ ] Scénarios A, C, D, E, F, G et L exécutés. Inclure le worktree dirty, le doublon ambigu, le conflit fonctionnel sans conflit textuel, la cible qui avance et Dev→Merge sur cible réelle.
- [ ] Rapport `qualification/m4/exit.md` avec les gates exécutées, leurs résultats et la vérification sur `dev`.

## Actions de clôture ouvertes

`goal/g0005-m4@94f1eae` intègre la préparation `ff_only` et le rejeu de son résultat observé. Le jalon conserve la création directe du schéma SQLite courant, la lecture des reçus du registre et la pagination des worktrees. Les scénarios de sortie restent ouverts. [Préparation F010](journal.md#intégration-de-la-préparation-f010) · [Qualification SQLite](journal.md#28-novembre--schéma-sqlite-courant-intégré)

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| F010 · Inventaire | Sur le socket, lire le worktree dirty d’un dépôt rattaché et vérifier les octets du fichier et de l’index, HEAD et la ref. | Intégré au jalon `1e8a61d`, arbre du candidat `9242483`. Un test socket, sept cas protocole, formatage et Clippy réussissent dans Docker. Pagination stable, préparation, adoption et qualification multiplateforme restent à couvrir. [Port et vérifications](journal.md#27-novembre--port-du-producteur-listworktrees) |
| F010 · Pagination | À `page_size=1`, relire la collecte initiale après une modification du deuxième worktree de fixture. | Intégré sur `f1bdf04`. Deux cas socket, trois unitaires, Rustfmt et Clippy passent dans Docker. La revue confirme le maintien de la portée, du rattachement et de l’ordre. La préparation et l’adoption restent ouvertes. [Témoin](journal.md#27-novembre--pagination-de-listworktrees) |
| F010 · Préparation | Préparer un candidat `ff_only` via IPC, puis relire son reçu après réouverture. | Intégré sur `94f1eae`, arbre de `f300d1f`. Trois essais IPC, neuf Store, neuf protocole, Rustfmt et Clippy réussissent dans Docker. Le refus certain se rejoue et la finalisation interrompue garde une seule préparation. Publication, autres stratégies et réconciliation restent ouvertes. [Qualification](journal.md#intégration-de-la-préparation-f010) |
| F010 · Observation durable | Relire après redémarrage l’issue Git inconnue, l’unique dispatch et l’absence d’effet certifié. | Intégré à M4 sur `8034909`, arbre exact de `eb280e1`. Dix cas, Rustfmt et Clippy strict réussis dans Docker. La liaison persistante du plan et de la lease, le raccord de l’adoption et l’effet Git restent ouverts. [Preuves et suite](journal.md#28-novembre--observation-durable-git-qualifiée) |
| Reçus synchrones A1 | Une nouvelle commande dont l’effet est entièrement engagé dans la transaction de son reçu rend `Completed`. Un rejeu restitue le reçu d’origine. | `CreateProject` intégré sur `cba2886`. Quatre tests IPC/Store, formatage, Clippy et revue réussis. La suite A1 reprend les autres verbes de l’inventaire après composition. [Relevé A1](../../../evidence/g0005-m4/a1-receipt-inventory-20261126/README.md) · [Qualification](journal.md#27-novembre--premier-essai-socket-du-producteur-f009) |
| F009 · Producteur de discovery | Sur le socket, attester la visite du registre projet vide, même sans résultat. | Visite et reçu intégrés en `85c7a11`. Trois cas F009, deux cas F010, sept migrations et lints passent sur l’arbre exact. Le registre renseigné rend une capacité indisponible, avec zéro page, reçu et événement de recherche. [Preuves](journal.md#27-novembre--visite-du-registre-projet-f009) |
| F009 · Relecture de discovery | Après redémarrage, relire la page engagée par sa référence et vérifier le curseur du flux depuis le socket. | Intégré en `5a1835f`, arbre de `b93ab48`. La page et le watermark passent sur socket avec 14 tests et lints verts. La révocation pendant une session, la décision, la rétention et l’expiration du curseur gardent leurs critères. [Qualification](journal.md#27-novembre--relecture-f009-intégrée-à-m4) |
| F009/F016 · Décision et reçu volumineux | Vérifier la révocation sur une connexion active, les variantes et l’historique. | Lecture intégrée en `979c7c0`. Le masque du bloc suivant après restriction de projet au Store est qualifié et intégré en `c6ff4f4`. Neuf tests Docker, Rustfmt et Clippy passent sur l’arbre exact. [Qualification](journal.md#lecture-dun-reçu-après-restriction-de-projet) |
| Composition M3/M4 | Vérifier ensemble le schéma courant, les décisions sur socket, l’inventaire Git et le worker privé. | Schéma SQLite intégré sur `d3b14e4`, cinq essais sur restauration, formatage et Clippy sur l’arbre exact. Les reçus et la sélection des décisions du registre sont qualifiés sur les candidats précédents. ROOT prépare la réunion avec le worker de M3. [Schéma courant](journal.md#28-novembre--schéma-sqlite-courant-intégré) |
| F009/F016 | Un run exploite le contexte du dépôt lié et montre les preuves de son parcours de travail. | ROOT. Raccorder les interfaces de F009 et F016 à l’inventaire du dépôt et au moteur M3. Exécuter les scénarios M4 sur les versions composées. |
