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
