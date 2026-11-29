# ADR-23 — Schéma de base courant avant la V1 publiable

**Statut : accepté le 28 novembre 2026 sur décision de Louis.** L’ADR remplace les clauses de mise à niveau de base pré-V1 du dossier R7, dont [ADR-01](ADR-01-sqlite-persistence.md) et [ADR-14](ADR-14-local-data-oss.md) sur ce périmètre.

## Décision

La V1 publiée fournira le premier schéma de référence. Jusqu’à cette publication, chaque révision fournit le SQL complet du schéma courant pour SQLite et pour le profil MySQL en qualification. Une évolution modifie ce SQL de création. Le développeur arrête l’instance concernée, recrée explicitement la base de développement désignée, puis repart des fixtures de cette révision.

- Une base vide reçoit directement le schéma courant. SQLite engage sa création dans une transaction. MySQL qualifie le schéma complet avant la première admission.
- Le Store vérifie en lecture toute base non vide avant admission ou modification du schéma, des données ou de l’état d’autorité. Une base d’une autre révision, incomplète ou inconnue est refusée. Les fichiers techniques de lecture du WAL suivent le profil natif de SQLite. La recréation est réservée à une base de développement explicitement désignée et reste extérieure au démarrage du daemon.
- Le produit et les outils de développement n’entretiennent aucune chaîne de migrations, backfill, conversion, downgrade ou couche de rétrocompatibilité historique pré-V1. Une sauvegarde du schéma courant peut être restaurée selon le contrat F018. Les schémas de snapshots antérieurs restent incompatibles.

La reprise, les transactions, les reçus et les garanties d’exclusion s’appliquent à des redémarrages sur le même schéma. Les contrats et profils explicitement retenus comme fonctionnalités de V1 suivent leurs propres exigences.

## Précision du 29 novembre 2026

Louis, le 29 novembre 2026 : tant que la V1 n’est pas disponible, l’héritage (`legacy`), la rétrocompatibilité et les migrations de base de données complexes sont interdits ; le sujet rouvre une fois la V1 disponible. Les données de développement sont perdues d’avance. Plutôt que d’enchaîner des migrations, la révision fournit un outil d’amorçage qui repose un jeu de données de développement reproductible par les opérations du daemon, et cet outil se maintient avec les contrats : une opération qui change le fait échouer à la compilation ou à son témoin. Les revues écartent tout chemin d’héritage, de rétrocompatibilité ou de conversion comme elles écartent une migration.

## Qualification

Sur SQLite et sur le profil MySQL lorsqu’il est qualifié, [T-F002-005](../../features/F002-persistence-events/tests.md) crée une base vide, vérifie la réouverture et le rejet d’un autre schéma sans mutation. Les anciennes preuves de migration restent historiques. Les essais de mise à niveau à partir de la première V1 relèveront d’un contrat ultérieur.
