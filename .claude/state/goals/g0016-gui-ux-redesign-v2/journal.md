# Journal de la refonte V2

## 5 décembre 2026 — cadrage et réconciliation

ROOT (`01a2446b-0414-7f63-b55c-448b6f73ec23`) possède la branche d’audit. Les observations initiales des quatre dépôts et les empreintes des captures figurent dans `artifacts/gates/integrity-entry.json` et `artifacts/before/inventory.json` du rendu. Louis a autorisé l’exception de taille pour le worktree et les deux copies désignées. Les builds d’un audit antérieur restent dans leur périmètre d’origine.

La branche est partie de `443ed697`. La fusion locale `2409a457` conserve le deuxième parent `75bb1e0e`. Le rendu conjugue la localité déclarée et le résultat de la sonde, en séparant les observations positives. Le dossier régénéré signale zéro erreur au premier passage. La validation JSON Schema complète reste à exécuter avec son module disponible.

## Affectations

Tous les responsables ci-dessous sont enfants de ROOT dans la même session de développement. ROOT intègre les fichiers de la seule copie SSD du renderer et de la seule copie du banc Rust. Les périmètres et chemins sources sont disjoints. Les preuves appartiennent au dossier de rendu V2.

| Sous-agent | Résultat requis |
| --- | --- |
| /root/chat_backend | Tour conversationnel réel, mise en file, politique, modèle, résultat et provenance durables |
| /root/chat_ui | Conversation, historique, qualification et commandes du compositeur |
| /root/cli_tui | Parité des opérations chat et workspace, projection locale des profils TUI |
| /root/workflow_graph, /root/run_projection | Graphe engagé unique, étapes et itérations observées |
| /root/workflow_editor | Édition sans JSON courant, parcours intention et CSV |
| /root/hierarchy, /root/agent_binding | Trois niveaux, délégation, inspecteur et événements associés |
| /root/dashboard, /root/workspaces, /root/workspace_backend | TopBar et destination exacte, KPI, adoption explicite d’un espace et vues d’exploration |
| /root/settings_reports | Actions de modèle, sécurité, budgets, rapports et missions |
| /root/bundle_terminal | Mesure xterm et chargement différé |
| /root/contracts | Contrats fermés, exemples et validation de schéma |
| /root/browser_runtime, /root/local_model | Serveur de test isolé, vrai daemon et vrai pair Ollama, parcours et matrice de captures |

Les tests unitaires F-02 révèlent le rendu TUI en erreur avant correction. Pour l’attestation de localité, ROOT a imposé l’identité réelle du fournisseur. Un double de protocole identifié incorrectement a été arrêté avant toute requête de génération. Le reçu de ses compteurs est dans `artifacts/gates/model-fixture-stop.json`. La qualification positive doit passer par le véritable Ollama.

## 5 décembre — premiers parcours et révision du banc

Le daemon a exécuté un inventaire et une sonde sur Ollama officiel local et sur le modèle `smollm2:135m`. Une première configuration de test pointait directement sur `/api/chat`. L’origine de base commune a permis de qualifier l’inventaire et la génération complète de 13 jetons sur le profil révisé. Le reçu `real-model-origin-generation-probe.json` concerne cette sonde. Le parcours du fil attend le dispatch et la relecture du message assistant.

Le fichier de mandat consulté à 04 h 19 UTC donnait une copie SSD et un target de compilation privés. Sa révision à 04 h 31 UTC prescrit le cache SSD commun et `/cargo-target/shared`. Louis a confirmé que la compilation du sous-agent dans `/cargo-target/shared` utilisait la cible voulue. ROOT a corrigé le signalement initial et les consignes transmises au banc. Les exécutions actuelles prennent le verrou `/tmp/unleash-cargo.lock`. Le rendu `artifacts/gates/bench-policy.json` conserve les deux configurations. Les binaires utilisés par le service de test doivent être relevés avant nettoyage de la première copie.

La fusion a préservé les 105 chemins propres à dev et les 125 propres au Round 1, vérifiés par blob. Le tableau de bord a conduit aux quatre destinations et conservé la vue au changement de projet. Le graphe réel a permis de démarrer, suspendre, reprendre et annuler une exécution. Le premier run CSV réparé atteint une action réussie puis une garde indéterminée. La relecture de cette garde et le raccord du résultat restent ouverts.

La revue visuelle à 320 pixels et texte doublé a révélé le chevauchement de la marque avec la palette, une taille fixe de 13,33 pixels dans les commandes de reprise et des instantanés homonymes. Le témoin mesure l’écart entre le dernier glyphe et la commande. Les cartes suivent désormais le corps de texte et l’identité d’un rapport est lisible jusque dans le menu.

### Responsables natifs de cette mission

| Périmètre | Conversation native Codex1 |
| --- | --- |
| `/root/agent_binding` | `01a2447b-826e-75c0-a832-e56165b77f36` |
| `/root/bench_validation` | `01a24493-75a7-7f62-bf95-34f50a712dfe` |
| `/root/browser_runtime` | `01a24474-08ff-7831-8657-e3a5bd8b386d` |
| `/root/bundle_terminal` | `01a24475-ab4f-7281-a446-7a6915b6684e` |
| `/root/chat_backend` | `01a24473-c9f4-7673-89e2-e3afe489dda1` |
| `/root/chat_transport` | `01a24486-23fe-71f1-bb57-89b36e7fb595` |
| `/root/chat_ui` | `01a24474-d327-7182-8f5d-3357900667ef` |
| `/root/cli_tui` | `01a24478-23cf-7af3-80ee-e066012bf888` |
| `/root/contracts` | `01a2447a-5782-7c80-8b21-88c88e3c24e7` |
| `/root/dashboard` | `01a24475-8252-7cd0-9d61-28c07357e405` |
| `/root/hierarchy` | `01a24475-58c1-7760-bf88-b1506cdf4e18` |
| `/root/integration_review` | `01a2449a-058e-7f92-93c2-8b77c5796fac` |
| `/root/local_model` | `01a2447d-deef-7130-992f-6ce2a87371fb` |
| `/root/profile_default` | `01a24483-b1f3-7180-8741-b4630be94ba7` |
| `/root/pty_lifecycle` | `01a24489-3ea2-7e13-a13b-61f8f0e36376` |
| `/root/run_projection` | `01a24478-550e-7d63-b315-cc150a1c8f90` |
| `/root/settings_reports` | `01a24477-1ee8-7303-a9c2-ea7a34d7429e` |
| `/root/visual_review` | `01a24493-e48a-74f3-8538-3805ae0bc24d` |
| `/root/workflow_editor` | `01a24475-3322-7511-be2f-710730054ee2` |
| `/root/workflow_graph` | `01a24475-00c2-7fa2-8e51-9990fb17d9b9` |
| `/root/workspace_backend` | `01a24478-89aa-71b3-b83a-b04947291035` |
| `/root/workspaces` | `01a24475-cfff-72a1-ba06-cc646cf148b8` |

