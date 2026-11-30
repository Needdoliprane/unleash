# Retours d’expérience Unleash

Le [skill `retex`](../skills/retex/SKILL.md) utilise cette base pour retrouver les corrections qui s’appliquent au cas rencontré. À [G7](goal-protocol.md#7-clôture-et-rapport), `retro` reprend les mêmes entrées pour comparer leurs effets. Le journal du goal conserve les observations et la fiche donne l’état courant de la livraison.

## RETEX-008 — Qualifier le schéma courant avant la V1

Les travaux M2 et M3 avaient des critères de sortie pour la transition V021 et les montées de version MySQL. Le 28 novembre 2026, Louis demande de repartir d’une base vide à chaque changement de schéma de développement.

[ADR-23](../architecture/adr/ADR-23-current-database-schema.md) remplace ces critères. Le contrôle utile de F002 porte sur la création à vide, la relecture d’un reçu après redémarrage au même schéma et le refus d’une base incompatible sans mutation. Les résultats des anciennes transitions restent datés dans les journaux.

## RETEX-001 — Raccorder le parcours avant de compter un lot clos

Sur M2, les intégrations ont ajouté le démarrage du run, la création d’agent, des commandes de profils et la lecture de la préférence du skill. Le premier `AssignTask` vérifié consommait encore un bundle publié par le banc. Le suivi répétait `13/16` et détaillait les sous-lots sans identifier assez tôt le premier raccord qui permettrait d’accepter l’un des trois lots ouverts.

Le [protocole de goal](goal-protocol.md#6-boucle-et-conditions-darrêt) demande désormais un résultat d’acceptation, une action et un responsable pour chaque lot ouvert. Dans la [fiche M2](../state/goals/g0003-m2/goal.md#actions-de-clôture-ouvertes), le premier contrôle F003 suit `StartRun`, `CreateAgent` et `AssignTask` sur l’IPC public. L’assertion vérifie que le daemon produit le bundle à partir de la politique autorisée et des sources de contexte, puis observe l’admissibilité. Le rattachement de ce contrôle aux lots est appliqué au suivi. La preuve produit reste à obtenir.

La [rétro des trois lots M2](../state/goals/g0003-m2/journal.md#rétrospective-des-trois-lots-ouverts-de-m2) retrouve le même écart pour la disposition terminal F011 et la génération durable F012. Le [découpage](goal-protocol.md#2-plan-et-découpage) part désormais du plus petit test au point d’entrée produit. Les bancs existants doivent permettre d’observer le bundle émis par le daemon, la disposition et le devenir des ressources, puis l’adoption d’un résultat de génération après consommation unique du permis. Le premier rouge fonctionnel et le vert sur le candidat mesureront l’effet de cette correction pour chaque raccord.

## RETEX-002 — Rejouer le bon binaire

Pendant la qualification de Settings, une réextraction a conservé les dates Git et Cargo a réutilisé le binaire de référence. Le journal attribué au candidat contenait encore les deux échecs de la référence.

Les [règles de test](../rules/testing.md) demandent d’actualiser les dates, de comparer les empreintes et d’établir la provenance du binaire. Le banc IPC a déjà appliqué cette correction. Après recompilation attestée des deux révisions, il a observé deux échecs attendus sur `fcf5db4` et deux succès sur `0350f90`. Voir la [preuve RETEX-002](../state/goals/g0003-m2/journal.md#preuve-retex-002).

## RETEX-003 — Vérifier l’identité réellement engagée

La première revue de la préférence du skill a trouvé deux cas absents du banc. Un rôle de la même portée provenait d’une autre affectation. La dépréciation d’un skill encore épinglé était traitée comme sa révocation.

Pour une lecture issue d’un plan engagé, reprendre le lecteur de l’affectation effective et ajouter les contre-cas d’identité et de cycle de vie au test du contrat. Les deux cas ont échoué sur `9699167`, puis réussi sur `8acdc07`. Le candidat corrigé a été intégré dans `f0c0a20` après deux nouvelles revues. Voir la [preuve RETEX-003](../state/goals/g0003-m2/journal.md#preuve-retex-003).

## RETEX-004 — Vérifier le banc avant de recompiler

La compilation de composition M2 a échoué sur des répertoires en lecture seule. À la reprise, Docker Desktop s’annonçait démarré alors que son API expirait sans répondre. L’état de l’application indiquait seulement que son service hôte était lancé.

Au redémarrage du 22 novembre, les écritures du banc et deux tests du Store ont réussi. Au blocage suivant, l’API a répondu HTTP 200 alors qu’une commande dans le conteneur expirait. Les [règles de test](../rules/testing.md) vérifient maintenant une sortie dans le conteneur avant de tester ses écritures. Le premier effet est observé sur le banc F003. La sonde a isolé l’étape en défaut en 12 secondes et le test IPC est resté non exécuté. La [reprise Docker de V021](../state/goals/g0003-m2/journal.md#reprise-docker-et-validation-rust-v021) conserve les deux résultats verts, et la [rétro](../state/goals/g0003-m2/journal.md#rétrospective-des-trois-lots-ouverts-de-m2) donne le contrôle de reprise du test suivant.

Le 23 novembre, ROOT a essayé plusieurs volumes avant de lire le journal de lancement macOS. Le journal retrouve la demande d’autorisation de Lima, du prévol Virtualization et de llama.cpp, sur SMB et sur les volumes de comparaison. Une expiration seule ne permettait pas de localiser la cause. Les règles de test placent maintenant cette lecture avant un changement de volume ou la préparation de l’invité. La [preuve de lancement](../state/goals/g0003-m2/journal.md#preuve-retex-004--autorisation-de-lancement-macos) situe le blocage au premier prévol et conserve les conditions de reprise.

Sur la fixture Ollama de Q-19, le port était en écoute pendant la détection du GPU. La première sonde a interrompu ce démarrage. Après correction du banc, deux sondes ont expiré puis l’API a répondu sur le même PID, avant l’échéance de démarrage. Après un autre arrêt, la lecture du manifeste v2 a retrouvé l’import engagé et permis de reprendre avec le modèle existant. Voir la [reprise de la fixture Ollama](../state/goals/g0003-m2/journal.md#reprise-de-la-fixture-ollama).

## RETEX-005 — Valider les expressions du workflow avant intégration

La rétro G7 du cycle Settings a retrouvé trois conditions `jobs.*.if` invalides dans le workflow publié avec M1. Elles utilisaient `hashFiles`, disponible au niveau des étapes après le checkout.

Les trois manifestes sont requis et suivis. Le correctif retire ces conditions de job et prend la version de pnpm dans le manifeste du renderer. `actionlint` relève trois erreurs sur le workflow publié et passe sur le candidat. Les [règles de test](../rules/testing.md) prévoient ce contrôle pour chaque workflow modifié. Le résultat de la CI distante reste à observer. Voir la [preuve du correctif CI](../state/goals/g0003-m2/journal.md#preuve-du-correctif-ci).

## RETEX-006 — Identifier le chargement natif bloqué sur SMB

Le banc Settings est resté muet avant les tests. Un échantillon a situé l’attente dans `dlopen`. Après le remplacement des compilateurs natifs par leurs distributions WebAssembly, le même type d’attente a persisté et `lsof` a identifié le fichier facultatif `fsevents.node` sur SMB.

Le banc ponctuel redirige esbuild et Rollup vers les distributions de la même version et écarte le watcher facultatif. Le build Vite se termine et Vitest exécute les quatre cas ciblés de validation de configuration. Les [règles du renderer](../rules/gui-renderer.md#contrôles-ponctuels-sur-smb) donnent la condition d’emploi. La [preuve RETEX-006](../state/goals/g0003-m2/journal.md#preuve-retex-006) indique la portée qualifiée.

## RETEX-009 — Qualifier un script de banc par sa première exécution réelle

Le 24 novembre, le script de reprise du banc Docker s’est arrêté à son contrôle d’inactivité : `docker top -eo comm=` est refusé par le démon (« Couldn’t find PID field »), qui exige une colonne PID dès que des options `ps` sont fournies. Le script avait passé `sh -n` et ShellCheck, jamais son mode `run`. Quatre autres défauts des scripts du banc ne sont apparus qu’à l’exécution.

Le contrôle d’inactivité demande maintenant `-eo pid,comm`, en-tête ignoré, et refuse un banc occupé. Les [règles de test](../rules/testing.md) demandent d’exécuter chaque chemin du banc sur un cas réel avant une longue série. Appliquée à la promotion du banc dans `tools/bench/` : chaque chemin exécuté et relu avant le commit `58ae0f2` (codes `0`, `1`, `101`, `2` et `3`, banc occupé, réseau absent), puis sur cette révision `cargo fmt`, l’installation hors ligne, `run build` et les cinq contrôles renderer de `gates.sh`, tous code `0`. Le même contrôle a rencontré une saturation d’entrées-sorties de la machine virtuelle Docker : un appel de 15 secondes a expiré pendant un transfert, sans message, et le répertoire vide laissé derrière a été retiré avant de le rejouer, vert.

Le même soir, une instance de `bench.sh` a rendu une erreur de syntaxe parce que son fichier avait été modifié en place pendant son exécution : le shell lit un script commande par commande. Les scripts de `tools/bench/` se relisent donc une fois en mémoire à leur lancement, chacun pour soi, y compris celui qu’un autre lance. Dans le banc, une instance en cours a fini avec son marqueur après une réécriture de `bench.sh`. Lancé dix fois, réécrit entre 100 et 500 ms : neuf contrôles normaux, contre six sorties à `0` sans contrôle et quatre erreurs de syntaxe sans la garde. Non couvert : une réécriture qui chevauche la lecture initiale ; réécrit 3 à 80 ms après le lancement, le script gardé a encore été faussé sept fois sur huit, dont quatre sans bruit.

## RETEX-010 — Ne pas partager un volume de compilation entre arbres différents sans verrou ni marque d’arbre

Le 25 novembre, pour éviter des compilations à froid sur un disque de VM lent, six bancs de rédacteurs ont monté le volume de compilation du banc M2. Les noms d’artefacts des crates du workspace ne dépendent pas du chemin des sources : un seul `libunleash_store-<hash>.rlib` servait plusieurs arbres, et la fraîcheur repose sur les dates. Un rédacteur a lié du code d’un autre arbre (erreurs `E0432` et `E0425`, journal `evidence/g0003-m2/settings-policy-20261125/red-existing-cbf99d4.log`) ; un autre a trouvé à l’emplacement partagé un `unleash-process-host` venu d’un banc voisin. Les contrôles obtenus sur ce volume de 00:17 à 01:09 UTC ne prouvent rien.

`bench.sh` impose désormais un verrou global (un seul contrôle à la fois : `unleashd` et `unleash-process-host` déversés sont des chemins uniques) et une marque d’arbre (si un autre arbre a compilé depuis le dernier contrôle de celui-ci, ses sources sont rendues plus récentes que les artefacts partagés, ce qui force la recompilation des crates du dépôt ; les dépendances du registre restent réutilisées). Un vert n’est accepté que si le journal montre `Compiling unleash-<crate>` pour les crates concernés. Rejoué le même jour sur un second banc, avec deux arbres compilés tour à tour : `Compiling unleash-domain` au troisième contrôle, et une commande `pnpm` laisse la marque inchangée.

Second manquement, du même auteur : ce correctif a été déployé chez des rédacteurs actifs sans être qualifié par exécution réelle, à la différence du verrou. Deux défauts (délai du contrôle écrasé par `dock` ; sous-commande `renderer` en échec avant `pnpm`) ont été relevés par deux rédacteurs, puis corrigés et qualifiés. Un troisième correctif, préventif : une commande `pnpm` n’écrit pas la marque. Voir la preuve dans le [journal du programme](../state/goals/g0000-v1/journal.md), section « 25 novembre — deux défauts de l’outil de banc sur volume partagé, et première exécution de `cargo deny check` (00:45–01:15 UTC) ».

## RETEX-011 — Aucun changement d’un script de banc sans qualification par exécution

Le 25 novembre, de 18:06 à 18:25 UTC, troisième manquement du même auteur à RETEX-009. Un correctif de `bench.sh` (révision exécutée écrite en tête de chaque journal) a été posé par renommage après un seul `sh -n`. Une apostrophe mal placée dans une chaîne `sh -c ‘…’` coupe cette chaîne sans faute de syntaxe pour le script extérieur : le script invité se réduisait au mot `source`. Tout contrôle de tous les rédacteurs — treize actifs — a rendu « Issue inconnue » : journal de six octets, sans marqueur, code 3. Un rédacteur l’a relevé au bout de treize minutes ; la correction tient en un caractère.

La commande `bench-qualify.sh <conteneur> <étiquette-de-source>` vérifie la syntaxe et l’empreinte du banc, exige la réussite du prévol, puis lance une commande courte dans un banc réel. Le premier journal `evidence/g0000-v1/bench/20261124/logs/qualify-m2comp-20261125T182531Z.log` confirme la commande invitée et son terminal à 0. Son en-tête `commit=inconnu` invalide la qualification de la source. Le filtre précédent acceptait le préfixe seul. Le pipeline d’affichage du prévol pouvait aussi masquer le code d’échec.

Le transfert de source inscrit maintenant le commit de Git après extraction. Le banc inscrit ce commit en tête des contrôles. Le script de qualification exige un commit complet vérifiable par Git, un marqueur terminal unique à 0 et la même empreinte du banc à la fin. La reprise doit constater le refus d’une source sans commit, puis la réussite d’une source transférée avec le commit attendu. Le premier résultat reste à obtenir dans Docker. Inscrire l’empreinte qualifiée dans la feuille de reprise avant diffusion. Les chemins `source`, `resync`, `renderer` et `create --tmpfs` gardent chacun leur contrôle applicable.

## RETEX-012 — Un banc nommé sur le volume de compilation commun compile une seconde famille d’artefacts

Le 29 novembre, de 14:24 à 15:08 UTC, les gates de ROOT (M1, puis la pointe M2) ont tourné dans un banc nommé, `unleash-bench-root-20261129`, qui montait le volume de compilation commun sans le sélecteur `shared`. Le sélecteur applique `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_TEST_DEBUG=0` et `CARGO_PROFILE_DEV_DEBUG=0` ; hors de lui, la campagne compile une seconde famille d’artefacts, avec debuginfo complète et cache incrémental : plus de 100 Go pour une campagne. Le disque de 218 Go de la machine virtuelle Docker, partagé avec deux autres projets, a été saturé à 14:45 : tout contrôle refusé (« No space left on device ») pendant vingt-trois minutes, quatre rédacteurs à l’arrêt, conteneurs des autres projets incapables de démarrer. Aucun garde ne mesurait l’espace libre ; la marque d’arbre elle-même a été tronquée par une écriture échouée. Cause : ROOT, qui avait suivi la recette du « banc nommé explicitement » sans voir que le profil de campagne n’était lié qu’au sélecteur.

Le nettoyage s’est fait sous le verrou, après listage lu : `debug/incremental` et `debug/doc` (54 Go), 593 binaires de test de plus de six heures (71 Go), puis 28 702 fichiers des unités sans fichier antérieur au jour même, sorties et empreintes ensemble (42 Go) : 147 Go rendus. `bench.sh` applique désormais le profil de campagne à tout banc qui monte le volume commun, nommé ou non, et refuse un contrôle quand il reste moins de 20 Gio libres sur ce volume (`UNLEASH_BENCH_MIN_FREE_KIB`). Les gates de ROOT passent par `shared` et tiennent le verrou en un seul invité pour formatage, Clippy, campagne et doc : sur l’arbre d’intégration `d6d897a0`, les quatre contrôles ont pris six minutes. Les chemins nouveaux de `bench.sh` (inspection du volume monté, garde d’espace, refus sous le seuil) se qualifient par `bench-qualify.sh` et par un seuil artificiellement haut ; leur résultat est consigné dans le [journal du programme](../state/goals/g0000-v1/journal.md), section du 29 novembre. Journaux de l’incident : `.claude/evidence/g0000-v1/lifecycle/20261129/`.

## RETEX-013 — Un test qui lance un processus le possède jusqu’à sa fin

Le 29 novembre, à 15:23, 16:14 et 16:20 UTC, le test `e2e_m0_surfaces` (délai de 10 s, dépassé sous charge du banc commun) a laissé son `unleashd` vivant : `spawn_unleashd` rendait un `Child` nu, qu’une panique détruit sans arrêter le processus. Le contrôle d’inactivité du banc refusait alors tout contrôle à tous les rédacteurs (« Processus à réconcilier ») : trois réconciliations par SIGTERM, environ cinquante minutes perdues. Trois autres fichiers de test portaient déjà chacun leur propre garde (`ChildGuard`, `FixtureDaemon`) : la règle existait de fait, sans être écrite ni partagée.

`unleash_testkit::OwnedChild` termine et récolte l’enfant à sa destruction et s’utilise comme lui. Les deux fichiers qui lançaient le démon nu l’emploient. Le témoin `e2e_m0_panicking_test_never_leaves_its_daemon_behind` panique avec le démon en sa possession puis vérifie qu’il n’est plus vivant ; il tue lui-même l’orphelin qu’il constate, pour ne pas bloquer le banc en restant rouge. La règle est écrite dans [les règles de test](../rules/testing.md) ; `tools/bench/reconcile-orphan.sh` réconcilie un orphelin seulement sous ses conditions, vérifiées dans le conteneur (verrou libre, aucun contrôle en cours, parent docker-init, `--data-root` sous `/tmp/`). Reste à faire : remplacer les trois gardes locales par la garde partagée. Le témoin a d’abord été rouge pour une mauvaise raison (démon non démarré : répertoire de rendez-vous sans droit 0700) : un rouge ne vaut que par son message. Journaux : `.claude/evidence/g0000-v1/root-fixes-20261129/`.

## RETEX-014 — Un marqueur de conflit suivi n'est pas vu par le validateur du dossier

Le 29 novembre, la résolution manuelle d'un cherry-pick de l'ADR-23 (`fdbe343d`) a laissé un `<<<<<<< HEAD` à la ligne 69 de `.claude/INDEX.md`, entre l'entrée ADR-20 (côté intégré) et l'entrée ADR-23 (côté M3). `validate.py` rendait 0 erreur : il compare le dossier à lui-même et ne lit pas les marqueurs. Le défaut a passé trois commits de la lignée destinée à `dev` ; il a été trouvé par la revue indépendante du dossier, juste avant la publication.

La liste de l'index se régénère par `tools/design-package/index.py` (le dossier dispose de l'outil ; il ne s'édite pas à la main). La publication sur `dev` et la fusion dans la lignée intégrée refusent désormais un arbre qui contient un marqueur suivi (`no-conflict-markers.sh` : `<<<<<<< `, `>>>>>>> `, `=======` seul, fichiers `-diff` exclus) ; le contrôle a rendu « aucun marqueur » sur `dev`, M2, M3 et M4 après correction (`896d64a0`). Depuis le même jour, `validate.py` signale chaque marqueur suivi d’un fichier texte du dossier (`conflict marker <chemin>:<ligne>`, code 1) ; témoin réel : un marqueur ajouté à `architecture/adr/README.md` rend une erreur, et `common.conflict_marker_lines` a ses tests unitaires. Journaux : `.claude/evidence/g0000-v1/dossier-schema-20261129/reviews/`.
