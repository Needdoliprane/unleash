# ADR-23 — Schéma de base courant avant la V1 publiable

**Statut : accepté le 28 novembre 2026 sur décision de Louis ; précisé le 29 novembre 2026 (voir ci-dessous).** L’ADR remplace les clauses de mise à niveau de base pré-V1 du dossier R7, dont [ADR-01](ADR-01-sqlite-persistence.md) et [ADR-14](ADR-14-local-data-oss.md) sur ce périmètre.

## Décision

La V1 publiée fournira le premier schéma de référence. Jusqu’à cette publication, chaque révision fournit le SQL complet du schéma courant pour SQLite et pour le profil MySQL en qualification. Une évolution modifie ce SQL de création. Chaque évolution du SQL de création incrémente le numéro de version du schéma courant (`CURRENT_SCHEMA_VERSION`), qui identifie aussi les sauvegardes compatibles. Le développeur arrête l’instance concernée, recrée explicitement la base de développement désignée, puis repart des fixtures de cette révision.

- Une base vide reçoit directement le schéma courant. SQLite engage sa création dans une transaction. MySQL qualifie le schéma complet avant la première admission.
- Le Store vérifie en lecture toute base non vide avant admission ou modification du schéma, des données ou de l’état d’autorité. Une base d’une autre révision, incomplète ou inconnue est refusée. Les fichiers techniques de lecture du WAL suivent le profil natif de SQLite. La recréation est réservée à une base de développement explicitement désignée et reste extérieure au démarrage du daemon.
- Le produit et les outils de développement n’entretiennent aucune chaîne de migrations, backfill, conversion, downgrade ou couche de rétrocompatibilité historique pré-V1. Une sauvegarde du schéma courant peut être restaurée selon le contrat F018. Les schémas de snapshots antérieurs restent incompatibles.

La reprise, les transactions, les reçus et les garanties d’exclusion s’appliquent à des redémarrages sur le même schéma. Les contrats et profils explicitement retenus comme fonctionnalités de V1 suivent leurs propres exigences.

## Précision du 29 novembre 2026

Louis, le 29 novembre 2026 : tant que la V1 n’est pas disponible, aucune migration de base de données n’est écrite, et l’héritage (`legacy`) comme la rétrocompatibilité sont interdits ; le sujet rouvre une fois la V1 disponible. Les données de développement sont perdues d’avance. Au lieu d’enchaîner des migrations, chaque révision doit fournir un outil d’amorçage qui repose un jeu de données de développement reproductible par les opérations du daemon ; cet outil se maintient avec les contrats (une opération qui change le fait échouer à la compilation ou à son témoin). L’outil livré (`unleash dev seed`, jeu `unleash-dev-seed-v1` en dix-sept pas dans `crates/unleash-cli/src/dev_seed/plan.rs`) exécute exclusivement les opérations publiques du daemon (`CreateProject`, `ReviseProject`, `AssignMission`, `SetProviderProfile`, `SetPolicy`, `CreateWorkflowDraft`, `ValidateWorkflowDraft`, `PublishWorkflowVersion`, `CreateRun`, puis `SetSettings` pour la politique modèle) : il publie notamment la version de workflow `devseed.alpha.ready@1` et crée un run opérationnel `prepared` sur `devseed-alpha`, relus et vérifiés de bout en bout par son témoin d’intégration (`crates/unleash-daemon/tests/t_dev_seed_fixture.rs`).

Les revues écartent tout chemin d’héritage, de rétrocompatibilité ou de conversion comme elles écartent une migration. Les contrats et profils explicitement retenus comme fonctionnalités de V1 (contrats versionnés d’IPC, de workflows, de skills) suivent leurs propres exigences. Le guide et la documentation de migration sont retirés du plan de publication ([ADR-14](ADR-14-local-data-oss.md), [product-requirements.md](../../specs/product-requirements.md)) jusqu’au contrat ultérieur de mise à niveau.

## Qualification

Sur SQLite et sur le profil MySQL lorsqu’il est qualifié, [T-F002-005](../../features/F002-persistence-events/tests.md) crée une base vide, vérifie la réouverture et le rejet d’un autre schéma sans mutation. Les anciennes preuves de migration restent historiques. Les essais de mise à niveau à partir de la première V1 relèveront d’un contrat ultérieur.