### 5 décembre — Qualification du daemon et des écrans composés

Le banc utilise les caches partagés prescrits. Après l’arrêt du daemon initial et des deux processus de test qui tenaient encore son binaire, ROOT a vérifié l’absence de consommateur et supprimé son target initial de 11 019 993 088 octets alloués. La première copie SSD a été retirée après comparaison de 318 sources et contrôle des fichiers ouverts. Les deux caches communs sont présents.

Le premier échange avec le vrai Ollama a produit un message assistant non vide dans le ledger. Le client a relu la localité observée. Le test a ensuite conservé une issue inconnue après interruption et redémarrage, puis révélé une libération injustifiée du serveur lorsqu’un deuxième profil désignait le même pair. La correction est suivie avec la qualification du tour complet. Les six cas de budget et d’admission, les cinq cas du Store conversationnel et les trois contrats de types suivis de leur synchronisation sont passés.

Sur le runtime court, le parcours Chromium a créé les trois niveaux d’agents, filtré la frise, retrouvé un agent depuis son événement et exécuté la suspension, la reprise et la révocation. Le cadrage du run de 200 étapes est vérifié par géométrie et clic aux seize variantes après le défaut décrit dans RETEX-020. Un petit graphe reste visible en entier. Le choix du projet et de l’espace conserve la vue ouverte. La liste de choix reste ouverte lors d’un défilement à 320 pixels et texte doublé.

Les contrôles intermédiaires du renderer rapportent 320 tests réussis, avec formatage, lint et typage réussis. Les preuves correspondantes se trouvent dans le [dossier du mandat](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05). La vérification finale porte sur l’arbre de remise, ses binaires et son rendu.

Le test Rust sur le vrai pair local a ensuite franchi toutes les assertions de la réponse, de l’interruption, de la relecture et du blocage d’un second profil désignant le même serveur. Le rapprochement CSV exécuté depuis Chromium a scellé sa révision de données et un rapport dont `report_complete` vaut vrai et `all_matched` faux. Les quatre réponses publiques successives de `GetRun` ont été soumises au schéma fermé. En application de RETEX-001, le nom `demo.data.observe` de la projection a été confronté aux réponses du daemon avant de figer le test du cas lecture seule.

### 5 décembre — Preuves de composition et épreuve de reprise

Le test Rust a exécuté un tour avec la même origine HTTP locale que le profil créé dans l’interface. Il a reçu et persisté la réponse d’Ollama, puis conservé l’incertitude d’un autre tour après son interruption et le redémarrage. L’inventaire et le chat utilisent les mêmes règles publiques de construction des URL du fournisseur. Dans Chromium, le résultat de la sonde passe désormais de l’état en cours au résultat terminal. Le test du chat avec la version corrigée du daemon se poursuit.

La suite anticipée du workspace a exécuté les cinq contrôles des observations de démonstration et les quatre contrôles CSV, dont la reprise avec un nouveau bail. Les quatorze cas de hiérarchie sont passés, y compris les refus d’une portée étrangère ou périmée. Les tests de cycle PTY ont libéré les réservations après trois sessions successives puis après extinction du processus suivie d’une coupure avant commit. Le contrôle visuel du défilement lors du changement de taille de police reste distinct. Le premier rendu de xterm a été isolé sur douze changements d’échelle dans Chromium.

L’interface a reconstruit l’index du projet réel de test et retrouvé le même espace par la recherche publique après rechargement. Les 333 tests intermédiaires du renderer, le typage, le lint et le formatage passent. Les 92 captures de présélection à 390 et 768 pixels et texte doublé ont livré les mesures de clavier, de contraste et de largeur. La revue des images a conduit à mesurer la hauteur des rangs d’activité, à replier la hiérarchie à la taille du texte et à préserver des mots entiers dans les étapes de validation.

Le redémarrage du daemon de diagnostic a révélé une course entre une demande d’interruption et la réconciliation d’un worker déjà sorti. Le daemon a publié son état de drainage et conservé son autorité. La correction doit rattacher l’observation à la bonne tentative et au bon bail. Les délais propres à la file et aux phases du tour modèle sont également en qualification. Les rapports du mandat conservent les témoins rouges et les résultats effectivement lus.

### 5 décembre — Réponse dans Chromium et délais du profil

Le daemon a redémarré sur le même ledger du banc. Son autorité et le flux d’événements sont restés identiques, son époque est passée de 2 à 3. La préférence définie dans Paramètres avant l’arrêt a conservé le profil 221, version 1, et son digest. Chromium a reçu du vrai modèle `smollm2:135m` une réponse de 341 jetons puis retrouvé après rechargement les deux messages, leurs identifiants, les 43 jetons d’entrée, la localité observée et la durée de 2 927 ms. La copie a fonctionné et la conversion en workflow a ouvert une intention préremplie. La revue des images a découvert que l’étiquette de l’auteur humain changeait lors du rechargement.

