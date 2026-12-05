# Tests F011

**Statut : not_run.** Les fixtures de supervision sont de petits exécutables Rust, tandis que la matrice projets appelle aussi leurs outils externes réels. Aucun programme interne Python/JS n'est requis pour produire les tests.

| Mapping | Test et oracle |
|---|---|
| T-F011-001 → AC-F011-001 → EV-F011-001 | Deux acquisitions à barrière ; compteur spawn du host, leases et discovery_trace avec décision reuse/new. |
| T-F011-002 → AC-F011-002 → EV-F011-002 | Injecter réutilisation de PID/PGID avant contrôle puis entre dernière observation et signal, perte d’ancrage/host et handle indisponible ; aucun signal au témoin, refus journalisé. Qualifier handles individuels et contrôle de groupe séparément sur chaque OS. |
| T-F011-003 → AC-F011-003 → EV-F011-003 | SIGKILL daemon pendant sortie PTY, relance même lignée ; hashes/offsets et epoch ; ancien token rejeté, autre authority_generation refusée quel que soit son epoch. Secret de contrôle : deux secrets successifs diffèrent et ne dérivent pas du générateur d’identifiants ; le secret est tiré avant le permis à usage unique (allocation `allocated` au moment du tirage) ; une source d’aléa indisponible refuse certainement le lancement sans écriture d’effet (révision, permis et répertoire d’hôte intacts, action `observed_failure`) ; un refus certain n’est jamais suivi d’une exécution de la même action ; un échec après création de l’hôte reste une issue inconnue ; chaque garde du magasin n’admet un refus certain sans preuve OS que permis non consommé, et jamais pour un renouvellement. |
| T-F011-004 → AC-F011-004 → EV-F011-004 | Test long puis checkpoint, saturation hosts/PTy ; ledger séparé et capture réseau/broker prouvant absence d'appel modèle autonome. |
| T-F011-005 → AC-F011-005 → EV-F011-005 | Barrière après write PTY avant receipt ; fixture compteur d'effet, reprise et zéro répétition automatique. |
| T-F011-006 → AC-F011-006 → EV-F011-006 | Fixture enfant/grand-enfant/détaché ; arbre observé, signaux et rapport final sans kill arbitraire. |
| T-F011-007 → AC-F011-007 → EV-F011-007 | Concurrent bind entre discovery et lancement ; identité du détenteur inconnu conservée et échec readiness. |
| T-F011-008 → AC-F011-008 → EV-F011-008 | Flood stdout/PTY, tokens synthétiques et ANSI malveillant ; bornes, redaction, gap et absence d'effet backend issu du rendu. |
| T-F011-009 → AC-F011-009 → EV-F011-009 | Builds/tests représentatifs Python/TS/Java/Go/Rust/multi ; argv/cwd/env exacts, ToolUnavailable explicite si fixture absente. |
| T-F011-010 → AC-F011-010 → EV-F011-010 | Matrice fermeture GUI, stop mission, delete worktree, crash host, reboot ; état terminal et nombre de générations. |

Le test de PID réutilisé combine un modèle déterministe de l'adaptateur et, lorsqu'obtenable, une observation OS réelle ; il ne dépend pas d'une allocation aléatoire heureuse de PID. Les tests groupes/PTY s'exécutent dans un environnement isolé et ciblent seulement leurs fixtures.

