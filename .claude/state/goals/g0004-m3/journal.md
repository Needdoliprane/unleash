# Journal g0004-m3

> Les chemins de preuves en texte simple désignent des pièces historiques absentes du dépôt livré. Le journal conserve leur emplacement et les observations de leur auteur.

## 23 novembre 2026 — Lecture Workflows sur le contrat `GetRun`

ROOT, UUID `01a1ff0e-1688-78b2-8400-dc5d56cae11b`, réserve `task/g0004-m3/workflow-run-view` à partir de `a4b5ed0`. Écrivain unique sur les chemins renderer de cette tranche dans le checkout canonique. Le programme continue pendant l’attente du banc M2 selon le protocole des jalons. Les requêtes `ListWorkflows` et `ListRuns` restent proposées. `ListProjects` et `GetRun` sont routées par le daemon et l’hôte GUI existants. Le contrat de décision reste dans le daemon. Le test IPC Rust `t_f005_creates_one_prepared_run_and_replays_its_wire_receipt` vérifie déjà cette projection dans le périmètre CreateRun, sans qualifier le renderer.

Sous-cas de REQ-WF-001, REQ-UI-002 et PAR-WORKFLOWS-05. Le mode Run du plan de l’éditeur rend visible la version engagée. Le premier test `tdd` entre par Workflows, choisit Atlas, envoie une seule requête `GetRun` avec le projet dans l’enveloppe et le run dans le payload, puis lit l’état et les références exactes. Vérifier la séparation des réponses tardives et des refus, le clavier, les deux thèmes et les quatre largeurs. `ListRuns` conditionne la découverte native des runs. Sources limitées à l’entrée Workflows, la projection, la lecture IPC réutilisée depuis Settings et les preuves correspondantes. Pack temporaire `.claude/evidence/g0004-m3/get-run/20261123/`. Aucun nouveau worktree. Revue indépendante et acceptation ciblée avant intégration de cette tranche. Le test Tauri/daemon et la recette TUI restent à exercer.

Le test Vitest de référence échoue après ouverture de Workflows en l’absence de l’option Atlas. Un échec attendu, code 1, 179,99 s de durée et 1,63 s d’assertions (`c07918`). Le premier raccord fait passer le même parcours, code 0, un succès, durée 347,66 s et 0,64 s d’assertions (`bedca4`). Le banc Node 22.23.5 utilise les variantes officielles WebAssembly d’esbuild 0.28.2 et Rollup 4.68.5 aux versions du verrou, avec les intégrités du registre contrôlées et le watcher facultatif écarté (`180c2c`). Le premier bundle Vite passe et Chrome valide huit couples thème/largeur, le clavier et un refus masqué sur fixture (`ff996e`). Minimums observés 14,41:1 pour le résultat et 6,94:1 pour le focus, contour de 2 px, aucun débordement. Le test navigateur a utilisé la recherche native du nom du projet après un premier essai où les flèches ouvraient la liste sans choix confirmé.

Le candidat `a14cafff7d670722845e1ef5d147bd93269b2e6b` rend visible l’identifiant complet dans le détail et ajoute la régression de réponse tardive. Le contrôle TypeScript a relevé un import de Settings inutilisé dans la première itération, retiré du candidat. ESLint relève en plus l’ancien type `FormEvent` et une forme de retour de callback à corriger. Les derniers reçus seront rattachés aux entrées réellement exécutées.

Revues indépendantes `code-review` sur `a4b5ed0...a14caff`. ROOT reprend `/root/m2_settings_gui_spec` (`01a203ad-d8da-7561-892b-5d812d59d102`) et `/root/m2_settings_gui_standards` (`01a203ad-92ea-7600-ad99-3623a3b52ca2`), Sol 6.1 high, niveau strong, même compte et parent ROOT `01a1ff0e-1688-78b2-8400-dc5d56cae11b`. Lecture seule sur le diff et le pack exacts. ROOT garde le writer et exécute les contrôles. Les deux écarts ESLint connus et les résultats encore en cours suivent dans la remise du candidat final.

Le candidat final `e67d77c313df118823d279d34c1b60245ef91d03`, arbre `4573a6cee28bfc52b6d75af3bdecf8d3205f56a1`, corrige les deux diagnostics ESLint et porte `T-F005-001 (renderer)` dans les deux tests suite à la revue Standards. Spec et Standards acceptent le delta et rendent leurs lectures. ROOT lit ensuite les sorties finales. ESLint strict, TypeScript sans émission, Prettier et Vite sortent à 0 (`60d9c2`, `cf1a36`, `a36fdc`, `9a52a6`). Vite relève un bloc JavaScript à 898,21 ko. Vitest donne 2 réussites et zéro échec sur les sources finales (`29b6a3`). La campagne `a14caff` avait donné 22 réussites (`4580e8`). La totalité des entrées Settings est identique dans le diff entre candidats (`97de94`), ce qui maintient les 20 preuves Settings examinées. Le `diff --check` et les empreintes source et bundle correspondent au candidat. Le reçu terminal des neuf contrôles porte SHA-256 `163befb6f06926277b94e5e19493683a4376dab422a6c5ada7b2bdc9a256fde5` (`8733ab`).

Chrome 157.0.8103.79 confirme sur le build final les huit couples de largeur et thème, la lecture clavier, le refus d’un run inaccessible et la disparition de l’ancien détail (`98c95b`). Le second parcours vérifie le bouton de relecture après échec de `ListProjects`. Il retarde ensuite `GetRun` d’Atlas pendant la lecture du run de Nova et vérifie que la réponse tardive n’écrase pas le run affiché (`1107fa`). Les deux requêtes de lecture ciblent leurs projets et identifiants exacts. Les captures claire et sombre ont servi à vérifier le rendu et la lisibilité. La recette navigateur couvre le renderer sur fixture IPC. Tauri avec daemon, TUI et gates de composition M3 restent ouverts.

À la reprise, utiliser Node 22.23.5 et le verrou renderer. Rejouer `vitest run src/__tests__/workflowRun.test.tsx src/__tests__/providerProfiles.test.tsx`, `vite build`, `tsc --noEmit`, ESLint `--max-warnings 0` et Prettier sur les chemins du diff. Appliquer le prévol SMB de RETEX-006 lorsque le chargement natif se bloque. Servir Vite sur loopback, injecter `ListProjects` pour Atlas et Nova et `GetRun` avec la projection de `.claude/features/F005-workflow-engine/interfaces.md`. Vérifier au clavier le projet exact, la seule requête attendue, l’état et la version engagés, le refus masqué et l’absence d’ancien détail. Exercer les deux thèmes à 320, 390, 768 et 1440 px. Retarder la réponse Atlas et la résoudre après lecture Nova. Vérifier la relecture explicite après un refus de `ListProjects`.

La campagne de 22 cas a pris 306,63 s, dont 10,57 s d’assertions. Le rejeu final ciblé a pris 730,32 s, dont 1,23 s d’assertions. Les échantillons du processus montrent du temps passé dans les ouvertures et lectures sur le partage (`fd8ed4`). La comparaison exacte a permis de réutiliser les 20 tests Settings. Le prochain test porte son identifiant dès le rouge. Les règles et le prévol existants de RETEX-006 encadrent la reprise du banc.

ROOT réserve l’écriture Git de l’intégration à `/root/m2_integrator` (`01a203d2-7a8f-7332-bed3-834ab66e50e4`, Sol 6.1 medium, niveau standard, même compte et parent ROOT `01a1ff0e-1688-78b2-8400-dc5d56cae11b`). Le mandat couvre les huit chemins renderer de `a4b5ed0...e67d77c`, la vérification des preuves et une fusion locale dans `goal/g0004-m3` à partir de `a4b5ed0`. L’intégrateur vérifie l’arbre final, préserve le travail extérieur et retourne le checkout à `goal/g0003-m2@a4b5ed0`. ROOT reprend ensuite les registres et la clôture des ressources de cette tranche.

L’intégration locale dans `goal/g0004-m3` donne `87f47ec4a23f25bed1df0574449ca68a48da1e7e`. Les parents sont `a4b5ed0c3487164b53c6d3ed556a1254a979a8d8` et `e67d77c313df118823d279d34c1b60245ef91d03`. L’arbre est identique au candidat vérifié (`76c38c`). L’intégrateur relit 10 entrées et 9 reçus. Les 60 empreintes et 112 statuts extérieurs concordent avant et après. Le stash de remise `61744eb` est retiré après vérification. `138cc225` est conservé. Le checkout revient à `goal/g0003-m2@a4b5ed0`, huit chemins propres et index vide. Le writer est rendu à ROOT et la branche de tâche est retirée via `git branch -d` depuis M3. Les validations de cette tranche restent celles du renderer sur fixture IPC. Les campagnes du jalon restent ouvertes.

## 23 novembre 2026 — F005, contrat de découverte des runs

ROOT prépare `task/g0004-m3/list-runs-contract` depuis `87f47ec` avec le checkout canonique et un index Git privé. Le périmètre est le contrat `ListRuns`, ses fixtures de requête et de réponse, le plan de test T-F005-001 et leur contrôle dans le paquet de conception. Le nom wire, l’owner F005 et PAR-WORKFLOWS-05 existent déjà. Aucune entrée feature-inbox ni instruction locale de ce nom n’est présente dans les autorités suivies de cette base. Les travaux M2 indépendants restent sous leurs propriétaires.

La page suit le tri croissant et stable des UUID des runs. La colonne de démarrage du Store peut changer entre préparation et activation. La date de démarrage serait donc une clé de pagination instable. La page donne l’identité et la version engagée du run, sa révision, son état et son usage. Le client obtient le détail par `GetRun`. Le projet est explicite et l’autorisation s’applique avant pagination, y compris à la reprise. La lignée fournit le contexte du curseur. Le watermark couvre chaque page.

Le contrôle avait quatre scénarios. Avant le schéma, sept refus attendus de requête ne se produisent pas et deux scénarios de réponse n’ont pas de définition à valider. Le premier candidat refuse aussi `null` dans un curseur. Le correctif limite le contrôle d’alphabet aux chaînes. Les quatre scénarios, dont la fin de page et l’absence de plan dans le résumé, et les trois contrôles existants passent avec `uv run --offline --no-project --with jsonschema python -B -m unittest discover -s tools/design-package -v` (Python 3.13.13, jsonschema 4.26.0). Le Store, le daemon et les clients de `ListRuns` restent à raccorder et à qualifier.

Candidat `cc6b01740423368ad5bed5eac4c7d7b1fa332eb5`, arbre `720998a348922f9d04140a23ffd1cbe30e57c68e`. Les quinze blobs de la tranche correspondent aux entrées du paquet de validation. ROOT reprend pour les deux avis indépendants les vérificateurs natifs `/root/m2_profile_list_spec` (`01a20316-649d-73a2-874d-9e224d28b5c6`) et `/root/m2_profile_list_standards` (`01a20316-2d25-7b32-a45f-8c862944b81a`). Parent `01a1ff0e-1688-78b2-8400-dc5d56cae11b`, même compte et checkout canonique, Sol 6.1 high (strong) pour les deux axes. Ils lisent uniquement le candidat ancré à `87f47ec` et les preuves de la tranche. ROOT conserve le writer et le contrôle du dossier exact.

Le paquet du candidat contient 404 fichiers manifestés, 423 empreintes, 27 schémas, 37 documents validés et 3 813 liens vérifiés. `validate.py` sort à 0, zéro erreur et zéro avertissement. Digest du dossier `2e6e77a8a296c5aebb6dd15df19b81b6951567c7a72d99987feb37d61e88ea72`. Preuves SHA-256 `473da2e409e418abe863df5e9cbf32f05fc6058a73a847d85b73c36a023d69af` (tests), `af41fdffd3d839b0f3b56ed22d7e0621fca1014ae21b915a0b2751e41b616955` (validation) et `1d7a157866316ae074d974b18c53e768633470e84652af2c7d148d06340dafeb` (entrées). Aucun diff sous `crates`, `apps`, les manifestes Cargo et `.github`.

Spec accepte le contrat de portée et de pagination, la version engagée et les règles de refus et de reprise. Standards accepte la propagation catalogue/parité, les schémas réutilisés, le test et la validation exacte. Ils ont relu les sorties et vérifié les quinze entrées. Ils rendent leur consommation du pack. Les deux avis couvrent le dossier et ses fixtures.

ROOT remet l’écriture Git de l’intégration à `/root/m2_integrator` (`01a203d2-7a8f-7332-bed3-834ab66e50e4`, parent `01a1ff0e-1688-78b2-8400-dc5d56cae11b`, même compte, Sol 6.1 medium, standard). Mandat limité aux quinze chemins du candidat, fusion locale depuis `87f47ec`, arbre identique à `cc6b017`, retour du checkout à `goal/g0003-m2@a4b5ed0`. Les deux fichiers dérivés M2 présents avant le lot sont à restituer octet pour octet. Le reste du checkout et le stash hérité restent sous leur propriété. ROOT reprend les fiches et la clôture des preuves après la remise.

Fusion locale `6f33247b0c2ebc448a8b2d493f158ff4182f0e1c`, parents `87f47ec` et `cc6b017`, arbre exact `720998a348922f9d04140a23ffd1cbe30e57c68e`. L’intégrateur compare les quinze blobs à l’export vérifié et reprend les mêmes preuves. Le checkout revient à `a4b5ed0` avec index vide et les deux dérivés M2 restaurés octet pour octet. Les 111 statuts extérieurs sont identiques. Sur 59 empreintes extérieures, seules les deux fiches M2 que ROOT a actualisées ont changé. La branche de tâche est retirée de Git sans force. Le stash de remise `629005f` est retiré après vérification et `138cc225` reste en tête. L’intégrateur rend le writer et son accès au pack.

Pour reproduire la validation, exporter le dossier exact de `6f33247` avec le périmètre couvert par le manifeste et les checksums, les cibles des liens locaux et `tools/design-package` dans le pack du chantier. Exécuter `python3 -B tools/design-package/regen.py <paquet>` et `uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py <paquet>`. Lancer également la découverte des tests `unittest` depuis les mêmes sources. Les deux fixtures IPC restent suivies dans Git. Le premier test du vrai socket est à ajouter au banc F005 lorsque le prévol Docker réussit. Il doit préparer deux runs visibles et un run d’un autre projet, parcourir deux pages et retrouver le run v1 exact après publication v2.

Après mise à jour des fiches et retour des trois consommateurs, ROOT vérifie l’absence de montage et de détenteur dans le pack. `lsof` signale une limite sur le montage Time Machine distinct. Le chemin de preuves de cette tranche est retiré et son absence vérifiée. Le relevé donne 502 fichiers, 65 dossiers, 5 537 663 octets logiques et 5 770 240 octets alloués (`73ce0a`). Aucun worktree n’a été créé pour ce lot.

ROOT vérifie l’absence de la branche de tâche, l’identité des arbres et le retour à M2 (`18e4fa`). Les trois consommateurs ont rendu leurs mandats. La lecture ciblée des descripteurs est vide sur le pack avec un avertissement d’énumération pour un autre montage SMB. Aucun processus de test ni montage sous le pack ne reste observé. Après actualisation du suivi, ROOT retire le pack temporaire de cette tranche. Le contrôle confirme l’absence physique, avec 383 entrées et 123 dossiers retirés. Les fichiers représentaient 42 403 967 octets logiques et 42 569 728 octets alloués au relevé (`d66ef3`). Les résultats acceptés et la recette de rejeu restent dans ce journal.

## 23 novembre 2026 — Démarrage explicite d’un run depuis Workflows

ROOT, `01a1ff0e-1688-78b2-8400-dc5d56cae11b`, réserve `task/g0004-m3/workflow-start-renderer` sur `6f33247`. Le prévol M2 voit la même session Desktop sans fin de commande dans les douze dernières minutes (`aba56d`, `a383d4`). Le premier test F003 puis LM Studio sous Docker gardent leur ordre à la reprise. Le raccord Workflows porte sur l’opération déjà exposée par le daemon et l’hôte Tauri, `StartRun`, après lecture `GetRun`. Le test Rust existant `t_f005_004_starts_at_exact_activation_budget_and_recovers_once` définit le reçu et l’observation attendus. Aucun nouveau Test Rust exécuté pour cette tranche tant que le banc est indisponible.

Sous-cas de REQ-WF-001, REQ-WF-004, REQ-UI-002 et PAR-WORKFLOWS-05. Depuis le détail du run préparé avec plan engagé, vérifier au clavier le démarrage explicite du run opérationnel. Le renderer transmet le projet, l’agrégat et la révision exacte, avec payload vide. Après réception d’un reçu ou perte de la réponse, l’état affiché provient d’une nouvelle lecture `GetRun` et la version engagée reste visible. Un conflit ou une lecture incertaine ne provoque aucun nouvel envoi automatique. Les runs d’évaluation et les anciens runs sans plan restent consultables. Les règles d’éligibilité, le budget et la transition relèvent du daemon. Les sources automations avec aperçu, la progression au-delà du démarrage, la qualification Tauri réelle et la parité TUI gardent leurs campagnes.

Writer ROOT sur le renderer du checkout canonique, travail M2 hors de ce périmètre. Les entrées renderer propres sont remises à la révision M3 uniquement pendant la validation. Delta visé dans `WorkflowRunPanel.tsx`, ses scénarios `workflowRun.test.tsx` et le style Workflows si nécessaire. Tests d’abord par le pont Tauri de fixture déjà prévu par la parité. Pack `.claude/evidence/g0004-m3/start-run/20261123/` pour le banc Node/Chrome et les preuves. Prévoir build, typage, lint ciblé, régressions Workflows et vérification navigateur au clavier aux quatre largeurs et deux thèmes, puis deux revues du candidat et intégration par l’intégrateur existant. Aucun nouveau worktree. La remise restaure les seuls fichiers renderer importés et préserve tout travail M2.

Le premier test T-F005-004 atteint l’état « Préparé » et échoue faute de bouton de démarrage (`2a4ee3`, un échec, deux tests filtrés). Candidat `dbcb46436468c017c400620a9ec406ee1476c2e1`, deux chemins renderer, parent `6f33247`, index de préparation séparé. Le build, le typage, le lint et Vitest sont lancés sur ces sources, Prettier et `git diff --check` terminés avec code 0. Le banc Node 22 emploie esbuild-wasm 0.28.2 et Rollup WASM 4.68.5 à versions égales aux outils du renderer, intégrités npm vérifiées avant usage (`b8e78c`). Le prévol vérifie leurs versions et une transformation TypeScript (`02c964`).

Revues indépendantes `code-review` de `6f33247...dbcb464` dans le checkout canonique et sur les sorties de ce seul pack. ROOT reprend `/root/m2_settings_gui_spec` (`01a203ad-d8da-7561-892b-5d812d59d102`) et `/root/m2_settings_gui_standards` (`01a203ad-92ea-7600-ad99-3623a3b52ca2`), Sol 6.1 high, niveau strong, même compte, parent ROOT `01a1ff0e-1688-78b2-8400-dc5d56cae11b`. Spec vérifie la cible, le contrat de lecture et les issues IPC. Standards vérifie les règles renderer et les oracles. Lecture seule pour les deux, résultat par critère et fin d’usage du pack à la remise. ROOT conserve l’écriture et les exécutions.

Les six cas Vitest du premier candidat passent (`717d7f`) avec deux avertissements React sur le focus direct. TypeScript code 0 (`72989d`). ESLint relève trois erreurs (`943988`, `1a8891`) sur un oracle UUID typé `any`, le motif de rejet dans une fixture et une condition redondante. Chrome passe les huit couples thème/largeur et la perte de reçu sur cette version. Spec retient un P2. Le refus `BudgetExceeded/BUDGET_EXHAUSTED` et sa reprise `after_human_decision` étaient affichés comme une issue incertaine. La fixture Chrome reproduit ce défaut sur le bundle précédent (`3234`), avec « Démarrage non confirmé » et une relecture après le refus. Le Vitest rouge de ce seul cas est arrêté dans sa phase de chargement SMB après obtention du rouge Chrome (`6e2b0d`, code 130).

Candidat corrigé `228b665d6b0de1fad4bfc929500c3f7a29918d4f` (`f2a3fc`), même parent et mêmes deux chemins. Le refus de budget est explicite et « Actualiser le run » déclenche uniquement une lecture. Les classes inconnues après envoi conservent la relecture bornée sans mutation. Le test d’activation parcourt le formulaire au clavier et vérifie l’identité de commande sans matcher non typé. Les deux vérificateurs précédents reprennent le delta `dbcb464..228b665` chacun sur son axe. ROOT conserve le writer, exécute les contrôles ciblés et rattache les preuves au candidat final.

Spec lève le P2 après examen du rouge, du rendu et du résultat Chrome. Standards accepte les corrections et la navigation au clavier. Sur `228b665`, Vitest exécute les sept cas sans échec ni avertissement React (`4fc915`, `014256`). Le résultat prend 474,49 s, dont 255,66 s de collecte et 3,80 s d’assertions. Le lint isole encore une déclaration lexicale sans bloc dans la fixture nominale (`565c4f`, `51ba41`). Un échantillon du processus montre de la résolution, de la lecture de métadonnées et de l’ouverture de fichiers pendant cette attente (`af6d87`).

`65c1f8ab16c538eb0aad8912dfadf1c3871ba036` ajoute les deux accolades du bloc de la fixture. La comparaison excluant ce seul test est vide (`d716e5`). Vite (1 384 modules, avertissement de taille du bundle) et les dix cas Chrome gardent exactement les entrées du produit et de la fixture navigateur. Pas de reconstruction inutile. TypeScript, ESLint et Vitest sont relancés sur le candidat scellé. Prettier code 0 (`c34dde`). Le même axe Standards reprend le contrôle mécanique du bloc.

Vitest exact passe 7/7, sans avertissement React, et ESLint strict passe sans sortie (`05a988`, `67b191`). TypeScript exact passe (`bd583c`). Standards accepte le bloc de la fixture et la réutilisation des preuves produit, dont Chrome aux 8 couples thème/largeur plus perte du reçu et budget. Les deux relecteurs ont libéré le pack. ROOT compare le renderer complet au candidat exact, relit les preuves, génère le reçu d’acceptation et rétablit uniquement les huit chemins importés. L’index canonique est vide et le renderer M2 est propre (`2538bd`, `cac512`).

ROOT confie le writer Git d’intégration à `/root/m2_integrator` (`01a203d2-7a8f-7332-bed3-834ab66e50e4`, Sol 6.1 medium, niveau standard, même compte et parent ROOT `01a1ff0e-1688-78b2-8400-dc5d56cae11b`). Mandat limité à la fusion locale de `65c1f8a` sur `goal/g0004-m3@6f33247`, avec arbre composé identique au candidat testé, retour à `goal/g0003-m2@a4b5ed0`, préservation du travail extérieur et retrait de la branche de tâche après contrôle. Le pack reste disponible jusqu’à sa remise. ROOT reprend ensuite les fiches et la clôture du pack.

Fusion locale acceptée en `f50d3d85bd25b14586b2ab2364aa124f5f39ec11`. Ses parents sont `6f33247` et `65c1f8a`, et son arbre `da2038d704bf71976d86537466a57d1edcc7bb60` est identique à celui du candidat. L’intégrateur lit les preuves et vérifie dix empreintes, sans relancer les contrôles sur les mêmes entrées. Le renderer et l’index sont propres au retour à M2. Les 61 empreintes et 113 statuts de travail extérieur sont identiques avant et après. L’intégrateur retire la branche de tâche, rend le writer et libère le pack. Le stash hérité `138cc225` est conservé.

Recette pour `65c1f8a`. Dans `apps/gui-renderer`, Node 22 avec le verrou pnpm `ddab8f6e8acea9463dd3282453aed05be3cb45076bf57d93dee78e3c59b22bae`. Exécuter `vitest run src/__tests__/workflowRun.test.tsx --pool=threads --maxWorkers=1 --minWorkers=1`, `tsc --noEmit`, `eslint --max-warnings 0` et `prettier --check` sur le composant et son test. Les sept cas Vitest prennent 675,79 s, dont 318,46 s de collecte et 3,77 s d’assertions. Pour Vitest et `vite build` sur SMB, employer le banc RETEX-006 avec esbuild-wasm 0.28.2 et Rollup WASM 4.68.5, résolus aux mêmes versions que le verrou, avec le watcher facultatif `fsevents` écarté. Vite termine et signale un fragment JavaScript de 900,55 kB. Son empreinte SHA-256 est `5910b7405042ac1de1553a93718bd6bdc20f25518222e57561318178728dfcb0`.

Chrome 157 parcourt le bundle servi en loopback. La fixture `__TAURI_INTERNALS__` reprend la projection et les reçus des tests `workflowRun.test.tsx`. Renseigner l’UUID, atteindre « Démarrer le run » par Tab et activer `StartRun` par Entrée. Vérifier l’unique commande, les coordonnées, deux lectures et la version engagée, à 320, 390, 768 et 1440 px dans les deux thèmes. Le focus visible mesure 2 px. Les contrastes texte et focus sont au moins 6,94:1. Aucun débordement horizontal. Les deux cas à 390 px vérifient trois lectures après perte de reçu et deux avec refus de budget puis actualisation explicite, toujours avec une seule commande. Le rendu des deux thèmes a été examiné. Tauri avec le vrai daemon, la TUI et la qualification Rust du jalon restent à exécuter.

ROOT régénère et vérifie `current-state.md` (`844b83`). Les serveurs du banc ont terminé et les trois ports refusent la connexion (`c7fdac`). Les relecteurs et l’intégrateur rendent leur accès au pack. Le contrôle des ouvertures ne remonte aucun fichier du pack, avec un avertissement pour le montage Time Machine distinct. Après vérification du contenu et de l’absence de fichiers suivis, ROOT retire les 1 563 fichiers temporaires, soit 35 658 139 octets logiques et 36 502 528 octets d’allocation rapportée. Le pack est absent du disque et de Git (`8eae28`). Les résultats acceptés et la recette restent ci-dessus. Aucun worktree créé.

## 23 novembre 2026 — Premier test daemon de ListRuns

ROOT réserve par création conditionnelle de ref `task/g0004-m3/list-runs-ipc-test` depuis `f50d3d8` (`98d555`). Les deux chemins d’écriture de cette tranche sont `crates/unleash-daemon/tests/t_f005_create_run_ipc.rs` et `crates/unleash-daemon/tests/support/workflow_run_list.rs` dans le checkout canonique. Le worktree M2 est propre sur ce périmètre. Le reste de M2 reste sous ses propriétaires. Le pack de preuves appartient à ROOT sous `.claude/evidence/g0004-m3/list-runs-ipc/20261123/`. Aucun nouveau worktree. Aucune entrée feature-inbox n’est présente dans les autorités locales de cette base.

Pour REQ-WF-001 et T-F005-001, utiliser le socket Unix du daemon et les points d’entrée publics `CreateRun`, `ListRuns` et `GetRun`. Le premier cas crée une exécution sur v1, publie v2 dans la fixture et pagine par UUID un projet à deux runs. Le troisième run permet de vérifier le filtrage du projet. Le cas couvre la page vide, le curseur reçu dans une autre portée et la relecture de la même version v1. Les écritures de préparation sont des fixtures et les oracles lisent exclusivement les réponses du daemon. Les essais de mandat restreint, d’expiration de lignée et de concurrence restent à exercer avec le raccord complet.

RETEX-004 appliqué à nouveau. Desktop affiche la même session `running` (`8f3446`). Le journal invité s’arrête sur `g186121` à 14:03:59 UTC (`a6d994`) et la requête d’événements expire à huit secondes (`130783`). Le test rouge doit être exécuté dans Docker avec sortie du conteneur et écritures vérifiées. L’autorisation et la distribution de `ListRuns` manquent à la base (`59b4b7`, `263250`). Cette lecture indique où le test devrait échouer. Son exécution reste à observer avant le raccord du Store et du daemon.

Le contrôle de préparation applique les scripts SQL V001 à V021 de la base sur SQLite 3.54.1 en mémoire, puis exécute les trois instructions `INSERT` de la fixture avec leurs liaisons. Les liens projet, mission, run et version v2 ainsi que `PRAGMA foreign_key_check` concordent (`cd2e10`, `e91d55`). La preuve couvre la préparation SQL. Garder `check_fixture.py` et `fixture-check.log` dans le pack jusqu’au premier essai IPC pour diagnostiquer une éventuelle erreur de préparation.

Les relecteurs natifs `/root/m2_profile_list_spec` (`01a20316-649d-73a2-874d-9e224d28b5c6`) et `/root/m2_profile_list_standards` (`01a20316-2d25-7b32-a45f-8c862944b81a`) reprennent les deux axes en lecture seule sur `ff856c3`, Sol 6.1 high, parent `01a1ff0e-1688-78b2-8400-dc5d56cae11b`, même compte et checkout canonique. Spec accepte la tranche pour le premier essai. Le watermark observé par l’oracle doit être présent, de même lignée et monotone. La cohérence sous écriture concurrente garde son test. Standards relève la préparation des répertoires dans le corps async. ROOT la déplace dans le `spawn_blocking` existant et renomme le helper de lecture. Standards accepte ce delta sur `f952523`. Les réponses attendues et les instructions SQL restent identiques. Les deux agents ont rendu les lectures du pack.

Le candidat `f952523cd5afb772b59bee01557fc91db4376d05` (arbre `b4d66a94a6555953e0d4c12b27c0783aae340ec9`) est conservé dans `task/g0004-m3/list-runs-ipc-test`. Le diff des deux chemins passe `git diff --check` et la mise à jour de la ref vérifie l’ancien candidat (`442e06`). ROOT vérifie les octets de chaque chemin contre Git avant restauration. Le checkout M2 revient à son état de départ sur ces deux chemins, avec HEAD `a4b5ed0` et index normal vide (`657144`).

Reprise ROOT. Après une sortie et des écritures réellement vérifiées dans le banc Docker Linux arm64, transférer les sources suivies du candidat exact, avec dates rafraîchies et empreintes vérifiées. Utiliser Rust 1.94.1 et placer le target, SQLite et le socket dans le conteneur. Exécuter depuis la racine du candidat `cargo test --locked -p unleash-daemon --test t_f005_create_run_ipc list_runs::t_f005_001_discovers_project_runs_and_opens_the_pinned_version -- --exact`. Observer le premier échec à la demande `ListRuns` avant de coder le raccord. Compilation, formatage et test IPC restent `not_run`. La branche du jalon reste à `f50d3d8`.

ROOT vérifie la vue générée et le diff du suivi (`bf5855`, `47a2ad`). Après la restauration, les quatre fichiers privés de staging sont retirés (121 653 octets logiques, `0db6f0`). Le contrôle SQL lit désormais les deux révisions exactes dans Git. Il passe après la restauration du checkout (`85a844`). Il reste les deux fichiers de préparation SQL et la ref de tâche réservée pour le premier essai.

## 23 novembre 2026 — Parcourir les runs d’un projet depuis Workflows

ROOT réserve `task/g0004-m3/list-runs-renderer` depuis `f50d3d8` par mise à jour conditionnelle de ref (`17300d`). Le contrat a été accepté en `6f33247` et le raccord Tauri `op_list_runs` est déclaré. Le raccord réel au daemon conserve sa tâche et son candidat de test. Les deux chantiers ont des fichiers disjoints. ROOT détient le renderer du checkout canonique M2, propre sur ce périmètre avant import. Réutiliser les huit chemins du renderer exact de M3 sous un index privé. Le pack `.claude/evidence/g0004-m3/list-runs-renderer/20261123/` appartient à ROOT. Aucune entrée feature-inbox dans cette base et aucun nouveau worktree.

Sous-cas REQ-WF-001, REQ-UI-002, T-F005-001 et PAR-WORKFLOWS-05. Depuis le projet choisi, ouvrir la liste, faire suivre le curseur fourni par le daemon et consulter le run exact de la page voulue. Le test observe le détail par `GetRun`, avec la version engagée et la sélection du projet conservées. La saisie par UUID reste disponible. Exercices supplémentaires du changement de projet, des erreurs de lecture et du retour au début après expiration du curseur. Reprendre les boutons, tokens et champs Workflows existants. Vérifier deux thèmes à 320, 390, 768 et 1 440 px sous Chrome, clavier, contraste et absence de débordement. Vitest, lint strict, TypeScript, Prettier, Vite et les deux revues sur le seul renderer. Le parcours réel Tauri et la TUI relèvent de la composition avec le daemon.

Sous Node 22.23.5 et Vitest 3.2.7, le premier rouge est constaté avant implémentation à l’absence du bouton « Parcourir les runs » (1 échec, 7 filtrés, 120,26 s, `cb2df2`, `e9a492`). RETEX-006 s’applique. Les SHA-512 publiés des archives esbuild-wasm 0.28.2 et Rollup WASM 4.68.5 concordent (`d5fc8d`). Le hook s’applique aux seuls lancements du banc.

Le premier raccord fait passer la pagination et l’ouverture exacte. La suite rend 7 réussites et 2 échecs (123,70 s, `941a29`, `0c4108`). Le curseur périmé doit demander une lecture depuis la première page. La nouvelle commande a aussi ajouté un arrêt clavier entre la consultation par UUID et « Démarrer le run ». ROOT place la commande de liste auprès du projet et maintient le test clavier du démarrage. Le message du curseur expiré rend « Première page » accessible sans renvoyer le curseur. Un scénario maintient la page Atlas différée jusqu’à l’arrivée sur Nova et vérifie la page vide de Nova et l’abandon de l’ancienne lecture.

Candidat renderer `d1542b63513173bcb277141afff6168ac1bbead7`, arbre `a44779c1996fc6cf9c63710be827f92811878ec9`, trois chemins modifiés par rapport à `f50d3d8` (`673a4a`). ROOT lance sur ce candidat Vitest (37619), Vite (13322), TypeScript (59677) et ESLint (24212). Prettier sort à 0 (`c3b023`). ROOT reprend `/root/m2_settings_gui_spec` (`01a203ad-d8da-7561-892b-5d812d59d102`) et `/root/m2_settings_gui_standards` (`01a203ad-92ea-7600-ad99-3623a3b52ca2`), Sol 6.1 high, niveau strong, même compte et parent `01a1ff0e-1688-78b2-8400-dc5d56cae11b`. Lecture seule sur le diff et le pack, avis sur contrat, isolation, accessibilité et régressions. ROOT garde les validations effectives et la remise du checkout.

Spec et Standards acceptent le diff de `d1542b6` et demandent le résultat exact du clavier après le rouge intermédiaire. Vite passe (`874e27`). Chrome 157 parcourt la seconde page et ouvre le run exact aux huit couples largeur/thème. Le neuvième cas passe par « Première page » après le refus du curseur. La capture montre les deux commandes de pagination avec le même traitement visuel, y compris quand « Page suivante » est désactivée. TypeScript échoue avec TS2375 sur `aria-controls` optionnel (`7c02fe`). Les essais Vitest et ESLint de cette révision devenue obsolète sont arrêtés (143, `97d0fa`, `ec5e7f`). L’échantillon de Vitest montre des attentes `stat` et `lstat` sur les dépendances (`0eba7e`). Le serveur du premier bundle termine après son dernier consommateur (`8c30ed`).

Sur `8c8908bc91b75e5d2dcd1f1bcd2e29cbbc1363b7`, arbre `ca7986b9227cfcb56337af47f1a9a3926f1e9071`, le bouton reçoit `aria-controls` quand la liste existe. Le traitement visuel indique les commandes désactivées. Ce delta porte sur le rendu et l’accessibilité des commandes. La ref de tâche est avancée conditionnellement (`83fb77`). Le banc relance Prettier, TypeScript, Vitest, Vite et ESLint en série sur cette révision (session 40520). Le contrôle navigateur inclura la relation avec la liste et l’état désactivé sur le bundle exact.

Sur ce SHA, Prettier et TypeScript rendent 0 (`223ef9`). Vitest passe les 10 cas, dont les deux Tab du démarrage, l’expiration et la réponse tardive d’un autre projet. Zéro échec et zéro ignoré. Session 40520, 306,30 s, dont 250,89 s de collecte et 5,18 s d’assertions (`fe5664`, `a96043`). Les deux relecteurs reprennent le delta de rendu et les reçus. Ils lèvent la réserve clavier, donnent leurs avis et libèrent leurs lectures. L’essai Vite termine en 18,87 s et conserve l’avertissement de taille JavaScript, 903,01 kB (`5c8d30`). Le bundle exact et le reçu Chrome ont les empreintes du relevé `26aead`.

Chrome 157.0.8103.79 réussit les neuf scénarios sur ce bundle. Dans les deux thèmes à 320, 390, 768 et 1 440 px, le clavier traverse la liste et la pagination et ouvre le run demandé. Les quatre lectures sont observées, dans le bon projet et avec le curseur exact. Le contour visible mesure 2 px, avec un contraste d’au moins 6,94:1. Le contraste du texte de version atteint au moins 14,41:1. La page reste dans la largeur du viewport. Le bouton déplié désigne la section réelle, et « Page suivante » apparaît désactivée en fin de liste, vérifié dans les deux captures. Le neuvième cas reprend le début après expiration sans rejouer le curseur. Ce reçu couvre le renderer avec le pont de fixture. Le raccord réel attend toujours le test Rust `f952523`.

ESLint sort à 1 sur `8c8908b` (`723074`). Le contrôle signale cinq callbacks avec retour implicite d’une expression void et un rôle `list` redondant. ROOT utilise des corps de fonction sans retour et conserve la liste HTML native avec son marqueur. Le conteneur de disposition passe à l’intérieur de l’élément de liste. La correction préserve le test et les opérations IPC à l’identique.

ROOT lance ESLint dès le début de la validation de l’arbre corrigé. Les reçus nomment `4a0ae447bf6cf314577b967a5b275ea25a69b322`. Le candidat de tâche signé `58a53646e1663610add2dc57b81cc5f56d9a6c5c` et le candidat testé ont le même arbre `3f3d8b8a67b15a65af1504239d34bcb9c0cdda29` et le même parent `f50d3d8` (`5248ba`, `be4345`). Spec et Standards reprennent les seuls deux chemins modifiés, constatent la préservation des appels et de l’ordre des contrôles, acceptent ce delta et rendent leurs lectures. Prettier et TypeScript terminent à 0 (`f28a1c`). Vite termine à 0 en 26,49 s et signale l’avertissement de taille JavaScript à 903,06 kB (`a34f7c`). Vitest (70819), ESLint (75275) et le nouveau contrôle Chrome restent en cours.

ESLint strict sort à 0, sans avertissement (`9a45c6`). Lancé à 16:30:51 CET, il termine à 16:34:12 CET pendant Vitest (`5fbaef`, `91f0d4`). Au cycle précédent, il avait attendu la fin de Vitest et de Vite. Lancer ce contrôle tôt a rendu son résultat avant le dernier test du candidat corrigé. Les performances du partage varient entre les essais.

Chrome 157.0.8103.79 réussit les neuf parcours sur l’arbre corrigé. Aux huit couples largeur/thème, l’arbre d’accessibilité expose `list` et `listitem`, avec marqueur et `display: list-item`. Le parcours clavier ouvre toujours le run exact à la suite de quatre lectures. Le focus reste visible à 2 px et au moins 6,94:1, le texte de version au moins 14,41:1. Aucun débordement horizontal. Les deux captures à 390 px sont relues. Le cas de curseur périmé exige toujours une action explicite pour revenir à la première page. L’empreinte du bundle JavaScript est `9cb413b850167a100510dffee1d3e46059fc65970c986f8ab35bca00df60c95a`, CSS `cf9fd81784567a765247d37646e7692a03eba7f119483b3cf458b407e8d7b09d`, reçu navigateur `22dbd7bceb3dcb612d74b574e8abd19b5cb7239d3d6fb43734798c738fdc9f0e` (`d2718d`). Le serveur de fixture est arrêté et le port fermé (`9557e9`, `a6bb65`).

Vitest rend 10 réussites, zéro échec ou ignoré en 267,72 s, dont 217,25 s de collecte et 5,19 s d’assertions (`34efcd`). ROOT examine les reçus des cinq contrôles à code 0 et les neuf résultats Chrome, compare l’arbre testé au commit signé et accepte les preuves renderer sur fixture IPC (`188acf`). Le candidat reste sur la branche de tâche jusqu’à la composition avec le daemon. La branche du jalon reste à `f50d3d8`. Aucun parcours natif Tauri ou TUI du raccord `ListRuns` n’a été qualifié.

Recette de reprise. Depuis `apps/gui-renderer`, Node 22.23.5 et verrou pnpm `ddab8f6e8acea9463dd3282453aed05be3cb45076bf57d93dee78e3c59b22bae`. Exécuter `prettier --check` sur les trois fichiers du diff, `tsc --noEmit`, `eslint --max-warnings 0 src/components/WorkflowRunPanel.tsx src/__tests__/workflowRun.test.tsx`, `vitest run src/__tests__/workflowRun.test.tsx --pool=threads --maxWorkers=1 --minWorkers=1` et `vite build --outDir <pack>/bundle`. Pour Vitest et Vite, le banc SMB RETEX-006 fournit esbuild-wasm 0.28.2 et Rollup WASM 4.68.5 avec le watcher facultatif écarté. Servir le bundle en boucle locale. Injecter le pont IPC de fixture avec un projet, deux pages, un curseur fourni par la première et les identités des tests Workflows. Ouvrir au clavier la seconde page et son run, observer `ListProjects`, `ListRuns`, `ListRuns` et `GetRun` dans cet ordre. Contrôler la portée, le curseur, la version du détail, l’absence de mutation et les mesures de focus, contraste et largeur ci-dessus. L’arbre d’accessibilité de Chrome doit contenir la liste et ses éléments natifs. Faire refuser une fois le curseur avec `ResyncRequired` puis actionner « Première page » et vérifier la lecture sans curseur.

ROOT vérifie les octets des huit chemins empruntés contre le candidat signé, restaure les quatre chemins M2 suivis et retire les quatre fichiers importés. Le renderer est propre sur `a4b5ed0` et l’index canonique est inchangé (`14614a`). Les deux revues ont rendu l’accès au pack, les trois sessions de contrôle sont terminées et le serveur est arrêté. L’inspection des ouvertures ne retourne aucun fichier du pack, avec un avertissement sur le montage Time Machine distinct (`2ae2c6`).

Après mise à jour du suivi, ROOT retire les 119 fichiers temporaires du chantier, soit 34 795 326 octets logiques et 34 869 248 octets alloués selon le système de fichiers. Le pack est absent sur disque et dans Git (`164c08`). Le candidat signé, les tests maintenus et la recette du journal restent disponibles. Aucun worktree créé.

## 23 novembre 2026 — Commande de publication d’une version de workflow

ROOT réserve `task/g0004-m3/workflow-publication-contract` depuis `f50d3d8`. Le checkout canonique reste à `a4b5ed0`. Le mandat couvre la demande IPC `PublishWorkflowVersion`, sa fixture et sa validation de schéma au regard de REQ-COMP-009 et T-F006-009. Les fichiers de travail sont propres sur ce périmètre. Le paquet de preuve est prévu sous `.claude/evidence/g0004-m3/workflow-publication-contract/20261123/`, avec ROOT seul écrivain et aucun nouveau checkout. Aucune entrée feature-inbox dans les autorités locales de cette base. Une publication de fixture ne vaut pas une publication durable observée.

Avant modification du schéma exact de `f50d3d8`, la commande sans `validation_report_id` est acceptée. L’oracle échoue avec `ValidationError not raised` (`5ab572`), puis passe sur le payload fermé (`ac7c11`). Les cinq cas couvrent le rapport et l’empreinte obligatoires, l’absence de champ réservé au writer, l’identifiant et les bornes, la première publication et la version précédente exacte (`c2b8d4`). La première publication utilise le numéro précédent 0. La borne de numéro retenue suit le `CreateRun` opérationnel. La correspondance du rapport et la comparaison transactionnelle restent des contrôles du serveur.

Les dix entrées du candidat sont indexées depuis `f50d3d8`. Le paquet de conception borné est exporté depuis l’arbre `9125558a074649fabbaf69f439a6e91f2eb83988` dans le pack de preuve (`a42cba`). Les dérivés M2 ne sont pas empruntés. Les seuls dérivés générés pour ce lot sont ceux du paquet M3.

Le premier passage du validateur relève que `payload_schema_ref` doit rester nul dans la projection de catalogue actuelle (`c3eecf`). ROOT conserve le lien entre le catalogue et le schéma via la source Markdown et corrige le seul champ concerné (`5d4305`). Les entrées de la suite restent identiques. Elle rend douze cas réussis, dont cinq nouveaux et les quatre régressions ListRuns (`a04af7`). `regen.py` produit 405 fichiers manifestés et 424 empreintes. Le validateur final couvre 27 schémas, 38 documents et 3 818 liens. Il sort à 0, zéro erreur et zéro avertissement (`dd37b8`). Digest du paquet `bfcc75f008e02fa2cabc1111b77a2acfd6fa34b5a7856ae473e36541028a1792`.

Le candidat signé est `072dfcba76342a72da256108c920636a72bf2c9b`, arbre `2b06789b22c4ed4a33453d8435bd83c08a5a91a6` (`6d9fb2`). ROOT compare les douze chemins modifiés aux entrées du paquet exact. Aucun diff sous `apps`, `crates`, les manifestes Cargo ni `.github`. ROOT reprend `/root/m2_profile_list_spec` (`01a20316-649d-73a2-874d-9e224d28b5c6`) et `/root/m2_profile_list_standards` (`01a20316-2d25-7b32-a45f-8c862944b81a`). Sol 6.1 high, même compte et parent `01a1ff0e-1688-78b2-8400-dc5d56cae11b`, checkout canonique en lecture seule. Spec vérifie les coordonnées, les règles de publication et le raccord avec CreateRun. Standards relit la propagation, le red et les reçus du paquet. ROOT garde le writer et le retrait du pack.

Standards accepte le candidat. Spec relève que `CreateRun` compare l’ID et la version contenus dans la définition. Le premier texte laissait publier au numéro suivant des octets portant encore l’ancien numéro. ROOT rend explicites la concordance du document validé et du numéro attribuable, la conservation des octets et le refus si la borne du consommateur est épuisée. Le compte des numéros attribués inclut les versions dépréciées et révoquées.

Le nouveau test fait d’abord échouer l’ancien exemple, `workflow.merge-only != workflow.fixture` (`39429b`). La fixture finale reprend l’ID, la version et l’empreinte SHA-256 des octets normalisés de merge-only (`589953`). Le même test valide la forme de `CreateRun` avec ces coordonnées. La suite rend 13 réussites (`54e935`), dont six sur la publication et quatre sur ListRuns. Le dossier exact de `fc90657865d726ca95f28a93252e966c9fd56337`, arbre `e91e1883b858eda4ffb074ec441b082ea9773182` (`e03554`), passe à zéro erreur et zéro avertissement (`abbdf3`). Le digest est `a73b639cc54e53ed7f1532e1c2934b188694d004f14887d0f7f45682c8651145`. Le dossier compte 405 entrées manifestées, 424 checksums, 27 schémas, 38 documents et 3 819 liens. Les deux revues acceptent le delta et rendent l’accès au pack. Le checkout revient à M2 avec les cinq chemins du correctif restitués (`7e5859`).

ROOT remet l’écriture Git à `/root/m2_integrator` (`01a203d2-7a8f-7332-bed3-834ab66e50e4`, Sol 6.1 medium, niveau standard, même compte et parent `01a1ff0e-1688-78b2-8400-dc5d56cae11b`). Mandat de fusion locale du seul `fc90657` dans `goal/g0004-m3@f50d3d8`, avec comparaison d’arbre et des preuves, puis retour à `goal/g0003-m2@a4b5ed0` et préservation du travail extérieur. Les deux refs ListRuns, les dérivés M2 et les stashes préexistants sont à préserver. ROOT détient le pack jusqu’à la libération de l’intégrateur.

Fusion locale `aef9f36212576d0835adb2f6fc26060abae2471e`, parents `f50d3d8` et `fc90657`. L’arbre est identique au candidat validé (`219398`, `f625cd`). L’intégrateur vérifie les douze empreintes et les reçus applicables. Les 61 empreintes et les 113 statuts du travail extérieur concordent. Le checkout revient à `goal/g0003-m2@a4b5ed0` avec index vide. La branche de tâche est retirée et les deux refs ListRuns restent au même SHA (`f4c875`). Le stash ciblé est retiré et le stash précédent `138cc225` rétabli. Le writer et l’accès au pack sont rendus.

Recette sur l’arbre intégré. Exporter le dossier de conception et les cibles de ses liens dans le pack du chantier, lancer `python3 -B tools/design-package/regen.py <paquet>`, puis `uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py <paquet>`. Dans le même export, lancer `uv run --offline --no-project --with jsonschema python -B -m unittest discover -s tools/design-package -v`. Le contrôle croisé vérifie la demande de publication et les coordonnées utilisables dans la demande `CreateRun`. L’essai IPC du writer, la concurrence, la relecture durable et l’absence de changement du run engagé restent ouverts.

À la clôture de cette tranche, le contrôle croisé rejoue un écart que le schéma seul laissait passer. Il matérialise le contrôle d’identité de RETEX-003 sur le passage des coordonnées entre publication et création du run. Les contrôles d’égalité dans le daemon gardent leur preuve distincte. Le dernier `lsof` retourne zéro descripteur du pack, avec un avertissement sur le montage Time Machine distinct (`7102c9`, `40124f`). Après mise à jour du suivi, ROOT retire le pack, 521 fichiers, 63 répertoires, 5 529 602 octets logiques et 5 778 432 octets alloués (`d9938f`). Absence physique et Git vérifiée. Aucun nouveau worktree.

## 23 novembre 2026 — préparation d’un run depuis Workflows

ROOT réserve `task/g0004-m3/prepare-run-renderer` sur `aef9f36`, propriétaire unique, checkout canonique `goal/g0003-m2@a4b5ed0`. L’état Git et les blobs des huit chemins renderer empruntés sont vérifiés avant écriture. Le candidat est indexé depuis M3 dans le pack `.claude/evidence/g0004-m3/prepare-run-renderer/renderer`. Aucun worktree créé. Inventaire feature-inbox réconcilié pour F005 et les rattachements pertinents existants.

La tranche couvre `PAR-WORKFLOWS-05` via le pont existant. Le projet, la mission et le digest de son manifeste accompagnent l’identifiant, le numéro et le digest d’une version publiée. Le formulaire accepte un prédécesseur facultatif. La commande crée une identité de run distincte de l’identité de requête. La confirmation exige une relecture du run opérationnel exact. La perte de reçu et la réponse d’une autre cible n’entraînent aucune nouvelle mutation. Depuis le résultat observé, le bouton « Consulter le run créé » ouvre le détail existant. Le démarrage reste une action explicite séparée. Les sélecteurs guidés de mission et de publication, les sources automatisation et la qualification des clients natifs restent ouverts.

Cycle TDD. Vitest 3.2.7 échoue sur le premier cas isolé avant l’implémentation, formulaire « Préparer un run » absent, 1 échec et 7 cas filtrés (`665987`). Node 22.23.5 sur SMB, distributions esbuild-wasm 0.28.2 et Rollup WASM 4.68.5 vérifiées par SHA-512, watcher fsevents écarté selon RETEX-006 (`f3b85a`, `69826c`). Le candidat signé `52ef7241fcfc7169c60d038a39b6548762a83026` a l’arbre `6d51c98545203ed5e3c335f8043fedf9a4558497`. Le reçu de scellement identifie les douze entrées principales (`3c8cc6`).

ROOT reprend les deux revues en lecture seule. Spec `/root/m2_settings_gui_spec` (`01a203ad-d8da-7561-892b-5d812d59d102`) vérifie le contrat F005, les refus et la relecture. Standards `/root/m2_settings_gui_standards` (`01a203ad-92ea-7600-ad99-3623a3b52ca2`) vérifie les règles renderer et les risques de concurrence et d’accessibilité dans le diff. Sol 6.1 high pour les deux, même compte que le parent natif `01a1ff0e-1688-78b2-8400-dc5d56cae11b`, checkout canonique et pack ci-dessus. ROOT reste writer jusqu’à remise, vérifie les résultats sur le candidat et clôt les ressources après le dernier consommateur.

Spec accepte le contrat du premier candidat. Standards constate que le contrôle focalisé disparaît quand la demande masque le formulaire et que le test du prédécesseur doit nommer T-F005-008. Chrome reproduit le focus rendu à `BODY` après création à 390 px. Prettier, TypeScript et Vite de ce candidat aboutissent. Lint et Vitest sont arrêtés sur l’ancien candidat à 16:31:48 UTC après 5 min 53 s, code 143, sans conclusion de test (`9225c0`, `88791c`). Le serveur et son port 56690 sont fermés (`258528`, `2711c3`).

Le candidat corrigé `6fc852264e15de8b89d9a23d132c728caeaf2fc3`, arbre `f85e1c6e63557deee25887fafd7295a3928e53f5`, ancre le focus et les annonces dans le suivi avant envoi ou relecture. Le prochain Tab mène à la consultation après succès, à la relecture en cas d’incertitude et aux champs après refus. Préparer un autre run remet le formulaire à zéro et rend le focus à son résumé. L’oracle du prédécesseur porte T-F005-008. Le test nominal vérifie le focus et le Tab. Les deux revues acceptent la correction et libèrent leurs accès. Les douze empreintes du candidat corrigé concordent (`364a92`).

Prettier, TypeScript et Vite passent sur les entrées corrigées (`7a3a3f`, `45d796`, `8d6f99`). Vite signale le seuil de taille du chunk, 905,59 kB. Chrome 157.0.8103.79 réussit dix parcours sur fixture IPC. Les huit couples thème/largeur couvrent 320, 390, 768 et 1 440 px, avec focus à 2 px, contraste de focus d’au moins 6,94:1, contraste des champs d’au moins 14,93:1 et aucun débordement. Ils vérifient une soumission suivie d’une relecture exacte. La version affichée provient de la projection, avec une clé de registre distincte de l’identifiant logique saisi. Les deux autres cas couvrent l’issue inconnue relue au clavier sans nouvelle mutation et le refus d’un prédécesseur. Le contrôle à 1 440 px vérifie l’ouverture du détail du bon run, avec démarrage encore explicite. Trois captures à 390 px contrôlent formulaire et résultat. Le serveur et son port 58134 sont fermés (`7fd185`, `73cce6`). Empreintes du reçu Chrome `bd00e6f49662e2e0cbd060ce27120cba0813339b2750c368d96ffddb22b391c9`, JS `58f8925b25b787b6ece9e75a73d175e2e5ef8666b2f0f7a494423d18da5cff3d` et CSS `346599a465560c199127658cfcdf6531c2601e021830599ec0c97d2213dc1458` (`07676e`).

Prévol M2 en parallèle à 16:30:13 UTC. La requête au socket Desktop expire à 5,011 s, curl 28, HTTP 000 et zéro octet reçu (`a5a6b6`). Les premiers essais F003 et ceux du moteur LM Studio sous Docker restent à exécuter.

ESLint strict termine à 0 et zéro avertissement sur `6fc8522` (`147013`). Vitest termine avec 10 réussites, zéro échec et zéro ignoré. Les trois nouveaux cas couvrent la préparation avec accès clavier au détail, l’isolement et la relecture d’une préparation incertaine, et le refus d’un prédécesseur (`024837`). Sur 384,82 s mesurées par Vitest, 253,22 s relèvent de la collecte, 88,40 s de l’initialisation et 6,40 s des tests. Les deux échantillons de processus montrent des ouvertures et vérifications de fichiers. Les deux contrôles aboutissent sur SMB. Vitest utilise le banc WASM. ROOT accepte les cinq contrôles à code 0 et les dix parcours Chrome sur le candidat, après comparaison des douze entrées testées aux blobs Git (`e6e9ab`).

Recette depuis `apps/gui-renderer`, Node 22.23.5 et verrou pnpm du commit. Lancer `prettier --check` sur les cinq chemins du diff, `tsc --noEmit` et `eslint --max-warnings 0` sur les quatre chemins TypeScript. Lancer `vitest run src/__tests__/workflowRun.test.tsx --pool=threads --maxWorkers=1 --minWorkers=1` et `vite build --outDir <pack>/bundle` avec le banc SMB RETEX-006. Servir ce bundle en boucle locale avec un pont de fixture qui retourne un projet Atlas et relie `CreateRun` et `GetRun` par l’UUID créé. Au clavier, ouvrir Workflows, choisir Atlas, ouvrir « Préparer un run », saisir les références de la fixture de test et soumettre. Attendre la relecture du run exact et la version observée. Vérifier le focus et la consultation explicite aux quatre largeurs et dans les deux thèmes. Simuler la perte du reçu et une première observation manquante, puis relire sans renvoi. Faire ensuite refuser un prédécesseur actif, vérifier la réédition au Tab et l’absence de lecture ou démarrage automatique. Ces contrôles couvrent le renderer sur fixture. Les parcours Tauri/daemon, la parité TUI et la découverte guidée des références restent à qualifier.

ROOT restitue les dix chemins dont les octets ont été vérifiés contre le candidat. Les cinq chemins M2 suivis retrouvent leurs blobs, les cinq imports sont retirés, le renderer et l’index M2 sont propres (`e6f159`). ROOT remet l’écriture Git à `/root/m2_integrator` (`01a203d2-7a8f-7332-bed3-834ab66e50e4`, Sol 6.1 medium, niveau standard, même compte et parent `01a1ff0e-1688-78b2-8400-dc5d56cae11b`). Fusion locale du seul `6fc8522` dans `goal/g0004-m3@aef9f36`, avec contrôle de l’arbre et des reçus du pack `renderer/final`. L’intégrateur préserve les refs ListRuns, toutes les sources extérieures, les dérivés et le stash existant pendant le retour à M2. ROOT conserve le pack jusqu’au retour du writer et à la vérification des consommateurs.

Fusion locale `167fcf95c7f0c1ba8bbb22c77bb6b09f5845955b`, parents `aef9f36` et `6fc8522`. L’arbre `f85e1c6e63557deee25887fafd7295a3928e53f5` est celui du candidat validé (`2e1111`). L’intégrateur relit les 12 empreintes, les cinq reçus à code 0, les dix tests Vitest et les dix parcours Chrome. Le checkout revient à `goal/g0003-m2@a4b5ed0` avec renderer propre et index vide. Les 61 empreintes et 113 statuts extérieurs sont identiques après retour. Le stash ciblé des dérivés est retiré et le stash initial `138cc225` rétabli. La ref de tâche intégrée est retirée sans force. Les deux refs ListRuns restent aux mêmes SHA (`549297`). L’intégrateur rend l’écriture Git et la lecture du pack. Les premiers essais F003 et LM Studio restent soumis au prévol Docker. Le compteur V1 est à 1 sur 8 et M2 à 13 sur 16.

Les deux revues, l’intégrateur et les bancs ont terminé. Le contrôle `lsof` ne voit aucun descripteur du pack, avec un avertissement sur le montage Time Machine distinct (`269824`). Fiche et index régénérés, ROOT retire le pack exact après relecture de son identité. Git et le disque confirment son absence. 92 fichiers, 45 répertoires, 33 881 840 octets logiques et 33 934 336 octets alloués ont été retirés (`3c8456`). Les tests maintenus et la recette ci-dessus restent disponibles. Aucun nouveau worktree.

## 24 novembre 2026 — Composition de la découverte et de la préparation des runs

ROOT reprend les deux candidats F005 existants sur `goal/g0004-m3@167fcf9`. Le test IPC `f952523` se compose par un arbre Git sans conflit. La ref `task/g0004-m3/list-runs-ipc-test` avance conditionnellement à `f5c87b9f32c0f8a1bebaacb1acb2eff8ba7edeca`. Les deux fichiers restent identiques à ceux du candidat relu. Le diff contre `167fcf9` touche uniquement `tests/t_f005_create_run_ipc.rs` et `tests/support/workflow_run_list.rs` du daemon, et `git diff --check` réussit. Le premier essai, toujours `not_run`, utilise dans Docker le filtre existant `cargo test --locked -p unleash-daemon --test t_f005_create_run_ipc list_runs::t_f005_001_discovers_project_runs_and_opens_the_pinned_version -- --exact`.

`/root/m3_run_path`, Codex1, Terra 6.1 ultra, parent ROOT `01a20c32-b785-7a43-a164-4e2b4beb5d33`, compose le renderer dans le pack `.claude/evidence/g0004-m3/list-runs-renderer/20261124-compose/`. La fusion du composant et de ses tests est automatique. La résolution CSS conserve les deux blocs de création et de liste, et le diff de l’arbre `8f0a10cadc914abf2c272582aadd608e9fc70ab7` porte trois fichiers et passe `git diff --check`. ROOT fige `453339a03f5dabed398a7b9c191ee2106fddaea6` par mise à jour conditionnelle de `task/g0004-m3/list-runs-renderer`. Les deux parents sont conservés. Le checkout M2, l’index normal et la branche du jalon restent sur leurs bases.

Les revues ciblent la coexistence des parcours. `/root/m3_composition_spec`, Terra 6.1 ultra, relève que la liste ouverte peut garder sa page vide après création confirmée et le statut « Préparé » après démarrage. Le détail est relu, la liste attend sa réouverture. Le test de régression reprend le même lot et vérifie la relecture de la page après confirmation, sans répéter les commandes. Les revues historiques s’appliquent à leurs arbres et le test de composition reste `not_run`. `/root/m3_composition_standards`, Sol 6.1 ultra, vérifie le delta en parallèle. Les deux axes sont rattachés au même parent Codex1 et à l’arbre figé.

Standards accepte la composition statique du composant et des styles. Le comportement clavier réel et les dimensions restent à examiner. `face2390f380f82dc058986d4314be7f5be883a9` ajoute uniquement le test ciblé de fraîcheur. Il conserve la liste ouverte, retarde les deux confirmations `GetRun` et vérifie les états « Préparé » puis « En cours » après chacune. Il exige des commandes uniques. Le diff test-only passe `git diff --check`. L’échec attendu est localisé à la recherche du run créé dans la liste. Le rouge reste à observer dans le banc Docker Node 22 avec le verrou pnpm de la branche.

Depuis `apps/gui-renderer`, filtre de reprise `pnpm exec vitest run src/__tests__/workflowRun.test.tsx -t 'actualise la liste ouverte après confirmation de création et de démarrage' --pool=threads --maxWorkers=1 --minWorkers=1`. La création, la pagination et la consultation sont toutes incluses dans le candidat. Qualifier ensuite la composition avant raccord Tauri et parité TUI.

### Premier essai de publication F006

`/root/m3_run_path`, Terra 6.1 ultra, a préparé le seul test `crates/unleash-daemon/tests/t_f006_publication_ipc.rs` sur `167fcf9`, avec un index Git privé dans `.claude/evidence/g0004-m3/f006-publication/20261124-tdd/`. Le test crée un projet sur le socket, puis présente la fixture canonique `PublishWorkflowVersion` sous la même clé d’idempotence avec une intention différente. Il exige `IdempotencyConflict` corrélé et relit le reçu initial complet.

Les deux revues du même parent Codex1, `/root/m3_composition_spec` (Terra 6.1 ultra) et `/root/m3_composition_standards` (Sol 6.1 ultra), ont examiné l’arbre `dfea8d8`. Spec vérifie l’oracle et situe le premier échec attendu à l’opération encore inconnue dans l’autorisation. Standards a fait retirer les deux attentes Clippy déjà couvertes par la configuration de tests. ROOT compare le delta à cette seule suppression et fige l’arbre `aa7d0a0ae3dd3cf732f70bb7d20ab3023d16786a` en `task/g0004-m3/publication-idempotency-ipc@bf4b4edc8025b31dbdbaab88f687582122265487`. `git diff --check` passe et l’index partagé reste vide.

Premier filtre dans Docker `cargo test --locked -p unleash-daemon --test t_f006_publication_ipc t_f006_009_publish_rejects_an_existing_command_id_with_different_intent -- --exact`. Compilation et test `not_run`. Le parcours nominal de T-F006-009 doit encore observer la concurrence, le rejeu du reçu de publication et la conservation de la version d’un run déjà engagé.

La lecture du nominal situe le premier raccord dans `CreateWorkflowDraft` depuis le texte exact, puis `ValidateWorkflowDraft` et `GetWorkflowValidation`. L’enveloppe de validation cible le rapport créé à la révision initiale. Le payload doit porter séparément la révision du brouillon à valider. Il reste à fermer la forme du texte borné, la référence du snapshot de catalogue et la réponse qui relie le rapport aux octets validés. `register_workflow_version` prépare les FK des versions déjà connues. Le compilateur et les routes du brouillon et du rapport restent à raccorder.

### Contrat de création et de lecture du brouillon manuel

ROOT fixe à 1 Mio UTF-8 la limite du texte inline décodé. Le pire échappement JSON reste sous le plafond de trame de 8 Mio. Le stockage garde le texte exact, y compris vide ou invalide. L’UUID de création est l’agrégat à révision initiale zéro, dans le projet explicite. La seconde source de création est une référence exacte de version selon `CreateRun`. La lecture manuelle restitue le texte, son hash, la révision et le watermark. Le contrôle de la borne d’octets relève du daemon. L’éligibilité d’une version source, sa filiation et la lecture des grosses sources via artefact restent ouvertes.

`/root/m3_run_path`, Terra 6.1 ultra, a préparé la première forme dans le pack `.claude/evidence/g0004-m3/f006-publication/20261124-draft-contract/`. Spec a accepté cette répartition. Standards, Sol 6.1 ultra, a détecté que le sous-schéma de réponse ne portait pas l’enveloppe commune et que les quatre fixtures n’étaient pas routées par le validateur. La première validation complète a rendu cinq erreurs sur le routage de `GetWorkflowDraft`. L’auteur corrige les trois chemins dans `8bdc673`. Standards confirme les deux corrections par lecture indépendante.

ROOT compose douze chemins documentaires et d’outillage sur `167fcf9`, arbre `6a8fc38db6fde7e2aa17ff9279e21d8fff3e6ce4`. L’export limité au dossier et aux références de liens contient les blobs relus. `regen.py` rend 409 fichiers, 428 empreintes et le digest `b6c5c363422a649755a8750305bc218fe4c650bcfd05b3dcaf5d5a5c60c0f11a`. `validate.py`, avec jsonschema hors ligne, rend 0 erreur et 0 avertissement, 27 schémas, 42 documents validés et 3 823 liens. `git diff --check` passe. La ref indépendante est `task/g0004-m3/workflow-draft-contract@de903571eda8947c0168a1d07d7653f51d923c80`.

Les huit cas Python de la première forme ont été exécutés sur le poste avant la correction. Ils portent sur l’ancien arbre. La suite corrigée doit être exécutée sous Docker avec Python et jsonschema, filtre `python -m unittest discover -s tools/design-package -p test_workflow_text_draft_contract.py`. Le test IPC `bf4b4ed` a sa propre branche et reste `not_run`. Le nominal demande ensuite le snapshot de catalogue, la projection du rapport et le raccord produit.

### Test IPC du brouillon et contrat de rapport

`/root/m3_run_path`, Terra 6.1 ultra, a préparé le test de T-F006-010 sur `de90357`, avec un index privé dans `.claude/evidence/g0004-m3/f006-publication/20261124-draft-ipc-test/`. Le test crée deux projets et un brouillon contenant des accents, des CRLF et une clé dupliquée. Il compare octets, digest, révision et watermark avant et après redémarrage. Il vérifie le refus depuis le second projet. Spec, Terra 6.1 ultra, et Standards, Sol 6.1 ultra, ont examiné le premier arbre indépendamment. Le test final exige `NotFoundOrHidden` pour le brouillon absent d’un projet autorisé et justifie les dérogations Clippy locales. ROOT fige `task/g0004-m3/workflow-draft-ipc-test@99512f80273d39b2a0fd24ee235cb67b23deab06`, arbre `596fe818b7ff82d88c79f748e9e6c3132aa51349`. Le premier refus attendu reste la commande de création absente du routage. Compilation et comportement sur socket restent `not_run`.

ROOT fixe la variante fermée du rapport de validation sur la même base, dans `.claude/evidence/g0004-m3/f006-publication/20261124-validation-report/`. Une référence de catalogue nulle fige le catalogue local applicable. Une référence fournie résout un manifeste autorisé par digest exact. Le rapport immuable lie le projet, la révision et les octets du brouillon, le catalogue et le compilateur. Le statut invalide porte des diagnostics durables. Le statut valide fournit le digest normalisé que la publication compare au rapport durable et à ses dépendances encore éligibles.

Le premier validateur relève un lien cassé, corrigé vers le profil canonique des opérations. La revue Spec de `cdec33b` accepte le raccord et les valeurs de la fixture. La revue Standards relève une projection de catalogue décalée et deux plafonds v1 que le schéma v1.2 laissait passer. ROOT synchronise les 17 descriptions des deux groupes touchés et impose au profil v1 au moins un agent simultané et zéro action simultanée. Les contre-cas Python sont ajoutés. Standards examine le delta et l’accepte. Le validateur statique ne couvrait pas la concordance des descriptions. Le test dédié préserve cette règle au prochain changement.

Le candidat `task/g0004-m3/workflow-validation-contract@bdaff490199cb2fff93e7b1989cb54647908b58c` a l’arbre `7f94a87a4bbb33c111a08c336758e2f6d34a3196`. `git diff --check` passe. `regen.py` génère 413 fichiers manifestés et 432 empreintes. Le validateur final (`../../../evidence/g0004-m3/f006-publication/20261124-validation-report/validate-reviewed.log`) vérifie 27 schémas, 46 documents et 3 834 liens, avec 0 erreur et 0 avertissement. La suite Python corrigée, les contrats du compilateur et le writer restent à qualifier.

Les deux tests Rust se composent sans conflit dans l’arbre reproductible `81ed21b7d75fbbbc6b66aa80489ce9917fda80d3`. Les blobs de test `ebcdb10` et `a1a5c9e` sont identiques aux refs d’origine. Le verrou Cargo `8de09f4` est identique à celui du banc F005. Après sa reprise, utiliser le même registre et target avec un export frais de l’arbre et une seule compilation. Le filtre `cargo test --locked --offline --no-fail-fast -p unleash-daemon --test t_f006_workflow_draft_ipc --test t_f006_publication_ipc` enregistre les deux résultats. Lancer aussi en Docker Python 3.12 et jsonschema sur `bdaff49` avec `python -m unittest discover -s tools/design-package -p 'test_workflow_*_contract.py' -v`. Le banc Docker reste indisponible au relevé Hector de 07:38 UTC. Les essais restent `not_run`.

L’archive commune `f006-first-two-tests.tar` est prête dans `.claude/evidence/g0004-m3/f006-publication/20261124-draft-ipc-test/`. Elle contient 15 063 040 octets, SHA-256 `708f4453eb198686d361f4448cb3cc7fbcd40ca2861c4995353d96ffb2fbc43d`. Le contrôle externe de l’archive et la comparaison de huit entrées aux blobs Git réussissent. Après le prévol commun et la confirmation de fin du dernier essai sur le banc, l’extraire avec `tar -m` dans un répertoire interne dédié. Vérifier `f006-first-two-sources.sha256` dans ce répertoire, puis lancer l’unique commande Cargo ci-dessus avec le cache compatible.

Pour T-F006-002 et T-F006-007, `bdaff49` expose déjà `unleash_protocol::parse_json_value_strict` pour les doublons et la syntaxe, ainsi que `canonicalize_to_vec` pour les octets JCS. Réutiliser ces opérations dans la validation après la lecture des octets exacts. Les diagnostics de document entier peuvent porter le pointeur vide prévu au contrat. La compilation doit encore établir ses limites, les types et les bornes de son profil avant de normaliser une définition valide.

### 24 novembre 2026 — Intégration documentaire du brouillon et du rapport F006

Deux revues indépendantes confirment le périmètre exact. Spec `/root/m3_composition_spec`, Terra 6.1 ultra, vérifie les opérations, les révisions et les exigences. Standards `/root/m3_composition_standards`, Sol 6.1 ultra, vérifie les variantes fermées, les huit fixtures, le routage et les dérivés. ROOT retient les 19 chemins documentaires et d’outillage de `bdaff490199cb2fff93e7b1989cb54647908b58c`, arbre `aca95609dd4ec7261d2352809804933a3113f4b2`. Les deux nouveaux fichiers de test Python conservent leurs blobs sur `bdaff49`. Les suites Python et socket de cette tranche restent `not_run`.

Le premier export a omis deux cibles de liens du suivi M2 et le validateur a rendu 13 erreurs. Reprise sur le même arbre avec les blobs suivis `e1e7bd0` et `1a4a373`. La régénération reproduit le manifest et les 432 empreintes à l’octet. Le validateur sort à 0 avec 0 erreur, 0 avertissement, 413 fichiers, 27 schémas, 46 documents et 3 834 liens. `git diff --check` réussit. Pour une prochaine validation sur export partiel, reprendre les cibles de liens suivies hors manifest. Reçu de validation (`../../../evidence/g0004-m3/f006-publication/20261124-documentary-integration/receipt.json`)

ROOT intègre `ff63b390a1a5d78c94d0409ef1f028b34b3654dc` dans `goal/g0004-m3` par le merge `966fa7dbee0ee61bc9a338d5b6b2432eccf114f5`, sur `167fcf9`. Le checkout M2 est toujours seul, à `a4b5ed0`, et son index est vide de changements préparés. La branche `task/g0004-m3/f006-documentary` a été supprimée par `git branch -d` après vérification de son ascendance dans M3. Sa ref est absente. Les branches candidates qui portent les tests restent utilisables. Reçu d’intégration (`../../../evidence/g0004-m3/f006-publication/20261124-documentary-integration/integration.json`)

### 24 novembre 2026 — Lecture des brouillons dérivés

`/root/m3_run_path`, Terra 6.1 ultra, établit la partie ouverte du contrat sur `966fa7d`. ROOT retient une référence d’artefact pour toutes les tailles de brouillon dérivé et la réponse inline existante pour le brouillon manuel. La création engage les octets exacts et la référence d’origine. Elle exige le droit de création et le droit de réutiliser la version dans le projet cible. Une version dépréciée encore autorisée peut être dérivée. Une version révoquée visible est refusée avec `DEFINITION_REVOKED`. L’édition conserve la filiation et produit le digest de la révision nouvelle. Chaque bloc de `ReadArtifact` réapplique la politique du brouillon et résout une révision exacte encore retenue.

Le premier arbre `cac2e78` passe le validateur documentaire. Spec `/root/m3_composition_spec`, Terra 6.1 ultra, constate que la contrainte de requête s’applique aussi aux références de rapport et demande de propager le parcours dans la parité. ROOT limite la garde à `kind=workflow_draft_revision`. Le catalogue relie `ReadArtifact` et PAR-WORKFLOWS-02 dans les deux sens et l’entrée de métadonnées Rust reprend cet ordre. Spec et Standards `/root/m3_composition_standards`, Sol 6.1 ultra, confirment le correctif `18a2951`. Les variantes de rapport, d’export et de contexte conservent leur contrat en cours de définition. La preuve finale contrôle la compatibilité de la référence de rapport et les refus de forme de la variante brouillon.

Le candidat `task/g0004-m3/workflow-derived-source-contract@5a883a8e1d9805b112c1a17c029223c032f84b3c` porte l’arbre `1627940fa0e6ffd9cd5bee028f76487877617b43`. Le dossier est régénéré avec 417 fichiers et 436 empreintes. Le validateur contrôle 27 schémas, 50 documents et 3 843 liens, avec 0 erreur et 0 avertissement. Les quatre nouvelles fixtures concordent avec la commande de création et les octets canoniques de la version. Les deux revues couvrent les entrées de la régénération et le delta Rust d’une ligne. Reçu final (`../../../evidence/g0004-m3/f006-publication/20261124-derived-source-contract/receipt-final.json`) · Branche du candidat (`../../../evidence/g0004-m3/f006-publication/20261124-derived-source-contract/candidate-ref.json`)

Le premier contrôle à exécuter sur cet arbre est `cargo test --locked --offline -p unleash-protocol --test test_operations_catalog` dans Docker. Il vérifie la bijection catalogue et Rust. Le test Rust, le raccord de `ReadArtifact` et les essais T-F006-010 sur le socket restent ouverts. La branche candidate est conservée pour la qualification, sans worktree rattaché.

Pour contrôler une variante ajoutée à une opération partagée, vérifier aussi une référence d’une autre famille. Ce contrôle a distingué le schéma final de la première version pourtant validée. Les deux index Git temporaires sont retirés après le scellement du candidat et la fin des revues. La ref et le reçu final donnent la révision des sources et le résultat exact du contrôle.

## 24 novembre 2026 — Clôture de la branche de brouillon supersédée

`de90357` est ancêtre des deux candidats conservés `bdaff49` et `99512f8`. Tous trois portent le blob `b18944aa24f8b9847ca42a250d1352bc3850dc40` pour le test Python du brouillon texte. Le nom de la branche supersédée n’apparaît que dans ce journal et aucun worktree ne l’utilise. Après rattachement à la branche descendante de validation, `git branch -d task/g0004-m3/workflow-draft-contract` termine à 0. Git signale que le checkout M2 diverge de cette cible de validation. Le registre confirme la disparition de la ref, la présence des deux descendants exacts et l’index partagé sans modification préparée. Les essais Docker des candidats restent `not_run`.

## 26 novembre 2026 — Reprise du raccord IPC de GLM

Le Clippy Docker sur `cf4536c9bc6c879e211b9ccab76d9da13ceb905d` termine à 101 avec 16 diagnostics dans `start_assignment_tests.rs`. ROOT confie ce seul fichier à `/root/m2_resumption`, Sol 6.1 ultra pour comparer les scénarios d’affectation des deux jalons. Les branches M2 `4558667`, `bd4df2897` et `9cf7923` contiennent des scénarios supplémentaires. Le portage cible donc les deux littéraux, les douze accès JSON et les deux attentes de lint du raccord M3. Les quatre tests et leurs 50 assertions sont conservés. Diagnostic Docker (`../../../evidence/g0004-m3/ipc-raccords-20261124/20261125-C-cf4536c.log#L77`)

ROOT fige `f9d4cb6f40bd1026261726be2c5a3c26bffe027e`. `git diff --check` rend 0 et la relecture statique ne relève aucun défaut. Dans le banc M3, exécuter d’abord `cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --tests --all-features -- -D warnings` via `bench.sh run`, puis reprendre le filtre IPC de découverte des runs. Ces deux contrôles restent `not_run` sur la nouvelle pointe.

Le rechargement historique de `m3dev` pointe sur `f4465ad03eaab92b4ae9faed161c06cdfce7d5c8`. La campagne B donne un succès IPC pour `ListRuns`, un succès IPC et trois succès Store pour le brouillon manuel avec texte UTF-8, refus hors projet et redémarrage. La campagne se termine à 101 sur d’autres étapes. Les deux fichiers de test du brouillon et `workflow_draft.rs` restent identiques sur `f9d4cb6`. Les raccords communs du daemon et du writer ont évolué depuis la campagne B. Les contrôles ciblés de la nouvelle pointe restent à exécuter. Rechargement (`../../../evidence/g0004-m3/ipc-raccords-20261124/20261125-B-resync-f4465ad.log`) · Sortie B (`../../../evidence/g0004-m3/ipc-raccords-20261124/20261125-B-f4465ad.log`)

Le plan K1 place la migration des brouillons en V023 à la composition, après la V022 de sauvegarde déjà présente dans `task/g0003-m2/backup-terminal@0690ad7`. L’essai de migration historique du brouillon porte sur V021 vers V022. La future transition doit couvrir les deux migrations en séquence. Le raccord `6b6da25` concerne la chaîne d’idempotence de publication. Le compilateur, la preuve de publication nominale et les oracles de concurrence restent ouverts. Plan M3 (`../../../evidence/g0000-v1/plans/20261125/M3-tranches.md`)

Les relecteurs indépendants Spec et Standards examinent `7affd06` et `6b6da25`. Ils convergent sur la garde du port Store de création de brouillon. Le digest et le reçu proviennent de l’enveloppe tandis que la transaction écrit le projet, l’identité et les octets préparés. Le raccord IPC produit ces données depuis la même entrée. Le writer doit vérifier leur concordance pour chaque appel. Les deux revues conservent ouverte la preuve du conflit d’idempotence de publication sur la pointe actuelle.

`/root/m3_run_path` reprend uniquement le test Store dans le worktree existant, Terra 6.1 ultra pour le portage de la fixture. ROOT fige `ef51421b6b5b05d9bf4d238044499e0327ad894a`. Les trois nouveaux cas exigent un refus sans brouillon ni reçu, puis l’engagement et le rejeu exacts. Les tests GLM sont conservés. `git diff --check` sort à 0. Premier filtre Docker sur `ef51421`, `cargo test --locked --offline -p unleash-store --test t_f006_workflow_draft t_f006_010_rejects_mutation`. Le même export `m3dev` sert au Clippy du daemon et au parcours de découverte F005. Ces contrôles restent `not_run`.

## 26 novembre — Validation des brouillons en IPC

Le rouge de publication sur `3743fa8` atteint l’assertion de conflit d’idempotence et termine à 101. Le transfert `m3dev` juste avant cet essai porte ce SHA. `6b6da25`, ancêtre de `ef51421`, raccorde ce chemin. La publication nominale renvoie encore `NotFound`. La validation durable, la lecture du rapport et la lecture de version restent des prérequis de la publication. Transfert (`../../../evidence/g0004-m3/ipc-raccords-20261124/20261125-resync-3743fa8.log`) · Sortie Docker du conflit (`../../../evidence/g0004-m3/ipc-raccords-20261124/20261125-r2-rouge-s3-publication.log`)

ROOT ajoute sur le worktree M3 un cas de T-F006-002 dans le test IPC des brouillons. `3f82445` crée le brouillon texte exact avec clé dupliquée et teste la validation depuis un catalogue local. Les deux revues relèvent que la lecture du rapport pouvait suffire avec un reçu resté `Accepted`. `fe26680203c45c26815730db4d2cf5fb0d28b2d8` exige le reçu durable `Completed`, sa référence `workflow-validation:<id>`, le watermark de la lecture ainsi que la référence fermée du catalogue. Il vérifie le rapport invalide, son lien au projet et aux octets du brouillon et le diagnostic `DuplicateKey` sur `/nom`. Le contrôle statique des fixtures confirme le hash du texte, les deux clés `/nom` et les trois références de commande et de lecture.

La revue Spec observe que le décodeur permissif du digest accepte aussi des formes exclues sur le socket. `8db087127cdb571b5e94ba1db8633843ae147168` exige la chaîne `sha256:` suivie de 64 chiffres hexadécimaux minuscules. `/root/m3_composition_spec` confirme la correction sur le delta final. Le delta des trois commits touche le seul fichier de test et `git diff --check` rend 0.

Après prévol du banc et transfert de `8db0871`, exécuter le filtre suivant. Le premier refus attendu se situe sur l’envoi de `ValidateWorkflowDraft`, absent de l’autorisation et du dispatch. La compilation et le résultat restent `not_run`. Les autres cas du corpus de T-F006-002, la publication concurrente et l’épinglage restent ouverts.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc \
    t_f006_002_duplicate_json_key_is_reported_against_exact_draft -- --exact
```

## 27 novembre — Premier témoin socket du brouillon dérivé

`/root/m3_run_path` (Terra 6.1 ultra) reprend le worktree `g0004-m3-ipc-raccords` au parent `8db087127cdb571b5e94ba1db8633843ae147168`. `c60b13f0806a6b8d75000b8ef088f73390dc5f0c` ajoute un seul cas de T-F006-010. Il demande une version absente dans un projet autorisé, exige `NotFoundOrHidden`, puis vérifie par `GetWorkflowDraft` que le brouillon n’a pas été créé. Le contrôle `git show --check` rend 0 et le checkout est propre.

`/root/m2_v021_spec` accepte ce périmètre. `/root/m2_v021_standards` relève un P3 sur `std::fs::set_permissions` dans le test asynchrone. Corriger ce seul appel avant le transfert. Le premier rouge attendu, `InvalidArgument`, se situe au décodage de la variante `workflow_version`. L’essai reste `not_run`. Le cas nominal de publication autorisée et la lecture des octets par blocs au-delà de 1 Mio restent ouverts. Le port d’amorçage `register_workflow_version` ne fournit pas la portée de publication requise par le témoin nominal.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc \
    t_f006_010_missing_workflow_version_refuses_draft_creation -- --exact
```

`/root/m3_run_path` reprend le seul appel de préparation et fige `7dcd98880b94d14efdd3b2a7a1c949386c4143e8`. `/root/m2_v021_standards` confirme que `tokio::fs::set_permissions(...).await` lève le P3 et que le daemon hérite de la feature Tokio `fs`. L’oracle conserve ses deux lectures. Le diff entre les deux commits touche un seul fichier, `git diff --check` rend 0 et le checkout est propre. Exécuter le filtre ci-dessus sur cette nouvelle pointe après le prévol Docker. Le rouge reste attendu et `not_run`.

## 27 novembre — Composition du contrat et du témoin F006

ROOT fusionne `7dcd988` et `5a883a8` dans le checkout existant `g0004-m3-ipc-raccords`. `task/g0004-m3/ipc-raccords@ec923ffc7cef71b69cd4c749b01ba342f9ba75ed` conserve leurs deux parents et l’arbre prédit `fae4d781f19703b9e8af60f2a72e4a266fc58a15`. Le delta reprend à l’octet les 17 chemins du contrat par rapport à `966fa7d`. Le blob du test socket reste `36a1f14d65b6065467ee3884d31d3a37877709bc`. Le seul changement Rust du contrat associe `ReadArtifact` à `PAR-WORKFLOWS-02`.

`/root/m3_composition_spec` confirme l’accord du refus `NotFoundOrHidden` et de la relecture du brouillon absent avec le contrat de référence exacte. `/root/m3_composition_standards` accepte le delta borné et l’identité du test. La régénération restitue le même arbre. Le validateur rend 0 erreur et 0 avertissement sur 417 fichiers, 436 empreintes, 27 schémas, 50 documents et 3 843 liens. Le checkout est propre. Reçu de composition (`../../../evidence/g0004-m3/f006-publication/20261127-derived-contract-composition/composition.json`)

Après coordination et prévol RETEX-004, transférer une seule fois `ec923ffc7cef71b69cd4c749b01ba342f9ba75ed` avec `bench.sh source` sous une étiquette neuve. Réutiliser ce répertoire avec `UNLEASH_BENCH_SOURCE_LABEL` pour chaque journal de `bench.sh cargo`. Conserver le SHA du transfert et le terminal de chaque étape. Les deux exécutables F006 utilisent le même appel avec `--no-fail-fast`, afin de conserver le résultat du cas de publication même si un cas de brouillon échoue. Les commandes ci-dessous sont celles du banc.

```sh
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft t_f006_010_rejects_mutation
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --tests --all-features -- -D warnings
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f005_create_run_ipc \
    list_runs::t_f005_001_discovers_project_runs_and_opens_the_pinned_version -- --exact
cargo +1.94.1 test --locked --offline -p unleash-daemon --no-fail-fast \
    --test t_f006_workflow_draft_ipc --test t_f006_publication_ipc -- --test-threads=1
cargo +1.94.1 test --locked --offline -p unleash-protocol --test test_operations_catalog
```

Le premier rouge de la source dérivée reste attendu au décodage, `InvalidArgument` avant l’assertion `NotFoundOrHidden`. Le test de validation doit atteindre l’appel `ValidateWorkflowDraft` avant de conclure sur son résultat. `/root/m3_run_path` constate que `workflow_versions` ne porte pas de portée de publication et que l’amorçage F005 laisse `registry_version_id=NULL`. Le cas nominal demande une version exacte autorisée pour le projet par un état durable, puis une lecture `ReadArtifact` comparant les octets. Les cas volumineux et la rétention suivent leurs propres oracles. Les cinq étapes du banc restent `not_run`. Préserver le parent contractuel jusqu’à l’intégration validée et la fin de ses consommateurs, dont M4.

### 27 novembre — Exécution du témoin de rapport IPC

En parallèle des deux correctifs M2, ROOT réutilise le banc M3
`a5ad94d1b963` sous Linux ARM64, réseau `none`. La source `m3dev` est
resynchronisée sur `ec923ffc7cef71b69cd4c749b01ba342f9ba75ed`. Le rendu
existant est réutilisé après comparaison du renderer, de Cargo et du
toolchain avec la source précédente `cf4536c`. Aucun nouveau checkout.
La fixture utilise une base et un socket propres à l'essai. ROOT lance le
filtre exact `t_f006_002_duplicate_json_key_is_reported_against_exact_draft`
sur `t_f006_workflow_draft_ipc`, sans réseau. Le résultat doit situer le
premier écart vers un reçu `Completed` et un rapport invalide lié aux octets
du brouillon. Journal de l'essai dans
`.claude/evidence/g0004-m3/f006-publication/20261127-ipc-validation`.

La fixture crée le brouillon et atteint `ValidateWorkflowDraft`.
L'assertion à la ligne 295 reçoit `InvalidArgument`, « Type de commande
inconnu ou non supporté ». Terminal 101, 0 réussite, 1 échec, 0 ignoré,
2 filtrés. Le rapport et le reçu de validation restent à raccorder.

### 27 novembre — Diagnostic DuplicateKey

`/root/m2_spec_c2` retrouve le port de brouillon à `ec923ff` et le
décodeur Harness intégré à `cfdbc0b`. Le premier ouvre les octets exacts
et leur révision. Le second détecte déjà le doublon, avec ligne et colonne.
Pour le rapport IPC, le diagnostic doit conserver le JSON Pointer de la
clé au moment du rejet. Un writer dédié au rapport doit réutiliser les
coordonnées du brouillon, sa révision et son digest, puis engager rapport
et reçu ensemble. V022 sauvegarde et V023 brouillon gardent leur ordre.

ROOT confie à `/root/m2_spec_c2` (Codex2, Sol 6.2 Max, parent `/root`) le
témoin test-first sur `task/g0004-m3/duplicate-key-pointer@cfdbc0b`.
Le checkout existant `.claude/worktrees/g0003-m2-forbidden-run` est
réutilisé. Sa branche d'origine `task/g0003-m2/forbidden-run@209ff08` est
conservée, et le WIP documentaire de `g0004-m3-ipc-raccords` reste en place.
Le test vérifie le pointeur à la racine, puis dans un tableau avec segments
échappés, en observant l'erreur publique du décodeur.

Sur `721fdf3616900d1dcab8fb2c546d812c2ac3758f`, le filtre ciblé observe
la chaîne vide pour la clé `nom`. Le terminal est 101, avec un échec et
21 cas filtrés. Le correctif `5f8336680a6750fd9a8643aca1794f53865f2346`
assemble les segments à la première clé dupliquée et conserve les positions
Serde. Le témoin figé retrouve `/nom` en (3, 7), puis
`/rows~1~0/1/a~0~1b` en (1, 33).

Le banc Docker Linux ARM64 `a5ad94d1b963`, réseau `none`, confirme sur
`5f83366` un résultat vert ciblé et 34 réussites dans la suite Harness
(22 + 6 + 6), sans échec ni test ignoré. Chaque commande a un terminal 0.

```sh
cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_002_ast_decodes_the_design_examples_strictly reports_exact_pointer_for_duplicate_json_keys -- --exact
cargo +1.94.1 test --locked --offline -p unleash-harness
cargo +1.94.1 fmt -p unleash-harness -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-harness --all-targets -- -D warnings
cargo +1.94.1 doc --locked --offline -p unleash-harness --no-deps
```

`/root/m2_standards_c2` relit le delta et les résultats et confirme le
premier doublon, l’échappement, les positions et la conservation des
autres gardes du parseur. ROOT intègre dans
`goal/g0004-m3@220810bd8fbaf54b048f14355977ca7c4bcb0fdc`.
L’arbre `1ab6c9783e7b9d5d92ec27987591de2b4b55a5c7` est identique à celui
du candidat testé. La persistance du rapport et l’appel IPC restent à
implémenter et à vérifier.

ROOT supprime sans force `task/g0004-m3/duplicate-key-pointer` après
contrôle de l’ascendance. La ref est absente et le checkout emprunté
est revenu propre à `task/g0003-m2/forbidden-run@209ff08`.
La recette et les résultats restent dans ce journal. Les huit journaux
bruts, soit 6 236 octets logiques, sont retirés après le dernier lecteur.
Le même banc M3 est réservé à la migration du brouillon.

### 27 novembre — Premier essai du décodeur de workflows

Dans le banc M3 `a5ad94d1b963` sous Linux ARM64, ROOT vérifie les écritures de prévol et transfère `task/g0004-m3/harness-socle@0e656a4b290776ff00823a23102d8f9935483228`. La commande `env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_002_ast_decodes_the_design_examples_strictly` rend 101 et le marqueur `__UNLEASH_BENCH_TERMINAL__ m3-harness-json 101`. Premier diagnostic `E0432` à la ligne 20 du test pour les types et la fonction de décodage absents de `ast`. Le module contient une seule ligne de documentation. Les cinq assertions applicatives attendent la compilation.

ROOT affecte le décodage pur à `/root/m3_ast_c2` (Codex2, Sol 6.2 Max, parent `/root`), seul écrivain du checkout existant `.claude/worktrees/g0004-m3-harness-socle`. L’incrément couvre la lecture structurée des profils v1, v1.1 et v1.2. Le test existant sert d’oracle sur cinq documents. ROOT vérifie le nouveau SHA dans le même banc et conserve T-F006-002 ouvert jusqu’au corpus d’entrées invalides et de bornes. Il garde la responsabilité de l’intégration et des retraits.


Le décodeur `7561c6cdae8990546431022ffa721ab9282a848f` compile. Le même filtre donne 4 réussites et 1 échec. Le cas `decodes_feature_workflow_on_profile_v1` retrouve les trois slots `developer`, `integrator` et `leader`. Le test ancien n’en attendait que deux. Le JSON de référence déclare le rôle fixe `role.mission.leader` version 1, utilisé dans `leader-check`. Le rapprochement du résultat et de la fixture identifie l’oracle incomplet. `7d07ce85f0af089d62b43083f4d89d88e71da7be` ajoute l’assertion sur ce slot et neuf cas de rejet. ROOT rejoue le filtre sur ce nouvel arbre. Spec examine les différences de forme JSON et les frontières par version avant acceptation.


### 27 novembre — Diagnostics du décodeur et limites des formes JSON

`7d07ce85f0af089d62b43083f4d89d88e71da7be` rend 14 succès. Les cinq documents sont lus sans effet. Les neuf rejets supplémentaires exercent la syntaxe, les doublons, la forme des champs, les profils et les limites de taille et de profondeur. ROOT conserve la version des documents d’exemple. Pour un oracle incomplet, le rapprochement des octets de la fixture et du premier résultat contradictoire détermine l’assertion à compléter. Le rôle `leader` fait désormais l’objet d’un oracle propre.

Spec (`/root/m2_spec_c2`) relève que Serde accepte des tags sous forme d’objet et des références positionnelles sous forme de tableau. Sur `35f3380e447439f30a8aafaacab287363f29eb3f`, les trois témoins attendent chacun un diagnostic de forme et sont rouges. `95e4adc4b085c6b6583d145d46abdaeeb4ccb9d5` rend 17 succès et Clippy 0. Spec accepte les tags sous forme de chaîne et les quatre références sous forme d’objet fermé. Le formatage résiduel de `Fields::tag` est corrigé dans `b3f0208d2969f080d2906f2c32a3ba27395218db`.

Le résultat numérique sur `3f210c33e38eef187d51f310ea909f6f73d45064` est 19 réussites, 2 échecs, zéro ignoré. Les versions `1.0` et `1e0` sont refusées au champ `/version` malgré leur valeur entière. Le schéma JSON impose le type `integer` et des bornes. Le témoin conserve les chiffres d’une fraction qui s’arrondirait en flottant. Les deux refus de fraction et de dépassement passent. `/root/m3_ast_c2` traite les lexèmes numériques de ce périmètre. ROOT attend les 21 assertions, Clippy et formatage avant revue. La compilation sémantique et le raccord à la publication restent ouverts.

### 27 novembre — Décodeur de workflows intégré à M3

Le décodeur strict des profils v1, v1.1 et v1.2 est intégré localement sur `goal/g0004-m3@17ea3c3aaa9f0b82e35a42e933eafe453f4521f5`.
Il limite le document à 8 Mio et 64 conteneurs JSON. Les 21 cas couvrent les cinq documents de
référence, la syntaxe, les doublons, les formes fermées, les limites et les entiers exacts.
`1.0` et `1e0` sont acceptés dans un champ entier de valeur 1. Les fractions significatives
et les valeurs au-delà de la plage sûre restent refusées. Lorsqu’une entrée comporte à la
fois de l’UTF-8 invalide et une erreur structurelle, le diagnostic de syntaxe peut arriver en premier.

ROOT a composé `8381362cd062738c8a783e2a614bff4dacd3d1ab` depuis `966fa7d` avec le contenu de la
crate sur `598cd556081763917d4fa1aa2214fd375a797819`, deux lignes dans
`Cargo.toml` et une entrée dans `Cargo.lock`. La revue Spec a vérifié le périmètre
et l’identité des cinq exemples. La revue Standards a accepté le calcul exact des
entiers sur `5abbbad`. Les deux hunks suivants de `598cd556` reprennent rustfmt.
Le diff de la crate et des cinq exemples entre cette source et la composition rend 0.
L’arbre de la fusion est identique à celui de la composition vérifiée.

Le 27 novembre, ROOT a lu les sorties du banc `a5ad94d1b963`, Linux ARM64 et réseau `none`,
sur la composition `8381362cd062738c8a783e2a614bff4dacd3d1ab`.

```sh
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-harness
env CARGO_BUILD_JOBS=2 cargo +1.94.1 clippy --locked --offline -p unleash-harness --all-targets --all-features -- -D warnings
env CARGO_BUILD_JOBS=2 RUSTDOCFLAGS=-Dwarnings cargo +1.94.1 doc --locked --offline -p unleash-harness --no-deps
cargo +1.94.1 fmt -p unleash-harness -- --check
```

Les quatre terminaux rendent 0. T-F006-002 compte 21 réussites, 0 échec et 0 ignoré sur ce
périmètre. La compilation sémantique, le contrat de rapport persistant et le parcours de
publication restent à qualifier. `AC-F006-002` demeure ouvert jusqu’au témoin du refus de
publication sur le chemin réel.

La branche source `task/g0004-m3/harness-socle@598cd556` conserve les témoins rouges
et 106 commits absents de la branche M3. ROOT garde la ref pour réconcilier cette
provenance avec la composition M2. La branche de transfert `task/g0004-m3/harness-integration`
est intégrée. ROOT a vérifié le checkout propre, puis retiré le worktree et la ref sans force.
Le chemin et l’entrée du registre Git sont absents. Le registre compte 23 worktrees.

Après inscription et vérification des résultats, ROOT a retiré la copie de source du banc
M3 (15 072 Kio selon `du -sk`) et les 28 journaux de ce lot (54 911 octets logiques).
La copie et le pack sont absents. Le volume de compilation est partagé avec les autres consommateurs.

### 27 novembre — Références du compilateur et lecture du run épinglé

ROOT affecte deux travaux indépendants sur Codex2, avec validation dans les bancs
Docker du projet. Le premier implémente l’étape de symboles F006 du compilateur.
Le second qualifie la lecture de runs paginée par le client Rust.

| Travail | Périmètre et résultat | Responsable et checkout |
| --- | --- | --- |
| T-F006-003 · Références locales | Refuser les IDs répétés, bindings locaux absents et nœuds inexistants dans une référence de résultat. Rendre les diagnostics ordonnés avec des pointeurs JSON. Accepter une liaison tardive complète à cette étape. | `/root/m3_ast_c2`, Codex2, Sol 6.2 Max, parent `/root`, seul écrivain sur `task/g0004-m3/workflow-references` à partir de `17ea3c3` dans `.claude/worktrees/g0003-m2-settings-policy`. |
| T-F005-001 · Client | Paginer les runs du projet, ouvrir le run v1 malgré une publication v2 ultérieure et distinguer l’erreur typée du projet hors fixture. | `/root/m2_standards_c2`, Codex2, Sol 6.2 Max, parent `/root`. Relecture sur `task/g0004-m3/client-workflows@568d08a` dans `.claude/worktrees/g0004-m3-client-workflows` pendant le premier passage ROOT. [Preuve acceptée](#27-novembre--client-et-contrat-listruns-intégrés). |

ROOT exécute le premier rouge du compilateur avant implémentation et le test existant
du client sur sa fixture locale. Les tâches partagent le cache via le verrou du banc.
Les contrôles de catalogue, de dominance et de publication F006 restent distincts.
Après les revues et l’intégration éventuelle, ROOT rend les checkouts à leurs chantiers
et ferme les références et preuves arrivées en fin d’usage.

Le banc Linux ARM64 `50b2c027319d` confirme le prévol et transfère
`568d08a6adede0553c5a7674734d00a39d2653dd`. Le filtre
`cargo +1.94.1 test --locked --offline -p unleash-client --test t_f005_001_client_lists_and_opens_the_pinned_run`
rend `client-pinned-run 101` avant les assertions. E0432 porte sur les exports
`GetRunPayload`, `RunCoverageStatus`, `RunPageRequest` et `RunPurpose`.
E0599 constate l’absence de `list_runs` et `get_run`. E0308 pointe le retour `usize` de
`read_exact` dans la fixture. La correction est affectée à `/root/m2_standards_c2` dans
le même checkout. ROOT conserve l’oracle de pagination et de lecture épinglée.

Le 27 novembre, le filtre T-F006-003 sur `4e72a1e42c5cb95214d9a2f387a5999283cba866`
compilait et rendait 0 réussite, 1 échec, 0 ignoré. L’assertion attend le doublon
à `/body/steps/1/id` et reçoit une liste vide. Le banc rend `f006-references-red 101`.
ROOT transmet le rouge au rédacteur pour la suite. La relecture Spec de `17ea3c3`
confirme le parcours complet des gardes, les entrées de type chemin et le parcours
des nœuds enfant de `for_each`. Les valeurs littérales restent des données.

### 27 novembre — Cohérence des brouillons dans le Store

ROOT exécute sur `ec923ffc7cef71b69cd4c749b01ba342f9ba75ed` le filtre
`cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft t_f006_010_rejects_mutation`.
Dans le banc Linux ARM64 `6ab5752eb664`, la suite atteint les assertions et rend
0 réussite, 3 échecs, 0 ignoré et 3 filtrés. Le Store engageait le reçu alors que
les données de la fixture divergeaient. Les trois oracles couvrent le projet,
l’identité et les octets du brouillon.

ROOT réserve le checkout propre `.claude/worktrees/g0003-m2-dependency-advisories`
pour `task/g0004-m3/draft-store-consistency` à partir de `ec923ff`. La ref du
chantier de dépendances à `a176e7a` reste disponible. Le checkout IPC contient des
modifications documentaires. ROOT garde la correction dans les seuls modules
Store et utilisera le même banc pour relire les six témoins de conservation et de
rejeu. Le retrait de la copie et le retour au chantier de dépendances suivent la
revue et la validation. La composition V022/V023 conserve sa propre gate.

Le correctif `468e5c69f1074ccfcf61484d1982dcb36ad58f90` vérifie l’identité du
brouillon, le projet et le texte contre la commande décodée avant de chercher ou
d’engager un reçu. La revue indépendante de `/root/m2_spec_c2` (Codex2, Sol 6.2 Max,
parent `/root`) accepte le delta, l’atomicité et le maintien du rejeu.
Les six tests et Clippy passent sur ce SHA. Trois écarts de formatage présents
dans les modules et le témoin sont repris dans `042d9ec5b6acb64de1c5f5db02067b349b18957f`.

```sh
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft
env CARGO_BUILD_JOBS=2 cargo +1.94.1 clippy --locked --offline -p unleash-store --test t_f006_workflow_draft -- -D warnings
cargo +1.94.1 fmt -p unleash-store -- --check
```

ROOT vérifie les trois terminaux à 0 sur `042d9ec5b6acb64de1c5f5db02067b349b18957f` dans le banc
`6ab5752eb664`. Six réussites, zéro échec et zéro ignoré. Les trois anciennes
divergences sont refusées sans brouillon ni reçu. Le cas nominal conserve
le texte exact après lecture, rejeu et redémarrage du Store. Le témoin de
migration porte sur V021 vers la migration de brouillon actuellement numérotée
V022 dans ce candidat. La composition K1 doit qualifier V022 de sauvegarde
puis V023 de brouillon avant intégration dans le jalon.

Le checkout réutilisé est revenu propre sur le chantier de dépendances
`a176e7a`. ROOT retire la copie Docker mesurée à 15 012 Kio et les sept
journaux examinés (10 047 octets logiques). La ref `042d9ec` reste disponible
en attendant la composition des migrations.


La revue K1 compare `4ac696c` et `042d9ec`. Les entrées V001 à V021 et leurs SQL
sont identiques. Sur `4ac696c`, V022 reste la migration de sauvegarde.
Le SQL du brouillon reprend le blob `efdd0dfd` sous V023. Le scénario M2 fixe
son plafond à 22 pour conserver son oracle indépendamment de la V023.
Le scénario M3 part d’une fixture V021 avec sauvegarde vérifiée, applique V022
puis V023, vérifie noms, checksums et sauvegarde associée, puis relit les octets
du brouillon. Les ports Store et protocole du brouillon sont requis sur cette
composition. Les migrations combinées restent `not_run`.

### 27 novembre — Références locales intégrées

Le 27 novembre, ROOT intègre sur `goal/g0004-m3@0a64584eebc53e5018099a57126e211195d558c4` la première passe
de références F006. L’arbre intégré est identique à celui de la remise
`e8710ff1c3880e122b9395985231a63ac4e73240`. La revue Spec est favorable sur `a8ea53e`.
Le dernier delta reprend les deux seuls hunks de rustfmt. ROOT accepte le
diagnostic localisé, les parcours des trois profils et l’ordre déterministe.

```sh
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-harness
env CARGO_BUILD_JOBS=2 cargo +1.94.1 clippy --locked --offline -p unleash-harness --all-targets --all-features -- -D warnings
env CARGO_BUILD_JOBS=2 RUSTDOCFLAGS=-Dwarnings cargo +1.94.1 doc --locked --offline -p unleash-harness --no-deps
cargo +1.94.1 fmt -p unleash-harness -- --check
```

Sur `e8710ff1c3880e122b9395985231a63ac4e73240`, le banc Linux ARM64 `a5ad94d1b963` donne
quatre terminaux à 0, 21 réussites du décodeur et 6 de la nouvelle passe.
Aucun échec ni ignoré. Les cas couvrent l’unicité, les slots locaux, les
gardes, les chemins d’action, les pointeurs échappés et les nœuds
d’itération. La dominance et la résolution contre les ressources versionnées
restent ouvertes pour AC-F006-003 et AC-F006-004.

La branche `task/g0004-m3/workflow-references` a été retirée après fusion.
Le checkout réutilisé est revenu propre sur la composition M2.
La copie Docker a été retirée (15 092 Kio selon `du -sk`) ainsi que les
neuf journaux résumés (9 458 octets logiques), après leurs derniers lecteurs.

### 27 novembre — Composition client et contrat ListRuns

`/root/m2_standards_c2` livre `task/g0004-m3/client-workflows@2f551e8` après les
rouges documentés. Sur le banc `50b2c027319d`, le test ciblé donne 1 réussite,
0 échec et 0 ignoré, Clippy et formatage à 0. Le témoin vérifie deux pages,
l’ouverture du run déjà engagé sur v1, le digest, le watermark et le retour
typé d’une lecture hors projet de la fixture.

ROOT compose `deeba11` sur `0a64584` dans le même checkout libéré.
Le delta réunit le client et son témoin, les DTO et le témoin de contrat
`ListRuns`, avec leurs seuls réexports supplémentaires.
Les schémas et exemples `ListRuns` du jalon sont identiques à ceux du candidat source.
Les deux tests wire et le test client rendent 0. Le Clippy client et le formatage
rendent 0. Le Clippy du test wire relève deux arguments transmis par valeur
dans l’assembleur de fixture. ROOT passe ces deux arguments par emprunt et
rejoue les contrôles. Le producteur Store et daemon `ListRuns` reste un lot distinct.

La revue suspend la fusion F005. Sur `deeba11`, le DTO Rust acceptait
l’absence de `next_cursor` comme une page finale et ne vérifiait pas les
bornes de la page. Le contrat existant exige le champ, un curseur nul en fin
de liste et la forme bornée du curseur et des entrées. Les trois cas nominaux,
Clippy et formatage passent sur `f4e4ddb`. Ils ne prouvent pas ce rejet.

ROOT rend le checkout `.claude/worktrees/g0004-m3-client-workflows` sur
`task/g0004-m3/client-run-contract@f4e4ddb` à `/root/m2_standards_c2`.
Mandat Codex2, Sol 6.2 Max, parent `/root`, un écrivain pour
`unleash-protocol/src/workflow_run.rs` et `t_f005_run_list_contract.rs`.
Les entrées et critères proviennent des réponses ListRuns du dossier.
ROOT vérifie le rouge du DTO puis les bornes et relectures en Docker.

Le commit `e9b475b93f61642e14ae2e4f406ec590bab9d0fd` ajoute deux tests avant
la correction. Le banc lit ce SHA puis exécute le contrat `t_f005_run_list_contract`.
Trois réussites, un échec, zéro ignoré et terminal `f005-wire-red 101`.
L’échec énumère dix formes exclues par le schéma et acceptées par le DTO.
Les pages valides aux bornes réussissent déjà. ROOT communique ce rouge
au rédacteur pour appliquer le contrôle de désérialisation.

Sur `71caf0f2a3e3f073442dcff24d0f6a2243febbfb`, les quatre tests du
contrat, le test client, les deux Clippy ciblés et rustdoc passent.
Le formatage relève trois hunks, traités en `97f6556`. Spec identifie
une autre forme hors contrat que Serde accepte. Le témoin seul
`fff54452c17155ef0b0ad7c6e7f8c11fa59f3973` donne quatre réussites,
un échec et zéro ignoré sur `t_f005_run_list_contract`. Le terminal
`f005-object-red 101` confirme le rouge aux trois niveaux
`/result`, `/result/items/0` et `/result/coverage`.

### 27 novembre — Qualification du producteur ListRuns

ROOT qualifie la pagination et la version engagée sur le producteur
`task/g0004-m3/ipc-raccords@ec923ffc7cef71b69cd4c749b01ba342f9ba75ed`.
Le banc `6ab5752eb664` reçoit cet arbre sous `m3-f005-producer-ec923ff-c2`.
Les deux filtres ci-dessous démarrent une base SQLite synthétique et, pour
le second, le daemon et son client sur un socket local à la fixture.
Les écritures restent dans les répertoires temporaires du conteneur, avec
réseau Docker `none`. Le test compare les pages ordonnées, leur fin et la
même version engagée après passage du catalogue à v2. Le résultat attendu
est un seul succès, zéro échec par filtre, avec SHA et terminal du banc.

```sh
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-store \
    --test t_f005_run_list t_f005_001_pages_follow_ascending_runs_and_keep_the_engaged_version -- --exact
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-daemon \
    --test t_f005_create_run_ipc list_runs::t_f005_001_discovers_project_runs_and_opens_the_pinned_version -- --exact
```

Preuves actives dans `.claude/evidence/g0004-m3/20261127-listruns-producer-codex2`.
`/root/m3_ast_c2`, Codex2, parent `/root`, examine en lecture seule les
commits et dépendances à porter. ROOT reste l’intégrateur, avec une
qualification propre attendue sur l’arbre du jalon.

Le banc confirme le SHA sur les deux étapes. `producer-store` donne
une réussite, zéro échec, zéro ignoré, deux cas filtrés, terminal 0.
`producer-daemon` termine à 101 à la compilation. Tauri exige
`apps/gui-renderer/dist`, absent du transfert Git, avant d’atteindre le test.
Le renderer du producteur et celui du jalon sont identiques dans Git.
ROOT lance la préparation du renderer du même arbre avant de reprendre le
filtre. Node 22.23.5, pnpm 10.34.9 et le store local `/opt/pnpm-store` sont
présents dans le banc.

```sh
pnpm --dir apps/gui-renderer install --frozen-lockfile --offline --store-dir /opt/pnpm-store
pnpm --dir apps/gui-renderer build
```

`/root/m3_ast_c2` identifie les sept chemins du port F005 à partir de
`966fa7d`. Prendre les hunks `auth.rs`, `ipc.rs` et `store.rs` de `2af1f38`,
la projection `workflow_run_projection.rs` et les trois chemins de fixture
de `ec923ff`. Le port réutilise les DTO déjà intégrés et garde les hunks de
brouillon et publication sur leur branche source. Les douze modifications
documentaires du checkout IPC y restent conservées. Le témoin socket doit
encore comparer explicitement les six champs communs entre détail et résumé.

L’installation locale et le build du renderer rendent 0. Le transfert reste
`ec923ffc7cef71b69cd4c749b01ba342f9ba75ed`. Le même filtre daemon donne une
réussite, zéro échec, zéro ignoré, neuf cas filtrés et le terminal
`producer-daemon-with-renderer 0`. Le run préparé sur v1 est retrouvé dans
la liste après l’ajout de v2. Le corps du détail est identique avant et après
cette préparation de la fixture. Ce résultat qualifie le candidat source.
La comparaison explicite du détail à l’entrée et les essais après port sur
`0929478` restent ouverts. La source du banc et son renderer reconstruit
sont disponibles pour cette composition tant que les fichiers renderer
restent identiques.

### 27 novembre — Client et contrat ListRuns intégrés

`/root/m2_standards_c2` livre le décodage par objets en `80c40a6`.
`/root/m2_spec_c2` rend GO statique après examen des champs fermés, du
curseur requis nullable, des bornes et de la sérialisation. Sur ce SHA, cinq
tests du contrat et le test client passent. Clippy client et rustdoc rendent
0. Clippy protocole relève trois indexations du témoin et le formatage une
assertion. ROOT corrige le seul fichier de test en
`4bd4e101159716840e0c536b49373d3bb223ddd8`.

Le banc Linux ARM64 `50b2c027319d` confirme le SHA puis les terminaux 0
de `f005-accept-contract`, `f005-accept-clippy` et `f005-accept-fmt`.
Les cinq cas de protocole réussissent, zéro échec et zéro ignoré.
Les sources du client et des DTO sont identiques à `80c40a6`.
Le dossier identique au candidat relu passe avec 413 fichiers, 432 empreintes,
27 schémas, 46 documents et 3 834 liens, zéro erreur et zéro avertissement.

```sh
cargo +1.94.1 test --locked --offline -p unleash-protocol --test t_f005_run_list_contract
cargo +1.94.1 test --locked --offline -p unleash-client --test t_f005_001_client_lists_and_opens_the_pinned_run
cargo +1.94.1 clippy --locked --offline -p unleash-protocol --test t_f005_run_list_contract -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-client --test t_f005_001_client_lists_and_opens_the_pinned_run -- -D warnings
cargo +1.94.1 fmt -p unleash-client -p unleash-protocol -- --check
RUSTDOCFLAGS=-Dwarnings cargo +1.94.1 doc --locked --offline -p unleash-client -p unleash-protocol --no-deps
```

ROOT fusionne sur `goal/g0004-m3@09294786fd070251c3edcbac7ad142cd11e379f7`.
L’arbre de fusion `91cb56a4f8efed5c2338a38dc1a020e41a9b7c04` est identique
au candidat accepté. Le daemon et le Store gardent la qualification du
producteur, les clients natifs leurs essais de raccord.

ROOT retire la copie Docker du client après le dernier consommateur.
Le retrait vérifié concerne 15 144 Kio mesurés par `du -sk`. Le pack
d’essais accepté est retiré après consolidation de la recette ci-dessus.
Les 34 journaux représentaient 41 776 octets logiques.

Après libération du writer et vérification du checkout propre, ROOT retire
`.claude/worktrees/g0004-m3-client-workflows`. Le chemin et l’entrée Git
sont absents et le registre compte 22 worktrees, checkout principal inclus.
`task/g0004-m3/client-run-contract` est supprimée avec `git branch -d` après
vérification de son ascendance dans le jalon. La ref historique
`task/g0004-m3/client-workflows` garde 22 commits propres, dont des raccords
M3 encore ouverts. Sa réconciliation précède son retrait.

### 27 novembre — Composition V022/V023 du brouillon

ROOT réutilise le checkout propre `.claude/worktrees/g0003-m2-settings-policy`.
`task/g0004-m3/draft-migration-k1` part de `task/g0003-m2/compose-dev@4ac696c`.
`/root/m2_standards_c2`, Codex2 Sol 6.2 Max, parent `/root`, possède
seul les fichiers Store et protocole nécessaires au port du brouillon
`042d9ec`. Les deux branches sources et le WIP documentaire IPC sont conservés.

La fixture démarre en V021 avec une sauvegarde locale vérifiée. Le premier
témoin atteint le registre des migrations et attend V022 et V023 avec les
sommes de contrôle attendues. ROOT l’exécute dans Docker Linux ARM64,
réseau `none`, sur SQLite et répertoires temporaires du conteneur. La passe
suivante reprend les octets SQL de V023, conserve l’oracle V022 borné à 22
et vérifie les brouillons, reçus et relecture UTF-8. Aucun accès aux données
existantes du poste. Les commandes exactes du témoin dépendent de sa remise.
Le checkout revient à `compose-dev` après qualification et dernier
consommateur. L’intégration garde sa décision de composition M2/M3.

Sur le commit témoin `a9d6d7251d9987aa560b68c6c00cc1716cd1c5d2` le banc
`a5ad94d1b963` exécute
`cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_005_migrations migration_v021_to_current_records_backup_and_draft_migrations -- --exact`.
Le test atteint l’assertion à la ligne 822, une exécution et un échec,
terminal `m3-k1-migration-red 101`. V022 est enregistrée avec la sauvegarde
V021 du test, V023 manque. ROOT remet ce résultat avant le port du produit.

Sur `6ca30d2cd1de57bbad33e990e2299cadb0cdd570`, ROOT accepte la
contre-revue Spec de `/root/m2_spec_c2`, les sept tests de migration et les
six tests de brouillon, tous réussis sous Docker Linux ARM64. Les deux
suites ont zéro échec et zéro ignoré. Les quatre terminaux du banc sont à
0. La V022 conserve le blob `1c927046`. La V023 réutilise le blob
`efdd0dfd` avec le nom distinct `v023_workflow_drafts`. La base issue
de V021 conserve les checksums antérieurs et lie les deux migrations à la
sauvegarde vérifiée. Le test de brouillon rejoue le reçu et relit les octets
UTF-8 exacts après redémarrage de la base migrée.

```sh
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_005_migrations
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft
cargo +1.94.1 clippy --locked --offline -p unleash-store --test t_f002_005_migrations --test t_f006_workflow_draft -- -D warnings
cargo +1.94.1 fmt -p unleash-store -p unleash-protocol -- --check
```

Le port qualifié est sur la base du candidat M2 `4ac696c`. Le jalon M3
doit composer avec la même V022. Les bases expérimentales portant l’ancien
DDL de brouillon sous V022 ont un checksum différent et gardent leur état.
La preuve actuelle couvre Store et migrations. Le raccord daemon reste ouvert.

Le checkout est rendu propre à `task/g0003-m2/compose-dev@4ac696c`.
Le candidat `task/g0004-m3/draft-migration-k1` reste disponible. ROOT
retire après acceptation sa copie Docker de 15 412 Kio (`du -sk`) et
ses cinq journaux (5 565 octets logiques). Le cache partagé reste en usage.

Sur `goal/g0004-m3@220810b`, `/root/m2_spec_c2` vérifie que les SQL
jusqu'à V021 sont identiques au candidat Store. La V022 retenue a le
blob `1c92704692c6beabfbda0b8243795339a943601a` et nécessite le lecteur
des dispositions `policy_changed` et `preflight_failed`. ROOT affecte
au même agent (Codex2, Sol 6.2 Max, parent `/root`) le checkout
`.claude/worktrees/g0003-m2-forbidden-run` sur
`task/g0004-m3/workflow-draft-store@220810b`. Écriture exclusive dans
`migrations.rs`, le SQL V022, `backup_requests.rs` et le témoin de
migration. La branche `forbidden-run@209ff08` et le WIP documentaire
de l'autre checkout restent conservés. ROOT exécute le même filtre
`migration_v021_to_current_records_backup_and_draft_migrations`
sur le candidat avec V022, dans Docker sur SQLite jetable. Le port
V023 et les tests de brouillon suivent le rouge observé.

Le prérequis `cf5dae2a6ec224050851067f6416537fdd83c302` conserve les
octets de V022. Le témoin seul `9f10702e125a92b9def8b2a66892bdd46d27c1d9`
compile la bibliothèque Store puis donne E0609 dans le test de
migration, ligne 303. `SettingsRecord.model_policy_versions` vient de
la composition M2 et n'existe pas dans la projection M3. Aucun cas
métier n'a tourné. ROOT renvoie la seule assertion de fixture V020
à l'auteur, avec préservation du contrôle de non-écriture et de
l'oracle V023 figé.

Sur `7896cb48283655ac086fbdacaed7e1f7ad1e3ab6`, le témoin de
compatibilité V020 lit le schéma de la fixture et maintient les
assertions de non-écriture. Le filtre V023 inchangé atteint la ligne
825. V022 est appliquée avec la sauvegarde vérifiée, V023 manque.
Terminal 101, un échec, 0 ignoré, 6 filtrés. ROOT confie le port
vert à `/root/m2_spec_c2` dans le même checkout, sans changer le
banc, le témoin, les octets V022 ni le WIP d'autres branches.

Sur `eadb02d5a525e8e219fc0857f40727413c1421c3`, le port M3 conserve
la V022 qualifiée et reprend le blob V023
`efdd0dfd51fdadc82fa078c72c53fcb6959710e4`. Le module de brouillon et
la fixture UTF-8 reprennent ceux de `6ca30d2`. Le banc Linux ARM64
`a5ad94d1b963`, réseau `none`, exécute ces commandes, chacune avec
terminal 0. Sept cas de migration et six de brouillon passent, sans
échec ni ignoré. La V021 de la fixture garde ses checksums. La
sauvegarde vérifiée couvre V022 puis V023. Au rejeu et après
redémarrage, le reçu et les octets UTF-8 du brouillon correspondent.

```sh
cargo +1.94.1 test --locked --offline --no-fail-fast -p unleash-store --test t_f002_005_migrations --test t_f006_workflow_draft
cargo +1.94.1 fmt -p unleash-store -p unleash-protocol -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-store --test t_f002_005_migrations --test t_f006_workflow_draft -- -D warnings
```

`/root/m2_standards_c2` confirme les blobs, le catalogue, les
modules repris, la préservation de `ListRuns` et les résultats.
ROOT intègre sur `goal/g0004-m3@9bac747466cc9599dee7713f084139732f2d4a15`,
arbre `1c4a898e4fcfda562a2ff048e5f19aae51e3d0fa` identique au candidat
testé. La conservation du brouillon est qualifiée au niveau Store.
La création, la sauvegarde et la lecture par le daemon et le rapport
de validation attendent leur raccordage sur cette base.

ROOT clôt la branche `task/g0004-m3/workflow-draft-store` après
vérification de son ascendance et de l'absence de travaux uniques.
La ref est absente et le checkout a retrouvé proprement
`task/g0003-m2/forbidden-run@209ff08`. Huit journaux devenus inutiles
sont retirés, soit 6 257 octets logiques. Le banc M3 reste utilisé pour
les prochains témoins sur le socket. `/root/m2_spec_c2` relève en
lecture seule les changements IPC réutilisables depuis `ec923ff`,
sans créer de checkout ni intervenir sur le WIP documentaire.

Le premier incrément IPC reprend le témoin exact de `e924d3c`. Les
trois exemples IPC inclus ont les mêmes blobs sur la cible. Le
produit pourra reprendre les seuls raccords de `7affd06` dans
`auth.rs` et `ipc.rs`, avec le même Store V023 et `ListRuns`.
ROOT réserve `task/g0004-m3/workflow-draft-ipc@9bac747` dans le
checkout existant `g0003-m2-forbidden-run` à `/root/m2_spec_c2`
(Codex2, Sol 6.2 Max, parent `/root`), d'abord pour le seul fichier
du témoin. La branche `forbidden-run@209ff08` et le WIP de
`g0004-m3-ipc-raccords` gardent leur place.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc t_f006_010_manual_draft_preserves_utf8_and_project_across_restart -- --exact
```

Le même banc M3 préparera la fixture SQLite et le socket jetables.
L'oracle compare le reçu, le texte et le digest UTF-8, la portée
projet, le watermark et la conservation après redémarrage. La
sauvegarde et le rapport restent des étapes distinctes.

Le fichier du témoin a le blob `4a0371e191d82309390eddf55d965a038f760e85`
sur `3a803804673ab14aca372ca4dd38b25b7afd8762`, identique à `e924d3c`.
Le banc vérifie le renderer disponible puis compile le daemon sous
Linux ARM64, réseau `none`. Le filtre atteint la ligne 118 sur
`CreateWorkflowDraft` et reçoit `InvalidArgument`, « Type de commande
inconnu ou non supporté ». Un échec, aucun test ignoré et terminal 101.
ROOT affecte la reprise des seuls raccords de `7affd06` à
`/root/m2_spec_c2`, dans `auth.rs` et `ipc.rs`, pour le même témoin.
Les exécutions ont utilisé le pack de traces du chantier `workflow-draft-ipc`.

Sur `59c0e693bb779cffa1b6a5146903cfa3b19ff53d`, `CreateWorkflowDraft`
utilise le writer de projet et `GetWorkflowDraft` lit un snapshot borné.
Le filtre exact passe après redémarrage, avec texte UTF-8, digest et
watermark stables et une lecture hors projet refusée. Formatage à 0.
`/root/m2_standards_c2` accepte le delta et les preuves du témoin.
Clippy daemon avec `--lib --tests` relève 16 diagnostics dans la fixture
d’affectation héritée. `/root/m2_spec_c2` reprend le seul blob
`a8d8f02e8ecc92220e284171e44c4d8b071e46b8` de `f9d4cb6`, en gardant
les assertions et le témoin socket. Sur `52611db`, le témoin est de
nouveau vert, 1 réussite, 0 échec et 0 ignoré. Contrôles complémentaires
sur ce SHA avant l’intégration.

Sur `52611db`, le filtre d’affectation passe quatre cas et Rustfmt
demande deux retours à la ligne dans la fixture d’affectation. ROOT
reprend seulement ce formatage en `585aab0c171de3abb90994095dc03b7e87e38fd3`.
Dans le même banc Linux ARM64 sans réseau, le filtre socket exact
ci-dessus repasse (1 réussite), de même que le filtre d’affectation
(4 réussites, 39 filtrés). Aucun échec ni ignoré. Formatage et Clippy
rendent 0 sur ce SHA.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --lib start_assignment_tests::
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --tests -- -D warnings
```

`/root/m2_standards_c2` accepte les quatre oracles hérités inchangés,
les blobs du raccord et du témoin, et les quatre journaux rattachés au
SHA. ROOT fusionne dans `goal/g0004-m3@6429cd8e7fbdbc044e2e7edc71426c6ac32e910b`.
L’arbre `79286dadd387d9970909b9a9d611e681a7a91c04` est identique au
candidat testé, `git diff --check` passe. Le produit crée et relit
le brouillon exact après redémarrage du daemon. La mise à jour du texte,
le rapport, la publication et leur parcours client restent ouverts.

ROOT retire `task/g0004-m3/workflow-draft-ipc` après vérification de
son ascendance dans `6429cd8` et de l’absence de la ref après retrait.
Le checkout emprunté revient proprement sur `task/g0003-m2/forbidden-run@209ff08`.
Quinze journaux acceptés sont retirés, soit 20 945 octets logiques.
Le banc M3 et le cache partagé servent au témoin de validation suivant.

`/root/m2_spec_c2`, Codex2, parent `/root`, prépare en lecture seule le
raccord GUI/TUI de PAR-WORKFLOWS-05 sur les refs existantes. La remise doit
identifier les consommateurs Rust et renderer, le WIP à préserver et
l’essai observable de pagination et de version engagée dans chaque client.

### 27 novembre — Reprise du témoin de rapport sur M3

ROOT réaffecte le checkout existant `.claude/worktrees/g0003-m2-forbidden-run`
sur `task/g0004-m3/workflow-validation-ipc@6429cd8`. `/root/m2_spec_c2`
(Codex2, Sol 6.2 Max, parent `/root`) porte le témoin de `8db0871`
dans `crates/unleash-daemon/tests/t_f006_workflow_draft_ipc.rs` et
garde le témoin manuel. Le DTO de rapport peut lire l’UUID wire avec
la dépendance `uuid` existante. Le test doit créer le brouillon,
obtenir un reçu `Completed`, retrouver le rapport `invalid` avec le
même projet, brouillon, révision, digest et catalogue, puis vérifier
`DuplicateKey` à `/nom` et le watermark. ROOT attend le premier refus
à `ValidateWorkflowDraft` après création dans la fixture, avec SQLite
et socket jetables dans le banc M3 sans réseau. Preuves dans
`.claude/evidence/g0004-m3/workflow-validation-ipc`.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc t_f006_002_duplicate_json_key_is_reported_against_exact_draft -- --exact
```

Sur le témoin `868f4c3d74e374477e66846f74dec0d02e411d7e`, la
création rend un reçu `Completed` et la révision 1. Le banc
`a5ad94d1b963` (Linux ARM64,
réseau `none`) atteint la ligne 230. `ValidateWorkflowDraft` rend
`InvalidArgument`, « Type de commande inconnu ou non supporté ».
Terminal 101, 1 échec, 0 ignoré, 1 filtré. ROOT remet ce résultat à
`/root/m2_spec_c2` et lui confie le raccord de validation et la lecture
du rapport, sur la même branche et avec les deux témoins conservés.

Le raccord suivant associe le compilateur, le rapport immuable, le
reçu et la lecture. Le writer devra revalider la révision et le
catalogue liés au rapport. Le catalogue exact applicable au projet
est le premier prérequis relevé dans F006/F007. L’agent recherche
son producteur et avance les types et projections indépendants.
ROOT clôt le checkout emprunté après acceptation, fusion et fin d’usage.

Sur `73245ef062d15bf746927f8d5377a627100456ac`,
`/root/m2_spec_c2` porte les DTO fermés d’entrée, de lecture et de
projection. La preuve cible les quatre exemples IPC de la fiche, le
refus des coordonnées et objets hors contrat, ainsi que les garanties
existantes de `ListRuns`. Le fichier des deux témoins daemon garde le
blob `f4a890fbd9d45655bd97061cf7b25412ca1a189d`.
Les deux suites protocole passent (3 + 5, zéro échec et ignoré), Clippy
rend 0. Rustfmt relève six ajustements que l’auteur reprend.
Le témoin socket rouge reste réservé au raccord et ne fait pas partie
du delta protocole à intégrer.

```sh
cargo +1.94.1 test --locked --offline -p unleash-protocol --test t_f006_workflow_validation_contract --test t_f005_run_list_contract
cargo +1.94.1 fmt -p unleash-protocol -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-protocol --lib --test t_f006_workflow_validation_contract --test t_f005_run_list_contract -- -D warnings
```

Sur `b8c122f2ca7da55905e40fa894dac5397bfbf985`, les huit tests
protocole et les deux contrôles passent de nouveau, sans échec
ni ignoré. `/root/m2_standards_c2` vérifie la référence de catalogue
obligatoire (nulle ou exacte), les contraintes des rapports et les
cinq témoins ListRuns inchangés. ROOT porte les deux commits protocole
seuls sur la base M3 `6429cd8`. Le candidat `02de132` diffère de
`b8c122f` uniquement par l’absence du témoin daemon en attente. Les
entrées des deux suites protocole sont identiques. ROOT intègre en
`goal/g0004-m3@0f95f4b37151f06cead39b427398df957c0c9384`, arbre
`35fc6c60cff5a04ecd96f2091df277a1360ebb00` identique à `02de132`.
`git diff --check` passe. La commande de validation reste à raccorder.

La branche isolée `task/g0004-m3/workflow-validation-dto` est retirée
après vérification de son ascendance et de son absence. Le checkout
revient propre sur `workflow-validation-ipc@b8c122f`. Huit journaux DTO
acceptés sont retirés, soit 7 642 octets logiques. Le témoin de
validation socket et ses preuves restent ouverts.

`/root/m2_spec_c2` relève la réutilisation possible de
`workflow_run_plan::registry_version`, des objets et références vivants,
et des fixtures F005. Le premier producteur à qualifier doit projeter
les identités, versions et digests de registre éligibles au projet
dans un ordre déterministe. Le catalogue final doit y joindre les
profils, opérations, schémas et évaluateurs effectivement disponibles.
Les homonymes de portées distinctes conservent leur identité.

### 27 novembre — Première lecture du registre pour F006

ROOT conserve le témoin rouge sur `workflow-validation-ipc@b8c122f`
et réutilise `.claude/worktrees/g0003-m2-forbidden-run` sur
`task/g0004-m3/workflow-validation-registry@0f95f4b`.
`/root/m2_spec_c2`, Codex2 Sol 6.2 Max et parent `/root`, porte le témoin
`t_f007_validation_registry_snapshot_lists_eligible_published_versions`.
Le montage SQLite réutilise `prepare` et `publish_fixture_version`.
La lecture distingue les identités globales et du projet, conserve
les homonymes qualifiés, exclut l’autre projet et rend un ordre
stable. Une révocation retire la version du résultat. Le premier
contrôle doit établir l’absence du port avant d’éprouver les oracles
sur sa mise en œuvre. Aucun catalogue de fixture ne représente un
catalogue installé. Les portées de dépôt et les producteurs des
opérations et évaluateurs restent des dépendances distinctes.

```sh
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_run_plan t_f007_validation_registry_snapshot_lists_eligible_published_versions -- --exact
```

ROOT exécute sur le banc M3 sans réseau. Preuves dans
`.claude/evidence/g0004-m3/workflow-validation-registry`.
Clôture après fusion, contrôle applicable et dernier consommateur.

`/root/m2_spec_c2` fige le témoin seul en
`ada5fdfb2acbadcfad8542c7a830bc0d0546d7a1`. ROOT vérifie l’échec
structurel attendu sur ce SHA dans `a5ad94d1b963`. Les deux appels à
`read_workflow_validation_registry_entries` rendent E0599, terminal
101. Aucun test n’est exécuté à cette étape. L’agent reprend en
écriture exclusive le lecteur du Store sur le même checkout. La
lecture doit réutiliser `read_snapshot`, filtrer versions publiées,
objet et référence vivants, portée globale ou projet exact, puis
ordonner l’identité qualifiée et la version numérique. ROOT vérifie
la suite `t_f005_run_plan`, le formatage et Clippy avant la revue.

Le port `84381ab95dfcf520b03820f4b64414d16b425459` réutilise le
snapshot et conserve le témoin. Les premiers passages `test` et
`clippy` rendent 101 sans exécuter de test, E0277 à la lecture de
`version` car `u64` n’implémente pas `rusqlite::FromSql`. Rustfmt
rend 1 pour deux hunks du fichier de test. `/root/m2_spec_c2`
reprend la conversion du type SQLite et le formatage, avec l’ordre
et les assertions conservés. `/root/m3_ast_c2` relit indépendamment
la sélection, les objets et références, les portées et les oracles.

`b0d133e0bcadc28d5de97762c4da861f260a4196` décode la colonne SQLite
en `i64`, la convertit en `u64` avec contrôle, et passe le formatage.
Dans Docker, le nouveau test rencontre E0507 à la fermeture du Store
emprunté. ROOT ferme le Store détenu par la fixture (un seul appel
modifié) dans `9e7a5b827b497c81cc08428978337d3fe7a280e8`. La revue
statique confirme le filtre et demande des identifiants typés à la
frontière entre crates. `/root/m2_spec_c2` prépare cette finition
avec les mêmes clés persistées et les mêmes assertions. Les essais
du port restent ouverts.

Le candidat `e1f403197536e7fcfc2bc20d3ba35b6a205a1a7f` expose les
clés `RegistryEntryKey` et `RegistryVersionKey` et une portée globale
ou `Project(ProjectId)`. Le SQL demeure identique. Le test conserve
ses assertions et isole le montage des homonymes. ROOT lance dans
Docker les trois contrôles du nouveau SHA et confie la relecture
de l’interface à `/root/m2_standards_c2` en lecture seule.

Sur `e1f4031` dans `a5ad94d1b963` (Linux ARM64, réseau `none`), la
suite exécute sept cas, tous réussis, zéro échec ni ignoré. Le cas
F007 compare identités, ordre, digests et retrait après révocation.
Formatage et Clippy terminent à 0. `/root/m2_standards_c2` donne GO
sur la frontière typée et les assertions. `/root/m3_ast_c2` avait
accepté le SQL, identique sur le candidat qualifié.

```sh
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_run_plan
cargo +1.94.1 fmt -p unleash-store -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f005_run_plan -- -D warnings
```

ROOT fusionne sur `goal/g0004-m3@030fed4b9d13d7c4fb96a629b827c71a1278eef7`.
L’arbre `51ee3452f320561045f2cc2684ea54c95632401e` égale celui du
candidat exact. Le catalogue complet, la validation et la relecture
de son rapport sur socket restent à raccorder.

ROOT retire la branche de tâche après contrôle de l’ascendance et
de l’absence de la ref. Le checkout propre reprend
`task/g0004-m3/workflow-validation-ipc@b8c122f`. Les onze sorties
brutes du registre (11 945 octets logiques) sont retirées après leur
dernière lecture et la consignation des résultats ci-dessus.

### 27 novembre — Préparation du rapport durable F006

ROOT compose le témoin de validation `b8c122f` et le jalon M3
`030fed4` sur `task/g0004-m3/workflow-validation-ipc@f066b46b25817456b654702c254d94dc3467f733`.
Le témoin socket et le protocole gardent les octets de `b8c122f`.
Le Store, le Harness et les manifestes Cargo gardent ceux de
`030fed4`. `git diff --check` passe.

Sur `030fed4`, `/root/m2_spec_c2` identifie les profils, le décodeur,
les premières passes de compilation et le lecteur F007. Le catalogue
exécutable des opérations F019 et celui des schémas et évaluateurs F008
restent à produire. ROOT affecte au même agent le seul fichier
`crates/unleash-store/tests/t_f006_workflow_draft.rs` dans le checkout
de composition. Le premier cas enregistre et relit le rapport lié
au texte et à la révision du brouillon exact. Le manifeste non vide
est une entrée identifiée de la fixture. La preuve attendue porte sur
le digest des octets canoniques, le reçu `Completed`, la relecture
après redémarrage et le rejeu. Le raccord socket garde son témoin
indépendant et attend les producteurs réels. Preuves ROOT dans
`.claude/evidence/g0004-m3/workflow-validation-store`.

`/root/m2_spec_c2` remet le témoin `fc31d64e3ba38c1e325021118de9f9165f0f79fd`.
Le banc `a5ad94d1b963`, réseau `none`, exécute `cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft t_f006_002_validation_report_keeps_exact_draft_and_receipt_after_reopen -- --exact`.
Sept E0599 et un terminal 101 signalent les deux variants et deux
méthodes attendus. Aucun cas n’est exécuté. ROOT confie au même agent
l’implémentation Store, avec relecture du brouillon et contrôle du
catalogue dans la transaction commune. Le checkout M4 qui contient
V024 discovery reste hors périmètre. ROOT réconciliera l’ordre des
migrations à la composition. `/root/m2_standards_c2` relève en lecture
seule les dépendances du premier évaluateur F008.

`5540865be39fe9a4950fa237f0a15aa8ad343556` porte le writer et les deux
lecteurs dans sept fichiers du Store. Le brouillon exact et le digest
des octets JCS sont revérifiés dans la transaction. Rapport, catalogue
figé et reçu `Completed` s’engagent ensemble. V024 ajoute les deux
tables sans réécrire V023. Le témoin de rapport et son événement
de fixture gardent les octets de `fc31d64`. Le delta et le checkout
sont propres. ROOT prépare les deux suites, fmt et Clippy dans Docker.
Le premier prévol expire sur l’inspection de `a5ad94d1b963` avec le
code 124. Aucun Cargo de cette campagne ne s’est lancé. ROOT observe
l’état du banc et reprend le même SHA quand le banc répond.
L’inspection suivante répond `running none null`. ROOT reprend la
campagne sur ce banc sans toucher aux autres conteneurs et limite les
jobs Cargo à deux sur le volume de compilation partagé.

Sur `5540865`, `cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft --test t_f002_005_migrations`
rend sept cas réussis par suite, zéro échec ni ignoré. Le nouveau cas
relit rapport, catalogue et reçu après redémarrage et n’ajoute aucun
événement au rejeu. La migration V021 vers V024 passe. Clippy strict
du Store et des deux cibles passe. `cargo +1.94.1 fmt -p unleash-store -- --check`
rend 1 sur deux retours à la ligne de `workflow_validation.rs`.
`/root/m2_spec_c2` les applique. `/root/m2_standards_c2` relit le delta.
Le port visera les huit chemins Store sur `030fed4`. Le témoin socket
encore rouge reste dans `task/g0004-m3/workflow-validation-ipc`.

`3c696c7b7682cba8e8e63c9adad37e76ea76c7d2` applique les deux
ajustements de formatage. `/root/m2_standards_c2` rend un avis
favorable sur les préimages, la transaction, les contrôles de portée
et d’empreinte et la migration additive. Les refus d’une référence
absente et du brouillon divergent sont examinés en lecture. ROOT porte
les huit chemins Store sur `9b11f99d732c99d7f1223bf58830e3be15a61cc6`.
Le seul écart de cet arbre avec `3c696c7` est le témoin socket conservé
sur la branche de travail. Le banc Linux ARM64 hors réseau passe les
sept cas de chaque suite, zéro échec ni ignoré. Formatage et Clippy strict
passent sur le même SHA. Reproduction sur ce port exact dans Docker.

```sh
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft --test t_f002_005_migrations
cargo +1.94.1 fmt -p unleash-store -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f006_workflow_draft --test t_f002_005_migrations -- -D warnings
```

ROOT fusionne sur `goal/g0004-m3@7a9906b00ce97e32cf8f0f629b9b3b5fedb8756c`.
Arbre exact `b2008cf7d7a0c31b3766148c3ac9e9adfd77a2f2` identique à
`9b11f99`, diff vérifié, checkout propre. Le catalogue de produit et
la validation sur socket restent ouverts. V024 discovery sera réconciliée
avant la composition M4.

La ref locale `task/g0004-m3/f006-store-report-port` est retirée et son
absence vérifiée. Le worktree prêté est rendu propre sur
`task/g0004-m3/workflow-validation-ipc@3c696c7`, qui conserve le témoin
socket et servira au raccord. Les sept journaux des essais Store sont
résumés puis retirés, soit 11 968 octets logiques. Les recettes restent
dans ce journal et le cache de compilation partagé est réutilisé.

### 27 novembre — Premier évaluateur de forme F008

`/root/m2_standards_c2` identifie `json_schema`, Draft 2020-12, sur
`030fed4`. La crate `jsonschema` 0.61.2 est déjà verrouillée et utilisée
par les tests du Harness. Le premier témoin reprend `output-shape`,
le paramètre `target: output`, une instance valide et des refus de
forme, de paramètre et de nom de validateur. Les catalogues normatifs
v1 et v2 exigent encore leurs implémentations et leur installation.

ROOT réutilise `.claude/worktrees/g0003-m2-dependency-advisories` depuis
`a176e7a` et prépare `task/g0004-m3/f008-json-schema@030fed4`.
`/root/m2_standards_c2`, Codex2, parent `/root`, est seul écrivain
du fichier de test Harness. ROOT contrôlera le témoin dans Docker et
clora la branche de tâche après validation et intégration. Preuves
dans `.claude/evidence/g0004-m3/f008-json-schema/`.

Le témoin `84a0536aabcaf86009e5cab1f151a08b847db591` ajoute
`t_f008_001_json_schema` et réutilise `integration-skill.json`.
Les trois cas distinguent l’instance conforme, les deux mutations de
forme et les refus de paramètres et d’identifiant. Premier résultat
attendu E0432 pour les quatre exports Harness. ROOT observera ce rouge
avec `cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f008_001_json_schema`.

Le banc `a5ad94d1b963` sur `84a0536` rend E0432 sur les quatre exports
du Harness, terminal 101. Aucun cas ne s’exécute. ROOT confie la
primitive `json_schema` au même agent, dans `contract/` et le manifeste
du Harness. Test inchangé et validation de forme sur une fixture locale.

`b7633094de12dec6717c61a7cf317c4b2b04097f` livre la primitive et réutilise
`jsonschema` 0.61.2 verrouillée. Le validateur sélectionne la paire
instance–schéma d’entrée ou de sortie et utilise le mode `offline()`.
Le banc donne trois réussites, zéro échec ni ignoré, et Clippy à 0.
Rustfmt donne 1 sur quatre ajustements du témoin. L’auteur les reprend
et `/root/m2_spec_c2` vérifie les mêmes fichiers produit en lecture.
ROOT qualifie ensuite le port sur M3. Le catalogue épinglable et la
consommation par F006 gardent leurs preuves propres.

`af54ae659b07832e224e5159eb6f1ae91e884ed6` applique les quatre
ajustements sans toucher le produit. La revue F008 de `/root/m2_spec_c2`
conclut à l’accord des oracles, des paramètres fermés et du mode
hors réseau. Les limites et la résolution d’une référence externe
restent en revue statique. ROOT compose sur `7a9906b`, obtient
`ae65268f453f58fe5cae6e60e510682c5a1d7e51` et valide dans Docker.

```sh
cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f008_001_json_schema
cargo +1.94.1 fmt -p unleash-harness -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-harness --lib --test t_f008_001_json_schema -- -D warnings
```

Trois cas, zéro échec ni ignoré. Les trois terminaux valent 0.
ROOT intègre en `86f915a79b198ba04902b48b8f408ada434af927`, arbre
`5d0511cbe9e6d9daef0915b4c1af6fa11bda68e9` identique au candidat.
Le catalogue complet, son pinning et son raccord au compilateur restent
ouverts.

ROOT retire `task/g0004-m3/f008-json-schema` après vérification de son
ascendance. La ref est absente et le checkout revient propre sur
`task/g0003-m2/dependency-advisories@a176e7a`. Sept journaux résumés sont
retirés, 5 918 octets logiques. Le banc et le cache restent utilisés.

### 27 novembre — Reprise du brouillon issu d’une version publiée

ROOT relance le témoin exact `t_f006_010_missing_workflow_version_refuses_draft_creation`
sur `ec923ffc7cef71b69cd4c749b01ba342f9ba75ed` dans le banc existant.
Les fichiers du renderer diffèrent du dernier transfert. `pnpm run build`
rend 0 dans Docker avant Cargo. Le filtre `t_f006_workflow_draft_ipc`
attend le refus et la lecture du brouillon absent. `/root/m2_spec_c2`
examine en parallèle le contrat et les producteurs Store pour la
version publiée autorisée. Le WIP documentaire du checkout d’origine
est réservé. Preuves dans `f006-publication/20261127-derived-contract-composition/`.

Le test compile et échoue à la ligne 221 sur le `matches` du refus
`NotFoundOrHidden`, terminal 101, un échec et deux filtrés. La sortie
n’imprime pas le code réellement reçu. `/root/m2_spec_c2` identifie
par lecture le DTO limité à la variante texte. Le résolveur F005
vérifie version publiée, digest et octets CAS. La portée projet de
publication n’existe pas encore dans `workflow_versions`.

ROOT réutilise `.claude/worktrees/g0003-m2-forbidden-run` sur
`task/g0004-m3/f006-derived-draft@86f915a`. La branche
`workflow-validation-ipc@3c696c7` reste présente pour la suite du
rapport. `/root/m2_spec_c2`, Codex2, parent `/root`, porte seulement
le témoin négatif sur la branche dérivée. ROOT qualifiera le même oracle
sur le SHA du port, avant le raccord de la lecture et de la création.

`8db1580fe52bb1270f5054b15a223433f7f48879` porte le seul test et imprime
le code reçu dans l’oracle. Checkout propre et diff vérifié. ROOT lance
le même filtre sur le SHA du port, avec reconstruction du renderer.

Le renderer rend 0 et le test exact sur `8db1580` rend `InvalidArgument`
« Payload CreateWorkflowDraft invalide » à la ligne 221, terminal 101.
Un échec, zéro réussite ni ignoré, un filtré. ROOT affecte au même
écrivain le témoin Store nominal. Il doit partir d’une version publiée
épinglée dont la portée est explicite, puis relire octets, filiation
et reçu après redémarrage. La publication produit et le raccord IPC
suivent leur propre qualification. Les checkouts M2 et M4 progressent
en parallèle sous leurs mandats respectifs.

`292578922c3bbb6a2956431b44393ed99cfb7c94` ajoute le témoin Store de
`T-F006-010`. Il réutilise les octets CAS du parcours F005, vérifie la
portée de la version, la révision 1, les octets et la filiation après
redémarrage, et le reçu `Completed` exact au rejeu. Le banc
`a5ad94d1b963` lance la commande suivante hors réseau.

```sh
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft t_f006_010_published_version_draft_preserves_origin_bytes_and_receipt_after_reopen -- --exact
```

Résultat terminal 101, cinq E0599 sur `create_workflow_draft_from_version`
et `get_derived_workflow_draft_snapshot`. La compilation s’arrête avant
les assertions. ROOT confie les deux ports Store et la migration additive
au même écrivain `/root/m2_spec_c2`. La version doit avoir une portée
vérifiable et la création engage son reçu dans la même transaction.
Le writer de publication et le socket gardent leurs propres essais.
Le journal du banc reste dans `f006-publication/20261127-derived-contract-composition/`.

`25917320241bddaa96d71da64ad0a48cf99ace90` ajoute la migration V025,
la référence CAS du brouillon et le rattachement des versions publiées
à leur projet. Le writer évalue de nouveau la source après vérification
des octets et conserve le rejeu d’origine. V024 conserve son blob.
Le témoin vérifie aussi l’absence de reçu après refus et le cas d’une
ancienne publication sans provenance. ROOT transfère le SHA au banc
M3 pour les suites des brouillons et des migrations, le formatage et
Clippy. `/root/m4_pagination_verify_c2` relit les deux ports et V025.

Dans le banc `a5ad94d1b963`, `2591732` rend huit réussites
sur `t_f006_workflow_draft` et sept sur `t_f002_005_migrations`,
zéro échec ni ignoré. Le passage des brouillons dure 114 secondes.
Clippy strict des deux cibles et du Store rend 0. Rustfmt rend 1
sur trois hunks dans `workflow_draft/derived.rs` et le témoin.
La version du rapport V024 et ses checksums sont préservés par V025.
La revue accepte la persistance nominale et relève le filtre limité
aux versions publiées dans `derived.rs:164`.

ROOT réaffecte au même écrivain les témoins de cycle de vie.
`e1616c6792e294b52f57b713bb065aefdaeb8460` attend le résultat
nominal pour une version dépréciée encore autorisée et le refus
`DEFINITION_REVOKED` pour une version révoquée visible. ROOT
exécute le filtre `t_f006_010_version_visibility_` sur ce SHA.

Le filtre donne deux échecs, zéro réussite ni ignoré, huit filtrés,
terminal 101. La source dépréciée reçoit `NotFound` et le refus de
la source révoquée ne porte aucun motif. Le premier écart apparaît
respectivement aux lignes 519 et 553 du témoin Store.

`/root/m2_spec_c2` met la classification après la portée et la
vérification CAS sur `5238cd2eba0a86eeeacaffa5aad4162ef0af977f`.
La transaction répète le contrôle de l’état et de la référence.
La V025, son témoin de migration et les oracles restent identiques.
Le vérificateur `/root/m4_pagination_verify_c2` donne GO au port
Store. La publication est encore cachée si l’objet ou sa référence
ne permet pas d’établir son identité. Le test utilise un CAS disponible.

ROOT reprend `g0003-m2-dependency-advisories` sur
`task/g0004-m3/f006-derived-store-port@edb75296008e4ee47f3d04f585ab5975e9989216`,
depuis `86f915a`. Le port reprend les dix chemins Store avec
les mêmes blobs que `5238cd2`. Le témoin daemon encore rouge et
sa branche de travail sont préservés hors de ce port. Le banc
ROOT vérifie les dix cas de brouillon, sept migrations et les lints.

Le transfert du port sur `a5ad94d1b963` attend une écriture du
banc Docker. Il termine sans relance. Rustfmt observe un hunk
supplémentaire sur la signature du témoin d’état. ROOT le porte dans
`262f1bdf07bfc9712052010c58354fc2df777280` et vérifie ce SHA.

```sh
cargo +1.94.1 fmt -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft --test t_f002_005_migrations
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f006_workflow_draft --test t_f002_005_migrations -- -D warnings
```

Les trois terminaux rendent 0. Dix cas de brouillon et sept de
migration réussissent, sans échec ni ignoré. Les deux cas d’état
passent et la migration teste l’ouverture depuis V021. ROOT avance
`goal/g0004-m3` sur `262f1bd`, arbre
`6f68b11a02290d209a3fa8933fa1a8cd46f820f0`, état Git propre.

Le témoin Store inscrit le projet de publication de fixture.
Le branchement produit depuis le rapport et le catalogue épinglé
reste ouvert. `/root/m2_spec_c2` porte les témoins IPC de publication
dans son checkout distinct. Le premier attend le conflit de rejeu
et le reçu historique. Le deuxième attend le refus du rapport absent.
La branche de témoins conserve le rouge de dérivation au socket.

ROOT retire la branche intégrée `task/g0004-m3/f006-derived-store-port`
et rend le checkout propre à `dependency-advisories@a176e7a`.
Les dix journaux Store acceptés et résumés sont retirés après contrôle
des consommateurs, soit 15 491 octets logiques. Le rouge socket et ses
entrées restent utilisés pour la reprise.
`/root/m2_spec_c2` remet les deux témoins de publication en
`d67e896febcab18ea364995badd9b56d3da82e39`, parent `5238cd2`, sur
`task/g0004-m3/f006-derived-draft` dans `g0003-m2-forbidden-run`.
Le banc `a5ad94d1b963`, réseau `none`, reprend l’archive et le renderer
déjà construit sur les mêmes entrées. ROOT lance le filtre
`cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_publication_ipc t_f006_009_`.
En parallèle, l’agent relève en lecture seule la préparation de publication
dans `6b6da25`. La preuve demandée reste le résultat des deux oracles.

`d67e896` donne deux échecs sur deux, zéro ignoré et terminal 101.
Sur le socket, les deux appels rendent `InvalidArgument` et « Type de
commande inconnu ou non supporté » aux lignes 116 et 186. L’opération
précédente a engagé son reçu dans le premier cas. Le brouillon est
lisible dans le second. `/root/m2_spec_c2` reçoit l’écriture du raccord
DTO, daemon et Store sur la même branche de tâche. L’ordre prévu classe
le rejeu puis lit le rapport du vrai projet dans le writer. Les octets CAS
validés, le catalogue épinglé et le writer nominal restent des étapes
distinctes avant l’intégration de la publication.

`/root/m2_spec_c2` porte le raccord en
`70fe57b9519fbef24f358e6d28ce8b61bb1e86e2`. Le banc exécute
`cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_publication_ipc --test t_f006_workflow_draft_ipc`.
Les deux témoins de publication et le brouillon manuel passent.
Le cas de brouillon dérivé échoue encore ligne 221, avec `InvalidArgument`
et « Payload CreateWorkflowDraft invalide », au lieu de `NotFoundOrHidden`.
Le DTO IPC ne consomme pas le port V025 de dérivation. Agent en reprise
sur la vraie préparation, ROOT garde le banc. Les autres suites de
cette séquence restent non exécutées. `/root/m4_pagination_verify_c2`
relit séparément la chaîne transactionnelle des deux refus de publication.

Le relevé de publication confirme que le manifeste V024 porte le digest.
Le lien du rapport aux octets normalisés peut réutiliser le CAS et sa
relation `object_references`. Le compilateur doit produire cette sortie
sur le catalogue applicable. Le writer du numéro logique de version
et les octets normalisés restent à construire avant la voie nominale.

`/root/m4_pagination_verify_c2` confirme sur `70fe57b` les deux refus
acceptés. Le classement du rejeu précède la lecture du rapport, puis
la même transaction relit rapport et brouillon par projet. Le refus ne
produit ni version ni reçu de succès. La voie nominale garde sa preuve
ouverte et la tête de tâche reste hors du jalon.

`bae0cb6e9f6dde0d3cba1dd41bc78ae117f45c1d` raccorde la variante
`workflow_version` au port V025, avec acteur et projets de session.
Docker confirme les quatre cas socket et 17 cas Store/migration, zéro
échec ou ignoré. Clippy strict passe. Rustfmt rend 1 sur la préparation
de publication et une signature de fixture Store déjà formatée dans le
port V025 intégré. `/root/m2_standards_c2` donne GO pour le raccord
dérivé et son témoin, avec la lecture du reçu et le cas source absente.

ROOT porte seulement la création dérivée et son témoin sur `262f1bd`,
dans le candidat `e25e4adf9cebfb566e2e70a57aaa3323227b4d1a`, arbre
`87d446114abf15ddf0dcd3e24bcb45270c7fa9e3`. Trois chemins, le test et le
DTO sont identiques à `bae0cb6`. La voie de publication incomplète reste
sur `task/g0004-m3/f006-derived-draft`. Le checkout emprunté commun est
propre sur `task/g0004-m3/f006-derived-ipc-port` jusqu’aux gates exactes.

Le banc `a5ad94d1b963` exécute sur `e25e4ad` les trois commandes
suivantes. Deux tests passent et chaque terminal rend 0.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-protocol -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-daemon -p unleash-protocol --lib --test t_f006_workflow_draft_ipc -- -D warnings
```

ROOT intègre le port par fast-forward sur `goal/g0004-m3@e25e4ad`.
L’arbre exact testé est vérifié et la branche `f006-derived-ipc-port`
est retirée sans force. Le checkout revient propre sur
`task/g0004-m3/f006-derived-draft@bae0cb6`. `/root/m2_spec_c2` reprend
l’écriture de cette branche pour le témoin de lien durable entre
rapport et octets normalisés CAS. La nouvelle route de dérivation et
le refus d’une source absente sont prouvés, le nominal attend une
publication et la projection du brouillon dérivé au socket.

Les trois journaux du port exact, résumés ci-dessus, sont retirés après
vérification de leurs chemins et de la fin d’usage, 3 386 octets logiques.
Les preuves de la publication candidate restent en usage.

`88cf1ea3663dc0415bba3d971a359ab63597bf57` isole le témoin rapport vers CAS.
Il exige l’absence du rapport, de la référence CAS et du reçu après
interruption C1, puis les octets normalisés exacts après réouverture.
Le banc rend 101 avant essai, deux E0599 pour
`record_workflow_validation_with_normalized_object`. `/root/m2_spec_c2`
reprend le raccord atomique dans le writer existant, sans migration.

### 27 novembre — Portage du producteur ListRuns dans M3

ROOT réutilise le checkout `.claude/worktrees/g0003-m2-dependency-advisories`
après vérification de son état propre sur `a176e7a`.
`task/g0004-m3/list-runs-producer` part de
`goal/g0004-m3@09294786fd070251c3edcbac7ad142cd11e379f7`.
`/root/m3_ast_c2`, Codex2 Sol 6.2 Max, parent `/root`, est seul écrivain.
Il porte d’abord les deux fichiers du témoin daemon, puis les cinq autres
chemins identifiés dans la qualification de `ec923ff). Le témoin compare
les six champs communs au résumé et au détail, ainsi que le digest v1
avant et après l’ajout de v2 dans la fixture.

ROOT vérifie le rouge puis le vert dans le banc Linux ARM64 `6ab5752eb664`,
réseau `none`. Le socket du daemon, la base SQLite et les versions de
workflow sont propres aux répertoires temporaires de la fixture. Le build
renderer du même arbre est réutilisé après vérification des entrées Git.
ROOT conserve la recette et les résultats ci-dessous.
Le contrôle de départ exécute exactement le second filtre de la
qualification du producteur. Après portage, ROOT ajoute la suite Store
`t_f005_run_list`, puis vérifie la composition et le dernier consommateur
avant de rendre le checkout à la branche de dépendances.

Le témoin seul `9f1ce40a2d784dd7420368ec98a2fd171910879b` réutilise
`UnleashClient::list_runs` et `get_run`. Le banc reprend le renderer
compilé après vérification que `apps/gui-renderer` est identique à
`ec923ff`. Le filtre couvre les deux pages, la comparaison du détail et
la version épinglée. Le banc rend un échec, zéro succès, neuf cas filtrés et
terminal `m3-f005-producer-red 101`. Le premier `ListRuns` reçoit
`InvalidArgument` et « Type de requête inconnu ou non supporté ».
`/root/m3_ast_c2` porte les cinq chemins suivants en
`8d3b1c5a42259f21d4d6f067cbfc617ace211bf1` et restitue le checkout.
ROOT exécute les suites Store, socket, Clippy et formatage.
`/root/m2_spec_c2` et `/root/m2_standards_c2` couvrent respectivement
l’accord au contrat et les standards du delta en lecture seule.

Sur `8d3b1c5`, trois tests Store et un test socket réussissent, zéro échec
et zéro ignoré, neuf autres cas du binaire daemon filtrés. Le banc rend 0
pour les deux Clippy et le formatage. Les lectures enchaînent les deux
pages puis ouvrent le run v1 avec les six champs communs et le digest
conservés après l’ajout de v2.

Les deux revues réservent l’acceptation. Une révision SQLite au-delà de
la représentation JSON exacte ou une version de workflow vide peut
produire une réponse refusée par le DTO du client. La fermeture reprend
`/root/m3_ast_c2` comme seul écrivain sur la même branche et le même
checkout. Il ajoute d’abord un témoin Store sur des lignes historiques
synthétiques. La correction doit utiliser une validation commune aux
DTO et au producteur, sans modifier le format de réponse ni les
gardes de lecture. Nouveau cas exécuté dans le même banc en premier,
suite Store, protocole, client et socket après correction.

`5d1b965477d63730e63ebac421269f71b637dfce` produit le rouge attendu.
Sur `t_f005_run_list t_f005_001_refuses_unrepresentable_run_list_entries -- --exact`,
le test atteint la ligne 228. Les deux représentations sont acceptées avant
correction, un échec, trois cas filtrés et terminal
`m3-f005-projection-red 101`.

`55358d59d84faa85a094f4c930309921b9cd010e` centralise le contrôle de
version et de révision dans `RunListEntry::validate_wire`. Le Store le
réutilise avant de rendre une entrée et laisse l’incohérence remonter.
`/root/m2_standards_c2` rend GO pour ce delta. ROOT lit les huit terminaux
à 0 sur Docker Linux ARM64, Rust 1.94.1, réseau `none`.

```sh
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_run_list
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f005_create_run_ipc list_runs::t_f005_001_discovers_project_runs_and_opens_the_pinned_version -- --exact
cargo +1.94.1 test --locked --offline -p unleash-protocol --test t_f005_run_list_contract
cargo +1.94.1 test --locked --offline -p unleash-client --test t_f005_001_client_lists_and_opens_the_pinned_run
cargo +1.94.1 clippy --locked --offline -p unleash-store --test t_f005_run_list -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --test t_f005_create_run_ipc -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-protocol --test t_f005_run_list_contract -- -D warnings
cargo +1.94.1 fmt -p unleash-daemon -p unleash-store -p unleash-protocol -p unleash-client -- --check
```

Quatre cas Store, un socket, cinq de protocole et un client passent,
zéro échec ou ignoré, neuf cas du binaire daemon filtrés. ROOT intègre dans
`goal/g0004-m3@5dd7c54566a1cbe7d1b9736ae73605d18caacc3f` et confirme la
différence vide avec le candidat, arbre `c0386b00e134753e49a800f0276986b053549056`.
Les parcours GUI/TUI raccordés au daemon demandent leurs propres essais.

### 27 novembre — Fraîcheur du renderer Workflows

Le banc GUI `ff53a5cf6fc2`, Docker Linux ARM64 réseau `none`, reçoit
`face2390f380f82dc058986d4314be7f5be883a9`. La recette Node 22 et pnpm
de la composition du 24 novembre est reprise avec le store local.
Le filtre ciblé termine à 1, un échec et 13 cas filtrés. Il atteint
`workflowRun.test.tsx:947` après la relecture de création et ne retrouve
pas le run créé dans la liste qui était déjà ouverte.

ROOT reprend les trois chemins renderer dans `e263ded` sur `0929478`.
Le renderer de `e263ded` est identique à celui de `face239`. ROOT réutilise
le checkout propre `.claude/worktrees/g0006-m5-gui-socle`, branche
`task/g0004-m3/list-runs-renderer-refresh`. La ref GUI M5
`task/g0006-m5/gui-socle@ebcd2d8` est conservée et reprend le checkout
à sa libération. Le correctif `013f7f66847526db2d1f1942182ed0afe0ff5c9f`
relance la lecture de la page active après confirmation de création et
après observation du démarrage. Le CSS, les routes et les commandes sont
repris de la composition revue. `/root/m2_spec_c2` contre-relit les deux
composants sur ce SHA. ROOT vérifie le témoin, les régressions du renderer
et les dimensions applicables. Pack
`.claude/evidence/g0004-m3/20261127-renderer-workflow-refresh-codex2`.

Sur `013f7f6`, 37 cas Vitest sur quatre fichiers, typage et build
réussissent. Le lint relève quatre callbacks de test et Prettier trois
fichiers. La contre-revue révèle qu’une révision supérieure encore
`prepared` rafraîchit la liste et quitte l’attente du démarrage.
`f7555bdeb0a39c5059763593241d3fd114efd7c1` complète le témoin.
L’assertion voit trois lectures de liste pour deux attendues, un échec sur
le seul filtre et terminal `m3-renderer-revision-red 1`. Le correctif
attend une révision plus récente et un état effectivement sorti de
`prepared`. Le bouton de relecture du résultat reste visible entre les
deux observations et le test exige toujours une seule commande de démarrage.

Le correctif de condition est isolé en `dcb9548`. Les trois fichiers
Workflows étaient en indentation quatre espaces et leur configuration
Prettier donne deux espaces. La remise au format des fichiers touchés
est isolée en `9d43e3c` pour rendre le changement fonctionnel relisible.
Pas de changement de configuration. Le candidat passe Vitest, typage,
ESLint et Prettier. ROOT attend le build et la qualification Chromium.

Le build du même SHA rend 0. Vite signale un chunk au-dessus du seuil
indicatif de 500 ko. Le banc totalise 37 tests sur quatre fichiers.
Standards rend GO sur la condition et la remise au format. Le premier
essai Chromium s’arrête sur un sélecteur de fixture qui cherche un bouton.
Workflows est un onglet. ROOT ajuste le sélecteur sur le même build et
vérifie le parcours, le focus et les dimensions.

### 27 novembre — Découverte des runs dans la TUI

`/root/m2_spec_c2` a identifié les points d’entrée sur M3, la projection
de projets et le transport existant dans
`task/g0006-m5/tui-overview@57916c4`. L’hôte GUI enregistre déjà
`op_list_runs` et `op_get_run`. Le test renderer garde sa preuve propre.

ROOT réutilise le checkout TUI propre
`.claude/worktrees/g0006-m5-tui-overview` et conserve sa branche M5.
`task/g0004-m3/list-runs-tui` part de `0929478`.
`/root/m2_spec_c2`, Codex2 Sol 6.2 Max, parent `/root`, reçoit la seule
écriture dans `crates/unleash-tui`. Premier témoin TestBackend sur
`Space::Workflows`, choix clavier du projet, demande de deux pages puis
ouverture d’un run à sa version engagée. Le périmètre est la lecture de
PAR-WORKFLOWS-05. Les tests s’exécutent dans Docker, sur des projections de
fixture. Le parcours TUI et l’hôte GUI raccordés au même daemon demandent
leur propre validation après la composition du producteur.

`0186437d3123be673d12510e174b2f1ff4bd681f` ajoute uniquement
`crates/unleash-tui/tests/tui_vertical_slice.rs`. Le banc
`a5ad94d1b963` reçoit l’arbre avec le label `m3-list-runs-tui-c2`.
La commande prévue est
`cargo +1.94.1 test --locked --offline -p unleash-tui --test tui_vertical_slice t_f005_001_workflows_requests_projects_on_keyboard_entry -- --exact`.
TestBackend 80 × 24, connexion de fixture et touche 5. Premier résultat
attendu après présence du titre Workflows, réception de `ListProjects`.
Les résultats de la fixture sont conservés ci-dessous.

ROOT observe le rouge sur `0186437`. Le titre Workflows est présent et la
lecture des projets manque (`Err(Empty)`, ligne 112). Un cas échoue, sept
sont filtrés, terminal 101. `/root/m2_spec_c2` poursuit le raccord sur le
même mandat, le même checkout et le même contrat Rust. ROOT garde le banc.

### 27 novembre — Renderer Workflows intégré à M3

ROOT valide le renderer final `f9caee3c0f257ba06e1c38f93f2ad73a5c6797b8`.
Le delta depuis `9d43e3c` se limite à deux feuilles CSS. Le contour de
focus de Workflows mesure 2 px avec le bleu OVPT en clair et le token
clair du thème sombre. Standards vérifie sa portée et mesure un
contraste de 5,09:1 et 7,42:1 sur les deux surfaces du panneau.
`pnpm build` et `pnpm exec prettier --check src/styles/app.css src/styles/tokens.css`
rendent 0 sur le candidat. Les 37 cas Vitest, le typage, ESLint strict et
Prettier de la révision fonctionnelle `9d43e3c` conservent les mêmes
entrées TypeScript et tests. Vite signale un chunk supérieur à 500 ko.

Le build de production est servi sur loopback par Python dans la fixture
Playwright 1.58.0 Chromium 1208, Docker Linux ARM64, réseau `none`.
L’hôte Tauri simulé rend un projet Atlas, deux pages de runs avec
curseur, puis le détail exact du run v1 après choix sur la dernière page.
Le script cible l’onglet Workflows et la combobox Projet par leurs noms
accessibles. Il fait passer le focus à la pagination par Tab et attend
l’application du contour dans Chrome avant d’en lire la largeur. La
mesure immédiate de largeur nulle et les deux sélecteurs inadaptés
expliquent les précédents arrêts de preuve. Les huit passages à 320,
390, 768 et 1440 px avec les thèmes clair et sombre rendent 0, avec
pagination, version v1, clavier, focus visible, préférence de mouvement
réduit et largeur du document égale à celle du viewport. Le conteneur
éphémère est retiré. Capture à 390 px (`../../../evidence/g0004-m3/20261127-renderer-workflow-refresh-codex2/workflows-390.png`)

ROOT intègre `goal/g0004-m3@50bbfe70ecb0526fae499b1a46e7f3f866a133ae`.
Les entrées sous `apps/gui-renderer` sont identiques à `f9caee3`. Les
crates et le dossier de conception conservent les entrées de
`5dd7c54`. L’hôte Tauri natif avec le daemon réel reste à qualifier.

### 27 novembre — Lecture Workflows intégrée à la TUI

Sur `1d9f0f2`, la suite verticale Docker rend dix cas verts. Clippy
demande la correction du commentaire autour de `GetRun`, appliquée en
`0e8bd94`. La contre-revue `/root/m2_standards_c2` révèle que la palette
ne s’affiche pas en mode linéaire. Le témoin seul `fa269dc` atteint
l’assertion de visibilité en 80 × 24. Un échec, dix filtrés, terminal 101.
Le port `65df4c2` partage les entrées et leur sélection entre les deux
modes. Les onze cas et Clippy réussissent. Rustfmt relève dix blocs dans
trois fichiers. Le formatage, isolé en `db7b0dd`, reprend ces blocs.

ROOT lit trois terminaux à 0 sur
`db7b0ddac31949e9eb0b83c99d3696d18a5a4fd0`, Docker Linux ARM64, Rust
1.94.1, réseau `none`. Tests 11 réussis, zéro échec, zéro ignoré.
Standards accepte la palette et le delta.

```sh
cargo +1.94.1 test --locked --offline -p unleash-tui --test tui_vertical_slice
cargo +1.94.1 clippy --locked --offline -p unleash-tui --test tui_vertical_slice -- -D warnings
cargo +1.94.1 fmt -p unleash-tui -- --check
```

ROOT intègre sur `goal/g0004-m3@615890f8b5371f484b0a0c407c29878750ffd25c`.
`crates/unleash-tui` est identique au candidat. Le reste du dépôt
correspond à `122d4bc`. Le banc `TestBackend` vérifie le raccourci 5,
la palette, deux pages, la version épinglée, le vide et les erreurs,
les anciennes réponses et le rendu 80 × 24, 120 × 40 et linéaire.
La preuve composée avec le vrai daemon reste ouverte.

### 27 novembre — Suite TUI sur l’arbre composé et fin d’usage

ROOT recompose en Docker `615890f` après la fusion. La même suite
`tui_vertical_slice` rend onze réussites, zéro échec et zéro ignoré,
terminal `m3-tui-merged 0`. L’hôte GUI et le transport TUI avec le même
daemon conservent leur preuve composée à produire.

ROOT vérifie les quatre refs de tâche intégrées absentes et rend les
checkouts GUI, TUI et dépendances M2 à leurs branches d’origine. La
copie Docker transitoire du producteur mesurait 248 868 Kio et son
absence est vérifiée. Vingt journaux du producteur (34 703 octets) et
26 temporaires du renderer (127 606 octets) sont retirés après examen.
La capture 390 px reste disponible. Le build renderer exact `f9caee3`
reste réservé à l’essai composé Tauri avec le daemon.

La copie Docker TUI de `615890f` (15 236 Kio selon `du -sk`) et
les onze journaux bruts TUI (19 950 octets) sont également retirés et
leur absence est vérifiée. Les caches de compilation partagés restent
disponibles au banc.

### 27 novembre — Témoins composés sur le daemon

ROOT maintient deux lots indépendants sur `615890f`. Les réservations
réutilisent deux checkouts, avec un seul écrivain par fichier.

- `task/g0004-m3/clients-list-runs-daemon` dans
  `.claude/worktrees/g0006-m5-tui-overview`, `/root/m2_spec_c2`,
  Codex2 Sol 6.2 Max, parent `/root`. Seul fichier
  `crates/unleash-daemon/tests/support/workflow_run_list.rs`. La GUI Rust
  et le worker TUI lisent sur le même socket le run v1 après insertion de
  v2, en conservant la fixture et le témoin nominal existants. ROOT
  garde le filtre exact `list_runs::t_f005_001_discovers_project_runs_and_opens_the_pinned_version`
  du binaire `t_f005_create_run_ipc` dans Docker. La webview native
  conserve une preuve distincte.
- `task/g0004-m3/mysql-project-store-contract` dans
  `.claude/worktrees/g0003-m2-dependency-advisories`, `/root/m3_ast_c2`,
  Codex2 Sol 6.2 Max, parent `/root`. Seul fichier
  `crates/unleash-daemon/tests/t_m1_revise_project_ipc.rs`. Le scénario
  `t_f001_005_create_project_receipt_survives_restart` observe sur SQLite
  un seul projet et événement ainsi que le même reçu après réponse perdue
  et redémarrage. ROOT exécute le filtre exact du binaire `t_m1_revise_project_ipc`
  dans Docker. Le moteur MySQL conserve ses preuves à produire.

ROOT accepte et intègre après les oracles annoncés, puis rend les checkouts
à leurs branches d’origine et retire les branches intégrées et preuves
temporaires sans consommateur. Les deux témoins sont `not_run` à l’affectation.

ROOT prépare le banc Docker `6ab5752eb664` sur `615890f` sous le label `m3-f005-f002-witness-c2`. Le build renderer `f9caee3` est réutilisé après contrôle d’égalité des entrées `apps/gui-renderer` et de la présence de `dist/index.html`. ROOT garde ce transfert pour les deux témoins. Leur exécution reste à venir.

### 27 novembre — Reprise SQLite et lecture commune GUI/TUI

Sur la composition `05de55526b40fd26979f7c062c6919ef14df1049`,
`t_m1_revise_project_ipc` donne 2 réussites, 0 échec et 0 ignoré.
`/root/m2_spec_c2` valide statiquement le témoin `b7642e0` et la
conservation des assertions de révision. Après une réponse écartée par
le hook post-commit, le redémarrage conserve la lignée et le flux,
le reçu relu et rejoué, la révision 1 et l’unique événement `ProjectCreated`.
La même composition donne 1 réussite et 9 filtrés pour la lecture F005.
`/root/m3_ast_c2` relève que le témoin `42f03fb` compare seulement
l’identité du flux. Sur `11822d5`, ses cinq assertions GUI/TUI comparent
l’`EventCursor` complet de la fixture au repos et préservent l’oracle v1
après publication de v2. GO selon la revue du correctif.

Le formatage rouge de `c0a4c4c` signale deux retours à la ligne.
`a0737be` les corrige et le formatage rend 0 sur la composition
`6062b4d`. Clippy y rend 101 sur le message d’expiration TUI qui ignore
l’erreur. `dfde46a` ajoute le diagnostic d’expiration à ce seul message.
La composition `317ba576824d0de60392acf1d902295d44ecc6a6` garde les
entrées du renderer et du témoin de reprise SQLite identiques.
ROOT contrôle le formatage et Clippy des deux binaires puis exécute
le filtre F005 avec comparaison complète.

Le banc `6ab5752eb664`, Linux ARM64 et Rust 1.94.1, rend les
trois terminaux à 0 sur `317ba576824d0de60392acf1d902295d44ecc6a6`.
L’essai F005 rend 1 réussite, 0 échec, 0 ignoré et 9 filtrés. Il couvre
l’adaptateur Rust de l’hôte GUI, le worker TUI sur le socket du même
daemon et le rendu TUI en mémoire à 80 × 24.

```sh
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_m1_revise_project_ipc
cargo +1.94.1 fmt -p unleash-daemon -- --check
env CARGO_BUILD_JOBS=2 cargo +1.94.1 clippy --locked --offline -p unleash-daemon --test t_m1_revise_project_ipc --test t_f005_create_run_ipc -- -D warnings
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f005_create_run_ipc list_runs::t_f005_001_discovers_project_runs_and_opens_the_pinned_version -- --exact
```

ROOT accepte les deux résultats de la première commande sur `05de555`
après comparaison des entrées. Le seul fichier différent sur le
candidat final appartient au binaire du dernier filtre.
ROOT fusionne les deux lots dans
`goal/g0004-m3@2ddf93865e4152f1e6dcf92627185f78118ca88e`. Le tree exact
`d9623f676b23a6e2f2575b9476e7ba7ac5f9c440` correspond au banc et le
diff avec la composition testée est vide. La WebView, le terminal réel,
les transitions complètes du run et le moteur MySQL ont leurs validations à produire.

Après intégration, ROOT vérifie l’absence des deux refs de tâche. Les
checkouts réutilisés sont propres sur `dependency-advisories@a176e7a` et
`tui-overview@57916c4`, qui conservent leurs chantiers d’origine.
Les deux copies Docker dédiées sont retirées, puis leur absence vérifiée
(17 664 et 247 356 Kio selon `du -sk`). Huit journaux résumés ci-dessus
sont retirés après le dernier usage (10 614 octets logiques). La capture
Chromium à 390 px reste disponible.

### 27 novembre — Validation de la visibilité des résultats F006

ROOT reprend le checkout `.claude/worktrees/g0003-m2-dependency-advisories`
sur `task/g0004-m3/workflow-result-visibility` depuis
`2ddf93865e4152f1e6dcf92627185f78118ca88e`. Son ref d’origine
`dependency-advisories@a176e7a` reste disponible. `/root/m2_spec_c2`
(Codex2, Sol 6.2 Max, parent `01a1eeb2-a996-7291-9f6d-1e99f6534683`)
est seul écrivain des tests T-F006-004 et de la passe de visibilité
du compilateur de `unleash-harness`.

Le contour public prend une définition décodée et rend des diagnostics
localisés. Le premier essai exerce une référence à un résultat qui
n’existe pas encore, une lecture concurrente et une lecture de résultat
d’itération depuis l’extérieur, avec les références agrégées valides.
ROOT lit le premier résultat dans le banc Docker avant l’implémentation.
Les tests de décodage et de références existants restent dans la suite.
Les types de sortie et le catalogue d’opérations sont à raccorder lors
de la validation du brouillon. Pack
`.claude/evidence/g0004-m3/20261127-f006-result-visibility-codex2/`.
La preuve attendue est un résultat rouge d’assertion, puis la suite
du harness, Clippy et formatage réussis sur le candidat final.

Le premier binaire est construit sur
`53286bee334454721ee159de753296973763681e`, dans le banc
`a5ad94d1b963`, Linux ARM64 avec réseau `none`.
`env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_004_result_visibility`
rend le code 101 avec 0 réussite et 3 échecs d'assertion.
Le décodeur accepte les trois fixtures. La passe provisoire omet
les diagnostics attendus sur `/body/cases/0/when/path`,
`/body/branches/1/inputs/observation/path` et
`/completion/success_when/path`. ROOT a relu les trois écarts et
a confié l'implémentation à l'écrivain réservé.

`/root/m2_spec_c2` remet `12b75e91cba9d77456c0eef53c30c4ba40f63b42`.
ROOT exécute les contrôles du harness dans le même banc. La revue
indépendante du delta est confiée à `/root/m3_ast_c2` (Codex2,
Sol 6.2 Max, parent `01a1eeb2-a996-7291-9f6d-1e99f6534683`,
lecture seule, même checkout). Elle doit vérifier les règles de
visibilité du DSL pour séquence, choix, jointure, répétition,
corps d'itération et lot. Les cas de test doivent garder leurs
assertions et l'ancienne passe de références son comportement.

Les quatre terminaux du banc `a5ad94d1b963` rendent 0 sur
`12b75e91cba9d77456c0eef53c30c4ba40f63b42`, en Linux ARM64,
réseau `none`. Le binaire de visibilité compte 3 réussites,
celui des références locales 6 et le décodeur 21, sans
échec ni cas ignoré.

```sh
cargo +1.94.1 fmt -p unleash-harness -- --check
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-harness
env CARGO_BUILD_JOBS=2 cargo +1.94.1 clippy --locked --offline -p unleash-harness --all-targets --all-features -- -D warnings
env CARGO_BUILD_JOBS=2 RUSTDOCFLAGS=-Dwarnings cargo +1.94.1 doc --locked --offline -p unleash-harness --no-deps
```

`/root/m3_ast_c2` valide le delta de visibilité et la conservation
des témoins. La répétition et la portée de lot sont relues dans
le code. Les scopes `/items`, le typage des sorties et le raccord
au runtime ne sont pas couverts par ces essais.
ROOT intègre sur `goal/g0004-m3@029faf60e72b0177699a2c6596b03d76a60d8256`.
L'arbre `14769f30d085951ea08b921da88abf71d12e3468` est celui du
candidat vérifié. La branche de tâche est retirée. Le checkout
réutilisé est propre sur `dependency-advisories@a176e7a`.

ROOT retire la copie Docker après vérification de son SHA et de
l'absence d'exécution (15 268 Kio). Les huit journaux pris en compte
ci-dessus (7 007 octets logiques) sont retirés après acceptation.
La copie et le pack sont vérifiés absents.

### 27 novembre — Portée des données d’itération F006

ROOT affecte la phase rouge de REQ-COMP-004 à `/root/m2_standards_c2`
(Codex2, Sol 6.2 Max, parent `01a1eeb2-a996-7291-9f6d-1e99f6534683`).
Branche `task/g0004-m3/workflow-item-scope` sur `029faf6`, dans le checkout
réutilisé `.claude/worktrees/g0003-m2-dependency-advisories`. L’ancienne
branche est préservée. Le témoin vérifie dans la passe publique F006 qu’une
action peut lire les données de sa ligne en `body` et le lot en `after_batch`,
puis attend le diagnostic et le chemin exact pour `value` lu en `after_batch`.
Le témoin est remis avant la correction. ROOT exécute Docker Linux ARM64,
réseau `none`, et conserve les sorties utiles dans
`.claude/evidence/g0004-m3/f006-item-scope-nov27` jusqu’à acceptation.

Le banc `a5ad94d1b963` confirme le rouge attendu sur
`767937e572133230ed2c0d9d9cca928e7a68a31d` avec
`cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_004_result_visibility`.
Le cas nominal atteint sa première assertion. Le cas `value` dans
`after_batch` retourne `[]` au lieu d’`IterationLocalRead(rows)` au pointeur
`/body/after_batch/inputs/batch/path`. Résultat 3 réussites, 1 échec,
0 ignoré, code 101. Le même écrivain reprend la correction dans la passe
de visibilité et doit garder les témoins de résultat existants.

Le deuxième témoin `be9104c46e7bf5ef5f9ca69fa8f989dd4e068e69`
rejoue la même commande. Les chemins de la fixture imbriquée et de sa
mutation atteignent les assertions. Les trois lectures interdites restent
sans diagnostic avant correction. Le total est 3 réussites, 2 échecs,
0 ignoré, code 101. `/root/m2_standards_c2` reçoit les deux rouges observés.

Les 32 essais du Harness passent sur `f1c2ea41c944b3a4fbb424aed952a1aa296ddf08`.
Le contrôle de formatage rend 1 sur l’expression `matches!`. La revue
indépendante de `/root/m2_spec_c2` confirme le contrôle de `items_path`,
les portées imbriquées, la ligne, le lot et la conservation de `/results`.
Elle relève le refus de l’objet `/items/<node_id>` depuis `body`, où le
contrat expose cet objet. ROOT renvoie le lot au même auteur pour un témoin
rouge de cette lecture, puis la correction et le formatage. La preuve de
portée reste ouverte.

`ae21dcb2bf9241bf0569ee4fe07c28684d340624` fournit le troisième rouge, avec
5 réussites, 1 échec et 0 ignoré. La lecture entière dans `body` reçoit
`IterationLocalRead(rows)` au pointeur `/body/body/inputs/row/path`.
Le correctif `0767d3f` admet l’objet exact dans sa portée. La même lecture
par le lot ou hors boucle reste refusée. `/root/m2_spec_c2` donne GO et
ROOT applique le dernier formatage au témoin dans `650ec0c`.

Le banc Linux ARM64 `a5ad94d1b963`, réseau `none`, exécute en chaîne ces
commandes sur `650ec0c772dd8fa459e721a312d061ff31f83431`, terminal 0.

```sh
cargo +1.94.1 fmt -p unleash-harness -- --check
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline -p unleash-harness
env CARGO_BUILD_JOBS=2 cargo +1.94.1 clippy --locked --offline -p unleash-harness --all-targets --all-features -- -D warnings
env CARGO_BUILD_JOBS=2 RUSTDOCFLAGS=-Dwarnings cargo +1.94.1 doc --locked --offline -p unleash-harness --no-deps
```

21 tests de décodage, 6 de références et 6 de visibilité passent. Aucun
échec ni cas ignoré. Les trois erreurs observées avant les corrections
sont couvertes. L’interface du compilateur distingue la ligne, le lot,
la portée englobante et l’entrée de boucle. Cela ne qualifie pas encore
le typage du contenu ni une validation par le socket du daemon.

ROOT intègre sur `goal/g0004-m3@cfdbc0bddd4604a45ee41ce8b6842454ebdb5562`.
L’arbre `101473b2a7d2236a9be6eae9d5b33f911217f54f` est identique à celui
du candidat validé. Le diff produit est limité à la passe de visibilité
et à son fichier de test.

La branche de tâche est retirée sans force après contrôle de l’ascendance.
Le checkout emprunté est rendu à `dependency-advisories@a176e7a`. ROOT
retire et vérifie l’absence de la copie Docker de 15 272 Kio et des sept
journaux de 14 263 octets logiques après le dernier lecteur.

### 27 novembre — Persistance CAS du rapport F006

`/root/m2_spec_c2` remet la transaction Store en
`2683b65da9293d59ed943f7505106890d44f3781`, après le témoin seul
`88cf1ea`. Le rapport, sa référence aux octets normalisés, la fin du
pin et le reçu utilisent la même transaction. Le témoin couvre le point
de coupure C1 avant commit et le rejeu du reçu.

Le banc `a5ad94d1b963` Linux ARM64 sans réseau exécute
`cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft`.
11 réussites, aucun échec ni ignoré. Clippy strict sur la bibliothèque
et la même cible rend 0. `cargo +1.94.1 fmt -p unleash-store -- --check`
rend 1 sur des lignes du candidat et de son parent.

Le même auteur, Codex2, a porté la tranche Store contre
`goal/g0004-m3@e25e4ad` en `fbdacb83c7b1c45bdde3a69afa122e4c902ac862`,
sur `task/g0004-m3/f006-report-cas-port` dans le checkout existant
`g0003-m2-forbidden-run`. Cinq fichiers Store, aucun changement SQL.
Le témoin ajoute le rejeu après réouverture du Store, pin déjà consommé.
La branche source reste à `2683b65`. La tranche attend ses propres
gates et revues. Le compilateur et la publication nominale restent ouverts.

Les revues indépendantes demandent la vérification CAS dans
`spawn_blocking` pour l’entrée asynchrone et des assertions sur
les deux pins. `125e282` applique ces corrections. Les 18 tests
passent. Clippy relève un `panic!` dans le seul préparateur de fixture,
corrigé en `a656428dfe18ccbdaab621be42355850c5aebe8e`.

`/root/m3_report_cas_spec` et `/root/m3_report_cas_standards`
acceptent le correctif. Le rejet d’un pin d’un autre rapport et le
rollback C1 laissent zéro rapport, reçu et référence. Les deux pins
restent tenus. Au commit, seul le pin exact est libéré. Le redémarrage
et le rejeu restituent les octets, la référence et le reçu d’origine.
La lecture et le calcul du digest dans le port asynchrone passent
sur le pool bloquant entre le premier lookup du reçu et la transaction.

Le banc `a5ad94d1b963`, Linux ARM64 sans réseau, rend terminal 0 sur
`a656428`. Sept migrations et onze cas de brouillon réussissent, aucun
échec ni cas ignoré. Rustfmt, Clippy strict et rustdoc strict passent.

```sh
cargo +1.94.1 fmt -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft --test t_f002_005_migrations -- --test-threads=2
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f006_workflow_draft --test t_f002_005_migrations -- -D warnings
env RUSTDOCFLAGS=-Dwarnings cargo +1.94.1 doc --locked --offline -p unleash-store --no-deps
```

ROOT compose sur `goal/g0004-m3@bbf121388118aa47eb769b4228c59318e24ad36c`.
L’arbre `66077f4d4339df73133f8df571dc4a21d4b79f26` est identique
au candidat testé. Le port ne modifie aucune migration. Le
raccord du compilateur à la commande et la publication nominale
restent des travaux ouverts.

ROOT retire sans force `task/g0004-m3/f006-report-cas-port` après
contrôle d’ascendance. Le checkout emprunté revient propre à
`f006-derived-draft@2683b65`, où les travaux de publication sont
conservés. Les trois journaux provisoires du port, 10 353 octets
logiques, sont retirés après examen et inscription des preuves.

### 27 novembre — Lecture du rapport de validation F006

La lecture de l’arbre `bbf1213` confirme que le Store expose le
rapport et le watermark dans le même snapshot. La route
`GetWorkflowValidation` ne les expose pas encore sur le socket.
ROOT réutilise `.claude/worktrees/g0003-m2-forbidden-run` sur
`task/g0004-m3/f006-validation-read@bbf1213`. La branche de
publication `f006-derived-draft@2683b65` reste conservée.

`/root/m2_spec_c2`, Codex2, parent `/root`, écrit le témoin socket
seul avec une fixture de workflow canonique. Il exige de relire
le même rapport et le watermark qui couvre le commit après arrêt
et redémarrage, avec les digests du brouillon et des octets JCS.
ROOT observe le rouge sur la requête absente puis qualifie la
route. `/root/m3_report_cas_spec` lit en parallèle la couture
du compilateur pour la définition normalisée, ses bornes et
son catalogue applicable. La fixture de lecture est produite
par le Store et garde une portée distincte de la compilation.

Le témoin seul `ee377a5811b9a96ee45908435cda8f45ab2d68c7`
compile dans `a5ad94d1b963`, Docker ARM64 hors réseau. La première
lecture échoue à la ligne 467 avec `InvalidArgument`, requête
inconnue. Zéro réussite, un échec, deux filtrés, terminal 101.
`97c35e0bc4966beae8d09a6b2c14431cb4395eff` raccorde la garde QueryState
et rend le rapport et le watermark issus du même snapshot Store.
L’auteur libère le checkout. `/root/m4_pagination_verify_c2` et
`/root/m2_standards_c2` prennent les revues Spec et Standards en
lecture seule pendant la qualification Docker des trois cas.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc t_f006_007_reads_retained_normalized_report_after_restart -- --exact
```

ROOT réutilise le checkout propre `.claude/worktrees/g0003-m2-rendezvous-linux`
sur `task/g0004-m3/f006-compiler-normalization@bbf1213`. La ref
`task/g0003-m2/rendezvous-linux@2130585` est conservée. Codex2,
`/root/m3_report_cas_spec`, parent `/root`, écrit le témoin T-F006-007
dans le Harness. Deux ordres de clés du document merge-only avec
le même catalogue de fixture doivent donner les mêmes octets
canoniques et bornes, sans étape métier ajoutée. L’entrée Rust pure
`compiler::compile_workflow` reste à créer. Le rouge attendu est
son absence. Le catalogue réel et le raccord à la commande de
validation gardent leurs propres validations.

Spec et Standards acceptent la lecture sur `97c35e0`. Rustfmt
et les trois cas IPC passent. Clippy strict demande de retirer
l’attente inutilisée `clippy::unwrap_used` dans le témoin.
`688fc14ae5acf27519c8bbce20b5c4c345bce803` retire seulement cette
annotation. Les trois contrôles Docker passent sur ce SHA dans
`a5ad94d1b963`. Trois cas exécutés et réussis, aucun cas ignoré.
La fixture vérifie l’égalité du rapport et le watermark après
redémarrage et masque le rapport dans un autre projet autorisé.

```sh
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f006_workflow_draft_ipc -- -D warnings
```

ROOT intègre `goal/g0004-m3@a1cb14ffac2f2774321bdb486464189cdd1088ff`,
arbre testé `ee2c859fbc3f4a8c6e2d813629fe0b4eb40709d5`. Le candidat
ne touche qu’au daemon et à son test. Le compilateur reste ouvert.
`87b4f9fd045be9b73f9029f8582abbefd12bcac8` apporte le témoin seul
avec les octets JCS et le digest attendus, les bornes 5/100 et la
séquence `develop`, `merge`. Le test Harness est transféré dans le
banc et ROOT observe le premier résultat.

Dans `a5ad94d1b963`, le témoin `87b4f9f` rend E0432 sur l’entrée
`compiler::compile_workflow`. Zéro essai exécuté, terminal 101.
L’auteur reprend la première tranche du compilateur dans ce même
checkout. La preuve exige une résolution des versions de la fixture,
une borne calculée et des octets canoniques déterministes. La route
de publication ne dépend pas encore de cette API.

```sh
cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_007_compiler_normalizes_merge_only
```

Le lot de lecture F006 est clos. La branche `f006-validation-read`
est supprimée après contrôle de l’ascendance. Le worktree emprunté
`.claude/worktrees/g0003-m2-forbidden-run` est retiré sans force.
Son absence physique et son absence du registre Git sont vérifiées.
Il reste 21 worktrees inscrits. Les trois journaux de lecture,
9 390 octets logiques, sont retirés après consignation et dernier
usage. Le banc réutilisé conserve le cache partagé pour le
compilateur. La branche de publication est conservée.

Le port pur `f03c3ae7b5324442a44c4ab55ce6448fb1982c7c` passe
le témoin nominal, une réussite dans Docker, terminal global 1
sur Rustfmt. Clippy strict est vert. Son périmètre est v1 avec
séquences, tâches et liaisons fixes. La revue Spec relève la
comparaison brute des AST après JCS. Deux littéraux numériques
équivalents comme `1.0` puis `1` divergent dans `serde_json::Value`.
L’auteur prépare un témoin séparé avec une entrée autorisée de
skill. ROOT garde l’intégration ouverte jusqu’à ce contrôle et à
sa correction. Le port reste isolé de la commande produit.

Le témoin `e852d95b27c6247f21601b60c13b42345d34240f` qualifie la
forme `number` de la fixture de skill, puis exige le même résultat
pour `1` et `1.0`. `a5ad94d1b963` reproduit
`NormalizationChangedDefinition` sur `1.0`, un échec, zéro
réussite, un filtré. ROOT rend la correction à l’auteur avec
les trois validations à rejouer sur les deux cas.

```sh
cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_007_compiler_normalizes_merge_only -- numeric_skill_input_preserves_value_across_json_spellings --exact
```

Le sondage macOS `lsof` lancé avant le retrait du checkout de
lecture reste immobilisé en entrée-sortie après un avertissement
sur un montage SMB Time Machine. ROOT a demandé l’arrêt au seul
processus de sondage. Le retrait sur disque et dans le registre
Git est confirmé indépendamment du sondage.

`77ce8dd8e4164312450edbc6368eef8a8774e409` corrige la comparaison
des littéraux de tâche. La revue accepte l’égalité numérique
avec les entiers exacts, l’ordre et les autres champs typés.
Les deux cas Harness passent sur ce SHA dans `a5ad94d1b963`,
zéro échec ni cas ignoré, et Clippy strict rend 0. Rustfmt
signale quatre hunks. L’auteur ne modifie que le formatage
pour la dernière validation.

ROOT compose le formatage `83ba0a6b18f2ce136a94b5e146ecb61245c64ebb`
sur `a1cb14f`, puis qualifie l’arbre
`668040731f3894f764b170ac4622effc809bbd15` dans `a5ad94d1b963`.
Sur `d92fafabfe4c2d4063ed174607b9598045737170`, les deux cas
d’intégration Harness passent et la cible lib ne contient aucun
test unitaire. Zéro échec ni cas ignoré. Rustfmt et Clippy strict
rendent 0. ROOT promeut le SHA vérifié sur `goal/g0004-m3`.
La comparaison accepte les deux écritures d’une même valeur
numérique dans les entrées de tâche et conserve les octets
définis par JCS. Le port v1 à liaisons fixes reste indépendant
du catalogue réel, des gardes typées et de la commande produit.

```sh
cargo +1.94.1 fmt -p unleash-harness -- --check
cargo +1.94.1 test --locked --offline -p unleash-harness --lib --test t_f006_007_compiler_normalizes_merge_only
cargo +1.94.1 clippy --locked --offline -p unleash-harness --lib --test t_f006_007_compiler_normalizes_merge_only -- -D warnings
```

ROOT retire `f006-compiler-normalization` après contrôle de son
ascendance. Le worktree emprunté `.claude/worktrees/g0003-m2-rendezvous-linux`
est supprimé sans force, avec une absence sur disque et dans Git
vérifiée. Le registre compte 18 worktrees. La ref d’origine
`rendezvous-linux@2130585` est conservée. Les cinq journaux de
normalisation, 11 538 octets logiques, sont retirés après dernier
usage. Le banc garde son cache partagé pour les travaux suivants.

### 27 novembre — Résolution du catalogue figé

`/root/m3_report_cas_spec` reprend en lecture seule (Codex2, parent
`01a1eeb2-a996-7291-9f6d-1e99f6534683`). Sur `goal/g0004-m3@d92fafa`,
il précise le producteur du manifeste et sa résolution par portée et digest
avant `ValidateWorkflowDraft`. Le rapport doit indiquer le premier témoin
réalisable, ses sources et les dépendances ouvertes. Aucun test dans cette
phase. ROOT réserve le checkout propre `.claude/worktrees/g0003-m2-green-line`
sur `task/g0004-m3/f006-catalogue-snapshot` à ce SHA. La ref d’origine
`task/g0003-m2/green-line@d4a8cac` est préservée. Le checkout sera rendu
après qualification, intégration et fin d’usage.

La lecture confirme que V024 retient déjà les octets exacts du
catalogue par projet et empreinte. Le producteur manque. ROOT fixe
la première tranche IPC à un brouillon syntaxiquement invalide et
un registre vide. Après `ValidateWorkflowDraft` avec référence nulle,
le reçu et le rapport `invalid` doivent survivre au redémarrage.
Une nouvelle commande doit pouvoir réutiliser l’empreinte obtenue.
`/root/m3_report_cas_spec` possède le seul fichier
`tests/t_f006_workflow_draft_ipc.rs` pour le témoin rouge
`t_f006_007_validation_persists_invalid_draft_and_reuses_exact_catalogue`.
ROOT exécutera
`cargo test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc t_f006_007_validation_persists_invalid_draft_and_reuses_exact_catalogue`
en Docker hors réseau, dans `.claude/evidence/g0004-m3/nov27-validation-command/`.
Le catalogue avec des entrées et la compilation d’une définition
valide exigent encore la résolution des versions et objets épinglés.

### 28 novembre — Validation du brouillon sur la commande IPC

Sur `0c3b63a`, transféré au banc `a5ad94d1b963` sous `m3dev`,
le témoin exécute un cas et échoue sur la commande inconnue, code 101.
Journal `nov27-validation-command/red.log`. Le mandat vert inclut
le routage, le diagnostic syntaxique et l’engagement atomique du
rapport pour catalogue vide. Le port de rejeu qualifié est ajouté au
périmètre de `workflow_validation.rs` pour réutiliser le classificateur
existant avant toute préparation. ROOT garde les vérifications Docker.

Le candidat `4aa75ed` passe les quatre cas IPC, zéro ignoré. Rustfmt
trouve deux écarts corrigés ensuite sur `d329e0d`. Spec confirme la
lecture du rapport après reprise et le rejeu. Standards relève le
motif `OPERATION_NOT_AUTHORIZED` pour une passe absente. Le témoin
`8b361f2` demande `CAPABILITY_UNAVAILABLE` et vérifie l’absence de
rapport. Le transfert échoue pendant la coupure SMB, puis sur une
écriture dans `/work` après la reprise. Le test reste `not_run`.

### 28 novembre — Reprise du témoin d’indisponibilité F006

Le banc `3ddb8d3869d9` en mémoire exécute
`cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc t_f006_validation_reports_unavailable_semantic_pass -- --exact`
sur `8b361f2`. Code 101 pendant la compilation de `aws-lc-sys`
avec une erreur I/O sur les en-têtes C. Le cas reste non exécuté.
Rustfmt signale un seul découpage d’import. `/root/m3_report_cas_spec`
remet `8fb8d510fadb562aa78fb9605dc41d5bdbbebe31`.
Après nouveau transfert du SHA, `cargo +1.94.1 fmt --all -- --check`
rend 0. Le texte de l’assertion et la production sont inchangés.
Compilation (`../../../evidence/g0004-m3/nov27-validation-command/8b361f2-capability-red-tmpfs.log`)
· Rustfmt (`../../../evidence/g0004-m3/nov27-validation-command/8fb8d51-fmt-tmpfs.log`)

### 28 novembre — Parcours Overview et Workflows intégré à M3

Le témoin test seul `787016d79d2116706d26f6ad6053f8416dc67e71`
exécute une pause, ouvre et relit un run dans Workflows et revient à
Overview. Toutes les réponses passent par le canal de la boucle TUI.
Dans Docker Linux ARM64, un test atteint l’assertion de rendu et échoue
sur « pause demandée · en attente du reçu » (101). Le marqueur de mission
était identique avant et après le reçu. `/root/m2_spec_c2` porte le
libellé de l’issue dans le marqueur en `0681723` et applique le seul
découpage du chaînage de test demandé par Rustfmt en `23467fd`.
`/root/m2_standards_c2` confirme le canal actif, l’unique mutation,
le même command_id et le même receipt_id. La mission reste active en
révision 4 après le reçu Accepted révision 5.

ROOT compose dans le checkout TUI réutilisé. Les huit chemins modifiés
sont sous `crates/unleash-tui`. La composition des parents
`d92fafa` et `23467fd` conserve à l’octet l’arbre TUI revu. Le banc
`3ddb8d3869d9` sans réseau utilise son tmpfs et le registre Cargo existant.
`1206e6913ae6bec854a0b1c11d4d954d45c8e0b1`, arbre
`651c879ce4001febcb88450a17f55d0c8215cff1`, rend 19 réussites,
zéro échec, zéro ignoré (5 unitaires, 3 Overview, 11 intégration TUI).
Rustfmt et Clippy strict rendent 0, marqueur terminal du banc 0.
`git diff --check` réussit. ROOT intègre cet arbre par avance rapide sur
`goal/g0004-m3` et vérifie SHA et arbre après la fusion.

```sh
cargo +1.94.1 test --locked --offline -p unleash-tui
cargo +1.94.1 fmt --all -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-tui --all-targets --all-features -- -D warnings
```

Reproduction du rouge à `787016d` :
`cargo +1.94.1 test --locked --offline -p unleash-tui --test t_f015_001_overview t_f015_001_overview_pause_survives_workflows_navigation -- --exact`.
Cargo hors réseau, `CARGO_INCREMENTAL=0`, profils dev/test sans débogage
et quatre jobs. Le témoin utilise `TestBackend` 120×40, un snapshot
injecté et un canal mémoire. Le démarrage IPC et la WebView native
restent à qualifier.

ROOT retire `task/g0004-m3/tui-overview-compose` et
`task/g0006-m5/tui-workflows-composition` après la qualification. Les
deux refs absentes sont vérifiées. La branche source historique distincte
est conservée. Le checkout porte désormais `task/g0004-m3/tui-startup-snapshot`
sur `1206e69`, pour la première lecture `GetStateSnapshot` en connexion.
Le cache Docker en mémoire et la source TUI restent utilisés par ce lot.
Après examen des preuves et remise des lecteurs, ROOT retire les quatre
journaux bruts du parcours TUI (18 431 octets logiques). Leur absence
est vérifiée. Les SHA, les commandes, les résultats et les limites
figurent dans cette section.

### 28 novembre — Chargement initial de l’aperçu TUI

`/root/m2_spec_c2` écrit le témoin `44b43d9` dans le checkout
`g0006-m5-tui-overview` déjà réservé à la suite de la composition.
Dans Docker, le filtre suivant rend un échec, code terminal 101.
Après la notification de connexion, le canal ne contient aucune
demande `GetStateSnapshot`.

```sh
cargo +1.94.1 test --locked --offline -p unleash-tui --test t_f015_001_overview t_f015_001_loads_overview_once_per_connection -- --exact
```

`bb511ae` raccorde `Connected` à la lecture et le worker au
client `get_state_snapshot`. Le worker retransmet le snapshot et son
watermark, ou le refus typé. Il garde une tentative par session et
n’ouvre pas de session pour une demande de bootstrap devenue ancienne.
`/root/m2_standards_c2` accepte ce raccord en lecture seule. Le
témoin injecte les réponses de deux connexions, vérifie les révisions 4
et 5, les watermarks 42 et 43, une lecture par connexion et zéro mutation.

Rustfmt signale le seul découpage d’un appel dans la fixture.
`c2a8124b94914ec4f00b6ea9c04dbd3173f9496e` applique ce découpage.
Le même banc Docker ARM64 rend 20 succès, zéro échec, zéro ignoré
(5 unitaires, 4 Overview, 11 intégration), Rustfmt et Clippy strict
verts, terminal 0.

```sh
cargo +1.94.1 test --locked --offline -p unleash-tui
cargo +1.94.1 fmt --all -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-tui --all-targets --all-features -- -D warnings
```

ROOT fusionne sur `goal/g0004-m3@0ee55b34b71c960e74992f944d0c859911f77b35`
et vérifie l’arbre identique `c88169cd32575ae7c2e9dc47e7a9e0c1ac87bcc1`.
La ref `task/g0004-m3/tui-startup-snapshot` est retirée et son
absence vérifiée. Le checkout reste disponible pour qualifier la
lecture du worker sur un socket de fixture avec le bon watermark.
La preuve actuelle du démarrage repose sur le canal mémoire.
Après remise des lecteurs, ROOT retire les trois journaux bruts
du test de démarrage (10 112 octets logiques). Les commandes et
résultats restent dans cette section.

### 28 novembre — Témoin du worker TUI sur socket de fixture

ROOT réutilise le checkout `g0006-m5-tui-overview` sur
`task/g0004-m3/tui-startup-worker@0ee55b3`. `/root/m2_spec_c2`,
Codex2, parent `/root`, écrit uniquement le témoin
`t_f015_001_worker_loads_startup_snapshot_once_per_session`
dans `crates/unleash-tui/tests/tui_vertical_slice.rs`. Le
client de test reçoit le résultat complet et le watermark
du daemon de fixture. Le test vérifie une seule lecture initiale
sur la session, avec une lecture suivante comme barrière.
ROOT tient le banc et confirme le résultat avant intégration.
La preuve attendue est bornée au worker et au socket de fixture.

`/root/m2_spec_c2` remet `fa4f543`. La revue indépendante de
`/root/m2_standards_c2` confirme les deux lectures observables,
le résultat entier, le watermark 42 et la jointure bornée du
worker. Rustfmt requiert un découpage dans le témoin, repris
à l’identique dans `609b1b55473ae895d7f143b57ec1e9f3e7748ebd`.
Dans le banc Docker Linux ARM64 sans réseau, le candidat passe
21 tests (5 unitaires, 4 Overview, 12 intégration), zéro échec
et zéro ignoré. Le nouveau témoin passe sur le worker et le
client réels avec la fixture Unix. La reconnexion et le daemon
produit demeurent à qualifier par leurs propres parcours.

```sh
cargo +1.94.1 fmt --all -- --check
cargo +1.94.1 test --locked --offline -p unleash-tui
cargo +1.94.1 clippy --locked --offline -p unleash-tui --all-targets --all-features -- -D warnings
```

La suite, Rustfmt et Clippy strict rendent terminal 0.
ROOT intègre `ff52ad9d2fd6198667374c659c29d9061b8f671e` sur `goal/g0004-m3`,
avec l’arbre identique au candidat `32318ddfbc1cee102503e8568b8d12f7c50db47b`.
`git diff --check` passe. La branche `task/g0004-m3/tui-startup-worker`
est supprimée et l’absence de la ref est vérifiée.

Le checkout TUI `.claude/worktrees/g0006-m5-tui-overview` est
propre et son travail intégré. Le retrait physique reste ouvert.
Son entrée Git désigne le montage SMB d’origine, inaccessible.
Le même dépôt reste accessible sous `/Volumes/personal_folder-1`.
ROOT reprendra le retrait ciblé après retour du montage enregistré.
La réparation Git 2.53 parcourt aussi le registre des autres
worktrees, dont certains conservent leur travail.
[Implémentation de Git 2.53](https://github.com/git/git/blob/v2.53.0/builtin/worktree.c#L1334-L1350)

ROOT retire la source Docker temporaire TUI
(13 190 121 octets logiques) et les deux journaux bruts du
témoin du worker (5 128 octets). Absences vérifiées. Le cache
Cargo commun reste disponible pour les candidats daemon. La trace
de qualification avec SHA, commandes et compteurs reste ci-dessus.

### 28 novembre — Typage des guards du statut

ROOT réserve `task/g0004-m3/workflow-guard-types` depuis `ff52ad9`
dans le checkout propre `.claude/worktrees/g0006-m5-tui-overview`.
`/root/m3_ast_c2` (Codex2 Sol 6.2 Max, parent `/root`) possède
le seul fichier `crates/unleash-harness/tests/t_f006_007_compiler_normalizes_merge_only.rs`
pour la phase rouge de REQ-COMP-004 et T-F006-004. Il remet
`c917740691455bc755b801bc4fc02c419491d897`, diff propre et écriture
libérée. Le témoin utilise la définition v1 et le catalogue de fixture.
Il couvre le statut textuel d’un résultat visible, une égalité et une
appartenance compatibles, une égalité imbriquée avec un entier et une
comparaison d’ordre sur le statut. ROOT possède le banc, l’intégration
et le retrait du checkout après le retour du montage enregistré.
Les preuves temporaires ont été produites dans
`.claude/evidence/g0004-m3/nov28-guard-types/`.

En parallèle, `/root/m2_spec_c2` (Codex2, parent `/root`) examine
l’accès Store de la reprise pour préparer l’option MySQL, sur `ff52ad9`
en lecture seule. `/root/m3_report_cas_standards` (Codex2, parent
`/root`) confirme en lecture seule que les six archives natives
AWS LC et SQLite trouvées dans le cache Docker rendent toutes EIO à la
lecture. Aucun cache natif exploitable n’a été établi sur ce banc. Le
prévol tmpfs existant réussit encore sur `3ddb8d3869d9`.

La compilation Harness de `c917740` aboutit dans le banc Linux ARM64
sans réseau. Le filtre `t_f006_004_compile_` du binaire
`t_f006_007_compiler_normalizes_merge_only` donne un succès, un échec,
zéro ignoré et deux filtrés sous Cargo 1.94.1. Les deux comparaisons
incompatibles ressortent `Ok(())`. ROOT rend le même checkout à
`/root/m3_ast_c2` pour le correctif, en écriture exclusive dans
`crates/unleash-harness/src/compiler/` et le témoin attribué. Le
diagnostic doit pointer sur `/path` jusqu’aux comparaisons imbriquées.

`8ea4a7d` ajoute le diagnostic et partage le parcours des guards avec
les deux passes existantes. La revue indépendante
`/root/m2_standards_c2` (Codex2, parent `/root`) valide le périmètre et
demande l’identifiant de producteur typé. Le formateur passe sur
`7d4a09f`. La suite Harness passe ses 41 tests, zéro échec et zéro
ignoré, avant que Clippy strict exige deux points-virgules. Rustdoc
reste à exécuter. `/root/m3_ast_c2` reprend ces deux points et la
compatibilité du texte affiché pour les anciens diagnostics.

`7a5f44d9227532f235657b4aaf09cf7352c4ed60` contient le fix final. La revue
indépendante confirme `Identifier`, le texte historique, la portée des
lectures de statut et les pointeurs des comparaisons imbriquées. ROOT
observe 41 tests réussis, zéro échec et zéro ignoré dans Docker Linux
ARM64, Rust 1.94.1, réseau `none`. Les deux témoins du rouge réussissent.
Rustfmt, Clippy strict et rustdoc sont verts. Le lot couvre le statut
textuel de la garde de fin dans le sous-ensemble v1 séquence/tâches.
Le typage des sorties contractuelles et le raccord IPC restent ouverts.

```sh
cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_007_compiler_normalizes_merge_only t_f006_004_compile_
cargo +1.94.1 fmt -p unleash-harness -- --check
cargo +1.94.1 test --locked --offline -p unleash-harness
cargo +1.94.1 clippy --locked --offline -p unleash-harness --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-harness --no-deps
```

ROOT intègre `6fa42fa351b697517c5cd5dcc657004e8e098b39` dans
`goal/g0004-m3`. Arbre vérifié identique au candidat qualifié,
`7b26c2911dbc62e11aaac3c66d69b8ebe95e6fff`. Le worktree TUI est de
nouveau propre sur le goal. Sa clôture physique attend le montage SMB
enregistré. La branche de tâche intégrée et les quatre journaux
temporaires sont retirés après vérification (17 952 octets logiques).
ROOT confirme l’absence de la ref, du pack et de la source temporaire
dans Docker (13 223 889 octets logiques). Le cache Cargo partagé reste
disponible pour les candidats daemon et le témoin de reprise SQLite.

### 28 novembre — Oracle SQLite pour le port MySQL

`/root/m2_spec_c2` identifie l’entrée de reprise du daemon comme premier
port à isoler dans le Store. Sa transaction engage ensemble le mode,
l’instance, le boot, l’époque et `DaemonRecoveryStarted`. ROOT réserve le
checkout existant `.claude/worktrees/g0003-m2-green-line` à
`task/g0004-m3/mysql-recovery-oracle` depuis `ff52ad9`. La branche et les
sources du catalogue F006 à `8fb8d51` restent disponibles pour leur
qualification. L’agent Codex2 est seul écrivain du témoin
`crates/unleash-daemon/tests/t_m1_revise_project_ipc.rs` pour le mandat
T-F001-005/F002. Il précise l’oracle du redémarrage avant un refactor Store.
ROOT qualifie le filtre exact de redémarrage dans Docker lorsque le
compilateur C est disponible. L’adaptateur MySQL reste à réaliser.

L’agent remet `a2aca04d03842b7ddcd98f021b0347437a34bfdd`, test seul.
Le témoin vérifie l’époque 1 puis 2, deux paires
`DaemonRecoveryStarted` → `DaemonReady` dans le même journal avant le
watermark de lecture, l’instance et la causalité de chaque paire. Les
assertions du projet, du reçu et de son rejeu sont conservées. Le boot
persisté reste hors de l’observation IPC. Dans le banc Linux ARM64,
`cargo +1.94.1 fmt -p unleash-daemon -- --check` termine à 0. L’essai
fonctionnel reste non exécuté en attendant le SDK C. ROOT garde la branche
du test et sa source exacte dans le banc. Le checkout est rendu propre à
`task/g0004-m3/f006-catalogue-snapshot@8fb8d51`.
[Qualification ultérieure](#28-novembre--oracle-sqlite-qualifié-et-transaction-de-reprise)

`/root/m3_report_cas_standards` accepte statiquement les assertions du
témoin. ROOT confirme le seed SQLite à l’époque 1 et au mode `ready`.
La revue confirme le mode `stopped` après arrêt gracieux, la causalité
et la frontière du watermark. La preuve d’exécution reste à produire.

### 28 novembre — Typage des sorties déclarées

ROOT réserve le checkout existant `.claude/worktrees/g0006-m5-tui-overview`
sur `task/g0004-m3/workflow-output-types` depuis `6fa42fa`.
`/root/m3_ast_c2` (Codex2 Sol 6.2 Max, parent `/root`) est seul écrivain
du témoin de `compile_workflow` dans
`crates/unleash-harness/tests/t_f006_007_compiler_normalizes_merge_only.rs`.
Il couvre la sortie entière déclarée par l’entry_skill exact du catalogue,
lue sur la tâche puis sur la séquence englobante. ROOT exécute la phase
rouge dans Docker, puis qualifie et intègre le résultat. Les preuves du
lot sont regroupées dans `.claude/evidence/g0004-m3/nov28-output-types/`.

`/root/m3_report_cas_spec` (Codex2, parent `/root`) lit séparément le
candidat daemon `8fb8d51` et le jalon pour localiser le port
rôle/entry_skill et le premier témoin nominal de `ValidateWorkflowDraft`.
L’écriture du raccord attend ses dépendances. Dans le banc, la lecture
de la base de métadonnées des paquets Debian rend toujours EIO. Le banc
en mémoire reste disponible pour le Harness.

`a8a5f4d85041876c1c0c9d61cc52b9a73c4b15b9` accepte les comparaisons
compatibles mais aussi les deux chaînes à la place de l’entier déclaré.
La compilation et le témoin s’exécutent dans Docker Linux ARM64. Un
échec métier, zéro ignoré, quatre filtrés, terminal 101.
`/root/m3_ast_c2` reprend le compilateur et ce témoin sur la même branche
pour associer les types explicites aux sorties du dernier enfant et de
sa séquence, avec diagnostic localisé.

La revue du raccord daemon identifie le lecteur du registre publié
`workflow_validation_registry.rs` et la résolution du rôle et de son
entry_skill dans `workflow_run_plan.rs`. Le premier cas IPC peut utiliser
la paire publiée par la fixture F005 et vérifier un rapport invalide à
`/completion/success_when/path` avec la référence épinglée du catalogue.
L’ouverture du cas `valid` exige aussi la vérification des capacités,
des droits et des contrats. Le SDK C reste requis pour ces essais.

`d55189693afd3719fa4a2110865ad83b586850a7` rattache les gardes au schéma
de l’entry_skill résolu par rôle et version exacte. Références et
visibilité passent avant le typage. La séquence hérite du dernier
enfant, y compris s’il s’agit d’une séquence imbriquée. La revue Spec
de `/root/m3_report_cas_spec` et la revue Standards de
`/root/m2_standards_c2` confirment le diagnostic, le maintien du statut
et les chemins échappés. `d940dc7` applique les deux mises en forme
demandées par Rustfmt. La composition `78688c9352eea882fcc58b528346e847600e60c7`
conserve le verdict F008 intégré.

ROOT constate 47 tests réussis dans Docker Linux ARM64 sans réseau,
zéro échec et zéro ignoré. Les deux témoins F006 distinguent les
contrats des enfants et couvrent les séquences imbriquées et les
propriétés échappées. Rustfmt, Clippy strict et rustdoc passent.
La passe couvre les propriétés d’objets des types explicites
`integer`, `boolean`, `string`, `null`. Les schémas composés ou
référencés et le raccord IPC gardent leur qualification propre.

```sh
cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_007_compiler_normalizes_merge_only t_f006_004_compile_contract_output_
cargo +1.94.1 fmt -p unleash-harness -- --check
cargo +1.94.1 test --locked --offline -p unleash-harness
cargo +1.94.1 clippy --locked --offline -p unleash-harness --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-harness --no-deps
```

ROOT intègre `baaa9bd86688de0e505860ba7dcc93ace1dd1939` sur
`goal/g0004-m3`, arbre vérifié identique à
`a80ee9238a914ea1bd6918d95073f426cf374a3e`. Le checkout TUI
reste propre sur M3. Sa clôture physique attend le montage SMB
enregistré. ROOT confirme le retrait des deux refs intégrées, de
sept journaux et de deux sources temporaires après le dernier
consommateur. Absences vérifiées sur SMB et dans le banc Docker.
Les journaux totalisaient 23 453 octets logiques et les deux
sources 26 472 028 octets logiques. Le cache Cargo partagé,
le candidat catalogue et les preuves daemon en attente restent
disponibles.

### 28 novembre — Verdict des règles de clôture

ROOT réutilise `.claude/worktrees/g0003-m2-green-line` pour
`task/g0004-m3/f008-contract-verdict` à partir de `6fa42fa`. Le
candidat `f006-catalogue-snapshot@8fb8d51` garde sa ref et ses preuves.
`/root/m2_spec_c2` (Codex2 Sol 6.2 Max, parent `/root`) possède
`crates/unleash-harness/src/contract/{mod,verdict}.rs` et le témoin
`tests/t_f008_006_contract_verdict.rs`. REQ-CONTRACT-006 et T-F008-006
couvrent le verdict obligatoire, la décision distincte sur une preuve
inconnue et l’absence d’effet des règles informatives sur la clôture.
ROOT vérifie dans Docker et intègre sur M3. Le pack temporaire est
`.claude/evidence/g0004-m3/nov28-contract-verdict/`.

Le candidat rouge `1833d762d9b48d2cbd838d4a405468e4869e93c9` rend un test
réussi et trois échecs métier dans Docker. Le corps temporaire rend
`Pass/Allowed` pour trois décisions attendues, `Unknown/Failed`,
`Fail/Failed` et `Unknown/NeedEvidence`. Zéro ignoré, terminal 101.
`/root/m2_spec_c2` reprend la branche pour implémenter l’agrégation et
conserver les résultats individuels.

`b101a22` implémente le pli en un passage. Le verdict `Unknown` reste
distinct d’une décision `Failed` lorsque la politique le demande. La
revue Spec de `/root/m4_pagination_verify_c2` confirme les priorités et les
oracles. La revue Standards de `/root/m2_standards_c2` relève que des
champs publics permettraient de fabriquer un verdict incohérent.
`a1916c8` privatise la sortie et les accesseurs en lecture préservent les
quatre assertions. ROOT applique le seul découpage de Rustfmt en
`ecc803b82ba6ba98674a6391a7e60f4d25161a05`.

Sur ce SHA dans Docker Linux ARM64 sans réseau, les 45 tests Harness
passent, zéro échec et zéro ignoré, y compris les quatre tests de
clôture. Rustfmt, Clippy strict et rustdoc passent. Les résultats
individuels sont conservés. Les résultats inconnus sont fournis par
les témoins. La lecture des preuves et la transition effective du run
gardent leurs propres essais.

```sh
cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f008_006_contract_verdict
cargo +1.94.1 fmt -p unleash-harness -- --check
cargo +1.94.1 test --locked --offline -p unleash-harness
cargo +1.94.1 clippy --locked --offline -p unleash-harness --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-harness --no-deps
```

ROOT intègre `d3802a380cd04e10bb6ac3ce732163bb2abd185c` sur
`goal/g0004-m3`, arbre `c8e91ad3798a9e734115105832a27e72761405ee`
identique au SHA essayé. Le checkout retourne à
`task/g0004-m3/f006-catalogue-snapshot@8fb8d51`.

### 28 novembre — Évaluation et sélection des gardes F005

ROOT reprend les checkouts existants. `/root/m3_ast_c2`, Codex2
Sol 6.2 Max, parent `/root`, écrit dans
`.claude/worktrees/g0006-m5-tui-overview` sur
`task/g0004-m3/f005-guard-evaluation`, base `baaa9bd`.
REQ-WF-003, AC-F005-003 et T-F005-003 demandent le calcul des gardes
sur une projection figée. Présence de `null`, absence confirmée et
observation inconnue restent distinctes. Les comparaisons vérifient
les scalaires, les opérateurs d’ordre, `in` et les erreurs de type.

Le témoin `ae878a96123c8daacdfea1320ad145901919aa18` avec corps
provisoire produit 0 succès, 5 échecs d’assertion, 0 ignoré et
terminal 101 dans Docker Linux ARM64. Les cinq cas atteignent
l’oracle métier. La commande exécutée est
`cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f005_003_guard_evaluation`.
Le même auteur implémente le vert. ROOT possède les validations,
l’intégration et le pack `.claude/evidence/g0004-m3/nov28-guard-evaluation/`.

Le candidat `2d97b7cb34187a316948e51635c8eef5e749771d` passe
les cinq régressions et la suite Harness entière, soit 52 réussites,
0 échec et 0 ignoré. Rustfmt, Clippy strict et rustdoc strict passent
sur le même arbre dans Docker. L’évaluateur propage la première
incompatibilité de type même après un terme booléen décisif.
`/root/m2_spec_c2` et `/root/m2_standards_c2`, Codex2,
rendent les deux revues statiques favorables. Le comportement
après un terme décisif est couvert par ces revues. ROOT intègre
`ea5dbf8c44415c58866c161eefc5e24a433cfda5` sur `goal/g0004-m3`,
avec arbre identique `d44a4d1ca6d7444030a996ba364582bd58442069`.
Le raccord de la projection au moteur garde ses propres essais.

```sh
cargo +1.94.1 fmt -p unleash-harness -- --check
cargo +1.94.1 test --locked --offline -p unleash-harness
cargo +1.94.1 clippy --locked --offline -p unleash-harness --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-harness --no-deps
```

`/root/m4_pagination_verify_c2`, Codex2, parent `/root`, confirme
les cinq oracles de sélection à partir de `baaa9bd`. Le premier vrai
atteint sélectionne sa branche. Un inconnu rencontré suspend le choix
et une incompatibilité remonte l’erreur typée. Le défaut exige que
toutes les gardes soient fausses. Le Store descend actuellement une
séquence jusqu’à sa tâche et refuse une entrée `choice`. La lecture
de la projection et l’activation de la branche restent à raccorder.

Le même agent prépare en parallèle le témoin de sélection sur
`task/g0004-m3/f005-choice` à partir de `ae878a9`. Il est seul
écrivain de `engine/workflow.rs` et de
`tests/t_f005_003_choice_selection.rs` dans le checkout emprunté
`.claude/worktrees/g0006-m5-gui-socle`. La ref GUI
`task/g0006-m5/gui-connection-port@9dc8bb3` est préservée et
reprendra ce checkout après remise. ROOT qualifie le témoin avec
l’évaluateur vert avant d’autoriser le corps du sélecteur.

Le témoin `c7b70a3` est assemblé avec les gardes intégrées sur
`ba7cedb`. La sélection de `fallback` au lieu de `second` pour
[faux, vrai, vrai] produit 0 succès, 1 échec métier et 0 ignoré.
Commande Docker
`cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f005_003_choice_selection`.
Le sélecteur `d173329` arrête les lectures dès la première décision
ou incompatibilité. Les deux revues de `/root/m2_standards_c2` et
`/root/m3_report_cas_standards` confirment sept cas et les préfixes
de lectures. ROOT applique Rustfmt. Après les 53 succès sur
`8de4566`, Clippy exige l’emprunt d’un attendu de test. Le
témoin corrigé sur `a5a0fe9ead23a62046682634d40b56a0eeb1effa`
donne 53 succès, 0 échec et 0 ignoré, avec Rustfmt, Clippy
et rustdoc strict à 0. ROOT intègre `761f220a2e5571095b81a7a417f93de4935e39d6`,
arbre exact `b0f413baebd933fb91f529ea4c063fb4768348c2`, sur M3.
Le sélecteur couvre la branche et la suspension en mémoire.
Le writer d’activation et la projection durable restent à raccorder.

### 28 novembre — Compilation depuis un catalogue publié

En parallèle de F005, `/root/m3_report_cas_spec`, Codex2, parent
`/root`, livre `98cb480258e847e63571a9b3966816995bbd9927` dans
`.claude/worktrees/g0003-m2-green-line`, branche
`task/g0004-m3/f006-catalogue-compiler` issue de `8fb8d51`.
Il change uniquement `t_f006_workflow_draft_ipc.rs`, puis libère
l’écriture. Le cas `t_f006_validation_compiles_against_published_catalogue`
publie les versions exactes du rôle et du skill dans SQLite. Il attend
le reçu `Completed`, le diagnostic `IncompatibleOutput` avec pointeur
`/completion/success_when/path` et le même rapport durable après
réouverture. Le digest est recalculé depuis le manifeste qui contient
les identités et empreintes exactes. Le test reste à exécuter.

`/root/m3_report_cas_standards`, Codex2, parent `/root`, qualifie en
lecture seule la couture Store et compilateur sur `8fb8d51` et
`baaa9bd`. ROOT conserve la commande et le résultat des essais sur
le seul banc Docker dans
`.claude/evidence/g0004-m3/nov28-catalogue-compiler/`.

Avec le SDK temporaire dans Docker, le test
`t_f006_validation_reports_unavailable_semantic_pass` atteint
l’assertion sur `8fb8d51` (0 succès, 1 échec, 0 ignoré, 4 filtrés).
Le rapport est absent. Le motif est `OperationNotAuthorized` alors que
l’échec de capacité attendu est `CapabilityUnavailable`.
`/root/m3_report_cas_spec` corrige le motif des trois branches
d’indisponibilité dans `63d4da10afd8ee498be28359ad751b6bb3b912bb`.
La compilation du nouveau témoin sur `98cb480` relève un E0308 qui
précède son assertion. `ed32931fbc9e9de04aa4e12019ddd88958c78af4`
emprunte la chaîne du digest et maintient toutes les assertions.
Sur `ed32931`, le filtre indisponibilité passe, un succès et cinq
filtrés. Le témoin catalogue publié atteint le refus de résolution
du catalogue à la place du reçu attendu, un échec et cinq filtrés.
Les deux filtres ont zéro ignoré. ROOT compose avec M3 et remet
`2a4612cf575b024394305229321df8e2433d630a` à
`/root/m3_report_cas_spec` pour le vert. Il possède seulement le
service, le module de catalogue, son export et le manifeste Cargo
du daemon. ROOT générera le verrou Cargo dans Docker. Les documents
du rôle et de son skill d’entrée sont relus par empreinte exacte
après sélection du projet, puis fournis au compilateur v1. La
qualification exige le diagnostic typé durable et les régressions
du fichier IPC. Le nominal `valid` et le catalogue d’opérations
conservent leurs critères distincts.

### 28 novembre — Oracle SQLite qualifié et transaction de reprise

Dans le banc Linux ARM64 remis en service, `a2aca04` passe
`cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_m1_revise_project_ipc t_f001_005_create_project_receipt_survives_restart -- --exact`.
Un succès, zéro échec, zéro ignoré, un filtré, terminal 0. Le
renderer réutilisé correspond au même arbre
`6a02bd2f8f025d0cb09b4bf203c99bc77e2ca7c1`. Clippy strict du fichier
et le formatage passent aussi. Les assertions contrôlent les époques
et la causalité autour d’un vrai redémarrage SQLite sur socket.
ROOT intègre `779b6395cea4380f9510ad2f9e51d2656863c094`. Le seul
fichier modifié dans M3 est le témoin. Le Store, le daemon, le
protocole, les manifestes et le renderer sont identiques aux
entrées qualifiées.

Sur la base du témoin vert `a2aca04`, `/root/m2_spec_c2`, Codex2,
parent `/root`, reçoit `task/g0004-m3/mysql-recovery-store-port`
dans le checkout existant `.claude/worktrees/g0008-m7-source-license-spdx`.
La ref M7 `task/g0008-m7/source-license-spdx@d184e1b` est préservée.
L’agent porte uniquement l’entrée atomique et son événement dans
une opération typée du Store, avec le même mode, la même époque,
le même acteur et le même watermark. ROOT contrôle T-F001-005,
T-F001-006, Rustfmt et Clippy ciblé dans Docker, pack
`.claude/evidence/g0004-m3/nov28-mysql-recovery/`. L’adaptateur
et la configuration MySQL restent à réaliser.

Le port `61472cedcf3afcc39b1fe5dbd48a79fe39941f03` passe les
deux témoins `t_m1_revise_project_ipc` et les deux
`t_f001_006_startup_barrier`, zéro échec et zéro ignoré,
ainsi que Rustfmt et Clippy strict du Store et des deux fichiers IPC.
Spec `/root/m3_report_cas_standards` et Standards
`/root/m2_standards_c2` acceptent l’équivalence. Le décodage réemploie
la lecture Store du singleton. L’écart de repli sur une valeur
d’époque négative est exclu par la contrainte SQLite. L’entrée
en reprise et son événement système partagent toujours le commit.
Les transitions de fin de reprise gardent leur propre port à isoler.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_m1_revise_project_ipc
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f001_006_startup_barrier
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --test t_m1_revise_project_ipc --test t_f001_006_startup_barrier -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib -- -D warnings
```

ROOT intègre `6fcd63d62da45d342a2a80c699f9888ab44b4574`,
arbre `6a61f38c5a174b81c86c10d7f00946ab181a383f`. Les entrées
hors Harness sont identiques à celles du port vérifié. Celles
du Harness sont identiques à celles du sélecteur vérifié.
Les refs `f005-guard-evaluation` et `mysql-recovery-oracle` ont
été retirées après leur intégration. L’archive du renderer a été
retirée après comparaison de l’empreinte, 931 840 octets logiques.

ROOT rend les checkouts propres à leurs branches GUI M5 et source
M7 préservées. Les deux refs du choix et du port Store sont
retirées, ainsi que les dix journaux acceptés (43 453 octets
logiques) et deux sources Docker (32 592 Kio selon `du -sk`).
Les absences ont été contrôlées. Les checkouts réutilisés
gardent leurs chantiers d’origine et le cache reste partagé.

### 28 novembre — Diagnostic de type F006 intégré

`d02f5ad` raccorde le sous-ensemble v1 à liaisons fixes au
compilateur. La relecture par empreinte sélectionne le rôle
et son skill exact, puis fige leur identité et version en JCS.
Une incompatibilité de statut ou de sortie rend un rapport
`invalid` avec pointeur et diagnostic. Le writer engage reçu,
rapport et manifeste. Le reçu et le digest sont revérifiés
sur la fixture SQLite. Sur un catalogue vide, les octets de
manifeste et le rejeu acquis restent compatibles.

Spec et Standards relisent `d02f5ad`. ROOT génère et compare
`Cargo.lock` dans Docker. La seule différence est la dépendance
workspace déjà présente `unleash-harness`. ROOT compose avec les
gardes et le port de reprise SQLite. Six tests IPC passent.
Rustfmt demande deux découpages du service. Clippy demande que
les attentes de lint couvrent les seules fixtures Store importées.
`/root/m3_report_cas_spec` applique ce réglage et retire les trois
attentes inutilisées, avec les mêmes assertions.

```sh
cargo +1.94.1 check --offline -p unleash-daemon --lib
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc -- -D warnings
```

Les trois dernières commandes passent sur
`2cf5e631c060b2a5025b57ae28540b5367ac6d8b` dans Docker Linux ARM64.
Six réussites, zéro échec, zéro ignoré et terminal 0. ROOT
intègre `8fd05b57a29bc03d25e36f06fe70d4028546c832`, arbre vérifié
identique `7523783bd54585ba7250bdb1aa76b61130e59979`.
La tranche couvre le diagnostic d’incompatibilité. La conclusion
`valid`, la réutilisation d’un manifeste non vide et le catalogue
d’opérations restent à raccorder.

ROOT vérifie l’absence des refs `f006-catalogue-compiler` et
`f006-catalogue-snapshot`, des dix fichiers de preuve retirés
(344 542 octets logiques) et de la source Docker (17 552 Kio).
Le checkout propre est détaché sur `8fd05b5`. Sa suppression
physique attend le montage SMB enregistré.

### 28 novembre — Validation nominale et publication en parallèle

ROOT reprend trois mandats Codex2 sur la base `8fd05b5`, sans
nouveau worktree. `/root/m3_report_cas_spec` prépare T-F006-007
sur `task/g0004-m3/f006-valid-report` dans le checkout
`.claude/worktrees/g0003-m2-green-line`. Il possède uniquement
`t_f006_workflow_draft_ipc.rs`. Le témoin traverse la validation,
la lecture du rapport `valid` et de ses octets normalisés sur
catalogue publié. `/root/m2_spec_c2` prépare T-F006-009 sur
`task/g0004-m3/f006-publish-writer` dans le checkout existant
`.claude/worktrees/g0006-m5-gui-socle`, seul écrivain du test
`t_f006_publish_workflow_ipc.rs`. La base GUI d’origine
`task/g0006-m5/gui-connection-port@9dc8bb3` reste disponible.
Le témoin part d’un rapport valide préparé et attend une
publication observable et stable au rejeu. Les deux tâches
rendent le test avant le code de production. Parent `/root`.

`/root/m3_report_cas_standards` relit les schémas de rôle et de
skill, les limites du runner et le writer CAS. Les capacités
déclarées alimentent le rapport de compilation. Le mandat
ne délivre aucune autorisation d’exécution. Tous les essais
prennent leurs données dans des fixtures locales. ROOT garde
les packs des deux lots, les gates
Docker et la clôture après acceptation. La revue JS de
`/root/m4_pagination_verify_c2` est en lecture seule.

Le build Linux conservé dans `/work/src-f009-contract-nov27`
porte le SHA `1f3f7b658c1bd9b309fa5b5a8cf897aa0db3330a`. Son
arbre `apps/gui-renderer` est identique à M3
(`6a02bd2f8f025d0cb09b4bf203c99bc77e2ca7c1`). ROOT transfère
les trois fichiers générés et compare leurs empreintes dans
les deux sources d’essai Docker. Le store pnpm de l’image rend
une erreur I/O. Le renderer réutilisé débloque les essais M3
sans réinstallation. Le cache partagé reste au banc pour les
candidats du même arbre et les sources d’essai seront retirées
après leur dernier usage.

Résultats des témoins seuls dans Docker Linux ARM64, hors réseau.
`903f65c7bdb89d71a1134b5a50344567f807d345` exécute le cas
`t_f006_007_validation_persists_valid_report_and_normalized_object`
du test `t_f006_workflow_draft_ipc`. `ValidateWorkflowDraft`
atteint `CapabilityUnavailable` après compilation mécanique.
`867db3e49eee1d244d59337d7a385fd863f56af4` exécute le cas
`t_f006_009_publishes_the_exact_validated_version_and_reuses_its_receipt`
du test `t_f006_publish_workflow_ipc`. `PublishWorkflowVersion`
atteint `InvalidArgument` parce que la commande reste inconnue.
Chaque sélection `cargo +1.94.1 test --locked --offline -p
unleash-daemon --test <binaire> <cas> -- --exact` donne un échec,
zéro ignoré, terminal 101. Le manque est confirmé aux deux points
normaux d’entrée. Les deux writers reprennent leurs branches.
La revue Standards prépare les assertions version, filiation et
rejeu sur le writer. Le schéma de skill canonique porte `contract`
et le plan historique de démarrage lit `contract_profile`.
Le rapport de compilation et la compatibilité de démarrage gardent
leurs critères propres. Les journaux restent utiles aux corrections.

### 28 novembre — Port de sortie de reprise pour F002

ROOT affecte `/root/m4_pagination_verify_c2`, Codex2, parent
`/root`, à `task/g0004-m3/mysql-recovery-completion-port` depuis
`8fd05b5`. Le checkout réutilisé est
`.claude/worktrees/g0008-m7-source-license-spdx`. Il conserve sa ref
M7 d’origine sur `d184e1b`. Seuls `recovery.rs` du daemon et
`daemon_recovery.rs` du Store sont à modifier. Même transaction
et même ordre pour la révision d’état et `DaemonReady`, avec
préservation de l’identifiant, de l’acteur, de l’époque et de la
causalité. Les deux essais de barrière et les deux essais de
révision de projet après redémarrage, Rustfmt et Clippy strict
sont prévus dans Docker. Les résultats vont dans
`.claude/evidence/g0004-m3/nov28-mysql-recovery-completion/`.
ROOT garde les tests, l’intégration et la restitution du checkout.

V026 (`work_intents`) et V027 (`discovery_queries`) sont déjà
intégrées et qualifiées dans la ligne M4 `8034909`. ROOT réserve
V028 au prochain writer F006 pour l’identité logique et le numéro
de publication. Le registre actuel conserve une clé opaque et le
CAS. Le candidat doit conserver les lectures héritées et qualifier
la comparaison du dernier numéro sous la même transaction. Pour
V028, composer d’abord les deux migrations déjà attribuées. Le
runner saute tout numéro inférieur ou égal à `user_version`, donc
un candidat V025→V028 sans V026/V027 ne peut pas entrer dans un
jalon. ROOT garde le raccord des deux lignes et la qualification.

Le port de sortie `115da95ad1d3df44f1b7fe37c254768b2f3bcfaa`
reçoit le GO statique de `/root/m2_standards_c2`, Codex2,
parent `/root`. Les quatre essais daemon passent dans Docker,
2 + 2, zéro échec ni ignoré. Rustfmt signale un découpage local
et Clippy l’argument `RecoveryEvent` passé par valeur. Le
candidat reste hors de l’intégration. Le writer reprend ces
deux corrections sur son checkout, avec le même comportement.

### 28 novembre — Démarrage avec un skill canonique

`/root/m2_standards_c2` confirme l’écart entre `contract` inline
et `contract_profile` historique en lecture seule. Le contrat
exact du rôle fournit la portée et le digest. Le profil versionné
garde ses contraintes de schémas et règles. ROOT confie
`task/g0004-m3/f005-canonical-skill` à `/root/m3_ast_c2`, Codex2,
parent `/root`, depuis `8fd05b5`. Il reprend le checkout libéré
`.claude/worktrees/g0003-m2-green-line-f012`. La branche F003
`task/g0003-m2/f003-effect-evidence@99a281c` et son journal rouge
restent en place. L’écrivain possède le témoin socket F005 et
l’extension additive de la fixture. CreateRun puis StartRun
doivent rendre un reçu Completed r2, une tâche ready liée au
profil exact et le même reçu au rejeu. Le témoin historique
conserve son comportement. Aucun worker actif dans ce cas de
planification. ROOT détient le banc Docker, les preuves dans
de ce lot et l’intégration.

### 28 novembre — Sortie de reprise SQLite intégrée à M3

Dans Docker Linux ARM64, `1e2ea374c72712699ffd64a893417411bfe85358`
passe les deux cas de barrière et les deux cas de révision de projet,
zéro échec et zéro ignoré. Rustfmt et les deux commandes de Clippy
strict terminent à 0. Par rapport à `115da95a`, seul l’adaptateur
interne de l’événement gagne `Copy` et le formatage du timestamp.
La revue indépendante du port s’applique sur le même comportement.
ROOT avance `goal/g0004-m3` à ce SHA, arbre exact
`126d041f054d47759f0845cfb1ea744580cf67ba`.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f001_006_startup_barrier --test t_m1_revise_project_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --test t_f001_006_startup_barrier --test t_m1_revise_project_ipc -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib -- -D warnings
```

Le Store possède désormais les transitions d’entrée et de sortie
et leurs événements. La classification et sa lecture d’observations
restent liées à SQLite, puis viennent le backend et la configuration
MySQL. Aucun essai MySQL exécuté à ce stade.

Le témoin socket de `03a45d9` s’arrête au lien, avant assertion.
Le même banc et un second de la même image renvoient EIO sur GTK.
Sur `aa8c1fc`, le témoin Store atteint `StartRun` et échoue à
`missing field contract_profile`. Un cas, zéro ignoré, 13 filtrés,
terminal 101. La preuve du défaut est acquise au Store. Le cas
socket original garde son état non exécuté. Le writer remet le
lecteur compatible `1743023`, à qualifier avec les anciens cas.

Le checkout de sortie de reprise a retrouvé sa branche M7
`d184e1b`. La ref temporaire F002 est absente après retrait.
Deux journaux acceptés (12 487 octets logiques) et la source
Docker F002 ont été retirés et leurs absences vérifiées.

### 28 novembre — Rapport valide F006 intégré à M3

Le rouge `903f65c` atteint le refus attendu sur la compilation
mécanique. Le témoin canonique `1c4c06d` ajoute une fixture
de profil de contrat et des besoins applicatifs explicitement
vides. `/root/m3_report_cas_spec` livre le writer du rapport
et les contrôles du catalogue sur `83e60f1`, puis le formatage
sur `1ae94f0`. `/root/m3_report_cas_standards` accepte la portée
et la libération du pin exact. ROOT compose avec la reprise
SQLite et retire le second contrôle du même profil v1.

Dans Docker Linux ARM64, le banc principal ne peut plus lier
GTK. ROOT construit un manifeste de test temporaire dans le
tmpfs, avec le fichier Rust `t_f006_workflow_draft_ipc.rs`
du candidat pris à son chemin d’origine. Le manifeste dépend
des crates locales du candidat et reprend leurs déclarations
workspace et les versions de `Cargo.lock`. Les 305 paquets
externes sélectionnés ont exactement les coordonnées, sources
et checksums du verrou original. Ce manifeste n’est pas un
changement de produit. Les tests traversent le vrai daemon
et son socket de fixture. Le banc graphique reste ouvert.

```sh
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 metadata --offline --format-version 1 --filter-platform aarch64-unknown-linux-gnu --manifest-path <preuve>/Cargo.toml
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_workflow_draft_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f006_workflow_draft_ipc -- -D warnings
```

Sept réussites IPC, aucun échec ni ignoré. Le cas nominal
retrouve le rapport et ses octets canoniques après réouverture,
avec rôle, skill et profil exacts. Les contrôles Rustfmt et
Clippy sur le workspace du candidat rendent 0. ROOT avance
`goal/g0004-m3` à `dafadea84ced1f78108affd728f1eb87cb97d658`,
arbre `5d6261ccd2498bb4ee48e529fdd534d2998ec288`.
La réutilisation d’un catalogue non vide explicitement fourni
reste à raccorder. La publication, l’éligibilité de la portée
source de `CreateRun` et la qualification de la WebView gardent
leurs vérifications propres.

Le candidat de publication `7ea111d` incorpore exactement les
blobs SQL V026 `f3117393` et V027 `3e1dc66a` de M4 devant V028.
Il garde les opérations M4 indépendantes. La revue statique de
`7832bab` confirme atomicité et rejeu pour le manifeste vide.
Elle révèle l’absence de la variante `contract` retenue par
le rapport produit. Le même écrivain reprend le contrôle du
profil exact et son témoin IPC. Cette composition reste en
qualification.

### 28 novembre — Démarrage F005 M3

Le témoin Store `aa8c1fc` est rouge sur la lecture de `contract_profile`.
La correction de `/root/m3_ast_c2` accepte la déclaration canonique
`contract` et conserve la lecture des anciennes publications. Elle
exige un profil épinglé unique. La revue de
`/root/m3_report_cas_standards` confirme l’identité, le digest et la
portée des pins, puis le rapprochement des deux déclarations si elles
coexistent. Le mécanisme d’évaluation des règles garde ses essais.

ROOT intègre `8f2122e2e519e9fb1b628e471abe84559b28bb74`, arbre
`d16460fd7d75568323ef94f218262657bfdd68a2`, sur `goal/g0004-m3`.
Docker Linux ARM64, gate `f005-canonical-final` terminé à 0.
Les suites Store rendent 7 cas de plan et 14 cas d’activation. Les
suites socket rendent 6 cas StartRun (4 autres filtrés) et 7 cas F006.
Zéro échec et zéro ignoré pour ces quatre suites. Rustfmt et les deux
Clippy stricts sur le workspace complet terminent à 0.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_run_plan --test t_f005_task_activation
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f005_create_run_ipc start_run::
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_workflow_draft_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-store --test t_f005_task_activation --test t_f005_run_plan -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --test t_f005_create_run_ipc --test t_f006_workflow_draft_ipc -- -D warnings
```

Le manifeste temporaire reprend les 305 dépendances externes du verrou
exact. Une copie de la racine du test F005 retire seulement le module
de test `list_runs` qui charge les clients graphiques, puis pointe sur
les mêmes supports de fixture. Le fichier `workflow_start.rs` et les
crates du daemon sont ceux du commit. Le contrôle d’édition des liens
avec GTK et la WebView native restent ouverts. Le premier essai au
socket sur GTK s’était arrêté avant assertion. La régression répond
sur le vrai Store et la version corrigée démarre sur le vrai daemon.

La branche intégrée du rapport F006 a été retirée. Ses quatre logs
acceptés (19 009 octets logiques), sa source Docker et son manifeste
temporaire ont été retirés. Le checkout hérité
`.claude/worktrees/g0003-m2-green-line` est détaché et son retrait
physique complet attend la résolution du chemin SMB enregistré.

La ref `task/g0004-m3/f005-canonical-skill` a été retirée après
détachement sur le commit intégré et vérification de son absence.
Le retrait physique de `.claude/worktrees/g0003-m2-green-line-f012`
reste ouvert sur le chemin SMB enregistré. Le témoin F003 préexistant
reste conservé sur sa branche séparée.

### 28 novembre — Raccord publication et préparation du run

Sur `d72f97571c6c45586dc1a8bd923f761bf8bf20ad`,
`/root/m2_spec_c2` a rendu le profil exact lié par le rôle et le
skill de la publication et l’oracle de migration de V021 à V028
avec une même sauvegarde. Trois tests de publication et sept de
migration passent dans Docker ARM64. Les deux Clippy stricts
terminent à 0. Le statut global reste 1, avec des écarts de
formatage dans quatre fichiers. Le banc de publication reprend
les 305 paquets vérifiés du verrou et le fichier Rust exact.
Le nouveau cas de catalogue passe directement par le Store.
Il reste à qualifier la chaîne validation puis publication par
socket à partir du catalogue canonique. Le résultat accepté est ci-dessous.

ROOT sérialise la composition et l’intégration. Sur le checkout
existant `.claude/worktrees/g0006-m5-gui-socle`, l’écrivain
`/root/m2_spec_c2` libère `task/g0004-m3/f006-publish-writer`
propre sur `d72f975`. La relève `/root/m3_report_cas_spec`,
Codex2, parent `/root`, essaie la composition avec `8f2122e`
et prépare le cas F006 de validation puis publication à partir
du même rapport, en prolongeant le témoin canonique de brouillon.
La preuve vise le reçu et le contenu exacts après réouverture.
Aucun autre writer sur cette branche. ROOT assure l’essai
Docker et le cycle de vie du checkout et du cache. En parallèle,
`/root/m2_standards_c2`, Codex2, parent `/root`, localise sur
les deux commits immuables le raccord `CreateRun` et les pins
applicables, avec un oracle de persistance et de compatibilité.

Le pack F005 accepté a été retiré après consignation de la recette.
Quatre fichiers, 41 288 octets logiques, la source Docker F005
et les deux manifestes temporaires ont été retirés. Leur absence
a été vérifiée. Le cache partagé du banc garde ses consommateurs.

La composition de F006 dans le checkout de publication réussit
sur `21de203671efdb17a297f43657743b012d092df3`. Le test nominal
de validation puis publication et le raccord de la sélection de
version peuvent avancer dans des fichiers et checkouts distincts.

ROOT réserve `task/g0004-m3/f005-publication-source` sur
`21de203` dans le checkout libéré
`.claude/worktrees/g0003-m2-green-line-f012`. Seul écrivain du
témoin Store, `/root/m3_ast_c2`, Codex2, parent `/root`.
Il vérifie la sélection de la publication avec provenance V028,
le refus d’une source hors du projet de la mission et la
conservation des pins retenus par le rapport. Oracle du refus,
aucun run, reçu ou lien durable ajouté. Le témoin historique
sur une version sans filiation reste distinct. ROOT possède la preuve et exécute le rouge avant d’affecter la correction. Aucun
nouveau checkout ni cache privé.

Sur `4c7e159`, `/root/m3_report_cas_spec` ajoute
`PublishWorkflowVersion` au témoin nominal sur socket puis
relit la version et l’événement après réouverture. Le premier
essai composé `a4ce051` rend 7 migrations, 21 tests Store F005,
6 StartRun et 3 témoins de publication verts. Le nouveau
chemin F006 est rouge, la fixture réutilise l’ID logique
d’une version historique dont la propriété est indéterminée.
ROOT donne à la définition de fixture une identité nouvelle
et reprend seulement le formatage relevé par Rustfmt.

Sur `6e9c7d8f65d0b4c668c918f2ec8b6916157feba7`, arbre
`ff55717ddea5065c0476953b8153c7c12d223941`, Docker ARM64
rend 3 cas publication et 7 du brouillon, zéro échec et
ignoré. Les deux fichiers de test F006 sont pris au chemin
du code exact par le manifeste temporaire, 305 paquets
externes identiques à `Cargo.lock`. Gates exécutées :

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-protocol -p unleash-store -- --check
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_workflow_draft_ipc --test t_f006_publish_workflow_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --test t_f006_workflow_draft_ipc --test t_f006_publish_workflow_ipc -- -D warnings
```

Sur `ecd49270353ae4141d090f4a9abc58ea5161c2ea`, Docker
exécute `cargo +1.94.1 test --locked --offline -p unleash-store
--test t_f005_run_plan t_f005_create_run_publication_`. Les
deux cas atteignent leurs assertions, 0 réussite, 2 échecs,
0 ignoré, 7 filtrés, terminal 101. La publication rattachée
à un autre projet est choisie par le Store. Après l’ajout du
rôle homonyme, le plan ne retrouve pas les pins du catalogue
déjà engagé. Le témoin de l’owner et la source absente sont
aussi exercés. `/root/m3_ast_c2` reprend les deux corrections
en conservant les témoins. Le pack rouge garde son consommateur.
ROOT relancera la suite de plan et la composition sur
l’arbre corrigé. Aucun résultat intégré pour la publication à
ce stade.

### 28 novembre — Lecture Store de la reprise

ROOT réutilise le checkout libéré
`.claude/worktrees/g0003-m2-green-line` et réserve
`task/g0004-m3/mysql-recovery-observations` depuis `8f2122e`.
`/root/m4_pagination_verify_c2`, Codex2, parent `/root`,
est seul écrivain du port de lecture des lignes de reprise et
du raccord du daemon. Le résultat attendu conserve les lignes
et champs actuellement lus pour les enregistrements live,
y compris les valeurs historiques facultatives. Les verdicts,
le schéma et le backend SQLite actuel gardent leur comportement.
Validation sur les témoins existants de reprise dans Docker.
ROOT possède l’intégration, la preuve et la fermeture.
[Résultat](#28-novembre--lecture-store-de-la-reprise-intégrée). Ce lot a des sources distinctes
de la publication et de la préparation du run. Aucun checkout
supplémentaire. Backend MySQL encore ouvert.

### 28 novembre — Lecture Store de la reprise intégrée

`/root/m4_pagination_verify_c2` remet `e99704d`.
`/root/m2_spec_c2` confirme la même requête, sélection,
projection de champs, fenêtre de snapshot et classification.
ROOT vérifie que `From<rusqlite::Error>` appelle exactement
`StoreError::from_rusqlite`. L’équivalence de remontée des
erreurs est établie sur les sources.

Le banc Docker ARM64 recopie les trois fichiers du bundle
vérifié depuis le même arbre renderer `6a02bd2f` par
comparaison octet par octet. Deux essais auxiliaires de copie
s’arrêtent avant Rust, sur EIO et erreur bus. Une fois le
bundle disponible, l’essai sur `e99704d` passe les quatre
tests et Rustfmt. Clippy signale une seule remarque de doc.
ROOT la corrige sans changement de comportement.

Docker rend sur `23097e9658ae9aed8b4ad7bba86797ac5ffd2bee`,
arbre `10f44dbb220c9ea3cfeb7451a28f0ba3dbc52050`, deux tests
de barrière et deux tests de révision projet, zéro échec et
zéro ignoré. Rustfmt et les deux Clippy stricts terminent à
0. ROOT avance `goal/g0004-m3` à ce SHA.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f001_006_startup_barrier --test t_m1_revise_project_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --test t_f001_006_startup_barrier --test t_m1_revise_project_ipc -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib -- -D warnings
```

La branche F002 intégrée a été retirée après détachement sur
`23097e9`. La source temporaire Docker et les quatre logs
examinés (12 348 octets logiques) sont absents après retrait.
La clôture physique du checkout hérité garde le même blocage
de chemin SMB.

### 28 novembre — Composition de la publication et du run

`/root/m3_report_cas_spec` lie à `ccbf310` la version
opaque du reçu au brouillon dérivé. Les dix tests F006
passent. ROOT applique l’unique diff de formatage proposé.

`/root/m3_ast_c2` livre `2647635`. La contre-revue
`/root/m2_standards_c2` confirme la portée et les pins
pour un manifeste complet. Elle identifie un cas que F006
accepte encore alors que CreateRun doit refuser son plan.
Sur `5e8da82` se rejoignent le port de reprise et la
publication avec CreateRun. Un conflit de formatage est
résolu vers le décodeur de manifeste partagé. Le premier
contrôle s’arrête à la compilation sur un import de
`RegistryVersion` manquant. ROOT corrige cet import dans
le checkout F005 et prend en charge les essais.

Le writer du témoin F006 incomplet, `/root/m2_spec_c2`,
Codex2, parent `/root`, reprend exclusivement l’écriture
du test `t_f006_publish_workflow_ipc.rs` sur `5e8da82`
dans le checkout de publication. Il couvre au moins le
profil contractuel absent, sans modifier les publications
historiques. ROOT fait passer le rouge et reprend la
correction du writer. La qualification du lot de
publication reste ouverte.

Après correction de l’import, `7d7a736` rend dans Docker
neuf cas de plan et quatorze cas d’activation verts, zéro
échec et zéro ignoré, dont les deux rouges d’origine. Le
Clippy strict de ces deux cibles termine à 0. La publication
nouvelle est sélectionnée avec les pins exacts. Les sept
cas de préparation historiques et les quatorze cas
d’activation passent sur le même candidat isolé.

### 28 novembre — Publication et préparation intégrées à M3

Le candidat `d347630` publiait un brouillon dont le manifeste
ne retenait pas le profil contractuel. Le témoin à partir de
`06d9183` atteint le défaut dans Docker. Une assertion échoue,
0 succès et 0 ignoré, 3 autres cas filtrés. Le reçu avait été
émis. La correction `b4a08ac` exige le même sous-ensemble
borné qu’en validation. Un rôle lié doit conserver son
unique skill d’entrée et le profil exact figurant dans
le manifeste. Le catalogue vide reste admis sans liaison.
Les données antérieures sans provenance V028 suivent leur
parcours existant. `/root/m2_standards_c2` rend GO sur la
correction du producteur et le raccord au consommateur.

Le banc Docker Linux ARM64 `f005-f006-workflow-final`
termine à 0 sur
`2e10ec10511d58855ca97e010bdf8f4ca0404706`, arbre
`0eb56a04587928b6eca3de709d44822d8ea99c8c`.
51 réussites, zéro échec et zéro ignoré sur les cibles
exécutées. Répartition de la sortie lue :

| Suite | Réussis | Filtrés |
| --- | ---: | ---: |
| Store migrations | 7 | 0 |
| Store plans de run | 9 | 0 |
| Store activation | 14 | 0 |
| StartRun sur socket | 6 | 4 |
| Publication F006 | 4 | 0 |
| Brouillons et rapport F006 | 7 | 0 |
| Barrière de démarrage sur socket | 2 | 0 |
| Révision de projet sur socket | 2 | 0 |

Rustfmt et les Clippy stricts terminent à 0. Avant la
correction des deux indexations JSON de fixture, les
mêmes 51 cas passaient mais Clippy restait rouge. Le
manifeste temporaire d’IPC reprend les 305 paquets
externes vérifiés du verrou. Les deux suites F006 et
les supports StartRun sont ceux du commit exact. La
racine de test réduit le périmètre StartRun aux modules
sans dépendance de liaison graphique. Les quatre cas
filtrés demeurent une limite de ce banc.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-protocol -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_task_activation --test t_f005_run_plan --test t_f002_005_migrations
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f005_create_run_ipc start_run::
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_workflow_draft_ipc --test t_f006_publish_workflow_ipc
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f001_006_startup_barrier --test t_m1_revise_project_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-store --test t_f005_task_activation --test t_f005_run_plan --test t_f002_005_migrations -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --test t_f005_create_run_ipc --test t_f006_workflow_draft_ipc --test t_f006_publish_workflow_ipc --test t_f001_006_startup_barrier --test t_m1_revise_project_ipc -- -D warnings
```

ROOT avance `goal/g0004-m3` à cet arbre. Le parcours
sur des versions publiées successives avec un run déjà
engagé garde son témoin d’acceptation. Les qualifications
graphiques natives, la CI distante et la publication du
jalon sur `dev` restent ouvertes.

Les deux branches de chantier intégrées sont retirées.
Le checkout GUI retrouve sa branche M5 à `9dc8bb3`.
Le checkout `g0003-m2-green-line-f012` est détaché.
Les 18 journaux des deux packs (135 829 octets logiques),
neuf manifestes de test et deux sources Docker ont été
retirés après vérification de la preuve et fin des usages.
Les absences ont été vérifiées. Les checkouts détachés
`g0003-m2-green-line` et `g0003-m2-green-line-f012`
restent à fermer physiquement. Leur chemin Git
`/Volumes/personal_folder/Unleash` n’est pas accessible
sur le montage actuel, dont le chemin est suffixé `-1`.
ROOT reprendra le retrait ciblé dès réconciliation du chemin.

### 28 novembre — Deux témoins F006 préparés en parallèle

À 04 h 19 CET, ROOT réserve deux checkouts propres déjà
inscrits dans Git, chacun sur la base `2e10ec10511d58855ca97e010bdf8f4ca0404706`.
Chaque mandat conserve le parent natif `/root` du Goal V1
`01a1eeb2-a996-7291-9f6d-1e99f6534683` et le compte Codex2.
Les mandats reprennent les conversations d’origine par leur
chemin natif. Le banc Docker et l’intégration restent à ROOT.

| Lot | Écrivain et checkout | Dernière condition à vérifier | Pack prévu |
| --- | --- | --- | --- |
| F006 et F005 · publication successive | `/root/m3_report_cas_spec`, `task/g0004-m3/publication-race`, `g0003-m2-green-line` | Deux clients se disputent la prochaine version, le rejeu garde le reçu et le run v1 conserve son ancrage après réouverture. Le test appartient à `t_f006_workflow_draft_ipc.rs`. | `.claude/evidence/g0004-m3/f006-publication-race-20261128/` |
| F006 · référence de catalogue | `/root/m2_spec_c2`, `task/g0004-m3/frozen-catalogue`, `g0003-m2-green-line-f012` | Une seconde validation reprend par IPC le digest des trois pins du premier rapport et relit le même résultat. Le premier test appartient à `t_f006_publish_workflow_ipc.rs`. | `.claude/evidence/g0004-m3/f006-frozen-catalogue-20261128/` |

`/root/m3_ast_c2` a examiné l’appelant et la projection
F005 du choix. Le writer vérifie la présence du nœud dans la
définition, y compris sous une branche dont la garde reste
inconnue. L’agent reprend au test seul
`t_f005_003_choice_waits_for_its_producer` sur
`task/g0004-m3/branch-readiness@2e10ec1` dans le checkout
réutilisé `g0006-m5-gui-socle`. Périmètre d’écriture
`crates/unleash-store/tests/t_f005_run_plan.rs`. Il doit
observer une preuve indisponible et zéro mutation durable
pour une branche demandée avant le résultat du producteur.
ROOT garde le banc sur le pack
`.claude/evidence/g0004-m3/f005-branch-readiness-20261128/`.
La branche GUI d’origine reste à `9dc8bb3` et retrouvera
son checkout après la remise.

L’écrivain libère son checkout après remise du SHA. ROOT
réutilise les preuves applicables, vérifie les nouveaux cas
et ferme les branches intégrées et les packs après dernier usage.

Sur `25513e2e98a79193d69a8bfacc55ac81edcaf3d3`, le témoin
`t_f006_007_revalidates_against_the_exact_frozen_catalogue`
atteint sa seconde validation sur socket après redémarrage.
Il avait déjà validé le premier rapport et ses trois pins.
La référence explicite rend `CapabilityDenied/CapabilityUnavailable`
au lieu de l’égalité attendue. Docker Linux ARM64, zéro
réussite, un échec, zéro ignoré et quatre filtrés. Les 305
paquets de registre du banc correspondent au verrou. ROOT
rend la branche à `/root/m2_spec_c2` pour raccorder la
compilation aux seules versions du manifeste. Les autres
branches continuent en parallèle.

Sur `c6b4124c6f8f273b56d0b3994c8f281f4966c9c5`, le témoin
`t_f005_003_choice_waits_for_its_producer` trouve un reçu
`Completed` inattendu. Le run passe de la révision 2 à 3
et le compteur de 2 à 3 pour une borne de 4. La tâche
`finish`, un événement et un reçu apparaissent alors que
le résultat de `develop` manque. Docker Linux ARM64, zéro
réussite, un échec, zéro ignoré, neuf filtrés.
`/root/m3_ast_c2` reprend le writer F005 sur sa branche
pour demander une décision de choix durable avant une
telle activation. La projection complète garde son lot.

`/root/m3_report_cas_spec` livre le témoin de concurrence
`abb6eedf36f1a233db80619afd6862363f594782`.
Les huit essais du binaire des brouillons F006 passent dans
Docker. Deux clients soumettent des définitions v2 distinctes
et un seul reçu est engagé. Le run `running` garde la clé et
le digest de v1 après l’engagement gagnant et après réouverture.
La première gate rend 101 sur le formatage et l’absence
de ressources Vite pour le contrôle Clippy du workspace.
ROOT applique le formatage de Docker en `0457da8` et transfère
les trois ressources réellement construites sur `1f3f7b6`,
dont l’arbre renderer est identique. Les deux revues du test
sont affectées en parallèle à `/root/m3_report_cas_standards`
et `/root/m4_pagination_verify_c2`.

### 28 novembre — Refus d’une activation F005 prématurée

Le correctif `0c3dd71` conserve l’ascendance réelle sous
`choice` pendant la lecture de la définition épinglée.
Une tâche de branche attend une décision durable. Le
rejeu consulte toujours le reçu initial. Le contrôle au
writer garde la révision et le digest engagés. Le témoin
ajoute le refus d’une tâche sous `otherwise` imbriqué et
contrôle l’absence de toute mutation. `/root/m2_standards_c2`
accepte le diff, le parcours séquentiel et le rejeu.

Après le formatage du test, l’arbre
`d9e4476d2e5ac733fa3df2b6ba2f8e5041964d29` de
`5e4760439ac044dd6f3f9d3a367693561afde231` passe 10 cas
du plan, 14 cas d’activation, Rustfmt et Clippy strict sur
Docker Linux ARM64. Zéro échec, zéro ignoré. ROOT avance
`goal/g0004-m3` par fast-forward à ce SHA. La projection
de résultat et l’engagement d’une branche choisie gardent
leur validation à fournir.

```sh
cargo +1.94.1 fmt -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_run_plan --test t_f005_task_activation
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f005_run_plan --test t_f005_task_activation -- -D warnings
```

La branche `task/g0004-m3/branch-readiness` a été retirée
et son absence vérifiée dans Git. Le checkout retrouve son
mandat GUI sur `task/g0006-m5/gui-connection-port@9dc8bb3`.
Quatre journaux bruts désormais résumés (12 312 octets
logiques) et trois sources temporaires dans Docker
(40 256 981 octets logiques) sont retirés. Les chemins
exacts sont absents. Le cache Cargo partagé reste utilisé.

### 28 novembre — Plage du catalogue figé

`cbc282a` passe les cinq essais F006 ciblés et Clippy
strict dans Docker. Le contrôle de formatage demande les
deux corrections appliquées par Docker en `395bf25`.
Le témoin vérifie la réutilisation à l’identique, puis la
révocation du profil exact alors qu’un homonyme projet
reste publié. Le refus laisse le reçu absent et le rapport
initial accessible.

`/root/m3_report_cas_standards` donne GO sur ce comportement
et relève un écart de plage. La voie sans référence admet
un numéro de version de registre supérieur à `u32::MAX`,
que le nouveau lecteur explicite refuse au décodage.
`/root/m2_spec_c2` conserve le lot et prépare le témoin
au premier entier au-delà de la borne. ROOT garde le banc,
le pack existant et l’intégration. La publication
concurrente poursuit sa qualification séparée.

### 28 novembre — Publication concurrente F006 intégrée

Le témoin `t_f006_009_concurrent_publication_preserves_the_running_version`
valide et publie la v1 sur socket, prépare un run réel et
le démarre avant la course des deux v2. Une seule v2
rend `Completed`, l’autre `RevisionConflict/PublicationConflict`.
La perdante ne laisse ni reçu, ni événement, ni ligne de
version, ni allocation V028, ni référence CAS de publication.
Son rapport et ses octets normalisés restent lisibles.
Les deux rejeux gardent le même reçu et les mêmes lignes
de publication et de référence CAS. Après réouverture
du daemon, le run reste `running` sur la clé et le digest
v1, avec une tâche prête, zéro invocation et zéro action.
`/root/m3_report_cas_standards` et `/root/m4_pagination_verify_c2`
acceptent les assertions après le complément `7b4ec22`.
Le témoin couvre deux soumissions concurrentes sur socket.
Un interleaving forcé après les deux préparations internes
et une transition métier après v2 gardent leur preuve.
Un repérage de fichier du premier mandat a utilisé un
`head` sans préfixe RTK en fin de pipeline. Les contrôles
Git et Docker ont employé le préfixe imposé. Le mandat de
reprise rappelle le préfixe pour chaque commande.

Sur `cdb1db29c20ffa2ef90802688606a54d0ecc3ecb`, arbre
`856e32f1199a5d1fe3760decc80c479ea8c913a3`, les huit
cas F006, Rustfmt et Clippy strict passent dans Docker
Linux ARM64. Zéro échec et zéro ignoré. Le manifeste
temporaire d’IPC pointe sur le fichier du commit exact et
reprend 305 paquets du verrou. Les ressources Vite du
donneur de même arbre permettent le lint workspace.
ROOT avance `goal/g0004-m3` à l’arbre vérifié.

```sh
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_workflow_draft_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f006_workflow_draft_ipc -- -D warnings
```

ROOT retire la branche `task/g0004-m3/publication-race`
et vérifie l’absence de sa ref. Le checkout
`g0003-m2-green-line` est propre et détaché sur `cdb1db2`.
Son retrait physique reste ouvert. Git enregistre
`/Volumes/personal_folder/Unleash`, tandis que les fichiers
sont sur le montage suffixé `-1`. Le verrou du checkout
M2 canonique conserve également son propriétaire inconnu.
La clôture reprend lorsque le montage enregistré ou son
propriétaire est réconcilié.

### 28 novembre — Reprise du banc et rouge de plage F006

Le premier essai de `40f7b92` s’arrête au seuil de 1 Gio
du Store avec 905 527 296 octets disponibles. Aucun
comportement de validation n’y est établi. ROOT retire les
six journaux de publication acceptés (32 927 octets
logiques), ainsi que six sources et six manifestes d’essais
sans consommateur (88 552 242 octets logiques), et six
binaires de test associés (376 284 488 octets logiques).
Les chemins, SHA et fichiers de dépendances lient
chaque binaire à une source terminée. Les traces du
catalogue encore ouvert et le cache Cargo commun sont
conservés. `df -Pk /tmp` passe de 886 540 à 1 357 388 Kio
disponibles. ROOT réutilise la source et le manifeste
existants lors du second essai.

Le deuxième essai atteint le défaut sur le même
`40f7b92ac08ff5214b4ef503fd486be5767734d8`. La première
validation `Valid` conserve le pin `4 294 967 296`, la
seconde rend `InvalidArgument` au décodage du manifeste.
Zéro réussite, un échec, zéro ignoré, cinq filtrés.
Le filtre est
`t_f006_007_revalidates_a_frozen_catalogue_with_a_registry_version_above_u32 -- --exact`
dans `t_f006_publish_workflow_ipc`. L’agent reprend les
coordonnées des pins de registre en gardant la plage des
numéros logiques de workflow.

### 28 novembre — Catalogue figé F006 intégré

`f3ee42e` résout les coordonnées de registre en `u64`
par la même requête en lecture et sous le writer. La
conversion SQLite est contrôlée. Le rôle non qualifié
conserve son contrôle d’unicité dans les portées
applicables. La plage des numéros logiques des workflows
V028 est conservée. `/root/m3_report_cas_standards`
accepte la correction de plage et sa séparation des
contrats de publication.

Sur `19f74b6dd16befae384f0994f6a03106776b1b1d`, arbre
`962fc634aa4cb9be8efe41150981cf2e414af76a`, le banc Docker
Linux ARM64 hors réseau passe 49 cas, zéro échec et zéro
ignoré. Le contrôle lit le refus du profil révoqué malgré
son homonyme éligible et la revalidation exacte avec le
pin `4 294 967 296`. Après la première gate composée,
le formatage d’un appel dans le test donne la seule
différence du candidat final. Le banc réutilise la source
de l’essai de plage via `resync` et le manifeste de preuve
pointant aux fichiers exacts. Ses 305 paquets externes
correspondent au verrou Cargo. Les lints workspace
réutilisent les trois fichiers Vite de même arbre.

| Suite du candidat exact | Réussites |
| --- | ---: |
| Plan de run Store F005 | 10 |
| Activation Store F005 | 14 |
| Brouillons et rapports Store F006 | 11 |
| Publication et catalogue sur socket F006 | 6 |
| Brouillons et course sur socket F006 | 8 |

```sh
cargo +1.94.1 fmt -p unleash-store -p unleash-daemon -p unleash-protocol -- --check
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_run_plan --test t_f005_task_activation --test t_f006_workflow_draft
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_publish_workflow_ipc --test t_f006_workflow_draft_ipc
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f005_run_plan --test t_f005_task_activation --test t_f006_workflow_draft -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f006_publish_workflow_ipc --test t_f006_workflow_draft_ipc -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-store -p unleash-daemon --no-deps --lib
```

Rustfmt, les deux Clippy stricts et Rustdoc strict terminent
à 0. `/root/m4_pagination_verify_c2` recoupe le SHA, les
cinq suites, les deux témoins principaux et le terminal.
ROOT avance `goal/g0004-m3` par fast-forward et recoupe
l’arbre intégré avec celui du banc. Le test de version
large porte sur la validation. Le raccord de la projection
du moteur aux décisions de branche et les contrôles
graphiques natifs conservent leurs preuves à fournir.

ROOT retire `task/g0004-m3/frozen-catalogue` et confirme
l’absence de la ref. Le checkout `g0003-m2-green-line-f012`
est propre et détaché sur l’arbre intégré. Sa fermeture
physique reste ouverte pour le même décalage de chemin SMB
que `g0003-m2-green-line`. Les travaux GUI retrouvent leur
checkout. Six journaux du catalogue et deux journaux de
composition sont retirés (43 108 octets logiques).
La source réutilisée et son manifeste de preuve sont
retirés dans Docker (15 219 392 octets logiques), avec
les deux binaires IPC privés (125 843 624 octets logiques).
Les chemins exacts sont absents. Les binaires du cache
commun sans propriété prouvée restent disponibles.

### 28 novembre — Prochaine tranche F005 et sauvegarde F006

Base commune `19f74b6dd16befae384f0994f6a03106776b1b1d`.
ROOT réutilise les agents de la session Codex2, Sol 6.2 Max,
parent `/root`, et réserve des périmètres disjoints.

| Chantier | Responsable | Résultat attendu |
| --- | --- | --- |
| F005 · Projection d’un résultat | `/root/m3_ast_c2`, lecture seule du checkout du jalon `g0006-m5-tui-overview` | Identifier le producteur durable de la preuve d’un choix, les chemins exacts du lecteur et du writer, et le premier test de reprise utile, sans écrire ni exécuter de binaire. |
| F008 · Clôture | `/root/m2_standards_c2`, lecture seule du même SHA | Identifier la première clôture durable sans appel modèle, l’invariant de preuve manquant et le point de raccord, indépendamment de F006. |
| F006 · Sauvegarde d’un brouillon | `/root/m3_report_cas_spec`, écrivain de `task/g0004-m3/save-workflow-draft` dans `g0003-m2-green-line-f012` pour le témoin. ROOT possède le banc, le raccord après le premier rouge et l’intégration. | Raccorder la commande cataloguée `SaveWorkflowDraft` au brouillon manuel V023. Le témoin de socket doit retrouver le texte UTF-8 invalide tel quel, refuser la révision périmée, préserver le rapport de validation précédent et rendre le même reçu de sauvegarde après réouverture. |
| F006 · Contrat de sauvegarde | `/root/m2_spec_c2`, écrivain de `task/g0004-m3/save-draft-contract` dans `g0003-m2-green-line`. ROOT compose les deux branches. | Fermer le payload à `{text}`, exiger le projet et une révision positive et documenter les garanties du brouillon manuel. Vérifier le schéma, son exemple et le dossier. |

Les lectures statiques produisent des références de source.
Les preuves Docker de la sauvegarde seront regroupées sous
`.claude/evidence/g0004-m3/f006-save-draft-20261128/`.

Les deux lectures confirment que l’activation est persistée à
`ready`, mais que le résultat terminal lié à une évaluation
de contrat et consommable par une garde reste à raccorder.
La clôture d’un body réussi a la même dépendance. Le chemin
indépendant du nœud `fail` d’entrée, sans invocation ni
appel modèle, permet de qualifier une première transition
terminale. ROOT réserve `task/g0004-m3/local-failure-at-start`
à `/root/m3_ast_c2` pour le témoin seul, sur la même base et
dans `g0006-m5-gui-socle`. Après le dernier usage, ROOT
rétablira `task/g0006-m5/gui-connection-port@9dc8bb3`.
Oracle du témoin. `StartRun` termine le run en échec,
conserve le code du nœud, débite une activation et ne crée
aucune tâche. Le reçu et l’état doivent survivre à la
réouverture. Le banc Docker appartient à ROOT, avec preuve
sous `.claude/evidence/g0004-m3/f005-local-failure-20261128/`.

Le banc Linux ARM64 hors réseau observe deux rouges métier.
`07e821c` compile et échoue sur la commande
`SaveWorkflowDraft` non reconnue (un cas, huit filtrés).
`13dff23` compile et échoue sur `StartRun` avec
`EvidenceUnavailable` lorsque la racine est `fail`
(un cas, dix filtrés). Les deux terminaux valent 101.
La forme wire du même Save passe en parallèle de six
assertions rouges à sept méthodes conformes sur `59cc62f`.
Le validateur du dossier rend 47 documents, zéro erreur
et zéro avertissement. ROOT compose ce contrat avec le
writer sur `d25241e`. `/root/m3_ast_c2` reprend le chemin
Store F005 sur sa branche pour le vert. Le témoin utilise
l’événement `RunTerminated` déjà énuméré par F005.
Deux lecteurs de la composition F006 `d25241e` travaillent
pendant les essais Docker. `/root/m2_standards_c2` vérifie
les critères de révision, de reprise et de portée.
`/root/m3_report_cas_standards` vérifie la cohérence du
writer, des octets, du contrat JSON et du reçu.

Le cas nominal F006 passe avec les huit autres cas IPC.
La revue SPEC relève un dépassement de la borne entière
exacte de l’enveloppe par le successeur d’une révision
maximale. L’intégration attend ce correctif. ROOT rend
la branche `task/g0004-m3/save-workflow-draft@b65d62a`
à `/root/m3_report_cas_spec` pour le témoin de la borne
de révision, dans le même checkout, pendant que F005
continue dans son checkout. Le test exige le dernier
successeur représentable, puis le refus de le dépasser
sans modification de tête ni nouveau reçu.

`/root/m3_ast_c2` remet `58a35ce` et libère le checkout
F005. Le body `fail` est lu depuis la définition épinglée.
Le writer conserve les contrôles de démarrage et engage
les deux événements, la révision terminale et le reçu.
ROOT exécute les suites Store dans Docker. En parallèle,
`/root/m2_standards_c2` vérifie le contrat F005 et
`/root/m3_report_cas_standards` les invariants du writer.

Les deux suites F005 passent 25 cas sur `58a35ce`. Rustfmt
relève le formatage du delta et Clippy refuse un `panic!`
dans le helper du témoin. ROOT étend la vérification au
profil v1.1 `forbidden` dans ce même checkout. Un body
racine `fail` doit pouvoir finir avec des budgets modèles
et agents nuls. `/root/m3_ast_c2` écrit ce témoin avant
le changement de la condition d’admission.

Le filtre F006 de borne a d’abord été refusé par le typage
SQLite de la fixture. ROOT convertit la valeur en entier
signé. Le nouveau témoin `fd44f95` atteint alors le défaut,
avec un reçu à `9 007 199 254 740 992`. L’essai d’origine
F005 du profil sans modèle `ef70bb7` atteint le refus du
vrai `StartRun` sur le plafond agent nul. Les deux rouges
métier valent 0 réussite et 1 échec dans Docker.

ROOT corrige la borne exacte F006 et raccourcit le témoin
IPC pour Clippy. `/root/m2_standards_c2` lève son HOLD sur
`779c6d2`. `/root/m3_ast_c2` corrige l’admission du seul
`fail` racine v1.1/v1.2 dans le checkout F005.
`/root/m2_spec_c2` repère en lecture seule le prochain
raccord qui permettrait de publier cette définition par
F006 avant son exécution F005. Le candidat utilisé pour
cette lecture est `19f74b6` sur le checkout libéré
`g0003-m2-green-line`, via les objets Git.

### 28 novembre — Sauvegarde manuelle F006 intégrée

ROOT intègre `e3b077dd14a846603f881e5bb30e950d78b7ad2c`
sur `goal/g0004-m3`. Ce SHA passe 9 cas IPC et 12 cas
Store dans Docker Linux ARM64 hors réseau, zéro échec et
zéro ignoré. Le test socket sauvegarde les octets UTF-8
exacts et retrouve le reçu après redémarrage. Le témoin
Store atteint la dernière révision exacte, refuse le
successeur hors plage et conserve le texte, le digest, la
révision et l’absence de reçu pour le refus.

Les deux revues examinent le writer et le contrat. La
dernière différence de code après le GO sur `779c6d2`
est un formatage de deux fichiers. Les sept tests du
schéma passent. Le validateur lit 47 documents et rend
zéro erreur et zéro avertissement. Le manifeste de
preuve temporaire lie le test IPC au fichier exact et
conserve les identités verrouillées des dépendances.

```sh
cargo +1.94.1 fmt -p unleash-store -p unleash-daemon -p unleash-protocol -- --check
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_workflow_draft_ipc -- --test-threads=2
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f006_workflow_draft -- --test-threads=2
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f006_workflow_draft -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f006_workflow_draft_ipc -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-store -p unleash-daemon -p unleash-protocol --no-deps --lib
uv run --offline --no-project --with jsonschema python -B tools/design-package/test_workflow_draft_save_contract.py
uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py .
```

La borne maximale de révision est exercée au port Store.
Le témoin IPC vérifie le conflit de révision, le texte,
les rapports et le rejeu sur brouillon manuel. L’édition
GUI/TUI et les brouillons issus d’une version gardent
leurs propres critères de raccordement.

L’arbre intégré est `d07a2bccac767e7518d879ce01599c8bed81ed88`.
ROOT retire les deux branches temporaires de sauvegarde
et vérifie leur absence. Les deux checkouts libérés sont
propres et détachés sur le SHA intégré. Le décalage de
montage SMB maintient leur retrait physique ouvert.
Sept journaux acceptés sont retirés (59 536 octets).
La copie source et le manifeste Docker privés sont retirés
(15 238 046 octets), avec les deux fichiers IPC qui leur
appartiennent (62 915 450 octets). L’absence est vérifiée.
Les binaires Store dont le fichier de dépendances ne
permet pas d’attribuer un usage exclusif restent conservés.

### 28 novembre — Échec d’entrée et prochain raccord de publication

`1cd0a2a` corrige le refus du plafond agent nul pour le
seul `fail` racine v1.1/v1.2. Le témoin vérifie aussi les
horodatages identiques et l’absence d’échéance demandés
par la revue Standards. ROOT réutilise le témoin pour les
deux profils et compose F005 avec F006. Les essais Store
et la vérification documentaire du candidat sont en cours.

`/root/m2_spec_c2` établit en lecture seule que
`ValidateWorkflowDraft` est le premier raccord manquant
vers la publication d’un `fail` racine v1.1. Avec un
catalogue vide, le service retourne `CapabilityUnavailable`.
La compilation de la borne d’une activation, la
normalisation et l’identité de profil restent à intégrer.
Le contrôle de publication accepte déjà une feuille
`fail` sans pins si document, rapport et manifeste
concordent. Cette lecture n’est pas une preuve produit.

ROOT réutilise `g0003-m2-green-line` à partir de
`e3b077d`. `/root/m3_report_cas_spec` reprend sur
`task/g0004-m3/forbidden-root-fail-publication`, seul
écrivain du témoin IPC. Le premier cas doit obtenir un
rapport valide v1.1 sans pins, une version publiée avec
son digest exact et un run préparé qui conserve ce pin.
ROOT observera le premier refus actuel dans Docker dans
le pack F006 de cette tranche, retiré après qualification.
L’écriture du témoin avance pendant la qualification
F005. Le banc garde un seul écrivain.

`/root/m4_pagination_verify_c2` recoupe en lecture
seule le SHA, l’ascendance et les preuves de la
composition F005 `7e78702`. ROOT possède le banc
et tranche l’intégration après le terminal.

Le premier passage Docker de `7e78702` a vérifié le
formatage puis arrêté neuf cas IPC à l’initialisation
des fixtures avec `StorageLowSpace`. Le seuil attendu
est 1 Gio et l’espace disponible était d’environ
913 Mo. Les témoins Store n’ont pas été atteints.
ROOT retire douze fichiers rattachés par leur chemin
de compilation à six essais clos de publication, de
validation et de démarrage au skill canonique. Leurs
sources de banc et manifestes privés sont déjà absents.
Le retrait représente 374 962 377 octets logiques et
porte l’espace disponible de 896 436 à 1 262 416 Kio.
Le même SHA, le même conteneur et le même manifeste
de preuve repartent. Le contrôle de stockage reste actif.

### 28 novembre — Échec local F005 intégré

ROOT avance `goal/g0004-m3` sur
`7e78702927f5adee10e3a9fdfdfe817c09da7f27`, arbre
`708ab0d36df702a0234b75c67bddf3a76fd14050`.
`/root/m4_pagination_verify_c2` recoupe l’ascendance,
le SHA du banc, les trois témoins et son terminal.
Les suites Store rendent 13 et 14 réussites. L’IPC
de composition F006 rend 9 réussites, y compris la
publication concurrente et le démarrage de la tâche sur
la version déjà engagée. Zéro échec et zéro ignoré.

Le cas v1 relit le reçu et le journal identiques après
réouverture. Les cas v1.1 et v1.2 terminent avec le
plafond agent nul. Les trois témoins contrôlent une
activation, des horodatages identiques, zéro tâche,
zéro invocation et zéro timer. Le diagnostic est
conservé dans `RunTerminated`. Le démarrage d’une
procédure `fail` depuis un brouillon publié par le
daemon garde son témoin F006 séparé.

```sh
cargo +1.94.1 fmt -p unleash-store -p unleash-daemon -p unleash-protocol -- --check
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_workflow_draft_ipc -- --test-threads=2
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_run_plan --test t_f005_task_activation -- --test-threads=2
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f005_run_plan --test t_f005_task_activation -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f006_workflow_draft_ipc -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-store --no-deps --lib
```

Les six contrôles terminent à zéro dans Docker Linux
ARM64 hors réseau. Sur le candidat documentaire
`00aa4f5`, `validate.py` lit 47 documents et rend
zéro erreur et zéro avertissement. Le dernier commit
ne touche que le formatage Rust.

Le checkout GUI `g0006-m5-gui-socle` est de nouveau
propre sur `task/g0006-m5/gui-connection-port@9dc8bb3`.
ROOT retire `task/g0004-m3/local-failure-at-start`
sans force et vérifie l’absence de sa ref. Après lecture
des preuves, six logs (35 602 octets), deux répertoires
Docker de source et de manifeste (15 253 103 octets)
et deux fichiers IPC privés (62 923 799 octets) ont
été retirés et vérifiés absents.

### 28 novembre — Publication F006 d’un échec local v1.1

`/root/m3_report_cas_spec` remet le témoin seul sur
`53cdbe2ce381e943d026f8d228d49d65313ad50c` et libère
le checkout. Dans Docker, un test échoue à
`ValidateWorkflowDraft` avec `CapabilityUnavailable`,
zéro ignoré. La préparation par IPC et la publication
restent les oracles suivants. Le résultat rouge et son filtre figurent dans la recette ci-dessous.
La composition du témoin avec F005 est
`4b58e2c50ec408fd25c08460054968c24e839611`.

| Périmètre | Responsable et checkout existant | Indicateur attendu |
| --- | --- | --- |
| REQ-COMP-007 · Normalisation | `/root/m3_ast_c2`, Codex2 Sol 6.2 Max, parent `/root` `01a1eeb2-a996-7291-9f6d-1e99f6534683`. Écriture exclusive Harness sur `task/g0004-m3/normalize-local-fail` à partir de `7e78702` dans `g0003-m2-green-line-f012`. | `compile_workflow` relit et rend les octets JCS exacts d’un `fail` racine v1.1, sans binding et sous `forbidden`. Il confirme une activation, préserve le code et le message et garde les refus des autres formes. Témoin de compilateur puis correctif. |
| REQ-COMP-009 · Service | ROOT, écrivain des modules de validation dans `g0003-m2-green-line` sur `task/g0004-m3/forbidden-root-fail-publication`. | Rapport v1.1 avec manifeste vide, publication et run préparé épinglé. Les chemins v1 et les références de catalogue existantes conservent leurs garanties. |
| F002 · Classification de reprise | `/root/m2_standards_c2`, Codex2 Sol 6.2 Max, même parent. Lecture seule de `7e78702` dans `g0006-m5-tui-overview`. | Identifier s’il reste un calcul dépendant du moteur après `23097e9`, sa frontière et un témoin de fixture utile. ADR-20 reste proposé. |

ROOT possède le banc Docker existant et la composition.
Les deux écrivains restent dans des fichiers et checkouts
distincts. Les preuves du correctif rejoignent le pack
F006 existant et les branches fusionnées sont retirées
après acceptation. Aucun nouveau worktree.

La revue de `/root/m3_report_cas_standards` repère un
rapport v1.1 associé à un manifeste v1. Le correctif
`8d05d4f` ajoute le manifeste vide v1/v1.1 et exige
ses octets exacts si la référence est fournie. Le
manifeste v1 historique reste identique. La contre-revue
lève le HOLD. Le témoin Harness `76f70ba` échoue seul
avec `UnsupportedProfile(V1_1)`. `/root/m3_ast_c2`
engage la passe pure sur `72cb858`. La composition
`0e25752` échoue d’abord au prévol d’une fixture à
1 064 763 392 octets disponibles pour un seuil de 1 Gio.
ROOT retire la copie (15 412 Kio) et le binaire
(17 178 138 octets avec sa dépendance) du rouge Harness
clos. L’espace disponible passe de 1 041 984 à
1 074 136 Kio. Le même SHA et la même configuration
rendent ensuite le témoin IPC vert, 1 réussi.

### 28 novembre — Définition v1.1 publiée et exécutée sans modèle

`goal/g0004-m3@48a77aeda548f33cd2ad97027a448875cd0860cd`, arbre
`efb84582b02207023c1694ebc9383229adc67f21`. ROOT
intègre par avance rapide. Le parcours IPC réel sur
une fixture SQLite crée le brouillon, revalide le même
manifeste vide, publie les octets JCS, prépare et démarre
le run fixé à la version et au digest. `GetRun` relit
l’état `failed`. Le rejeu rend le reçu de démarrage
identique. Le manifeste et les octets publiés sont
relus après arrêt. Les plafonds modèle, agent et action
de la fixture valent zéro. Le compilateur conserve
le code et le message et refuse une action racine v1.1.

Recette exécutée dans Docker Linux ARM64 hors réseau
avec Rust 1.94.1 et le Cargo.lock existant.

```sh
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_publish_workflow_ipc t_f006_009_publishes_forbidden_v1_1_root_fail_for_create_run -- --exact
cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_007_compiler_normalizes_merge_only t_f006_007_normalizes_forbidden_v1_1_root_fail -- --exact
cargo +1.94.1 fmt -p unleash-store -p unleash-daemon -p unleash-harness -- --check
cargo +1.94.1 test --locked --offline --manifest-path <preuve>/Cargo.toml --test t_f006_publish_workflow_ipc -- --test-threads=1
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f006_publish_workflow_ipc -- -D warnings
cargo +1.94.1 test --locked --offline -p unleash-harness --test t_f006_007_compiler_normalizes_merge_only
cargo +1.94.1 clippy --locked --offline -p unleash-harness --lib --test t_f006_007_compiler_normalizes_merge_only -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-harness -p unleash-daemon --no-deps --lib
```

Les deux premiers filtres rendent chacun 1 échec et 0
ignoré sur leurs premiers candidats `53cdbe2` et
`76f70ba`. Après correction, le filtre IPC réussit.
Sur `1597997`, Rustfmt passe, 7 cas IPC et 8 Harness
passent. Clippy Harness et Rustdoc terminent à zéro.
Clippy daemon demande de scinder deux fonctions du
témoin. Le dernier delta n’extrait que la définition
et l’affectation de la mission dans la fixture IPC.
Sur `48a77ae`, 7 cas IPC, zéro échec
et zéro ignoré, Rustfmt et Clippy daemon strict
terminent à zéro. ROOT et `/root/m4_pagination_verify_c2`
vérifient le SHA, le terminal, le delta et la validité
des huit cas Harness et de Rustdoc sur entrées
inchangées. La qualification reste ciblée au profil
v1.1, au Store et au socket du daemon de fixture.
Les clients natifs et la publication v1.2 restent ouverts.

Pendant la qualification, `/root/m2_spec_c2` précise
la suite F005/F008. Le writer conserve déjà l’identité
run/nœud/itération/tentative. Le prochain témoin doit
engager et relire le résultat terminal exact d’une
activation après réouverture. Le verdict F008 doit
porter sur cette révision quand le contrat l’exige.
Le choix garde ensuite deux oracles, première branche
dont la garde est vraie et absence d’écriture tant que
le résultat reste inconnu. Le test de sélecteur pur
existe déjà. La production durable du résultat reste
à implémenter.

Pour F002, `/root/m2_standards_c2` confirme que le
calcul sur observations est déjà indépendant de
SQLite. La prochaine frontière vers MySQL est
l’opération Store typée qui persiste la classification
et clôt la reprise dans la transaction existante.
Le scénario IPC SQLite prévoit déjà perte de réponse,
rejeu et redémarrage. La revue est statique. ADR-20
reste proposé et le second moteur reste à qualifier.

#### Clôture des ressources F006

Les deux checkouts sont propres et détachés sur
`48a77ae`. ROOT retire sans force les branches
`task/g0004-m3/normalize-local-fail` et
`task/g0004-m3/forbidden-root-fail-publication` et
vérifie l’absence des deux refs. Le retrait Git normal
de `g0003-m2-green-line` et `g0003-m2-green-line-f012`
échoue sur leur chemin physique car Git enregistre
encore le montage `/Volumes/personal_folder`. Les
deux chemins existent sous `/Volumes/personal_folder-1`
et les deux entrées Git historiques sont encore
présentes. ROOT garde cette clôture ouverte jusqu’à
réconciliation du montage enregistré.

Le pack brut examiné a été retiré et son absence
vérifiée. Sept logs et un patch totalisent 33 888
octets logiques. Les deux dossiers Docker libérés
totalisent 17 896 Kio et les quatre fichiers de
tests privés 80 166 542 octets logiques. `df -Pk /tmp`
passe de 1 054 912 à 1 151 008 Kio disponibles. La
recette et les résultats restent au-dessus.

### 28 novembre — Résultats de tâches et port de reprise

ROOT reprend Codex2 et les deux checkouts propres,
détachés sur `48a77aeda548f33cd2ad97027a448875cd0860cd`.
Le retrait physique reste ouvert depuis le changement
de point de montage SMB. Les deux branches sont
réservées par Git sur la base exacte, sans worktree neuf.

| Périmètre | Responsable et checkout | Critère |
| --- | --- | --- |
| REQ-PERSIST-001 / REQ-CORE-006 · Fin de reprise | `/root/m3_ast_c2`, Codex2 Sol 6.2 Max, parent `/root` `01a1eeb2-a996-7291-9f6d-1e99f6534683`. Écrivain exclusif de `task/g0004-m3/store-recovery-classification` dans `g0003-m2-green-line-f012`. | Appeler la fin de reprise typée depuis le Store puis depuis le daemon. Préserver la même transaction, les mêmes liens de journal, les modes et les écritures de reprise. Témoin avec une base de fixture, puis cas IPC de démarrage et de reprise. ADR-20 reste proposé. |
| REQ-WF-002 / F008 · Résultat terminal | ROOT sur `task/g0004-m3/workflow-task-result` dans `g0003-m2-green-line`. `/root/m2_spec_c2`, Codex2 Sol 6.2 Max, même parent, vérifie en lecture seule l’entrée existante capable d’apporter un résultat attribuable. | Relier le résultat à l’activation et à la révision du contrat, puis relire les mêmes faits après réouverture. Conserver absence ou état inconnu quand le producteur ou la preuve manque. |

ROOT tient les preuves dans `.claude/evidence/g0004-m3/f002-recovery-classification-20261128/`
et `.claude/evidence/g0004-m3/f005-task-result-20261128/`.
Le banc Rust Docker reste sérialisé. ROOT intègre les
candidats qualifiés et clôt les ressources après la
dernière lecture des preuves.

#### Premier résultat et témoin suivant

F002. Sur `f912001ec986a266536e318f9c1acc5a3c9c6432`,
Docker exécute la commande suivante. La compilation
s’arrête sur E0599, la méthode Store manque. Aucun
test métier ne s’exécute à ce stade.

```sh
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_recovery_classification t_f002_001_finishes_daemon_recovery_with_the_started_event -- --exact
```

F005/F008. La revue de `/root/m2_spec_c2` confirme
que le changement d’état générique peut écrire
`completed` sans conserver une sortie. Le checkpoint
place l’invocation en attente durable. Le broker
conserve une preuve d’action. Aucune de ces voies
n’apporte la sortie terminale attribuable requise.

`/root/m3_report_cas_spec`, Codex2 Sol 6.2 Max, même
parent ROOT, rédige uniquement le témoin
`t_f003_001_invocation_completion_requires_durable_output`
dans le checkout du résultat. Après sa remise ROOT
exécute le premier essai puis corrige la transition.
La base SQLite de fixture doit conserver l’état, la
révision et l’occupation de la réservation et ne
rendre ni nouveau reçu ni nouvelle entrée de journal
en cas de refus. Le résultat positif lié à l’activation,
le verdict F008 et l’engagement du choix restent des
critères ouverts.

Pendant l’écriture M3, les deux lectures sont
indépendantes. `/root/m2_spec_c2` examine les
objets et références déjà disponibles pour le
premier résultat terminal positif sur `48a77ae`.
`/root/m2_standards_c2` vérifie les refs et checkouts
M2 en lecture seule pour trouver une voie
d’intégration sans toucher au verrou SMB.
Les deux agents reprennent leurs conversations
Codex2 Sol 6.2 Max sous le même parent ROOT.

#### Candidats composés et témoins Store

`/root/m3_report_cas_spec` rend le checkout du
résultat propre après le témoin seul
`2d153d98e15ba7a96858298b2d7492acd33e63a5`.
Sur ce SHA, une invocation SQLite de fixture a une
tentative active et un fence courant. La commande
sans sortie ni preuve engage pourtant le reçu
`Completed` en révision 3. Le filtre exact
`t_f003_001_invocation_completion_requires_durable_output`
rend 1 échec et 0 ignoré, terminal 101. ROOT ajoute
le refus typé `EvidenceUnavailable` après le contrôle
de révision en `6ddc766`. La même suite rend
18 succès, zéro échec et zéro ignoré. Clippy passe.
Rustfmt relève deux écarts du delta, corrigés sur
`0304e0482b211507244de951b9056da5fb7f619b`.

`/root/m3_ast_c2` remet `da5e5a2`, qui conserve
les écritures de classification et de fin de reprise
dans la même transaction. ROOT applique les deux
écarts de formatage sur
`0efc0028b38d5167bc208c4c910eb2218740c44b`.
`/root/m4_pagination_verify_c2` vérifie le refus
F003 et le premier échec. `/root/m3_report_cas_standards`
confirme les mêmes écritures et leur ordre en F002,
les verdicts et la cause des événements. Les deux
revues sont statiques, Codex2 Sol 6.2 Max, même
parent ROOT, checkouts rendus.

ROOT compose les deux changements sur
`d5789dbef199a673cc84750ca39136ef0ad6675f`,
arbre `86c63700073b4471986b57b1354cc9f26a1fe27c`.
Le banc Docker Linux arm64 isolé passe les trois
commandes suivantes, terminal 0. Dix-neuf cas
Store réussis, zéro échec et zéro ignoré. Les cas
socket sont encore en qualification.

```sh
cargo +1.94.1 fmt --all -- --check
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_recovery_classification --test t_f003_admission -- --test-threads=2
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f002_recovery_classification --test t_f003_admission -- -D warnings
```

Pour la prochaine tranche positive, `/root/m2_spec_c2`
confirme que le CAS existant conserve les octets
via ses objets, pins et références. La pièce à
définir au contrat est le lien unique entre la
révision terminale, la tentative courante et les
preuves originales du résultat. Un témoin devra
relire ces coordonnées, octets et références après
réouverture, puis prouver le refus pour une preuve
absente ou périmée. La consommation par les guards
et le verdict F008 restent à raccorder.

#### Qualification du démarrage et préparation de la reprise IPC

Le premier contrôle de taille en Python s’arrête
sur SIGBUS. Le suivant rencontre une erreur E/S
sur `tail`. Aucune compilation de la cible ne
démarre lors de ces deux essais. Un contrôle
équivalent avec `df -Pk /tmp` et `read` atteint
Cargo, puis les deux cas déclenchent le seuil
`StorageLowSpace` à environ 891 Mo disponibles
après édition de liens. Le seuil Store de 1 Gio
reste en place.

ROOT retire la copie Docker du candidat F002 seul
et quatre fichiers temporaires de tests Store
déjà qualifiés (27 502 173 octets logiques).
Après compilation du daemon, ROOT retire également
80 artefacts de compilation générés du seul lot
F006 `src-f006-forbidden-root-fail-1128` intégré,
dont la source Docker est déjà absente. Les
dépendances globales et les binaires courants
restent disponibles. Ce retrait ciblé porte
240 690 341 octets logiques. `df -Pk /tmp`
passe alors de 872 296 à 1 107 516 Kio libres.

Le même exécutable du SHA `d5789db` rend
2 succès, zéro échec et zéro ignoré pour
`t_f001_006_startup_barrier`, terminal 0.
Vérifiés sur socket local de fixture, la barrière
bloque l’admission pendant la reprise, les
lignes de fixture sont classifiées, et la
commande d’arrêt reste possible en reprise.
Le banc utilise un manifeste de test temporaire
pointant vers les sources du daemon exactes.
Les 305 dépendances externes correspondent au
Cargo.lock de la source. Le cas de reçu après
redémarrage reste à exécuter.

#### Intégration F002/F003 et preuves acceptées

Le second manifeste privé vise le fichier existant
`t_m1_revise_project_ipc.rs`. Les deux manifestes
restent dans le banc temporaire, avec les 305
dépendances externes du Cargo.lock d’origine.
Les commandes socket utilisent le verrou hors ligne
et exécutent les deux cibles séparément.

```sh
cargo +1.94.1 test --locked --offline --manifest-path /tmp/unleash-bench-tmpfs/tmp/proof-f003-durable-completion-1128/Cargo.toml --test t_f001_006_startup_barrier -- --test-threads=1
cargo +1.94.1 test --locked --offline --manifest-path /tmp/unleash-bench-tmpfs/tmp/proof-f002-project-resume-1128/Cargo.toml --test t_m1_revise_project_ipc -- --test-threads=1
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f001_006_startup_barrier --test t_m1_revise_project_ipc -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-store -p unleash-daemon --no-deps --lib
```

Le premier manifeste rend deux succès, le second
deux succès. Le reçu de création de projet et
les données sont retrouvés après redémarrage
sur la base de fixture. Sur l’arbre exact,
Clippy et Rustdoc ci-dessus terminent à zéro.
Le renderer utilisé par Clippy vient du build
déjà vérifié du même arbre renderer
`6a02bd2f8f025d0cb09b4bf203c99bc77e2ca7c1`.
Le formatage du workspace est vert. Les
19 cas Store et 4 sur socket totalisent
23 succès, zéro échec et zéro ignoré.

`/root/m4_pagination_verify_c2` relit les trois
journaux du candidat et accepte ces nombres,
le SHA et leurs limites. ROOT examine aussi
Clippy, Rustdoc et l’arbre, puis avance
`goal/g0004-m3` de `48a77ae` à
`d5789dbef199a673cc84750ca39136ef0ad6675f`
par fast-forward. L’arbre
`86c63700073b4471986b57b1354cc9f26a1fe27c`
est celui qualifié. Le checkout du jalon
est propre après fusion. L’essai couvre
Linux arm64 et SQLite. MySQL, les clients
natifs, la campagne de sortie M3 et le
résultat positif F005/F008 restent ouverts.

#### Clôture des ressources F002/F003

Six sous-agents Codex2 ont rendu les deux
candidats, leurs revues et les vérifications
indépendantes M1/M2. ROOT reprend les deux
checkouts après leur remise. Git ne trouve
aucun changement suivi, non suivi ou ignoré
dans les deux checkouts avant détachement.
Leurs deux SHA sont inclus dans
`goal/g0004-m3@d5789db`. Les branches
`task/g0004-m3/store-recovery-classification`
et `task/g0004-m3/workflow-task-result` sont
retirées avec `git branch -d`. Le registre des
refs confirme leur absence.

Les deux répertoires propres et détachés
`g0003-m2-green-line` et `g0003-m2-green-line-f012`
existent toujours sous `/Volumes/personal_folder-1`.
Git garde les entrées de l’ancien chemin sous
`/Volumes/personal_folder`. Leur retrait physique
reste ouvert sous responsabilité ROOT et reprend
quand le chemin enregistré est accessible ou
réconcilié. Le verrou du checkout principal
est suivi par M2.

Après acceptation et départ des derniers
lecteurs, ROOT retire 11 journaux des deux
packs de ce lot (27 356 octets logiques). Le
banc libère l’exécutable de la barrière (62 214 148
octets avec son fichier de dépendances), puis la
source composée et ses deux manifestes (17 992
Kio) et l’exécutable du reçu projet (62 342 069
octets avec son fichier de dépendances). Les 88
artefacts Cargo locaux attribués à la seule
source composée sont retirés (253 532 570
octets logiques). Les absences sont vérifiées.
`df -Pk /tmp` passe de 1 071 496 à 1 398 128
Kio disponibles pendant ce dernier nettoyage.
Le banc et ses dépendances partagées restent
réutilisables. La recette et les résultats par
version sont conservés dans ce journal.

### 28 novembre — Reprise des sorties et de l’arrêt durable

Le candidat précédent a avancé `goal/g0004-m3` à
`d5789dbef199a673cc84750ca39136ef0ad6675f`
et ses deux branches sont retirées. ROOT contrôle
les deux checkouts propres et détachés avant
réutilisation. Leur départ physique se rouvre
quand le chemin SMB enregistré est réconcilié.
Aucun nouveau checkout ni Goal. Un seul banc
Rust Docker Linux arm64.

`/root/m2_spec_c2` poursuit F003/F005 en
lecture seule sur le SHA exact. Il retrace
le démarrage du worker jusqu’à l’attente
du drainage, puis situe le port de collecte
nécessaire au raccord avec l’invocation.
`/root/m4_pagination_verify_c2` lit M4
`80349097935fc2b54a2044a2b6bbaa854c32b8aa`
pendant ce travail. Il identifie le premier
témoin utile de plan d’adoption et lease
sur un dépôt Git synthétique existant.
Ces deux agents réutilisent leurs conversations
Codex2 Sol 6.2 Max, parent ROOT
`01a1eeb2-a996-7291-9f6d-1e99f6534683`.
ROOT tient observations, preuves d’exécution
et intégrations.

#### Événements de désactivation dans le Store

REQ-PERSIST-001 et REQ-CORE-006. ROOT réserve
`task/g0004-m3/store-shutdown-events` à
`/root/m3_ast_c2`, Codex2 Sol 6.2 Max, même
parent natif. Checkout existant
`g0003-m2-green-line-f012` sur le SHA M3 exact.
Le lot se limite aux deux transitions
`DaemonStopRequested` et `DaemonStopped`.
Il conserve l’état, la révision, les octets du
payload, la cause des événements et le refus
des transitions de domaine invalides.

Le seam est le Store et la base SQLite locale
de fixture. Le premier témoin prouve les deux
événements, l’idempotence et la relecture
après réouverture. Aucun processus de produit
ni appel externe n’est requis pour ce témoin.
Après le premier rouge, le daemon appelle
le Store pour les mêmes deux transitions.
ROOT possède le banc et l’intégration.
Pack `.claude/evidence/g0004-m3/f002-shutdown-20261128/`.

#### Première sortie candidate durable

La revue du worker confirme que le dernier
fait disponible est `InvocationStarted`, le
manifeste d’entrée et les accusés Ready /
Activated. Le contrôleur attend ensuite le
drainage. La fermeture ne fournit aucune
sortie métier. Elle conserve la capacité
en attente de réconciliation.

REQ-AGENT-001 / REQ-WF-002. ROOT réserve
`task/g0004-m3/invocation-output-candidate`
dans `g0003-m2-green-line` à
`/root/m3_report_cas_spec` pour le témoin
seul, Codex2 Sol 6.2 Max, même parent.
Le Store collecte des octets JSON fictifs
rattachés au bon `InvocationStarted` et à
la tentative encore détenue. Le lecteur
renvoie les mêmes octets après réouverture.
Une autre tentative, une coordonnée périmée
ou une deuxième sortie différente ne peut
publier ou écraser cette référence. L’état
de l’invocation et l’occupation restent
inchangés. Le test ne lance aucun worker et
la sortie n’établit aucun verdict de clôture.

ROOT garde la mise en œuvre Store, le banc
Docker et l’intégration après le témoin. Les
écritures de cette étape se limitent au test
`t_f003_001_records_invocation_output_candidate`
dans `t_f003_admission.rs`. Le pack est
`.claude/evidence/g0004-m3/f005-invocation-output-20261128/`.
Le raccord du producteur runtime, la décision
terminale et le choix sur résultat continuent
sur leurs critères distincts.

#### Premier rouge de l’arrêt et voie d’adoption M4

Le témoin F002 seul `8cec6570af25c5bb126339ba0f443740bf0fb2da`
échoue à la compilation dans Docker (E0432 et E0599,
terminal 101). Le type et la méthode attendus
sont absents. Aucun cas métier n’a été exécuté
sur ce SHA. `/root/m3_ast_c2` reprend l’écriture
F002 pour raccorder les deux phases d’arrêt.

Sur M4 `8034909`, `/root/m4_pagination_verify_c2`
repère la transaction d’engagement du plan
révisionné avec la lease de la même ref Git,
avant visibilité de l’intention `Authorizing`.
Les deux fences ont des fonctions différentes.
Le fence monotone de la ressource reste dans la
liaison du plan tandis que le broker attend son
fence de contrôle `0`. Le témoin futur couvrira
une lease détenue par un autre propriétaire,
puis engagement unique et rejeu de l’intention
associée à la bonne lease. Revue statique.

#### Composition et contrôles en cours

Le témoin F005 `7ffa4d9` rend E0599 sur les
deux méthodes attendues dans Docker. Le
premier port `fd0bd20` rétablit les 19 cas
Store et Clippy. Rustfmt signale une ligne
du témoin à corriger. `/root/m2_spec_c2`
confirme statiquement le scope de tentative
et demande des assertions d’erreur typées.
`/root/m3_report_cas_standards` constate
qu’un objet de contenu identique retenu
en `text/plain` resterait illisible après
attribution comme sortie. Le témoin
`7c8384a` reproduit ce défaut à l’exécution.
Le correctif `c0f1a6d` valide l’objet avec
le lecteur borné existant avant attribution.
Il couvre aussi le rejeu exact. Le dossier
de conception documente la référence durable.

Le candidat F002 `2b56f54` passe deux cas
Store et Clippy. ROOT corrige sa ligne de
formatage dans `a339912`. L’acceptation
statique s’appuie sur la revue de
`/root/m4_pagination_verify_c2`.

ROOT compose les deux branches en
`bcd92f430a884bec2e2db098374db24faeb56458`,
arbre `c995cb2f849bacf7bcbd87fe44eaaa7a58bc575d`.
Les contrôles de cette composition sont
en cours. La contre-revue du correctif
réutilise `/root/m3_report_cas_standards`.
`/root/m3_ast_c2` utilise le temps de
qualification pour identifier en lecture
seule le premier parcours MySQL lié à la
configuration réelle du daemon. Ces appuis
gardent leur compte Codex2 et le même parent.

#### Résultats intégrés et prochaine exécution

`/root/m3_report_cas_standards` rend GO
statique sur `c0f1a6d`. La composition
`bcd92f4` rend 21 succès Store et Clippy
à zéro. Rustfmt retrouve une seule ligne
d’import dans le témoin. ROOT la corrige
et rejoue les portes ciblées sur
`adaaa870c14bd85bf1a444ca48c949b31ebba50e`,
arbre `4def62a8d211f038b760cb33e752755d91ddafb4`.

```sh
cargo +1.94.1 fmt --all -- --check
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_recovery_classification --test t_f003_admission -- --test-threads=2
cargo +1.94.1 test --locked --offline --manifest-path /tmp/unleash-bench-tmpfs/tmp/proof-m31-startup-1128/Cargo.toml --test t_f001_006_startup_barrier -- --test-threads=1
cargo +1.94.1 test --locked --offline --manifest-path /tmp/unleash-bench-tmpfs/tmp/proof-m31-shutdown-1128/Cargo.toml --test t_f001_007_pause_stop_outcomes -- --test-threads=1
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f002_recovery_classification --test t_f003_admission -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f001_006_startup_barrier --test t_f001_007_pause_stop_outcomes -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-store -p unleash-daemon --no-deps --lib
```

Les deux manifestes IPC de qualification
prennent chacun le fichier de test original.
Le contrôle recoupe les 305 dépendances
externes avec le verrou de la source.
Les deux suites Store passent à 2 et 19.
Les deux suites socket passent à 2 chacune.
Total 25 réussites, zéro échec, zéro ignoré.
Le drainage injecté couvre le délai et les
issues complètes, partielles et inconnues.
Le témoin Store relit exactement les deux
événements après réouverture. Le témoin
F005 vérifie le refus du type incompatible,
le rejeu et les octets relus. Rustfmt,
Clippy et Rustdoc terminent à zéro. Clippy
réutilise le renderer de l’arbre identique
`6a02bd2f8f025d0cb09b4bf203c99bc77e2ca7c1`.

Le validateur Python système rend initialement
un avertissement de dépendance absente.
`uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py .`
rend ensuite zéro erreur et zéro avertissement,
27 schémas et 47 documents. Le dossier et ses
empreintes sont identiques sur le SHA intégré.

`/root/m4_pagination_verify_c2` recoupe les
trois journaux, le SHA, le total et les limites.
ROOT examine aussi les lints, Rustdoc et le
dossier, puis avance `goal/g0004-m3` de
`d5789db` à `adaaa87` par fast-forward.
Le checkout du jalon est propre. La preuve
porte sur Linux arm64 et SQLite avec
drainage injecté. Les essais exhaustifs
du workspace et les clients natifs restent
à qualifier pour cette composition.

En parallèle de la validation, les appuis
isolent les prochains raccords.

- F005, `/root/m2_spec_c2`. Le contrôleur
  possède le curseur de démarrage mais le
  worker attend le drainage après `Activated`.
  Adapter une donnée locale de fixture en
  sortie déterministe collectée par tentative.
  Vérifier les octets dans le Store et les
  relire après redémarrage. Les verdicts F008
  et l’unicité du choix relèvent de leurs
  propres témoins. Le compilateur et la
  publication requièrent encore la prise en
  charge de `choice`. Le profil sans modèle
  requiert une `action` installée.
- F002, `/root/m3_ast_c2`. Commencer
  par porter le profil explicite de `Args`
  au choix d’ouverture et vérifier le refus
  au démarrage lorsque l’ouvreur MySQL de
  fixture échoue. Le critère couvre l’état
  du socket et des données SQLite ainsi que
  la cohérence de la base lors de l’attachement.
  Rejouer ensuite T-F001-005 sur une base
  MySQL dédiée avec un seul projet, un seul
  événement et le même reçu après reprise.
  ADR-20 reste proposé. Configuration,
  adaptateur et essais MySQL restent ouverts.

#### Clôture des branches et du banc

Les cinq sous-agents mobilisés ont rendu
leurs implémentations, témoins ou revues.
ROOT vérifie les deux checkouts propres,
sans changement suivi, non suivi ou ignoré.
Leurs deux SHA sont inclus dans le jalon.
Les branches `task/g0004-m3/invocation-output-candidate`
et `task/g0004-m3/store-shutdown-events` sont
supprimées avec `git branch -d` et les refs
ont disparu.

Les deux worktrees détachés
`g0003-m2-green-line` et `g0003-m2-green-line-f012`
restent présents sous `/Volumes/personal_folder-1`.
Le registre Git vise toujours l’ancien chemin
`/Volumes/personal_folder/Unleash`, inaccessible.
ROOT garde la clôture physique ouverte jusqu’à
réconciliation de ce montage. Le verrou SMB
du checkout M2 est également toujours présent.

Après synthèse et contre-vérification, les
deux packs de preuves brutes sont retirés
(10 journaux, 31 365 octets logiques). Deux
exécutables IPC et leurs fichiers de
dépendances avaient été retirés après chaque
essai (124 439 814 octets). Les 92 derniers
artefacts Cargo privés vérifiés, dont les
deux binaires de test Store, représentent
281 608 218 octets logiques. La source
temporaire et les deux manifestes IPC
(18 012 Kio) sont également retirés.
Le dernier nettoyage fait passer le libre
de 1 102 608 à 1 395 784 Kio dans le banc.
Le cache partagé et le banc restent disponibles.

### 28 novembre — Collecte du worker et choix du stockage

La composition précédente a avancé M3 à
`adaaa870c14bd85bf1a444ca48c949b31ebba50e`.
ROOT vérifie les deux worktrees détachés et
propres, puis réserve deux branches depuis
cette base. Les agents réutilisent leurs
conversations natives Codex2 Sol 6.2 Max
rattachées à ROOT
`01a1eeb2-a996-7291-9f6d-1e99f6534683`.
ROOT conserve le banc Docker, le suivi et
l’intégration. La création de worktree est
inutile pour ces deux lots.

| Lot | Propriétaire et checkout | Résultat à vérifier |
| --- | --- | --- |
| REQ-AGENT-001 / REQ-WF-002 · Collecte | `/root/m2_spec_c2`, `task/g0004-m3/collect-worker-json`, `g0003-m2-green-line`. Écriture limitée au canal du worker, à son contrôleur et à leurs témoins. | Traiter un résultat JSON de fixture reçu après activation par le canal existant et le retenir sur la tentative exacte. Relire les octets et vérifier que l’occupation et l’état sont conservés par la collecte. Un résultat pour une autre tentative n’est pas retenu. |
| REQ-PERSIST-001 · Choix du stockage | `/root/m3_ast_c2`, `task/g0004-m3/startup-storage-selection`, `g0003-m2-green-line-f012`. Écriture limitée à la configuration et au début du démarrage du daemon, à son erreur typée et au témoin de démarrage. | Le choix programmatique MySQL indisponible échoue avant l’attachement et l’ouverture SQLite. Le chemin SQLite reste le défaut. L’exposition de la configuration CLI et la connexion MySQL sont suivies à part selon ADR-20. |

Les témoins sont écrits avant implémentation.
Le premier contrôle utilise une trame en
mémoire et une base de fixture, avec un
résultat déterministe. Le second invoque
le démarrage du daemon sur des chemins
temporaires de fixture. Les commandes de
qualification ciblent `--lib worker_launch::tests::t_f003_001_collects_owned_invocation_output -- --exact`
et `--test t_f001_006_startup_barrier t_f002_001_explicit_mysql_does_not_open_sqlite -- --exact`.
Le banc utilise Rust 1.94.1 dans Docker,
les dépendances verrouillées hors ligne
et les journaux temporaires des packs
`.claude/evidence/g0004-m3/f005-worker-output-channel-20261128/`
et `.claude/evidence/g0004-m3/f002-storage-selection-20261128/`.

Le témoin F002 seul `f1a521875815d3c2a4991a842a044a2d688244fd`
échoue dans Docker avec E0432, E0560 et E0599 sur
le type, le champ et l’erreur attendus. Aucun
cas n’est exécuté sur ce SHA. Le manifeste
de qualification vise le fichier d’origine
et retrouve les 305 dépendances externes
du verrou initial. Le correctif `15df3da`
revient propre pour la qualification.
Le témoin F005 seul `035e9dd3d5ee0e6437be86f6dff1865c042adcdc`
est transmis au banc pendant cette correction.

`/root/m3_report_cas_standards` examine en
parallèle les entrées du futur adaptateur.
Le writer SQLite engage l’événement avant
son reçu grâce aux clés étrangères différées.
Le premier témoin MySQL devra engager le
reçu et l’événement dans un ordre compatible
avec les clés vérifiées à l’insertion. Il
couvrira une création en révision 1, un seul
événement causal et l’annulation des trois
écritures si le journal échoue. Le parcours
IPC ajoute principal, reprise et arrêt sur
la même lignée.

Le manuel MySQL 8.4 confirme la vérification
immédiate des clés étrangères InnoDB.
`SQLx 0.9.0` est un candidat à qualifier.
Son manifeste déclare Rust 1.94.0 et la
licence MIT ou Apache-2.0. Le pilote MySQL
propose `VerifyIdentity` et un runtime Tokio
avec Rustls. Le verrou et la validation TLS
sur un serveur de fixture restent à vérifier.
Le workspace utilise toujours ses dépendances
précédentes. [Clés étrangères InnoDB](https://dev.mysql.com/doc/refman/8.4/en/ansi-diff-foreign-keys.html) · [Manifeste SQLx](https://raw.githubusercontent.com/transact-rs/sqlx/v0.9.0/Cargo.toml) · [Vérification de l’identité TLS](https://docs.rs/sqlx/0.9.0/sqlx/mysql/enum.MySqlSslMode.html)

Le premier montage de preuve F005 s’arrête
pendant la préparation du manifeste invité
avec un `Bus error`. Un script resserré
prépare le manifeste du véritable `src/lib.rs`
et conserve 305 dépendances du verrou. Il
écarte les dépendances de tests d’interface
qui ne servent pas ce fichier de bibliothèque.
Le témoin F005 `035e9dd` rend alors E0432
sur le lecteur manquant, puis E0282 en
conséquence. Terminal 101. Le correctif
reprend à partir de ce rouge observé.

#### Démarrage F002 intégré

Le candidat `15df3dab0cb2797f7091ab7807175ba747f2326f`
passe les trois scénarios de démarrage sur
Linux arm64, zéro échec, zéro ignoré. Ils
couvrent le refus MySQL à froid, le défaut
SQLite et le refus d’attachement à cette
instance pour une demande MySQL. Le programme
de fixture utilise le socket local et une
base temporaire. La connexion MySQL reste
à qualifier.

```sh
cargo +1.94.1 test --locked --offline --manifest-path /tmp/unleash-bench-tmpfs/tmp/proof-m32-storage-green/Cargo.toml --test t_f001_006_startup_barrier -- --test-threads=1
cargo +1.94.1 fmt --all -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f001_006_startup_barrier -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-daemon --no-deps --lib
```

Toutes les commandes terminent à zéro.
Spec et Standards relisent le diff figé.
`/root/m4_pagination_verify_c2` recoupe SHA,
périmètre, essais et lints. Le choix Rust
ajoute un champ à `DaemonConfig`. Les
consommateurs du dépôt conservent le défaut.
ADR-20 documente le refus anticipé et reste
proposé. Après régénération, validation
du dossier avec `jsonschema`, zéro erreur
et zéro avertissement. Seuls ADR, manifest
et empreintes distinguent l’arbre intégré
`977da7811c86fc1debcd90512f3349a520f56494`
du candidat Rust. ROOT avance le jalon
par fast-forward à `3bfac52`.

#### Qualification du raccord F005

Le candidat `15164aa` fournit une trame
privée attribuée à l’ACK d’activation et
son raccord dans le contrôleur. ROOT
qualifie le témoin mémoire et Store dans
le véritable `src/lib.rs` via le manifeste
isolé. Il sélectionne aussi les deux
témoins existants `managed_workers::tests`
de continuité du drainage sur tâches Tokio
de fixture, sans lancement de processus
produit. Spec et Standards relisent
ce même diff pendant le banc.

Le premier candidat compile mais le témoin
s’interrompt lors d’un appel Store bloquant
depuis Tokio. Standards relève aussi un
risque de blocage si le drainage interrompt
une écriture sur le tube. `d720a7c` place
la préparation SQLite hors de Tokio, ajoute
le cas de drainage prêt et ferme les deux
tubes avant l’attente du processus. Spec
valide le raccord et Standards relit ce correctif.
Le tube natif saturé reste à qualifier.

La composition `24835f9` passe les trois essais.
Clippy révèle trois chargements redondants
de modules de fixture et une recherche de
`clippy.toml` à partir du manifeste isolé.
`3694d14` réutilise les fixtures existantes
et la commande référence la configuration
du dépôt. Le dossier validé à `ad0627a`
rend zéro erreur et zéro avertissement.
Ce candidat passe également les trois essais.
Rustfmt demande ensuite deux retours à la ligne,
appliqués dans le candidat final.

#### Raccord F005 intégré

Le candidat `e5e5e6ec2ea516335b023868bc1169ff3b4505e4`
rend trois succès, zéro échec et zéro ignoré
avec Rust 1.94.1, Linux arm64, Docker et le
verrou hors ligne de 305 dépendances externes.
Le premier test transmet la trame après
activation et relit les octets et le digest.
Il vérifie aussi le refus d’une autre tentative,
le drainage prêt et la conservation de l’état
et de la capacité. Les deux autres tests
exercent le suivi des tâches en mémoire
pendant le drainage.

```sh
cargo +1.94.1 test --locked --offline --manifest-path /tmp/unleash-bench-tmpfs/tmp/proof-m32-worker-green-final/Cargo.toml --lib worker_launch::tests -- --test-threads=1
cargo +1.94.1 test --locked --offline --manifest-path /tmp/unleash-bench-tmpfs/tmp/proof-m32-worker-green-final/Cargo.toml --lib managed_workers::tests -- --test-threads=1
cargo +1.94.1 fmt --all -- --check
CLIPPY_CONF_DIR="$PWD" cargo +1.94.1 clippy --locked --offline --manifest-path /tmp/unleash-bench-tmpfs/tmp/proof-m32-worker-green-final/Cargo.toml --lib --tests -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-agent-worker -p unleash-daemon --lib -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-agent-worker -p unleash-daemon --no-deps --lib
```

Le manifeste de preuve vise le véritable
`src/lib.rs` du daemon avec les lints du
workspace et les dépendances de ses tests.
Le renderer compilé antérieurement correspond
au même arbre `apps/gui-renderer` et sert au
Clippy et au Rustdoc du workspace. Les six
commandes terminent à zéro. ROOT constate le
terminal Docker du candidat exact après le
recoupement indépendant du diff et du compte
des tests par `/root/m4_pagination_verify_c2`.
La branche `goal/g0004-m3` avance de
`3bfac52` à l’arbre vérifié
`a76789b4a191b0ff025e8c9f54e07bad105d7208`.

La validation R7 couvre la documentation
de la trame. La suite du workspace, le
worker produisant un vrai résultat, le
tube natif et les clients macOS restent
hors des validations de ce lot. Le prochain
lot F005 raccorde la sortie métier au
verdict F008. En parallèle, F002 doit
qualifier `CreateProject` et son reçu
dans une transaction InnoDB de fixture.

#### Source de la fixture MySQL

L’index officiel MySQL 8.4 déclare le manifeste
Linux arm64 `sha256:ca75bd73d5bdbd296b5a2136f5b9cc24ef59e79231dfd7cd86b05a075bb0f2b5`
pour MySQL 8.4.13.1, 225 667 194 octets
compressés. Docker CLI échoue à lire le
manifeste depuis ce poste car
`docker-credential-desktop` est indisponible
dans son PATH. La source publique donne une
référence épinglable. Le transfert et le
démarrage du serveur restent à qualifier.
[Manifeste officiel](https://raw.githubusercontent.com/docker-library/repo-info/master/repos/mysql/remote/8.4.md#mysql84---linux-arm64-variant-v8)

#### Clôture des ressources des deux lots

ROOT vérifie l’ascendance et l’absence
de changements suivis, non suivis ou ignorés
dans les deux checkouts. Les refs
`task/g0004-m3/startup-storage-selection`
et `task/g0004-m3/collect-worker-json` sont
supprimées après intégration et leur absence est
vérifiée. Les checkouts sont détachés et propres.

`git worktree remove` retourne 128 sur
`g0003-m2-green-line` et `g0003-m2-green-line-f012`.
Git les enregistre sous `/Volumes/personal_folder/Unleash`,
qui est absent. Leurs chemins physiques sous
`/Volumes/personal_folder-1/Unleash` existent
encore. ROOT conserve l’action de retrait
ouverte jusqu’au rétablissement du chemin
enregistré ou à une réparation coordonnée
du montage et des worktrees concernés.

Après inscription des résultats, les deux
packs de preuves brutes sont retirés
(10 journaux, 210 225 octets). Le conteneur
de banc est au repos. L’instantané du lot,
ses sept manifestes temporaires et les
sorties attribuables sont supprimés et
vérifiés absents (370 429 658 octets).
Le libre mesuré sur `/tmp` du conteneur
passe de 1 028 552 à 1 392 832 Kio.
Le cache de dépendances partagé et le banc
restent disponibles.

### 28 novembre — Sortie métier et transaction MySQL

ROOT vérifie la base M3 `e5e5e6ec2ea516335b023868bc1169ff3b4505e4`,
les deux checkouts propres et les remises précédentes closes. Les
conversations natives Codex2 Sol 6.2 Max et les checkouts existants sont
réutilisés. Chaque réservation porte une branche et un seul écrivain.

| Lot | Propriétaire et branche | Critère de remise |
| --- | --- | --- |
| F003/F005 · Sortie métier | `/root/m2_spec_c2`, parent `/root`, `task/g0004-m3/worker-result-producer` dans `g0003-m2-green-line`. | Identifier le point d’exécution produit qui fournit les octets du contrat, puis faire observer la trame et les octets sur la tentative exacte avec un témoin écrit en premier. Si une dépendance manque, la nommer avec son appelant et préparer le raccord produit vérifiable suivant. |
| F002 · Transaction MySQL `CreateProject` | `/root/m3_ast_c2`, parent `/root`, `task/g0004-m3/mysql-project-transaction` dans `g0003-m2-green-line-f012`. | Avec le contrat de commande existant, relire la même révision et le même reçu, un seul événement et aucun état partiel après l’échec d’une écriture de fixture. La sélection administrateur reste conditionnée à la parité prévue par ADR-20. |

ROOT garde les deux bancs, les commandes exactes, les preuves
`.claude/evidence/g0004-m3/f005-worker-producer-20261128/` et
`.claude/evidence/g0004-m3/f002-mysql-project-20261128/`,
les contre-vérifications et les clôtures. Tout essai Rust se fait
dans Docker avec le verrou du dépôt. Les bases, données et entrées
sont synthétiques. Aucun appel modèle réel ne fait partie du lot.

Docker Desktop refuse le transfert du manifeste MySQL épinglé
au moment de créer un lease sur le disque de sa VM. La base
containerd retourne un système de fichiers en lecture seule. Les
bancs déjà démarrés répondent à `docker exec`. ROOT vérifie un moyen
de lancer le serveur dans un banc existant. Le transfert d’image
par Docker et la transaction MySQL restent `not_run`.

#### Premiers témoins et rétablissement du banc

- F002, témoin seul `67a2f13fe89b1231b01de89b55fdfa4736344035`.
  `cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_mysql_create_project --no-run`
  donne E0432/E0433 sur le module MySQL et SQLx, terminal 101.
  L’agent poursuit le port expérimental. Il garde les opérations
  `CommitCommandRequest` et le digest v2, derrière une feature
  optionnelle et la connexion de fixture.
- F005, témoin seul `7917ff2663900af7f695ee28a99111f8ba3b4f7c`.
  `cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_task_activation t_f005_001_prepares_the_pinned_task_for_its_admitted_attempt -- --exact`
  donne E0599 sur `WorkerLaunchPreparation::workflow_task`, terminal
  101. Le programme du worker n’a pas d’exécuteur de `execute_skill`.
  ROOT affecte la préparation du vrai objet de travail au même agent.
  `claim_invocation_worker`, appelé par `worker_launch::prepare_frame`,
  doit reprendre l’entrée épinglée de la tâche et les coordonnées
  exactes de la tentative. Le transport et l’émission métier restent
  à raccorder.

La couche serveur arm64 de l’image officielle et les deux couches de
bibliothèques utilisées sont vérifiées contre le SHA-256 du manifeste.
ROOT extrait les seuls fichiers utilisés sous le tmpfs du banc
`3ddb8d3869d9`. Le binaire donne MySQL 8.4.13 Linux arm64. La
fixture s’exécute avec UID 65534, sur `127.0.0.1` dans le banc
`network=none`, avec une CA éphémère et un certificat portant
l’adresse IP. Une dépendance `libssl` et la commande `sleep` de
l’image du banc sont illisibles. Les bibliothèques de la couche
officielle et le minuteur Python déjà présent permettent de reprendre.
Le répertoire de fichiers SQL par défaut est inaccessible.
La fixture désactive les imports et exports de fichiers MySQL.

`mysql-fixture-probe.sh` renvoie zéro. Le client vérifie l’identité
TLS, obtient TLSv1.3 et `innodb_flush_log_at_trx_commit=1`.
L’insertion d’une référence absente rend MySQL 1452. La seconde
transaction est annulée. La première est relue après arrêt et
redémarrage. Les deux tables de sonde sont retirées, le serveur est
arrêté et la base synthétique attend le témoin du Store.
Cette preuve qualifie le serveur et le canal de fixture.
[Couches officielles](https://raw.githubusercontent.com/docker-library/repo-info/master/repos/mysql/remote/8.4.md)

L’appui `/root/m3_report_cas_standards` identifie que le registre
Cargo monté est en lecture seule. ROOT initialise un registre local
temporaire à partir du verrou et de 656 archives déjà disponibles.
Les métadonnées publiques et les 17 archives nouvelles de la sonde
SQLx sont recoupées par SHA-256. La sonde résout 133 dépendances
et `cargo +1.94.1 fetch --locked --offline --target aarch64-unknown-linux-gnu`
termine à zéro avec le registre local de preuve. Un scratch portant
le manifeste Store exact (`c9ab419c68aa4eb284418a4af854f73ff4b1f4619308f09fccfaed325f782e81`)
passe `cargo +1.94.1 update --offline --workspace`. Le verrou
candidat `7060c751b89d04039def886f3a766ece6553ce8b8ca327fc8d14d964917d2482`
ajoute 16 paquets et préserve les versions et empreintes existantes.
Les 17 archives de la sonde et les archives d’origine suffisent
pour le prochain build. Le cache partagé reste en lecture seule.
[Registre local Cargo](https://doc.rust-lang.org/cargo/reference/source-replacement.html#local-registry-sources)

F005 compile sur `4c15d53`. Le premier essai s’arrête sur le minimum
de 1 Gio du Store dans 17 cas d’admission. ROOT retire 78 974 976
octets de copies décompressées du cache privé, reproductibles à
partir des archives vérifiées. Le libre passe de 1 006 732 à
1 083 856 Kio. La reprise donne 19 cas d’admission verts et
14 cas d’activation verts, avec un échec dans la nouvelle fixture
avant d’atteindre le claim. Elle utilise l’identifiant préparé.
L’affectation publiée renvoie l’invocation engagée dans son reçu.
Le propriétaire corrige le témoin et retire les entrées du
workflow des écritures du Store qui n’utilisent que les coordonnées.
Spec valide le rattachement statique. Standards attend le correctif.


#### Préparation de la tâche épinglée intégrée

Le témoin F005 est rouge sur `7917ff2663900af7f695ee28a99111f8ba3b4f7c`
(code 101, E0599 sur le point d’entrée qui manque). Après correction
de la fixture et des copies capturées par le writer, ROOT intègre
`6d76f7437ea700c106c82abe138f1c12e133aa08` à `goal/g0004-m3`
(arbre `57327250d82ab525610e7766cd9adefc85c33bb4`). Le claim de la
tentative admise reprend le JSON de v1 après publication de v2.
Une autre tentative est refusée sans libérer la réservation.
Spec et Standards sont favorables et `/root/m4_pagination_verify_c2`
contre-vérifie le SHA, les bornes de la fixture et les résultats.

Sur Rust 1.94.1 dans Docker Linux, banc `3ddb8d3869d9` :

- `cargo +1.94.1 test --locked --offline --no-fail-fast -p unleash-store --test t_f005_task_activation --test t_f003_admission -- --test-threads=1` : 15 et 19 réussites, zéro échec et zéro ignoré.
- `cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f005_task_activation --test t_f003_admission -- -D warnings` : 0.
- `cargo +1.94.1 fmt --all -- --check` : 0.
- `RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-store --no-deps --lib` : 0.
- `uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py .` : 0 erreur, 0 avertissement, 27 schémas et 47 dossiers de feature contrôlés.

La branche `task/g0004-m3/worker-result-producer` est retirée
et son absence vérifiée. Le chemin enregistré du worktree est
toujours absent sur le montage SMB. ROOT réutilise le même
checkout pour le raccord léger, sans création de worktree.
Le retrait physique et Git reste à faire à la fin de la relève,
avec un montage compatible. ROOT possède les preuves et la clôture.

`/root/m2_spec_c2`, parent `/root`, Codex2 Sol 6.2 Max,
écrivain exclusif de `task/g0004-m3/worker-task-delivery` à
partir de `6d76f74`, dans `g0003-m2-green-line`. Le témoin
rouge doit précéder l’écriture du permis V2. La preuve attendue
remet les entrées JSON exactes après l’autorisation durable et
conserve V1 pour les invocations ordinaires. Le test utilise le
lecteur réel et des canaux en mémoire. ROOT vérifie dans Docker
et sérialise l’accès au banc avec F002. L’exécuteur du skill et
l’émission du résultat restent des phases ouvertes.

Les 6 journaux bruts admis du pack F005 précédent ont été retirés après résumé et accord du vérificateur (29574 octets).


#### Premier témoin applicatif MySQL sur TLS

`904b2fca4b65babdb6ea643aeda3cb792e9dbfc9` passe deux tests unitaires
pour la borne JSON du compteur et l’indisponibilité de la session
après annulation d’une lecture simulée. Les revues Spec
(`/root/m3_report_cas_spec`) et Standards (`/root/m2_standards_c2`)
acceptent les corrections statiques du délai et du compteur.
L’incertitude d’un commit réel reste à qualifier.

Le banc exclut un serveur lancé en dehors du contrôle propriétaire.
ROOT démarre et arrête le seul MySQL de fixture dans le même essai
Docker, avec un répertoire temporaire accessible à son UID 65534.
Sur `904b2fc` l’essai au Store passe la création, le rejeu après
reconnexion et les lectures. Il échoue ensuite au montage du
déclencheur de rollback. `/root/m3_ast_c2` passe les deux DDL de la
fixture par la commande SQL texte de SQLx, sans toucher les oracles.

Sur `5827afe061f0d2b96c5547b5b476ce1cad471638`, dans une base
synthétique neuve sur MySQL 8.4.13 avec vérification de l’identité TLS,
l’essai `cargo +1.94.1 test --locked --offline -p unleash-store --features mysql --test t_f002_mysql_create_project t_f002_mysql_create_project -- --ignored --exact`
donne 1 réussite et zéro échec avec le registre local de la campagne.
Il vérifie le reçu exact et un seul événement après reconnexion,
le conflit de digest, puis l’absence de projet, de reçu et d’événement
après rollback. Après retrait du déclencheur la commande s’engage
avec le successeur attendu. Le serveur est arrêté et son socket retiré.
Le test se reconnecte au serveur. La persistance après redémarrage du
serveur a sa preuve séparée par la sonde InnoDB.
Clippy a relevé une documentation sans accentuation de `MySQL`.
ROOT applique Rustfmt dans Docker et corrige le lint en `d28b8e6`.

Le conteneur historique de dépendances donne EIO aux deux chemins
testés. ROOT a rétabli `cargo-deny 0.22.1` dans le banc utilisable à
partir de l’archive officielle ARM64, SHA-256
`0bac0838a1653ce693e4602b8634d15ca179edd2198e438af9c35ab1c551d509`.
La première tentative `cargo +1.94.1 deny --locked --offline check licenses bans sources`
échoue à la préparation des métadonnées par manque d’espace.
Les copies privées décompressées consommées par cette tentative sont
retirées après arrêt. Le libre dans le tmpfs passe de 0 à 796 184 Kio.
Les archives vérifiées et le cache partagé sont conservés.
Les volumes Cargo ordinaires retournent errno 30 sur un fichier
de sonde exclusif et le candidat reste sur sa branche de tâche.
ROOT doit obtenir la porte complète du verrou avant intégration.
La configuration administrateur relève toujours de la parité ADR-20.

F005 avance sur une branche séparée pendant ces essais. Le témoin
de transport `917642a` est écrit avant l’implémentation. L’essai
`60acb32` compile sur le banc mais la fixture ordinaire V1 atteint
le garde de 1 Gio avant l’oracle. ROOT retient une réserve de
64 Mio sur les deux Stores jetables du nouveau témoin.
Le code de réserve du produit et les tests du Store restent identiques.


Sur `9cfa96061d001185ed221e4d319e5f0cfd4f1fee`, le filtre
`cargo +1.94.1 test --locked --offline -p unleash-daemon --lib worker_launch::tests::t_f005_001_delivers_pinned_task_after_activation -- --exact`
atteint l’oracle et rend `task permit refused: Err(Message)`,
terminal 101, dans Docker. Le témoin passe préalablement par V1
ordinaire et l’engagement durable. L’écrivain `/root/m2_spec_c2`
reprend sur ce SHA avec les mêmes chemins et la même preuve attendue.

Sur `d28b8e606edc7cb6d426fe633294cec6a127022b` avec le même verrou,
le test MySQL sur une nouvelle base et les deux unitaires passent
sans échec. `cargo +1.94.1 fmt --all -- --check` et Clippy strict
(la bibliothèque avec `--features mysql` et le témoin de
transaction) terminent à zéro. Rustdoc strict de la bibliothèque
avec `--features mysql --no-deps --lib` génère son index. Les quatre
commandes Cargo autres que Rustfmt conservent le registre local
et ses archives vérifiées. `/root/m2_standards_c2` contre-vérifie
le SHA, les trois cas et le périmètre. La porte de dépendances
ouverte interdit encore l’intégration de ce candidat.

L’appui `/root/m3_report_cas_spec` identifie le prochain résultat
F002. Un `enter_daemon_recovery` engage l’instance, l’époque et
`DaemonRecoveryStarted` dans le même flux que le projet. Il doit
conserver la lignée et le reçu existants, incrémenter l’époque
daemon à la nouvelle instance et garder état et curseur après
rollback. Ce résultat requiert un événement système qui ne porte
pas de projet ni de reçu de commande. Le schéma actuel du port
expérimental et son lecteur ne le représentent pas. Le démarrage
distant dépend aussi du contrat d’amorçage qui résout la référence
de secret auprès du magasin local avant l’ouverture du Store.
Aucun changement de démarrage ni de sélection administrateur
n’est engagé par cette lecture.


#### Contrôle de dépendances et relève F002

ROOT retire la fixture MySQL arrêtée après lecture et
contre-vérification du reçu `d28b8e6`. 433 fichiers ou
liens éphémères et 259 506 176 octets alloués sont libérés.
Le socket et le fichier PID sont absents avant le retrait.
Le noyau du banc conserve les archives vérifiées nécessaires
à la reproduction. L’essai d’accès aux sources déjà
décompressées s’arrête avec un code 135 et ne crée aucun lien.
ROOT vérifie l’absence de processus résiduel avant la reprise.

Le même SHA et le même verrou passent `cargo +1.94.1 metadata --locked --offline --format-version=1 --all-features`
sur 689 paquets après libération d’espace et sérialisation
de la résolution. Avec ce fichier exact,
`cargo +1.94.1 deny --locked --offline --metadata-path <metadata> check licenses bans sources`
rend `bans ok, licenses ok, sources ok` et terminal 0.
Le contrôle des avis et retraits de version est encore ouvert.

En parallèle de l’implémentation F005,
`/root/m3_ast_c2`, parent `/root`, Codex2 Sol 6.2 Max,
reprend `g0003-m2-green-line-f012` à `d28b8e6` sur
`task/g0004-m3/mysql-recovery-entry`. Il écrit d’abord
le seul témoin Store `t_f002_mysql_daemon_recovery_entry`.
Sa cible est une transition durable en `recovering` et un événement
système dans le journal de la même lignée après création du projet.
ROOT conserve l’ancienne branche de transaction sur le SHA contrôlé
jusqu’à sa validation et possède les builds, l’intégration et la clôture.


Le contrôle complet tourne dans Docker avec `cargo-deny 0.22.1`,
le graphe Cargo de 689 paquets et la base RustSec officielle
`c5279d0b0c9e8b70df666eb6d1edbabcfd1176bd` du 27 novembre.
`cargo +1.94.1 deny --locked --offline --metadata-path <metadata> check`
rend 1, `advisories FAILED, bans ok, licenses ok, sources ok`.
Les trois versions signalées sont présentes à l’identique dans
`goal/g0004-m3@6d76f74` et le candidat `d28b8e6`.
Le premier correctif compatible vise `url 2.5.9`, qui requiert
`form_urlencoded 1.2.3`, et `cookie 0.18.3`. La seconde
branche de `cookie` reste liée par `webdriver 0.54.0` à `^0.16`.
ROOT garde F002 non intégré jusqu’à résolution de la porte entière.
Les sources privées reproductibles des 672 archives ont ensuite
été retirées au dernier usage pour rendre 923 127 808 octets au banc.
[Avis URL](https://rustsec.org/advisories/RUSTSEC-2026-0592.html) · [Avis cookie](https://rustsec.org/advisories/RUSTSEC-2026-0594.html)

Sur `742e78fcfd648af2dd9a956291b368545ed1dfd1`, le filtre
`cargo +1.94.1 test --locked --offline -p unleash-store --features mysql --test t_f002_mysql_create_project --no-run`
avec le registre local trouve E0599 sur les ports `daemon_state`
et `enter_daemon_recovery`, avec les erreurs d’inférence associées.
Le terminal vaut 101, avant toute connexion. Le propriétaire
MySQL reprend l’implémentation sur le même lot. ROOT vérifie ensuite
nominal et rollback sur deux bases de fixture séparées.


#### Remise de la tâche épinglée intégrée

ROOT intègre `1a3c19ce4728e49114e52e18e9599752322322ea`
sur `goal/g0004-m3`, arbre contrôlé
`322e31a7fe28c665a31a9c7e1416afbee815a0d3`.
Le témoin passe de `Err(Message)` à un ACK V2 lié au bon
worker, à la tentative admise et au digest des entrées v1.
Le contrôleur envoie le permis après l’engagement durable.
Les mêmes oracles vérifient l’absence de permis, le refus
d’une autre tentative, d’un champ inconnu ou d’un digest
différent, la réservation tenue et l’absence de résultat métier.
Les revues Spec et Standards du code `2d61a07` sont favorables.
Le dernier delta applique Rustfmt et documente le canal privé.

- `cargo +1.94.1 test --locked --offline -p unleash-daemon --lib worker_launch::tests::t_f005_001_delivers_pinned_task_after_activation -- --exact` donne un succès.
- `cargo +1.94.1 test --locked --offline -p unleash-agent-worker --test t_f003_worker_bootstrap` donne cinq succès sur le binaire produit avec entrée de fixture.
- `cargo +1.94.1 clippy --locked --offline -p unleash-daemon -p unleash-agent-worker --lib --test t_f003_worker_bootstrap -- -D warnings` donne zéro.
- `cargo +1.94.1 fmt --all -- --check` donne zéro.
- `RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --offline -p unleash-daemon -p unleash-agent-worker --lib --no-deps` produit les deux index.
- `uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py .` donne zéro erreur et zéro avertissement.

Les six tests s’exécutent dans Docker Linux. Le V2 utilise
l’encodeur et le lecteur de production sur un canal mémoire.
L’ordre de l’envoi après engagement a sa revue statique.
La qualification V2 sur tube natif, l’exécuteur et son résultat
métier restent ouverts. Les chemins publics et la distribution
du jalon ne font pas partie de cette acceptation.

La branche intégrée `task/g0004-m3/worker-task-delivery` est retirée.
Le chemin SMB enregistré reste absent. ROOT réutilise le même checkout
sur `task/g0004-m3/dependency-patch-releases` pour les versions corrigées.
Le retrait du checkout reste ouvert et ne requiert aucun nouveau worktree.
Les 6 fichiers bruts F005 acceptés (101,476 octets) sont retirés après résumé.


#### Deux relèves indépendantes après l’intégration F005

La résolution Docker des correctifs `url 2.5.9`,
`form_urlencoded 1.2.3` et `cookie 0.18.3` aboutit.
Le registre local accepte les trois archives officielles vérifiées.
La comparaison des deux verrous montre une modification imprévue
du choix de `syn` pour `cssparser-macros`, compatible avec sa plage
mais étrangère à ces mises à jour. ROOT garde le verrou de travail
`93f7c150b758ca38c0627d0b6a18a89fe505dff04a61376e08ce5665f10f819a`
dans `.claude/evidence/g0004-m3/cargo-dependencies-20261128/`.
La branche de résolution n’a pas de commit propre. Elle est fermée
après restauration du seul fichier de travail et contrôles Git.
`cookie 0.16.2` reste tiré par `webdriver 0.54.0`. Le graphe
de 689 paquets le résout sans feature activée. Ce constat n’emporte
aucun changement à la politique des avis.

Le checkout `g0003-m2-green-line` passe sur
`task/g0004-m3/worker-entry-skill-pin` à partir de `1a3c19c`.
`/root/m2_spec_c2`, parent `/root`, Codex2 Sol 6.2 Max,
écrit exclusivement le témoin Store de résolution du `entry_skill`
depuis le rôle et le plan engagés. Le témoin vise l’identité,
la version, le digest et les octets exacts après publication
d’une v2, avec refus d’un pin absent et réservation préservée.
Il utilise la fixture SQLite/CAS existante, sans exécution de skill.
ROOT vérifie le rouge dans Docker et tient le pack
`.claude/evidence/g0004-m3/f005-entry-skill-pin-20261128/`.
L’exécuteur qui produit le JSON du contrat reste à raccorder.

F002 reçoit `e840c6404b2d71b07fe1dd9a0027dfb22f7a08fa`
sur `task/g0004-m3/mysql-recovery-entry`. La compilation
`cargo +1.94.1 test --locked --offline -p unleash-store --features mysql --test t_f002_mysql_create_project --no-run`
avec le registre local rend zéro dans Docker. Spec et Standards
reprennent en lecture seule. ROOT prépare le nominal, le
rollback et la régression du projet sur des bases TLS neuves.


#### Entrée de reprise MySQL qualifiée en fixture

La revue Spec de `e840c640` confirme l’atomicité de l’état,
du journal et du curseur ainsi que le refus du schéma expérimental V1.
Standards relève que `StorageUnavailable` annoncerait une
possibilité de retry après un engagement de reprise incertain.
`635fe805` ajoute une erreur typée qui conserve l’instance lors d’un
`COMMIT` incertain et la restitue si la session est réutilisée.
La projection `OutcomeUnknown/Never` et la garde passent leurs
témoins en mémoire. Standards accepte le correctif.
Un incident de transport réellement subi au moment du commit
garde sa qualification propre.

ROOT réinstalle la fixture MySQL 8.4.13 dans le même banc Docker.
Le serveur ne publie aucun port et vérifie l’identité TLS du
certificat de `127.0.0.1`. Les archives Oracle déjà contrôlées
fournissent les bibliothèques utilisées, y compris libncurses et
libtinfo pour le client de test. Leur absence initiale empêchait
la sonde de disponibilité alors que le serveur s’était ouvert.
Le test passe après ajout des fichiers exacts.

Le candidat formaté `92d4d39c1f7b20f4063d2b1b7e85af5eb4d2984a`,
arbre `55a66ce201d7b222a5cf68a353c70e18ac8f75bf`, termine à zéro.
Avec Rust 1.94.1 dans Docker et le registre local vérifié :

- `cargo +1.94.1 test --locked --offline -p unleash-store --features mysql --test t_f002_mysql_create_project <cas> -- --ignored --exact` (trois bases neuves) donne une réussite pour `t_f002_mysql_daemon_recovery_entry`, une pour `t_f002_mysql_daemon_recovery_entry_rolls_back_failed_append` et une pour `t_f002_mysql_create_project`.
- Les filtres `--lib mysql::` et `--lib error::tests::recovery_entry_commit_uncertainty_disables_retry -- --exact` donnent trois puis une réussites. Zéro échec et zéro ignoré sur les sept cas exécutés.
- `cargo +1.94.1 clippy --locked --offline -p unleash-store --features mysql --lib --test t_f002_mysql_create_project -- -D warnings`, `cargo +1.94.1 fmt --all -- --check` et Rustdoc strict de `unleash-store --features mysql --lib --no-deps` donnent zéro.

L’instance, l’époque et le curseur sont relus après reconnexion.
Le déclencheur de fixture démontre le rollback d’état et du journal.
Le reçu du projet reste relisible et l’essai de transaction initial
passe sur le schéma V2. Après arrêt confirmé, ROOT retire 440
fichiers ou liens de cette fixture, soit 251 662 336 octets alloués.
Le candidat et ses preuves utiles restent à leur emplacement,
avec le contrôle des avis du verrou ouvert. Le démarrage distant
du daemon, la configuration opérateur et les étapes suivantes
de reprise ne sont pas exposés par ce port.

L’archive assemblée et le transfert de formatage, reproductibles, ont été retirés après usage (43773300 octets).


Le témoin du skill `f5ed38926836ab97dfa13bc34d95368ff00ddde2`
rend E0599 sur `WorkerWorkflowTask::entry_skill` et terminal 101 dans Docker.
Commande `cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_task_activation t_f005_001_resolves_the_committed_entry_skill_for_the_worker -- --exact`.
Le montage publie une v2 puis retire une référence propriétaire v1
tout en gardant les octets v1. L’agent `/root/m2_spec_c2` reprend
l’écriture du chemin de claim depuis ce SHA. ROOT garde la qualification,
l’intégration et le retrait du checkout après dernier usage.

En parallèle, `/root/m3_report_cas_standards`, appui lecture seule,
cherche la résolution Cargo qui garde le choix précédent de `syn`
et les règles de qualification du paquet `cookie 0.16.2`. La politique
des dépendances reste celle du dépôt. Le candidat MySQL intégrable
dépend encore de cette porte. Les deux chantiers conservent des
checkouts physiques distincts et partagent une seule compilation
à la fois dans Docker.

#### Composition MySQL et reprise du claim du worker

ROOT reprend la décision et les trois commits qualifiés de M2 :
`de48c551` (`url` 2.5.9 et `form_urlencoded` 1.2.3), `92edfb9`
(`cookie` 0.18.3) et `a176e7a` (exception existante réservée à
`webdriver@0.54.0` jusqu’au 28 février 2027 et retrait de deux autorisations
sans objet). `/root/m3_report_cas_standards` contrôle leur portée et les
sept deltas du verrou en lecture seule. ROOT applique ces deltas sans
changer la sélection de `syn` et engage `e635107863b37a87c1aa1a0fbd604cca46f13ebc`.

Dans Docker, `cargo +1.94.1 metadata --locked --offline --format-version=1 --all-features`
confirme 689 paquets, les trois versions attendues et l’arête précédente
de `cssparser-macros`. Le seul parent de `cookie 0.16.2` est
`webdriver 0.54.0` et aucune fonctionnalité n’est activée pour ce paquet.
Avec cargo-deny 0.22.1 et RustSec `c5279d0b0c9e8b70df666eb6d1edbabcfd1176bd`,
`cargo +1.94.1 deny --locked --offline --metadata-path <metadata> check`
rend zéro pour avis, interdictions, licences et sources.
ROOT compose le candidat avec `goal/g0004-m3@1a3c19c` sur
`c82949263f8f69e4b799108eb31420d16f0e5568`, arbre
`a55ed750cfbf0d354e3f1c16f02b1906fd816320`. La requalification des
tranches SQLite et MySQL sur cet arbre reste ouverte à ce relevé.

En parallèle, `/root/m2_spec_c2` livre `c4781631` pour la lecture du skill
épinglé. Spec (`/root/m3_report_cas_spec`) valide la référence propriétaire,
le maintien de la réservation et la lecture après publication de v2.
Standards (`/root/m4_pagination_verify_c2`) demande de borner les deux
lectures CAS nouvelles et de préserver le cycle de vie des affectations
préparées. ROOT reprend le même écrivain sur les mêmes fichiers. Les trois
témoins écrits d’abord vérifient les bornes plan et rôle et la garde N au
point de création. Le montage de `19939e9` échoue d’abord en préparation.
Le correctif de fixture est isolé sur `963246f5` avant toute modification produit.

La première suite F003 sur `c4781631` compile et s’arrête sur
`StorageLowSpace` (17 cas, 2 verts), sous le seuil de 1 Gio. ROOT retire
neuf anciens binaires de test reconstructibles (398 049 280 octets) et
la documentation Cargo générée (`cargo +1.94.1 clean --doc --offline`).
Les archives vérifiées restent disponibles; les 674 répertoires extraits
pour le contrôle complet du graphe sont retirés après ce contrôle.
Le banc revient à 1 245 632 Kio libres avant le montage MySQL suivant.

#### Adaptateur MySQL intégré à M3

Validation de `c82949263f8f69e4b799108eb31420d16f0e5568`, arbre
`a55ed750cfbf0d354e3f1c16f02b1906fd816320`. La contre-revue
`/root/m2_standards_c2` vérifie l’identité du verrou, des manifestes Cargo
et de la politique avec `e635107`, ainsi que la coexistence des réexports.
ROOT intègre cet arbre par avance rapide à `goal/g0004-m3`.

- Dans Docker MySQL 8.4.13 TLS, les trois cas de `t_f002_mysql_create_project` sont exécutés séparément avec `--ignored --exact`. Trois réussites sur des bases neuves pour la reprise, le rollback de l’événement et le reçu du projet. Le serveur ne publie aucun port. Après arrêt, 426 fichiers ou liens (249 671 680 octets alloués) sont retirés.
- `cargo +1.94.1 test --locked --offline -p unleash-store --features mysql --lib mysql::` et le filtre unitaire exact `error::tests::recovery_entry_commit_uncertainty_disables_retry` rendent trois puis une réussites. Le registre local est fourni par `CARGO_HOME` et sa configuration verrouillée.
- `cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_005_migrations --test t_f005_task_activation` sans feature MySQL donne sept cas de migration et quinze cas d’activation. Au total 29 réussites, zéro échec et zéro ignoré sur les cas exécutés des deux profils. Les cas unitaires non sélectionnés restent filtrés.
- Rustfmt sur le workspace, Clippy strict sur `unleash-store --features mysql --lib --test t_f002_mysql_create_project` et Rustdoc strict sur cette bibliothèque donnent zéro. Même verrou et politique que le contrôle complet cargo-deny déjà exécuté. Le dossier exact passe `uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py .` avec 27 schémas et 47 documents validés, zéro erreur et zéro avertissement.

L’adaptateur est intégré au Store derrière sa feature, avec état et journal
d’entrée en reprise. Le daemon sélectionne SQLite par défaut. Le démarrage
MySQL et l’activation par configuration restent indisponibles jusqu’à la
qualification de la fin de reprise, du fencing des écrivains et de la parité
selon ADR-20, toujours proposé. Aucune connexion à un serveur utilisateur.

Les trois témoins F005 ont atteint le claim sur `963246f5` et échoué avec
les causes attendues (deux bornes et garde N indue). Le correctif
`3eb2704d` reçoit GO sur les deux constats Standards. La composition
avec F002 `193d3944` passe 19 tests F005 et 19 tests F003 dans Docker.
Clippy signale l’indexation directe dans une fixture. ROOT reprend
cette seule affectation de version et relance les contrôles sur le SHA final.

Cinq anciens artefacts de compilation F006 identifiés par leurs fichiers
`.d` et l’absence de leurs snapshots (341 676 032 octets) sont retirés pour
garder la place requise par les oracles SQLite. Les compilations Rust se
succèdent dans le même banc Docker. Aucun build Rust hôte.

#### Lecture du skill épinglé intégrée à M3

ROOT intègre `f1f573cb599e7de35b5a7fdd8d8961d745ff5d68`
à `goal/g0004-m3` par avance rapide depuis `c829492`, arbre exact
`4a8550c6dba53d282dcf75ba219e79c59af48f0a`. Les relectures du manifeste
et du rôle du claim utilisent le lecteur CAS borné avant le décodage (8 Mio).
L’identité, la portée et la version du skill, le digest, la référence propriétaire
et les octets sont vérifiés. La garde de niveau N reste au point d’assignation.
Le claim préserve les affectations préparées et les tâches historiques sans plan.
Un plan ou un rôle démesuré et une référence v1 absente rendent
`EvidenceUnavailable` avec une réservation conservée.

Dans Docker sur le SHA intégré :

- `cargo +1.94.1 test --locked --offline -p unleash-store --test t_f005_task_activation --test t_f003_admission` donne 19 puis 19 réussites, zéro échec, zéro ignoré. Le témoin relit v1 après publication de v2. Les trois régressions sur les bornes et la compatibilité ont donné 0/3 sur leur parent intentionnellement rouge `963246f5`.
- `cargo +1.94.1 fmt --all -- --check`, `cargo +1.94.1 clippy --locked --offline -p unleash-store --lib --test t_f005_task_activation --test t_f003_admission -- -D warnings` et Rustdoc strict `-p unleash-store --lib --no-deps` donnent zéro.
- Les preuves documentaires et de dépendances de `c829492` restent applicables. `git diff --quiet c829492..f1f573c -- Cargo.lock deny.toml .claude CHECKSUMS.sha256` rend zéro. Le seul correctif depuis `193d3944` est la façon de renseigner la version dans la fixture.

La première relance sur `f1f573c` a rencontré le seuil d’espace SQLite.
Deux autres artefacts F006 vérifiés, 136 646 656 octets, sont retirés.
La reprise démarre avec 1 191 016 Kio libres et se termine à zéro.
Les mandats Spec et Standards couvraient la résolution Store. Le transport
du bundle skill et son exécution restent à raccorder après ce port.

#### Relèves MySQL et transport du skill

Après vérification de la filiation et du checkout propre, ROOT retire
`task/g0004-m3/mysql-project-transaction` et
`task/g0004-m3/mysql-recovery-entry`. Le worktree physique réutilisé
`g0003-m2-green-line-f012` garde son entrée Git sur l’ancien montage SMB.
ROOT ouvre sa prochaine branche distincte sans créer de checkout.
Les reçus utiles sont résumés dans ce journal. ROOT retire 34 fichiers
bruts validés (5 483 720 octets). Les couches OCI vérifiées sont conservées
par ROOT pendant les essais MySQL suivants, avec retrait dès que le banc
établi n’en dépend plus.

| Lot | Responsable et périmètre | Résultat attendu |
| --- | --- | --- |
| F002 · Écrivain MySQL unique | `/root/m3_ast_c2`, parent `/root`, Codex2 Sol 6.2 Max, conversation existante. Branche `task/g0004-m3/mysql-writer-exclusivity` à `c829492` dans `g0003-m2-green-line-f012`. Écriture limitée à `t_f002_mysql_create_project.rs`. ROOT qualifie et intègre. | Deux connexions ouvrent le même schéma TLS de fixture. La seconde est refusée tant que la première peut engager son reçu. Après fermeture ordonnée, le nouveau propriétaire relit le même reçu et un seul événement. Témoin `t_f002_mysql_store_rejects_parallel_writer`, mesure Docker résumée dans [l’acceptation du témoin](#exclusivité-du-writer-mysql-vérifiée-et-intégrée). |
| F005 · Remise du pin et des octets au worker | `/root/m3_report_cas_spec`, parent `/root`, Codex2 Sol 6.2 Max, conversation existante. Lecture seule de `f1f573c` dans `g0003-m2-green-line`. Aucun nouveau checkout. | Cadrer le permis privé minimal compatible avec V1 et V2. Le futur témoin confirme la même tentative et le digest des octets du skill bornés, sans lancer son exécution. Remise statique au journal. |

#### État des relèves et du banc

Le branchement F005 intégré est suivi du retrait vérifié de
`task/g0004-m3/worker-entry-skill-pin`. ROOT retire huit journaux acceptés
(38 695 octets) et quatre snapshots Docker reproductibles de ces deux lots
(63 971 328 octets alloués). Le worktree `g0003-m2-green-line` reste
physiquement présent avec son ancien enregistrement SMB. ROOT le réutilise
sur `task/g0004-m3/worker-entry-skill-delivery@f1f573c`.

- `/root/m3_ast_c2` remet le témoin d’exclusivité MySQL seul sur
  `2d2d0a6752421457bd2e799148646afa8125b658`, checkout propre et écriture libérée.
  ROOT compose avec le jalon actuel sur
  `466eecb2be84da233d601ce39519830687fdbbce`. Le seul diff de la composition
  est `t_f002_mysql_create_project.rs`. L’essai exact
  `cargo +1.94.1 test --locked --offline -p unleash-store --features mysql --test t_f002_mysql_create_project t_f002_mysql_store_rejects_parallel_writer -- --ignored --exact`
  reste non exécuté. Le nouveau montage de fixture s’arrête avant
  transfert, sur l’absence du socket de Docker Desktop local. Les deux
  intégrations déjà validées restent acquises.
- `/root/m3_report_cas_spec` rend le cadrage V3 en lecture seule. Réutiliser
  le cadre de 8 Mio, garder les permis V1/V2, transporter le bloc skill
  épinglé et ses octets UTF-8 d’origine, vérifier longueur et digest avant
  la confirmation de la même tentative. Remise et exécution conservent
  leurs preuves propres. `/root/m2_spec_c2` s’arrête à la relève entre la
  règle Codex1 du dernier AGENTS.md fourni et le mandat Unleash Codex2 du
  27 novembre. Aucun fichier n’a changé sur la branche V3 et aucun
  transfert à un autre compte n’a été lancé.

Le dépôt est accessible à `/Volumes/personal_folder-1/Unleash`.
Le chemin précédent `/Volumes/personal_folder/Unleash` est absent,
ce qui explique l’échec de `ls` lancé depuis cet ancien répertoire.
Les worktrees encore inscrits sur ce chemin restent à réconcilier.


#### Exclusivité du writer MySQL vérifiée et intégrée

ROOT qualifie le candidat `f563e8705952cc741f0b04090f4c8ff61c70b36a` dans le
banc Linux Docker `3ddb8d3869d9`, Rust 1.94.1 et MySQL 8.4.13
TLS sur boucle locale. Le registre vérifié par `Cargo.lock`
est fourni par `/cargo-home/unleash-f002-mysql-locked` et
le cache de compilation partagé reste en `/cargo-target`.
ROOT conserve le registre pour le prochain essai MySQL et
le retire après son dernier consommateur.

Le contrôle exact `cargo +1.94.1 test --locked --offline
--config /cargo-home/unleash-f002-mysql-locked/source-config.toml
-p unleash-store --features mysql --test t_f002_mysql_create_project
t_f002_mysql_store_rejects_parallel_writer -- --ignored --exact`
donne **1 réussi, 0 échec, 0 ignoré, 3 filtrés** en 1,15 s.
Il vérifie la génération inchangée, le reçu accepté et un unique
événement `ProjectCreated` de séquence 1. Le deuxième writer est
refusé pendant que le premier est actif. Après arrêt ordonné, le
successeur relit le même reçu et la même page d’événements.
Le port TLS de la fixture est disponible pendant le cas puis
la base s’arrête proprement.

Le premier passage sur `466eecb` donne un test réussi et
deux écarts Rustfmt. `/root/m2_smb_reconcile_astra` (Astra 6.2 Max,
parent ROOT) vérifie le diff, les assertions et ce premier résultat.
ROOT corrige les deux écarts de présentation et rejoue le contrôle
sur le nouveau SHA. `cargo +1.94.1 fmt --all -- --check` et
`cargo +1.94.1 clippy --locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml
-p unleash-store --features mysql --test t_f002_mysql_create_project
-- -D warnings` passent. Le banc se termine avec le code 0.

ROOT intègre sur `goal/g0004-m3@abcc3788999995a934819feccfadceb20c0a47dd`.
L’arbre Git `b324b579b227bc439488babc3445fb864b16c63e` est celui du candidat
testé. Le seul changement depuis `f1f573c` est
`crates/unleash-store/tests/t_f002_mysql_create_project.rs`.
La configuration du daemon, la reprise après interruption brutale et
l’accès à une base administrateur distante restent à qualifier.


#### Banc et worktree du témoin MySQL

La fixture TLS arrêtée et l’arbre source Docker identifié par
`f563e8705952cc741f0b04090f4c8ff61c70b36a` sont retirés après les tests. Le banc vérifie
l’absence des deux chemins. Ils occupaient 265 097 216 octets
alloués. Le cache partagé de compilation, le registre verrouillé
et les couches de fixture pour la prochaine étape MySQL
restent détenus par ROOT.

Le journal final contrôlé, SHA-256 `db4d99dda758726ac496830fa3ae12922956b0aee0a140336c4d38ba6c85cdbf`,
est résumé ci-dessus. Deux journaux bruts devenus inutiles,
29288 octets, sont retirés après acceptation.

Le checkout `g0003-m2-green-line-f012` est propre,
y compris fichiers non suivis et ignorés. Sa branche source
`task/g0004-m3/mysql-writer-exclusivity` est incluse dans
`goal/g0004-m3`. Le banc Docker ne monte pas ce checkout
et l’écrivain du témoin a terminé. Le contrôle local des
consommateurs est incomplet. `lsof` ne répond pas sur le poste
et l’inspection de répertoires de travail renvoie des processus
dont le chemin SMB est indéterminé. ROOT garde le checkout et
sa branche jusqu’à la fin ou à l’attribution de ces consommateurs,
puis vérifie les retraits physique et Git.


### 28 novembre — Témoin MySQL de fin de reprise

ROOT réutilise le checkout `g0008-m7-source-license-spdx` propre,
sans recréer de worktree. La ref source M7 reste sur `d184e1b`.
La branche `task/g0004-m3/mysql-recovery-ready` part de
`abcc3788999995a934819feccfadceb20c0a47dd`. ROOT confie
l’écriture de `crates/unleash-store/tests/t_f002_mysql_create_project.rs`
à `/root/m3_ast_c2` (Codex2 Sol 6.2 Max, parent `/root`, conversation
existante) pour le premier rouge. L’implémentation reste en attente.

L’oracle public T-F002-001 vérifie la fin de reprise dans le Store
MySQL. Entrer en `Recovering`, engager `Ready` à la révision
suivante avec la même époque et lignée, et relire après réouverture
`DaemonReady` causé et corrélé à `DaemonRecoveryStarted`.
La transition et son événement s’engagent ensemble. Le port SQLite
existant donne l’oracle de forme. Le daemon conserve le refus du
profil MySQL jusqu’à qualification de sa parité et du démarrage.

ROOT possède le banc `3ddb8d3869d9` Linux ARM64, en réseau
`none`, la fixture MySQL 8.4.13 TLS locale et l’intégration.
La preuve attendue va dans
`.claude/evidence/g0004-m3/f002-mysql-ready-20261128/`.
Le test est écrit sans l’implémentation, puis le build exact
`cargo +1.94.1 test --locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml
-p unleash-store --features mysql --test t_f002_mysql_create_project
--no-run` doit établir le rouge du port manquant. ROOT rend le
checkout à la branche M7 et retire la branche F002 après intégration
acceptée et libération des consommateurs.


#### Rouge du port et périmètre du schéma

Le test seul `4413dfaa6ee4728b8c0da1a584a68b35961ad626` est compilé dans
Docker avec la commande `--no-run` définie ci-dessus.
Terminal 101, E0599 sur `finish_daemon_recovery` manquante puis
E0282 consécutif. Aucun test runtime n’est exécuté à ce stade.
Le premier appel au banc a échoué avant Cargo sur l’absence du
dossier de journal. ROOT crée le dossier et reprend sur le même
transfert et SHA.

`/root/m3_ast_c2` reprend l’implémentation dans le même checkout
et garde l’écriture exclusive. Le schéma V2 n’autorise pas
`DaemonReady` et la projection ne peut pas le relire.
ROOT étend le mandat au delta du schéma MySQL expérimental et
de sa projection. Les DDL V3 sont réservés aux nouveaux
schémas de fixture. Les versions antérieures doivent être
refusées avant de modifier l’époque ou les données. Leur
migration conserve une qualification propre avant l’exposition
du moteur au démarrage du daemon.


#### Revue du lien de causalité MySQL

Sur `6c81650`, les cinq cas MySQL passent dans cinq schémas TLS
V3 neufs. Le témoin de fin de reprise relit `Ready` et ses deux
événements à l’identique après réouverture. Rustfmt signale des
écarts. ROOT applique le formatage Docker dans `9661360` et
exécute avec succès Rustfmt, Clippy strict sur Store et le test,
Rustdoc strict et l’essai unitaire du verdict incertain (un cas).
La configuration du daemon reste désactivée pour ce profil.

Astra confirme l’écriture atomique et trouve une vérification
incomplète du parent à la lecture. La revue Standards demande
la documentation sur l’annulation et un cas de refus d’un départ
périmé. Le témoin seul `796c42dd35d7f7a0bfca663b1a36148633bc2da6`
donne un succès pour l’ancien départ refusé en écriture, avec
état et journal intacts, et un échec pour la relecture de l’état
synthétique incohérent. Deux filtres exacts et deux bases V3 neuves.
Zéro ignoré. Terminal 101, fixture arrêtée. ROOT conserve ce
rouge jusqu’au correctif. Le même écrivain reçoit la projection
et la documentation, sans modifier les témoins ni le schéma.


#### Fin de reprise MySQL qualifiée et intégrée

Le 28 novembre, `8f68aaa` corrige la projection qui avait accepté
un `Started` périmé sur le même flux. La projection joint le parent
réel dans la même lecture, même hors page. Elle compare sa causalité,
le type, l’ordre, l’autorité, l’instance, l’époque et la révision.
`/root/m2_smb_reconcile_astra` (Astra 6.2 Max, Spec) et
`/root/m2_standards_c2` (Standards) rendent deux avis favorables
sur ce correctif. L’écrivain `/root/m3_ast_c2` libère le checkout.
ROOT applique le formatage Docker sur deux fichiers et vérifie le
candidat `30bff7b1d2c6b8352c04768f41a02c6cf2d95e9f`.

Dans le banc `3ddb8d3869d9` Linux ARM64, réseau `none`, Rust 1.94.1,
le serveur MySQL 8.4.13 TLS local utilise sept schémas V3 neufs.
`cargo +1.94.1 test --locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store
--features mysql --test t_f002_mysql_create_project <nom> -- --exact`
passe pour `t_f002_mysql_create_project`,
`t_f002_mysql_store_rejects_parallel_writer` et les cinq cas
de reprise `t_f002_mysql_daemon_recovery_entry`,
`t_f002_mysql_daemon_recovery_entry_rolls_back_failed_append`,
`t_f002_mysql_daemon_recovery_completion`,
`t_f002_mysql_daemon_recovery_completion_rejects_stale_start`,
`t_f002_mysql_read_events_rejects_daemon_ready_with_stale_start`.
Sept réussites, zéro échec ou ignoré. Le rouge de `796c42d`
devient vert et la fixture s’arrête. Le test du Store `--lib`,
avec les mêmes options de dépendances, passe ses seize cas.
`cargo +1.94.1 fmt --all -- --check`, Clippy `--lib --test
t_f002_mysql_create_project -- -D warnings` et Rustdoc `--lib
--no-deps` avec `RUSTDOCFLAGS=-D warnings` passent. Terminal 0.
Empreinte SHA-256 du relevé examiné par ROOT
`2e5ecad4d2c0b4293ee23057ede9f75cdd05cae4e9869ddc96847fa4bc0500b0`.

ROOT vérifie `git diff --check`, le périmètre de sept fichiers Store
et l’ascendance. Le merge `54cc924cff0f5547caaa0d286d5693423fd338e3`
dans `goal/g0004-m3` a pour parents `abcc378` et `30bff7b` et pour arbre
exact `144968a963a2e9bb5db64b4aab6666be1f243d9b`, celui du candidat.
Les versions antérieures du schéma restent refusées à l’ouverture.
Le verdict d’engagement incertain est couvert par un cas unitaire.
La perte réelle de l’accusé `COMMIT`, la migration, le raccord du
daemon, la parité et l’essai sur un MySQL distant restent ouverts.


#### Ressources du témoin et prochain raccord

ROOT rend le checkout réutilisé à `task/g0008-m7/source-license-spdx`
sur `d184e1b2eb0d9c8c538d9409f0b31106c2492605`. Le chemin et le registre Git
confirment le rattachement. Le checkout est propre. La branche intégrée
`task/g0004-m3/mysql-recovery-ready` est supprimée avec `git branch -d`.
ROOT vérifie l’absence de sa ref.

Après examen des preuves, ROOT retire les six logs bruts (34 816 octets
alloués). Il retire du banc la fixture MySQL arrêtée et le snapshot
identifié par `30bff7b`, soit 268 804 096 octets alloués libérés dans
Docker. Le cache Cargo partagé reste en service.

`/root/m3_ast_c2` reprend en lecture seule sur `54cc924` dans le checkout
`g0006-m5-tui-overview`. Il identifie l’appel SQLite direct de démarrage
à remplacer par une opération typée et un test existant pour l’observer.
Le périmètre est `UnleashDaemon::start` jusqu’à `Ready` et l’ADR-20 proposé.
La remise doit donner l’ordre des appels, la dépendance et la commande
de test locale, sans exécution à ce stade. ROOT garde la sélection MySQL
publique derrière les critères de parité et assure le raccord suivant.


#### Témoin d’initialisation du daemon

Sol 6.2 Max identifie trois écritures distinctes de `register_principal`
avant l’entrée en reprise. ROOT ouvre `task/g0004-m3/startup-principals`
depuis `54cc924` dans le checkout M7 réutilisé. Le checkout
`g0004-m3-ipc-raccords` conserve ses modifications documentaires uniques.
La ref M7 demeure sur `d184e1b`. `/root/m3_ast_c2` garde l’écriture
exclusive du témoin dans `t_f001_006_startup_barrier.rs`. L’outil natif
expose son chemin d’agent. ROOT possède le banc et l’intégration.

Une collision synthétique sur le troisième principal doit arrêter
`UnleashDaemon::start()` avec `InvariantViolation` avant socket et
avant `DaemonRecoveryStarted`. À la réouverture, seuls les principaux
déjà présents doivent subsister. Le rouge attendu mesure deux ajouts
partiels sur le writer actuel. Le test T-F002-001 est seul au premier
commit. ROOT exécute `cargo +1.94.1 test --locked --offline
-p unleash-daemon --test t_f001_006_startup_barrier
t_f002_001_startup_principals_are_atomic -- --exact` dans Docker.
Preuve prévue dans `.claude/evidence/g0004-m3/f002-startup-principals-20261128/`.
Essai non exécuté à l’affectation. Le retour du checkout à M7 et le
retrait de la branche suivent l’acceptation et l’intégration.

Le candidat test seul `56f496dbe1a4b30afbcd724e1f5fcf92e4c162d2`
garde le diff dans `t_f001_006_startup_barrier.rs`. Il relit aussi
l’état de l’autorité et le journal sur la même lignée. Le checkout
est propre, `git diff --check` rend 0 et l’écrivain libère le checkout.
ROOT prépare le renderer exact requis par les dépendances de test du
daemon. Le test s’exécute ensuite dans le même banc Docker sans réseau.

Le build renderer du candidat passe avec Node 22.23.5, pnpm 10.34.9
et le store pnpm local, sans téléchargement. Le premier appel Rust
sort à 101 avant les tests, car l’index par défaut ne contient pas
`sqlx`. La configuration de source verrouillée rend les archives
disponibles. Avec le `CARGO_HOME` par défaut du banc, leur extraction
échoue sur le registre monté en lecture seule. ROOT reprend avec le
couple déjà qualifié pour F002 dans Docker, `--config
/cargo-home/unleash-f002-mysql-locked/source-config.toml` et `CARGO_HOME`
égal à `/cargo-home/unleash-f002-mysql-locked/cargo-home`.

Le même filtre compile et exécute l’oracle sur `56f496d`. La collision
arrête le démarrage avant le socket et le journal de reprise. La dernière
assertion échoue sur les deux inscriptions partielles de `Connect` et
de l’UID local, présentes en plus du principal synthétique. Un cas rouge,
zéro ignoré, trois filtrés et terminal 101. Le réemploi du couple de cache
permet d’atteindre le contrôle produit. ROOT retransmet les deux fichiers
de production à `/root/m3_ast_c2` pour l’opération atomique. Le test reste
figé. Les cas de barrière et de relecture du reçu sont à rejouer sur le vert.


#### Initialisation des principaux intégrée

`/root/m3_ast_c2` livre `8c101a384279dfefd065d697c3c940c8e9c18f61`.
Le daemon passe par `initialize_daemon_principals` avant la reprise.
Le writer SQLite engage ensemble les trois upserts. La collision
du témoin annule les écritures de la transaction. Astra 6.2 Max
valide le contrat et `/root/m2_standards_c2` valide les standards.
Les six essais daemon passent sur ce candidat. Le formatage signale
un regroupement d’imports dans le test, appliqué dans
`fb14ca87f92108b149fa4b43e8e65e234a205600`, arbre
`a604902aaa956fc86dd8284e91b6d154312a817f`.

Dans le banc Docker Linux ARM64 sans réseau, Rust 1.94.1, le filtre
exact `t_f002_001_startup_principals_are_atomic` réussit. La suite
`-p unleash-daemon --test t_f001_006_startup_barrier --test
t_m1_revise_project_ipc` passe quatre cas de démarrage et deux de
relecture. `-p unleash-store --features mysql --lib` passe seize cas.
Le filtre et les suites emploient `cargo +1.94.1 test --locked
--offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml`
et le `CARGO_HOME` inscriptible déjà établi. Formatage workspace et
Clippy strict des deux suites daemon et de la lib Store avec `mysql`
réussissent. Zéro échec ou ignoré, terminal 0. Empreinte SHA-256 du
relevé final `d5a386eb2e45d72ac09905392f0506d88902f444e298adda7811f4e0b868246b`.

La règle de reprise du cache complète RETEX-004 dans `2e9ee4a`.
Le manifest et les 434 sommes sont régénérés. Le validateur
du dossier compte 415 fichiers, 27 schémas, 47 documents validés,
3 840 liens, zéro erreur et zéro avertissement. Le premier lien
relatif vers le journal M3 manquait dans ce checkout. La règle cite
le SHA et la rubrique du journal dans le texte de la version validée.

ROOT intègre dans `goal/g0004-m3@1470855bb29a4be2b60ac47581ae04648e8ae252`.
L’arbre `ce39cd3be3f2d8a5e2f2d9009e33699534671cd8` correspond à la fusion
prédite de `2e9ee4a` et `fb14ca8`. Seuls les trois fichiers documentaires
du retex diffèrent de l’arbre Rust qualifié. Les trois fichiers Rust
et les autres entrées de build sont identiques au candidat testé.
Le prochain raccord couvre les principaux dans le Store MySQL de fixture.

`/root/m2_standards_c2` rapproche les terminaux rouge et vert, le
SHA du candidat et les comptes de tests. L’avis favorable couvre le
démarrage SQLite et les relectures exercées par les deux suites.
Les six relevés bruts acceptés sont retirés, 96 256 octets alloués.
ROOT retire le snapshot Docker de démarrage et ses dépendances de
fixture après dernier usage, 266 862 592 octets alloués libérés.
Le cache Cargo de projet et le target partagé restent disponibles.

ROOT rend le checkout propre à `task/g0008-m7/source-license-spdx`
sur `d184e1b2eb0d9c8c538d9409f0b31106c2492605` et vérifie sa présence
physique et son rattachement Git. `git branch -d` retire la branche
intégrée `task/g0004-m3/startup-principals`. Sa ref est absente.


### 28 novembre — Inscription atomique des principaux MySQL

ROOT réutilise le checkout M7 propre et crée
`task/g0004-m3/mysql-startup-principals` depuis
`1470855bb29a4be2b60ac47581ae04648e8ae252`. La ref M7 `d184e1b`
reste en place. `/root/m3_ast_c2` (Sol 6.2 Max, Codex2, parent ROOT,
même conversation) écrit seulement le témoin T-F002-001 dans
`crates/unleash-store/tests/t_f002_mysql_create_project.rs`.

Sur une base TLS de fixture neuve, une collision synthétique sur
le troisième principal doit laisser les lignes, l’état et le
journal d’origine. Un nouvel appel après retrait de la ligne de
fixture doit engager les trois lignes. La réouverture et un appel
répété doivent conserver les valeurs. Le port attendu est
`MySqlProjectStore::initialize_daemon_principals`.

ROOT possède le banc Docker Linux ARM64 sans réseau et la preuve
`.claude/evidence/g0004-m3/f002-mysql-principals-20261128/`. Le serveur
MySQL 8.4.13 et la chaîne TLS de fixture sont disponibles. Le premier
contrôle compile le fichier de test seul avec `--no-run` et le cache
F002 lié à la source verrouillée. Le rouge attendu est l’absence du
port. L’écriture de l’adaptateur et l’exécution du témoin suivent
ce contrôle. ROOT rend le checkout à M7 et retire la branche après
acceptation et intégration.

Le candidat de test `50065ed9c2e57315e7cff9ad72f8b6d99eb11a35`
échoue avec trois occurrences E0599 sur le port absent et deux
E0282 consécutifs. `--no-run` termine à 101. Aucun cas MySQL
n’est exécuté pendant ce contrôle. ROOT rend l’écriture à
`/root/m3_ast_c2` pour le port Store et le schéma expérimental
de fixture V4. La même transaction contrôle l’époque d’écriture
et inscrit les trois lignes. Le banc garde les sept cas MySQL
précédents et le nouveau témoin.

#### Reprise du témoin de livraison du skill

ROOT vérifie `g0003-m2-green-line` propre sur la branche existante
`task/g0004-m3/worker-entry-skill-delivery@f1f573c` et confie à
`/root/m2_spec_c2` (Sol 6.2 Max, Codex2, parent ROOT) le témoin
unitaire du DTO privé. Le cas nominal vérifie le pin, les octets
UTF-8 littéraux et le digest pour la même tentative. Les cas de
refus changent un octet ou la liaison. Les témoins V1 et V2
restent applicables. ROOT tient l’essai Docker dans
`.claude/evidence/g0004-m3/f005-worker-skill-delivery-20261128/`.
La qualification de la remise du DTO et le raccord de l’exécution
gardent leurs validations propres.

Le test seul `e7acbaf71941e9a27b3fe32030f64af32fe6ad7e` passe la
compilation dans le banc Linux ARM64 sans réseau. Le filtre exact
`t_f005_001_worker_acknowledges_pinned_skill_bytes` de la suite
`-p unleash-agent-worker --test t_f005_worker_skill_delivery`
rentre dans le lecteur et échoue au démarrage V3 sur `Err(Message)`.
Un échec, zéro ignoré, deux filtrés, terminal 101. La lecture
incomplète précède l’accusé `Ready`. L’agent reprend le lecteur du
DTO sur la même branche. Les refus vérifient aussi un digest et une
longueur invalides, puis la liaison à une autre tentative, après
accusé `Ready`. ROOT gardera les témoins V1 et V2 dans la validation.

#### Principaux MySQL qualifiés et intégrés

Le port de `/root/m3_ast_c2` initialise les trois principaux dans
une transaction InnoDB qui contrôle l’époque du writer. La table
V4 emploie `utf8mb4_0900_bin`. L’acteur appartient à une seule
ligne. Sur collision du troisième acteur, les mutations des deux
premières lignes sont annulées et le ledger reste intact.

La revue Spec de `/root/m3_mysql_principals_spec` (Astra 6.2 Max)
et la revue Standards de `/root/m3_mysql_principals_standards`
(Sol 6.2 Max) conduisent à renforcer le témoin. L’UID durable de
fixture diffère de l’UID d’amorçage. Les trois créations partagent
un horodatage. Un principal inactif porte une date fixe avant
réouverture et conserve ses valeurs après une nouvelle inscription.
Les deux revues n’identifient aucun défaut bloquant dans le port.

Docker Linux ARM64 sans réseau, Rust 1.94.1 et MySQL 8.4.13 TLS
de fixture. Huit cas exacts de
`-p unleash-store --features mysql --test t_f002_mysql_create_project`
passent séparément sur `4e4b8f6`. Clippy relève ensuite les deux
indexations dans le nouveau contrôle d’horodatage. Le relevé porte
l’empreinte `225afa5d819548e636274867fbe8fac6748bb43c4026643e9f52af3a284ee893`.
Le seul delta de `74cc8fbd0f56c5590ef3ca3288491f9e051dc7f8`
remplace ces indexations par une comparaison via itérateur.
Les sept autres cas gardent leurs entrées. Le filtre exact
`t_f002_mysql_daemon_principals_are_atomic -- --ignored --exact`
réussit sur cet arbre avec zéro échec, zéro ignoré et sept filtrés.
`cargo +1.94.1 fmt --all -- --check`, Clippy `--lib --test
t_f002_mysql_create_project -- -D warnings`, rustdoc `--lib
--no-deps` avec `RUSTDOCFLAGS=-D warnings` et les dix-sept
unitaires du Store avec `mysql` réussissent. Les commandes Cargo
utilisent le registre verrouillé local et le `CARGO_HOME`
inscriptible. Standards rapproche les journaux et accepte les
sept preuves inchangées. Le dernier terminal rend 0. Empreinte du
relevé final `9a49f244ab03c221f59372b7201b719f882e87d3fec361992253250d47ddc978`.

ROOT intègre sur `goal/g0004-m3@60cc2ad561450ebf6658f4d3482f8a5234bedd23`.
Son arbre `3d8938be288e3019eba7da0414aab99447a18794` est celui du
candidat accepté. L’issue incertaine de `COMMIT` est couverte par
un test unitaire de verrou de session et de contrat IPC. La perte
SQL effective de confirmation, la migration, le profil public
du daemon et le serveur distant gardent leurs qualifications.

ROOT retire six relevés acceptés après report des preuves, soit
28 672 octets alloués. Le banc ne garde plus le serveur V4 de ce
lot ni son snapshot, soit 248 692 736 et 16 617 472 octets alloués
libérés. Le registre Cargo partagé et les couches réutilisées
par le prochain essai TLS restent actifs. Le checkout réutilisé
est rendu propre à M7 sur `d184e1b` et son rattachement Git est
vérifié. `task/g0004-m3/mysql-startup-principals` est supprimée
avec `git branch -d`. Sa ref est absente.

#### Forme du permis V3 dans le lecteur F005

Le candidat lecteur de `/root/m2_spec_c2`, `ae0ae23`, passe
les trois cas V3 et les cinq cas V1/V2 dans Docker Linux ARM64.
Rustfmt demande deux ajustements de présentation dans `lib.rs`.
Le passage s’arrête avant Clippy et rustdoc. Astra confirme les
identités de registre et les digests. Standards relève que les
trois structures Serde acceptent aussi leurs valeurs sous forme
de tableau positionnel.

Sur le seul témoin `b62b08289f03a23194df593edd475f13d411d192`,
le filtre `t_f005_001_worker_requires_objects_in_v3_skill_permit`
confirme que les trois formes non conformes obtiennent `Activated`.
Un échec, trois filtrés, zéro ignoré, terminal 101. Sol reprend
le lecteur V3 pour exiger les objets et garder les parcours
existants. La validation de cette correction est ouverte.

Le guide de contribution sur la base M3 porte encore l’ancienne
formulation sur `Signed-off-by`. La décision de Louis du 25 novembre
rend cette mention facultative sur `dev`. ROOT demande une
réconciliation bornée avec les décisions ADR sur les deux refs.

L’agent Spec retrouve `a7a041c1:CONTRIBUTING.md` au blob
`688c2c9`, validé pour la décision de Louis. Le guide M3 a
seulement l’ancienne ligne 16 sur ce point. Le même identifiant
ADR-20 nomme la décision acceptée de contribution sur `dev`
et la proposition MySQL de M3. Le numéro 21 est libre dans les
deux arbres examinés. Lors de la réconciliation, conserver la
décision acceptée et déplacer la proposition MySQL avec ses
liens, puis régénérer et valider le dossier. Le contrôle reste
ouvert jusque-là.

`52e8d6e2400d552c673f12fb9af899831acdce76` ferme les trois
objets du permis V3 avec `deserialize_map`. Sol remet le checkout
propre et libère l’écriture. La qualification couvre le témoin
de forme, les trois autres cas V3 et les cinq cas V1/V2, les
contrôles Rust ciblés et la compilation de `unleash-daemon`.

Les quatre cas V3 et la suite de cinq cas V1/V2 passent
dans Docker sur `52e8d6e`. Le terminal 1 vient de Rustfmt sur
une affectation du témoin. `e92ab9a1fc31f1e3516830eb0f946b9a82b90f74`
applique ce seul formatage. Le banc rend ensuite neuf réussites,
zéro échec ou ignoré. Rustfmt, Clippy `--all-targets -- -D warnings`,
Rustdoc avec `RUSTDOCFLAGS=-D warnings` et `cargo check -p
unleash-daemon --lib` terminent à 0. Cargo utilise `--locked
--offline` et le cache de registre configuré. Standards relit
le SHA, le delta et les terminaux, et accepte la tranche. Le
daemon conserve l’émission V1/V2. La composition du lecteur
avec les changements de démarrage déjà intégrés reste à contrôler.

#### Numéro distinct pour la proposition MySQL

`f84dca75da736935a981ca44144f1a4486ed1d01` renomme la proposition
MySQL en ADR-21. L’ADR-20 publié par `dev` reste celui des
contributions. Le contenu de la proposition MySQL, ses conditions
de qualification et son statut `proposed` sont conservés.
`sync.py` et `regen.py` actualisent l’index, les projections et
les 434 sommes. Le premier contrôle omet la validation de schémas
faute de modules chargés. Avec le cache Python de projet,
`validate.py` vérifie 27 schémas, 47 documents et 3 840 liens,
puis termine avec zéro erreur et zéro avertissement. Les autres
fichiers de la décision DCO entrent lors de la composition avec
`dev`.

#### Compilation du lecteur V3 avec le daemon de M3

ROOT compose `60cc2ad` et `e92ab9a` sur le candidat de test
`c7e54cf7a9119f2a992b83e55fd68329b796ddc2`, arbre
`2fdc719e7ccda87d4bbcbc0da2c0de79ae19614b`. La lib daemon
compile dans le banc Linux ARM64 sans réseau avec `cargo +1.94.1
check --locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml -p
unleash-daemon --lib`. Terminal 0. Empreinte du relevé de
composition `cca6d7fd64225ab62f5a842e24b9d9c4d9c620ab75e5b74be9eaf3767afde68a`.
Empreinte des neuf tests et contrôles précédents
`33cb2dfebdebe941e27ec784dcd79fb38daa9a8e2405d99facc8171372837f8e`.
La fusion avec le dossier ADR-21 doit garder les mêmes sources
de compilation. Le lecteur confirme la forme, les octets et
les digests avant l’accusé. L’émission V3 du daemon et le
parcours d’exécution gardent leurs preuves propres.

ROOT intègre le lecteur sur `goal/g0004-m3@53b5739bffff7339161c791b75165bbf8a6b9dbe`.
L’arbre `d033068302fadf0a60168c9f1fb1b6f6f179be12` ne diffère
de la composition vérifiée que par les cinq chemins du dossier
ADR-21 avec le renommage. Les entrées de compilation sont
identiques et le checkout M3 est propre.

Le checkout intégré `g0003-m2-green-line` et sa branche
`worker-entry-skill-delivery` restent à retirer. L’écrivain et les
revues sont libérés, le statut incluant les fichiers ignorés est
propre et le banc travaille sur une copie. Le contrôle `lsof`
du chemin ne rend pas de terminal sur SMB. ROOT conserve la
ressource jusqu’à pouvoir vérifier les consommateurs, puis
contrôlera les deux retraits Git et physique.

Le snapshot Docker du candidat composé et les six relevés bruts
ont été retirés après revue et report des preuves. Le retrait
libère respectivement 17 575 936 et 29 696 octets alloués. Le
registre et le target Cargo partagés restent utiles aux prochains
contrôles. Les deux relevés rouges F003 restent accessibles.

### 28 novembre — Témoin du permis V3 côté daemon

ROOT réutilise le checkout propre `g0008-m7-source-license-spdx`.
La branche M7 et son commit `d184e1b2eb0d9c8c538d9409f0b31106c2492605`
restent disponibles. Depuis `53b5739`, `task/g0004-m3/worker-skill-activation`
est réservée à `/root/m2_spec_c2` (Codex2 Sol 6.2 Max,
`01a21c2a-e822-7c70-a349-d4963e1debe1`, parent ROOT).
L’écriture initiale couvre le témoin et son support sous
`crates/unleash-daemon/src/worker_launch/`. Le témoin fait passer
un skill publié et retenu par la préparation du daemon et le canal
worker en mémoire. Il attend V3, la référence et les octets exacts,
puis le même PID, la même tentative et les deux digests dans l’accusé.
Les contrôles V1 et V2 existants restent applicables.

ROOT tient le banc Docker sans réseau et le pack
`.claude/evidence/g0004-m3/f005-daemon-skill-activation-20261128/`.
Le contrôle d’émission est non exécuté à l’affectation. ROOT reprend
le checkout, le rend à M7 et retire la branche F005 après l’intégration
et le dernier consommateur.

### 28 novembre — Raccord MySQL au démarrage

ROOT reprend `/root/m3_mysql_principals_spec`, Astra 6.2 Max, Codex2,
`01a221ac-81e7-7560-a1bc-efca3c32883e`, parent ROOT, pour le
diagnostic en lecture seule de
`goal/g0004-m3@53b5739` dans `g0006-m5-tui-overview`. L’agent confirme
que `UnleashDaemon::start` refuse MySQL avant les chemins et le
verrou. Pour SQLite, l’inscription des principaux et
`DaemonRecoveryStarted` précèdent la publication du socket.
Le port MySQL sait engager ces deux étapes. Son état `Ready`
n’inclut pas la classification exigée au démarrage SQLite.

Le premier témoin proposé exécute l’étape privée de démarrage
du daemon sur la fixture MySQL existante. Il interrompt après
`DaemonRecoveryStarted` et rouvre la même base avec une nouvelle
instance. Il doit retrouver trois principaux identiques, deux
événements successifs, une époque augmentée d’une unité, la même
lignée, le même flux et aucun événement `DaemonReady`.
La classification des baux, actions et réservations interrompus,
le runtime IPC et la parité de stockage conditionnent l’ouverture
du profil public. Aucun test, service ni écriture pendant le diagnostic.

ROOT emprunte `g0006-m5-gui-socle`, vérifié propre, et conserve
`task/g0006-m5/gui-connection-port@9dc8bb3`. Astra devient seul
écrivain du témoin dans le module de démarrage sur
`task/g0004-m3/mysql-daemon-recovery-entry@53b5739`. ROOT
exécute les contrôles via Docker, conserve les preuves utiles dans
`.claude/evidence/g0004-m3/f002-mysql-daemon-entry-20261128/`
et rend le checkout à sa branche GUI après la qualification.

#### Premier test rouge du permis V3

`f3e2453ebeeb317997a9fc88d7e6b7b80c9d3c29` introduit le témoin
seul, dans `worker_launch/tests.rs`. Docker Linux ARM64 sans réseau,
Rust 1.94.1, charge cet arbre et vérifie les trois empreintes d’un
renderer bâti avec les mêmes sources. Le filtre
`worker_launch::tests::t_f005_001_delivers_pinned_skill_after_activation`
échoue à l’assertion attendue. Le daemon annonce
`unleash.agent-worker.v2` malgré le skill épinglé. Un échec, zéro
ignoré, 45 filtrés, terminal 101. La référence du relevé est
consignée dans l’acceptation ci-dessous. Le même agent reprend après ce rouge,
dans worker_launch et les DTO de l’échange. Les formes V1 et V2,
le commit avant envoi et le traitement du défaut de confirmation
gardent leurs oracles. L’accusé V3 doit confirmer aussi le digest
du pin avant de reconnaître l’activation.

#### Candidats F005 et F002 remis au banc

Sol remet `cdd43319df0faa4984fe1b8cf7582ceea51f465c`, checkout
propre. Le producteur choisit V3 avec le skill épinglé, le DTO
partagé conserve les octets, et la confirmation compare les deux
digests, le PID et toute la liaison. L’essai de fixture conserve
les assertions du rouge et ajoute les refus d’accusés divergents.
ROOT confie les revues Spec et Standards à `/root/m3_skill_emit_spec`
et `/root/m3_skill_emit_standards`, enfants Codex2 en lecture seule,
et exécute les tests ciblés, Rustfmt, Clippy et Rustdoc dans Docker.

Astra remet `92a894afd41051f9169bfc566c041a90f01db43e` pour le
témoin F002 de réouverture et le cas de collision locale sur un
principal. ROOT régénère Cargo.lock avec `cargo +1.94.1 metadata`
hors ligne dans Docker Linux ARM64. Terminal 0. Le contrôle octet
pour octet n’accepte qu’une référence à la dépendance `sqlx`
existante pour `unleash-daemon`, consignée dans `df9a648`.
Les deux tests MySQL restent à qualifier sur des bases distinctes.

Le contrôle `cargo +1.94.1 test --locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml -p
unleash-daemon --lib --features mysql --no-run` sur `df9a648`
échoue dans Docker avant l’exécution des tests. Le symbole privé
`prepare_daemon_recovery` manque et deux inférences en dépendent.
Terminal 101. Astra reprend l’écriture de cette étape et des
appels de fixture. La branche publique MySQL conserve son refus.

#### Livraison du skill épinglé intégrée à M3

Sur `cdd4331`, les trois cas du daemon, les cinq cas V1/V2 et
les quatre cas de réception V3 passent. Rustfmt signale quatre
écarts. Spec `/root/m3_skill_emit_spec` (UUID
`01a221e8-1c8a-73d1-a4f2-2c7ae070a48f`) vérifie l'ordre
commit puis envoi, le pin exact et l'accusé de la même tentative.
Standards `/root/m3_skill_emit_standards` (UUID
`01a221e8-55e5-70a3-9186-e4083b92fd0c`) demande des types
distincts pour les identifiants de registre à la frontière Rust.
Les deux agents relisent pour ROOT sur Codex2. La décision
contribution acceptée sur `dev` rend `Signed-off-by` facultatif.

Sur `a828cda18be9826a5d465077b3889ff841110cd6`, les deux
identifiants typés conservent leurs chaînes JSON et le digest JCS.
Standards accepte le delta. Le banc Docker Linux ARM64 sans réseau,
Rust 1.94.1, rend douze tests réussis, zéro échec ou ignoré.
Les commandes Cargo utilisent le cache de registre vérifié et
inscriptible, `--locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml`.

- `cargo +1.94.1 fmt --all -- --check` réussit.
- Les tests `-p unleash-daemon --lib worker_launch::tests` donnent
  3 sur 3. Les tests `-p unleash-agent-worker --test
  t_f003_worker_bootstrap --test t_f005_worker_skill_delivery`
  donnent 5 sur 5 et 4 sur 4.
- Clippy `-p unleash-agent-worker --all-targets -- -D warnings`
  et `-p unleash-daemon --lib -- -D warnings` réussissent.
- Rustdoc `-p unleash-daemon -p unleash-agent-worker --no-deps
  --lib` avec `RUSTDOCFLAGS=-Dwarnings` réussit. Terminal 0.

Le relevé rouge portait l’empreinte
`36476f7820eb41625f5847ece0b250ea8c6660b1939d2eae04914699c8e99dcc`.
Le relevé avec écart Rustfmt portait
`df18ef1610c8a6b400f2597638283d3bceaf5390c6af76cb0f8172a3f1cbaf3a`.
Le relevé final examiné porte
`9c0c18264f8b05ade0b4196d44e1b4d37029c70b4d33610f8aeb4a3f66879cc4`.

ROOT fusionne dans `goal/g0004-m3@f06f04c1b0cf2a3486bf223d7f5a6a4caa30ac22`.
L’arbre `1c8c38c6f2008e3c902b6fdda8592ceadb6a3f36` est
identique au candidat testé, checkout M3 propre. Le permis en
mémoire et sa confirmation couvrent la remise du skill v1 malgré
une publication v2. L’exercice entre processus, l’exécution
métier et la clôture du contrat restent ouverts.

ROOT rend le checkout emprunté à M7 sur
`task/g0008-m7/source-license-spdx@d184e1b2eb0d9c8c538d9409f0b31106c2492605`,
vérifie son état propre et retire `worker-skill-activation` sans
force. L’absence de la référence est vérifiée. Après les revues et
le report des preuves, ROOT retire le snapshot Docker et les trois
relevés. Le retrait porte sur 19 136 512 octets alloués dans le banc
et 19 456 sur le partage. Le cache Cargo partagé sert encore F002
et F003. Les deux anciens checkouts intégrés conservent leur action
de clôture à cause des consommateurs SMB indéterminés.

Sur le SHA intégré, `/root/m2_spec_c2` relit le prochain raccord
en lecture seule. V3 valide le permis et attend la fermeture du
canal après son accusé. La collecte du daemon attribue déjà les
octets du candidat au curseur et à la tentative. Le prochain
témoin doit produire depuis les entrées épinglées un objet de
fixture, relire son digest et vérifier son schéma avec
`contract::evaluate_schema_rule`. Un objet de sortie non valide
garde ses octets de preuve et bloque la validation obligatoire.
L’exécuteur effectif et la résolution des versions épinglées du
schéma et de l’évaluateur gardent leur qualification.

#### Première composition de l’entrée en reprise

Astra remet `66e4f57fa3427b63a3eb1254da3b4a0a363297f4`.
ROOT compose avec `f06f04c` sur le candidat
`4dd92f00812e9bd784ce3b7afab56807c3a489f1`, arbre
`f3b98f33363a7c2f1252de1e786765dc3aa9eca5`.
L’incrément touche cinq chemins et le renderer garde le même arbre.
Docker Linux ARM64 hors réseau, Rust 1.94.1, compile le test
`-p unleash-daemon --lib --features mysql --no-run` et vérifie
les deux filtres exacts `mysql_recovery_entry_tests` sur MySQL
8.4.13 TLS, deux bases de fixture neuves. Réouverture et collision
donnent chacune une réussite, zéro échec et zéro ignoré. Le serveur
de fixture s’arrête. `-p unleash-daemon --test t_f001_006_startup_barrier`
donne quatre réussites. Rustfmt passe. Clippy s’arrête sur
`needless_pass_by_value` dans la conversion du `JoinError`.
Rustdoc reste à exécuter. Relevé `docker-composition-green.log`.

`/root/m3_recovery_entry_spec` et `/root/m3_recovery_entry_standards`
remettent deux revues défavorables en lecture seule sur le
candidat exact. En cas d’abandon de l’attente, le task détaché
peut rendre et libérer le verrou indépendamment de la fermeture
du writer. L’échec de fermeture doit également garder le verrou.
ROOT relance Astra sur le correctif, le témoin d’abandon et la
déclaration commune de la dépendance facultative existante. La
branche F002 reste hors intégration pendant ce contrôle.

`f79725c451b84b089e25ac0f7d54ffc967506a88` isole l’étape
de préparation sans modifier son comportement et ajoute un
témoin SQLite d’abandon d’attente. Il retient une référence
au Store et vérifie le verrou après le commit du préparateur.
Le filtre exact
`daemon::startup_ownership_tests::cancelled_startup_retains_authority_until_store_closes`
échoue dans Docker sur « startup released authority while the
Store was retained ». Un échec en 0,16 s, zéro ignoré,
terminal 101. Ce rouge établit la libération prématurée.
Relevé `docker-ownership-red.log`. ROOT conserve les preuves
et prépare deux nouvelles bases TLS de fixture pour le vert.

#### Propriété de l’autorité à l’ouverture et au nettoyage

Astra remet `21dc3bdb6a8ccbbdb0aae54c9c587b5d52b08812`.
Le même verrou accompagne le Store ouvert pendant la
préparation, la fermeture sur abandon et la remise au
coordinateur. Le transfert de la composition `dc326c7`
réussit. Rustfmt signale un seul `format!`, terminal 1.
Les deux bases TLS de fixture restent prêtes et inutilisées
sur cette composition. Aucun résultat fonctionnel nouveau
n’est déclaré sur ce SHA.

`/root/m3_recovery_entry_spec` (`01a221f9-9100-7123-b82c-b15f1ee82c7d`)
accepte le rattachement après ouverture du Store.
`/root/m3_recovery_entry_standards` (`01a221f9-c3de-7313-983f-3a1362f2823d`)
refuse la composition car, sur erreur, le dernier emprunt
du verrou peut retomber sur le thread Tokio et y déclencher
la synchronisation du fichier. La revue Spec constate que
l’ouverture SQLite initiale est aussi une tâche bloquante
susceptible de poursuivre son travail après abandon.

ROOT reprend `/root/m3_mysql_principals_spec`, Astra 6.2 Max
sur Codex2, UUID `01a221ac-81e7-7560-a1bc-efca3c32883e`,
parent ROOT, écrivain de `daemon.rs` et du témoin unitaire
associé sur `task/g0004-m3/mysql-daemon-recovery-entry`.
Un opener de fixture bloqué doit garder l’autorité jusqu’à
la fin de l’ouverture et à la fermeture de son Store.
ROOT qualifie ce témoin et celui d’abandon après ouverture,
les deux cas TLS et les quatre cas de démarrage SQLite
avant revue et intégration. Le checkout GUI revient ensuite
à `task/g0006-m5/gui-connection-port@9dc8bb3`.

Le témoin d’ouverture `a739e043604d71961be0b6296319e469363a53e7`
entre dans l’opener, annule son demandeur puis vérifie le
verrou pendant l’ouverture et tant que le Store reste vivant.
Sur la composition `a8035cb3900e93288951ddf18222886af14b979c`,
`-p unleash-daemon --lib
daemon::startup_ownership_tests::cancelled_open_retains_authority_until_opened_store_closes
-- --exact` échoue sur « cancelled startup released authority
during SQLite open ». Docker Linux ARM64 hors réseau,
Rust 1.94.1, une assertion en 0,15 s, zéro ignoré,
terminal 101. Relevé `docker-opening-red.log`. Les deux
cas d’abandon ont maintenant un rouge observé.

#### Premier témoin de sortie V3 et de schéma

ROOT reprend `/root/m2_spec_c2`, Sol 6.2 Max, Codex2, UUID
`01a21c2a-e822-7c70-a349-d4963e1debe1`, parent ROOT.
Il possède le checkout propre `g0008-m7-source-license-spdx`
sur `task/g0004-m3/worker-skill-output@f06f04c` pour écrire
le témoin du prochain raccord. La fixture doit produire
`{"length":3}` à partir de `{"text":"abc"}` après l’activation
exacte, relire les octets et leur digest pour la même tentative,
puis obtenir Pass. La variante `{"length":"3"}` doit garder
la preuve et donner Fail. Le témoin précède le raccord.
ROOT contrôle le premier échec dans Docker si le témoin
peut être écrit sans créer de contrat public. Pack prévu
`f005-f008-skill-output-20261128` sous les preuves M3.
La branche M7 `source-license-spdx@d184e1b` reste disponible
et le checkout lui revient après cette utilisation.

Sol remet `c89a69b2b24ec62bd9582694a5125c2d2086ec20`,
un seul fichier de tests et `git diff --check` à zéro.
Les deux fixtures utilisent le permis et l’accusé V3
de la vraie activation en mémoire, la collecte réelle,
le digest du résultat enregistré et les empreintes du
schéma et de la règle du profil `contract-v1`. Les deux
collectes doivent garder les octets, les verdicts attendus
sont respectivement Pass et Fail.

ROOT exécute le filtre exact
`worker_launch::tests::t_f005_001_retains_and_checks_v3_skill_output`.
Le port privé `evaluate_owned_invocation_output` manque
sur le témoin et constitue le premier rouge attendu.
Le verdict durable et sa prise en compte par le harness
gardent leurs propres validations. Le producteur du test
reste une fixture en mémoire.

#### Reprise F002 intégrée à M3

Le candidat `fa874da74c5eb78654bddae37b27dac545e96ce0`
attache l’autorité à l’opener et garde le Store ouvert
avec son propriétaire jusqu’à la fin de la préparation.
Un résultat abandonné ferme le writer avant le verrou.
Le cas de prévol corrompu remet au diagnostic un verrou
seul, avant ouverture d’un writer. Spec et Standards
acceptent cette portée sur le diff exact. L’abandon de la
remise du verrou seul au diagnostic garde une libération
synchrone préexistante, hors fermeture du writer.

ROOT valide la composition
`fbb12c943d438843bd45b81e6f1e05f4299e1ea4`, arbre
`9425573c6188062fe7cca55d1848a522869fdd66`. Docker Linux ARM64
hors réseau, Rust 1.94.1 avec registre local et Cargo
`--locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml`.

- `cargo +1.94.1 fmt --all -- --check` passe. Les deux cas
  de `-p unleash-daemon --lib daemon::startup_ownership_tests::
  -- --test-threads=1` passent en 0,33 s. Ils reprennent les
  deux échecs observés, pendant l’ouverture et après.
- `-p unleash-daemon --lib --features mysql --no-run` compile.
  `mysql_recovery_entry_tests` vérifie séparément la réouverture
  et la collision sur deux bases MySQL 8.4.13 TLS neuves.
  Chaque filtre exact passe. Le serveur de fixture s’arrête.
- `-p unleash-daemon --test t_f001_006_startup_barrier --
  --test-threads=1` passe quatre cas. Total huit réussites,
  zéro échec ou ignoré. Clippy échoue uniquement sur le nom
  SQLite dans le commentaire de `start`, terminal 101.
- `5b212a6067b1dccac75620a1bf59c1b67b235c52` ajoute les
  accents graves Markdown au commentaire. Le diff des
  compositions se limite à cette ligne. La composition
  `42ad56d509739dd5f437ce8c3f8b68ef497d08b4`, arbre
  `f025def320e622595c5f30f2cedf625f25488100`, passe Rustfmt,
  Clippy `-p unleash-daemon --features mysql --lib
  --test t_f001_006_startup_barrier -- -D warnings` et
  Rustdoc `-p unleash-daemon --features mysql --no-deps --lib`
  avec `RUSTDOCFLAGS=-Dwarnings`. Terminal 0.

ROOT fusionne dans
`goal/g0004-m3@e7cb60ae87b66cffbb6b5bc875fe433be58f08e2`.
Son arbre est identique à `42ad56d`, le checkout M3 est
propre. Le profil distant public, le classement des
travaux interrompus, la parité et la mise à niveau de
la base restent ouverts.

Les relevés examinés sont résumés avec leurs empreintes.
Rouge après ouverture
`b4766c1259304a76dabb6729485333cb843d37585cdf39ea4ce5d5c6a2a28ced`.
Rouge pendant ouverture
`b57404a8a5bbfa20bffa122ee907181c734c76bc9002ffa389e41fc26b2c7859`.
Huit cas avec arrêt de fixture
`4f62bc0307afb24d06ef19dbff7721b27a50d9b5dc61c1711b9fbb3cbdf74bf7`.
Derniers lints
`5771527f89ea85f5c71af621cdb6a01ea59b9bed84e7d30801e50af74e841c4a`.

##### Preuve RETEX-007

Les deux rouges partent de la même opération de
démarrage, avec des abandons de part et d’autre de la
remise du Store. Le premier conserve un emprunt après
ouverture. Le second arrête l’appelant avant la fin de
l’opener et retient le Store lorsque la tâche se termine.
Les deux attendent le refus du successeur durant la
propriété du Store, puis la réacquisition après sa
fermeture. Le candidat `fbb12c9` rend deux réussites.

`RETEX-007` conserve le contrôle des deux remises dans le
dossier. ROOT régénère le manifeste et les checksums, puis
valide avec `uv run --offline --no-project --with jsonschema
python -B tools/design-package/validate.py .`. Résultat zéro
erreur, zéro avertissement, 402 fichiers, 500 empreintes,
27 schémas et 35 documents validés.

ROOT rend le checkout au GUI sur
`task/g0006-m5/gui-connection-port@9dc8bb3361627efb2ff2eccf0547cf0301739e8d`,
état propre avec les contenus ignorés contrôlés.
`git branch -d` retire `mysql-daemon-recovery-entry` et la
référence est vérifiée absente. ROOT retire le transfert
de sources F002 et les deux bases de la fixture MySQL
arrêtée dans Docker. Retrait vérifié, respectivement
19 161 088 et 249 425 920 octets alloués. Les huit relevés
et la copie de lockfile du pack sont retirés après report
des résultats, 224 256 octets sur le partage. Le lockfile
retenu est dans le commit. Le cache Cargo commun reste
utilisé par F003 et F008.

#### Relecture exacte du verdict F008

Sur `c89a69b2b24ec62bd9582694a5125c2d2086ec20`, le premier
transfert ne trouve pas de snapshot F008 existant.
ROOT utilise `bench.sh source` pour ce premier transfert,
puis exécute le filtre exact prévu, registre local et
renderer vérifié. Rust 1.94.1 termine à 101 avec le seul
`E0432` sur `evaluate_owned_invocation_output`.
Aucun test runtime exécuté, `docker-verdict-red.log`.

ROOT reprend `/root/m2_spec_c2` sur la même branche.
Résoudre le profil et les documents retenus par le plan,
relire le candidat de la même tentative et appeler
l’évaluateur local. La collecte conserve la preuve en
cas de Fail ou d’évidence indisponible. Le verdict de
forme reste distinct d’une transition de clôture. ROOT
qualifie la composition M3 avec F002 avant d’intégrer.

#### Premier témoin de classification MySQL

ROOT reprend `/root/m3_mysql_principals_spec` Astra 6.2 Max
en lecture seule sur `e7cb60a`. Il identifie la première
classification durable à porter depuis la reprise SQLite
et le témoin MySQL sans effet externe correspondant.
La suite dépend de la frontière réelle entre l’entrée,
la classification et la finalisation de la reprise.

La lecture retrouve `finish_daemon_recovery` côté MySQL
et sa transaction d’événement `DaemonReady`. Le premier
port de classification SQLite fait passer les seuls baux
`held` de l’autorité courante à `suspect`. Le propriétaire,
l’époque et les fences sont conservés. Le schéma MySQL V4
qualifie cinq tables et n’a encore ni `resource_leases` ni
`resource_fences`.

ROOT retient le premier témoin après port versionné de
ces deux tables. Préparer les baux `held/A`, `released/A`
et `held/B` et leurs fences. L’autorité courante est A.
Sur refus d’append de `Ready`, retrouver le mode
`Recovering`, le curseur et les états initiaux. Après
finalisation de la même entrée, seul `held/A` devient
`suspect`. Relire la causalité de l’unique `Ready`, puis
rouvrir pour vérifier la conservation des fences. Diagnostic
statique acquis. Le schéma, le témoin et sa validation sont
encore à réaliser.

#### Quarante-neuf cas ciblés du verdict F008

Sol remet `353552ea3bc893e1b0c2dde7343739b0ecded123`,
cinq fichiers de code et témoin intact. Le Store relit le
candidat par tentative et digest, le skill et le profil
du plan dans le même snapshot. Le daemon réutilise le
contrôle du catalogue et évalue la forme hors Tokio.
Après capture V3, le diagnostic distingue Pass, Fail
et preuve indisponible. Le digest reste rendu et le
verdict n’engage aucune transition de clôture.

ROOT compose avec l’entrée F002 intégrée, candidat
`70321408bab6f4341803cb73b2ebc14f30f6b4f8`, arbre
`e4667b6f9dc5a2ec7892bffef550a6ead1e973fa`. Dans Docker
Linux ARM64 sans réseau, Rust 1.94.1, le filtre daemon
`worker_launch::tests` passe quatre cas, dont les deux
formes d’un candidat V3 dans le nouveau témoin. La suite
IPC `t_f006_publish_workflow_ipc` passe sept cas. Les
suites Store `t_f005_task_activation` et
`t_f003_admission` passent dix-neuf cas chacune. Total
49 réussites, zéro échec ou ignoré. Rustfmt signale
huit écarts, terminal 1, Clippy et Rustdoc restent à
exécuter. Relevé `docker-verdict-candidate.log`.

ROOT rend à Sol la mise en forme mécanique sur le même
checkout. Les deux revues en lecture seule sont affectées
à `/root/m3_skill_emit_spec` (`01a221e8-1c8a-73d1-a4f2-2c7ae070a48f`)
et `/root/m3_skill_emit_standards` (`01a221e8-55e5-70a3-9186-e4083b92fd0c`),
parent ROOT sur Codex2. Le producteur réel, la persistance
du verdict et son application par le harness restent ouverts.

Sol remet le formatage seul `2f046a8e464eea1e6c5e93f147ec93201e891a97`.
Les huit fragments concordent avec le relevé. Standards
accepte la lecture et la frontière de collecte du candidat.
Spec relève que F006 admet un profil local qui définit
seulement une règle `input/input` et possède un schéma de
sortie. Le contrôle de forme renvoie alors indisponible,
car il exige une règle de clôture `completion/output`.
Le contrat distingue la validation de structure après
capture et l’évaluation des règles de clôture.

ROOT rend à `/root/m2_spec_c2` l’écriture des seuls
`worker_launch.rs` et `worker_launch/tests.rs` sur
`2f046a8`. Un troisième cas doit constater Fail sur
la sortie invalide du profil `input/input`, conserver
son digest et ses octets, puis rendre les deux premiers
cas verts. La correction garde le profil et le schéma
exacts et applique la validation de structure à cette
sortie. Les lints et l’intégration reprennent après
ce correctif.

Le témoin `d6e8e6eb0d09536bc871d8f6e1bea8d00c6a9bb6`
est composé en `5e5a690ff872fe0a4cecf7bd85ae999a41f10aa2`.
Le filtre exact
`worker_launch::tests::t_f005_001_checks_v3_output_shape_with_an_input_only_contract`
rend `OutputContractEvidence(EvidenceUnavailable)`
au point de validation attendu. Docker Linux ARM64
hors réseau, Rust 1.94.1. Un échec en 0,40 s, zéro
ignoré, terminal 101, `docker-input-only-structure-red.log`.
ROOT rend le correctif produit à Sol après observation.

#### Contrôle de forme F008 intégré à M3

Sol remet `c4da08dbe636d6478140b99ee90225a6fd4d3ca0`.
Le validateur local contrôle le schéma de sortie
épinglé après rétention, que le profil définisse ou
non une règle de clôture. Les contrôles du profil, des
versions et des règles engagées préservent la preuve
exacte. Le correctif ne clôture pas la tentative.
Spec accepte la variante `input/input` et l’oracle
Fail de la forme invalide. Standards avait accepté
la lecture et la frontière des I/O du candidat.

ROOT valide `7e17a79432a781cc012f03a160de914b0833ef72`,
arbre `4f702b66884cf0c8f0d6cf9aae427899206fb125`, avec
F002 intégré. Docker Linux ARM64 hors réseau, Rust
1.94.1, registre local `--locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml`.

- `-p unleash-daemon --lib worker_launch::tests --
  --test-threads=1` passe cinq cas. Le nouveau témoin
  rend Fail sur une sortie de forme invalide avec le
  profil `input/input`, en conservant son digest.
- `-p unleash-daemon --test t_f006_publish_workflow_ipc
  -- --test-threads=1` passe sept cas.
- `-p unleash-store --test t_f005_task_activation
  --test t_f003_admission -- --test-threads=2` passe deux
  suites de dix-neuf cas. Total 50, aucun échec ou ignoré.
- Rustfmt `--all -- --check`, Clippy
  `-p unleash-store -p unleash-daemon --lib -- -D warnings`
  et Rustdoc `-p unleash-store -p unleash-daemon --no-deps
  --lib` avec `RUSTDOCFLAGS=-Dwarnings` passent. Terminal 0.

ROOT fusionne `goal/g0004-m3@2ab97c59da5f228367a42f69f9a8393ee923705e`.
L’arbre relu est celui qualifié et l’état Git est propre.
Le producteur métier du worker et le verdict durable
utilisé à la clôture restent à raccorder et éprouver.

Les relevés examinés portent les empreintes suivantes.
Rouge compilatoire
`3ed2e15d2610cb0e9a0a10905c78dce42abbc4b4ce0d826e161a182fe650720e`.
Composition à 49 cas
`dc206c7d8d53ffdd23230fe6157674520e7c9ef1a3f35408cf11423a960d5830`.
Rouge du profil sans règle de sortie
`08551caa36bfe3a1cdaa44a7242fb281c1e0633e016e24d5fd07bc0b4cd2ed17`.
Composition à 50 cas et lints
`2ce12d4100f728c6c3df6d7b26df3913666f190d9d57586c3f4bfdfa6a8e8b3f`.

Le checkout emprunté est rendu propre à M7 sur
`task/g0008-m7/source-license-spdx@d184e1b2eb0d9c8c538d9409f0b31106c2492605`.
La référence `task/g0004-m3/worker-skill-output` est retirée
après vérification de son intégration. Les quatre logs
acceptés (32 768 octets alloués) et le snapshot Docker du
candidat (19 177 472 octets alloués) sont retirés après
contrôle de leurs références et de l’absence de consommateur.

#### Mandat du classement des baux MySQL

ROOT réutilise le checkout GUI propre depuis
`task/g0006-m5/gui-connection-port@9dc8bb3`, dont la
référence est conservée. La branche
`task/g0004-m3/mysql-recovery-leases` part de `2ab97c5`.
`/root/m3_mysql_principals_spec`, Astra 6.2 Max, Codex2,
`01a221ac-81e7-7560-a1bc-efca3c32883e`, parent ROOT,
écrit d’abord le témoin dans `t_f002_mysql_create_project.rs`.
Il reprend les trois baux et leurs fences, vérifie le
rollback de la finalisation et la portée du classement.
Le schéma doit évoluer avec une frontière versionnée.
ROOT met en place le banc TLS local après remise du
témoin. Le checkout revient au GUI après intégration
et retrait des ressources du lot.

Astra remet le test seul
`411875587f61103db82d85058f71be76ec13ebe9`. ROOT
prépare MySQL 8.4.13 sur un seul schéma jetable,
TLS vérifié, loopback du conteneur Docker Linux ARM64
sans réseau. Rust 1.94.1 et registre local verrouillé.
Le filtre exécuté est
`cargo +1.94.1 test --locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml
-p unleash-store --features mysql --test t_f002_mysql_create_project
t_f002_mysql_recovery_classifies_leases_atomically -- --ignored --exact`.
Un cas exécuté, un échec attendu, zéro ignoré, 0,10 s,
terminal 101. La V4 ne rapporte aucune des tables
`resource_fences` et `resource_leases`.
La fixture confirme son arrêt. Le banc garde
`docker-v4-test-only.log` pour la contre-revue.

ROOT rend le writer à Astra. Premier candidat attendu
avec V4 reconnue, données conservées et évolution du
schéma vérifiée avant publication de V5. ROOT doit
observer le rouge de classement sur cette seule
évolution. Le correctif suivant classe le seul bail
held de l’autorité courante dans la transaction du
Ready et démontre le rollback sur échec de l’append.

#### Première qualification de la migration MySQL V5

Astra remet la migration seule `ed889a2`, qui garde
V4 et son empreinte, journalise les deux DDL sous le
verrou existant et vérifie les tables avant V5. Le
témoin conserve une autorité et un principal V4,
interrompt le parcours entre les DDL puis compare
l’époque 11→12 et les données préexistantes.
Le premier `--no-run` échoue E0521 sur la durée de
vie du DDL à `v5_recovery_leases.rs:118`. Le fix
`ce1057768f298c4b81871251de8f17fa8ef5425f` utilise
les références statiques de l’include.

ROOT exécute sur ce fix deux filtres exacts du test
`t_f002_mysql_create_project`, avec la feature
`mysql` et deux schémas jetables distincts, MySQL
8.4.13 TLS. Le test V4
`t_f002_mysql_v4_lease_migration_resumes_after_committed_ddl`
et le témoin de classement s’arrêtent tous deux sur
`MigrationInterrupted`, à la comparaison des
expressions de `resource_leases`, en 0,22 et 0,06 s.
Deux échecs, zéro ignoré, terminal 101. Le classement
n’a pas atteint son oracle. La fixture s’arrête.
Relevé `docker-v5-witnesses-type-fix.log`.

ROOT lit les seules définitions de la fixture par
socket local, TCP désactivé, en sortie `--raw`. MySQL
échappe les délimiteurs de chaîne dans les expressions
générées et dans une contrainte CHECK. Relevé
`mysql-v5-expression-metadata-raw.log`, puis arrêt
confirmé. Le premier démarrage de lecture avait
échoué sur le dossier `secure_file_priv` par défaut.

Spec et Standards relisent `ed889a2` sur Codex2.
`/root/m3_recovery_entry_spec`
(`01a221f9-9100-7123-b82c-b15f1ee82c7d`) demande une
comparaison qui conserve le contenu des littéraux.
`/root/m3_mysql_principals_standards`
(`01a221ac-baed-7080-9196-6a345ad27951`) demande
de vérifier chaque part d’index avec sa position et
sa colonne au lieu de l’agréger. Astra garde le
writer de migration. Le test seul `afbaf1f` fixe
l’oracle lexical. ROOT qualifie le témoin puis le
correctif et les deux filtres du banc MySQL avant
de lancer la classification.

Le filtre `-p unleash-store --features mysql --lib
mysql::schema::v5::tests::mysql_expression_preserves_literal_bytes
-- --exact` échoue sur deux littéraux distincts à
`afbaf1f6be7df6c4ef5f15e8e6549a15f08d6c7e`.
Un cas, zéro ignoré, terminal 101. Le même test
passe sur `a24510c69ba9ac01d9706033727b52972158111e`,
un cas, zéro échec ni ignoré, terminal 0. Relevés
`docker-expression-witness-red.log` et
`docker-expression-witness-green.log`, exécution sans
serveur MySQL. Le contrôle des formes rapportées
par le serveur et la vérification des index restent
à qualifier dans le candidat de migration.

Sur `bc57c0a5481a763f5a81b24efab13fe9ee08b1a3`,
la règle lexicale passe. Le témoin V4→V5 passe sur
MySQL 8.4.13 TLS en 0,27 s, après refus d’une forme
d’index différente et reprise du DDL. Le témoin de
classement atteint son oracle et échoue en 0,16 s.
Après Ready, `held,released,held` reste observé.
Le seul changement attendu est `held` vers
`suspect` pour l’autorité courante. Les deux revues
lèvent les réserves de forme sur le même candidat.
Relevé `docker-v5-metadata-index-witnesses.log`.

ROOT confie le reclassement à l’écrivain existant.
Astra remet `a2c9491c9a2f5643fe9e0165dfb4075edb2c166f`.
Il ajoute un UPDATE transactionnel dans
`mysql/recovery.rs` après validation du démarrage
courant et avant `persist_transition`. Le témoin
et la définition du schéma sont inchangés.
ROOT reprend le checkout et contrôle le candidat
avec les dix tests MySQL du Store sur schémas neufs,
le test lexical, les migrations SQLite et les lints.

#### Migration V5 et reprise des baux intégrées à M3

`a2c9491` passe les dix cas de
`t_f002_mysql_create_project`, avec la feature
`mysql`, un schéma neuf par test et les filtres de
nom exact avec `-- --ignored --exact`. Les cas
couvrent V4→V5 après interruption et divergence,
l’exclusivité, la causalité du Ready, le rollback et
les fences conservés après réouverture. MySQL
8.4.13 TLS sur le loopback du banc Docker Linux
ARM64 hors réseau. Le test lexical passe et
`-p unleash-store --test t_f002_005_migrations
-- --test-threads=1` passe sept cas SQLite.
Total 18, aucun échec ou ignoré. Registre Cargo
verrouillé et hors ligne, Rust 1.94.1.

`8704b20` applique les cinq écarts Rustfmt.
Clippy strict refuse la longueur du test de migration.
`63eaef1f79509aef66277caa36580c01095ab0d7` extrait
deux lectures et assertions de progression dans le
même test, avec ordre préservé. ROOT rejoue
`t_f002_mysql_v4_lease_migration_resumes_after_committed_ddl`
sur cette version, un cas réussi, zéro ignoré,
0,27 s. Rustfmt `--all -- --check`, Clippy
`-p unleash-store --features mysql --lib
--test t_f002_mysql_create_project -- -D warnings`
et Rustdoc `-p unleash-store --features mysql
--no-deps --lib` avec `RUSTDOCFLAGS=-Dwarnings`
passent, terminal 0. Les autres tests gardent leurs
entrées pertinentes. Les deux revues acceptent la
structure et le classement.

ROOT fusionne sur
`goal/g0004-m3@b24aad94b01c087af85e9cdf776f7a79876fba36`,
arbre exact `7a7286ece3dca02e078c3a12a88cab5d3a32c858`,
checkout propre. La phase Store couvre la
migration et les baux de l’autorité courante. La
parité complète, l’activation du profil public et
la qualification sur un serveur distant restent
ouvertes.

Empreintes des relevés examinés pour la clôture.

- Rouge V4 `50fb711c2069d0a3bd79cafa3e0704c418f97802e571b978518ce86c07f4d025`.
- Catalogue MySQL `752daba2bad27456fb71153ae7987df15d97fe7645e44f77d8eb450c4d20e20c`.
- Migration et rouge métier `77103b7a62146dfd943f55baa6893499ae56045ee6df3b9c609822622071b02b`.
- Campagne de 18 cas `de8683b5b79e370ef83a93ad691f8705e2b9b69d12821507832ccab43ceda647`.
- Qualification finale `cf9d1cd7d12f612c8481c3870832f6c7505a50e52d8044dde72ab70b7412befa`.

Le checkout est rendu propre au GUI sur
`task/g0006-m5/gui-connection-port@9dc8bb3361627efb2ff2eccf0547cf0301739e8d`.
La branche `task/g0004-m3/mysql-recovery-leases`
est retirée après contrôle de son intégration.
ROOT constate l’absence du snapshot Docker
(16 736 256 octets alloués), de la fixture MySQL
(265 420 800 octets) et du pack accepté de douze
logs (37 888 octets). Les caches partagés restent
utilisés par les autres travaux.

#### Prochaine transition de reprise MySQL

Astra relit `b24aad9` et la reprise SQLite. Le
prochain lot doit classer `outcome_unknown` les
actions en cours de l’autorité courante, laisser
leurs montants réservés et journaliser chaque action
avant Ready avec la causalité du même démarrage.
Le témoin envisagé appelle
`MySqlProjectStore::finish_daemon_recovery` sur un
schéma TLS jetable, avec trois états en cours, un
témoin d’une autre autorité et une action déjà
classée. Un refus du seul append Ready doit annuler
les événements d’action, les états, les réserves et
le curseur. Après réussite et réouverture, le journal
et les comptes restent cohérents à la reprise
suivante. L’évolution du ledger doit conserver
l’unicité du Ready et les autres liens de causalité.
Lecture seule acquise. Aucun test ni candidat V6
pour cette tranche à ce stade.

ROOT réutilise le checkout GUI propre après avoir
préservé `gui-connection-port@9dc8bb3`. La branche
`task/g0004-m3/mysql-recovery-actions` part de
`b24aad9`. Astra `/root/m3_mysql_principals_spec`,
Codex2, `01a221ac-81e7-7560-a1bc-efca3c32883e`,
parent ROOT, écrit le seul témoin
`t_f002_mysql_recovery_classifies_actions_and_reservations_atomically`
dans le fichier de tests MySQL du Store. Il prépare
les oracles de rollback puis de réouverture et
laisse l’implémentation à la phase après le rouge.
ROOT prépare un schéma jetable TLS dans Docker et
conserve les preuves pendant ce lot. Le checkout
sera rendu au GUI après intégration.

ROOT transfère le témoin seul à
`b4ea274af2271849e56cf14ebe7a50ed85f8a1e6` et lance
`cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --test t_f002_mysql_create_project t_f002_mysql_recovery_classifies_actions_and_reservations_atomically -- --ignored --exact`
dans Docker Linux ARM64 isolé. Le schéma jetable
MySQL 8.4.13 TLS atteint l’assertion d’inventaire.
La V5 renvoie `[]` pour `actions`, `budget_accounts`
et `budget_reservations`, avant l’insertion des
lignes du scénario. Un échec attendu, zéro ignoré,
0,11 s, terminal 101. ROOT confirme l’arrêt de la
fixture. Relevé `docker-v5-actions-test-only.log`
dans le pack `f002-mysql-recovery-actions-20261128`.

Le même agent Astra et le même checkout reprennent
la migration V5→V6. La preuve requiert un passage
de l’inventaire et un rouge sur le classement métier
encore absent. La qualification doit préserver les
empreintes V4 et V5, la reprise après DDL et
l’unicité du Ready. ROOT exécute les essais Docker
sur le candidat figé.

Astra rend `2aef97b75e63c78e20777ab1e616e115dd3d8bba`,
parent `b4ea274`. La migration qualifie les tables
d’actions du plan de contrôle et leurs réservations.
Les origines d’invocation et de rejeu attendent
leurs relations. ROOT prépare la migration
interrompue sur un schéma jetable neuf et le
témoin des actions sur le schéma V5 de ce lot.
Les deux filtres utilisent la même fixture MySQL
8.4.13 TLS dans Docker hors réseau, limitée aux
deux schémas. Le test DDL doit passer et le test
des actions doit atteindre le rouge de classement.
Les revues Spec et Standards portent sur ce SHA.
Le classement métier reste délégué après ce rouge.

Sur `2aef97b`, le test de migration passe en 0,42 s.
Il vérifie la reprise après l’ALTER committé, le
refus du catalogue divergent, puis la qualification
V6, l’époque suivante et l’événement historique.
Le témoin d’actions dépasse l’inventaire des trois
tables et le rollback. Il échoue sur l’oracle métier
à la ligne 731, où les actions et les réservations
gardent leur état avant classement. Un cas exécuté
par filtre, zéro ignoré, terminal 101 attendu et
fixture arrêtée. Relevé
`docker-v6-migration-and-actions-red.log`.

Spec et Standards acceptent statiquement ce delta.
Les empreintes V4/V5 restent inchangées, la nouvelle
époque exige la qualification V6 et Ready reste
unique par parent. Standards relève la duplication
partielle du lecteur de métadonnées. ROOT conserve
ce point de maintenance ouvert pendant le raccord.

Astra reprend sur le même checkout et le même SHA.
Le writer doit classer les actions et réserves de
l’autorité courante dans la transaction de Ready.
Chaque action a un événement de reprise, les comptes
gardent leurs montants et le rejeu ne duplique rien.
Le lecteur doit résoudre le même parent durable.
ROOT qualifiera le rollback, la réouverture et les
régressions MySQL avant composition avec F006.

#### Raccord de clôture F008 préparé

Sol `/root/m2_spec_c2` (`01a21c2a-e822-7c70-a349-d4963e1debe1`,
parent ROOT, Codex2) vérifie les points d’entrée sur
`2ab97c5`. Le cycle worker retient les octets et
journalise la fermeture du canal. Ce chemin conserve
le bail et la capacité. La primitive du Harness agrége
des résultats déjà évalués, et le lecteur Store actuel
échoue sur le candidat avant de relire le profil.
Le raccord exige une demande de clôture liée à la
tentative et une lecture de la règle épinglée même si
la preuve a disparu. Le témoin prévu retient la
politique `on_unknown:block`, purge la seule preuve et
attend `Unknown`, `NeedEvidence` et la réservation
maintenue. Le point de déclenchement et le port de
rétention de fixture restent à confirmer.

Sol confirme la frontière de la machine d’états.
La fin métier de la tentative courante fournit les
preuves de l’étape. L’EOF ou le code du processus
conduisent aujourd’hui à `InvocationReconciling` et
conservent le bail. `BodyClosed` intervient après la
réussite du body pour `success_when`. La prochaine
tranche relie le résultat terminal de l’exécuteur au
lecteur privé versionné et au writer. Le témoin doit
couvrir la réconciliation après simple EOF, la seule
fin métier corrélée à la tentative et au fence, et son
rejeu au même curseur après réouverture. La preuve
de clôture F008 dépend de ce producteur.

ROOT reprend Sol `/root/m2_spec_c2` sur
`01a21c2a-e822-7c70-a349-d4963e1debe1`, parent ROOT,
Codex2. La lecture est épinglée à `b24aad9`. La
remise doit identifier le plus petit trajet réel
qui produit un état métier durable, y compris un
échec explicitement produit, et le prérequis du
contrat s’il faut une nouvelle version. Aucun
changement ni test n’est délégué sur cette lecture.

La revue de `b24aad9` suit le binaire Rust, le
contrôleur et les transports disponibles. Le worker
V3 accuse réception du permis et attend la fermeture
du canal. Les transports actuels appartiennent aux
sondes de fournisseur du plan de contrôle. Aucun
des chemins relus ne produit la fin métier d’une
tâche. L’intégration M2 ne fournit pas à elle seule
ce producteur. Le raccord exige un port d’exécution
et une remise privée versionnée liée à l’activation,
au fence et aux preuves. ROOT préserve le verdict
inconnu pour un simple EOF ou un objet de forme
valide. Le parcours déterministe `fail` racine v1.1
dispose déjà de sa qualification séparée sur
`48a77ae` depuis le socket.

#### Réutilisation du catalogue non vide sur le socket

Pendant le travail MySQL, ROOT réutilise le checkout
M7 propre et préserve sa branche à `d184e1b2`. La
branche `task/g0004-m3/f006-pinned-catalogue-ipc`
part de `b24aad9`. Sol `/root/m3_recovery_entry_spec`,
`01a221f9-9100-7123-b82c-b15f1ee82c7d`, parent ROOT
sur Codex2, écrit seulement le témoin IPC F006 dans
`t_f006_workflow_draft_ipc.rs`. Le deuxième rapport
du même brouillon et de la même révision reçoit la
référence explicite au catalogue non vide après un
redémarrage. Le résultat attendu conserve le digest
du manifeste, les versions épinglées, les bornes et
les octets normalisés. Le premier rapport et le
témoin de publication restent vérifiables.

ROOT réserve le filtre exact du scénario nominal et
le pack `f006-pinned-catalogue-20261128`. Le prévol
Docker est réussi. Une comparaison Git confirme
l’identité des fichiers du renderer de `b24aad9`
et de `1f3f7b6`, dont le banc contient le bundle.

Sol remet `8c77a67e0e40075c1154536ca9e1c15827d4c3c3`
avec le seul delta de test et l’arbre de travail
propre. ROOT vérifie les trois empreintes du
bundle dans ce transfert. Le premier lancement
s’arrête avant compilation, car l’index Cargo hors
ligne par défaut ne contient pas `sqlx`. ROOT
réutilise la source hors ligne verrouillée de F002
et relance le même filtre. Spec et Standards
relisent le candidat exact en parallèle. ROOT rendra
le checkout à M7 et retirera les ressources acceptées.

Le filtre exact passe, un cas et zéro échec ou
ignoré. La suite du même binaire de test rend
9 réussites en 2,88 s, zéro échec ou ignoré.
Linux ARM64 en Docker hors réseau, Rust 1.94.1.
Rustfmt daemon et Clippy strict passent sur ce SHA.

```sh
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-daemon --test t_f006_workflow_draft_ipc -- --test-threads=1
cargo +1.94.1 clippy --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-daemon --test t_f006_workflow_draft_ipc -- -D warnings
```

Spec et Standards donnent leur accord sur le delta.
Le daemon redémarre sur la même lignée à l’époque
suivante, et le reçu engage un deuxième rapport.
Les trois pins et les octets demeurent identiques.
Le témoin nominal garde le registre applicable
stable. Le refus avec pin révoqué et homonyme
éligible garde la preuve distincte de `19f74b6`.

ROOT intègre `8c77a67e0e40075c1154536ca9e1c15827d4c3c3`
en avance rapide sur `goal/g0004-m3`. Le checkout
de la branche est propre et l’arbre relu est
`ab96e403c4560c8a7bf943bdf2a093255985c769`.
Les deux relevés acceptés ont les empreintes
`a2a70a2a8497839e4d169ad0c110e1695c9da21b1d8f7fbaca70a20944f44674`
et `b25a7870f11aeb99d31f8d6c6f1984d65ab9e728d3d881ac85b64cf7018abd25`.

ROOT rend le checkout propre à M7 sur
`task/g0008-m7/source-license-spdx@d184e1b2`. La
branche de tâche F006 est retirée et son absence
est vérifiée. Le snapshot Docker de 18 764 Kio et
les trois journaux de 9 216 octets alloués sont
retirés. Le bundle de référence reste au banc.

### 28 novembre — Qualification du classement MySQL V6

Astra `/root/m3_mysql_principals_spec`
(`01a221ac-81e7-7560-a1bc-efca3c32883e`, parent ROOT,
Codex2) remet `62b6ebbacf12eee2d427ad241236ac2338908cea`.
Le writer classe les actions interrompues et leurs
réserves dans la transaction de fin de reprise.
La lecture rattache les faits à leur début de reprise.

Onze essais réussissent sur onze schémas jetables
MySQL 8.4.13 TLS. Le dernier qualifie le classement,
l’annulation de toute la transaction si le dernier
événement échoue et l’absence de doublons après la
reprise suivante. Sept migrations SQLite et un test
unitaire du décodeur passent. Clippy et rustdoc stricts
passent. Rustfmt signale cinq fichiers.
Linux ARM64, Docker hors réseau, Rust 1.94.1.
Relevés du pack `f002-mysql-recovery-actions-20261128`
`docker-v6-classification-all-mysql.log` (terminal 0,
fixture arrêtée) et
`docker-v6-classification-lints-and-sqlite.log`
(terminal 1 pour le formatage).

Spec `/root/m2_spec_c2` (`01a21c2a-e822-7c70-a349-d4963e1debe1`)
valide l’atomicité et le rattachement aux reprises.
Standards `/root/m2_standards_c2` (`01a21c2b-227f-70a1-85b8-03c8874e1fc2`)
relève une divergence. Une page qui commence après le
début de reprise omet de vérifier l’horodatage SQL du
parent, alors que la lecture directe le vérifie.
Le coût des requêtes par action reste à mesurer.

ROOT réaffecte le témoin borné à Astra sur
`task/g0004-m3/mysql-recovery-actions` dans
`.claude/worktrees/g0006-m5-gui-socle`. Il prépare
uniquement le test
`t_f002_mysql_read_events_rejects_recovery_child_with_divergent_parent_time`
dans `t_f002_mysql_create_project.rs`. Le Store crée
les événements. Une seule colonne de la fixture
jetable est ensuite modifiée. Lire la page enfant
seule doit rendre `InvariantViolation`. ROOT exécute
le filtre exact dans le même banc et applique
Rustfmt avant la qualification du correctif.

Astra livre le témoin seul sur `6597857b462ce27b539fa1bf88a83a9d34a57f0e`.
Dans Docker, la relecture retourne `Ok(Events)` à
la ligne 1700 alors que le test attend
`InvariantViolation`. Un seul cas, un échec attendu,
zéro ignoré, 0,20 s, terminal 101. La fixture TLS
est arrêtée. Relevé `docker-v6-parent-time-red.log`.
Le filtre utilise la feature Cargo `mysql`.
Le même Astra corrige uniquement `mysql/projection.rs`
sur ce SHA. ROOT réserve la requalification du
témoin et des onze autres cas sur schémas neufs.

Le correctif `c0d7e1a` applique le même contrôle de
date aux deux lectures. ROOT applique Rustfmt depuis
Docker sur les cinq fichiers et vérifie le transfert
dans `219c58d48a11f58999277305fe1bbc087ee8a6d3`.
Standards lève son refus. Le témoin et les autres
contrôles de la lignée restent en place.

Douze cas MySQL passent sur douze schémas
jetables MySQL 8.4.13 TLS. Le nouveau témoin passe
en 0,19 s. L’unitaire de projection et les sept
migrations SQLite passent, ainsi que Rustfmt, Clippy
et rustdoc stricts. Zéro échec ni ignoré dans les
cas ciblés. Linux ARM64 dans Docker hors réseau,
Rust 1.94.1, terminal 0 et fixture arrêtée.
Relevé `docker-v6-parent-time-and-regressions.log`.
ROOT vérifie que l’arbre de fusion avec `8c77a67`
diffère du candidat sur le seul témoin IPC F006,
qui garde ses octets déjà qualifiés.

ROOT intègre en `0b3ce82e90b285270f03cea34608ab07525827fd`
dans `goal/g0004-m3`. Arbre vérifié
`21a67a8d616755c8f9088dcdb8217996dc969671`,
parents `8c77a67` et `219c58d`, checkout propre.
La première diff garantit que le témoin F006 est
le seul delta du candidat qualifié.

Recette de qualification. Source du SHA intégrée
au banc, Cargo verrouillé hors ligne, fixture MySQL
8.4.13 TLS sur loopback, un schéma vierge et son
compte de fixture par filtre, `UNLEASH_TEST_MYSQL_URL`
et `UNLEASH_TEST_MYSQL_CA` réservés à ces essais.
Exécuter les douze filtres de la suite, un par
schéma, puis arrêter la fixture.

```sh
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --test t_f002_mysql_create_project <filtre-exact> -- --exact --include-ignored
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --lib mysql::projection::tests::action_history_checks_digest_identity_and_parent_lineage -- --exact
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --test t_f002_005_migrations -- --test-threads=1
cargo +1.94.1 fmt -p unleash-store -- --check
cargo +1.94.1 clippy --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --lib --test t_f002_mysql_create_project --test t_f002_005_migrations -- -D warnings
RUSTDOCFLAGS='-D warnings' cargo +1.94.1 doc --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --no-deps
```

Empreintes des relevés acceptés, dans l’ordre de la
campagne finale, du rouge horodatage et de la
migration interrompue avec rouge de classement.
`849bec92386bc24bcf00700fcf73438888bec7fb47a726d465ae6a6262216ba7`,
`3fa4a6d64681b87d1841ae62adf38a60833c4f4e855b8c23e5e9badf428b8757`,
`980e672168e1a69c9ac67d49b82e335eaae5948c8cb8057df55f5a6a2aa5ab22`.
Les limites restent les origines d’action non
raccordées, les parcours du Store à qualifier en
parité, le coût du lot et le profil distant.

ROOT rend le checkout GUI de M5 propre à sa branche
sur `9dc8bb3`. Il retire et vérifie l’absence de
`task/g0004-m3/mysql-recovery-actions`. Les sept
fichiers temporaires du pack sont retirés après
compaction des preuves (84 992 octets alloués).
Dans Docker, les six snapshots du lot et la fixture
MySQL arrêtée sont retirés après vérification de
leurs marqueurs et de l’absence de pid et socket.
Les sept chemins mesuraient 1 588 732 Kio alloués.

### 28 novembre — Lecture de la liste des projets MySQL

Le Store MySQL expose la lecture d’un projet mais
pas la liste utilisée par Overview. SQLite classe
par date de création, puis identifiant, et associe
le curseur lu dans le même snapshot. ROOT emprunte
le checkout GUI de M5 et garde sa branche à
`9dc8bb3`. Le lot part de `0b3ce82` sur
`task/g0004-m3/mysql-list-projects`. Astra 6.2 Max
`/root/m3_mysql_principals_spec`
(`01a221ac-81e7-7560-a1bc-efca3c32883e`, parent
ROOT, Codex2) prend l’écriture exclusive.

Le témoin `6cb90318d5f4a9d072785c0c2e3a57f22bbd6eed`
appelle la liste vide, crée deux projets via le writer,
rouvre le Store et vérifie fiches, ordre et curseur.
La compilation Docker répond E0599 aux deux appels
du port attendu et un diagnostic d’inférence associé.
Terminal 101 attendu, aucun cas exécuté à cette étape.
L’empreinte du relevé du rouge figure dans la
qualification ci-dessous.

ROOT prépare de nouveau MySQL 8.4.13, à partir des
couches officielles vérifiées déjà disponibles.
Le serveur restera sur loopback dans Docker hors
réseau, avec certificat local et schémas jetables.
L’initialisation termine avec le serveur arrêté.
Astra ajoute le port et la projection sur deux
fichiers. Le nouveau témoin et les douze précédents
seront rejoués sur treize schémas neufs.

Le candidat `c31a8cb1473feb6ea0b05cf7ed6a217d9d1a453b`
est propre et le premier écrivain a libéré le
checkout. `git diff --check HEAD^ HEAD` rend 0.
Spec et Standards reprennent la lecture sur ce SHA.
ROOT transfère ce commit au banc Docker hors réseau
pour vérifier les treize cas TLS et les régressions
SQLite.

#### Qualification et intégration de la liste

Les deux revues statiques sur `c31a8cb` confirment
le snapshot `REPEATABLE READ`, l’ordre commun avec
SQLite et la préservation de `GetProject`. Elles
demandent un témoin qui force les dates égales.
Le Store conserve les champs des trois projets
après réouverture. Astra renforce uniquement le
témoin sur `a685771c2b53099be9b22aa65a72b03ddde6462d`.
La fixture fixe deux dates égales et une plus
ancienne avec le plus grand identifiant. La
seconde lecture rend `Bravo`, `Alpha`, `Zulu`,
avec le même curseur.

Le 28 novembre ROOT relève dans Docker Linux
ARM64 hors réseau, Rust 1.94.1 et MySQL 8.4.13
TLS sur loopback, treize cas MySQL et sept
migrations SQLite réussis sur `c31a8cb`, zéro
échec et zéro ignoré dans les sélections. Rustfmt,
Clippy lib et rustdoc passent. Le premier essai
TLS s’arrête avant les tests parce que le générateur
de mot de passe pointe vers un binaire absent. Le
banc adopte le générateur `secrets` de Python,
vérifie l’arrêt et relance avec des schémas neufs.
Sur `a685771`, qui ne change que le témoin, la
version renforcée réussit puis le serveur s’arrête,
Rustfmt et Clippy ciblé rendent 0. ROOT intègre
en `5f754e91636aa3ae8708e0f89a579f8453513a3e`,
arbre exact `98d77ae0f4bae2fc3381867d5de80a417131e774`.

La reproduction utilise `t_f002_mysql_create_project`
avec un schéma TLS jetable par cas, et
`t_f002_005_migrations` dans Docker. Le nouveau
cas exact est `t_f002_mysql_lists_projects_in_one_snapshot_after_reopen`.

```sh
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --test t_f002_mysql_create_project <cas> -- --ignored --exact
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --test t_f002_005_migrations -- --test-threads=1
cargo +1.94.1 fmt -p unleash-store -- --check
cargo +1.94.1 clippy --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --lib --test t_f002_mysql_create_project -- -D warnings
RUSTDOCFLAGS='-D warnings' cargo +1.94.1 doc --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --features mysql --no-deps
```

Empreintes des logs examinés, rouge de compilation,
contrôles lib, campagne TLS et témoin final.
`36a5cd5c6ae76a3cb3fbb741a5402481be99f98a38b9b6a5cbd182151cba7ac1`,
`25b038df00f59a658bd348725290333644f35708486b024ef52934f420f538fe`,
`7b63eb7db81f40e7741b5445c19c6d69a1edcf81dfd5a5a6ed12888a7b02df96`,
`cd7f2dc1f71b9930002633ea5be891c7568a2a0ebc4e271fb5e8860414e9fa31`.

`/root/m3_recovery_entry_standards` identifie
le prochain raccord dans sa revue en lecture seule
sur `0b3ce82`. Un démarrage privé MySQL doit
atteindre `DaemonReady`, puis `Hello` et
`ListProjects` doivent observer le même flux avec
la liste et le curseur. `GetStateSnapshot` pour
l’Overview demande une projection plus large. Le
profil configurable et le serveur distant restent
à qualifier.

ROOT a rendu le checkout GUI à `9dc8bb3`, propre,
supprimé `task/g0004-m3/mysql-list-projects` et
vérifié sa disparition dans Git. Les cinq logs
examinés sont compactés ici et retirés (19 456
octets alloués). Le banc a retiré les trois
snapshots vérifiés par leur SHA et la fixture
TLS arrêtée. Les quatre chemins totalisaient
324 636 Kio alloués dans Docker avant retrait.

#### Premier témoin socket MySQL

ROOT emprunte de nouveau le checkout GUI propre
et conserve sa branche à `9dc8bb3`. La nouvelle
branche `task/g0004-m3/mysql-socket-list-projects`
part de `5f754e9`. Le même Astra
`/root/m3_mysql_principals_spec` écrit seulement
le premier témoin dans `mysql_recovery_entry_tests.rs`.
La fixture crée un projet réel dans son schéma TLS,
attend l’entrée `Ready`, puis vérifie `Hello` et
`ListProjects`, la lignée et le watermark du
journal. ROOT relève le rouge puis qualifie le
raccord dans Docker. Le démarrage destiné à
l’opérateur garde sa qualification propre.

Astra livre le témoin seul sur `575ba250b2ff3ca89b449af657809fa299997fca`,
checkout propre, `git diff --check` à 0. Docker
Linux ARM64, Rust 1.94.1 et feature mysql atteignent
le point de démarrage privé absent. E0599 et E0282
lié, aucun test exécuté et terminal 101. Relevé
`docker-mysql-socket-red.log`. Astra reprend les
ports du daemon avec une seule autorité et le même
socket. La configuration publique garde ses preuves.

Sur `608986e21c584e293c688fc433ad43020832640f`,
Docker Linux ARM64 et MySQL 8.4 TLS de fixture
qualifient `Hello`, `ListProjects` et le curseur de
`Ready`, la reprise et le refus d’une collision de
principaux. Les trois cas MySQL et les deux cas
SQLite `startup_ownership_tests` réussissent, zéro
échec ou ignoré. Rustfmt relève des écarts et arrête
le script avant Clippy, terminal 1. MySQL de fixture
est arrêté. Relevé `docker-mysql-socket-and-recovery.log`
dans `.claude/evidence/g0004-m3/f002-mysql-socket-list-20261128/`.

Spec donne GO sur l’identité IPC et la lecture dans
un même snapshot. Standards relève une attente des
connexions hors du budget d’arrêt. Astra 6.2 Max
`/root/m3_mysql_principals_spec`
(`01a221ac-81e7-7560-a1bc-efca3c32883e`, parent
ROOT, Codex2) reprend le seul témoin d’échéance sur
le checkout GUI et la même branche, base `608986e`.
Attendus du témoin: réponse bornée, verrou détenu
pendant le nettoyage, puis fermeture et libération
lorsque l’attente se termine. ROOT exécute le test
dans Docker avant le correctif et relira les lints.

Astra rend le témoin seul `00225e9671b48d617f3d5b30aea0af9f5156ad36`
et libère le checkout. `git diff --check` rend 0.
Le cas met une liste en attente et exige une réponse
au budget de 40 ms avant le garde-fou de 500 ms.
Le nettoyage doit conserver les deux verrous tant
que la lecture est en cours, puis rendre un rapport
de fin et libérer les ressources. ROOT lance le cas
`t_f002_mysql_shutdown_bounds_queued_list_and_retains_authority`
sur un schéma MySQL TLS jetable distinct.

Ce seul cas échoue sur `00225e9` avec le diagnostic
`shutdown did not report its deadline while ListProjects was queued`.
Docker observe l’arrêt du serveur de fixture, zéro ignoré,
terminal 101. Relevé `docker-mysql-socket-shutdown-red.log`.
Le même Astra implémente la conservation du nettoyage et
l’échéance commune sur la branche réservée. ROOT vérifiera
la libération finale et le maintien des trois cas MySQL et
des deux cas SQLite.

Sur `ed4ec33b9497da0da839eec491591b89cbedc87b`
formaté dans le banc, Docker retrouve les trois cas
TLS nominaux. Le quatrième atteint le rapport final
et observe encore le verrou MySQL en lecture juste
après ce rapport, `Some(19)` au lieu de `None`.
Le cas échoue, terminal 101, fixture arrêtée.
Les cas SQLite et Clippy suivent la sélection TLS
et restent non exécutés sur ce passage.
Relevé `docker-mysql-socket-shutdown-qualified.log`.

La revue Standards confirme l’échéance commune et
identifie une sortie avant le retrait du socket sur
erreur de jonction. Les connexions restantes et
l’état MySQL doivent rester au même propriétaire.
Le même Astra prépare le témoin avec deux connexions
synthétiques. Une est terminée avec erreur, une autre
attend le canal de test. La disposition et la relève
se prouvent après libération de la seconde. Le port
de fermeture de session devra aussi confirmer la
libération du verrou dans MySQL avant tout rapport de fin.

Astra livre le seul témoin de jonction à
`755d018f79bf6ee8285ff5decf2a26c32a77b321`.
Docker TLS exécute
`t_f002_mysql_shutdown_joins_remaining_connection_after_join_error`
sur un schéma jetable et reproduit « shutdown returned
after a failed join while another IPC connection was
still active ». Un échec, zéro ignoré, terminal 101,
fixture arrêtée. Relevé `docker-mysql-socket-join-red.log`.
L’auteur reprend les deux corrections, fin des connexions
avant retrait de l’endpoint et libération confirmée dans
la session avant le rapport. Les deux témoins sont à rejouer.

Astra remet `6d95ede01e0eabf1646f5cba27eb8382c50f7eca`
sur `755d018`, checkout propre. Le delta touche le coordinateur
du daemon et la fermeture du Store. Le propriétaire attend toutes
les connexions, retire l’endpoint, confirme la libération dans
la session MySQL, puis restitue le verrou OS. Les deux témoins
sont inchangés. ROOT réaffecte les contre-revues en lecture seule
à `/root/m3_mysql_principals_standards` et `/root/m2_spec_c2`.
Les trois cas nominaux TLS, les deux régressions, les tests
SQLite et les lints restent à exécuter sur ce candidat.

La contre-revue Standards rend GO statique sur `6d95ede`.
Le coordinateur conserve le propriétaire et les tâches après une
jonction en erreur. La fermeture SQL confirme la libération nommée,
puis le daemon restitue son verrou local. `git diff --check` passe.
La contre-revue Spec et les essais Docker gardent leurs résultats
propres.

La contre-revue Spec rend GO statique sur le même SHA. Le délai
borne le retour, le coordinateur poursuit la fermeture des deux
connexions et le rapport final suit la confirmation MySQL. Le
rapport structuré `Unknown` du contrôleur reste distinct d’une
fermeture sans confirmation. ROOT lance ensuite cinq cas de fixture
TLS dans Docker sur l’arbre exact de `6d95ede`, sans formatage
préalable, suivis des cas SQLite et des lints si la fixture passe.

Sur l’arbre exact `6d95ede`, cinq essais TLS et deux SQLite
passent, zéro ignoré. L’arrêt après un délai puis la jonction en
erreur passent chacun avec vérification de la libération MySQL.
La fixture TLS est arrêtée. Rustfmt demande sept ajustements dans
`mysql_startup.rs`, `shutdown_tests.rs` et `ipc.rs`. Clippy strict
du daemon avec `mysql` signale 30 diagnostics, notamment des accès
indexés de la fixture worker et des attentes de lint inutilisées.
Le passage termine 101. Relevé
`docker-mysql-socket-shutdown-final-candidate.log`.
Le même agent reprend les diagnostics Clippy dans les quatre
fichiers concernés. ROOT prend en charge le formatage dans Docker.

Astra livre les lints sur `cada72ad198998892c4b549c8ffd5299e333ad0c`.
Les tests du worker et d’affectation réutilisent la même fixture
Store. Les accès JSON sont contrôlés et les attentes Clippy inutiles
sont retirées. Standards confirme les assertions et les deux
régressions de fermeture inchangées. Qualification Docker à refaire
sur ce candidat.

#### Entrée MySQL privée intégrée à M3

ROOT compose `cada72a` avec `fc86343` sur `b054587c5ffcfe48cba720431e1225c9ff28cbc5`.
Les deltas depuis `5f754e9` touchent des chemins distincts.
Rustfmt ajuste quatre fichiers. Linux ARM64, Rust 1.94.1,
MySQL 8.4 local sous TLS et schémas jetables. Cinq essais MySQL
passent (`ListProjects`, reprise sur la même base, exclusivité,
lecture en attente pendant l’arrêt et attente des connexions après
erreur de jonction). Deux cas SQLite de propriété passent, avec
cinq cas de préparation du worker et quatre d’affectation. Dans
le même passage, `cargo fmt -p unleash-daemon -p unleash-store -- --check`
et `cargo clippy --locked --offline -p unleash-daemon --features mysql --lib --tests -- -D warnings`
terminent à zéro. Les essais utilisent `cargo test --locked --offline
-p unleash-daemon --features mysql --lib`, avec leurs filtres,
la configuration de source locale et l’isolement de fixture. Zéro
échec, zéro ignoré, serveur de fixture arrêté. Empreinte du relevé
examiné `b60c40d92a37d0cc84c9509593a4a5c0636deec1be4450d20684a19fff26d794`.

Après vérification des quatre empreintes du diff de formatage,
ROOT intègre le candidat `848a2a2d81166cb38f80b91d28f9b82be6ffb3a9`
sur `b9f20ac2e9968a08991d65534c04e8d1d75e098b`, arbre identique
`add2b62236a06fa60798a49e683916776b9d6f4d`. Le parcours couvre
le socket privé, ses lectures, sa reprise et sa fermeture sous
TLS local. La sélection publique de MySQL et le serveur distant
gardent leurs preuves de parité. Prochain cas `CreateProject`
avec reçu relu après perte de réponse et redémarrage.

`task/g0004-m3/mysql-socket-list-projects` est supprimée et
sa ref absente. ROOT réaffecte le même checkout propre au lot
`task/g0004-m3/mysql-create-project-recovery` depuis `b9f20ac`,
en conservant la branche GUI `9dc8bb3`. Les huit fichiers du
lot sont retirés après transcription (79 872 octets alloués),
ainsi que les sept copies Docker exactes (132 148 Kio alloués).
Les noms de relevés précédents décrivent les contrôles historiques.
La fixture TLS est arrêtée et reste disponible pour le prochain
essai de ROOT. L’appui courant relira les besoins après ce témoin.

Astra `/root/m3_mysql_principals_spec`
(`01a221ac-81e7-7560-a1bc-efca3c32883e`, parent ROOT, Codex2)
écrit le premier témoin sur la nouvelle branche. Il déclenche la
perte de la seule réponse après `CreateProject`, puis exige le même
reçu après réouverture et rejeu, le projet en révision 1 et un seul
`ProjectCreated`. ROOT exécute la fixture locale sous
`.claude/evidence/g0004-m3/f002-mysql-create-recovery-20261128/`.

Spec cartographie le prochain témoin d’ADR-21. Le port
de création depuis le socket manque encore. Le futur
test doit déclencher la coupure de réponse après le commit,
rouvrir la même base, vérifier le même reçu et le projet
et retrouver un événement `ProjectCreated`. Les ports de
lecture et d’abonnement MySQL à ce parcours restent ouverts.

### 28 novembre — Premier exécuteur local épinglé

Astra 6.2 Max `/root/m2_admission_compatibility`
(`01a221ef-353f-74a3-a089-1e84e2217f15`, parent
ROOT, Codex2) relit `0b3ce82`. Le bundle v1 contient
instructions, schémas et contrat mais aucune
fonction de transformation. Une action v1.1
est une feuille différente et ne remplace pas une
tâche publiée.

ROOT retient pour le candidat un descripteur fermé
dans un bundle de nouvelle version, lié au hash du
pin. Le premier opérateur Rust calcule le SHA-256
du JSON canonique des entrées de la tâche. Un
permis privé V4 éventuel porte cette version.
Le témoin doit relire le résultat produit par le vrai
code du worker avec la même tentative et le même
fence. Aucun résultat n’est attribué au seul ACK,
à l’EOF ou à la conformité de la forme. Le verdict
durable nécessite aussi la preuve de fin et les
règles épinglées. ROOT enregistre séparément
l’exécution et la clôture.

Le même Astra prend l’écriture du seul fichier de
témoin du worker sur `task/g0004-m3/worker-native-completion`,
base `0b3ce82`, dans le checkout M7 emprunté.
La branche d’origine M7 est préservée à `d184e1b`.
Le test attend Ready, Activated et un résultat JSON
calculé sur l’entrée fixe, avec le digest attendu
indépendant et la liaison de la tentative. ROOT
exécutera ce seul témoin dans Docker avant de
confier l’implémentation puis rendra le checkout
après la qualification.

`3c2b084b80adcbb53c0b73caa86c59e8c1df5759`
compile et échoue sur le refus attendu du permis
V4 avant le calcul. Un cas rouge, quatre filtrés,
zéro ignoré et terminal 101. Le même Astra
implémente l’opérateur fermé et l’émission dans
le worker. La sélection dans le daemon et
l’engagement durable gardent leurs tests propres.

Astra remet `a24c9b0b8def424a90c853f61f9f92c967b5e39b`,
trois modules du worker modifiés, checkout libéré.
`git diff --check` réussit. La validation des
pins précède l’activation. Le candidat produit
une seule trame avec le résultat canonique.
ROOT prépare les cinq cas du worker et les
contrôles Rust sur ce SHA.

Docker Linux ARM64 hors réseau, Rust 1.94.1,
exécute les deux suites de `unleash-agent-worker`.
Cinq cas de bootstrap et cinq de skill passent,
dont le passage au vert du résultat V4. Zéro échec,
zéro ignoré. Rustfmt, Clippy tous targets et
rustdoc avec avertissements bloquants passent,
terminal 0.
La revue Spec donne GO sur le périmètre privé.
Le prochain raccord doit construire le permis V4
côté daemon puis relier sa sortie à l’engagement
de la tentative et au verdict F008.

Standards relève le constructeur public du permis
encore limité à V3 et le catalogue de compétences
qui accepte v1. Ces deux raccords restent à faire.
Le même Astra reprend le seul témoin négatif V4.
Une version d’opérateur inconnue avec un pin
cohérent rend Ready, puis un refus sans résultat.
ROOT qualifiera sa suite avant composition.

Le témoin `209cafcc4d7c991b97f787a4152c661bb808f6ef`
ajoute la version 2 inconnue de `json_sha256` et
un pin exact. Il observe uniquement Ready. Spec
confirme les entrées de production de `a24c9b0`
et Standards ferme son écart sur `209cafc`.
Docker Linux ARM64 exécute onze cas, cinq de
bootstrap et six de livraison. Zéro échec et zéro
ignoré. Rustfmt et Clippy réussissent, terminal 0
sur ce SHA.

ROOT compose `a805b6a446814766aaa7752b30620c121b2e0ee9`,
parents `5f754e9` et `209cafc`, arbre
`8168448cb57c4e291621e32aad2d6a6efbeeb287`.
Le diff confirme que le worker est identique au
candidat et le Store à son parent MySQL.

#### Producteur privé qualifié en composition

ROOT vérifie `a805b6a` dans Docker Linux ARM64
sans réseau, Rust 1.94.1. Onze cas worker et
quatre cas daemon passent, dont l’émission de
permis V2 et V3 et la rétention de sortie V3.
Zéro échec ou ignoré. Rustfmt et Clippy des
bibliothèques passent, terminal 0. Les trois
empreintes du renderer sont identiques avant et
après transfert et ses sources correspondent
au même arbre. Les deux revues donnent GO à la
tranche privée d’émission.

```sh
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-agent-worker
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-daemon --lib worker_launch::tests::t_f005_001 -- --test-threads=1
cargo +1.94.1 fmt -p unleash-agent-worker -p unleash-daemon -- --check
cargo +1.94.1 clippy --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-agent-worker -p unleash-daemon --lib -- -D warnings
```

Empreintes des quatre relevés examinés, rouge,
positif, rejet, puis composition.
`7e74847319444244f96a0786a8ec1a291c5cecddbd7d3ecbd1da663167c36f65`,
`47619b3ece5507d552fba4597364d55d74aad91c3fa761cf52ff901a1229f839`,
`1ff1426eb59ad26d170b315b499b328cfa87b9ae79b8b9e4f2ec9a8753c59a01`,
`4cbbef69f99c842bb36ce1a1a96f7f2f2afb43bc1f3dff5c8b6c354a45f8df31`.

Spec identifie quatre portes v1 dans le catalogue,
le compilateur, la publication et le plan Store.
Le prochain témoin utilise les commandes du
daemon pour valider, publier et relire un skill v2
lié à ses octets exacts. La sélection du permis
avant l’activation doit ensuite conserver la
sortie du binaire livré sous la tentative exacte.
Le résultat et le verdict F008 engagés après la
vraie fin du processus permettent alors de prouver
la terminaison du Run et une seule libération.
La planification automatique après `AssignTask`
attend encore le producteur du bundle et son appel
à la durée de vie du daemon.

ROOT a rendu le checkout M7 à `d184e1b`, vérifié son
état propre et supprimé la branche de tâche
`task/g0004-m3/worker-native-completion`. Les quatre
logs examinés et résumés ici ont été retirés (17 408
octets alloués). Dans le banc, les quatre snapshots
de source ont été retirés (68 092 Kio alloués).

#### Publication du skill natif

ROOT réemprunte le checkout propre
`.claude/worktrees/g0008-m7-source-license-spdx`.
Astra 6.2 Max `/root/m2_admission_compatibility`
(`01a221ef-353f-74a3-a089-1e84e2217f15`, parent
ROOT, Codex2) écrit le seul témoin de publication sur
`task/g0004-m3/native-skill-publication`, base `a805b6a`.
Le témoin utilise `t_f006_publish_workflow_ipc.rs` et
vérifie validation, publication et pins après lecture
ou création du run. ROOT relève le premier échec de
contrat puis qualifiera le raccord dans Docker.

Sur `5e298ef9a8f36bdc1d1a075a4dc9b4d5857f6008`,
Docker Linux ARM64 hors réseau, Rust 1.94.1,
exécute `t_f006_009_publishes_a_workflow_with_a_pinned_native_skill`
dans `t_f006_publish_workflow_ipc`. Le seul cas
échoue à `ValidateWorkflowDraft`, `ContractViolation`
et `EvidenceUnavailable` pour le skill du registre.
Sept cas filtrés, zéro ignoré, terminal 101.
Relevé `docker-native-skill-publication-red-test.log`.
Le premier appel au banc avait une durée mal formée
et n’avait exécuté aucun test.

Le même Astra corrige les lecteurs de validation,
compilation, publication et plan épinglé. ROOT gardera
ouverte la sélection du permis. La revue Spec lit en
parallèle les consommateurs du schéma du skill.

Le candidat `495a7f94bf136f6ccd636b175e91dc886ca5bd5d`
réutilise un contrôle fermé du Domain dans le daemon,
le compilateur et les deux lecteurs Store. Il ajoute au
témoin positif le refus d’une version d’opérateur non
prise en charge dans un bundle correctement épinglé.
La lecture statique conserve la barrière de `StartRun`.
L’écrivain a libéré le checkout propre. ROOT lance les
suites F006 publication, normalisation et plan F005,
puis les contrôles Rust sur le candidat dans Docker.
Les revues indépendantes relisent ce SHA. Le schéma v2
du dossier reste à formaliser avec un exemple validé.

Sur `495a7f9`, en Docker Linux ARM64 hors réseau, Rust
1.94.1, `t_f006_publish_workflow_ipc` passe 9 cas,
`t_f006_007_compiler_normalizes_merge_only` en passe 8,
et `t_f005_run_plan` en passe 13. Zéro échec ou ignoré.
Clippy strict des quatre crates et des trois suites passe.
Rustfmt demande un retour à la ligne dans le témoin IPC,
seul motif du terminal 1. Relevé
`docker-native-skill-publication-candidate.log`.
Spec et Standards donnent GO statique. L’auteur reprend
le formatage et le schéma fermé v2 avec un exemple,
les liens du dossier et le validateur. Le lancement via
`StartRun` conserve son refus actuel pour cette forme.

#### Publication du skill v2 intégrée

ROOT intègre `c5654b1c02e66e42dd1f2db1abfead570169319a`
par avance rapide de `goal/g0004-m3@a805b6a`, arbre
`13c5d6f3e9865e370365349a5f217cd9973a2a0f`.
Le checkout M3 est propre. Le dernier delta Rust
répartit une ligne de la fixture sur deux lignes.
Docker Linux ARM64, Rust 1.94.1 hors réseau, rejoue
`-p unleash-daemon --test t_f006_publish_workflow_ipc`
sur le SHA intégré, neuf cas réussis, zéro échec ou
ignoré. Rustfmt des quatre crates et Clippy strict
de la suite IPC réussissent, terminal 0. Les 8 cas
de normalisation Harness et les 13 cas du plan F005
restent acquis sur `495a7f9` aux mêmes entrées métier.
Les deux revues ont validé ces entrées.

Le schéma V2, l’exemple et les références v1 sont dans
le même commit. L’auteur exécute `regen.py .` puis
`uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py .`.
Le validateur produit 0 erreur, 0 avertissement,
28 schémas, 48 documents valides, 3 848 liens et
436 sommes. Le manifeste couvre 417 fichiers.
Les cinq exemples V1 et le nouvel exemple V2 sont
présents avec leurs discriminants de version.

Empreintes des relevés candidat et final examinés,
`9ae3e14a850393548b2028b565e1b91308d1c282a4d1bbc4081e4a3f47c25911`
et `0c440b427bbe59dae6139b767b294bbcdf2b7f6bbf8fb76e3afe70b90b378d74`.
Le lancement de ce profil reste le prochain témoin.
Il devra corréler les octets retenus à l’activation
et à la tentative exactes avant le traitement F008.

ROOT a rendu le checkout M7 à `d184e1b`, propre,
et supprimé `task/g0004-m3/native-skill-publication`.
La ref est absente. Les quatre logs examinés ont été
retirés (21 504 octets alloués), ainsi que trois copies
Docker du lot (56 568 Kio alloués). Les résultats et
les limites restent dans ce journal.

#### Démarrage du skill v2 par le daemon

ROOT réemprunte le checkout M7 rendu propre pour
`task/g0004-m3/native-skill-start`, base `c5654b1`.
Astra `/root/m2_admission_compatibility`
(`01a221ef-353f-74a3-a089-1e84e2217f15`, parent ROOT,
Codex2) possède le seul témoin IPC de `StartRun`.
Le run est issu d’une vraie validation, publication et
préparation. La commande et la relecture doivent rendre
le même run et ses pins, avec la première activation.
ROOT attend d’abord le refus de format actuel et
l’exécutera dans Docker sous
`.claude/evidence/g0004-m3/f005-native-skill-start-20261128/`.
Le vrai worker, la référence de sortie et sa consommation
par le verdict restent les critères du parcours complet.

Astra remet le test seul `ba76fd5d4fdf414f8828a25cdd933447c2cdbafc`
et libère le checkout propre. Le témoin
`t_f005_001_starts_a_run_with_a_pinned_native_skill` attend
un reçu `Completed`, un run `running` en révision 2, les mêmes
pins de skill et de contrat et une tâche `ready` de la première
activation. Les deux contrôles `git diff --check` passent selon
la remise. ROOT prépare l’exécution Docker sur ce SHA. Le
refus `unsupported entry skill definition` reste le résultat
attendu et doit encore être observé sur ce candidat.

Docker Linux ARM64, Rust 1.94.1, confirme ce refus sur `ba76fd5`.
Le test atteint `StartRun` et reçoit `InvalidArgument` avec
`unsupported entry skill definition`. Un échec, zéro ignoré,
code 101. Relevé `docker-f005-native-skill-start-red.log`.
Le même agent reprend le seul lecteur de `StartRun` dans
`workflow_run_plan.rs` pour réutiliser le prédicat de skill fermé.
ROOT rejouera le même test sur le correctif. Le vrai worker et la
clôture du run gardent leur qualification propre.

Astra rend `580a477fac1942eada1a4a810736bffe1cfc0705`, fils du
témoin rouge. Seul le lecteur `workflow_run_plan.rs` change.
Le prédicat partagé vérifie les octets issus de la référence de
skill déjà épinglée avant la résolution du contrat. Diff-check
accepté dans la remise, checkout libéré et preuve Docker en attente.

Sur `580a477`, le nouveau `StartRun` et les neuf autres cas de
publication passent, avec 13 cas Store de plan et 19 d’activation.
Clippy ciblé passe. Rustfmt propose deux ajustements dans le
témoin. La suite IPC voisine rend 10 verts et un rouge. Le TUI
émet `Lineage` à la connexion avant `ListProjects` et le témoin
ne le consommait pas. Relevés `docker-f005-native-skill-start-focused.log`
et `docker-f005-native-skill-start-fixed.log`.

Les deux contre-revues du lecteur sont favorables. Astra remet
`70dcbeef24dcfb30ce10ae12744bacec1780769f`, avec le seul ajout de
la vérification de `Lineage` contre `Hello` du même daemon avant
`ListProjects`. Spec confirme les watermarks, le choix du run et
la version affichée inchangés. ROOT reprend les deux suites et
le formatage dans Docker.

#### Démarrage natif intégré à M3

Sur `70dcbee`, Rustfmt ajuste uniquement le témoin IPC de
publication. Le banc Linux ARM64, Rust 1.94.1, passe Rustfmt,
11 cas `t_f005_create_run_ipc` et 10 `t_f006_publish_workflow_ipc`,
puis 13 cas `t_f005_run_plan` et 19 `t_f005_task_activation`.
Les tests daemon tournent avec `--test-threads=1`. Zéro échec
et zéro ignoré. Clippy `-D warnings` passe sur les deux cibles
daemon. Les commandes Cargo utilisent `--locked --offline` et
la configuration du banc. Empreinte du relevé lu par ROOT
`e9c0d571db7a8c9df77ecbb71cb59dd2e18224dffe29de281f2d6d2581e2d4a1`.
L’empreinte du seul fichier formaté correspond après application.
Les deux revues indépendantes et le complément sur le témoin TUI
sont favorables.

ROOT applique ce formatage en `74c40226461c72e1d7da11f8a1d104a01471a2b5`
puis fusionne en `fc8634331be580d5381ed147dde61e08eab494ab`.
L’arbre `b2246e4896208e8a549e9a1f2c0776838b753363` correspond
au candidat qualifié. Le run atteint `running` avec le skill v2
et les pins publiés. Après réouverture, la première tâche est
`ready` et l’événement d’activation garde la cause du démarrage.
Le prochain incrément doit lancer le worker réel sur l’affectation,
retenir le résultat de la même tentative et le passer au verdict F008.

ROOT retire `task/g0004-m3/native-skill-start` et vérifie
l’absence de sa ref. Le checkout emprunté est rendu propre à
`task/g0008-m7/source-license-spdx@d184e1b`. Après transcription
des preuves, cinq fichiers jetables (28 672 octets alloués) et
trois copies Docker (56 628 Kio alloués) sont retirés. Le
prochain lot de démarrage effectif du worker reprend depuis
`fc86343` avec le binaire Rust emballé dans Docker.

ROOT réemprunte ce checkout sous `task/g0004-m3/native-skill-execution`
sur `fc86343`. Astra `/root/m2_admission_compatibility`
(`01a221ef-353f-74a3-a089-1e84e2217f15`, Codex2, parent ROOT)
possède le témoin local. L’oracle exige le digest et les octets de
sortie du worker Rust, reliés à la même tentative par le port
normal de planification. Les preuves viendront sous
`.claude/evidence/g0004-m3/f005-native-skill-execution-20261128/`.
Un appui Astra en lecture seule vérifie la dépendance de sélection
du bundle et le raccord disponible dans la composition M2.

L’appui retrouve `prepare_assignment` et `resolve_bundle_material`
sur `compose-dev@ae5e0f5`. La base M3 exige déjà un bundle
vivant, mais son `AssignTask` ne produit pas ce bundle. Le témoin
conserve l’affectation normale. Le premier raccord devra porter le
même hash de bundle dans la référence vivante et `InvocationQueued`,
avec `NodeActivated` comme cause. La sortie du worker reste l’oracle
du parcours complet.

Le commit témoin seul `f67124f9520a67651a23d58a420cbc3057502522`
relie `InvocationQueued` au bundle vivant et attend une sortie
portée par la tentative admise. Après arrêt du daemon, les
octets RFC 8785 doivent rendre le digest
`sha256:b2d683481d33f606056c6643e5256c6a2eb8ac721aa498bb757a43bdfbdbaff1`.
L’écrivain a libéré le checkout. ROOT compile le binaire worker
et exécute le filtre exact Docker avec ce binaire.

#### Premier essai MySQL CreateProject sur socket

Astra livre le témoin seul `f64b43b50db003e66b90044abe48593cecbd7f69`.
Le test démarre le daemon en `Ready`, demande `CreateProject`,
attend la perte de sa réponse après commit, puis relit le reçu,
le projet et l’événement à la réouverture. Le banc TLS local
confirme le premier rouge métier. `CreateProject` répond avant
écriture `InternalFailure/StorageUnavailable`. Zéro réussi, un
échec, zéro ignoré, terminal 101. L’arrêt de la fixture est
confirmé après le cas `_30`.

ROOT rend l’écriture exclusive à `/root/m3_mysql_principals_spec`
sur le même checkout et la même branche. Le port Store MySQL
existe. L’adaptateur de l’IPC et la lecture d’événements doivent
rendre le reçu exact après reprise, le projet à la révision 1
et un seul `ProjectCreated` avant le curseur du snapshot. ROOT
conserve les tests d’arrêt et de lecture dans la prochaine
campagne. [Résultats du lot](#création-et-fermeture-mysql-intégrées)

#### Premier refus métier à l’affectation du worker F005

Sur `f67124f`, le worker compile dans Docker. Trois `E0277`
du témoin empêchent ensuite son exécution. Astra corrige les
lectures SQLite en `i64` et convertit les trois valeurs de
façon vérifiée en `9830ee8a24ea41cf5a2942db994da169c4d7a75a`.
Le banc compile le binaire et le test et exécute le filtre exact.
`AssignTask` rend `EvidenceUnavailable` avec `no bundle selected
for the active task assignment`. Un échec, zéro ignoré, terminal
101. La sortie worker reste l’oracle du parcours complet.

ROOT rend l’écriture exclusive à `/root/m2_admission_compatibility`
sur la même branche depuis ce SHA. Le raccord reprend la sélection
vivante de M2 dans le Store, avec le même hash sur `InvocationQueued`
et la cause `NodeActivated`. Le partage éventuel de `ipc.rs` avec
MySQL sera coordonné avant édition. La clôture F008 et la place
libérée sont des critères ouverts.
Premier rouge métier (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-worker-9830ee8.log`)

#### Raccord du rôle et du profil F005 à la composition M2/M3

L’appui Astra confirme que `AssignTask` dépend du producteur
de politique versionnée, du profil du skill et de `NodeActivated`
dans M2. La colonne SQLite déjà présente dans M3 ne fournit pas
ces producteurs. Astra livre le seul delta de fixture sur
`065e528b747e9187558ff525918046ffb4b9897b`. Il configure puis
relit le profil local par IPC avant d’engager préférence et
politique de rôle dans `SetSettings`. Le rôle accorde zéro appel
modèle. L’oracle du bundle vivant et des octets du vrai worker
est conservé. Le checkout est libéré pour la composition.

`git merge-tree --write-tree --name-only --messages ae5e0f5 b9f20ac`
rend onze conflits, huit sources Rust et trois fichiers générés.
Base commune `a4b5ed0`. La contre-lecture Astra conclut de conserver
les deux entrées M3 `Task` et `Fail`, d’appliquer la garde M2 de
politique sur `Task` avant la première écriture, et de garder
l’unique `NodeActivated` du démarrage. La résolution inclut
`workflow_activation.rs`, `workflow_run_plan.rs`,
`workflow_run_start.rs`, ainsi que la consolidation séparée des
migrations, du daemon et des tests. Le dossier généré suivra
les outils du projet. Les deux fichiers SQL V021/V022 sont
identiques entre les parents selon `git diff --exit-code`.
La table des migrations M3 prolonge ces versions jusqu’à V028.
L’inventaire M2 après affectation exige
encore les formes v1 et la portée projet. Il faudra observer
la première frontière atteinte sans modifier les pins v2 testés.

ROOT réaffecte `g0006-m5-tui-overview`, propre à `b9f20ac`,
sur `task/g0004-m3/m2-policy-native-workflow`. Astra 6.2 Max
`/root/m2_smb_reconcile_astra`, parent ROOT, est écrivain
exclusif de la composition M2 `ae5e0f5`, M3 `b9f20ac` et du
témoin `065e528`. Les huit chemins Rust en conflit et les
trois fichiers générés sont sa résolution. La qualification
de migrations, démarrage et résultat du worker relève du banc
Docker ROOT. La composition reste privée.

#### Création MySQL et relecture confirmées dans Docker

Sur `4e22895a53ec59d3e8832520d6b0caa21e9ace54`, le filtre exact
TLS passe. Un réussi, zéro échec ou ignoré, terminal 0 et arrêt
confirmé de la fixture `_31`. Après la perte de réponse,
`GetCommandReceipt` précède le rejeu. Les reçus sont égaux,
le projet est en révision 1 et `SubscribeEvents` relit un seul
`ProjectCreated` distinct jusqu’au watermark. Revue Spec GO.

Standards suspend l’intégration. Les nouveaux chemins peuvent
attendre le mutex sans délai avant admission et une lecture
d’abonnement peut reprendre une page pendant le drainage.
ROOT rend l’écriture à Astra sur la même branche pour un témoin
borné de fermeture puis la correction. Le profil distant public
et la parité générale gardent leur qualification propre.
[Résultats du lot](#création-et-fermeture-mysql-intégrées)

Le témoin `fe760070b7a629030120bc6d3f1c83c84ac6cf44` confirme
la nouvelle régression dans Docker sur le schéma TLS `_32`.
Le flux attend plus de 500 ms après la demande de fermeture
alors que la fixture détient encore le mutex du Store. Un
échec, zéro ignoré et terminal 101 après arrêt de la fixture.
Astra corrige la sortie d’attente et préserve le drainage d’un
engagement déjà admis. ROOT conserve les deux oracles nominaux
et ajoute ce filtre à la prochaine campagne.
[Résultats du lot](#création-et-fermeture-mysql-intégrées)

#### Création et fermeture MySQL intégrées

Le 28 novembre, ROOT accepte `8aaeba651dbccfe43d98200528ee5bc371d50c5c`
après les deux revues favorables. L’arrêt réveille les opérations
en attente du Store, borne l’acquisition à cinq secondes et laisse
le coordinateur joindre celles déjà admises.

Docker Linux ARM64 et Rust 1.94.1 exécutent sept filtres exacts
`unleash-daemon --lib` sur MySQL TLS de fixture, avec des schémas
distincts. Création et reçu après redémarrage, liste après Ready,
reprise, collision de principal, arrêt de la liste et d’une page
en attente, et jonction après une erreur passent (7/0/0).
`cargo test --locked --offline -p unleash-daemon --test t_m1_revise_project_ipc`
passe sur SQLite (2/0/0). La fixture s’arrête et Clippy strict
du daemon avec les cibles de test et le backend MySQL termine.
Le terminal 1 de cette campagne correspond aux trois hunks Rustfmt.

ROOT applique ces trois hunks sur les deux fichiers Rust, examine le
diff et exécute `cargo +1.94.1 fmt -p unleash-daemon -- --check`
sur `bff0ded8421565ae18d37d022c3480f8dcce8d1f`, terminal 0.
La fusion `b1746ce93d2ef25c6367025ddeb64d0bbf4ab002` sur
`goal/g0004-m3` porte son arbre exact
`b6519a81883491babdad08e337778c27d32b9994`.
Le choix public du stockage, la parité et l’essai d’un serveur
exploité à distance restent ouverts.

ROOT retire la branche de tâche après contrôle d’ascendance.
La ref est absente et `g0006-m5-gui-socle` reprend proprement
`task/g0006-m5/gui-connection-port@9dc8bb3`. Après transcription,
cinq logs sont retirés et le pack est absent (25 600 octets
alloués). Les quatre copies Docker de ce lot sont également
absentes après retrait (74 268 Kio alloués). Le banc partagé
garde ses caches et sa fixture TLS arrêtée.

#### Composition F005 prête pour le banc

Astra rend le checkout `g0006-m5-tui-overview` propre sur
`task/g0004-m3/m2-policy-native-workflow@1c85c09e1521909deec8a5aaad6b789c1e9ecb09`.
L’arbre `c61a47259d5cdc06ed59359b04a7b15f886716c5` combine
M2 `ae5e0f5`, M3 `b9f20ac` et le témoin `065e528`.
Les migrations SQLite V021 et V022 restent identiques aux
deux parents et la chaîne V023 à V028 conserve les fichiers de M3.

La composition conserve ADR-21 pour la décision SPDX acceptée
et attribue ADR-22 à la proposition MySQL. Après régénération,
le contrôle dossier trouve zéro erreur, un avertissement pour
les dépendances de schéma absentes sur l’hôte. La vérification
des schémas complète et le démarrage du worker restent à Docker.
Le test F005 requiert le worker construit du même SHA et
`--ignored --exact`. La composition devra reprendre `b1746ce`
avant une intégration qui en dépend.

Le banc Docker installe les dépendances du renderer hors ligne,
reconstruit le renderer et le worker Rust du SHA `1c85c09`, puis
exécute exactement le témoin F005 avec son worker empaqueté.
`AssignTask` franchit l’étape qui signalait le bundle manquant.
L’ordonnancement renvoie `RevisionConflict` avec révision
attendue 110 et courante 111. Un test exécuté et en échec,
zéro ignoré, terminal 101. L’origine du changement de révision
reste à établir. ROOT confie ce diagnostic en lecture seule à
Astra 6.2 Max `/root/m2_smb_reconcile_astra`, même mandat et
checkout. La sortie métier du worker reste non vérifiée.
Résultat du témoin (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-worker-composition-1c85c09.log`)

Astra relève que l’observateur lancé après `AssignTask` peut
encore écrire quand le test lit le jeton. La transaction précise
qui produit 111 reste inconnue. L’inventaire vérifié en lecture
exige un contrat projet, un skill v1 et le catalogue v1. Le
témoin épingle le contrat global, le skill v2 et le catalogue v2.
La composition garde ces pins. L’agent reprend seul le fichier
de test pour rendre l’observation attendue et son absence
explicites, avec lecture cohérente du jeton et un seul tour.
Le verdict après stabilisation et le résultat réel du worker
restent à exécuter.

#### Exclusivité du daemon MySQL sur deux racines

La proposition MySQL demande de vérifier l’exclusivité entre
instances avant le profil public. Le témoin Store existant ferme
déjà deux connexions successives. ROOT réserve le checkout
`g0006-m5-gui-socle` à `task/g0004-m3/mysql-daemon-succession`
depuis `b1746ce` pour couvrir maintenant le chemin de démarrage
et les sockets du daemon avec des répertoires indépendants.
Le chantier vise le refus sans prise de bail et la succession,
avec un seul événement métier et le reçu durable du premier
écrivain. Il conserve `task/g0006-m5/gui-connection-port@9dc8bb3`
pour restituer le checkout après intégration. La preuve attendue
est un essai de fixture Docker MySQL TLS arrêté après usage.

Astra `/root/m3_mysql_principals_spec`
(`01a221ac-81e7-7560-a1bc-efca3c32883e`, parent ROOT, Codex2)
livre `5ea70f6454eb63dfaaab5794f965149fc6e8050c`,
témoin seul dans `mysql_recovery_entry_tests.rs`.
Le filtre `t_f002_mysql_daemon_rejects_parallel_writer_and_allows_successor`
avec `--features mysql --lib` et `--ignored --exact` réussit
sur le schéma TLS jetable dans Docker (1/0/0) et le serveur
s’arrête. Rustfmt et Clippy strict ciblés passent. Le premier
daemon écrit après le refus du second. Le successeur retrouve
le reçu et un seul événement métier, avec les époques suivantes.
Spec accepte la portée du témoin. Standards demande de borner
la lecture d’observation et le démarrage positif de la fixture.
Astra reprend ce durcissement avant la fusion. Deux instances
partagent le même processus dans ce témoin. Le transfert
inter-hôtes et le résultat tardif restent à qualifier.

`3d47b0389a814ca8cc56243c6161947a475a292f` borne chaque
lecture SQL à cinq secondes et le démarrage jusqu’à Ready
à quinze secondes. Standards lève sa réserve. Docker Linux
ARM64, Rust 1.94.1, passe les deux filtres exacts
`t_f002_mysql_daemon_rejects_parallel_writer_and_allows_successor`
et `t_f002_mysql_daemon_create_project_receipt_survives_restart`
sur deux schémas TLS distincts (2/0/0) avec
`--features mysql --lib` et `--ignored --exact`.
Le serveur de fixture s’arrête. Rustfmt et Clippy strict
passent, terminal 0. ROOT fusionne sur
`goal/g0004-m3@e159e3ccfa1e00fd32207657c93d0f61117aa1ce`,
arbre exact `0c876695e27adb9312aaa8e228f19947ff56750c`.
L’essai concerne l’exclusivité de deux daemons à racines
distinctes sur un schéma partagé. Les scénarios inter-hôtes,
de partition et de profil public restent ouverts.

Après transcription des deux résultats, ROOT retire les deux
journaux bruts (11 264 octets alloués). Le checkout prêté
`g0006-m5-gui-socle` retrouve `task/g0006-m5/gui-connection-port@9dc8bb3`.
La branche `task/g0004-m3/mysql-daemon-succession` a été retirée.
La copie Docker du candidat `3d47b03` (18 956 Kio mesurés avant
retrait) est supprimée et son absence vérifiée. Le serveur de fixture
partagé reste arrêté, disponible pour les prochaines qualifications.

#### Preuve d’inventaire manquante pour le skill v2

Astra `/root/m2_smb_reconcile_astra` fige le témoin seul
`0b5a7cc34c3688880d0927637f4097febd1859e5` sur la composition.
Sous Docker, le renderer déjà construit conserve les mêmes
entrées. Le worker Rust du SHA exécute exactement le filtre
F005. L’observation est publiée et renvoie
`EvidenceUnavailable("no verified billable effect inventory for this assignment")`.
Un échec, zéro ignoré, terminal 101. Le test ne rencontre plus
le conflit de révision pendant cet essai.

ROOT rend le Store de cette branche à Astra pour établir
l’inventaire depuis le plan durable et conserver l’admission
v1. `/root/m2_admission_compatibility` identifie indépendamment
la V4 privée déjà acceptée par le worker. Le daemon et le permis
choisissent encore V3. La collecte et la vérification de forme
restent à relier à ce canal. Ces deux corrections sont disjointes
et le parcours F005 doit être repris sur leur composition.
Banc F005 (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-worker-observation-0b5a7cc.log`)

ROOT réserve `task/g0004-m3/native-worker-wire` depuis
`0b5a7cc` dans `g0003-m2-npm-advisories`, à restituer à
`c49f1a4` après qualification. `/root/m2_admission_compatibility`
porte le canal privé, avec propriété des fichiers du lancement
daemon et du permis worker. L’autre Astra reste seul écrivain
du Store sur la composition. Le premier témoin du canal
doit vérifier V4 sur le trajet natif, avec la V3 conservée
pour les anciens skills. L’intégration des deux branches
doit ensuite satisfaire le filtre du worker compilé correspondant.

`88d74a9e0e23ee6bbf112ada357859d04c9ba87b` relit le nœud
et les pins engagés et borne les mêmes documents de l’inventaire
à 1 Mio chacun. Le témoin F005 reste celui de `0b5a7cc`.
`7776796c18b9b7a8cb2c3b97fe607d437e335a4e` est le témoin
isolé sur la branche du canal privé. Il exige le même numéro
V4 dans le bootstrap, le permis et la sortie corrélée.
ROOT exécute les deux filtres. Aucun verdict dynamique sur
ces candidats à ce point de la campagne.

Le filtre de bibliothèque sur `7776796` s’arrête en compilation
(code 101). Quatre E0560 dans le constructeur de fixture des sondes
de modèles visent des champs retirés de `DaemonRuntimeState`. L’unitaire
V4 n’a pas démarré. ROOT confie l’alignement de cette seule fixture
au propriétaire du canal et lance séparément le parcours F005 sur
le candidat Store `88d74a9`.
Compilation du témoin V4 (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-worker-v4-red-7776796.log`)

Le banc compile le worker et le daemon sur `88d74a9`. Le filtre
`t_f005_001_executes_the_pinned_native_skill_on_its_admitted_attempt`
franchit l’observation, l’inventaire et l’admission. Le témoin
échoue à la collecte de la sortie liée à l’invocation et à
la tentative (un échec, zéro ignoré, code 101).
Résultat du parcours (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-worker-inventory-88d74a9.log`)

Les deux revues statiques sont rendues. Standards accepte les
trois modules, avec les primitives internes hors du périmètre.
Spec accepte la liaison du nominal et garde la compatibilité
v2 ouverte. F006 accepte deux règles locales obligatoires
`input/input` et `completion/output`, tandis que l’inventaire
exige une règle unique. ROOT rend les trois modules Store
et la fixture F005 à `/root/m2_smb_reconcile_astra` pour un témoin
d’admission ciblé et sa correction. Le canal privé et les tests
de bibliothèque restent avec `/root/m2_admission_compatibility`,
qui remet `b9f8676c7b417b80012ec10cb8d64c5d8843af17` pour
rejouer le filtre V4 après correction du constructeur de fixture.

Le filtre exact de bibliothèque
`worker_launch::tests::t_f005_001_delivers_native_skill_on_the_v4_worker_channel`
compile sur `b9f8676` et échoue sur son oracle de sélection.
Le bootstrap produit V3 pour un skill natif épinglé qui attend
V4 (un échec, zéro ignoré, code 101). ROOT transmet le rouge
à Astra pour la correction du canal et du permis privés.
Résultat V4 (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-worker-v4-red-b9f8676.log`)

Le candidat de canal privé est `43b2d85`. Dans la branche
Store séparée, `4956b68` exerce deux règles locales prévues
par le contrat courant et reçoit `None` au lieu de `Some([])`
à l’oracle d’inventaire (1 échec, zéro ignoré, code 101).
Astra remet `c7b4452` pour l’inventaire. Le vert des deux
candidats et le parcours composé restent à exécuter.

### Création directe des schémas pré-V1

Le 28 novembre, le programme applique la décision de Louis
sur les bases de développement. [Décision V1](../g0000-v1/goal.md#schémas-de-développement-avant-la-v1-publiable).

| Périmètre | Propriétaire et checkout | Témoin |
| --- | --- | --- |
| Contrat et intégration documentaire | ROOT, `task/g0004-m3/current-db-schema-policy`, checkout prêté `g0006-m5-gui-socle` depuis `e159e3c`. | ADR-23, REQ/AC/T-F002-005, protocole et plan. |
| Création SQLite actuelle | Sol `/root/m2_spec_c2`, parent ROOT, Codex2, `task/g0004-m3/sqlite-current-schema` dans `g0003-m2-backup-terminal` depuis M4 `c6ff4f4`. | `482f41e` doit refuser une base SQLite synthétique non vide version 0. ROOT constate que le Store actuel l’ouvre (1 échec, 0 ignoré, code 101). |
| Création MySQL actuelle | Astra `/root/m3_mysql_principals_spec`, parent ROOT, Codex2, `task/g0004-m3/mysql-current-schema` dans `g0003-m2-green-line-f012` depuis M3 `e159e3c`. | `abd8023` pose les deux oracles de création/relecture et de refus sans écriture, sur deux schémas jetables. |

ROOT extrait le catalogue SQLite final d’une base créée
en Docker avec SQLite embarquée, sur `482f41e`.
Le DDL conserve 109 tables hors registre historique,
31 index et 238 déclencheurs dans leur ordre d’installation.
L’export trié précédent n’a plus de consommateur. Retrait
vérifié de ses 152 726 octets logiques. La recette garde
le DDL ordonné jusqu’à son dernier usage. Les deux horloges
d’admission rejoignent le schéma de création. La séquence
suivante couvre la vérification de restauration avant
écriture, les fixtures et la suppression du runner.
Refus SQLite sur le code actuel (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-existing-open-red-482f41e.log`)
Catalogue extrait (`../../../evidence/g0004-m3/current-db-schema-20261128/sqlite-current-v030-install-order.sql`)

Les deux filtres MySQL sur `abd8023` s’exécutent sur deux
schémas TLS jetables. Ils échouent sur le registre de migration
encore créé et sur un catalogue altéré qui admet un writer.
Deux échecs, zéro ignoré, terminal 101. La fixture est arrêtée.
Astra reprend la création directe des dix tables et le refus
en lecture. [Contrôles MySQL repris à l’intégration](#schéma-mysql-courant-intégré)

Sur `7dde23d`, Docker passe les trois tests d’atomicité.
Le nouveau module passe trois cas sur quatre. La création
directe, la réouverture, le rollback d’initialisation et
le refus de la base sentinelle sont vérifiés. Le refus d’un
catalogue altéré en mode WAL produit deux annexes (quatre
fichiers contre deux). Les autres suites et lints n’ont pas
démarré. Sol est propriétaire de la correction. Astra
`/root/m2_admission_compatibility` diagnostique le préflight
en lecture seule. Campagne SQLite (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-current-schema-7dde23d.log`)

Après revue indépendante, le paquet est régénéré avec
`sync.py`, `index.py` et `regen.py`. Le validateur exact
rend zéro erreur et zéro avertissement pour 418 fichiers
du dossier et 437 empreintes. `git diff --check` passe.
ROOT avance `goal/g0004-m3` de `e159e3c` à
`776e0e001ed0ce8190491d61a1edb4c2ad33f14d` (arbre
`293833f08776791e02c3682759eb1ec6c3037919`). La décision
documentaire est intégrée. Les travaux des deux moteurs
gardent leurs propres critères et preuves.

Les trois suites de sauvegarde, restauration et diagnostic
passent six cas sur le même `7dde23d`. Rustfmt demande deux
ajustements. Le lancement Clippy séparé relève six marqueurs
de code manquants dans la documentation Rust et un paramètre
à passer par référence ou par copie. Les corrections sont
affectées à Sol.

ROOT vérifie dans Docker que l’ouverture `immutable` de la
SQLite embarquée ne voit pas une table engagée seulement dans
un WAL non checkpointé. La source est une copie synthétique
figée avec principal et WAL, sans SHM. Le préflight conserve
donc la lecture native pour tenir compte du journal. L’oracle
vérifie contenu principal et WAL existant, catalogue, état
d’autorité et absence de mutation applicative. SQLite gère
ses fichiers auxiliaires de lecture. Le témoin vérifie cette
distinction. Pas de copie du produit au démarrage.
Essais de restauration (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-current-schema-restore-7dde23d.log`)
Observation du WAL (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-readonly-wal-probe-7dde23d.log`)

Les 20 tests documentaires passent après intégration de
`776e0e0`. La précision de l’oracle est intégrée dans
`d821da4448837d29e76d7cce93c0427eecde0b10`, avec un
nouveau manifeste et le validateur à zéro erreur et zéro
avertissement. Aucun changement produit dans ces deux commits.

ROOT retire la branche documentaire intégrée, vérifie son
absence dans Git et rend le worktree prêté à
`task/g0006-m5/gui-connection-port@9dc8bb3` propre.
`0fa98fa` passe 14 essais dans Docker (3 atomicité,
5 ouverture, 2 backup/restore, 1 capsule et 3 diagnostic).
Le WAL non checkpointé reste intact dans le refus éprouvé.
Rustfmt passe. Clippy strict atteint le nouveau module et
rejette quatre `unwrap()` dans ses helpers. Sol corrige ces
quatre appels sans toucher aux oracles ni au produit.
Campagne à 14 essais (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-current-schema-0fa98fa.log`)

Le correctif de fixture `658e0b630dc3738d2353d4375d150f8f8327ff19`
modifie seulement `t_f002_005_schema_open.rs`. Le même jeu de
14 essais, Rustfmt et Clippy strict Store et ouverture donnent
un terminal 0 sous Rust 1.94.1 dans Docker. ROOT rend à Sol
`/root/m2_spec_c2` le même checkout pour le témoin F002/F018
de refus dès la validation du snapshot. Le test doit établir
que la racine cible, la lignée et les reçus restent intacts.
Qualification SQLite (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-current-schema-658e0b6.log`)

Astra remet `a31caba0e7428b786790cbeb2b961101e74f8d5a`
sur la branche MySQL. La DDL de création est complète et
les quatre fichiers de progression MySQL V5/V6 sont retirés
du candidat. ROOT reprend le banc sur deux schémas TLS
locaux vides. `/root/m3_mysql_principals_standards` vérifie
les exigences et `/root/m3_recovery_entry_standards` vérifie
le code Rust, en lecture seule sur le SHA figé.

Sur `a31caba`, ROOT vérifie les deux témoins F002 actuels
et les douze autres cas Store MySQL de la suite, chacun
sur un schéma jetable distinct avec TLS et `--ignored --exact`.
Quatorze réussites, zéro échec d’assertion, fixture arrêtée.
La première commande des deux cas daemon omet la valeur Cargo
`--config`. La commande corrigée atteint la compilation et
s’arrête sur le renderer manquant avant les tests. ROOT
reconstruit le renderer depuis la même source dans Docker.
[Résultats repris à l’intégration MySQL](#schéma-mysql-courant-intégré)

La revue Spec demande de constater le refus avec les dix
tables déjà créées et sans ligne d’identité. La revue Rust
demande une seule définition du schéma. ROOT réaffecte les
deux points à Astra `/root/m3_mysql_principals_spec`
(`01a221ac-81e7-7560-a1bc-efca3c32883e`, même worktree et
branche). Le catalogue affiché par MySQL 8.4 servira de
contrôle dérivé en lecture. L’option de table du compteur
`AUTO_INCREMENT` n’est pas une définition durable. Le
profil effectif de serveur et les oracles existants doivent
être qualifiés sur le code simplifié avant intégration.

Sol fige le témoin de restauration SQLite sur
`42a23b6f46f38c452cb065abeee40e0706a22fc6`. Le test échoue
en Docker sur « la cible doit rester absente », avec 0
réussite, 1 échec et 0 ignoré, terminal 101. Le Store refuse
la forme du catalogue après avoir créé la cible. Sol place
le contrôle à la validation de la sauvegarde avant cette
écriture. Astra `/root/m2_admission_compatibility` inventorie
en lecture seule les derniers consommateurs SQLite
de l’ancienne chaîne et les oracles à reporter sur le
schéma courant.
Rouge de restauration (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-current-restore-schema-red-42a23b6.log`)

SQLite `309f3b957c8c3f74d79a97107efda467b7a68243` rend
verts les 15 essais ciblés. La validation précède l’écriture
pour le snapshot incompatible. Les essais de sauvegarde,
restauration et capsule du schéma courant restent verts.
Rustfmt signale la coupure d’une instruction de fixture.
Clippy n’a pas été lancé sur ce SHA. Revue
`/root/m3_skill_emit_spec` favorable pour le snapshot et
le rejeu d’une sauvegarde valide, réserve sur le catalogue
d’une cible existante que la restauration peut remplacer.
Sol conserve le worktree et reprend cette réserve ainsi
que le retrait des DDL et oracles exclusivement historiques.
Qualification SQLite (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-restore-schema-309f3b9.log`)

ROOT construit le renderer MySQL en Docker avec pnpm
10.34.9 et le store local. Sur `c362386`, trois filtres
exacts passent sur trois bases TLS distinctes (3/0/0).
Le témoin d’initialisation incomplète constate les refus à
une table puis dix tables sans identité. Les deux témoins
daemon relisent un reçu après redémarrage et couvrent le
refus d’un autre writer puis sa succession. Fixture arrêtée.
Rustfmt signale trois écarts dont deux dans le dictionnaire
en cours de retrait. Clippy reste à faire sur le nouveau code.
ROOT calcule la signature du catalogue natif à partir du seul
SQL d’installation sur MySQL 8.4.13. Cette signature qualifie
un profil de fixture. Le test du contrôle simplifié reste ouvert.
[Qualification reprise à l’intégration MySQL](#schéma-mysql-courant-intégré)

ROOT lance ensuite Clippy strict sur la bibliothèque Store
et les suites SQLite d’ouverture et de restauration
sur `309f3b9`, terminal 0. Le formatage du seul appel
de fixture est remis à Sol avec la ligne exacte.
Clippy restauration (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-restore-schema-309f3b9-clippy.log`)

`2a5bbb6e24edcffeb51f3b2a6e1ef3857adf47f6` ne modifie que
la présentation de cet appel. `git diff --check` et
Rustfmt `cargo +1.94.1 fmt -p unleash-store -- --check`
passent. Les quinze preuves et Clippy de `309f3b9`
s’appliquent au code identique de la restauration.
Rustfmt (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-restore-schema-fmt-2a5bbb6.log`)

Le candidat MySQL `ce82d5d` vérifie le catalogue natif
depuis une seule définition SQL. Rust 1.94.1 dans Docker
passe les quinze tests Store et deux tests daemon avec
MySQL 8.4.13 TLS sur bases distinctes, puis le test unitaire
du compteur. Rustfmt et Clippy strict ciblés passent.
Spec demande de joindre l’avancement du compteur et la
relecture du reçu. Standards demande une borne d’inventaire
et la recette de régénération. Astra remet `8aa7e2d`.
Spec accepte son témoin conjoint. Standards accepte la
recette et le plafond d’inventaire, puis demande une borne
de taille d’une définition avant traitement. ROOT réserve
le contrôle Docker suivant au SHA final.
[Comparateur natif qualifié à l’intégration](#schéma-mysql-courant-intégré)

SQLite `94c1ceb` retire les 16 scripts V015–V030 et place les
oracles métier sur le schéma courant. `bd43037` passe les
24 tests des trois suites d’ouverture, destination et
demande de sauvegarde. Le test de cible existante échoue
sur le résultat d’activation à la place du refus attendu
(0/1/0, terminal 101). Sol remet `1abe69b` qui qualifie
la cible en lecture avant usage de sa lignée et effets.
ROOT reprend les contrôles sur ce SHA.
Progression SQLite (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-restore-existing-target-red-bd43037.log`)

ROOT affecte à Sol `/root/m2_standards_c2` la conversion des
trois fixtures F003/F005/F006 dans `g0006-m5-gui-socle` sur
`task/g0004-m3/sqlite-fixtures-core`, base `1abe69b`, avec
restitution à `task/g0006-m5/gui-connection-port@9dc8bb3`.
L’agent conserve les oracles de réservation en réconciliation,
de budget inconnu et de relecture de brouillon. L’ancienne
transition de schéma sort des essais.

### Composition du canal et de l’inventaire F005

Astra `/root/m2_smb_reconcile_astra` reprend le checkout
`g0006-m5-tui-overview` sur `c7b4452`, compose les trois
commits du trajet V4 et rend `bde70df0c5a3d50fdd216d44adccc146faed4d96`.
Les quatre fichiers du port sont identiques à `43b2d85`.
L’inventaire et les deux règles restent identiques à
`c7b4452`. `git diff --check` passe et l’écrivain libère le checkout.

ROOT compile le vrai worker du SHA dans Docker. Les filtres
`t_f005_001_delivers_native_skill_on_the_v4_worker_channel`,
`t_f005_001_attests_the_native_input_and_output_rules_before_admission`
et `t_f005_001_executes_the_pinned_native_skill_on_its_admitted_attempt`
passent (3/0/0, terminal 0). Le parcours réel emploie une fixture
locale sans modèle, lie la sortie à la tentative et vérifie
son contenu attendu. Le port vers les branches courantes
des jalons et ses régressions restent à valider.
Parcours F005 Docker (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-worker-composed-bde70df.log`)

Astra isole le port des huit fichiers F005 et le producteur de
bundle M2 dans `abee156`. La fusion du raccord historique
reprendrait les transitions SQLite sorties du plan. ROOT lui
confie `task/g0004-m3/native-worker-current-port` depuis `900d2de`
dans le même checkout, avec `bde70df` préservé. Le premier
commit attendu raccorde `AssignTask` et son observation F003,
puis l’agent porte les trois témoins F005.

### Schéma MySQL courant intégré

Le 28 novembre, ROOT accepte `6f6f62adf56f04646d01dca6a7d52d055f74cea1`.
Le comparateur lit au plus onze noms pour dix tables attendues.
Il vérifie chaque définition native avant publication d’identité ou
incrément d’époque, avec un plafond applicatif de 64 Kio par définition
déjà décodée. La recette de l’empreinte accompagne le SQL courant.
La revue Spec accepte l’observation conjointe du compteur, de la lignée
et du reçu. La vérification ROOT établit que la dernière correction
ajoute uniquement la borne demandée par Standards.

Docker Linux ARM64, Rust 1.94.1, MySQL 8.4.13 avec TLS local. `cargo
test --locked --offline -p unleash-store --features mysql --test
t_f002_mysql_create_project` exécute les quinze filtres exacts ignorés
par défaut sur quinze bases vides. Deux filtres `unleash-daemon --features
mysql --lib` vérifient redémarrage et succession sur deux autres bases.
Un test unitaire Store vérifie la normalisation du compteur. 18 réussites,
zéro échec et zéro ignoré dans les filtres exécutés. Rustfmt Store et
Clippy strict sur la bibliothèque et la suite MySQL passent, terminal 0.
La fixture est arrêtée. Empreinte du journal consulté
`e969c439dacd275e4b76b94add09cce36eb0eb04d57ad4075aaa061ea74219ec`.

ROOT intègre dans `goal/g0004-m3@900d2de1beadc75127e71d6baf874e959a54ba24`,
arbre `29cff2b24de8d0a786cd1752e54c874ac93e04da`. Comparaison avec
le candidat sans écart pour Cargo, toolchain, crates et renderer.
Le dossier ADR-23 reste identique à `d821da4`. Les fichiers Rust et
SQL de migrations MySQL V5/V6 sortent du produit. Le profil distant,
la parité et la publication sur `dev` restent ouverts.

SQLite `1abe69b` passe 35 essais Docker sur les sept suites. Le
témoin de cible divergente passe et la revue Spec lève sa réserve.
ROOT porte les deux seuls hunks Rustfmt dans `61c6f28`, tests inchangés.
Sol remet `a02a0c8` pour F003/F005/F006 et convertit séparément deux
suites de fixtures F012. Le formatage et les lints de la composition
SQLite restent à mesurer avant une intégration.
Essais SQLite (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-restore-existing-target-1abe69b.log`)

ROOT retire la branche intégrée `task/g0004-m3/mysql-current-schema`
sans force. Le checkout prêté revient propre sur
`task/g0004-m3/mysql-writer-exclusivity@f563e87`. Sa clôture
physique garde la réserve de consommateurs déjà consignée.
Après transcription et actualisation des liens, huit journaux
bruts MySQL sont retirés et leur absence vérifiée. Ils occupaient
48 596 octets logiques et 51 200 octets alloués.
Sur le banc local, ROOT vérifie le socket et le répertoire MySQL,
retire les 58 schémas jetables créés par cette campagne, puis
vérifie leur absence et l’arrêt de la fixture. La source Docker
de `6f6f62a` est retirée après contrôle du marqueur SHA et
des montages. L’absence est vérifiée et 250 184 Kio alloués
sont retirés du banc. Le cache partagé reste disponible.

Les trois témoins convertis F003, F005 et F006 passent sur
`89acb03` dans Docker. Sol porte les deux écarts Rustfmt
sans changement d’oracle sur `9c86de6`. Les deux suites
F012 adaptées sur `2870c87` passent 31 cas, zéro échec et
zéro ignoré. Il reste deux hunks de formatage sur ces suites.
ROOT confie à Sol leur réunion dans la branche SQLite
avant la qualification de la composition complète.
Réservations et brouillons (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-core-fixtures-89acb03.log`)
· Suites F012 (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-f012-current-fixtures-2870c87.log`)

### Composition SQLite et réouverture du profil F012

ROOT transfère `2348c05074da080eb3a8e364ea7599382459fbc7` dans
le banc Docker Linux ARM64, Rust 1.94.1. Les sept suites de création,
engagement atomique, sauvegarde, restauration et classification, les
deux suites F012 et les filtres exacts de réouverture F003, F005 et F006
donnent 69 réussites, zéro échec et zéro ignoré. Rustfmt Store et Clippy
strict sur la bibliothèque et les six cibles choisies passent, terminal 0.
Journal Docker (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-sqlite-compose-2348c05.log`)

Sur `352394798792f104b29f1989f74cdaa44f8a0601`, le seul changement est
le témoin unitaire `t_f012_013_reopening_current_schema_preserves_profile_without_mandate`.
Le profil exact est relu, aucun mandat n’est créé et les clés étrangères
restent valides. Le filtre exact donne 1/0/0, Rustfmt et Clippy
strict `unleash-store --lib --tests` passent, terminal 0.
Journal du filtre (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-f012-mandat-3523947.log`)

ROOT affecte les trois lectures conditionnelles d’ancien schéma dans
`backup.rs`, `backup_requests.rs` et `events.rs` à
`/root/m2_spec_c2` (Sol 6.2 Max, Codex2, UUID
`01a21c2a-e822-7c70-a349-d4963e1debe1`, parent ROOT).
L’agent reprend depuis `3523947` dans `g0003-m2-backup-terminal`.
Le catalogue courant doit garantir les colonnes et tables interrogées.
Les qualifications de sauvegarde et de rétention doivent préserver les
mêmes refus et transitions. ROOT exécute les tests du nouveau SHA dans
le pack SQLite, puis clôture la branche de travail après intégration.

Sol remet `15630049f0866b65a6e154a98609bfd7fe6a3713` sur
`task/g0004-m3/sqlite-current-schema`. Le DDL et le contrôle du catalogue
précèdent les trois lectures directes. `git diff --check 3523947 1563004`
passe, le checkout est propre et l’écriture est libérée. ROOT prépare
les quatre suites de sauvegarde, requête de sauvegarde, reprise d’une purge
et rétention. L’affectation conserve les erreurs et les états métier.

`1563004` rend 28 réussites dans les quatre suites
`t_f002_010_backup_restore`, `t_f018_013_backup_request`,
`t_f018_010_purge_commit_boundaries` et `t_f018_010_retention_q12`,
zéro échec ni ignoré. Rustfmt et Clippy strict Store `--lib --tests`
passent, terminal 0. La revue `/root/m2_admission_compatibility`
confirme les requêtes et le DDL. Sol retire les branches V028 en aval
du contrôle courant sur le même checkout. Le retrait préserve
les historiques consultables avec les données du schéma courant.
Banc des lectures directes (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-direct-schema-queries-1563004.log`)

La revue repère une base d’origine lisible dont le catalogue peut
diverger. La restauration qualifie le snapshot et la cible. Elle
peut ensuite écrire le suivi dans la source lisible sans qualifier
celle-ci. ROOT affecte un témoin synthétique à
`/root/m3_mysql_principals_spec` (Astra 6.2 Max, Codex2, UUID
`01a221ac-81e7-7560-a1bc-efca3c32883e`, parent ROOT).
La branche `task/g0004-m3/sqlite-source-schema` part de `1563004`
dans le checkout prêté `g0006-m5-gui-socle`, avec
`task/g0004-m3/sqlite-fixtures-core@9c86de6` conservée. Le test doit
vérifier le refus sans écriture de suivi ni création de cible.
ROOT observe le rouge Docker avant tout correctif dans `restore.rs`.

Le témoin `b6e1d42af244bebe02e931c942d405cf5079821f` est rouge.
`cargo test --locked --offline -p unleash-store --test
t_f002_010_backup_restore
t_f002_010_refuses_a_readable_source_with_incompatible_catalogue -- --exact`
renvoie 0/1/0, terminal 101. Le produit accepte une source lisible au
catalogue divergent et crée la cible avec couverture `Complete`.
Astra reçoit la correction de la frontière de validation avant toute
écriture de suivi et la conservation du chemin de la source illisible.
Rouge de restauration (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-source-schema-red-b6e1d42.log`)

Sol remet `868497d735e3ad82ecb90968414180f79a0c6006`.
Le seuil V028 disparaît de la publication et de la préparation de run.
Le module `migrations.rs` qui portait cette seule constante est retiré.
Le filtre de projet et la lecture des versions du catalogue courant
sont conservés. Six fichiers Store et `git diff --check` vert.
ROOT qualifie les suites de plan, brouillon et publication sur le socket.

Les suites de plan et brouillon comptent 13 et 12 réussites. Les cinq
cas `t_f006_009_` du daemon passent. 30/0/0, Rustfmt demande un seul
hunk et termine à 1. Sol le reporte à l’identique sur `c5a805e`.
Banc de publication (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-current-publication-868497d.log`)
Astra remet la qualification de la source avant le rejeu ou l’écriture
sur `7a88811`. ROOT vérifie les deux deltas disjoints et prépare leur
qualification commune sur le même banc.

ROOT porte les deux commits de la source sur `c5a805e`.
`f82f2e72782b1fde02e2a46530ee5bb70026c587` conserve les deux fichiers
du lot source à l’identique. Dans Docker ARM64, Rust 1.94.1, les suites
de création, sauvegarde et restauration, plan, brouillon, capsule et
cinq cas publication sur socket rendent 42/0/0. Rustfmt Store et
Clippy strict `--lib --tests` terminent à 0.
Banc de la composition (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-schema-restoration-composed-f82f2e7.log`)

La revue `/root/m2_admission_compatibility` demande un témoin
de source avec catalogue divergent dans un WAL non checkpointé.
L’ouverture de qualification en lecture-écriture peut modifier
le principal à la fermeture. Les octets d’un principal fermé
proprement sont déjà vérifiés. Astra reprend la branche source
pour vérifier la conservation du principal et du WAL, la classe
du refus et l’absence de cible. ROOT attend ce témoin avant
l’intégration SQLite. Le blocage de rejeu issu d’un manifeste
d’une autre lignée prédate cette modification et reste à qualifier.

### Référence locale absente dans le rapport F006

ROOT réserve `task/g0004-m3/f006-validation-report` depuis
`900d2de` dans le checkout prêté `g0006-m5-cli-op`.
`/root/m2_standards_c2` (Sol 6.2 Max, Codex2, UUID
`01a21c2b-227f-70a1-85b8-03c8874e1fc2`, parent ROOT) possède le
témoin IPC et le raccord du seul service de validation F006.
REQ-COMP-003 et REQ-COMP-010. Une référence locale absente dans
un brouillon doit produire un reçu achevé, un rapport durable
`Invalid` et un diagnostic `Error` avec le pointeur JSON et le nœud.
Le test de la fixture publiée passe ou échoue d’abord sans correctif.
ROOT exécute le filtre dans Docker, qualifie ensuite le correctif
et rend le checkout à `task/g0006-m5/cli-op@d39d8fa` après le dernier
consommateur. Pack `.claude/evidence/g0004-m3/f006-validation-report-20261128/`.

Sur le témoin seul `3314a637c20d9ba854b8431531085b673a9874e3`,
`t_f006_003_validation_persists_unknown_node_after_save -- --exact`
compile dans Docker ARM64 et échoue au point attendu. La validation
renvoie `CapabilityDenied` / `CapabilityUnavailable` après sauvegarde.
Un échec, zéro ignoré, terminal 101. ROOT rend le service à Sol
pour la conversion du diagnostic de nœud absent et retest de la suite.

Sur `2bb58fa12504d29aeee28d884868af161a5144c2`, les dix tests
IPC passent. Rustfmt demande deux hunks dans le témoin. Sol les
porte dans un commit séparé. Les deux agents précédents de revue
vérifient le diff F006 en parallèle. ROOT termine les contrôles
et l’intégration après ces résultats.

Le 28 novembre, ROOT valide le commit formaté
`a76edb703e655170443d41b56dbd46624c390c82` sous Docker Linux ARM64.
Rust 1.94.1. `cargo test --locked --offline -p unleash-daemon --test
t_f006_workflow_draft_ipc` réussit (10/0/0). Le témoin relit un diagnostic
`UnknownNode`, son pointeur et l’identité manquante depuis le rapport
de la révision sauvegardée, après redémarrage. Rustfmt sur les deux
fichiers et `cargo clippy --locked --offline -p unleash-daemon --lib
--test t_f006_workflow_draft_ipc -- -D warnings` passent, terminal 0.
Les deux revues de `2bb58fa` donnent GO et le dernier delta se limite
aux deux hunks sans changement d’assertion.

L’avance locale de `goal/g0004-m3` va de `900d2de` à `a76edb7`.
Empreintes des journaux consultés, dans l’ordre rouge, vert, formaté.
`2157da208d3c3267c5040e4318dd687476e4fa836e13507e610541cd7c6a0252`,
`beb6de63ae9e2b63bedf9a9b6d958d72b8785da575c3ead15eba67e15cf10e8f`,
`6aa4a2d72b7c81d27b1fddd54b108ff2912f6df56a257ffa4e836279e9dc45fd`.
La qualification porte sur les nœuds absents dans une validation
sur catalogue, avec conservation des cas de typage existants.
Les autres passes F006 et la qualification native restent ouvertes.

La branche `task/g0004-m3/f006-validation-report` est retirée par
`git branch -d` après vérification d’intégration. Le checkout prêté
est rendu propre sur `task/g0006-m5/cli-op@d39d8fa`.
Le pack des trois journaux est retiré après transcription, avec
11 977 octets logiques et 13 312 octets alloués.

### Port F005 sur la base M3

Astra `/root/m2_smb_reconcile_astra` rend
`9b7bd17d3db8cf7b2d7c72d1ebff3321de61f857` depuis `900d2de`.
`8eea792` raccorde le bundle d’affectation, son observation F003 et
la lecture sous transaction avant élection. Le second commit porte le
canal V4, le plan et les deux témoins existants. Le delta de 24 fichiers
Rust passe `git diff --check 900d2de 9b7bd17`. Les SQL, les manifestes
et le dossier de conception sont identiques à la base.

ROOT reconstruit le renderer hors ligne et le worker du même SHA dans
Docker. Les trois filtres nommés du parcours précédent passent à nouveau,
3/0/0. Rustfmt relève onze hunks dans trois fichiers, terminal 1.
Clippy demeure à exécuter sur le candidat formaté.
Banc du port (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-worker-current-port-9b7bd17.log`)

`/root/m3_skill_emit_spec` (`01a221e8-1c8a-73d1-a4f2-2c7ae070a48f`)
et `/root/m3_skill_emit_standards` (`01a221e8-55e5-70a3-9186-e4083b92fd0c`)
rendent chacun HOLD, Codex2, parent ROOT. Une deuxième affectation
peut rendre la première observation invisible sur changement de révision
de file. Le rapprochement automatique manque aussi lorsque la preuve
expire avant libération d’un slot. Le nominal à une seule affectation et
ses pins restent vérifiés. Le coût de lecture CAS sous transaction reste
à mesurer. Les deux revues statiques passent `git diff --check`.

ROOT rend le même checkout à Astra 6.2 Max
`/root/m2_smb_reconcile_astra` (UUID `01a2214b-0ddd-7af3-bf0e-7d21e1a6af1e`,
Codex2, parent ROOT). Un commit de formatage précède le témoin seul
de deux affectations. Le premier résultat attendu garde deux observations
liées chacune à sa propre invocation et permet leur admission selon
les tours de la file. ROOT exécute le rouge avant la correction puis
vérifie l’expiration avec une horloge déterministe si la fixture le permet.

Astra rend le format seul `a85149fd98e8b034b86787a1d7cba77f9522c49f`,
`git diff --check` vert. Il prépare le témoin dans
`crates/unleash-daemon/src/start_assignment_tests.rs`, où la fixture
dispose déjà des entrées d’affectation et du port d’élection.

Astra remet `ca129dc62399ae39adfab883aad0ecd0eebcdd45`. Le filtre
`start_assignment_tests::t_f003_005_independent_assignments_remain_eligible_with_their_own_attestations -- --exact`
sur la bibliothèque daemon compile et donne 0/1/0, terminal 101.
Les deux affectations IPC possèdent le document propre à leur bundle.
Le premier tour choisit la plus récente. Le défaut est observé
avec l’horloge manuelle, sans worker ni renouvellement injecté.
Astra corrige la progression par invocation sur le même checkout.
Rouge à deux affectations (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-f003-two-assignments-red-ca129dc.log`)

Le témoin seul `0bafdffbe4fcdf2dda52d55323d0fdfe1a2f0f3f`
avance l’horloge de la fixture de 60 001 ms après la mise en file.
Dans Docker, la commande du banc filtre
`start_assignment_tests::t_f003_005_queued_assignment_renews_its_expired_attestation_before_admission -- --exact`
sur la bibliothèque daemon. Elle compile, exécute une assertion et rend
0/1/0, terminal 101. Le tour est `Idle` alors que la place est disponible
et que l’affectation attend une nouvelle observation.

Astra remet `dfa21eee3e86c9093fac546ca9644030bf4a08a7`. La correction
porte sur la décision d’admission et sa boucle d’observation. ROOT lance
la qualification Docker des deux cas sur ce commit. Le checkout du lot
est propre, Astra a libéré l’écriture et le résultat du correctif reste
à relever.
Rouge à expiration (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-f003-attestation-expired-red-0bafdff.log`)

Sur `dfa21ee`, les deux régressions passent dans la suite de six cas.
Le témoin de redémarrage échoue sur la preuve synthétique dépourvue
d’inventaire valide. Astra conserve les assertions de reçu, de file et
de profil épinglé. `eb9e3be` vérifie le refus de l’ancienne époque et
de la preuve synthétique, puis une seule admission avec la preuve de la
bonne époque. Le même filtre Linux Docker `-p unleash-daemon --lib
start_assignment_tests::` rend 6/0/0. Le banc poursuit la requalification
du worker Rust, du formatage et de Clippy. Campagne sur le correctif et la fixture (`../../../evidence/g0004-m3/f005-native-skill-execution-20261128/docker-f005-admission-worker-eb9e3be.log`)

Le même banc reconstruit le worker Rust et passe les trois filtres F005,
dont l’exécution du skill épinglé par le worker réel de fixture. Total
9/0/0. Rustfmt demande quatre hunks dans deux fichiers et rend 1. ROOT
applique le format exact, puis reprend le contrôle de format et Clippy.

### Préservation des fichiers de la source de restauration

Sur le témoin `26e29da`, Docker reproduit la modification du fichier
principal d’une source divergente lors du refus, avec un WAL en place.
`825baec` qualifie la source en lecture seule avant le rejeu et vérifie
sur la connexion d’écriture que `data_version` reste stable avant
l’engagement du suivi. ROOT compose les deux deltas sur `07a91d9`.
Les cinq cas `t_f002_010_backup_restore` passent, dont les comparaisons
exactes des octets du principal et du WAL. Rustfmt mène à un commit de
formatage seul `6f4bc92`.

L’appui en lecture seule `/root/m3_recovery_entry_spec`, UUID
`01a221f9-9100-7123-b82c-b15f1ee82c7d`, constate que le checkpoint
de fermeture pouvait être réactivé avant un commit en échec. Astra
`/root/m3_mysql_principals_spec` rend `0b7f21c`. Le checkpoint reste inhibé
jusqu’au succès du commit de suivi. Une réactivation différée conserve
le résultat déjà engagé. La panne précise de commit reste à qualifier.
ROOT porte ce delta sur `3f551dc0f5b57d1f03ea8cf136101254945bb23a`.
Campagne SQLite (`../../../evidence/g0004-m3/current-db-schema-20261128/docker-sqlite-source-wal-fix-07a91d9.log`)

Le candidat `3f551dc` passe la suite de restauration, Rustfmt et Clippy
dans Docker, terminal 0. `/root/m3_recovery_entry_spec` confirme l’ordre
de `COMMIT` et du checkpoint après correction. ROOT intègre l’arbre
identique à M4 sur `d3b14e4`. [Résultats et clôture du checkout](../g0005-m4/journal.md#28-novembre--schéma-sqlite-courant-intégré)

### Témoin du verdict d’entrée F008

ROOT prépare `task/g0004-m3/entry-contract-verdict` depuis `a76edb7`
dans `g0006-m5-cli-op`, checkout prêté depuis `d39d8fa`. L’écrivain
`/root/m3_skill_emit_spec` (UUID `01a221e8-1c8a-73d1-a4f2-2c7ae070a48f`,
parent ROOT, compte actif de la session) possède le seul test IPC et
ses helpers locaux. Le flux du projet doit restituer un `ContractEvaluated`
pour la règle obligatoire et les entrées valides de la première tâche,
avec le contrat épinglé. Après redémarrage et rejeu, le même reçu et un
seul événement sont attendus. Le rouge est le verdict durable absent.
ROOT contrôle le test dans Docker avant tout raccord produit.

`74e3bb4e2ffa3dcff0eb16d698ab55e72cc992e1` introduit le seul témoin.
Docker compile le filtre `t_f008_006_persists_entry_rule_verdict_on_start_run`
dans `t_f006_publish_workflow_ipc`, 0/1/0, terminal 101. L’activation de
la tâche et le reçu sont relus après redémarrage. L’assertion signale
« verdict d’entrée durable absent après rejeu ». ROOT rend le même
checkout à l’agent pour le port du témoin sur `250288d` suivi du vrai
évaluateur et de l’engagement du verdict avec StartRun.
Rouge métier (`../../../evidence/g0004-m3/f008-entry-contract-20261128/docker-entry-contract-red-74e3bb4.log`)

### 28 novembre — Exécution du worker F005 intégrée

`a2f4757` conserve les assertions tout en corrigeant les six accès aux
champs JSON signalés par Clippy dans `start_assignment_tests.rs`.
ROOT compose avec M3 `a76edb7` et qualifie le SHA
`250288d599ae151c61e24bcd24b336dee28a7c49`, arbre
`7b8ee0f77a40a74f5cc2ccfbcfec861ccb086ec8`.

Docker Linux ARM64, Rust 1.94.1 et registre verrouillé hors réseau.
Six cas `start_assignment_tests::`, les trois filtres `t_f005_001` et
dix cas `t_f006_workflow_draft_ipc` donnent 19/0/0. Le filtre ignoré
par défaut a exécuté le worker Rust compilé sur ces sources. Le port
`schedule_invocation_worker` produit les octets relus pour la tentative
après réouverture de SQLite. Rustfmt Store et daemon puis Clippy strict
`--lib --tests` sur les deux crates terminent à 0. Le pilote automatique
après `AssignTask`, la reprise de tour avec CAS neuf et la clôture métier
conservent leurs propres preuves.

ROOT avance `goal/g0004-m3` au SHA qualifié. `git branch -d` retire
les deux branches de tâche `native-worker-current-port` et
`native-worker-composition`. L’appui Astra lit le SHA intégré pour
démarrer la tranche du pilote automatique.

### 28 novembre — Verdict d’entrée vérifié après redémarrage

L’agent porte le témoin sur `38f16f2` puis le raccord produit sur `f149c54`.
Le premier passage retrouve l’événement. Il échoue sur la représentation
de l’empreinte attendue. Le témoin `362c705` convertit l’hexadécimal du
profil publié vers le type `Sha256Digest` attendu en IPC et conserve la
comparaison exacte. Le cas ciblé rend 1/0/0 et Rustfmt relève quatre
fichiers. ROOT les formate dans le banc et engage `771fe80`.

Le lanceur canonique `tools/bench/bench.sh … shared` vérifie `771fe80`
sur la même image Docker Linux ARM64 et les mêmes volumes que M2. Le
filtre `t_f008_006_persists_entry_rule_verdict_on_start_run` dans
`t_f006_publish_workflow_ipc` rend 1/0/0. Les contrôles Rustfmt Store et
daemon et Clippy strict, `--lib` Store puis `--lib --test
t_f006_publish_workflow_ipc` daemon, terminent à 0. Le raccord et sa
preuve restent sur `task/g0004-m3/entry-contract-verdict` avant la revue
indépendante. La clôture F008 conserve son propre témoin à produire.


### Intégration du verdict d’entrée F008

La revue indépendante de `/root/m3_skill_emit_standards`
(`01a221e8-55e5-70a3-9186-e4083b92fd0c`) est favorable sur
`771fe804234786df36596b452c3e5839b823a2d3`. Le test T-F008-006 retrouve après
redémarrage l’unique verdict, le contrat publié exact et le même reçu.
Le résultat Docker est 1 réussi, 0 échoué, 0 ignoré. Le formatage et
Clippy strict ciblés terminent à 0. Commandes, avec le registre MySQL
verrouillé du banc et son fichier `source-config.toml` pour Cargo hors ligne :

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_publish_workflow_ipc t_f008_006_persists_entry_rule_verdict_on_start_run -- --exact
cargo +1.94.1 fmt -p unleash-store -p unleash-daemon -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f006_publish_workflow_ipc -- -D warnings
```

ROOT compose sur `goal/g0004-m3` dans le checkout prêté, merge
`765b534e5601a1ae76603973da382656c73bf53e`. L’arbre correspond à l’octet
à celui qualifié `8e8395f4af9e3b7a101a5b01f17c9cf57675520d`.
La ref `task/g0004-m3/entry-contract-verdict` est supprimée avec
`git branch -d`. Le checkout `g0006-m5-cli-op` revient à sa branche
`task/g0006-m5/cli-op` sur `d39d8fac731ee917a43fa5e2651e5de58216c38a`.
Le verdict de clôture, `fail`, `unknown`, les preuves absentes ou purgées
et la campagne ACL/tombstone restent ouverts.


### Témoin du pilote automatique F005

ROOT réutilise le checkout propre `g0006-m5-tui-overview`. La branche
initiale `task/g0006-m5/tui-overview` reste sur `a86b83d`. La branche
de travail `task/g0004-m3/automatic-worker` part de `765b534`.
`/root/m3_skill_emit_spec` (`01a221e8-1c8a-73d1-a4f2-2c7ae070a48f`,
parent ROOT, compte de la session) écrit uniquement le témoin dans
`t_f006_publish_workflow_ipc.rs` et ses helpers locaux. T-F005-001/009,
REQ-WF-001/009 et REQ-AGENT-005. Après `AssignTask` sur le socket, le vrai
worker Rust de la même compilation doit produire une tentative et le
candidat de sortie CAS du skill natif épinglé. Le rejeu et la réouverture
de la base préservent cette tentative. Le test part du témoin du port
privé, avec binaire transmis au démarrage du daemon, sans appel interne
à l’ordonnanceur. ROOT attend le SHA du test avant tout changement produit.

Le rouge est qualifié par ROOT avec `tools/bench/bench.sh … shared`,
image `unleash-bench:1.94.1-bookworm-20261124`, label source
`m3-f005-native-composition-1128`, registre MySQL verrouillé du banc en mode
hors ligne. Le build du binaire `unleash-agent-worker` et le filtre exact
du témoin s'exécutent dans la même prise du verrou. Preuves sous
`g0004-m3/f005-automatic-worker-20261128` dans le dossier d’évidence.
Le checkout sera rendu à la TUI après intégration et acceptation.


#### Rouge métier du démarrage automatique

`a4e99ab42e638605ff56e9035a24edb49d4424c6` porte le test seul. ROOT
utilise le banc partagé et construit `unleash-agent-worker` avant le
filtre exact `t_f005_001_starts_the_worker_after_socket_assignment`
dans `t_f006_publish_workflow_ipc`, avec `--ignored --exact` et le
binaire du même arbre. Les deux commandes Cargo utilisent
`--locked --offline` et le fichier du registre MySQL verrouillé du banc.
Le build du binaire rend 0 et le test atteint `AssignTask`. Zéro réussi,
un échec, zéro ignoré, 13 filtrés, 5,67 s. L’assertion signale
l’absence de tentative native après cinq secondes, terminal 101.
Trace (`../../../evidence/g0004-m3/f005-automatic-worker-20261128/docker-worker-red-a4e99ab.log`)

ROOT confie le raccord de ce résultat à `/root/m3_skill_emit_spec`
sur la même branche. Le worker vient de la configuration du daemon.
L’entrée packagée sélectionne le binaire frère. Le pilote réutilise
le seul ordonnanceur durable, ses entrées et le drain courant.
Le test garde le reçu, le bundle et une seule tentative ordonnée
après rejeu sur le daemon redémarré. Le reste de F005/F008 demeure ouvert.


### Validation nominale et cas de reprise F005

`/root/m3_skill_emit_spec` remet `fa2eee6144adce1476ffc2cfb05470feb3201379`.
`unleashd` trouve le worker frère dans le paquet. Le daemon réveille
un pilote sur les observations et le journal, puis élit via le writer
global. Il n’engage que le candidat portant la preuve exacte du skill
natif. Le témoin injecte le binaire de la même compilation par
`DaemonConfig` et couvre le reçu, le candidat CAS et l’unique tentative
après rejeu et redémarrage ordonné.

Le premier passage Docker donne 14/0/0, Rustfmt relève deux fichiers.
ROOT les formate dans le banc commun et les engage dans
`5ed049e19013b42e4ecd260785fea2b766f7288c`. Sur ce SHA, build du worker,
14 essais IPC dont le nominal F005 et le verdict F008,
Rustfmt Store/daemon et Clippy strict Store/daemon réussissent.
Commandes Cargo hors ligne avec le fichier `source-config.toml`
du registre MySQL préparé dans le banc, sauf Rustfmt :

```sh
cargo +1.94.1 build --locked --offline -p unleash-agent-worker --bin unleash-agent-worker
UNLEASH_TEST_AGENT_WORKER_BIN=/cargo-target/debug/unleash-agent-worker cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_publish_workflow_ipc -- --include-ignored
cargo +1.94.1 fmt -p unleash-store -p unleash-daemon -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-store --lib -- -D warnings
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f006_publish_workflow_ipc -- -D warnings
```

Terminal 0. Sortie du banc (`../../../evidence/g0004-m3/f005-automatic-worker-20261128/docker-worker-5ed049e.log`)

`/root/m3_skill_emit_standards` (`01a221e8-55e5-70a3-9186-e4083b92fd0c`)
rend HOLD sur le fond. Après reprise, la republication d’attestations
peut consommer les quatre lectures et laisser la file sans nouveau
réveil. Une preuve qui expire entre les lectures peut aussi faire tomber
le seul plan sans demander sa réobservation. La découverte du binaire voisin par l’entrée du paquet est vérifiée en lecture du code. ROOT garde le candidat
hors de la branche M3 et redonne le témoin de progression au même agent
sur `5ed049e`. Les tours doivent rester bornés et le drainage annulable.


#### Témoin des affectations déjà en file à Ready

`/root/m3_skill_emit_spec` remet `eecb27a2d29d844545a2729737357ac2b6faf263`
sur `5ed049e` avec le seul test
`t_f005_009_starts_queued_native_workers_after_ready_without_another_command`.
Quatre affectations natives sont préparées avant redémarrage. Après
`Ready`, la fixture s'abonne et relit les candidats, sans autre mutation.
Le worker réel est construit au même SHA et fourni au test dans la même
exécution du banc shared. Le contrôle rouge est lancé par ROOT sur ce SHA.
La fenêtre d'expiration aura un témoin indépendant si le port de lecture
permet de distinguer une preuve expirée d'un skill auquel il ne s'applique pas.


Le test à quatre affectations compile sur `eecb27a` avec le worker construit
dans la même exécution. Un cas exécuté échoue après `Ready` sur
« aucune tentative native au démarrage pour l’affectation », 14 filtrés,
terminal 101. Le deuxième témoin sur
`2c16fe0e3ed0ac1777c180eb69c1b6921b8c6c8f` est
`t_f005_009_signals_reobservation_when_a_native_snapshot_expires_between_reads`.
La preuve est valide à la première lecture et périme ensuite avec la même
révision. Le plan vide arrive sans signal, 0/1/0, 15 filtrés, terminal 101.
Les deux contrôles emploient l’image et le registre communs, chacun au
SHA exact. File au réveil (`../../../evidence/g0004-m3/f005-automatic-worker-20261128/docker-queued-red-eecb27a.log`) · Expiration (`../../../evidence/g0004-m3/f005-automatic-worker-20261128/docker-expired-red-2c16fe0.log`)

Le candidat `4622ba0392acf5e7b7292f8e285896b00e544433` réévalue un
snapshot expiré et reprend le tour après 50 ms si des lectures utiles
restent à faire. Une relecture inchangée s’arrête et le drain a priorité.
Worker et 16 tests IPC donnent 16/0/0, dont les deux témoins. Rustfmt
détecte deux hunks, terminal 1. Clippy reste non exécuté sur ce SHA.
L’agent applique le formatage seul sur
`771dadb78ec48fb1aa82c0b41f93d162d5fdcdbc`. Le même banc lance le
worker et la suite IPC, Rustfmt et Clippy sur ce SHA. ROOT redonne la
revue sur les deux cas à `/root/m3_skill_emit_standards`.


#### Intégration du worker natif et de sa reprise

Sur `771dadb`, le worker, les 16 essais, Rustfmt et Clippy Store
passent. Clippy daemon signale `unnested_or_patterns`, terminal 101.
`7f2e1d9d8f4caf451f2dff6d0159cb04e0e696c0` imbrique le seul motif
sans changer les cas traités et garde tous les témoins. La revue
indépendante `/root/m3_skill_emit_standards` (UUID
`01a221e8-55e5-70a3-9186-e4083b92fd0c`) lève les deux réserves.
La limite de quatre lectures et le drain prioritaire restent présents.
Le témoin à échéance vérifie le signal Store. Le témoin à quatre
affectations exerce le vrai worker et le pilote après `Ready`.

Sur le SHA final, le worker est construit dans Docker en 1,52 s et la
suite IPC en 12,39 s. Le même verrou couvre le binaire et les
16 tests réussis, 0 échec, 0 ignoré en 10,27 s. Rustfmt, Clippy
Store et Clippy daemon stricts rendent 0. La recette et le registre
local restent ceux de `5ed049e`. Terminal du banc 0, journal
`52551e3a50c5e656f259b052de3c0c9dd0849f386b9a524a06ea8532a867f878`.
Vérification exacte (`../../../evidence/g0004-m3/f005-automatic-worker-20261128/docker-worker-7f2e1d9.log`)

ROOT fusionne sur `goal/g0004-m3@dac791110ba354981c761953ac46231290f1265d`,
arbre `36c1106d9565389255cab8c517a09487f3c12f7e` identique au candidat.
La branche de tâche `task/g0004-m3/automatic-worker` est retirée sans
force. La copie Docker exacte est retirée sous verrou après vérification
du SHA et des montages, 254 420 Kio alloués, absence vérifiée.
Le verdict de clôture, les autres parcours et la qualification du jalon
restent ouverts.

Le checkout emprunté `g0006-m5-tui-overview` est rendu à
`task/g0006-m5/tui-overview@a86b83d`, propre y compris les fichiers
ignorés. Le registre confirme 17 worktrees. Le prévol du banc Docker
commun après les retraits confirme Rust 1.94.1, Node 22.23.5,
pnpm 10.34.9, GTK3, WebKitGTK et ses écritures, code 0.


### Preuve durable du verdict de sortie F008

ROOT reprend le résultat natif intégré `dac7911`, qui capture la
sortie exacte, et le diagnostic local `353552e` déjà inclus.
`/root/m3_skill_emit_spec` (UUID `01a221e8-1c8a-73d1-a4f2-2c7ae070a48f`,
parent ROOT, compte de session) porte le témoin IPC seul dans le
checkout prêté `g0006-m5-tui-overview`, branche
`task/g0004-m3/f008-output-verdict@dac7911`. REQ-CONTRACT-001/006.
Contrat de clôture requis épinglé, sortie native du worker SHA-256
existant, verdict de sortie par règle relu sur le socket après
redémarrage. Distinguer verdict d’entrée et de sortie, rattacher la
preuve à la tentative et exiger un seul verdict à la reprise.
Le candidat sans persistance doit échouer après capture de la sortie.
ROOT validera le SHA du témoin et construira le worker fourni au test
dans la même exécution de `shared` sur
`unleash-bench:1.94.1-bookworm-20261124`. Label `m3-f008-output-verdict`,
pack `g0004-m3/f008-output-verdict`. Le checkout TUI devra revenir
à `a86b83d` après acceptation.

En parallèle, l’appui `/root/m3_mysql_principals_spec` (UUID
`01a221ac-81e7-7560-a1bc-efca3c32883e`, parent ROOT, compte actif)
rapproche en lecture seule le schéma SQLite direct validé sur
`3f551dc` et les entrées de M3 `dac7911`. ROOT attend la liste
exacte des deltas utiles et de leurs dépendances. Le candidat de
restauration pré-V1 enregistre déjà sa preuve sur M4. Aucun second
écrivain ni nouveau checkout.

Sur `dac791110ba354981c761953ac46231290f1265d`, le Docker `shared`
passe 55 tests du Harness, Rustfmt `-p unleash-harness -- --check`,
Clippy `-p unleash-harness --all-targets -- -D warnings` et rustdoc
`-p unleash-harness --no-deps` avec `RUSTDOCFLAGS=-D warnings`.
Cargo 1.94.1, verrou et registre hors ligne, terminal 0.

Le témoin seul `e95c80bb6822272d14b5e999af79720f645fcd83` est
compilé avec le renderer hors ligne et le worker Rust du même SHA.
`cargo +1.94.1 test --locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-daemon
--test t_f006_publish_workflow_ipc
t_f008_006_persists_completion_rule_verdict_for_native_output -- --ignored --exact`
obtient 0 réussi, 1 échec, 16 filtrés, code 101. L’assertion constate le
verdict de clôture absent après remise authentifiée, reprise et relecture.
Le même écrivain raccorde le verdict au writer courant et à l’identité
de la tentative. Le verdict d’entrée et la transition finale du run gardent
leurs critères distincts.

### Composition du schéma SQLite courant sur M3

ROOT a réservé le checkout existant `g0006-m5-gui-socle`, branche
`task/g0004-m3/sqlite-source-composition@dac7911`. Le précédent candidat
`task/g0004-m3/sqlite-source-schema@0b7f21c` est préservé.
`/root/m3_mysql_principals_spec` (`01a221ac-81e7-7560-a1bc-efca3c32883e`,
parent ROOT, compte actif) est seul écrivain du port Store.
Le delta net qualifié `c6ff4f4..3f551dc` couvre 42 chemins sous
`crates/unleash-store`. Il retire le runner de migration et installe
le catalogue courant à la création. `commands.rs`, `store.rs`,
`workflow_run_plan.rs` et `lib.rs` réconcilient les adaptations F002 avec
l’admission du worker, le verdict d’entrée et les politiques de rôle.
ROOT contrôlera création et ouverture, protection du principal et du WAL
lors d’un refus, puis démarreur, publication et worker sur `shared`,
pack `g0004-m3/sqlite-source-composition`. Aucun nouveau worktree.

Sur `1ff34bfe095443ef10fa3ccf1602ffc71335d599`, le banc exécute 104
cas Store de création, ouverture, sauvegarde, restauration, admission,
brouillon, plan, profil et requête de sauvegarde. Les quatre essais du
démarreur `t_f001_006_startup_barrier`, le cas de publication F006 et
le cas de reprise `t_f005_009_starts_queued_native_workers_after_ready_without_another_command`
avec le vrai binaire réussissent. Total 110, aucun échec ni ignoré,
Rustfmt et Clippy `-p unleash-store --all-targets -- -D warnings`,
terminal Docker 0. Les deux revues du Store confirment les raccords.
ROOT trouve ensuite `open_with_migration_backup` utilisé par cinq
fichiers de tests historiques. Le même écrivain retire ce wrapper
sans consommateur produit et conserve les assertions métier sur le
schéma courant après réouverture. La fusion attend cette preuve.

### Corrections de revue du verdict F008

`2355ad4` s’arrête avant le test sur une utilisation de `role` après
consommation par `pinned_entry_skill` (E0382, terminal 101). `445c6b9`
conserve l’empreinte avant cet appel. Les revues refusent de perdre
le verdict après changement de révision du Run ou d’accepter une
liste incomplète de règles. `576ec31` compare la liste complète des
règles épinglées, applique les contrôles sur le Run actif courant
et remonte l’erreur de persistance. Les deux contre-revues statiques
lèvent leurs réserves. Docker vérifie le SHA exact. La reprise
après échec d’écriture, la diffusion live, les verdicts négatifs sur
socket et la transition métier restent à démontrer séparément.


### Qualification commune du schéma courant et du verdict

Le port SQLite `e8159a083c42db03336bb454950e2bc10d8a1a1f`
retire l’ouverture avec sauvegarde de migration, conserve le DDL
qualifié et convertit trois témoins vers la réouverture courante.
C11 reste entre création et commit. En plus des 110 vérifications
précédentes, trois réouvertures Store, six cas de transaction et
classification, un cas de mapping d’erreur et un cas de démarrage
contrôlé passent. Total 121 réussis, Rustfmt Store et daemon, Clippy
Store `--all-targets`, terminal 0. La revue Spec est verte. La dernière
réserve Standards vise un variant inutilisé. `178149b` le retire sans
changer le mapping de `RestoreIncomplete`.

Sur `576ec31`, trois cas IPC réussissent et un cas parmi six du module
`worker_launch` échoue sur l’entrée de sa fixture, qui omet l’évaluateur
requis pour `StartRun`. `82bc976` reconnecte l’évaluateur et conserve les
assertions V3. Ses trois IPC et six unitaires passent. Le banc s’arrête
sur quatre mises en forme, reprises dans `d472153`.

ROOT réunit `178149b` et `d472153` sur `d1b1d98dc30bb1884758d3e3564f7eb620b18ea3`,
arbre `3d9809ff0b972a4eafa51bc07b9578e490095958`. Le merge résout les
hunks disjoints de `lib.rs` et `workflow_run_plan.rs`. `git diff --check`
réussit. Le même banc Docker enchaîne les vérifications SQLite,
l’ouverture, le worker réel, la publication, la réouverture, trois
chemins verdict/reprise et les contrôles Rustfmt et Clippy ciblés.
ROOT occupe les deux checkouts empruntés jusqu’à l’acceptation et
préserve leurs anciens points de reprise.

Le contrôle commun sur `d1b1d98dc30bb1884758d3e3564f7eb620b18ea3`
termine avec **129 réussis, 0 échec, 0 ignoré**, terminal 0. Cargo
1.94.1 en `--locked --offline --config
/cargo-home/unleash-f002-mysql-locked/source-config.toml`.

- Store. `t_f011_terminal_allocation` et `t_f012_connect_store` filtrés
  par `current_schema_reopens`, `t_f002_001_atomic_commit`,
  `t_f018_015_open_classified`, le test de mapping exact
  `error::tests::test_reason_codes_align_with_error_codes_and_ipc_projection`,
  `t_f002_005_schema_open`, `t_f002_010_backup_restore`,
  `t_f002_010_backup_destination`, `t_f003_admission`, `t_f005_run_plan`,
  `t_f006_workflow_draft`, `t_f012_probe_context`,
  `t_f012_profile_versions` et `t_f018_013_backup_request`.
- Daemon. `t_f001_006_startup_barrier`,
  `t_m1_corrupt_diagnostic` filtre exact
  `corruption_after_readonly_preflight_does_not_start_diagnostic`,
  `--lib worker_launch`, quatre filtres exacts de
  `t_f006_publish_workflow_ipc` pour publication, reprise après Ready,
  verdict d’entrée et verdict de sortie. Les deux filtres worker
  utilisent le vrai `unleash-agent-worker` construit dans la même
  prise, avec `UNLEASH_TEST_AGENT_WORKER_BIN` et `--ignored --exact`.
- Rustfmt `-p unleash-store -p unleash-daemon -- --check`, Clippy Store
  `--all-targets` et Clippy daemon `--lib --test t_f006_publish_workflow_ipc`,
  tous deux avec `-D warnings`. Le dossier décrit le lien de causalité
  et la révision du verdict appliqué à la sortie native.

ROOT intègre sur `d6b4e50b184ee067d2beaf3c4d8fb0079ca98d59`,
arbre testé `3d9809ff0b972a4eafa51bc07b9578e490095958`. Les copies
`m3-sqlite-source-composition` et `m3-f008-output-verdict` sont retirées
sous verrou après contrôle du SHA et du dernier consommateur. Absences
constatées, 250 340 et 250 464 Kio alloués retirés. Le passage M2–M4
retire au total 1 000 072 Kio de copies de sources sur quatre labels.
La reprise après erreur d’écriture du verdict, la diffusion immédiate,
les décisions négatives en IPC et la transition de clôture restent ouvertes.

Les branches `task/g0004-m3/sqlite-source-composition` et
`task/g0004-m3/f008-output-verdict` sont supprimées par `git branch -d`
après confirmation d’ascendance. Les refs sont absentes. Les checkouts
`g0006-m5-gui-socle` et `g0006-m5-tui-overview` reviennent propres à
`task/g0004-m3/sqlite-source-schema@0b7f21c` et
`task/g0006-m5/tui-overview@a86b83d`. Le registre conserve 17 worktrees.
Le prévol `tools/bench/bench.sh preflight shared` confirme les écritures,
Rust 1.94.1, Node 22.23.5, pnpm 10.34.9, GTK3 et WebKitGTK sur le même banc.

La vérification indépendante relit les 21 résultats Cargo, le marqueur
terminal 0, le SHA du candidat et l’arbre du jalon. Elle confirme
129 réussites et zéro échec ou ignoré, sans relancer la campagne.
Après remise et transcription, ROOT clôture huit journaux acceptés
(127 444 octets). Les diagnostics Clippy encore ouverts de M2 et M4
restent dans leurs packs respectifs.

## 29 novembre — Fin normale d’une tâche native avec verdict F008

La lecture d’Astra `/root/m2_smb_reconcile_astra` (`01a2214b-0ddd-7af3-bf0e-7d21e1a6af1e`, Astra 6.2 Max, compte actif, parent ROOT) confirme que le collecteur produit le verdict de sortie sur `d6b4e50`. Le worker attend ensuite la vidange et sa fermeture suit le chemin de réconciliation. Le domaine exige une preuve de fin normale avant la transition et maintient `success_when` comme garde du run.

ROOT prête `g0006-m5-tui-overview` depuis `task/g0006-m5/tui-overview@a86b83d`, branche `task/g0004-m3/native-output-completion@d6b4e50`. Astra prépare le seul témoin `t_f008_006_native_sequence_observes_normal_completion`. Une séquence de fixture appelle le vrai worker `json_sha256@1` et observe l’état terminal avant l’arrêt du daemon. ROOT vérifie l’échec métier avant correction avec le worker du même SHA dans `shared`, sur la même image, label `m3-native-output-completion`, pack `.claude/evidence/g0004-m3/native-output-completion/`. Le contrôle conserve les verdicts négatifs et les règles de preuve. ROOT rend le checkout et retire la branche et la source après intégration vérifiée.

### Rouge de la fin normale d’une séquence native

Sur `cb7a456e19fb23e97f49b9391b7daf1264a9b37f`, `cargo +1.94.1 build --locked --offline -p unleash-agent-worker --bin unleash-agent-worker` et la compilation du témoin réussissent avec le registre SQLx verrouillé du banc. Avec `UNLEASH_TEST_AGENT_WORKER_BIN=/cargo-target/debug/unleash-agent-worker`, le filtre exact `cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f006_publish_workflow_ipc t_f008_006_native_sequence_observes_normal_completion -- --ignored --exact` atteint le verdict puis échoue sur `GetRun`. État `running` au lieu de `succeeded`, un échec, 17 filtrés et terminal 101. Journal du contrôle (`../../../evidence/g0004-m3/native-output-completion/red-cb7a456.log#L1`)

Astra reprend le writer sur ce rouge. La réservation couvre l’extraction de fixture `tests/support/workflow_sequence.rs` et la transition d’étape au démarrage dans `crates/unleash-store/src/admission/worker.rs`. Le prochain résultat est la clôture causale sur le même filtre, avec vérification de la sortie réelle du worker et des gardes.

Astra remet `16de3060573aa5819c534049b2ba15cc2fa38ebc` et libère le checkout propre (`git diff --check` à 0). L’arbre ajoute la transition pour la séquence à une tâche `execute_skill`, worker V4 `json_sha256@1`, sans nouvelle tentative et avec la fin normale observée. La sortie confirme la causalité au même verdict et les preuves sont attendues sur la version exacte, y compris après réouverture et rejeu. Les revues `/root/m3_native_completion_spec` et `/root/m3_native_completion_standards` relisent indépendamment le candidat. ROOT reconstruit le worker du même SHA avec le registre verrouillé. Les verdicts négatifs, la remise après panne et la portée hors séquence conservent leurs critères.

### Nominal et réserves sur le candidat de clôture

ROOT répète la construction du worker et l’essai exact
`t_f008_006_native_sequence_observes_normal_completion` sur `16de306`.
Le banc réutilise le renderer après comparaison du diff d’entrées. Un essai
réussi, zéro échec ou ignoré, 17 filtrés et terminal 0.
Contrôle du nominal (`../../../evidence/g0004-m3/native-output-completion/green-16de306.log#L55`)

La revue Spec demande de borner la projection de `success_when` à ses
entrées prises en charge, ou de lire les entrées et faits épinglés. Elle
relève le lien à établir entre révision du run et verdict. Standards
constate qu’un refus du reducer conserve le bail de la tentative en
réconciliation, puis marque le nettoyage des workers incertain même
après réapage et écriture de la réconciliation. Une tentative indépendante
peut alors rester bloquée. Astra reprend le test de ce cas sur le même
checkout. Diffusion immédiate du curseur, réveil de la file, reprise et
contrôles négatifs gardent leurs preuves à établir.

`18351c19ed935452b268781e37463775adcd09c9` ajoute le seul témoin
`managed_workers::tests::t_f008_006_reconciled_completion_keeps_an_independent_worker_available`.
Le banc réutilise la copie M3, construit le worker du même SHA et
compile le filtre `--lib … -- --ignored --exact` avec le registre SQLx.
La préparation du premier worker rend `Identity` à
`managed_workers.rs:394`. La destruction du writer dans Tokio
interrompt ensuite le test avec terminal 101. Le scénario de refus de
clôture reste à atteindre. Astra reprend la précondition de la fixture
et sa fermeture, avec la vérification d’identité et l’oracle métier
conservés. Résultat (`../../../evidence/g0004-m3/native-output-completion/red-worker-continuity-18351c1.log#L488`)

Astra engage le boot observé avant l’admission et met le propriétaire
du Store hors du runtime Tokio. Sur `d324f8a37a02a904b4edaf194f47a658f4f245cd`,
le témoin atteint le scénario. A est sorti, sa tentative relue en
réconciliation et son bail et sa place restent détenus. Le démarrage
du worker B échoue avec `ProcessExitUnconfirmed`. Un échec,
53 filtrés, terminal 101. Rouge métier (`../../../evidence/g0004-m3/native-output-completion/red-worker-continuity-d324f8a.log#L29`)

`f456bc704cb0f70224f826618bf0b1c9c1deaacb` modifie uniquement
`worker_launch.rs`. Après observation de la sortie normale et
écriture réussie de la réconciliation, le résultat de fermeture
permet une autre exécution. Le refus de clôture reste diagnostiqué
sur la tentative. ROOT rejoue le témoin A/B et le nominal IPC dans
le banc partagé, avec le worker du même SHA et le registre SQLx.

La seconde revue de portée confirme que la définition épinglée
et `WorkerWorkflowTask::inputs()` donnent les littéraux de la tâche.
`RunPlan` et la source `workflow_version` ne fournissent pas un
objet d’entrées du run. Le DSL distingue ces entrées de la tâche.
Le prochain raccord de garde doit établir leurs sources épinglées,
puis couvrir les résultats vrai, faux et inconnu. La projection des
faits autorisés et le lien de révision avec le verdict sont à traiter
dans la même trajectoire de clôture.

Sur `f456bc7`, chacun des deux filtres réussit. Le contrôle groupé
s’arrête ensuite sur le formatage de huit fichiers. La
contre-vérification Standards accepte le traitement du premier
refus et confirme que les écritures et sorties incertaines gardent
leur erreur. ROOT reporte uniquement le résultat de Rustfmt dans
`b90623b283f4c6d48e8642d54adac2f06b031122`.

Sur `b90623b`, `cargo +1.94.1 fmt -p unleash-daemon -p unleash-store
-- --check` est suivi de la construction du vrai worker. Les deux
filtres `managed_workers::tests::t_f008_006_reconciled_completion_keeps_an_independent_worker_available`
et `t_f008_006_native_sequence_observes_normal_completion`, dans
`--lib` et `--test t_f006_publish_workflow_ipc`, passent chacun à
`--ignored --exact`. Deux réussites, aucun échec ni ignoré,
53 et 17 filtrés. Clippy `-p unleash-daemon -p unleash-store --lib
-- -D warnings` réussit. Cargo est verrouillé hors ligne et utilise
le registre SQLx du banc. Terminal 0.
Contrôle au SHA formaté (`../../../evidence/g0004-m3/native-output-completion/green-worker-continuity-b90623b.log#L23`)

La branche de tâche reste le candidat. Astra prépare le témoin
d’une garde `success_when` fausse sur la sortie validée : verdict
`pass`, run `failed/DONE_NOT_MET` avant arrêt puis résultat unique
après réouverture. Les entrées produites pour un run et les faits
restent à raccorder selon leur provenance canonique.

`587d154cf8cab7dfe3412eaf00a32a1646f97951` ajoute le témoin
`t_f008_006_native_sequence_fails_when_validated_output_does_not_meet_done`.
La compilation échoue sur `Uuid::as_uuid` dans le témoin, terminal
101 avant exécution. Astra transmet l’UUID directement dans
`1ea5780ef9613b972e8372293adb83e981fcb806`. ROOT reprend le filtre
`--ignored --exact` avec le worker du même SHA, toujours sur le
banc partagé. Le témoin exige `pass` sur les sorties et un seul
événement `RunTerminated` avec `DONE_NOT_MET`. Après réouverture
et rejeu, il compare le verdict, l’événement et la révision.
Compilation du témoin initial (`../../../evidence/g0004-m3/native-output-completion/negative-done-587d154.log#L444`)

Sur `1ea5780`, le vrai worker observe le verdict `pass` et la tâche
réussit. La garde du run évaluée sur la sortie donne `failed` et un
unique `DONE_NOT_MET`, conservés après réouverture et rejeu. Un test
réussi, zéro échec ou ignoré, 18 filtrés. Rustfmt du daemon et Clippy
strict `-p unleash-daemon --lib --test t_f006_publish_workflow_ipc`
passent, terminal 0. ROOT réutilise la copie `m3-native-output-completion`
et le renderer à entrées identiques. Ce témoin porte sur une sortie
de tâche validée. Les projections `/input` et `/facts` et la garde de
révision gardent leurs preuves propres.
Sortie du témoin (`../../../evidence/g0004-m3/native-output-completion/negative-done-1ea5780.log#L26`)

### Clôture F008 liée à la révision du run

ROOT relit `finish_native_sequence` sur `1ea5780`. Le snapshot lit
la sortie, le binding et le verdict. La garde est évaluée avant
la transaction de clôture. `Completion::commit` lit la révision
courante seulement à l’engagement, ce qui permet de viser une
révision différente de celle de la lecture.

`/root/m2_smb_reconcile_astra` (`01a2214b-0ddd-7af3-bf0e-7d21e1a6af1e`,
Astra 6.2 Max, `frontier`, parent ROOT) écrit le témoin T-F008-006.
Il fait évoluer la révision du run encore `running` pendant la
garde et vérifie un refus sans fin de run ni libération du bail.
Même checkout `g0006-m5-tui-overview`, branche
`task/g0004-m3/native-output-completion`, départ `1ea5780`.
ROOT exécute le filtre sous Docker `shared` sur le label existant
avec le worker du même SHA. Le prochain correctif devra garder le
rejeu de la clôture déjà engagée. Le pack du chantier reste
`.claude/evidence/g0004-m3/native-output-completion/`.

`/root/m3_native_completion_spec` cartographie en parallèle la
provenance du premier fait observable et le signal de réévaluation
d’une garde inconnue. Le plan `workflow_version` ne porte pas de
snapshot `/input`. Le contrat d’automation prévoit une révision de
données et des paramètres épinglés à `CreateRun`. La projection
doit les rattacher au bon type de source. Les littéraux du skill
gardent leur propre contrat.

La revue de `/root/m3_native_completion_spec` trouve le code de
sortie du worker dans `InvocationCompleted`. Cet événement
s’appuie sur le vrai `Child` attendu et permet de remonter à
`ContractEvaluated` puis `InvocationStarted` pour épingler le run,
la tentative, le scope et le manifeste. Le premier chemin de
preuve peut exploiter cette observation après réouverture. Une
source divergente ou indisponible doit laisser la garde inconnue.
`RecordObservation` reste sans handler et la transition domaine
`ResolveBlock` n’est pas raccordée au writer pour `GUARD_UNKNOWN`.
Le prochain témoin doit lever un blocage de done sur la seule
observation rattachée, sans relancer le body.

Le témoin `d8b0061e405f1fa69d3f66a4901ca614e13d2c67` construit
et lance le vrai worker dans `shared` avec le même registre SQLx.
`cargo +1.94.1 test --locked --offline -p unleash-daemon --lib
worker_launch::tests::t_f008_006_refuses_native_sequence_completion_after_run_revision_advances
-- --ignored --exact` exécute un test. Il échoue avant la garde
avec `EvidenceUnavailable("pinned worker output contract unavailable")`,
terminal 101. L’auteur a identifié un binding de fixture dont le
plafond vide invalide le document au redécodage. Il corrige ce seul
témoin en reprenant la définition du nominal. La vérification de
révision reste à établir.
Sortie (`../../../evidence/g0004-m3/native-output-completion/red-run-revision-d8b0061.log#L73`)

`ceed85b0d67c357185eee6e2988176643d854ef3` reprend le seul rôle
`developer` et les règles épinglées du nominal. Le vrai worker
valide sa sortie. Le callback exige la révision `r+1` du run
encore `running`, obtenue par une commande de la fixture. Le
même filtre exact s’exécute sous Docker. Sur ce SHA, il échoue
comme attendu avec un `Ok(EventCursor)` au lieu d’un conflit de
révision. Un test exécuté, un échec, terminal 101.
Rouge de révision (`../../../evidence/g0004-m3/native-output-completion/red-run-revision-ceed85b.log#L502`)

Le même writer reprend `sequence.rs`. Le snapshot doit épingler
la révision de la garde. La transaction compare la révision avant
de modifier le run ou les ressources. Le rejeu d’un événement
déjà engagé reste inchangé. ROOT vérifie le même témoin, le nominal
et le refus `DONE_NOT_MET` après réouverture.

### Intégration de la clôture native F008

Le correctif `eeacfde5e1729a2d054a56d9e2c0c08bdf7febde` lit la
révision dans le snapshot de la garde. Le writer sert le rejeu
causal déjà engagé, puis compare cette révision avant de toucher
au run ou aux ressources. La même révision sert au CAS. Sur
`eeacfde`, Rustfmt demande deux retours à la ligne dans le témoin.
ROOT les applique sur `89e2f582e93a8274e39f2cac441b307ecf1d164a`.

Sur ce SHA, `shared` réutilise l’image
`unleash-bench:1.94.1-bookworm-20261124`, le label M3 et son renderer
compatible. L’invité `/bin/sh -ec` exécute successivement
`cargo +1.94.1 fmt -p unleash-store -p unleash-daemon -- --check` et
`cargo +1.94.1 build -p unleash-agent-worker --bin unleash-agent-worker`.
Le worker construit dans `/cargo-target/debug` est transmis aux
témoins par `UNLEASH_TEST_AGENT_WORKER_BIN`. Les commandes Cargo
de compilation, test et Clippy prennent `--locked --offline` et le
`--config` du registre SQLx du banc avec son `CARGO_HOME` inscriptible.

- `test -p unleash-daemon --lib worker_launch::tests::t_f008_006_refuses_native_sequence_completion_after_run_revision_advances -- --ignored --exact`.
  Un succès, 54 filtrés. La révision r+1 renvoie le conflit attendu.
  Tentative, bail, réservation et watermark restent inchangés.
- `test -p unleash-daemon --lib managed_workers::tests::t_f008_006_reconciled_completion_keeps_an_independent_worker_available -- --ignored --exact`.
  Un succès, 54 filtrés. B démarre après le réapage et la
  réconciliation de A, dont les ressources restent détenues.
- `test -p unleash-daemon --test t_f006_publish_workflow_ipc t_f008_006_native_sequence_ -- --ignored`.
  Deux succès, 17 filtrés. Le vrai daemon restitue la clôture nominale
  et `DONE_NOT_MET` après sortie validée, avec les assertions de
  relecture et de rejeu.
- `clippy -p unleash-store -p unleash-daemon --lib --test t_f006_publish_workflow_ipc -- -D warnings`.
  Succès. Aucun test exécuté ne reste en échec ni ignoré. Terminal 0.

`/root/m3_native_completion_spec` et
`/root/m3_native_completion_standards` acceptent le lien révision
de garde → writer. Standards examine aussi les quatre cas, le
formatage, le dernier contrôle et le terminal au SHA final.
Le journal brut examiné porte l’empreinte
`a93d37957aea21d13bb3c3d45b0a28967033b1182cbe9713f146c6d44f73cb93`.

ROOT intègre sur `goal/g0004-m3@2d372f91a8e312da9c280fdeace012aedee3e05b`.
L’arbre `802d110da59acba887d7231f8a98a1d92cfbfbd6` est identique
au candidat vérifié. Cette tranche couvre la clôture d’une séquence
native à une tâche et borne la garde à la preuve de sortie prise en
charge. L’intervalle antérieur entre `ContractEvaluated` et le
snapshot reste à couvrir. Les projections d’entrées et de faits,
la diffusion immédiate et la reprise sur observation restent ouvertes.

ROOT retire sans force la branche intégrée
`task/g0004-m3/native-output-completion` et confirme son absence.
Le checkout prêté `g0006-m5-tui-overview` revient propre à
`task/g0006-m5/tui-overview@a86b83d`. Les deux journaux bruts de
formatage et de qualification acceptée sont retirés, 15 082 octets
logiques. Les rouges distincts gardent leur trace pour la suite.

### Révision du run entre verdict et snapshot

ROOT prête à nouveau le checkout `g0006-m5-tui-overview`, propre sur
`task/g0006-m5/tui-overview@a86b83d`, pour la branche
`task/g0004-m3/completion-verdict-revision@2d372f9`. Astra
`/root/m2_smb_reconcile_astra` (`01a2214b-0ddd-7af3-bf0e-7d21e1a6af1e`,
6.2 Max, compte actif, parent ROOT) prépare le témoin T-F008-006.
Le vrai worker de fixture engage son verdict à la révision r. Une
seconde commande de fixture avance le run avant le snapshot de garde.
Le témoin exige le conflit r/r+1, un journal sans clôture et la
conservation de la tentative, de sa réservation et de son bail. Il
conserve le cas où le run avance pendant la garde. ROOT exécute le
rouge avant toute correction dans Docker `shared`, sur la même image
et le label `m3-native-output-completion` avec le registre SQLx monté.
Pack `.claude/evidence/g0004-m3/completion-verdict-revision/`. ROOT
intègre le résultat vérifié, retire la branche et rend le prêt.

Le témoin `83b86474d1ed88cea8db42a46ee6503efc3c480c` sépare
la révision du run lue dans l’enveloppe du verdict et celle
de l’invocation dans le payload. Le worker Rust du même SHA
est construit dans Docker. ROOT définit
`UNLEASH_TEST_AGENT_WORKER_BIN=/cargo-target/debug/unleash-agent-worker`
et exécute le filtre du témoin.

```sh
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-daemon --lib worker_launch::tests::t_f008_006_refuses_native_sequence_completion_when_run_advanced_after_verdict -- --ignored --exact
```

La compilation réussit. Le run avance de 2 à 3 avant la garde.
Le témoin obtient un curseur de clôture au lieu du conflit
attendu. Un échec, 55 cas filtrés et terminal 101. Astra reprend
le lecteur du verdict et son contrôle writer. Le rejeu causal
déjà engagé et les deux intervalles de validité restent dans
les critères de qualification.
Rouge métier (`../../../evidence/g0004-m3/completion-verdict-revision/red-83b8647.log`)

## 29 novembre — Tranche « verdict de clôture F008 » intégrée au jalon

ROOT (session ZCode). `goal/g0004-m3` : `2d372f91` → `42b39952` par
fast-forward, sept commits de `task/g0004-m3/completion-verdict-
revision`. La clôture d'une séquence native est refusée (conflit de
révision) quand le run a avancé après la révision enregistrée du verdict
(REQ-CONTRACT-006). Témoin `t_f008_006_refuses_native_sequence_completio
n_when_run_advanced_after_verdict` : rouge réobservé sur `83b86474`
(`red-83b8647-observe.log`, 101), vert sur `04f25c3e` puis `409283a5` et
`42b39952` (`qualify-tranche-42b3995.log`, 0 ; Clippy du workspace à 0).
Remise et journaux : `.claude/evidence/g0004-m3/completion-verdict-
revision/`.

Revues indépendantes. Spécification et avocat du diable : « intégrer
sous conditions » (`reviews/review-spec-devil.md`) — le refus s'ancre
sur la révision enregistrée de l'événement `ContractEvaluated`, aucun
effet partiel avant la transaction, rejeu idempotent. Standards : «
intégrer sous conditions » (`reviews/review-standards.md`) — aucun
constat bloquant. Décision de ROOT : intégrer.

Conditions et leur responsable, pour la réconciliation de M3 sur la
lignée intégrée
(`evidence/g0000-v1/plans/20261129/reconciliation-m3.md`) :

1. Sur la tête `42b39952`, `cargo fmt --all`, `cargo doc` et `cargo test
--workspace` sont `not_run` ; ils sont exécutés par les gates complètes
de la composition (responsable : l'agent de réconciliation).

2. `crates/unleash-agent-worker/src/skill.rs:233` est mal formaté, hors
du diff de la tranche (préexistant) : corrigé dans la réconciliation ;
pas de dérogation.

3. `421e4c83` est un test de caractérisation (rejeu d'une clôture déjà
engagée), vert dès son écriture : accepté comme tel par ROOT, sur l'avis
de la revue Spécification ; son pouvoir discriminant est établi par
lecture seulement.

4. Le journal du jalon s'arrêtait avant le correctif : la présente
section le tient.

5. Deux rouges préexistants du jalon, reproduits sur `83b86474`
(`preexistence-83b8647.log`) : `repro_f018_007` (ordre des contrôles de
restauration, régression réelle depuis `1ff34bfe` : validation du
répertoire de sauvegarde avant le refus de lignée) et `e2e_m0_surfaces`
(délai de 10 s atteint trois fois ; le harnais laisse son `unleashd`).
Les deux sont corrigés côté lignée intégrée (`f7babfc9` sur la lignée M2
pour l'ordre de restauration ; garde `unleash_testkit::OwnedChild` par
`046b434f`) : la réconciliation les reprend.

Écart de forme tracé : la rédaction a emprunté le worktree
`g0006-m5-tui-overview` (nom d'une tâche M5) pour une branche
`g0004-m3`, contrairement à la règle d'appariement des worktrees ; aucun
état non commité de la tâche M5 n'a été déplacé. La branche de tâche
existe aussi sur `origin` à `04f25c3e`, poussée par la session
précédente, bien que `AGENTS.md` §7 la veuille locale : elle y reste
comme sauvegarde, sans nouvelle poussée.

## 29 novembre 2026 — Réconciliation du 29 novembre : fusion dans la lignée intégrée

ROOT confie à l'intégrateur-expert `r3` la fusion de `goal/g0004-m3@42b39952` dans le tronc `task/g0000-v1/integrate-m2@70d38d62` (`dev` + lignée M2 complète), sur la branche `task/g0000-v1/reconcile-m3` (worktree `.claude/worktrees/g0000-v1-reconcile-m3`, étiquette de source `r3` au banc commun). La fusion à blanc donnait 34 fichiers en conflit pour environ 230 hunks.

La fusion `--no-ff` est committée en `d7bf88ee` après résolution manuelle par groupes (store, démon, dossier), avec un instantané `refs/wip/reconcile-m3-<groupe>-<heure UTC>` par groupe. `schema.sql` est le catalogue de M3 (version 30) : la comparaison sémantique des deux catalogues montre que les 366 objets de la lignée M2 s'y retrouvent, dont deux en sur-ensemble strict ; aucune migration, aucun chemin de compatibilité ; l'adaptateur MySQL est conservé. Le Store d'admission et la politique de rôle suivent la structure du tronc (la plus stricte) ; les points d'entrée de M3 (tour du scheduler et renouvellement des observations, admissions natives, verdict d'entrée, échec racine, sélection du backend) sont conservés par-dessus. Le détail par fichier figure dans la remise.

Les corrections suivent en commits à une intention chacune, jusqu'à `96cb5ba6`. Aucun test n'est supprimé ni affaibli ; la suite d'affectation de M3 est conservée intégralement dans `start_assignment_attestation_tests.rs`. Les gates de la tête, les rouges diagnostiqués et les questions `Q-R3-n` sont consignés dans `.claude/evidence/g0000-v1/reconcile-m3/REMISE.md` ; `cargo deny check` reste `not_run` de ce côté (porté par ROOT).

## 1er décembre 2026 — Consolidation M3 sur `dev@f4122395` et passage `blocked` sur portes externes

- **Intégration et CI `5/5` (`46656756009`)** : le socle M3 (`F005`, `F006`, `F007`, `F008`, schéma courant ADR-23 `CURRENT_SCHEMA_VERSION = 33`) est intégré sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` avec l'ensemble des suites CI vertes (`t_v1_store_2d/2f`, `t_v1_ipc_3b_c/d`, `t_f005_*`, `t_f006_*`, `t_f007_*`, `t_f008_*`, `workflowRun.test.tsx` `14/14`).
- **Preuves `EV-*` et statut `blocked` (`INV-048`)** : [`qualification/m3/exit.md`](../../../../qualification/m3/exit.md) établi (`14 passed, 34 not_run, 0 failed` sur `48` lignes M3 ; `F004`/`F019` suivies dans [M5](../g0006-m5/goal.md)). Jalon passé de `in_progress` à `blocked` dans l'attente de la décision de campagne nominative `t_fnnn_mmm_*` (`34/48` `not_run`) et des portes externes `EXT-OS`, `EXT-MODEL` et `EXT-MODEL-LOCAL` (MySQL distant et scénarios E2E `B, I, J, K`).