La suite Rust anticipée du workspace a compté 2 091 réussites, deux échecs et 90 ignorés. Les deux tests rouges attendaient la projection historique d’un agent et le schéma SQLite 33. Leur mise à jour conserve des égalités complètes et couvre les 25 colonnes et les dix clés étrangères des tours de conversation dans le schéma 34. Le rejeu ciblé a réussi ses trois tests de catalogue et ses deux tests de projection.

Quatre contrôles de file ont réussi après l’introduction du délai durable retenu dans le profil. Le test rouge expirait à 1 000 ms sans conclure le tour en attente. Quatre des cinq essais du transport ont reproduit une échéance manquée. Leurs cinq rejeux ont réussi après application des plafonds propres au démarrage et à la génération. Le serveur ne fournit pas d’événement fiable de fin de chargement, ce qui conduit à appliquer les deux plafonds de démarrage jusqu’au premier contenu. Le passage final reprendra le vrai pair et les contrôles du workspace sur le commit remis.

### 5 décembre — Identité des auteurs, terminaison des workers et parcours clavier

Chromium a retrouvé l’auteur du message après rechargement grâce à l’identifiant du compte OS renvoyé par le daemon. La CLI puis la TUI ont obtenu deux réponses distinctes du modèle local sur le même fil. Le second échange reprend le premier dans son contexte. Le test du premier essai tronqué conserve sa raison terminale et vérifie son libellé dans la TUI. Le modèle de 135 millions de paramètres répond hors sujet dans ces deux essais. Le témoin porte sur la génération, la persistance et la provenance.

Le run public de 200 étapes est passé de la préparation au démarrage, à la pause, à la reprise puis à l’annulation. Le daemon rapportait alors une étape en cours dans un run annulé. La correction `18b1bff2` termine les enfants après le point de contrôle en préservant les observations déjà acquises. Dix tests du Store ont passé sur cette composition. Le graphe conserve un accès au clavier à ses 202 liaisons et présente leurs légendes sur un fond opaque au grossissement lisible. Les seize variantes de largeur, de thème et d’échelle ont été mesurées.

Le daemon du banc de diagnostic a permis de retrouver une seconde erreur de reprise. Après un premier démarrage attesté, une preuve créée à l’époque suivante désignait le worker comme n’ayant jamais démarré. L’historique d’origine est conservé. La correction `a5b14a0c` vérifie la chaîne d’admission, de préparation et de démarrage, puis l’identité réellement observée du processus. Le banc a passé le cas de changement d’UID et les onze cas de reprise, dont un worker encore vivant, un autre effectivement sorti, une admission sans préparation et un historique divergent. Les douze tests ont réussi. L’arrêt naturel et la libération de la capacité se lisent séparément dans les événements publics.

Le terminal a passé les seize variantes sur une vraie session, accentuation comprise. Les deux volets ouverts restaient trop larges de 31 pixels sur le petit écran. Après `fe008fe8`, les huit combinaisons essayées à 320 et 1 440 pixels maintiennent la largeur du document et permettent de lire au clavier les sorties longues. Les mesures de contraste des métadonnées du chat donnent 5,518:1 et 9,567:1 en clair et en sombre. Le dernier passage intermédiaire du renderer compte 344 tests réussis.

La recette versionnée prend en compte l’échelle de texte observée, la navigation dans les volets du terminal, les raisons d’un tour tronqué et l’état du worker avant d’annuler le run. Les rapports du mandat rapprochent le commit de remise de l’empreinte des fichiers et des binaires réellement exécutés. Le cache Rust utilisé par tous ces contrôles est `/cargo-target/shared`, selon la consigne de Louis.

### 5 décembre — Rejouer les parcours sur un projet déjà utilisé

La sélection du rapport unique et de rapports homonymes a été corrigée dans la recette Chromium. Le rattachement de `15181941` est `REQ-OBS-009` (rapport dérivé des faits et des versions) et `REQ-UI-001` (navigation par projet). Le libellé `REQ-REPORT-001` du sujet Git de ce commit est erroné. Les contrôles portent sur l’instantané immuable et sur le rapport réellement affiché. La campagne utilise les références durables de la mission, de la révision CSV et des agents quand plusieurs créations sont déjà présentes.

### 5 décembre — Reprendre les données CSV après rechargement

La première révision enregistrée et validée est toujours lisible après fermeture de Chromium. L’ancienne interface liait la préparation à son texte CSV en mémoire. Après sélection de la mission par son identifiant, la CLI a préparé un run avec les mêmes révision, version et portée. Chromium l’a démarré puis relu. Son rapport complet contient les écarts réels et zéro mutation. Cette opération prouve la persistance des données et la possibilité d’exécuter le plan. La préparation dans une nouvelle session GUI restait à raccorder.

La première correction du renderer a passé 14 nouveaux tests de composant. Leur double renvoyait un rapport d’évaluation par UUID. Sur le même daemon, la lecture publique de la vraie référence `aer-data-…` par `GetEvaluationReport` a été refusée avec `InvalidArgument`. Le reçu de ces deux lectures figure dans le dossier de qualification sous `artifacts/after/csv-report-native-red-71e33844/receipt.json`. La reprise associe désormais le lecteur de révision au type de rapport effectivement produit par la validation CSV. ROOT vérifie le contrat natif et la préparation dans le navigateur sur le même jeu de données.

Pour le terminal, le parcours physique s’est arrêté au cinquième redimensionnement. Le contrôle sur la session conservée a isolé l’arrivée d’une fin d’écriture après la frappe Début ou Fin. Les essais suivants vérifient l’ancre logique choisie par le lecteur pendant l’écriture puis l’arrêt réel du PTY depuis le navigateur.

### 5 décembre — Changer de révision et de projet dans la TUI

