# ADR-21 — Stockage d’autorité sur un serveur MySQL

**Statut : proposé le 27 novembre 2026.** Louis demande de pouvoir configurer un serveur MySQL distant centralisé. SQLite reste le moteur local par défaut, conformément à INV-033. Cette proposition prépare une supersession partielle d’ADR-01 et du profil de stockage d’ADR-14. Les profils SQLite et MySQL conservent la même interface de daemon.

## Périmètre

Un serveur MySQL peut héberger plusieurs bases distinctes. Chaque base Unleash porte sa propre autorité, sa lignée, ses droits et ses références d’artefacts. Un seul daemon actif écrit dans une base donnée. Le verrou par identité OS reste nécessaire et l’exclusivité de la base doit aussi être observable entre hôtes. Le périmètre du premier adaptateur est MySQL 8.4 avec InnoDB et un serveur d’écriture. REQ-CORE-001 et les garanties de F002/F018 restent applicables.

L’administrateur choisit le moteur au démarrage du daemon. Pour MySQL, la configuration prévoit l’hôte, le port, la base, le compte, la confiance TLS et une référence d’identifiant accessible avant l’ouverture du Store. Le mot de passe est résolu dans le magasin de secrets local. Le daemon vérifie le certificat et l’identité du serveur. Un échec de connexion ou de qualification arrête l’admission et conserve la sélection de stockage. Les identifiants et les erreurs sont expurgés dans les diagnostics publics. [Identité TLS MySQL](https://dev.mysql.com/doc/refman/8.4/en/connection-options.html)

Les sockets, les secrets et les exécuteurs restent locaux à l’autorité. La base centralise l’état et les références. Les octets d’artefacts résident dans l’emplacement durable dédié de cette autorité. Un transfert d’hôte ou depuis SQLite s’exécute hors ligne et vérifie l’inventaire, les empreintes et les reçus avant la reprise. Les index dérivés restent reconstructibles. [ADR-08](ADR-08-knowledge-index.md)

## Interface et garanties

Réutiliser la façade `UnleashStore` et les opérations typées `commit_command`, `get_project_snapshot`, `inspect_command_receipt` et `read_events`. `UnleashDaemon::start` qualifie le moteur sélectionné avant d’ouvrir le socket. Remplacer progressivement les usages daemon de `read_snapshot` et `execute_in_writer_tx` par les opérations Store correspondantes, notamment l’entrée et la sortie de reprise, l’événement de mode et l’initialisation du principal. Les clients continuent d’utiliser l’IPC.

Le point d’entrée Rust transmet le moteur dans `DaemonConfig::storage_backend`, avec `StorageBackend::Sqlite` par défaut. Tant que l’adaptateur manque, `StorageBackend::MySql` rend `DaemonError::StorageBackendUnavailable` avant la résolution de la racine locale, la prise du verrou OS ou l’attachement à une instance. La configuration administrateur suit les critères de qualification ci-dessous.

Le daemon acquiert l’exclusivité de la base avant la première écriture de prévol, de migration ou de reprise. L’adaptateur MySQL engage dans une transaction InnoDB l’état, le reçu, le journal, l’outbox et les réservations applicables. Il vérifie l’époque d’écriture dans chaque transaction et avant tout nouveau dispatch. Une perte de l’autorité ou de la connexion suspend écritures et dispatchs. Le daemon relit la lignée et les reçus avant reprise et réconcilie les commits d’issue incertaine. La qualification contrôle la durabilité effective et les prérequis du serveur, dont `innodb_flush_log_at_trx_commit=1` et `sync_binlog=1` si le binlog intervient dans la reprise. [Durabilité InnoDB](https://dev.mysql.com/doc/refman/8.4/en/innodb-parameters.html)

Les migrations MySQL ont leur historique et leurs empreintes. Un DDL atomique peut engager implicitement la transaction. Chaque migration comporte donc un journal de progression et vérifie son résultat avant d’ouvrir l’admission. Les index conditionnels et les contraintes différées du profil SQLite ont des oracles de comportement à transposer, avec collation et tri explicites pour les identités et curseurs. [DDL atomique MySQL](https://dev.mysql.com/doc/refman/8.4/en/atomic-ddl.html)

Le format de sauvegarde porte le moteur et une version de format. La transition de `GetBackupManifest` et `RestoreBackup` conserve la lecture des manifestes SQLite existants et contrôle la compatibilité avant restauration. Le snapshot réunit état et artefacts vérifiés. Le protocole F018 neutralise les exécuteurs, rapporte le delta des effets, gèle les scopes concernés et attribue une nouvelle lignée et un nouveau flux à la restauration.

## Qualification et exposition

1. Préparer un scénario `CreateProject` à partir de `t_m1_revise_project_ipc.rs` avec le `PostCommitHook` de T-F001-005. Couper la réponse après commit. Après redémarrage sur la même base, `GetCommandReceipt` et le rejeu de la même commande rendent le même reçu de la même lignée. `GetProject` retrouve la révision 1 et la souscription retrouve un seul `ProjectCreated` distinct, corrélé au watermark du même flux. Exécuter le même témoin sur les deux moteurs.
2. Reprendre les témoins F002 et F018 pour la parité des opérations exposées. Couvrir un deuxième daemon sur la même base depuis une autre instance, deux bases distinctes, une partition avec ancien écrivain, le commit d’issue inconnue, la déduplication outbox/inbox, la charge et les délais réseau, les migrations interrompues et la restauration cohérente avec les artefacts. Utiliser des bases de fixture dans un banc Docker isolé pour les essais MySQL.
3. L’exposition du choix du moteur exige la réussite des témoins de parité et les preuves par moteur. Documenter le démarrage, la maintenance et la bascule, adopter l’ADR de supersession et aligner les autorités F002/F018, le plan de recette et leurs projections. État produit de la proposition `not_run`.

L’adaptateur ajoute un dialecte de stockage, des procédures d’exploitation et un budget de latence réseau. Reporter le choix de la bibliothèque Rust à une vérification de sa licence, du TLS avec identité et de sa compatibilité avec la toolchain du workspace.
