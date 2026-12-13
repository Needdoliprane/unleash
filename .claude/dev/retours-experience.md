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

Sur M3, le premier essai de démarrage s’arrête avant compilation sur la résolution hors ligne de `sqlx`. Le `CARGO_HOME` par défaut ne permet pas d’extraire les archives du registre de remplacement dans son montage en lecture seule. Pour les arbres qui contiennent ce verrou Cargo, reprendre ensemble la configuration de source F002 et son `CARGO_HOME` de projet inscriptible dans Docker, y compris pour les tests SQLite. Le premier essai avec ce couple compile et atteint l’assertion de la régression sur `56f496d`. Le journal M3 consigne la commande et le résultat dans « Témoin d’initialisation du daemon ».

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

## RETEX-015 — Un pipeline `| tee` sans `set -o pipefail` en CI masque un échec de test

Le 30 novembre, la génération des preuves M2 (`tools/qualification/gen_m2_evidence.py`) à partir des journaux bruts de la CI GitHub Actions (`46538405567` sur `dev@e4b6c702`) a relevé 1 échec dans la passe `fixture` du job `Rust (macos-latest)` (`provider_service_evaluation::tests::generation_ipc::t_f012_generation_active_mandate_persists_one_result_and_replays_after_restart`, `InsecurePermissions` `0o755` vs `0o700` sur `/tmp/f012-gen-ipc-*`), alors que le job GitHub Actions avait conclu en `success`. Cause : l'étape `Tests à binaires de fixture` de `.github/workflows/ci.yml` enchaînait `cargo test ... | tee "$RUNNER_TEMP/fixture-tests.log"` sous `bash -e` par défaut sans `set -o pipefail` ; le code de sortie `0` de `tee` masquait ainsi le code `101` de `cargo test`.

`.github/workflows/ci.yml` active désormais `set -o pipefail` en tête de l'étape `Tests à binaires de fixture` (tout échec `cargo test` fait échouer immédiatement le job). Le test `generation_ipc` (dont le chemin de service managé Ollama relève de Q-19 / `EXT-MODEL-LOCAL`) reçoit le correctif `rendezvous.path().join("run")` (`0o700`) et est explicitement écarté de la passe fixture CI jusqu'à la qualification Q-19. Journaux : `.claude/evidence/g0000-v1/m2-exit-final-e4b6c70227f4abf2859927760f10fce42e9b9f3f/m2-side-report.md`.

## RETEX-016 — Portabilité XNU macOS, drivers `--ignored` et motifs de revue Wave 3B

Lors de la stabilisation M3–M7 jusqu'au vert CI `5/5` sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` (exécution GitHub Actions `46656756009`), trois classes de défauts récurrents ont été isolées entre le banc Linux, le runner `macos-latest` ARM64 et la double revue (Standards + Spécification/Avocat du Diable) des vagues IPC `Wave 3B-A/B/C/D` :

1. **Portabilité noyau macOS XNU et profils Seatbelt (`REQ-CORE-001`, `REQ-CLI-002`, `REQ-SEC-001`)** :
   - Sur XNU (`macOS`), le premier `write(2)` sur un tube/socket Unix pose le bit interne `FWRITTEN` (`0x10000`) dans `F_GETFL` que `OFlags::all()` retient ; tout test comparant les drapeaux de fichier doit masquer explicitement sur les bits POSIX observables (`OFlags::ACCMODE | OFlags::NONBLOCK | OFlags::APPEND | OFlags::SYNC | OFlags::DSYNC`), et poser `set_read_timeout(Some(OUTPUT_WAIT))` sur le flux diagnostic avant de relâcher la sortie surveillée (`crates/unleash-cli/tests/t_f015_002_op_watch_backpressure.rs`, commits `51214724`, `f835ee27`).
   - Un `fork()` concurrent dans le même processus peut brièvement hériter du descripteur `O_CLOEXEC` avant `exec()` et retenir un `flock` après le simple `close()` : `AuthorityLock::drop` (`crates/unleash-platform/src/authority.rs`, commit `f4122395`) efface et synchronise les métadonnées puis appelle explicitement `flock(file, FlockOperation::Unlock)` avant fermeture.
   - Sous Seatbelt macOS (`StrictServiceV1`), un binaire déclaré en `ResourceKind::Service` exige `IsolationProfileKind::LocalManagedService` plutôt que `WorkspaceCommand` (`crates/unleash-process-host/tests/process_host_runtime.rs`, commit `178fa066`).