Les sources de l’objet candidat `901edce8` correspondaient aux 2 070 fichiers distribués dans le banc. Le formatage, les types, le lint et la compilation du renderer ont réussi, avec 383 tests sur 48 fichiers, zéro avertissement de taille et un plus gros fragment JavaScript de 411 865 octets. Les cinq exécutables ont été figés pour diagnostic. La relecture indépendante a ensuite repéré qu’après l’import d’une révision B la TUI pouvait afficher le rapport de A sous l’identifiant de B. Le lecteur public du daemon, vérifié dans la portée du projet, continuait de produire le bon rapport. Le banc a conservé le daemon précédent pendant la correction du cache de la TUI et du traitement des réponses en vol. Les parcours métier de l’objet `901edce8` sont restés non exécutés.

Les quatre premiers témoins de la TUI ont reproduit la confusion du rapport après réception d’un import, d’une validation, d’un changement de projet et d’une prochaine lecture. Deux témoins supplémentaires ont isolé un chargement sans fin et une réponse à l’identité divergente. Le client associe désormais la réponse à la demande précise et écarte les lectures périmées avant leur affichage. Les sept contrôles ciblés passent, puis les 126 tests du paquet TUI ont réussi sans échec, cas ignoré ou filtre. Le parcours PTY de changement entre deux projets conserve les identités lues par la CLI et les écrans du volet CSV.

### 5 décembre — Lire le terminal à l’aide de la barre native

À 200 % de texte, la première mesure du DOM hors écran divergeait de la ligne affichée après la touche Début. Une fois le terminal placé au premier plan avant la frappe, le texte et la position physique du défilement correspondaient pendant 120 images. Avec la barre native rendue visible dans Chromium, faire glisser le curseur a en revanche porté sa position à 212 pixels tout en laissant le texte à la première ligne. Le lecteur a reproduit ce geste sur une session conservée avec la version de renderer `901edce8` et le daemon précédent. Le témoin utilise une largeur de barre de 14 pixels définie pour la mesure. Les captures de géométrie enregistrent désormais le terminal au premier plan, à la position du lecteur.

Deux tests rouges ont isolé la notification de la barre native et l’arrondi du décalage entre pixels et lignes. Les 36 tests du composant passent avec la correction. Dans Chromium, le curseur natif a déplacé le texte jusqu’à la ligne 48, puis à la ligne 9. Un changement de largeur a conservé le texte « Ligne 002 ASCII », puis la touche Fin a ramené les deux positions en fin de tampon. Le parcours de lecture a passé les seize géométries, les quatre ancres, la molette, le toucher et les frappes pendant une écriture en cours. Faire défiler la page hors du terminal puis revenir a conservé la ligne 92. L’ancienne capture de toute la page modifiait elle-même le défilement pendant sa mesure. Les preuves intermédiaires identifient le renderer corrigé et le daemon utilisé pour lire la session conservée.

### 5 décembre — Reconstituer l’index des preuves Chromium

À 09 h 06 UTC, le tri d’un journal a remplacé l’index global des preuves par un entier. Les retraits ont été suspendus. La vérification indépendante des douze index de campagne a retrouvé 737 PNG, soit 134 279 411 octets, et confirmé leurs empreintes, leurs dimensions et vingt correspondances entre les jeux de captures. Le reçu `artifacts/gates/chromium-catalog-recovery-crosscheck.json` identifie les données vérifiées. L’historique des retraits est reconstitué à partir des reçus et des échanges conservés. Une heure ou une validation ancienne impossible à établir reste signalée dans le reçu de remise.

### 5 décembre — Lire les effets produits par le candidat 4c9df5ed

L’objet `4c9df5ed3badbcb436237cf80578326db9402cce` a été compilé depuis 2 072 fichiers vérifiés dans le banc. Le renderer a passé ses 386 tests sur 48 fichiers. Le daemon a repris le même registre à l’époque 6. Le nouveau PTY a traité une entrée, émis une sortie spontanée et conservé le focus. Les 16 configurations ont permis de mesurer 2 112 glyphes, dont 172 accentués. La touche Entrée sur le bouton d’arrêt a terminé ce processus. L’écran à 320 pixels en sombre et texte doublé est conservé dans la remise.

Une question envoyée au profil local a créé un seul tour réussi avec 49 jetons en entrée et 16 en sortie, en 1,037 seconde. Le petit modèle a donné une réponse factuellement erronée à la question sur la capitale de la France. La première assertion attendait que la requête transmette explicitement la limite de 512 jetons. Le daemon avait bien enregistré cette limite par défaut. La relecture de la conversation et des métadonnées après rechargement a porté sur le message effectivement produit.

La fenêtre de lecture du CSV et du terminal a conservé le compteur de 230 reçus durables. Un premier essai du glissement a classé deux lectures d’événements parmi les commandes interdites. Un autre essai a montré qu’il fallait observer la prise du curseur pendant le geste. Le pilote de saisie TUI attendait un délai fixe avant de lire le formulaire. L’écran révélait que le champ Mission était encore en édition. Les traces originales, les corrections du harnais et leurs contrôles de reprise sont attribués à leurs versions respectives dans les [rapports et reçus de la campagne](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/00-SYNTHESE-REFONTE-V2.md).

### 5 décembre — Observer le premier glissement au moment de la prise

Le témoin rapide sur la première session de lecture de `4c9df5ed` montre le décalage entre les pixels de la barre et la ligne courante. Au premier mouvement, la position passe à 184 pixels alors que le tampon est encore à la ligne zéro. Le rendu lui demande la ligne zéro, déjà courante. Quand le tampon a ensuite atteint la ligne 8 à 377 pixels, puis la ligne 12 à 564 pixels, l’application l’a ramené à zéro. L’instance et le nœud DOM étaient identiques. Aucune écriture ni réinitialisation de l’émulateur n’est intervenue pendant le geste.

Le test du composant a reproduit la perte de la ligne 8, puis a réussi avec les 36 cas voisins. La correction distingue l’attente provoquée par une véritable transition d’écriture ou de redimensionnement de celle qui aurait été fabriquée par un simple rendu sans déplacement. Le reçu de remise documente les prises physiques sur un terminal fraîchement affiché, le retour arrière, le redimensionnement et le suivi de la sortie.