La voie de lancement de T-F011-003 vérifie l’identité d’un processus réellement observé, y compris s’il sort après la capture, et la conservation de sa sortie PTY après le handshake. Dans les contrôles Store, chaque cas fournit un objet de preuve déjà publié dont le digest, le contexte et le dispatch courant correspondent. Un écart positif contrôlé entre capture et reçu, par exemple 25 ms, garde les deux instants. Une capture antérieure au dispatch ou postérieure au reçu doit échouer sur l’ordre temporel. `processes` et `terminal_sessions` restent vides et aucun événement de succès n’est écrit. Le test de reprise après arrêt du daemon reste distinct de ces contrôles de lancement. Vérifier aussi qu’un bootstrap, un manifeste de host, un en-tête de commande ou un accord de handshake amputé d’un champ du contrat courant (mode d'environnement, empreintes de lancement, état de contrôle natif), ou porté à une autre version que la version courante du protocole privé, est refusé avant tout manifeste, socket, effet ou enfant par `PROTOCOL_INCOMPATIBLE` sans recopier de contenu ni de secret, par le décodage et par le binaire réel, et que le refus au démarrage reste observable dans le répertoire privé du host dès la sortie du fils.

La lecture causale est testée après acquisition et après transfert sur le vrai daemon. Comparer la réponse typée à la preuve Store et au watermark du snapshot. Vérifier la lecture ordinaire du reçu, puis les refus sur autre acteur, référence étrangère, mauvais projet, ancien bail, forme invalide et ancienne preuve sans séquence native. Conserver le bail et le journal, et observer une réponse stable sur rejeu de lecture. La preuve de perte d’accusé de T-F011-005 exige encore l’écriture PTY réelle et le compteur d’effets.

Le contrôle de forme de T-F011-005 couvre les charges de 1 et 65 536 octets, les valeurs 0 et 255, le projet obligatoire et les six champs fermés. Vérifier le refus des dépassements, du payload vide, des valeurs hors octet et des champs d’autorité ajoutés. Le banc du daemon vérifie séparément le rapprochement de l’agrégat, de la génération, du bail, du fence et de la séquence avec l’état réobservé.

Pour le renouvellement de T-F011-001, utiliser le vrai host et le vrai daemon. Vérifier un bail encore détenu, demander son renouvellement, retenir la transaction d’observation après production du fait natif et vérifier l’ancienne échéance. Après le commit, vérifier la seule prolongation du bail et des identités inchangées, puis rejouer la commande et lire les journaux sans prolongation additionnelle. Contrôler aussi le compteur d’effets après drainage.

Pour la réacquisition après échéance de T-F011-001/003, fixer l’horloge Store à la frontière exacte de l’ancien bail détenu et vérifier une nouvelle intention avec bail distinct et fence supérieur dans la même époque. Avant l’ACK, conserver le bail courant, sa révision, l’échéance et les trois réservations. Refuser les autres acteur, boot, époque, processus, révision, horloge incertaine et intentions d’entrée ou de renouvellement en attente. Sur le vrai daemon et le vrai PTY vivant, laisser échoir le bail, acquérir via le payload enregistré inchangé, vérifier l’ACK publié et sa source exacte, puis la nouvelle capacité et la révision incrémentée. L’ancien tuple bail/fence doit être refusé sans entrée ; la nouvelle entrée doit produire exactement un effet. Rejouer l’acquisition et l’ACK sans seconde rotation. Au host, refuser une source non échue ou divergente, une entrée native ambiguë, une ancienne capacité et la combinaison avec le retrait qualifié ; le transfert ordinaire à la même époque reste refusé.

Pour la reprise de T-F011-001, perdre l’acquittement du marqueur de dispatch avant le handshake, puis tester séparément la coupure après le handshake natif et avant l’engagement de son observation. Redémarrer le daemon dans chaque cas. Vérifier zéro handshake dans le premier cas, un seul dans le second, ancienne échéance inchangée et renouvellement inconnu. Vérifier le refus d’entrée et d’un nouveau renouvellement tant que la preuve manque. Tenter un transfert avec une lignée, une source ou une époque incohérentes et observer zéro activation. Avec un transfert explicite valable, retenir puis engager l’observation de sa rotation native. Avant le commit, aucune disposition ni activation ; après le commit, nouveau fence et même host, ancien bail inchangé quant à son échéance et ancien renouvellement encore inconnu. Perdre aussi l’acquittement du transfert et réconcilier cette rotation sans en produire une seconde. Le scénario T-F011-005 de l’entrée ambiguë reste distinct et conserve son compteur d’effets.

Les EV contiennent OS/version, gestionnaire de service, identités avant/après, commande normalisée, logs redigés, reservations et résultat. Le test ne déclare pas une sandbox complète ; il démontre exactement quels descendants ont été observés et arrêtés. Toute impossibilité sur un OS reste un blocage de qualification identifié.

Pour un redimensionnement, observer la taille du vrai PTY depuis le processus enfant et lire le résultat causal sur le flux IPC. Vérifier le nouveau délai dans la même observation, le refus d’un fence divergent, puis une seconde taille. Rejouer la première commande et vérifier le même reçu ainsi que la seconde taille toujours effective.

À la coupure C2 après commit du reçu de redimensionnement et avant lancement de son exécuteur, vérifier zéro dispatch et l’échéance inchangée. Après redémarrage, le transfert qualifié doit rendre le même processus sous un fence supérieur. Un rejeu conserve le reçu sans produire d’effet. Tester aussi les deux ordres de course dans le Store. Le refus interdit un marqueur tardif même après la purge Q-12 de son payload. Avec un marqueur déjà commis, le refus certain est interdit et la barrière persiste en cas d’issue inconnue.

Sur le schéma courant créé à vide, engager un renouvellement préparé et une preuve de lancement synthétique. Fermer puis rouvrir la même base. Vérifier le reçu, le contexte immuable, les liens et les clés étrangères. Le refus d’un autre schéma relève de T-F002-005.

Pour la tranche Release de T-F011-010, acquérir un vrai PTY puis retirer son
contrôle avec les acteur, projet, génération, bail et fence exacts. Lire le
résultat causal et le reçu initial, rejouer la commande puis drainer le writer.
Exiger une seule observation et un seul dispatch. Les anciens canaux et une
nouvelle connexion avec l'ancien secret doivent recevoir un refus typé avant
effet, sans accepter EOF comme preuve d'absence d'effet. Les anciennes commandes
publiques d'entrée et de redimensionnement sont refusées, même avec la révision
de contrôle courante. Conserver processus, host, génération, PTY, échéance et les
trois réservations physiques. Une acquisition explicite distincte doit ensuite
obtenir un nouveau bail et un fence supérieur sur le même PTY, sans spawn.

Tester séparément mauvaise portée, acteur usurpé, génération et fence divergents,
puis un marqueur d'effet retenu à C4 et une issue inconnue après restart. Vérifier
zéro reçu Release et l'intégrité de l'action, du dispatch, du contexte, des preuves
et de la barrière initialement inconnus. Tester la perte de l'ACK natif de retrait
sans seconde rotation, son inspection exacte et les refus de preuve absente ou
divergente. Une libération logique de bail seule ne qualifie pas ce parcours.
Après acquisition sous Standard, engager une politique Strict puis demander
le retrait. Vérifier un refus avant reçu et l’intégrité du contrôle natif,
du bail, de la révision et des réservations.

À C2, perdre la réponse après le commit du reçu de retrait et avant dispatch.
Exiger au redémarrage un seul refus causal `not_dispatched` avec le contexte
original, zéro dispatch et l’intégrité du PTY et des ressources. Rejouer le
reçu et redémarrer une deuxième fois. Vérifier le refus d’un marqueur tardif
et l’absence de toute nouvelle rotation ou observation native.

Pour la disposition post-attestation de T-F011-010, vérifier les deux formes
fermées de `ReconcileProcess` avec les fixtures de
[l’attestation](../../examples/ipc-reconcile-terminal-release-attestation.json) et de
[la disposition](../../examples/ipc-reconcile-terminal-release-disposition.json).
La [fixture d’événement](../../examples/event-terminal-release-disposition.json)
lie la révision de contrôle suivante aux références de la commande.
Le cas produit utilise un état SQLite synthétique et les ports de preuve et
d’attestation existants. Les sentinelles natif et outil observent zéro appel.
Le test vérifie le commit et son rejeu, les refus après changement de
génération ou d’autorité, l’accès aux faits historiques et la conservation
des réservations physiques avant, après et lors d’un rollback injecté.

## Complément V2 du cycle complet des PTY

`t_f011_stop_three_sequential_ptys_releases_capacity_and_retains_logs` ouvre et arrête successivement trois PTY dans un pool borné. Chaque nouvelle acquisition doit réussir après l'observation complète et la restitution effective des capacités de la précédente. Le test confronte les trois types de réservations, la disparition OS de l'hôte exact et la lecture des logs conservés. Une libération de contrôle ou un simple reçu d'arrêt ne satisfait pas cet oracle.
