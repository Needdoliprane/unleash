# F006 — Tests prévus

| Test | AC | Jeu de tests | Preuve attendue |
|---|---|---|---|
| T-F006-001 | AC-F006-001 | Intention merge-only, ambiguïté de cible, contexte interdit. | EV-F006-001 : drafts et manifests, hypothèses conservées. |
| T-F006-002 | AC-F006-002 | Corpus JSON malformé, doublons, limites taille/profondeur. | EV-F006-002 : diagnostics et bornes de consommation. |
| T-F006-003 | AC-F006-003 | Références manquantes, IDs répétés, slots fixes/tardifs. | EV-F006-003 : table de symboles et erreurs attendues. |
| T-F006-004 | AC-F006-004 | Matrice types/portées, branches et frames de boucle. | EV-F006-004 : acceptations/refus sémantiques. |
| T-F006-005 | AC-F006-005 | Multiplication de bornes et valeurs frontières. | EV-F006-005 : calcul exact ou BoundOverflow. |
| T-F006-006 | AC-F006-006 | Injection eval, réseau, path escape, grants augmentés. | EV-F006-006 : aucune exécution et refus ciblés. |
| T-F006-007 | AC-F006-007 | Ordre de clés différent, même contenu, fixture merge-only. | EV-F006-007 : octets canoniques et diff explicite. |
| T-F006-008 | AC-F006-008 | Simulations succès/échec/inconnu et budget d'exploration. | EV-F006-008 : couverture déclarée, aucun effet réel. |
| T-F006-009 | AC-F006-009 | Courses publication/édition/validation et doublons. | EV-F006-009 : versions immuables, conflit, receipt réutilisé. |
| T-F006-010 | AC-F006-010 | Correction incrémentale avec ancien rapport conservé. | EV-F006-010 : filiation des drafts et diagnostics stables. |

Les tests de fuzzing doivent cibler le parseur borné, les références et les calculs de profondeur sans déclencher de ressource réseau. Les tests de propriétés comparent compilation répétée à catalogue figé. Une future campagne de qualité NL évaluera séparément fidélité d'intention et taux de clarification ; elle ne pourra déclarer l'intention toujours correctement comprise. Les contrôles JSON de ce dossier ne constituent que validation documentaire préalable.

Pour T-F006-008, confronter les traces simulées à la projection de rejeu SQLite sur 15, 25 et 30 actions. Inclure un choix devant deux branches d’échec, une boucle par lots, une garde finale et les deux ordres des termes de `all` et `any` avec une valeur inconnue. Vérifier les identifiants dans l’ordre, la fin du worker et l’absence de toute action dans les branches écartées.

Tester aussi une boucle `repeat` dont la condition reste fausse jusqu’à la dernière itération autorisée. La simulation indique `LOOP_EXHAUSTED` uniquement après exploration complète. Une garde inconnue, un corps partiel ou une limite d’exploration atteinte plus tôt laissent la simulation partielle.

Pour T-F006-003, lire `ListWorkflows` avec `visibility: "draft"` sur un magasin
sans brouillon. Vérifier la présence de coordonnées d'action exactes depuis le
catalogue Rust, indépendamment de `items` et de la pagination. Distinguer une
action qualifiée du replay local, une action reconnue seulement à publication et
le rendu indisponible avec sa raison. Refuser les champs inconnus, les versions
nulles ou hors borne wire et les qualifications inventées. Relire le catalogue
sans changement du watermark ni ajout d'état durable. L'interface n'invente
aucune référence contractuelle ni aucun schéma d'entrée/sortie.

Pour T-F006-002 et T-F006-010, valider un brouillon malformé et relire le rapport invalide avec watermark, puis corriger le brouillon. Vérifier que le rapport initial reste identique après correction et redémarrage et que le suivant porte la nouvelle révision. Dans un second projet également autorisé, vérifier que l’identité du brouillon et celle du rapport ne permettent pas de les lire. Un rapport invalide ne permet aucune publication.

Pour T-F006-010, dériver un brouillon de la version publiée exacte dans le projet qui peut la réutiliser. Comparer les octets initiaux, la taille et le digest à la version d’origine, puis enregistrer une révision dont le texte diffère. Relire le brouillon et ses deux valeurs de digest après redémarrage. Rejouer la lecture par petites tranches sur une source de plus de 1 Mio, avec un caractère UTF-8 coupé par la frontière d’un bloc. Assembler les octets, vérifier les offsets et le digest, puis relire l’ancienne référence exacte tant que la révision est retenue. Vérifier le bloc vide à la fin et le refus d’un offset supérieur.

La même preuve couvre le digest de version erroné, le droit de création manquant, le projet qui ne dispose pas de la source, la version dépréciée autorisée et le refus d’une nouvelle dérivation de version révoquée. Utiliser la référence dans un second projet autorisé et retirer le droit de lecture entre deux blocs. Vérifier que l’ancienne référence refusée ou purgée ne renvoie aucun octet d’une autre révision. Le cas manuel garde son contrat de réponse inline.

Pour T-F006-007, relever la référence de catalogue d’une première validation et la réutiliser pour la même révision. Comparer diagnostics, trace de troncature éventuelle, bornes, capacités et digest normalisé. Un catalogue inconnu ou hors portée est refusé sans sélection implicite. Vérifier que le budget d’activations est distinct de la borne statique et que la réponse reste lisible pour de nombreux diagnostics.

Pour T-F006-009, provoquer une édition entre la lecture du brouillon et l’engagement du rapport et vérifier le conflit de révision sans rapport ajouté. Envoyer la commande de [publication](../../examples/ipc-publish-workflow-version.json) après validation du brouillon. Vérifier le refus sans rapport, sans empreinte ou avec un rapport lié à une autre révision. Refaire l’essai avec un document dont l’identité ou la version diverge, puis avec un dernier numéro qui épuise la borne de `CreateRun`. Vérifier l’absence de version ajoutée après chaque refus.

À version précédente identique, deux commandes concurrentes produisent une seule nouvelle version et un conflit pour l’autre commande. Le rejeu de la commande gagnante rend le même reçu. Relire la version exacte, ses octets et son digest, puis l’utiliser pour un nouveau run. Le run déjà engagé doit conserver sa version. La cohérence des fixtures et le test de la transaction IPC ont des preuves distinctes.