### 5 décembre — Examiner l’activité récente sur un projet de neuf agents

Sur le commit `c3c47c16427e`, les 368 captures couvrent les 23 états et les seize configurations prévues. Le compteur de commandes du daemon est resté à 254 pendant ces lectures. Le terminal actif a traité la saisie et la sortie spontanée. Les 2 113 glyphes mesurés, dont 174 accentués, ne présentent aucun rognage ou chevauchement. Le processus et son hôte ont disparu après l’arrêt au clavier. L’événement de séquence 933 libère les trois réservations de la session.

À 320 pixels en sombre avec le texte doublé, la capture de l’accueil mesurait 10 104 pixels de haut. Les neuf cartes d’agents se trouvaient devant la frise « Activité récente ». Le test de régression a échoué sur l’absence de résumé repliable. Le correctif relève de `dashboard`, la recette comparative de `hierarchy` et la vérification indépendante de `integration_review`. Le parcours compare le même projet et ses agents, la hauteur de page, la position de la frise et le retour du focus au clavier. La vue Agents conserve son organisation détaillée. Les [preuves et résultats de l’accueil](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/01-AUDIT-VUE-PAR-VUE-V2.md) identifient les versions utilisées.

### 5 décembre — Qualification du candidat 03934150

Un premier run de 48 actions a exercé la pause, la reprise et l’annulation depuis le navigateur pendant l’activité du worker. La relecture a confirmé la fin du run, de l’étape et du worker. Ses 33 succès antérieurs à l’annulation étaient conservés. Une autre exécution de ce scénario, sur l’objet `71e33844`, a conservé les 22 actions qui avaient réussi au moment de la demande d’annulation. Une lecture du reçu de commande et une lecture de l’état courant répondent à deux questions différentes. Le bandeau du renderer distingue une demande acceptée et une demande traitée. Ses détails techniques exposent le reçu qui lui correspond.

Le premier candidat de remise a passé le formatage, le typage, le lint et la compilation du renderer. Sur 356 tests, une assertion de la qualification historique recherchait encore le nom technique de la commande de pause. Le test vérifie maintenant le retour français visible et le reçu technique correspondant. Les 356 tests du renderer ont ensuite réussi dans les 47 fichiers.

L’observation du worker 223 sur le banc a produit un unique événement de démarrage, à la séquence 501. À la séquence 560, le daemon connaissait sa sortie et gardait son bail. Après redémarrage, la preuve publique a relié la même identité de processus à la séquence 501. À la séquence 564, le point de contrôle a permis de libérer la réservation et le bail. L’ancienne observation divergente du banc de diagnostic a été conservée.

La relecture d’une révision CSV scellée et de son rapport passe par une seule lecture du daemon. Le dossier, le protocole et les clients identifient le même rapport, la même version et le même mode. Le témoin IPC exerce les modes replay et supervisé sur les sorties du véritable validateur. Le formulaire de la TUI accepte cette source et les détails de la GUI donnent la référence sélectionnable au clavier. Le terminal conserve l’intention du lecteur si une nouvelle sortie arrive pendant une frappe, un geste tactile ou un défilement. Les scénarios de reprise et les écrans du banc sont décrits dans les documents de remise.

Le client terminal rattache chaque lecture de révision CSV à son projet, à son identifiant et à la demande en cours. Les contrôles de reprise examinent le volet de données et la fenêtre de détail, y compris après un changement de projet ou une déconnexion. Les lectures qui concernent les brouillons de workflow gardent leur propre état.

Les pilotes de qualification ont été ajustés après les premiers gestes sur le candidat `4c9df5ed`. Le formulaire terminal attend la valeur effectivement lisible et la sortie du mode édition. Le parcours de données attend le catalogue publié, puis choisit la version par son identité. Le Chat reconnaît la limite implicite du protocole et réserve le temps entre envoi et interruption à l’observation du tour courant. Les captures, enveloppes réelles et objets Git précisent la version de chaque composant.

Sur trois montages Chromium neufs du composant corrigé, la première prise du curseur a déplacé l’historique de la ligne 0 à la ligne 48. Le retour a atteint la ligne 9, le changement de largeur a conservé le texte lu et la touche Fin a rejoint le bas à 50/50. Le témoin instrumenté sur 120 images n’a observé aucun rappel de l’ancienne ligne pendant les trois gestes rapides. Le premier glissement n’échouait pas à chaque montage de l’ancienne version. Les deux tests qui échouaient avant correction couvrent le glissement et la touche Fin sans nouvelle écriture. Les 38 tests du composant ont réussi. Les reçus distinguent ces essais préparatoires du terminal et du cycle de vie essayés sur le commit retenu.

Sur `c3c47c16`, la session active du terminal a couvert 2 113 glyphes dont 174 accentués dans les 16 configurations. La libération des trois réservations est enregistrée à la séquence 933. Le premier glissement dans l’historique puis la touche Fin ont également réussi sur ce commit. Les quatre séries Chromium ont exercé 368 états, avec un compteur de commandes durable stable à 254. La revue de l’accueil à 320 pixels et texte doublé a toutefois montré que neuf cartes d’agents repoussaient l’activité récente. L’accueil propose désormais un résumé de l’équipe qui se déplie au clavier. Le parcours de remise mesure la position de la frise et vérifie que l’espace Agents conserve son graphe.

### 5 décembre — Reprise de la qualification mobile

La branche V2 a repris sur `60fc7c67`. Le candidat `03934150` et le correctif Missions partagent le parent `9847196d`. Les preuves historiques restent consultables à leur SHA. Les derniers écarts concernent l’accès aux dépendances de mission, la lecture des runs et le libellé de réparation d’un rapport à 320 pixels avec texte doublé.

