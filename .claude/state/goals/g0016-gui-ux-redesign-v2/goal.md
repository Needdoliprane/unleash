# g0016-gui-ux-redesign-v2 — Refonte GUI et parcours locaux

- Statut : in_progress
- Demandé par Louis le 5 décembre 2026.
- Branche locale `audit/astra-6.2-gui-ux-redesign-v2`, worktree `.claude/worktrees/audit-astra-6-2-gui-redesign-v2`.
- Base `443ed69704fe96c81200273affbc9d43fca1f4d6`, Round 1 `75bb1e0e4dce29741892868c04d7c4698b05cfeb`. Intégration et publication réservées à Antigravity.
- Mandat et critères détaillés dans [la demande de Louis](/Users/louis/audits/MANDAT-CODEX-ASTRA-6-2-GUI-UX-REFONTE-V2.md). Remise dans [le dossier V2](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05).

## Objectif reformulé

Obtenir une réponse de modèle dans un fil durable et consultable depuis chaque client. Créer et piloter workflows et agents sur leurs graphes. Rendre chaque espace compréhensible et actionnable, y compris au clavier et à 320 pixels avec le texte doublé. Les actions, permissions et faits observés proviennent du daemon.

## Critères de terminé

- F-01 à F-05 et défauts découverts corrigés avec régression unitaire et parcours réel.
- Chat sur socket réel, pair de modèle local, profil versionné, provenance, admission 5/50, arrêt, refus des politiques, persistance après rechargement.
- Graphe engagé unique et connexité des topologies, édition visuelle, publication, cycle du run, CSV réparé et exécuté. Couplage agents et événements sur les trois niveaux.
- Treize routes utilisables, sélection du projet et de l’espace, reconstruction/recherche, vérification de modèle, PTY et instantanés comparés.
- Matrice Chromium 320/390/768/1440, deux thèmes, texte normal et doublé, mesures AA, clavier et revue des images.
- Gates renderer, Rust, fixtures, ts-rs, dossier, SBOM et outillage sur le commit final, justificatifs et intégrité des chemins, qualification sur les caches communs confirmés par Louis et retrait vérifié des copies de démarrage et du target privé après leur dernier usage.

## Remise locale à Antigravity

La clôture de cette fiche prend effet lorsque le reçu d’intégrité et les contrôles de la synthèse identifient le même commit. La revue porte sur la tête locale de `audit/astra-6.2-gui-ux-redesign-v2`. La [synthèse de qualification](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/00-SYNTHESE-REFONTE-V2.md) donne le SHA remis et les résultats effectivement lus. Le [reçu d’intégrité](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/integrity.json) atteste les conditions de sortie pour ce SHA. Antigravity conduit la double revue et décide de l’intégration sur `dev`.


## Actions de clôture ouvertes

La revue du candidat `eb9247d1` maintient la qualification ouverte. Les propriétaires du Chat vérifient les fils longs sur les trois clients, la reprise des références et la lecture du profil épinglé. Les propriétaires des graphes corrigent les insertions et les liaisons, puis confrontent l’état du run et la politique du rôle aux faits du daemon. Le banc qualifie leur composition sur un même SHA avant remise à Antigravity.