2. **Garde `--ignored` sur les drivers internes et discipline `OwnedChild` (`RETEX-013`, `REQ-CORE-004`)** :
   - L'étape CI `Tests à binaires de fixture` exécute `cargo test -- --ignored` sur tous les tests ignorés non listés en `--skip` : un driver enfant interne `#[ignore]` comme `wave3ba_process_host_driver` (`crates/unleash-daemon/tests/t_v1_ipc_3b_a.rs`, commit `70e457ab`) doit retourner sans erreur si sa variable d'amorçage (`ENV_BOOTSTRAP`) est absente, plutôt que de paniquer ; et conformément à [RETEX-013](#retex-013--un-test-qui-lance-un-processus-le-possède-jusquà-sa-fin), tout harnais lançant des hôtes processus (`DaemonHarness::drop`, commit `d09ee9dc`) doit tuer et récolter ses enfants avant sortie.
3. **Motifs récurrents détectés en double revue Wave 3B (`ad582e9f`, `50ced727`, `b62c63d0`, `24329504`, `8627dfc6`, `72388496`, `1e5e6570`)** :
   - **Anti-oracles (`ErrorCode::NotFoundOrHidden`)** : ne jamais révéler par le code d'erreur l'existence d'une ressource hors portée `allowed_projects` ou liée à un compte inactif.
   - **Ordre de contrôle `authority_generation` en tête** : vérifier l'époque d'autorité *avant* tout lookup métier, contrôle de révision ou CAS.
   - **Blocage `DaemonMode::ReadOnlyRecovery` fail-closed** : refuser toute mutation, y compris rejeux CAS et transactions directes, dès que le démon est en mode de reprise lecture seule (`REQ-REC-005`, `REQ-CORE-006`).
   - **Atomicité du writer unique** : regrouper lecture d'état courant, écriture, journalisation dans `events.sequence`, outbox et reçu dans une unique transaction writer SQLite.

## RETEX-017 — Contre-audits indépendants V1, anti-surrevendication des preuves et durcissements W1–W3

À l'issue des trois audits indépendants du 1er décembre 2026 (sécurité `SEC-*`, fonctionnel/UX `FUN-*`/`V1-*`/`S-*`/`AUTO-*`, et qualification/alignement documentaire `DOC-001..005`), des vagues de remédiation `W1`–`W3` + `SEC-006`, de l'intégration modulaire AIFM Tranche 1 (`ADR-24`) et de la stabilisation CI #15 jusqu'à `d68ec0ffb6ec76f8132fa4f43492fec42805d255`, sept règles de discipline d'ingénierie s'ajoutent :

1. **Anti-surrevendication dans `qualification/evidence/EV-*.json` (`DOC-001`, `DOC-003`, `DOC-004`, `DOC-005`)** :
   - Distinguer explicitement `"result": "passed" | "partial" | "not_run"` : toute exigence dépendant d'une porte externe (`EXT-GUARD`, `EXT-DOC`, `EXT-LINUX-ISOLATION`, `EXT-MYSQL`, `EXT-OS`, `EXT-DIST`, `EXT-OSS`, `EXT-BROWSER`, `EXT-MODEL`, `EXT-MODEL-LOCAL`, `GATE-GUIDED`) ou ne couvrant qu'un sous-ensemble de ses clauses doit porter `"partial"` (et lister ses `clauses_verified`, `clauses_not_run` et `external_gates`), jamais un `"passed"` uniforme hérité d'un double loopback ou d'un seul sous-cas.
   - Toute référence dans `verified_tests` doit correspondre au SHA évalué et à un test réellement exécuté et existant (vérification automatisée `100 %` contre les journaux du banc et l'AST des fichiers), et les assertions de flux (`SubscribeEvents`) doivent comparer l'égalité exacte pré/post-reconnexion (`DOC-005` dans `e2e_v1_parcours_q20`).
2. **Parité statique vs parité interactive et hygiène DTO des clients (`DOC-002`, `V1-00..V1-09`, `S-01..S-03`, `FUN-002/004`, `W3E`)** :
   - La bijection statique (`58/58 PAR-*`, `200/200` opérations client) et les tests headless (`Vitest` / `TestBackend`) ne valident pas l'expérience sur WebView OS native ni sur vrai PTY multi-plateformes : la case programme correspondante reste ouverte jusqu'à qualification OS et sessions humaines `GATE-GUIDED`.
   - Côté client GUI/TUI, ne jamais fabriquer de reçu synthétique hors mode démo explicite, aligner strictement chaque contrat sur le daemon (`validation_receipt_id` vs `validation_id`, `status`/`consented_scopes`) et préserver les saisies locales lors d'un refus ou conflit de révision.
3. **Ordre physique-avant-catalogue et rétention *fail-closed* des barrières de reprise (`FUN-010`, `W1-A`, `W1-R`)** :
   - Sous rotation `7+4` des sauvegardes, exécuter le retrait physique des fichiers expirés *avant* de retirer les entrées correspondantes du catalogue ; conserver `restore-barrier.json` sur tout refus ou reprise partielle jusqu'à complétion vérifiée, et drainer/neutraliser les workers avant snapshot de restauration (`ReadOnlyRecovery` en repli fail-closed).
4. **Réservation worst-case pré-dispatch et non-coercition des coûts (`F012-R01`, `D016-01`, `R04`/`R05`)** :
   - Calculer la borne maximale de coût *avant* le dispatch réseau et bloquer/réserver atomiquement sur tous les comptes applicables sans double comptage ; préserver les usages absents (`null`, jamais `0`) et conserver les réservations sur `OutcomeUnknown`.
5. **Bootstrap modulaire autonome par défaut (`ADR-24`, `unleash-aifm-bootstrap`)** :
   - Garder toute intégration externe optionnelle (pull mission AIFM C12) isolée dans une crate dédiée, désactivée sans configuration explicite pour préserver l'autonomie complète d'`unleashd` par défaut, et qualifier ses transitions critiques (`fetch`/`apply`/`acknowledge`/`403`/`409`/`503`) sur double HTTPS mTLS et binaire CLI réel.
6. **Ancres de confiance compile-time et workflow de release *fail-closed* (`SEC-006`)** :
   - Ne jamais accepter de variable d'environnement runtime pour rediriger l'updater GUI : épingler `GuiUpdaterPolicy::from_compile_time_env` exclusivement sur `option_env!("UNLEASH_RELEASE_MANIFEST_URL")` (HTTPS strict) et `option_env!("UNLEASH_RELEASE_PUBLIC_KEY_HEX")` (32 octets Ed25519), rester *fail-closed* (`UpdaterNotConfigured`) par défaut, épingler toutes les actions GitHub packaging par SHA complet de 40 caractères et échouer fermé lorsqu'une signature `EXT-DIST`/`EXT-OSS` est demandée sans secrets.
7. **Unicité inter-threads de `SequentialUuidGenerator::default()` et délais CI sous charge (`d68ec0ff`)** :
   - Semer `SequentialUuidGenerator::default()` via un compteur atomique global au processus pour supprimer toute collision d'ID entre fils/fixtures parallèles, et calibrer largement (`15s`–`20s`) les délais d'attente de tests IPC concurrents (`t_f012_connect_ipc`, `t_f006_publish_workflow_ipc`) soumis à la contention CPU des runners Ubuntu/macOS.

## RETEX-018 — Audit d'intégration V1, réconciliation honnête des preuves et durcissement gouvernance/CI (`g0011-v1-qualif`)

Les deux contre-audits croisés menés sur `origin/dev@b8b4fe98` (qualification V1 Codex `R7-001..013` et audit complet Claude `A01..A06`, dont `A06-001..311`) puis la remédiation en six pistes jusqu'à `e39d2431` imposent huit règles permanentes :

1. **Vérification clause par clause avant `"passed"` (`A06-001..311`, `A06-015`, `R7-002..013`)** :
   - Un `"passed"` dans `qualification/evidence/EV-*.json` n'est autorisé que lorsque **100 % des sous-clauses et contre-exemples** de `T-Fnnn-nnn` et `AC-Fnnn-nnn` sont prouvés par des témoins réels exécutés sur le produit (pas via des doubles en mémoire, des marqueurs auto-déclarés ni des assertions tautologiques).
   - [`tools/qualification/gen_m2_evidence.py`](../../tools/qualification/gen_m2_evidence.py) exige désormais explicitement une attestation `full_clauses_verified = true` sur le `--sha` exact avec `gaps` vide, `external_gates` vide et zéro témoin `ignored` avant de rendre `"passed"` (sinon `"partial"`).
   - Toute ligne consolidée comme `T-F017-013 -> EV-F017-007` (`R7-008`) reste tracée explicitement dans `tests.md` et dans la fiche retenue ; aucun critère interne comme `EV-F018-006` (`R7-006`) ne doit être assimilé à une porte externe `EXT-OS` / `EXT-DIST`, et toute porte dérivée telle que `EXT-LIVE` (`EV-F012-012`, `R7-007`) est consolidée avec propriétaire et preuve attendue sous `EXT-MODEL`.
2. **Commandes `/bin/sh -n` valides et zéro sous-commande inventée (`R7-001`)** :
   - Chaque champ `command` dans `qualification/evidence/EV-*.json` doit passer `/bin/sh -n` avec code `0`, sans prose non commentée ni parenthèses descriptives, et n'appeler que de vraies commandes exposées par `tools/bench/gates.sh` ou `tools/bench/bench.sh` (jamais une sous-commande inexistante comme `run-docker-gates`). Les fiches `"result": "not_run"` utilisent un commentaire shell `# not_run: ...`.
3. **Épinglage SHA-40 en CI, `persist-credentials: false`, parité `--skip` et format:check (`CI-INTEGRITE-001`)** :
   - Chaque référence `uses:` de `.github/workflows/ci.yml` (comme `release-package.yml`) est épinglée à un commit Git de 40 caractères avec `permissions: { contents: read }` et `persist-credentials: false` sur tous les `actions/checkout`.
   - `tools/bench/gates.sh` et `.github/workflows/ci.yml` doivent maintenir exactement les mêmes contrôles (`pnpm --dir apps/gui-renderer run format:check`) et la même liste `--skip` de drivers enfants `#[ignore]` (`::track_b_process_host_driver`), jamais cités comme témoins `verified_tests`.
4. **Politique explicite `cargo-deny` (`SUPPLY-001`, `A02-006`)** :
   - Maintenir `[advisories] unmaintained = "workspace"` dans `deny.toml` pour les crates transitives Tauri/WebKitGTK (`proc-macro-error 1.0.4`, `RUSTSEC-2024-0370`) sans jamais affaiblir `yanked = "deny"`, `wildcards = "deny"` ni la liste des licences autorisées, et vérifier `cargo-deny check` à code `0`.
5. **Cohérence des rapports de sortie et états `goal.md` (`A06-007`, `A06-013`, `R7-010`)** :
   - Aucun jalon (`M2..M7`) ne reste clos (`done`) tant que ses preuves `EV-*` comportent des lignes `partial`/`not_run` ou des portes externes ouvertes ; `qualification/m2..m7/exit.md` et `g0000-v1/goal.md` doivent être alignés à l'entier près depuis les `240` fichiers `EV-*.json`, les ADR refléter l'état réel des tranches livrées (`ADR-23` pour `unleash dev seed`, `ADR-24` pour AIFM Tranches 1 & 2 tout en conservant l'invariant standalone `unleash-aifm-bootstrap`) et chaque saut de numérotation (comme le numéro d’ADR `22` réservé dans `architecture/adr/README.md`) être justifié.
6. **Éliminer les attentes murales courtes dans les tests concurrents (`e39d2431`)** :
   - Éviter les TTL d'expiration d'une seconde (`expires_at_ms = now + 1_000`) dans les tests Store/IPC exécutés en parallèle sous contention CPU (ex. `t_f012_connect_store` corrigé sur `e39d2431` à `+60_000` avec horloge contrôlée), conformément au principe déterministe de [testing.md](../rules/testing.md).



## RETEX-019 — Sonde de fournisseur et échange dans le fil

Le démarrage du chat V2 a révélé deux frontières à qualifier. Un double HTTP explicite vérifie le protocole. Le chemin local positif requiert le véritable fournisseur identifié par le daemon. Son origine doit permettre à la fois l’inventaire et la génération. Une sonde réussie est consignée comme sonde. La conversation exige son propre tour, la persistance du message assistant et la relecture après reconnexion. Voir le [journal V2](../state/goals/g0016-gui-ux-redesign-v2/journal.md#5-décembre--premiers-parcours-et-révision-du-banc).

Le polling de qualification a rencontré l’identifiant attendu alors que la sonde était encore en cours. Le test du popover couvre maintenant la succession `pending` puis `succeeded`. Sur le vrai daemon, le même parcours a affiché le résultat terminal avant l’envoi de la question.

La première vérification TUI acceptait le code brut du daemon. Le profil Ollama affichait ainsi `succeeded · inventory` sans nommer le modèle détecté. La régression contrôle le texte lu à l’écran, l’identité de la sonde qui a produit l’inventaire et le détail technique du refus. Le parcours PTY exerce aussi deux profils dont la sonde a réellement été refusée. [Revue de parité du 5 décembre](../state/goals/g0016-gui-ux-redesign-v2/journal.md#5-décembre--revue-de-parité-et-parcours-longs-sur-eb9247d1).

## RETEX-020 — Vérifier l’action « Ajuster à la vue » jusque dans le graphe

Sur un run de 200 étapes, les mesures de contraste et de largeur passaient aux seize variantes tandis que le cadrage réduisait les nœuds à une fraction de pixel. La revue des images a découvert le défaut. La recette vérifie désormais la présence d’un nœud dans la partie visible après cadrage, le clic qui ouvre son inspecteur et la possibilité d’atteindre les autres étapes. Elle vérifie aussi qu’un graphe court, arêtes comprises, tient entièrement dans le canevas. Une vue partielle signale son échelle et conserve le défilement.

## RETEX-021 — Défilement du terminal après changement d’échelle

À 320 pixels et texte doublé, les cellules tenaient dans leur cadre, mais le dernier message pouvait sortir de la zone visible après un changement de police. Dans Chromium, la trace du premier rendu de xterm a montré que le texte était écrit avant le calcul de la hauteur défilable. Le repli des lignes modifiait aussi le numéro physique de la première ligne lue dans l’historique.

La recette compare le texte réellement visible, la position du défilement et la fin du tampon. Elle couvre le suivi du flux, la lecture de l’historique et le retour à la fin. La première réduction à largeur fixe a passé douze transitions de police et quatre lectures de l’historique. Sur le vrai PTY, la dernière des seize variantes a encore perdu le suivi. L’essai couvre désormais ensemble les changements de largeur, les arrivées de sortie et les interactions du lecteur. Le [journal du chantier](../state/goals/g0016-gui-ux-redesign-v2/journal.md) conserve le résultat de la reprise.

Sur la session réelle, les seize variantes ont ensuite conservé les lignes attendues et les 186 caractères accentués. La fermeture du PTY a libéré ses trois réservations. La navigation au clavier a révélé un arrêt de tabulation sans nom puis un débordement de 31 pixels avec les deux volets ouverts. Les huit contrôles réalisés à 320 et 1 440 pixels couvrent maintenant le miroir et l’historique ouverts ensemble. Ils distinguent la largeur du document du défilement nécessaire à la lecture d’une ligne longue.

Une arrivée de sortie pendant une frappe Début ou Fin pouvait encore rétablir l’ancienne position de lecture. La reproduction dans Chromium a différé la fin d’une écriture sur la sortie réelle conservée et mesuré les deux ordres de frappe. Le test du composant vérifie les deux directions pendant l’écriture, en plus du redimensionnement de l’émulateur.

Une capture pleine page ramène momentanément la fenêtre en haut. Pour mesurer le défilement natif, amener d’abord le terminal au premier plan et capturer la fenêtre à sa position réelle. Avec un curseur de défilement visible, vérifier ensemble sa position physique, la ligne affichée et le texte du tampon. Un déplacement du curseur à la souris a ainsi révélé une discordance que les essais clavier, molette et toucher ne détectaient pas. [Mesure et correction dans le journal V2](../state/goals/g0016-gui-ux-redesign-v2/journal.md#5-décembre--lire-le-terminal-à-laide-de-la-barre-native).

Lors de la première prise de la barre native, le navigateur peut déplacer les pixels avant que xterm ait publié la nouvelle ligne. Sur le terminal V2 à 200 %, un rendu a rappelé la ligne zéro, qui était encore courante. L’application a alors attendu à tort une nouvelle convergence vers zéro et a annulé le geste suivant. Qualifier le premier déplacement sur un émulateur fraîchement monté et enregistrer les pixels et les lignes pendant la prise. Une restauration sans déplacement ne crée une attente que lorsqu’une transition d’écriture ou de dimensionnement la justifie. [Chronologie du geste](../state/goals/g0016-gui-ux-redesign-v2/journal.md#5-décembre--observer-le-premier-glissement-au-moment-de-la-prise).

## RETEX-022 — Relire une preuve produite dans le même parcours

Le premier test de reprise du CSV utilisait un UUID de rapport fictif. Le daemon avait pourtant enregistré pour cette même révision une référence commençant par `aer-data-`. Le point de lecture des évaluations de compétences a rejeté cette référence de données. Le contrôle de reprise prend maintenant comme entrée la sortie réelle de l’import et de la validation, puis ouvre une nouvelle session avant de préparer le run. Il vérifie ensemble le projet, la révision, le rapport, la version de l’automatisation et le mode. Le [journal V2](../state/goals/g0016-gui-ux-redesign-v2/journal.md#5-décembre--reprendre-les-données-csv-après-rechargement) conserve la différence entre le témoin unitaire et la lecture du daemon.

La relecture du client terminal a révélé un second écart. Après l’import d’une autre révision, le panneau pouvait associer le nouveau numéro au rapport précédent. Quatre essais ont reproduit une projection périmée après import, validation, changement de projet ou nouvelle lecture. Le [journal du chantier](../state/goals/g0016-gui-ux-redesign-v2/journal.md#5-décembre--changer-de-révision-et-de-projet-dans-la-tui) suit la correction du panneau et de l’inspecteur, y compris les réponses livrées en retard.

## RETEX-023 — Vérifier la structure d’un index de preuves avant de le remplacer

Un outil de nettoyage a réutilisé la variable du catalogue Chromium pour numéroter les lignes d’un log. Il a écrit un entier JSON valide à la place du catalogue. Le contrôle de publication vérifie désormais les sections obligatoires et leurs types, sérialise dans un fichier voisin puis relit son contenu avant le remplacement atomique. Lors d’une reprise, vérifier les index de campagne et leurs fichiers conservés avant de reprendre les retraits. Le [journal V2](../state/goals/g0016-gui-ux-redesign-v2/journal.md#5-décembre--reconstituer-lindex-des-preuves-chromium) consigne les vérifications et leur portée.

## RETEX-024 — Reprendre le contrôle du même terminal après échéance

Le terminal Beta continuait à tourner après expiration de son bail. Le rejet de la saisie ancienne était attendu. La demande explicite « Prendre le contrôle » par son titulaire a pourtant échoué au même contrôle du Store. Un autre terminal au bail neuf répondait normalement. Vérifier la réacquisition sur le processus qui a connu l’échéance, puis relire son identité, la nouvelle révision de contrôle, le journal et l’écho d’une saisie volontaire. Le [journal de qualification](../state/goals/g0016-gui-ux-redesign-v2/journal.md#5-décembre--bail-expiré-sur-le-pty-vivant) conserve les témoins initiaux et le résultat de la correction.

## RETEX-025 — Vérifier les assertions asynchrones du renderer

Le 13 décembre 2026, les tests de session puis de flux Web ont utilisé des
callbacks `waitFor` retournant implicitement une assertion de type `void`.
Vitest les accepte et ESLint les refuse. Écrire ces callbacks avec un bloc,
puis lancer ESLint sur les fichiers touchés avant la suite complète.
Le [journal du mandat 37](../../HANDOFF.md#mandat-37--reprise-sse-et-validations-du-renderer)
consigne la correction de trois callbacks, le contrôle sans avertissement
et les vingt cas du pont Web réussis.