La session Codex1 `01a245d7-5399-7082-9fec-37171756d536` coordonne les corrections `workflow` et `rapport_ui`, la qualification `browser`, `renderer`, `rust` et les vérifications indépendantes `review` et `integrity`. Le banc réutilise le runtime 2, le profil local et le cache Cargo commun. Les rapports du dossier demandé par Louis relient chaque constat à sa version. Le reçu d’intégrité consigne la fermeture du banc et l’état de la branche proposée à Antigravity.

### 5 décembre — Parcours de la composition proposée à la revue

Sur la compilation du renderer identifiée par l’empreinte de sources `9ad3dc146d44`, les 89 cas Vitest ciblés réussissent. Les sept essais Chromium sur le daemon du banc couvrent les dépendances de mission, la lecture d’un run, le volet de réparation et les deux sélecteurs de contexte. Les recettes ont distingué le défilement interne au graphe du débordement de page, et mesuré la place du texte lorsque les choix de la barre supérieure s’empilent.

À 320 pixels en sombre avec le texte doublé, la frise des missions remonte de 6 180 à 1 346 pixels. Le libellé de réparation conserve la police de 32 pixels et son mot long tient en entier. La barre supérieure donne 270 pixels au nom choisi, ce qui permet de lire la racine ou l’espace Git sélectionné. Les sélecteurs s’empilent également à 390 pixels au texte normal. Le cycle de focus du détail de run a été essayé avec une réponse IPC retardée et avec un refus.

La version de remise est figée pour les contrôles sur son commit exact. Antigravity dispose des [résultats de qualification](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/03-FINDINGS-ET-TESTS.md) et du [reçu de sortie](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/integrity.json). Les observations des versions antérieures gardent leur provenance.

Sur `2aed2626`, le contrôle global de formatage a repéré le sélecteur de test Rapports modifié après le premier passage de Prettier. La sortie de Prettier sur cette seule assertion donne la postimage `4cf47c7d4440caadc7ea73bb70f28d39b0e9434773f23bd6ebc322448ecd9748`. Le contrôle global de la composition corrigée est vert. Le banc épingle aussi les sources des tests avant d’attribuer les contrôles finaux au nouveau SHA. Le [reçu du candidat précédent](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/gates/candidate-renderer-2aed2626d393-format.json) conserve son échec.

### 5 décembre — Lire les cartes ouvertes et le titre complet du run

La qualification de `8ee17cda` compte 402 tests du renderer et 368 captures sur le daemon local. L’ouverture des cartes de stratégie a révélé « 1 exécutions chargées ». L’historique des runs affichait une puce et un triangle sur une ligne séparée du titre. Ces constats ont été reproduits sur le même état du daemon.

Le correctif `3af0ec39` accorde le libellé et attend le résultat de la lecture avant d’afficher un nombre. Le correctif `ac6ae35c` place un seul chevron sur la première ligne et préserve le nom complet et la navigation native. Les tests ciblés couvrent respectivement 36 et 73 cas. Les deux parcours Chromium ont échoué sur `8ee17cda` et réussi sur la compilation des correctifs `37cb038fd50c`. Le [registre des constats](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/03-FINDINGS-ET-TESTS.md) conserve les témoins et les contrôles du commit de remise.


### 5 décembre — Revue de parité et parcours longs sur eb9247d1

La branche a passé 404 tests du renderer, 2 121 tests Rust et 54 fixtures isolées. Les 368 vues Chromium de cette version restent documentées. Deux ouvertures clavier d’un profil Ollama ont montré que la TUI affichait encore les codes de sonde. Quatre tests de présentation et un test de délai ont reproduit le défaut avant correction. Les nouveaux cas exigent l’explication lisible et l’inventaire de la sonde correspondante. Le journal du banc distingue les sondes refusées des observations du modèle.

Les agents Chat traitent la lecture paginée, les bornes du tour et le profil personnel épinglé. Les propriétaires du graphe traitent insertion, références de données et politique du rôle. L’inspecteur du run doit distinguer décision, approbation et durée réellement mesurée. La qualification Chromium suit un même workflow depuis sa définition jusqu’au cycle de son run, avec vérification auprès des autres clients. La prochaine remise dépend du résultat de ces parcours et des contrôles sur leur tête commune.


### 5 décembre — Sonde, fil paginé, édition et liens réels

La TUI et la GUI disposent d’un motif lisible pour la sonde de profil. Les tests de localité et de délai ont exercé deux refus du daemon sans connexion au fournisseur. Les corrections sont `75e6dc8f` et `2917ae26`. Le sélecteur du Chat relit la bonne portée et la version historique, associe l’inventaire à la sonde exacte et laisse le nom du modèle revenir à la ligne sur mobile (`c36cb0c9`).

Le fil de qualification contient 43 messages envoyés au vrai daemon. Sur le renderer de travail `466858672315`, Chromium ouvre le dernier message, remonte au premier et relit le dernier après rechargement. La CLI pagine avec le curseur rendu par le daemon (`819d31f0`). Le Chat restaure les références du message choisi lors d’un nouvel essai (`8aa74ca9`). Le prochain échange avec le vrai moteur local utilise ce même fil.

Le premier brouillon créé et édité dans Chromium reproduisait l’absence d’arête de données. Le graphe affiche maintenant le lien de données et distingue l’issue du run de celle de l’étape (`9506981d`, `314c4f87`, `58cfa8a3`). L’éditeur conserve les chemins de contrôle lorsqu’une étape est insérée dans une branche et propose les opérations et versions du catalogue (`b8fa0fe1`). Les tests ciblés de cette composition ont exercé 22 cas d’édition.

Les mandats `action_catalog` et `reassign` utilisent Sol Ultra pour les deux changements portant sur le registre versionné et sur l’autorité du rôle dans la transaction de réaffectation. Les sessions `rust` et `renderer` pilotent leurs bancs respectifs. Les sessions `browser`, `graph_e2e`, `chat_pages` et `rapport_ui` exercent les parcours. `review`, `visual` et `integrity` contrôlent les résultats indépendamment. Les [reçus du banc](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/gates) identifient le code ou la composition et conservent les essais rouges.

### 5 décembre — Cycle réel sur la définition publiée et réaffectation

Sur le pilote `8b87e59f4096`, le workflow saisi par intention puis modifié sur le canevas a produit la version `00000111-691b-4558-8000-00000000000c`. Le troisième run de cette version, `cf3bb02a-3c48-4926-9d50-75ac2619ddec`, a été démarré, mis en pause, repris et annulé depuis le graphe unique. La CLI a relu les événements dans cet ordre, la TUI a confirmé l’annulation et les trois clients ont retrouvé la même durée de 2 ms pour l’action corrélée. Les deux premiers runs avaient réussi avant l’annulation. Le daemon a refusé la commande envoyée au premier run déjà terminé. Sur une autre définition avec une garde finale fausse, le run `97a4e099-20e6-408f-8a3e-d4cef2efd9cd` a échoué avec `DONE_NOT_MET` après la réussite de son étape en 19 ms.

La réaffectation entre deux projets a conservé l’identité du rôle et la politique, incrémenté l’époque de 1 à 2 et affiché le terminal de la nouvelle mission. Dans la fixture séparée qui démarre le worker, le lien Agents a ouvert le run issu de l’invocation observée. Le premier catalogue du banc utilisait des identifiants de provenance incompatibles avec la projection de rôle. Les reçus distinguent le lien vérifié et la correction de cette fixture.

Les 448 tests du renderer ont réussi sur le pilote. Les 18 témoins Rust ciblant Chat, Studio, terminaux et sondes ont ensuite réussi sur les postimages du lot TUI `99f86950`, avec formatage et Clippy strict. La correction des six boutons GUI de pause, reprise et annulation relève de **REQ-UI-006** et **REQ-UI-010**. La référence `REQ-F006-001` du sujet du commit `69d13348` est une erreur de libellé. Le contrôle a donné six échecs avant correction puis 49 tests réussis, avec typage et lint.

Les reçus Chromium et PTY du [parcours continu](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/after/workflow-continuous-8b87e59f4096-same-version-passive-graph/workflow-chain.json), de la [garde finale](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/after/run-terminal-outcome-8b87e59f4096/run-terminal-outcome.json) et du [registre de qualification](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/03-FINDINGS-ET-TESTS.md) identifient les ressources et les versions examinées.

### 5 décembre — Lisibilité et état observé des parcours

Le filtre de hiérarchie accorde le décompte au singulier (`ad051c0d`). L’inspecteur du graphe sur le run annulé dispose d’une colonne entière pour ses valeurs après `f38a94c0`. Sur les deux captures à 320 pixels et texte doublé et à 768 pixels et texte normal, « Traitements » et `input_payload` tiennent sur une ligne. La sélection des terminaux de même nom utilise le préfixe distinctif de leur identifiant stable depuis `33a543bf`. Le pilote affichait deux options « alpha » pour deux journaux différents.

Le terminal texte de la TUI a reproduit la perte d’accès à la dernière des 130 actions d’un run. `b872dd54` ouvre le défilement du détail et conserve l’en-tête du run. Les trois tests ciblés, le formatage et Clippy strict ont réussi sur les octets de ce changement. La TUI a aussi vérifié le dernier inventaire, les trois refus de sonde, les deux limites du Chat et le parcours de lecture d’un fil de 43 messages.

Le clic « Réessayer » sur un tour refusé a rétabli le texte et la référence versionnée comprenant le même digest. La liste a relu l’échange sans émettre de demande au modèle. Le registre de remise contient le [témoin du clic](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/after/chat-retry-typed-8b87e59f4096/result.json) et les [témoins des versions préchargées](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/gates).

### 5 décembre — Qualification du candidat de remise

La lecture `GetSkillVersion` vérifie l’identité, la portée et l’empreinte des octets de la version demandée (`f9c4bac7`). La publication Studio et le format natif de compétence ont leurs propres témoins. Le run en cours de lecture présente séparément les résultats publiés, les sorties effectivement observées et leurs durées (`9d418441`, `d557c4e0`). L’événement de reprise de l’agent QA a reproduit la perte du lien entre la frise et une carte hors de la sélection courante. `e15f7ec3` rend l’agent concerné visible en conservant le filtre. Les tests incluent un événement d’un sujet qui n’est pas un agent et l’absence de lecture du compteur.

La GUI et la TUI affichent la date de la dernière observation durable de l’état du processus (`c0613344`, `d557c4e0`). Le banc a laissé deux enfants terminer naturellement. Leurs hôtes ont conservé l’ancrage OS jusqu’aux deux demandes d’arrêt qualifiées. La preuve de sortie de chaque hôte et de restitution de sa capacité figure dans le [reçu du banc](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/gates/agent-reassignment-terminals-retirement-8b87e59f4096.json).

Le SHA de remise, les résultats des contrôles de ce SHA et les cas nécessitant des ressources externes figurent dans la [synthèse](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/00-SYNTHESE-REFONTE-V2.md). Le [registre des tests](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/03-FINDINGS-ET-TESTS.md) conserve les parcours du banc, leurs participants et les tentatives de harnais corrigées.

### 5 décembre — Bail expiré sur le PTY vivant

Le candidat `71312b9c` a réussi 475 tests renderer, 2 159 tests Rust, 54 fixtures et la matrice de 368 captures. Le Chat a persisté un salut généré par Ollama et l’a relu sur les trois clients. Le [reçu du tour](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/after/chat-short-local-final-71312b9c46e3/chat-short-result.json) conserve le texte, la localité, la latence et les jetons.

Une saisie sur le PTY de la mission Beta a été refusée après l’échéance du bail. La commande « Prendre le contrôle » du titulaire authentifié a ensuite été traitée comme un renouvellement de l’ancien bail et refusée. Aucune entrée n’a été dispatchée. Le processus et ses réservations ont été arrêtés et vérifiés séparément. Sur un autre PTY, la saisie GUI, l’écho accentué, le rendu à 320 pixels et texte doublé et l’arrêt GUI ont réussi. Les reçus de [l’ancien bail](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/gates/beta-expired-terminal-lease-no-effect-71312b9c46e3.json) et du [PTY actif](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/after/terminal-live-f01-fresh-final-71312b9c46e3/result.json) conservent les deux identités.

Le contrat F011 prévoit la réacquisition du contrôle à échéance. Le propriétaire `reassign` traite l’activation avec un bail neuf et le fencing de la même incarnation. `rapport_ui` vérifie la projection des baux actifs. `rust` et `browser` détiennent les bancs de qualification. Les conditions de sortie comprennent le refus de l’ancienne génération, l’accusé natif de la nouvelle, le maintien du PTY et de ses journaux et la relecture du nouvel état sur les clients.

Le test du Store a reproduit indépendamment le refus sur le code de `71312b9c`. L’exécution Cargo a quitté avec le code 101 après l’unique échec attendu sur la réacquisition du contrôle. Le [reçu du rouge](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/gates/v2-71-expired-store-red-71312b9c46e3.json) identifie les sources du test et la restauration du banc. Le synopsis du checkpoint documentaire `f863b52a` cite par erreur `REQ-F011-005`. Les identifiants du dossier sont `REQ-TERM-003` pour le contrôle sous fence et `REQ-TERM-005` pour la saisie avec reçu.

### 5 décembre — Lire le bail actif sur les différents clients

Le commit `3025d5fe` corrige la projection de `GetProcess` et de `ListProcesses` à l’échéance. Le terminal actif demeure dans les deux lectures. Son identifiant de bail disparaît, tandis que son identité de processus et sa dernière observation restent consultables. La GUI propose la prise de contrôle. Trois essais IPC et 44 essais de composant ont réussi. Les reçus du [daemon](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/gates/v2-71-process-projection-green-71312b9c46e3.json) et du [renderer](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/gates/renderer-contract-terminal-lease-observed-expiry-green-71312b9c46e3.json) indiquent les postimages essayées.

La relecture du client terminal a trouvé une seconde source du même champ. Après une lecture par la palette, `DiscoverTerminals` pouvait y replacer le bail échu. Le DTO qualifie ce champ de bail actif. La projection de découverte et son lecteur TUI rejoignent donc la qualification sur le même PTY. L’historique de la session et des réservations reste consultable.

La plateforme a interrompu la session de l’agent Rust le 5 décembre vers 13 h 35 UTC et demandé une réauthentification Daybreak Blue au moyen d’une clé matérielle autorisée. Louis en a été informé. Les reçus écrits avant l’interruption ont été relus. Le banc Docker du projet a répondu depuis son répertoire de travail. Les responsables des lots poursuivent les tests ordinaires du dépôt sur ce banc partagé.

### 5 décembre — Reprise finale, double relecture et clôture (Antigravity)

Après l’interruption de quota Codex en fin de `V2-71`, Antigravity a repris le worktree `.claude/worktrees/audit-astra-6-2-gui-redesign-v2` :

1. **Achèvement de `V2-71` (`b440b0f3`, `4d09a3a5`)** : arrêt des processus résiduels du banc (`unleashd`, `ollama`), correction des lints Clippy et du formatage `rustfmt`, puis correction TUI (`crates/unleash-tui/src/spaces/terminals.rs` et `crates/unleash-tui/src/app.rs`) pour que `GetStateSnapshot` n’écrase jamais une liste `ListProcesses` autoritaire et que `DiscoverTerminals` depuis la palette rafraîchisse la liste sans réinjecter de bail échu (`v2_71_*` et `v1_02_*` verts).
2. **Synchronisation `dev@9736562f` (`cc995c6c`)** : fusion de l’outillage unifié de caches (`tools/bench/env.sh`, `tools/bench/clean-caches.sh`, `AGENTS.md`, `.claude/rules/rust.md`).
3. **Stabilisation des tests parallèles (`3dcb1b7d`)** : utilisation de `ManualClock` dans `setup()` de `crates/unleash-daemon/src/conversation_service_tests.rs` (évitant un `conversation_queue_timeout` mural à 1 s sous charge parallèle) et reprise bornée dans `MAX_ATTEMPTS`/`deadline` sur `Err(TcpListenerError::IncompleteDescriptorList)` dans `crates/unleash-platform/src/tcp_listener/linux.rs` (sans relâcher `first_fds == last_fds` ni `verify_identity`).
4. **Gates complets sur `3dcb1b7d`** :
   - Docker Linux (`/cargo-target/shared`) : `fmt --check` OK, `clippy --workspace --all-targets --all-features -- -D warnings` OK, `2 176` tests workspace réussis (`0` échec, `98` ignorés, `unleash-daemon` `193/193` vérifié en parallèle), `TS_RS_DRIFT=0`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` OK, `54/54` fixtures `--ignored` réussies (`0` échec).
   - GUI Renderer (cache SSD APFS unifié) : `format:check`, `typecheck`, `lint`, `60/60` fichiers / `476/476` tests Vitest, build Vite (`424,29 kB` max, zéro avertissement).
   - Hôte : `cargo-deny --offline check` OK (`advisories`, `bans`, `licenses`, `sources`), `tools/test_*.py` (`35` OK, `1` skip Linux), `validate.py` (`0 errors`), `generate_sbom.py --check` OK.
5. **Double relecture indépendante** : **2/2 `APPROUVER`** (`9fdfb055` Rust Backend/V2-71/TUI/CLI/contrats jusqu’à `3dcb1b7d` ; `998b68a3` GUI Renderer/Chat/Graphes/F-01..F-05/Parité/Sécurité), zéro constat bloquant. Fiche passée à `done` pour fast-forward sur `dev` et push sur `origin/dev`.
