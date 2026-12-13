# Journal g0000-v1

> Les chemins de preuves en texte simple désignent des pièces historiques absentes du dépôt livré. Le journal conserve leur emplacement et les observations de leur auteur.

- 2026-11-16T23:35:00Z | preflight | Dépôt `Needdoliprane/unleash`, `main@a8a4379`, `rustc 1.94.1`, `uv`, `node v25.6.1`, `macOS 27.2 arm64`. `gh auth status` : jeton invalide pour `Needdoliprane` (`gh auth login -h github.com` requis par l'utilisateur pour inspecter la CI Actions).
- 2026-11-16T23:46:47Z | baseline | Corrections de préflight appliquées (`m0-kickoff.md`, `goal-protocol.md`, `definition-of-done.md`, `goal-journal-template.md`, `.github/workflows/ci.yml`), `regen.py` + `uv run --with jsonschema validate.py .` → `0 errors, 0 warnings` ; `cargo-deny 0.21.0` installé dans `~/.cargo/bin`.
- 2026-11-16T23:49:30Z | git | Branche `dev` créée depuis `main@a8a4379` et baseline R7 (426 fichiers, zéro `.env` ni `.DS_Store`) préparée pour commit et push sur `origin/dev`.
- 2026-11-16T23:50:00Z | programme | Ouverture du goal parent `g0000-v1` et du premier sous-goal `g0001-m0` (Jalon M0).
- 2026-11-17T20:54:37Z | jalon | g0001-m0 → done (dev `59564f2`) ; passage à g0002-m1.
- 2026-11-18T15:04:46Z | préparation M2 | Louis demande l’exécution parallèle avec sous-agents. Le lot F012 indépendant sur les flux SSE bornés et propositions d’outils démarre sur task/g0003-m2/f012-stream, worktree .claude/worktrees/g0003-m2-f012-stream, base goal/g0003-m2@ab2b7ba (dev). Aucun merge vers M1, aucun nouveau Goal natif. Trois writers M1 restent sur leurs lots. À créer, 8 checkouts et 22 665 729 024 octets alloués mesurés (dépôt + nouveau worktree M1, cache Rust, anciens checkouts Antigravity). 9 checkouts après allocation. Clôture après intégration M2 et gates.
- 2026-11-18T15:08:12Z | affectation F012 | /root/m2_stream (01a1ef30-cd14-71c3-9e19-64cb6f7fb23d, parent root Codex2), Terra ultra. Premier acte confirmé dans le checkout réservé. Tests d’abord sur T-F012-004/005/011. Actifs M1 inchangés.
- 2026-11-18T16:13:47Z | préparation M2 | d27a7f3 sur task/g0003-m2/f012-stream. 20 tests OpenAI Responses et Anthropic Messages sur fixtures, rejoués en lecture indépendante ; fmt/clippy/doc ciblés du writer. `/root/m2_stream` (01a1ef30-cd14-71c3-9e19-64cb6f7fb23d, parent root Codex2, Terra ultra) reprend le même worktree pour le banc HTTP local : résultat à EOF, redirection et retry refusés, 429, coupure et autorité avant le socket. Qualification TLS/cloud/routeur durable restent ouvertes. Phase intégrée en M2 seulement.
- 2026-11-18T16:26:22Z | qualification locale M2 | `/root/m2_stream` a rendu sa branche propre sur 80fed5f après 08a6378. 26 tests ciblés, fmt/clippy/doc et cargo deny en ligne verts. Les deux dialectes passent sur serveur HTTP loopback, refus avant socket, redirection et retry empêchés, résultat tronqué inconnu sans proposition. Rustls et vérification plateforme configurés dans le banc ; aucun handshake TLS, budget durable ou fournisseur réel essayé. Intégration réservée à M2.
- 2026-11-18T16:48:33Z | session annexe F003 | Codex2 annexe 01a1ef8c-8bde-7b30-96c5-1c16c767d102 (source native cli, parent d’orchestration 01a1eeb2-a996-7291-9f6d-1e99f6534683) lancé sur demande explicite de Louis dans une PTY et le profil zsh interactif. gpt-6.2-sol / max confirmé dans le contexte du tour, Goal natif actif. Périmètre F003 REQ-AGENT-005/T-F003-005, crate unleash-scheduler et raccord Cargo, branche task/g0003-m2/f003-policy depuis goal/g0003-m2@ab2b7ba. Checkout .claude/worktrees/g0003-m2-f012-stream repris après restitution du writer, résultats F012 préservés dans leur branche. Sélection et réserve Q-15 testées sans simuler admission réelle. ROOT vérifie la remise et intègre sur la branche M2 ; clôture après gates et fin des consommateurs.
- 2026-11-18T17:37:36Z | acceptation annexe F003 | La session Codex2 01a1ef8c-8bde-7b30-96c5-1c16c767d102 gpt-6.2-sol/max a livré a0e3f91 puis le correctif 0731075 dans un nouveau tour du même fil après revue. Goal terminé, terminal fermeture exit 0. Revue indépendante m2_stream GO sur correctifs, rejeu ROOT ciblé 11 PASS et zéro échec/ignoré, fmt/clippy/doc ciblés. Merge local 326e339 dans goal/g0003-m2, contrat Q-15 fb2006b, validate.py 0 erreurs/0 avertissements. Gates workspace macOS arm64 sous-target local partagé g0002-m1-acceptance : cargo fmt --all -- --check, clippy --locked --offline --workspace --all-targets --all-features -D warnings, build --locked --offline des CLI/daemon, cargo test --locked --offline --workspace --all-features --no-fail-fast : 223 PASS, 0 échec/ignoré/filtré, 73 suites, rustdoc -D warnings et cargo deny --offline check exit 0 (44 avertissements, advisories/bans/licenses/sources OK). Premier clippy bloqué faute de frontendDist. Installateur redondant arrêté, actifs du renderer existant réutilisés après égalité de l’arbre Git 3b498d3 et contrôle SHA-256 des 3 fichiers. Portée : décision pure sur snapshot, raccord writer/processus reste ouvert. Pas de publication M2. Le checkout est repris pour F012, prochaine fermeture après intégration de ce lot et fin des consommateurs.
- 2026-11-18T17:49:02Z | acceptation locale F012 | F012 `80fed5f` intégré dans `goal/g0003-m2` en `5a16c4a`, sans conflit sémantique. Cargo.lock comparé aux deux parents : verrou F012 et seule entrée scheduler, aucune version changée par le merge. Rejeu ciblé 26 modèles + 11 scheduler. Gates workspace macOS arm64 sous-target local acceptance : fmt, clippy workspace -D warnings, build CLI/daemon, tests --locked --offline --workspace --all-features --no-fail-fast (249 PASS, 0 échec/ignoré/filtré, 75 suites), rustdoc -D warnings et deny --offline exit 0 (44 avertissements, quatre familles OK). Dossier inchangé depuis fb2006b, validateur réutilisé (0 erreur). Le banc local qualifie parsing, réponses d’outil à EOF, absence de renvoi/interception et issue inconnue. Rustls configuré, handshake TLS réel, raccordement runtime et qualification fournisseur restent ouverts. Owner ROOT, retrait du checkout après contrôle consommateurs et sources.

- 2026-11-18T18:09:10Z | remise annexe M2 reçue ROOT | F003/F012 intégrés sur goal/g0003-m2@5a16c4a ; deux refs privées absentes. Git a signalé .git/config EBUSY sans clés résiduelles. Checkout .claude/worktrees/g0003-m2-f012-stream retiré sans force, absences physique et registre Git vérifiées par ROOT,7 entrées restent ; taille avant69 612 Kio alloués. Cache annexe g0003-m2 retiré par cargo clean après absence de consommateurs,189 360 Kio alloués avant,1 639 fichiers/203,3 Mio logiques, chemin absent. Résultats transmis par ROOT, pas de nouveau nettoyage ni mesure par intégrateur ; autres worktrees/caches préservés.

- 2026-11-18T18:56:55Z | publication M1 | origin/dev vérifié à 85988665786b1b14d1ca5d74a4fbaba9e5cee2b0. 369 tests Rust verts sur ce SHA et dossier 0 erreur. CI GitHub HTTP 404, clôture formelle en attente. Le journal M1 porte résultats et nettoyage. Passage de M2 à in_progress sur goal/g0003-m2, fusion cdb16bd.

- 2026-11-23 | incrément M3 | `goal/g0004-m3@87f47ec` intègre la lecture de l’état et de la version engagée d’un run dans Workflows. Les deux revues, les contrôles ciblés et Chrome sur fixture IPC sont acquis pour la tranche. Le banc Rust reste attendu pour les travaux de moteur, la composition Tauri et la parité TUI. [Journal M3](../g0004-m3/journal.md)

## 24 novembre 2026 — Reprise Codex1 du programme et inventaire Git

ROOT `01a20c32-b785-7a43-a164-4e2b4beb5d33` reprend le programme existant. Le checkout canonique M2 à `a4b5ed0` contient les WIP F003, F011 et F012. La branche M3 est à `167fcf9`. `git ls-remote --heads origin dev` confirme `b7c73bbc41e95cfcd5ec0102ad1f4be0d6021f31`, les lectures du dépôt et des exécutions Actions par `gh` rendent HTTP 404. M0 seul est clos.

`/root/worktree_audit` et `/root/m3_run_path`, Terra 6.1 ultra, ainsi que `/root/m2_resumption`, Sol 6.1 ultra, examinent en parallèle les ressources Git, le raccord F005 et le WIP F012. Les mandats sont sur Codex1 sous cette session. Trois entrées Git. Les deux checkouts historiques Antigravity sont ancestraux à `dev`. Le checkout imbriqué conserve une modification de `recovery_ops.rs` et un test F018 non suivi. Leur dégel automatique contredit la disposition explicite attendue. Aucun retrait qualifié. La branche `offline-recovery-e2e` garde le commit divergent `a7713c1`, dont le blob de test est identique sur `dev`. Les branches divergentes `t03b-terminal-e2e` et `t04-service` conservent leur provenance au canon. Le chemin résiduel de t04 existe, le checkout de t03b est absent.

Mesure bornée du 24 novembre. Le checkout canonique occupe 1 983 133 Kio et le seul cache Cargo historique hors dépôt 36 673 968 Kio. Leur somme dépasse à elle seule le plafond de 25 Go. L’inventaire du cache ne qualifie pas le dernier consommateur. Les candidats sont composés en index privés de périmètre ciblé. Aucun nouveau worktree.

La vue `.claude/state/current-state.md` est ramenée de 15 185 à 5 264 octets en déplaçant les paragraphes et actions du 23 novembre dans les fiches historiques. `current_state.py . --check` confirme la génération cohérente. Le contrôle documentaire en lecture `uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py .` termine à zéro erreur et zéro avertissement. Il couvre 402 fichiers, 500 empreintes, 27 schémas et 3 849 liens. Les validations produit des nouveaux candidats restent ouvertes.

### Première tranche M4 indépendante

`/root/worktree_audit`, Terra 6.1 ultra, identifie le premier cas de T-F010-001 sur `167fcf9`. Le banc `t_m1_revise_project_ipc.rs` crée et révise le projet sur le socket. Le cas à construire rattache un dépôt Git local dont la branche cible est checkout avec un fichier modifié, puis vérifie l’inventaire et `blocked_target_checkout`, avec fichiers et index identiques avant et après. `ListWorktrees` figure au catalogue. Son payload fermé, sa projection et le raccord du daemon restent à spécifier. Cette préparation peut avancer indépendamment des raccords M2 et M3 avant l’essai sous Docker.

ROOT reprend le même agent Terra 6.1 ultra pour rédiger la forme de lecture `ListWorktrees` dans les seules interfaces F010, base `167fcf9`, index privé. Le mandat distingue l’inventaire de worktrees et la décision d’intégration. Les schémas communs, les mutations Git et le test produit restent ouverts.

La revue Spec relève la branche réservée pendant rebase ou bisect et le besoin de borner la réponse. L’auteur corrige ces deux points dans l’arbre privé `c8a1eb8`. Le curseur relit une collecte bornée à couverture explicite. La projection conserve la provenance Git de la branche réservée. Spec accepte le delta. La révision `3e1ba289fa9994293823f35bb54a59372a79dbc2`, blob `9cdbdd87316d9a07af02a7a07426c4d2eb63d734`, reprend les erreurs de curseur et la réautorisation à chaque page de F005. ROOT vérifie le seul diff d’interface et son contrôle statique. Le paquet de proposition (`../../../evidence/g0005-m4/f010-list-worktrees/20261124-contract/`) conserve ce résultat. La propagation aux schémas communs et le premier test IPC dirty restent ouverts.

ROOT confie les variantes fermées de `ListWorktrees` et leurs exemples à `/root/worktree_audit`, Terra 6.1 ultra, sur le même arbre privé. Le travail se déroule en parallèle de la revue F011. Le périmètre couvre la lecture du dépôt attaché et la pagination. Le premier essai sur le socket viendra ensuite avec un checkout humain modifié et la comparaison des fichiers et de l’index avant et après la lecture.

Le contrat de lecture final est scellé dans l’arbre privé `4a2ad64126de6d06d5628aea5846d7715d023a24` sur `167fcf9`. Le périmètre compte huit chemins, dont deux schémas, deux fixtures et leur routage dans le validateur. Spec `/root/m3_composition_spec` et Standards `/root/m3_run_path`, Terra 6.1 ultra, rendent deux avis distincts. L’auteur ferme les tailles des empreintes, le couple HEAD et branche tous deux nuls et le cas du dépôt bare sans checkout. Une omission illisible impose une couverture incomplète. Le schéma de réponse compacté conserve les contraintes d’origine. Spec confirme la correction. ROOT recalcule le diff de périmètre et son contrôle. Le validateur final (`../../../evidence/g0005-m4/f010-list-worktrees/20261124-wire/validate-final.log`) rend 0 erreur et 0 avertissement pour 407 fichiers, 426 empreintes, 27 schémas, 40 documents et 3 819 liens. Le pack conserve aussi les 35 contrôles statiques de forme. La lecture Git, les autorisations et la poursuite réelle du curseur restent à qualifier.

ROOT confie à `/root/m3_run_path`, Terra 6.1 ultra, le premier test de `ListWorktrees` sur ce contrat figé. Le seul chemin de produit est le nouveau fichier de test `crates/unleash-daemon/tests/t_f010_list_worktrees_ipc.rs`. Le test observe sur le socket un dépôt attaché dont un fichier suivi a changé. La branche et l’OID attendus sont établis dans la fixture. Les octets du fichier et de l’index doivent rester identiques après la lecture. La décision d’adoption Q-10 garde son propre essai. Le jalon M4 demeure en préparation.

Spec `/root/m3_composition_spec` et Standards `/root/m3_composition_standards` relisent séparément le premier arbre `252f507`. L’auteur corrige les littéraux Rust du digest, retire l’import inutilisé et borne chaque commande Git de fixture à 15 s avec arrêt à l’annulation. La fixture isole le template et la configuration Git. ROOT vérifie le delta et le seul fichier ajouté dans l’arbre final `791d78a65820ad71ce48581d92ecd70cb317b607`, blob `b04e06933567527bc1d48b02e98e6c5974614504`. `git diff --check` réussit. Le pack du test (`../../../evidence/g0005-m4/f010-list-worktrees/20261124-dirty-ipc-test/`) conserve son index et ses objets privés. Les alternates sont les objets des packs `20261124-wire` et `20261124-contract`, puis ceux du dépôt canonique.

Le test prépare le dépôt et son checkout dirty, attache le dépôt au projet, puis attend la réponse `ListWorktrees` fermée et compare le fichier, l’index, HEAD et la ref. Au prévol du banc Docker, relever Git 2.39 ou supérieur. Exécuter `cargo test --locked -p unleash-daemon --test t_f010_list_worktrees_ipc t_f010_001_lists_dirty_external_worktree_without_mutation -- --exact`. Le premier refus attendu vient du routage absent dans le daemon. Compilation et test restent `not_run`. La pagination, les branches réservées et la disponibilité à l’adoption feront l’objet de preuves distinctes.

### Reprise commune des essais IPC

Les contrats F006 et F010 touchent les mêmes schémas de requête et de réponse ainsi que le routage des fixtures. ROOT charge `/root/worktree_audit`, Terra 6.1 ultra, de composer `bdaff49` et `4a2ad64` à partir de `167fcf9` sans changer les sources Rust ou leur verrou. ROOT charge `/root/m3_run_path`, Terra 6.1 ultra, de préparer un mode de reprise commun après le premier passage F003 puis F005. Les deux tests F006 gardent une seule invocation Cargo. F011 et le test Git F010 gardent chacun leur filtre. Le prévol observe une commande et une écriture avant tout transfert. Un délai d’exécution exige une réconciliation du banc avant poursuite. Les deux remises restent séparées et les prochains essais Rust demeurent `not_run`.

Le contrat composé `6f2189d34a382786d281d7b082e06e3fce77637d` réunit les clauses des deux schémas et les routages de fixtures. Les autres blobs propres à chaque candidat conservent leur identité. La revue Spec de `/root/m3_composition_spec`, Terra 6.1 ultra, ne trouve aucune collision entre variantes ou définitions. Le validateur du dossier composé (`../../../evidence/g0000-v1/ipc-contract-composition/20261124/validate.log`) donne 0 erreur et 0 avertissement pour 415 fichiers, 434 empreintes, 27 schémas et 48 documents. La comparaison des projections et les 35 contrôles de forme F010 réussissent sur cet arbre. La portée réellement appliquée par le daemon reste à observer.

ROOT ajoute uniquement les trois fichiers de test relus à ce contrat dans un index distinct. L’export commun F006/F010 (`../../../evidence/g0000-v1/ipc-contract-composition/20261124/docker/receipt.json`) vient de l’arbre `120f95aefbda7526504d32802fa37e8e306bd01b`. Le verrou Cargo est identique à celui du banc M2/M3. L’archive fait 8 785 920 octets et donne `1cef43141d58bd807d1757d3bcf1d526667ec1ba1d6797e09cb0d11ae706d877`. Treize entrées, dont les trois tests Rust et les deux fichiers de test du contrat F006, concordent avec Git. La suite Python F006 peut lire le même export dans son conteneur. Les essais Docker demeurent `not_run`.

Le script de reprise composé (`../../../evidence/g0000-v1/ipc-contract-composition/20261124-runner/resume-writer.sh`) garde le premier passage F003 puis F005. Après réconciliation de ce passage, `run-independent` séquence F011, les deux exécutables F006 et F010 avec le même registre et target Cargo. Chaque filtre conserve son journal entier. L’étape suivante attend un statut terminal concordant côté invité et la vérification d’inactivité. Git 2.39 ou supérieur est contrôlé avec le même chemin de recherche que la fixture F010. Une sortie Cargo 0 exige la présence unique de chaque cas attendu. Le code 4 signale une preuve de cas manquante ou répétée même si un autre filtre rend 101. Un 101 conserve sa sortie brute pour distinguer compilation et assertion. Une issue indéterminée pendant un filtre arrête le passage, sans relance automatique.

Standards `/root/m3_composition_standards`, Sol 6.1 ultra, accepte les filtres, la garde de reprise et les modes statiques et relève la priorité entre 101 et preuve de cas manquante. La correction finale ne touche que ce classement. ROOT vérifie l’identité du reste au candidat déjà contrôlé. `sh -n` et ShellCheck sortent à 0 sur le SHA-256 final `7788e61762da975d396778703f067fbdcfa2ba16a3d93fd6172f19e85141ddd0`. Les deux modes `verify` ont contrôlé neuf empreintes et leurs blocs restent identiques. Voir les preuves statiques (`../../../evidence/g0000-v1/ipc-contract-composition/20261124-runner/verify-static.log`) et le delta final (`../../../evidence/g0000-v1/ipc-contract-composition/20261124-runner/verify-final.log`). Les modes `run` attendent la qualification du moteur. Le premier passage garde son script en service et la suite utilise le candidat relu.

### Contrat de brouillon et de validation F006 intégré à M3

`goal/g0004-m3@966fa7d` porte la tranche documentaire validée sur l’arbre `aca95609`. Les deux suites Python et les deux essais socket restent `not_run`, sur les candidats conservés. La branche de la tranche intégrée est retirée sans force. [Reçu et décisions du journal M3](../g0004-m3/journal.md#24-novembre-2026--intégration-documentaire-du-brouillon-et-du-rapport-f006)

### Ouverture de M4 par le contrat ListWorktrees

`goal/g0005-m4@fd72e00` intègre les huit chemins documentaires F010 sur M3 à `966fa7d`. Les deux revues confirment l’identité des entrées de validation avec la composition qui a rendu zéro erreur et zéro avertissement. La branche de tâche intégrée est supprimée sans force. M4 passe à `in_progress`. Le premier essai IPC dirty, l’adoption Q-10, F009, F016 et les gates M4 restent ouverts. [Journal M4](../g0005-m4/journal.md)

Les trois index Git temporaires des projections F006 et F010 ont été retirés après les revues et leur intégration. Les arbres vérifiés se résolvent dans les deux commits d’intégration. Les reçus conservent le diff exact, les résultats du validateur et les commits porteurs des essais qui restent à exécuter.

### Candidat F006 de lecture par blocs et état du banc

La tranche de lecture du brouillon dérivé est scellée en `5a883a8`. La revue a isolé une contrainte qui s’appliquait à toute lecture d’artefact. Sa correction cible la variante de brouillon et vérifie qu’une référence de rapport reste recevable par le schéma générique. Le dossier exact passe à zéro erreur et zéro avertissement. Le test Docker du catalogue Rust précède l’intégration de la parité. [Remise F006](../g0004-m3/journal.md#24-novembre-2026--lecture-des-brouillons-dérivés)

`/root/m2_resumption`, Sol 6.1 ultra, rapproche les trois voies de qualification. Desktop affiche encore `stopping` sur la même session à 09:59 UTC. Les deux alternatives autorisées pour exploration restent au prévol macOS, sans moteur démarré. Le premier effet à observer reste une commande exécutée et une écriture vérifiée dans le banc, après le signal de rétablissement coordonné avec Hector. La reprise suit l’ordre F003/F005 puis F011/F006/F010. [Règle de reprise](../../../rules/testing.md)

### Relecture F009 intégrée et sonde de reprise Q-19

M4 intègre le contrat `GetDiscoveryReceipt` en `37d4431`. Le reçu historique, ses états courants et l’historique autorisé sont distincts. Le retour après expiration de curseur impose une nouvelle première page. Deux revues et les contrôles exacts du dossier sont acquis. La branche de tâche intégrée est supprimée. Les essais du daemon et le chemin de lecture pour un reçu dépassant une trame restent ouverts. [Journal M4](../g0005-m4/journal.md)

La sonde Q-19 `f905e524` reconnaît le manifeste Ollama A déjà publié et contrôle le digest du modèle réellement chargé après chaque embedding. La lecture du magasin isolé confirme A. L’essai macOS de changement de template reste `not_run`. Au relevé de 10:20 UTC, Desktop indique toujours `stopping`. [Journal M2](../g0003-m2/journal.md#q-19--reprise-de-la-comparaison-des-templates-ollama)

### Reçu volumineux F009 et clôture d’une branche F006

`d7cd82d` fixe le contrat composé des deux lectures par blocs. Les revues ont fait préciser la production du grand reçu à partir de requêtes bornées et le domaine numérique de la canonisation. Le dossier final passe avec 426 fichiers et 445 empreintes. La qualification Docker et le raccord du daemon restent ouverts. La branche de brouillon F006 `de90357` est supprimée après vérification de son ascendance et du fichier de test dans les deux candidats actifs. À 10:43 UTC, Desktop indique encore `stopping` pour la session déjà observée. [Fiche M4](../g0005-m4/goal.md) · [Journal M3](../g0004-m3/journal.md)

## 24 novembre 2026 — Conditions de reprise des validations

La session Docker Desktop `3a5a0e27-74d7-4e14-b59f-7da356f1a890` reste `stopping` aux relevés de 10:43, 11:16 et 11:28 UTC. Le dernier ping via le socket de `desktop-linux` s’arrête sur le code curl 28 après 5 001 ms et zéro octet. Reçus `dff0a0` et `4c2d41`. Hector coordonne l’incident partagé. Le retour d’expérience RETEX-004 fixe la première preuve de reprise, une commande et une écriture réellement observées dans le même banc.

`/root/m2_resumption` (Sol 6.1 ultra, Codex1) rapproche les rouges Docker de M2 et M3 des correctifs intégrés. Les trois échecs de Connect sont suivis de 808 tests réussis sur `b84116e`. Les essais ouverts F003, F005, F011 et F009 attendent leur premier résultat Docker. F012 et Q-19 attendent le runner dédié pour leurs essais natifs. Le dernier [candidat socket F009](../g0005-m4/journal.md#24-novembre-2026--premier-parcours-socket-f009) est conservé à `5a19f51`.

Le blocage de l’accès au résultat GitHub Actions de M1 est indépendant. Le [journal M1](../g0002-m1/journal.md#24-novembre-2026--accès-à-la-preuve-de-ci) précise les réponses HTTP et le résultat primaire attendu. Git vérifie toujours la publication à `b7c73bb`. Un seul worktree reste enregistré, à `goal/g0003-m2@a4b5ed0`, avec un index commun vide.

Le Goal natif `01a20c32-b785-7a43-a164-4e2b4beb5d33` est passé à `blocked` après trois tours avec la même panne de moteur et épuisement des raccords produit fondés sur un échec Docker observé. La reprise du chemin critique attend le moteur qualifié par Hector ou une capacité Docker autorisée. Le contrôle d’exécution GitHub peut reprendre indépendamment dès qu’un résultat primaire ou un accès en lecture est disponible.

## 24 novembre 2026 — Reprise ROOT ZCode, banc Docker rétabli, premiers résultats réels

**Reprise et réconciliation.** ROOT est la session ZCode (GLM-5.4) ouverte par la mission du 24 novembre. Le Goal natif Codex `01a20c32-b785-7a43-a164-4e2b4beb5d33` reste `blocked` ; son seul processus CLI est dormant depuis 12:29 locale et aucun fichier du checkout n’a changé entre 12:29:36 et la reprise (19:45 locale). Aucun autre processus ne travaille dans le dépôt. Il ne doit pas reprendre en écriture sans réconciliation avec ce journal. Topologie confirmée : `dev` = `origin/dev` = `b7c73bb` ; `goal/g0003-m2` = socle `8598866` + 424 commits ; M3 = M2 + 13 (`966fa7d`) ; M4 = M3 + 4 (`37d4431`). Les seize branches `task/…` ne sont ancêtres d’aucune branche de jalon. Le stash hérité `stash@{0}` (g0002-m1 t01b) est conservé.

**WIP préservé.** Le checkout canonique porte 45 fichiers modifiés et 125 non suivis, 15 206 insertions hors preuves : WIP F003, F011 et F012, état du programme, skills Matt Pocock. Il est instantané sans toucher l’arbre de travail ni l’index : commit `518df3d5e07e81ca961d1053d689959d1d1fa0de` (arbre `d327f124`), ref `refs/wip/g0003-m2-canonical-20261124T19Z`, parent `a4b5ed0`. Propriétaire ROOT ; fin d’usage : retrait de la ref quand le WIP est intégré ou rejeté explicitement. Reçu (`../../../evidence/g0000-v1/bench/20261124/wip-snapshot.log`). `.claude/evidence/` est ajouté au `.git/info/exclude` local pour que les packs de preuves et les rapports d’audit ne soient jamais commités ; aucun fichier de ce dossier n’était suivi.

**Mesure des seuils (19:45 locale).** Un seul checkout enregistré. Registre Cargo global : 1 188 068 Kio pour 851 sources, cache d’outil partagé entre projets, non attribuable au seul dépôt. Aucun cache projet sous `~/.cache`. Les 36 673 968 Kio du matin ne se retrouvent pas comme cache attribuable. Le gel lié à la taille ne se justifie plus sur ces mesures ; le plafond de 25 worktrees et la motivation de chaque création restent applicables.

**Banc Docker rétabli.** Le moteur répond (API HTTP 200 à 18:56Z ; backend relancé à 19:11 locale). Le conteneur hérité `6bff7b50db47` redémarre. RETEX-004 est satisfait dans l’ordre : API, commande exécutée dans le conteneur, écritures vérifiées dans `/work`, `/tmp` et le target Cargo. Les stacks AIFM et Hector ne sont pas touchées ; les ressources Unleash restent nommées `unleash-*`, sans réseau, avec limites de CPU et de mémoire.

**Premier passage réel sur deux candidats dits prêts.** Journal run-m2-m3-20261124T1900Z.log (`../../../evidence/g0000-v1/ipc-contract-composition/20261124-runner/run-m2-m3-20261124T1900Z.log`).

- F003 `9f3dac2` : code 101 à la compilation du harnais privé `unleash-settings-ipc-smoke`, quatre erreurs : `DaemonHandle::test_runtime_state` introuvable (`src/lib.rs:169`, `:313`) et deux inférences de type impossibles (`:171`, `:175`). Aucune assertion n’a été exécutée.
- F005 `f5c87b9` : code 101 à la construction de `gdk-sys`, `gdk-3.0.pc` absent du conteneur hérité. Les tests du daemon dépendent de Tauri par la dépendance de test `unleash-gui` ; le banc hérité ne peut donc pas compiler le daemon.

**RETEX-007 — Qualifier un script de banc par sa première exécution réelle.** `resume-writer.sh` s’est arrêté à son contrôle d’inactivité : `docker top -eo comm=` est refusé par le démon (« Couldn’t find PID field »), qui exige une colonne PID dès que des options `ps` sont fournies. Le script avait passé `sh -n` et ShellCheck, jamais son mode `run`. Correction : `-eo pid,comm`, en-tête ignoré ; SHA-256 `7788e617…` puis `055dc3c4…` ; vérifié sur le banc vivant et par un contre-cas (un banc occupé par `cargo` est refusé, code 1). Quatre autres défauts de mes propres scripts de banc n’ont été visibles qu’à l’exécution : chemin de contexte d’image, nom de source confondu avec le nom de journal, variable non initialisée, apostrophes imbriquées dans un script invité. Règle appliquée : avant une longue série, exécuter chaque chemin du banc sur un cas réel (sortie 0, sortie 1, environnement, outil) et lire le résultat. L’entrée `retours-experience.md` suit la revue documentaire.

**Écart V1 mesuré.** Cartographie déterministe (`../../../evidence/g0000-v1/gap-map/20261124/gap_map.py`) : `traceability.json` (239 exigences), mentions des identifiants `T-…` dans le code de l’arbre de travail et de `goal/g0005-m4`, enregistrements de `qualification/evidence/`. Résultat : 71 tests `T-…` rattachés à un fichier de code sur 239 ; 37 preuves `EV-…` enregistrées, toutes passées, limitées à F001 (10/10), F002 (10/10), F017 (11/12) et F018 (6/10). F004, F006, F007, F008, F009, F010, F013 et F016 n’ont aucun test produit. F003 (4/10), F011 (8/10), F012 (10/18), F019 (4/18), F014 (2/16) et F015 (2/17) sont partiels. Une mention rattache un test ; elle ne prouve ni exécution ni passage. Détail (`../../../evidence/g0000-v1/gap-map/20261124/gap-map.json`).

**Banc reproductible.** Image `unleash-bench:1.94.1-bookworm-20261124` (`sha256:f5a3bf19…`, 2,57 Gio) : `rust:1.94.1-bookworm`, `rustfmt`, `clippy`, `rust-src`, les dépendances GTK et WebKitGTK de la CI, Node 22, pnpm 10.34.9 et son magasin préchargé depuis le verrou du renderer. Dockerfile (`../../../evidence/g0000-v1/bench/20261124/Dockerfile`). Conteneurs `unleash-bench-main-20261124` (4 CPU, 24 Gio) et `unleash-bench-wip-20261124` (3 CPU, 20 Gio), réseau aucun, init Docker, registre Cargo hôte en lecture seule, target dans les volumes `unleash-bench-<nom>-target`. Scripts bench.sh (`../../../evidence/g0000-v1/bench/20261124/bench.sh`) et gates.sh (`../../../evidence/g0000-v1/bench/20261124/gates.sh`), sources transmises par `git archive` puis `tar -m`. Prévols verts ; chaque chemin vérifié par exécution. Premier résultat produit réel : `cargo fmt --all -- --check` code 0 sur `37d4431`.

### Deux références mesurées dans Docker (20:25 UTC)

Journaux complets sous `bench/20261124/logs` (`../../../evidence/g0000-v1/bench/20261124/logs`), un journal par contrôle (`<label>-<contrôle>.log`), avec marqueur de fin `__UNLEASH_BENCH_TERMINAL__`.

| Composition | renderer (install, typecheck, lint, test, build) | fmt | clippy | test | rustdoc |
| --- | --- | --- | --- | --- | --- |
| `goal/g0005-m4@37d4431` | 5 codes 0, 37 tests Vitest | 0 | **101**, 16 erreurs | **101** : 847 réussis, 7 échecs, 28 ignorés | 0 |
| instantané WIP `518df3d` | 5 codes 0 | **1**, 10 écarts dans 3 fichiers | **101**, 19 erreurs | **101**, une erreur de construction | 0 |

- Les 16 erreurs Clippy de M4 sont toutes dans `crates/unleash-daemon/src/start_assignment_tests.rs` (deux attentes de lint non satisfaites parce que `clippy.toml` autorise `unwrap` et `panic` dans les tests, deux littéraux, onze indexations). Le WIP ajoute `take_fixture_host` jamais utilisé (`provider_service_evaluation/controller.rs:241`) et une fonction de test de 107 lignes.
- Les 7 échecs de M4 : trois `t_f011_010_release_*` du binaire `e2e_m2_terminal_recovery` (délai de disponibilité du daemon ou de l'enfant réel), `t_f011_008_t_f011_004_spool_redaction_gap_and_zero_model` (`WouldBlock`), et trois tests de `unleash-protocol` en dérive avec les contrats documentaires M3/M4 (`test_reason_codes_bijection_with_dossier_registries` : 147 paires dans le dossier pour 146 dans le code ; `test_validate_ipc_query_schemas` et `test_validate_list_provider_profiles_contract` : référence `$ref` `urn:ovpt:unleash:discovery-receipt:1` inconnue du registre du validateur). Les quatre premiers n'avaient été qualifiés que sur macOS ; les trois derniers attendent les raccords M3/M4.

### WIP intégré par lots et rédacteurs lancés (20:25 UTC)

Le WIP est découpé en dix commits par lot sur `task/g0003-m2/green-line` (plomberie Git seule, octets de l'instantané ; reçu (`../../../evidence/g0000-v1/bench/20261124/wip-split/commit.log`)) : `8d04679` file F003, `3260068` test F011, `a69b151` protocole F012, `473bf4f` process-host, `43b9e09` routeur de modèles, `0f71177` store, `99456d5` daemon, `94d4b76` documents F012, `3e4a93e` skills Matt Pocock, `1e0d396` état. Pointe `1e0d3964d2c188dd70b3941cbafae071d9bfe870`. Les commits intermédiaires ne compilent pas nécessairement seuls ; la pointe qualifiée le sera après correction.

| Lot | Responsable (niveau `strong`, modèle du type d'agent généraliste) | Worktree et branche | Banc | Résultat attendu | Fermeture |
| --- | --- | --- | --- | --- | --- |
| noyau | rédacteur `green-line core` | `.claude/worktrees/g0003-m2-green-line`, `task/g0003-m2/green-line` | `unleash-bench-wip-20261124` (3 CPU) | zéro diagnostic fmt et Clippy hors lot F012 ; suites daemon, process-host, store F003 au vert ou diagnostiquées | revue, fusion dans `goal/g0003-m2`, retrait du worktree et de la branche |
| F012 | rédacteur `green-line f012` | `.claude/worktrees/g0003-m2-green-line-f012`, `task/g0003-m2/green-line-f012` | `unleash-bench-main-20261124` (4 CPU) | zéro diagnostic fmt et Clippy dans le lot ; suites routeur, protocole, store et daemon F012 au vert ou diagnostiquées | idem |

Périmètres disjoints par fichiers ; un besoin sur le périmètre de l'autre est signalé, jamais écrit. Preuves sous `evidence/g0003-m2/green-line-{core,f012}-20261124/`. Carte du WIP par lot : éclaireur (`../../../evidence/g0000-v1/scouts/wip-lots-map.md`). Écarts relevés à traiter pendant la revue : `InvocationQueued` (Restreint) publié aux `clients` en plus de `harness` dans `invocation_queue.rs:188` ; en production seul le staging après `Authorizing` est branché pour la génération F012.

### Raccords M3 et M4 préparés (lecture seule)

Deux éclaireurs ont établi les plans : F005/F006 (`../../../evidence/g0000-v1/scouts/f005-f006-raccords.md`) et F010/F009 (`../../../evidence/g0000-v1/scouts/f010-f009-raccords.md`). Les trois tests F005/F006 sont rouges pour la même cause : opérations absentes des listes fermées de `auth.rs`. Le test `t_f010_list_worktrees_ipc.rs` n'existe dans aucune ref Git : il n'est que dans l'archive d'export `f006-f010.tar` du pack de preuves. Ils démarrent après fusion de la ligne verte dans M2 puis report dans M3.

### Audit de sécurité run-1 (skill security-audit de Cloudflare)

Profil `quick`, ciblé, « source seulement » (chasseurs et vérificateurs n'exécutent pas la cible), sortie sous `evidence/g0000-v1/security-audit/run-1/` (dossier ignoré via `.git/info/exclude`). Reconnaissance par quatre agents ; registre de couverture de 13 unités validé par l'outil du skill ; 13 chasseurs, 8 résultats remis en conformité par relance du même agent (`covered` n'admet aucun fait non résolu). État : 9 unités couvertes, 4 porteuses de 7 candidats `needs_validation` (un doublon d'empreinte consolidé). Budget proposé porté de 24 à 33 tours d'agent, motif consigné dans `run-metadata.json`. Le critique de couverture puis un vérificateur neuf par candidat sont lancés ; aucun candidat n'est un constat tant qu'il n'est pas validé.

Défauts produit notables relevés par la chasse, hors candidats : après tout `SetPolicy` validé, l'acquisition de terminal, l'entrée terminal et la sauvegarde sont refusées `PolicyDenied` (trois services construisent le broker par `ActionBroker::new`, révision de politique 0 contre la révision du store) ; secret de contrôle de l'hôte dérivé d'un générateur d'identifiants séquentiel ; repli silencieux de `random_32_bytes` vers un hachage si `/dev/urandom` est illisible.

### Accès GitHub

`gh auth status` : jeton du compte par défaut invalide ; `gh run list --branch dev` et `gh api repos/Needdoliprane/unleash` répondent HTTP 404. L'action utilisateur « GitHub Actions » reste le premier prérequis manquant pour la preuve de CI.

### Audit run-1 clos (21:10 UTC)

Sept vérificateurs neufs, un par candidat, dont le rôle est de réfuter. Résultat : **aucune vulnérabilité confirmée**, 4 pistes `needs_validation`, 3 candidats réfutés. Réfutations : le profil Seatbelt en liste de refus (chemin sans appelant de production, fermé par conception jusqu'à qualification) et les deux pistes IPC sans preuve (un pair de même UID non confiné est hors du modèle de menace déclaré et lit de toute façon `admin-proof` ; à conserver comme durcissement). Pistes conservées : répertoire de rendez-vous de repli sous `/tmp` (établi en source, non observé à deux UID) ; écoute non bornée d'un enfant strict (décision d'intention du dossier requise) ; index du spool de journaux (effet IPC allégué réfuté, croissance de l'index confirmée en source) ; verrous npm (deux paquets écartés par les dates du registre, trois à comparer aux listes d'indicateurs). Le critique de couverture a proposé 25 unités manquantes, 24 acceptées : 19 différées, 5 hors périmètre. Les deux validateurs du skill passent : 7 enregistrements, 37 unités. Sortie : `evidence/g0000-v1/security-audit/run-1/` (`REPORT.md`, `NEEDS-VALIDATION.md`, `findings.json`, `coverage-ledger.json`). Passage partiel assumé : profil `quick`, ciblé.

Observation du parent pendant la vérification : `pnpm audit` sur le verrou du renderer rapporte 2 avis critiques (`tinypool` < 2.1.2) et 3 modérés (`vitest`, `@vitest/mocker` < 4.1.12), chaîne de test uniquement. Avec `vitest@4.1.12` dans le verrou, le même audit ne rapporte plus rien (avant (`../../../evidence/g0000-v1/security-audit/run-1/observations/pnpm-audit.log`), après (`../../../evidence/g0003-m2/npm-advisories-20261124/pnpm-audit-after.json`)).

### Tranche « avis npm » lancée (21:10 UTC)

Worktree `.claude/worktrees/g0003-m2-npm-advisories`, branche `task/g0003-m2/npm-advisories` depuis `goal/g0003-m2@a4b5ed0`. Le verrou a été résolu par ROOT dans un conteneur jetable avec réseau (`resolve_lock.sh`), sans monter le partage. Rédacteur `npm advisories` (niveau `standard`) : adapter les 37 tests à vitest 4, passer typecheck, lint, test et build dans le banc `unleash-bench-npm-20261124` (image `unleash-bench:1.94.1-bookworm-20261124-vitest4`). Fermeture : revue, fusion dans `goal/g0003-m2`, retrait du worktree.

Le programme repasse `in_progress` : le blocage Docker est levé.

### Tranches issues de l'audit, à lancer quand un banc se libère

Contrôle de la découpe : entre l'instantané `518df3d` et `1e0d396`, les seuls écarts sont les quatre fichiers d'état de M3 et de M4 laissés hors de la découpe et le présent journal. Les 46 fichiers de code, les documents F012 et les skills sont conservés à l'octet.

| Tranche | Motif et références | Propriétaire et condition |
| --- | --- | --- |
| Révision de politique du broker | `terminal_service.rs:430`, `terminal_input.rs:244` et `backup_service.rs:263` construisent le broker par `ActionBroker::new`, dont la politique garde la révision 0 ; après tout `SetPolicy` validé, l'acquisition de terminal, l'entrée terminal et la sauvegarde sont refusées `PolicyDenied` (REQ-SEC-007). Test absent : `SetPolicy(standard)` puis `AcquireTerminal`, `SendTerminalInput`, `RequestBackup`. | ROOT ; après la ligne verte, TDD dans un banc. |
| Secret de contrôle de l'hôte | Secret initial et secret de transfert dérivés du générateur d'identifiants séquentiel (`terminal_service.rs:593-598`, `terminal_control.rs:410-414`, `provider_service_evaluation.rs:235-238`), au lieu de `HostControlSecret::generate`. | ROOT ; après la ligne verte, TDD. |
| Aléa en échec ouvert | `manifest.rs:504-526` : repli silencieux sur un hachage si `/dev/urandom` est illisible. | ROOT ; après la ligne verte, TDD. |
| Index du spool de journaux | `spool.rs:664-710` : un écart par purge, jamais fusionné ; index entier réécrit avec `fsync` à chaque scellement ; AC-F011-008 attend des bornes. | ROOT ; mesure bornée puis correctif. |
| Répertoire de rendez-vous | Repli sous `/tmp/unleash-<uid>` quand `/run/user/<uid>` manque (`paths.rs:395-402`) ; un autre UID peut pré-créer le nom. | Arbitrage technique en cours (deux experts, puis avocat du diable) ; observation à deux UID dans un conteneur Linux, puis correctif. |
| Écoute d'un enfant strict | Le profil Seatbelt ne refuse que la sortie (`isolation.rs:561-578`) ; l'écoute n'est pas bornée à loopback. | Arbitrage technique en cours ; l'effet sous Seatbelt attend le runner macOS dédié. |

Couverture différée : les 19 unités du critique sont dans `evidence/g0000-v1/security-audit/run-1/coverage-ledger.json` ; le second run les chasse sur la ligne intégrée.

### Décision de Louis du 24 novembre (22 h, heure locale) : la partie OS est pour « demain »

Louis a mis le Goal en pause et écrit : « Pour la partie OS : pour le moment on met en open source, on laisse les gens build. C'est une problématique pour "demain". Mais finalement macOS Apple Silicon (pas macOS Intel), Linux, Windows. Tu peux, en fonction des besoins, déployer plus de sous-agents. »

Ce qui en découle, tel que noté par ROOT :

- **Reporté sur décision de Louis** : la qualification propre à chaque OS — runner macOS dédié, essais natifs Darwin (Seatbelt, PTY, sockets), matrice de `.claude/plans/readiness-checklist.md` (EXT-OS), paquets qualifiés macOS et Ubuntu, signature et notarisation. La publication se fait en source : chacun construit.
- **Cibles finales annoncées** : macOS Apple Silicon, Linux, Windows ; macOS Intel exclu. Windows n'est pas dans la matrice R7 (`.claude/brief/revision-2026-11-16-r7.md`, Q-11) : le dossier et la matrice sont à amender quand le travail sur les OS reprend, sur la parole de Louis.
- **Conséquence pour les critères de sortie** : les critères du programme qui dépendent d'une qualification par OS sont reportés, pas remplis ; ils restent visibles comme tels. Les critères indépendants de l'OS (code, tests dans le banc Linux, contrat, sécurité par revue source, lisibilité du dépôt pour qui construit) restent dus.
- **Moyens** : ROOT peut déployer plus de sous-agents selon les besoins.

Interprétation de ROOT, à confirmer par Louis à la reprise : « la partie OS » désigne la validation native et la distribution par OS, pas les correctifs de code liés à l'OS (décision de contrat et code du profil strict, par exemple), qui peuvent être écrits et relus en source dès maintenant, leur qualification étant reportée.

### Reprise du Goal par Louis (21:28 UTC) : cibles t0 et t1, multiplateforme dès maintenant

Louis relance le Goal avec une consigne précise sur l'OS et la distribution : « t0 : version fonctionnelle sur macOS, ce PC. t1 : une fois qu'une version V1 open source est publiée, ou prête à l'être à 100 % du développement et de la logique, on verra la distribution des binaires. Il faut prendre en compte le multiplateforme dès aujourd'hui, dans le développement, pour les bibliothèques système (Linux, Windows) ; les tests sur les autres plateformes ne seront pas faits dans l'immédiat. » Louis ajoute : gérer le cycle de vie des branches et des worktrees.

Ce que ROOT en retient :

- **t0** : une version fonctionnelle sur le Mac de Louis (Apple Silicon, macOS 27.2). Les preuves propres à ce poste restent dues autant que possible dans les règles du dépôt (Rust dans Docker ; les validations natives Darwin restent signalées `not_run` quand elles ne peuvent pas être produites).
- **Multiplateforme dans le développement, dès maintenant** : Linux et Windows pris en compte pour les bibliothèques système ; les tests sur ces plateformes et la distribution des binaires sont pour t1. Windows rejoint donc les cibles de conception ; macOS Intel reste exclu.
- **Cycle de vie** : fermer les branches et worktrees dès intégration, y compris les seize branches de tâche héritées.
- À consigner dans le dossier (décision de Louis, autorité supérieure) : la matrice de Q-11 et les gates `EXT-OS`, `EXT-DIST`, plus un inventaire multiplateforme du code.

### État au moment de la pause (21:25 UTC)

Aucun lot n'est remis, rien n'est fusionné, rien n'est publié sur `dev`. Huit agents lancés avant la pause terminent leur mandat borné dans des worktrees et des dossiers de preuves qui leurs sont propres : quatre rédacteurs (ligne verte, lot noyau et lot F012 ; avis npm ; banc promu dans `tools/bench/`), un expert exécution native (arbitrage sur le répertoire de rendez-vous) et un avocat du diable (arbitrage sur l'écoute en mode strict), plus les rédacteurs et vérificateurs déjà nommés. Trois avis sont arrivés : répertoire de rendez-vous côté contrats ; écoute en mode strict côté contrats et côté isolation. Le vérificateur relancé sur la piste npm a rendu `needs_validation` : deux faits manquent encore — la fenêtre de la campagne « too-tls » n'a été lue dans aucune source publiée (novembre 2025 vient du seul chasseur), et le journal du parent tronque le champ `scripts` des cinq manifestes, donc l'absence de script d'installation n'est pas établie. Aucun nouveau travail n'est lancé tant que le Goal est en pause. À la reprise : lire la fiche d'orchestration (`../../../evidence/g0000-v1/orchestration.md`), relever les remises, puis revues, gates complètes et fusion dans `goal/g0003-m2`.

### Reprise du Goal par Louis (21:35 UTC) : le développement d'abord

Louis relance le Goal : « l'idée, c'est aussi d'avancer sur le dev », puis, sur l'audit : « pas tout, pas tout le temps ; quand c'est judicieux, avec une intensité adaptée » ; corriger les constats en parallèle, « mais tu dois aussi te concentrer sur le dev… on veut vendre un produit ».

Ce que ROOT retient et fait :

- Priorité au développement. L'audit run-2 (dix-neuf unités différées) attend un moment judicieux, sur la ligne intégrée.
- Trois rédacteurs de développement lancés à 21:50, chacun sur son worktree et son banc : raccords IPC M3 (`ListRuns`, brouillon et publication), raccords IPC M4 (`ListWorktrees`, discovery, dérive du protocole), correctifs de sécurité du daemon (trois tranches issues de l'audit). Trois éclaireurs ont remis les premières tranches de F004, F007/F008 et F016/F013 (`evidence/g0000-v1/scouts/`).
- Arbitrage « réseau strict » clos sans question pour Louis (deux experts et un avocat du diable) : plus petite étape de code maintenant, reste différé à la qualification des OS. L'avocat du diable de l'arbitrage « répertoire de rendez-vous » est lancé.

### Première remise : avis npm du renderer (22:00 UTC)

`task/g0003-m2/npm-advisories@c49f1a45`, un commit au-dessus de `a4b5ed0` : `vitest` 3.2.7 → 4.1.12, verrou limité à la fermeture de `vitest` (deux paquets nouveaux, neuf disparus, treize changements de version), aucun test ni configuration modifiés ; quatre contrôles du renderer verts dans le banc (27 cas dans 5 fichiers, mêmes comptes qu'avant).

Réserves : les dix cas de `workflowRun.test.tsx` de la ligne M4 n'ont jamais tourné sous vitest 4 ; `pnpm audit` n'a pas été rejoué sur le SHA final (verrou de même empreinte que celui qui a été audité) ; la CI ne comporte aucune étape d'audit npm. Relecture indépendante lancée (Spec, Standards, avocat du diable) ; intégration prévue par lot avec la ligne verte.

### Incident de banc : disque de la VM Docker saturé (21:38–22:05 UTC)

- **Constat** (mesuré dans la VM à 21:55) : attente d'E/S à 97 %, aucune attente CPU, charge 32, les sept bancs à 0 % de CPU ; `docker stop` et la création d'un conteneur au-delà de deux minutes. Mémoire hors de cause (53 Go disponibles sur 66). Cause côté Unleash : trois préchauffages lancés en parallèle (transfert de sources, `pnpm install`, liaison des binaires de test). Le disque de la VM est aussi partagé avec des conteneurs d'autres projets de la machine.
- **Décision** : bancs M3 et sécurité arrêtés ; un seul préchauffage à la fois, piloté par une file (`evidence/g0000-v1/bench/20261124/prewarm-queue.sh` : M4, puis M3, puis sécurité). Après l'arrêt, l'attente d'E/S tombe à 65 % : la part des autres charges n'est pas maîtrisable par ROOT. Les rédacteurs M3 et sécurité avancent sans banc (tests rédigés, corrections préparées) et attendent le signal « banc prêt ».
- **Second incident, imputable à ROOT** : j'ai modifié `bench.sh` en place (délais assouplis) à 21:47 UTC pendant que deux préchauffages l'exécutaient. Bash relit un script par morceaux : les deux instances lancées avant la modification ont rendu `line 269: syntax error near unexpected token 'esac'` (code 2) en fin d'étape `renderer-install`, alors que le fichier est sain (268 lignes, empreinte vérifiée). Les commandes invitées ont bien été exécutées ; seul le code de sortie était faux. Règle : ne jamais modifier un script de banc pendant que des bancs l'exécutent ; pour le changer, créer une nouvelle version du fichier ou attendre qu'aucune instance ne tourne. À consigner comme nouveau RETEX ; une relecture unique en mémoire est demandée pour `tools/bench/`.
- **Erreur dans ma propre file, corrigée avant usage** : la condition de boucle sautait le second préchauffage (`-ge 5` au lieu de `-ge 4`), trouvé à la relecture. RETEX-007 s'applique à chaque nouveau script.

Aucun lot n'est fusionné, rien n'est publié sur `dev`.

### Incident majeur : le moteur Docker est vidé (22:06–22:08 UTC)

- **Faits** (journaux `com.docker.backend.log`) : le moteur est arrêté à 22:06:40 et 22:06:55, « engine stopped » à 22:08:13, « engine running » à 22:08:17 ; les réglages de Docker Desktop sont réécrits à 22:08:13 (mémoire 64 → 98 Go, Kubernetes activé en mode kind à quatre nœuds). Louis écrit ensuite : « Pour info j'ai restart la vm de docker. »
- **Conséquence** : après le redémarrage, plus aucun conteneur, volume ni image d'utilisateur, tous projets confondus. Les sept bancs Unleash, leurs volumes de compilation et les deux images du banc sont perdus. Le code n'est pas touché : tout est dans Git.
- **Cause première de la lenteur du soir** : le disque de la VM Docker est sur le partage réseau (`/Volumes/personal_folder/docker/DockerDesktop/Docker.raw`, `smbfs` vers un NAS). La saturation d'E/S mesurée à 21:55 (97 %) vient de là, pas du processeur ni de la mémoire. Les trois préchauffages parallèles de ROOT ont été le déclencheur.
- **Deuxième incident, imputable à ROOT** : `bench.sh` modifié en place à 21:47 UTC pendant que deux préchauffages l'exécutaient. Bash relit un script par morceaux : les deux instances ont rendu `line 269: syntax error near unexpected token 'esac'` (code 2) en fin d'étape `renderer-install`, fichier sain (268 lignes, empreinte vérifiée). Commandes exécutées, code de sortie faux. Règle : ne jamais modifier un script de banc pendant que des bancs l'exécutent ; une relecture unique en mémoire est demandée pour `tools/bench/`.
- **Plafond d'utilisation** : les neuf sous-agents en cours sont arrêtés (« Usage limit reached for 5 hour », remise à zéro annoncée à 2026-11-25 07:38:39). Leurs travaux committés sont conservés ; ROOT continue seul sur le chemin critique. Les revues indépendantes ne peuvent pas être produites d'ici là et restent non exécutées.

### Mission réémise par Louis (22:20 UTC)

Même mission, deux consignes nouvelles : « Pour le Docker partagé, coordonne les mutations avec Hector Ops » et « Respecte la consigne d'arrêt du scénario CLI/PTY explicitement suspendu et de ses données ». ROOT n'a trouvé aucune session Hector ou Ops dans l'application à 22:20 UTC : mutations réduites au minimum et étiquetées, aucun nettoyage global ni redémarrage, à signaler à Louis. Le texte de la consigne d'arrêt n'a pas été retrouvé dans le dépôt ; lecture conservatrice appliquée : aucun scénario natif CLI/PTY sur le Mac, aucune donnée native touchée.

### Reprise en solitaire (22:20–22:35 UTC)

- Reconstruction de l'image du banc une seule fois (`Dockerfile.both`, magasin pnpm des verrous avant et après vitest 4) ; puis un seul banc (`unleash-bench-m2-20261124`, 6 CPU) et les gates complètes enchaînées automatiquement.
- Candidat d'intégration M2 posé par plomberie Git, sans conflit : `task/g0003-m2/integrate-m2@acc8b10` — `d7806f1` réunit le lot noyau (`green-line@2b9ad12`) et le lot F012 (`green-line-f012@38370df`), `acc8b10` ajoute la montée de vitest (`npm-advisories@c49f1a4`). Écart avec `goal/g0003-m2` : 169 fichiers. Gates en cours sur ce candidat ; aucune intégration tant qu'elles ne sont pas lues.

État : rien n'est fusionné dans `goal/g0003-m2`, rien n'est publié sur `dev`.

### Gates du candidat M2 (24 novembre, 23:04 UTC) : candidat figé

Banc `unleash-bench-m2-20261124`, étiquette `m2cand`, SHA `acc8b10f63961edab19f321a8750f4ee3d4d7054`, journaux `evidence/g0000-v1/bench/20261124/logs/m2cand-*.log`.

- Renderer (installation, types, lint, tests, build sous vitest 4.1.12), `cargo fmt --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, rustdoc : code 0.
- `cargo test --workspace --all-features --no-fail-fast` : code 101 ; 157 binaires ; 881 réussis, 7 échecs, 29 ignorés.

Les sept échecs, par cause :

1. et 2. `test_validate_ipc_query_schemas` et `test_validate_list_provider_profiles_contract` (protocole) : le validateur des tests n'inscrit pas les schémas que `ipc-query-response.schema.json` référence (`$ref` vers `ipc-command:2`, posés par `64290ec` le 22 novembre ; déjà rouge sur `a4b5ed0`). Correctif de ROOT sur `task/g0003-m2/fix-m2-gates` : un validateur qui inscrit tous les schémas du dossier ; vérification dans le banc en cours.
3. à 5. `t_f012_inventory_ipc` (trois tests) : délai de reçu de commande de 30 s. Hypothèse à l'épreuve : le binaire `unleash-process-host` est requis et n'est pas construit par `cargo test`.
6. `start_run::t_f012_018_forbidden_run_refuses_agent_task_activation` : `StartRun` accepte un run `model_policy=forbidden` ; `ModelCallsForbidden` n'est produit par aucun code du produit (REQ-MODEL-018). Fonctionnalité à réaliser.
7. `start_assignment_tests::publishes_a_role_model_policy_through_settings` : `SetSettings` refuse `patch.model_policy_version` ; le magasin n'a que la migration `v021` (REQ-MODEL-002). Fonctionnalité à réaliser.

Décision de ROOT, selon le protocole (un résultat rouge retourne au responsable ; seules des tâches revues se composent dans la branche du goal) : le candidat reste figé à `acc8b10`, sans intégration dans `goal/g0003-m2` et sans cascade. Les revues indépendantes restent non exécutées tant que les sous-agents sont indisponibles (plafond d'utilisation, remise à zéro annoncée à 2026-11-25 07:38:39). Les mandats des deux fonctionnalités manquantes sont rédigés dans `evidence/g0003-m2/fix-m2-gates-20261124/` (`mandat-C-modele-interdit.md`, `mandat-D-politique-par-reglages.md`).

Reprises en main par ROOT, faute d'agents : le chantier des correctifs de sécurité (worktree `g0003-m2-secfix`, test rouge `4ece296` committé, correction préparée) ; le worktree `g0003-m2-green-line-f012`, dont le lot est livré et les contrôles restants couverts par les gates du candidat, porte désormais la branche `task/g0003-m2/fix-m2-gates`.

### Correctifs de sécurité menés en solitaire par ROOT (24 novembre, 23:20 UTC – 25 novembre)

Banc `unleash-bench-m2-20261124`, étiquette `secfixdev`, preuves dans `evidence/g0003-m2/secfix-20261124/`. Branche `task/g0003-m2/secfix`, rebasée sans conflit sur `task/g0003-m2/fix-m2-gates@cbf99d4` (candidat M2 plus le correctif du registre des schémas).

1. **Échecs 1 et 2 (registre des schémas)** — correctif `cbf99d4` : un validateur qui inscrit tous les schémas de `.claude/schemas`. Binaire `test_schema_validation` entier vert (`protocol-schema.log`). Deux commits intermédiaires de ROOT ne compilaient pas (durée de vie, puis emprunt déplacé), corrigés avant usage. Hypothèse « binaire de l'hôte requis » pour l'inventaire **réfutée** par l'expérience inverse : les trois tests passent sans le binaire, isolément et dans l'ordre de la campagne.

2. **Sauvegarde refusée après une politique validée (REQ-SEC-007)** — `97e764c` test rouge et helper `unleash_testkit::private_test_dir` ; **rouge observé** sur le commit de test (`t1a-rouge.log` : job `aborted`, action `denied`) ; `78c33be` correction, `83eacfa` mise en forme ; **vert observé** sur la branche rebasée (`v2-t1a.log` : 1 réussi ; `v2-t1a-file.log` : 8 réussis). Le courtier réservé est lié à l'instantané de politique engagé ; l'empreinte de politique engagée est calculée en un seul endroit (`engaged_policy_digest`).

3. **Secret de contrôle d'hôte prévisible (REQ-TERM-003)** — `82bd827` extraction sans changement de comportement et test ; **rouge observé** (`v2-t2.log` : deux générateurs de même graine donnaient le même secret) ; `038bb0f` correction par `HostControlSecret::generate` ; **vert observé** (`v3-t2.log`). Même passage : mise en forme verte, **Clippy du workspace vert** (`v3-clippy.log`), tests des librairies 239 réussis et 1 échec (`v3-lib.log`), uniquement `publishes_a_role_model_policy_through_settings`, fonctionnalité non réalisée.

4. **Aléa en échec ouvert** — `87f2618` test ; correction écrite (source `getrandom`, erreur `RandomSourceUnavailable` au lieu du repli, identifiant de reçu réservé avant tout effet), non committée à cette heure.

Non traité dans ce chantier : même défaut de révision de politique dans `terminal_input.rs` et `terminal_service.rs` (acquisition et saisie de terminal) ; `std::os::unix::fs::PermissionsExt` reste importé dans `terminal_service.rs` (dette multiplateforme).

### 25 novembre — aléa vérifié, retour des sous-agents, reprise en parallèle (00:10–00:35 UTC)

- **Aléa de l'hôte (REQ-TERM-003)** : `87f2618` test (rouge observé par erreur de compilation, `v4-t3.log` : ni la variante d'erreur, ni la source injectable, ni un résultat faillible n'existaient) ; `bff1eb7` correction. Une variante nouvelle doit aussi être projetée vers le format filaire (`to_ipc_error`, `error.rs`) : oublié une fois, vu au premier passage (`v6`), corrigé. **Vérifié (`v7`) : test vert, fmt vert, Clippy du workspace vert, librairies 240 réussis et 1 échec**, ce dernier étant le test de la fonctionnalité « politique de modèle par réglages », en cours de réalisation.
- **Louis lève le plafond d'utilisation** et indique, pour la lenteur du disque : « fais avec… patience, adapte les timeout ». Diagnostic de la VM en lecture seule : aucun processus applicatif n'attend ; seul le journal du disque invité (`jbd2/vda1`) est bloqué, avec 79 à 93 % d'attente d'E/S alors que tous les conteneurs sont inactifs.
- **Bancs** : les volumes Docker étant sur des périphériques distincts, la copie à liens physiques d'un volume compilé est impossible (script retiré). Les bancs de rédacteurs montent désormais le volume de compilation du banc M2 (`UNLEASH_BENCH_TARGET_VOLUME`) : dépendances réutilisées, compilations sérialisées par le verrou de Cargo. `bench.sh` assoupli (empreinte `d837f656…`), modifié hors de toute exécution. Bancs `c`, `d`, `m3`, `m4`, `core` (25 novembre), prévol passé pour chacun.
- **Rédacteurs en cours** : REQ-MODEL-018 (refus de `StartRun` sous politique interdite) ; REQ-MODEL-002 (politique de modèle par les réglages) ; raccords M3 et M4 (repris, décisions transmises) ; REQ-SEC-007 pour les terminaux (worktree des correctifs de sécurité remis à un rédacteur) ; lot noyau (changement non commité à valider) ; outil de banc promu (repris).
- **Revues indépendantes lancées** : Spec et Standards du candidat `a4b5ed0..cbf99d4`, avocat du diable de la composition `a4b5ed0..bff1eb7`, relecture Spec et Standards des correctifs de sécurité écrits par ROOT.
- **Arbitrage « répertoire de rendez-vous »** : verdict de l'avocat du diable rendu (`evidence/g0000-v1/arbitrations/20261124/rendezvous-devils-advocate.md`). Décision de ROOT : réaliser la part Linux (candidat unique `/run/user/<uid>/unleash`, suppression du repli `/tmp`, refus explicite avant toute création), testable dans le banc ; conserver le comportement macOS actuel jusqu'à une qualification native, t0 étant une version fonctionnelle sur le Mac de Louis. Tranche à affecter.

Le routage des modèles n'a pas pu être appliqué aux délégations de cette session : l'outil de sous-agents n'expose pas le choix du modèle.

### 25 novembre — deux défauts de l'outil de banc sur volume partagé, et première exécution de `cargo deny check` (00:45–01:15 UTC)

**Contexte.** Pour réutiliser les dépendances déjà compilées sur un disque lent, ROOT a fait monter le volume de compilation du banc M2 dans six bancs de rédacteurs (00:10 UTC). Deux défauts en sont résultés, tous deux corrigés dans `bench.sh`, chacun posé par renommage pour ne pas déranger les instances en cours.

1. **Binaires déversés écrasés entre bancs** (relevé par le rédacteur du lot noyau) : `target/debug/unleashd` et `unleash-process-host` sont des chemins uniques ; deux bancs aux arbres différents pouvaient se les écraser entre compilation et exécution. Correctif : **verrou global** (empreinte `7b50cd2a…`) — un seul contrôle à la fois, tous bancs confondus, de la compilation à la fin de l'exécution ; dossier créé par `mkdir` sous `.claude/cache/bench/hold`, reprise si le propriétaire n'existe plus. Qualifié par exécution réelle : un contrôle d'un second banc a attendu la fin du premier.
2. **Artefacts liés depuis un autre arbre** (relevé par le rédacteur « politique par réglages », journal `evidence/g0003-m2/settings-policy-20261125/red-existing-cbf99d4.log`) : les noms d'artefacts des crates du workspace ne dépendent pas du chemin des sources (un seul `libunleash_store-<hash>.rlib`, réécrit par plusieurs bancs) et la fraîcheur repose sur les dates ; un banc liait le code d'un autre arbre. Le verrou ne couvrait pas cette réutilisation entre deux contrôles. Correctif : **marque d'arbre** (empreinte `e14e75fd…`) — si `/cargo-target/.unleash-last-tree` n'est pas le répertoire de source du banc, ses sources sont rendues plus récentes que les artefacts partagés, ce qui force la recompilation des crates du dépôt ; les dépendances du registre restent réutilisées.

**Conséquence sur les preuves.** Les contrôles obtenus sur le volume partagé entre 00:17 et 01:09 UTC ne prouvent rien pour les crates qui n'ont pas été recompilées dans le contrôle ; les neuf rédacteurs en ont été prévenus et rejouent ce qui compte. Restent valides les résultats antérieurs à 00:17 UTC (volumes séparés) : gates du candidat M2, correctif du validateur de schémas, vérifications `v2` à `v7` des correctifs de sécurité. Règle de confiance désormais exigée : un vert n'est accepté que si le journal montre `Compiling unleash-<crate>` pour les crates concernés.

**Autres faits de la même période.**
- Une remise de sous-agent corrompue et fabriquée (répertoire de rendez-vous, premier rédacteur) : zéro outil appelé, identifiants incohérents, journaux inventés. Écartée après vérification que le worktree était intact ; rédacteur relancé avec le mandat en fichier. Toute remise est désormais vérifiée contre l'état réel avant d'être tenue pour acquise.
- Le rédacteur du lot noyau a trouvé seul que son changement non commité (prérequis d'hôte natif) aurait fait échouer deux scénarios légitimes ; corrigé avant contrôle (`d4a8cac`).
- Décision de contrat mineure (rédacteur M4) : `CreateProject` et `ReviseProject` rendent un reçu `Accepted` (comportement M1 épinglé) ; les fixtures des tests F010 et F009 sont alignées, en attendant l'effet observable par un sondage borné.
- Relecture npm rendue : « à intégrer sous conditions », rien de bloquant ; elle a révélé un code de sortie sans valeur dans `gates.sh` (corrigé) et l'absence d'étape `pnpm audit` dans la CI (à faire).
- **`cargo deny check` exécuté pour la première fois** (image `unleash-deny:0.22.1`, binaire officiel vérifié par sa somme publiée ; conteneur avec réseau pour la seule base d'avis) sur `task/g0003-m2/secfix@bff1eb7` : `bans`, `licenses` et `sources` verts ; **`advisories` en échec** — `RUSTSEC-2026-0592` (`url` 2.5.8), `RUSTSEC-2026-0594` (`cookie` 0.16.2 et 0.18.2). Journal : `evidence/g0000-v1/bench/20261124/logs/deny-secfix-bff1eb7.log`. Tranche « dépendances » lancée (worktree `g0003-m2-dependency-advisories`).

### 25 novembre — deuxième plafond d'utilisation, reprise, décisions de Louis (06:10–06:35 UTC)

- **Plafond d'utilisation** : tous les sous-agents se sont arrêtés une seconde fois ; Louis a réinitialisé la fenêtre. À 06:11 UTC, ROOT relève l'état réel (quatorze worktrees, quatorze conteneurs, verrou libre, travail de chaque rédacteur intact dans son worktree), reprend les onze agents interrompus dans leur conversation et lance deux tranches issues de la relecture « exigences » : « génération managée de bout en bout » (REQ-MODEL-015, REQ-MODEL-013) et « transport Ollama : délais, refus HTTP, métadonnées, jeton » (REQ-MODEL-014, REQ-MODEL-017). Consigne à tous : remise complète dans `REMISE.md`, réponse en résumé de 15 lignes.
- **Revues du candidat M2 rendues** (`evidence/g0003-m2/review-m2-candidate-20261125/`). Exigences : « sous conditions » — aucune des huit exigences citées n'est pleinement réalisée ; sur 54 tests ajoutés, 31 verts sous Linux, 2 rouges, 21 jamais exécutés (20 réservés à macOS, 1 ignoré) ; la génération managée s'arrête au permis de dispatch. Standards : « à intégrer sous conditions », aucun bloquant ; six corrections mécaniques, dont un appel système Unix dans le démon (`provider_service_evaluation.rs`).
- **Suivi de la relecture des correctifs de sécurité (ROOT)** : branche `task/g0003-m2/secfix-review@f033d3c` — secret de contrôle du service fournisseur tiré de l'aléa du système (rouge puis vert observés), document unique pour l'empreinte de politique engagée (quatre sites), `ProcessPrng` sous Windows, erreur sans code de raison non enregistré, `getrandom` dans les dépendances du workspace. Vérifié dans le banc : mise en forme, secret, sauvegarde, probes du magasin, Clippy du workspace verts ; librairies 241 réussites et 1 échec (REQ-MODEL-002, en cours).
- **Remise du lot noyau** : `task/g0003-m2/green-line@d4a8cac` ; le prérequis d'hôte natif ne casse aucun scénario ; les échecs qui restent viennent des fichiers F012 absents de la branche ou d'attentes sous charge (tous passent isolés). À joindre à la composition.
- **Décisions de Louis** : la signature des commits (`Signed-off-by`) n'a pas d'importance à ses yeux — la règle de signature est annulée ; l'accès GitHub est rétabli (`gh` connecté, dépôt `Needdoliprane/unleash`) — le dépôt compte zéro exécution d'Actions, le push de `dev@b7c73bb` n'a jamais déclenché de CI ; la preuve viendra du prochain push sur `dev`, qui sera la première exécution de l'histoire du dépôt (jobs `ubuntu-latest` et `macos-latest`). Les 20 tests réservés à macOS ne peuvent tourner dans aucun conteneur Linux : ils s'exécuteront sur le runner macOS hébergé de cette CI.

### 25 novembre — troisième plafond d'utilisation, anomalie du partage réseau, reprise à allure tenue (07:00–12:20 UTC)

- **Plafond d'utilisation** : tous les sous-agents se sont arrêtés à 07:12 UTC (le rédacteur « run interdit » à 07:55). Louis a réinitialisé la fenêtre à 11:09 UTC (« reset de la fenetre des 5 heures tu peux reprendre toi et tes sous agents »).
- **Anomalie du partage réseau**, signalée vers 07:00 UTC par le rédacteur M3 (quatre fichiers nouveaux illisibles, `ENXIO`). Contrôles de ROOT, en lecture seule : lecture intégrale de 17 990 fichiers écrits depuis le 24 novembre 20:00 (heure locale), tous lisibles ; `git fsck --full` rendu deux fois au code 10 avec des listes disjointes d'objets « manquants » (11 à 07:01 UTC, 24 à 11:48 UTC), tous relus en entier sans erreur juste après. Conclusion : des lectures refusées de façon transitoire sous charge par le partage ; aucune perte constatée. Un contrôle répété trois fois (12:12–13:03 UTC) a rendu le code 2 à chaque passage, avec 1, 5 puis 4 objets « manquants », tous relus en entier sans erreur : au total 45 objets signalés sur cinq passages, aucun absent ; un contrôle entièrement vert n'est pas obtenable tant que le partage est sous charge. Quatre résidus `.smbdelete…` du 17 novembre (pointes d'anciennes branches, toutes ancêtres de `dev`) et un répertoire d'administration de worktree vide ont été retirés à 12:12 UTC, absence vérifiée. **Ouvert, décision de Louis** : une sauvegarde hors partage de plus de 400 commits qui n'existent que sur ce partage (branche de secours sur son dépôt privé, ou bundle local hors racine projet). Preuves : `evidence/g0000-v1/lifecycle/20261125/`.
- **Décision de ROOT — allure** : treize agents en parallèle ont vidé la fenêtre en une heure (06:15–07:12 UTC) et bloqué ROOT jusqu'à la fenêtre suivante. Désormais cinq rédacteurs au plus en même temps, par ordre du chemin critique ; les autres attendent leur tour, leur travail étant intact dans leur worktree. Le banc n'est pas le goulot : les gates complètes du candidat ont pris 40 minutes (`m2cand-sequence.log`).
- **Docker partagé** : des campagnes d'AIFM et de Hector sont actives sur le même moteur (une vingtaine de conteneurs). Consigne donnée à tous les rédacteurs : ne toucher que les ressources étiquetées `io.unleash.bench`, aucun nettoyage global ni redémarrage, fermer les bancs dès la remise.
- **Reprise à 11:58 UTC** : T1b, réglages (REQ-MODEL-002), run interdit (REQ-MODEL-018), dépendances Cargo, rendez-vous Linux. En attente de place : sauvegarde (état terminal), génération managée, transport Ollama, raccords M3 et M4, outil de banc, analyste du cycle de vie.

### 25 novembre — remises, composition M2 figée, cadence accrue, sauvegarde sur GitHub (13:00–17:30 UTC)

- **Remises vérifiées par ROOT contre l'état réel** (branche, journaux, `Compiling unleash-<crate>` de l'arbre du rédacteur, marqueur terminal, code) : terminaux T1b `task/g0003-m2/secfix@343d364` (rouge puis vert ; fichier terminal 40 réussis ; `fmt`, Clippy du workspace verts) ; dépendances `task/g0003-m2/dependency-advisories@a176e7a` (`cargo deny check` code 0, ignore de `cookie` 0.16.2 borné et daté) ; run interdit `task/g0003-m2/forbidden-run@209ff08` (rouge puis vert au socket et au magasin ; `fmt`, Clippy, `doc` verts). Réglages `a5d24f9` et rendez-vous Linux `2130585` : rédacteurs arrêtés par le plafond à la fin de leurs contrôles ; journaux lus par ROOT ( détails dans `orchestration.md`).
- **Arbitrages de ROOT** : (1) sauvegarde — migration **V022** réservée au motif `PolicyChanged` et variante de `StoreCutpoint` autorisées (le mandat exigeait l'un et l'autre sans les lister) ; (2) génération managée — `broker_writer.rs` ouvert au mandat A pour un port d'observation dédié et un refus net avant lancement ; planificateur de lancement différé à un arbitrage, le dossier fixant « un endpoint déjà géré par l'utilisateur » comme voie initiale ; aucun double de Seatbelt.
- **Banc** : `bench.sh` (`c7de81dc…`) gagne une option `create --tmpfs` ; banc des gates `unleash-bench-gates-20261125` avec `/tmp` en mémoire. Mesure : 11 à 14 ms par fsync sur le disque de la VM, 0,2 ms en tmpfs. **Rétex de ROOT** : deux contrôles intermédiaires avortés par raccourci (étiquette de source omise ; renderer non construit avant Clippy) — un contrôle de composition passe par les commandes du script de gates qualifié.
- **Composition M2** (`evidence/g0000-v1/integration-20261125/`) : sondage par plomberie (`compose-survey.sh`, onze lignes, un seul conflit, sur deux fichiers produits par l'outillage) ; fusions réelles `--no-ff` (`compose-m2.sh`) dans le worktree `g0003-m2-compose` ; contrôles intermédiaires verts sur cinq puis sept lignes (renderer, `fmt`, Clippy du workspace). **Candidat figé `task/g0003-m2/compose-m2@4558667ea6dc83db061621e5500e4f566a3b4c87`** : neuf lignes, `regen.py` sans changement, `validate.py` 0 erreur, 0 avertissement. Gates complètes et `cargo deny` lancés dessus ; trois relecteurs indépendants (exigences, standards, avocat du diable) lancés avec un contexte commun (`evidence/g0003-m2/compose-m2-20261125/`).
- **Partage réseau** : cinq passages de `git fsck --full` ont signalé 45 objets « manquants », tous relus en entier ; quatre résidus `.smbdelete` et un répertoire d'administration vide retirés.
- **Cycle de vie** : rapport de l'analyste (`evidence/g0000-v1/lifecycle/20261125/inherited-branches.md`) — 18 branches héritées : 2 à fermer, 10 à fermer après conservation, 4 à travail unique à intégrer, 2 en attente d'examen. Bancs « dépendances » et « run interdit » fermés (conteneurs et volumes retirés, absence vérifiée).
- **Décisions de Louis (vers 16:50 UTC)** : « tu peux push sur github, le projet est sur github » ; « Ta cible est d'avancer de manière plus agressive vers une v1 ; ton boulot, c'est de pondre le maximum de code, de fonctionnalité de jalon ». **Correction** : le dépôt `Needdoliprane/unleash` est public, et non privé comme écrit précédemment.
- **Sauvegarde hors partage** (`evidence/g0000-v1/backup/20261125/`) : balayage de l'historique non publié (711 commits) — aucun motif de secret, aucun `.env` ; instantanés du travail non commité pris sans toucher aux worktrees ; poussée atomique de 30 branches et de 5 instantanés sur `origin` à 17:13 UTC ; 30 pointes identiques, 0 écart ; `main` (`a8a4379`) et `dev` (`b7c73bb`) inchangés.
- **Cadence** : S2, sauvegarde, génération managée, raccords M3 et M4 repris dans leur conversation ; transport Ollama lancé (mandat B) ; trois planificateurs de jalon (M3, M4, M5) chargés de plans de tranches prêts à lancer.

### 25 novembre — gates et trois revues de la composition M2, correction de ROOT, plans M3, M4 et M5 (17:10–19:15 UTC)

- **Gates de `task/g0003-m2/compose-m2@4558667`** (banc `unleash-bench-gates-20261125`, `/tmp` en mémoire, étiquette `m2comp`) : renderer (installation, types, lint, tests, construction), `cargo fmt --check`, Clippy du workspace, `cargo doc` et `cargo deny check` — code 0. `cargo test --workspace --all-features --no-fail-fast` : code 101 ; 912 réussis, 7 échecs, 31 ignorés. Tous les rouges des campagnes précédentes sont verts (schémas, run interdit, réglages, inventaire).
- **Les sept échecs : un défaut d'une seule ligne, pas de la réunion.** `read_settings_conn` (`crates/unleash-store/src/projects_settings.rs`, vers 876–879) lit `model_policy_history_json` sans garde de version de schéma ; la colonne n'existe qu'à partir de V021 ; défaut apporté par `9d31c39`, premier commit de la ligne « réglages », révélé par la composition. La campagne de cette ligne, lancée sans `--no-fail-fast`, s'était arrêtée au démon et n'avait pas atteint `unleash-store`. Renvoyé à un rédacteur dédié. **Rétex** : le kit du rédacteur exige désormais toute la suite de chaque crate modifiée avant remise ; `bench.sh` écrit la révision exécutée en tête de chaque journal de contrôle.
- **Revue « exigences »** (`evidence/g0003-m2/compose-m2-20261125/SPEC.md`) : « intégrer sous conditions » ; aucun invariant violé dans le périmètre lu ; run interdit conforme (`model_policy` obligatoire dans les schémas v1.1 et v1.2 : le refus d'une définition sans politique lisible est juste) ; rendez-vous Linux : cinq points tenus ; dépendances : « exposition nulle » exacte. **Correction de ROOT** : la remise « run interdit » annonçait à juste titre trois tests unitaires réussis (`t4-unit.log:96-103`) ; ROOT avait lu les lignes d'autres binaires.
- **Revue « standards »** (`STANDARDS.md`) : « intégrer sous conditions » ; aucun `unwrap`, `panic`, `unsafe`, tâche lancée ni appel Unix ajouté en production hors `unleash-platform` ; aucun secret exposé ; aucun test supprimé ni affaibli. Deux autres lectures sans garde de V021 dans la même ligne, et deux lectures latentes de V020 antérieures aux lignes.
- **Avocat du diable** (`DEVIL.md`) : « ne pas intégrer `4558667` ; intégrer la composition sous conditions sur un candidat refigé ». Bloquants 1, 2 et 4 du verdict précédent levés ; bloquant 3 rouvert (campagne rouge). **REQ-MODEL-002 n'est pas acquis** : la politique de modèle de rôle se publie, se révoque et se relit, mais aucun consommateur de production ne la lit ; une révocation n'empêche aucun préparatif ni dispatch, et `AssignTask` ne relit pas la politique du run. Tranche « la politique publiée est appliquée par `AssignTask` » lancée (tests rouges récupérés de `task/g0003-m2/assign-policy-socket-red`). `model_policy=forbidden` : aucune voie d'appel modèle trouvée. Sous `guard_required`, la sauvegarde est refusée par trois barrières (limite produit, M6). Sur la cible t0 (macOS), le repli `/private/tmp` du rendez-vous subsiste, faute de runner macOS.
- **Décisions de ROOT** : intégration locale acceptée sans exécution native macOS, la limite étant inscrite et l'exécution venant du runner macOS de la CI au premier push de `dev`. Reçu des mutations synchrones : le contrat canonique (`ipc-and-apis.md:31`) fait autorité — une commande dont tout l'effet est engagé dans la transaction de son reçu rend `completed` ; l'implémentation M1 rend `Accepted` pour `CreateProject` et `ReviseProject` et un test M1 l'épingle : tranche dédiée après la cascade. Réservations de migrations : V022 sauvegarde (M2), V023 brouillons de workflow (M3), V024 producteur discovery (M4). Lectures de supervision F016 attribuées à M5.
- **Question laissée à Louis (non bloquante)** : la règle « `model_policy=forbidden` interdit tout appel modèle transitif » est confirmée dans le dossier sans être portée par un invariant numéroté ; le code la cite tantôt `INV-018`, tantôt `INV-059`. Veut-il qu'elle devienne un invariant ?
- **À consigner sans délai (conditions des relectures)** : (C3) un run sous politique modèle interdit à entrée non agente ne démarre sous aucune politique — aucun moteur ne démarre un tel run ; résidu de M2. (C5) deux tests de secret ont été réécrits entre leur rouge et leur vert : le test du secret de contrôle (`82bd827` → `038bb0f`) et celui du secret du service fournisseur (`2c6dc0b` → `4d89356`) ; le vert porte sur le test réécrit.
- **Plans de jalon rendus** (`evidence/g0000-v1/plans/20261125/`) : M3 — 78 exigences, 25 partielles, 53 absentes, 18 tranches, 6 étapes contrat ; M4 — 36 exigences, 0 réalisée, 14 partielles, 22 absentes, 19 tranches ; M5 — 41 opérations sur 204 traitées par le démon, aucun espace de la GUI ni de la TUI réalisé, la TUI n'émettant aucune commande IPC, 20 tranches, 10 étapes contrat. Lancement : M5 — socle renderer, socle TUI et Overview, CLI générique `unleash op` ; M3 — socle `unleash-harness`, client typé Workflows ; tranches du moteur (reducer, compilateur, contrats, orchestration, automatisations) au socle et à la relecture de son AST.

### 26 novembre — Reprise des remises GLM/ZCode

Louis demande de poursuivre depuis le travail de GLM. Codex1 reprend le Goal existant `01a20c32-b785-7a43-a164-4e2b4beb5d33` et le suivi `g0000-v1`. Les remises, branches et changements non committés de ZCode sont conservés. La session ZCode et les rédacteurs concernés ont rendu un arrêt sur quota hebdomadaire. Chaque relève reprend son worktree et son dernier effet vérifié.

- **M2.** `task/g0003-m2/compose-m2@bd4df2897` ajoute six commits de `0072f7d` sur deux fichiers Store à la composition `4558667`. Les 7 échecs de migration de `4558667` restent historiques. La suite de branche relue sur `0072f7d` compte 93 réussites, zéro échec, formatage et Clippy à 0. Le log `settings-policy-20261125/fix-final-suite.log` associe le SHA, la recompilation et le terminal. Il reste à qualifier `bd4df2897` avec le banc de composition existant.
- **Affectation M2.** `/root/m2_resumption` (systems implementer, Sol 6.1 ultra pour le raccord IPC et SQLite) a repris le test de `074ef2e` dans `g0003-m2-assign-policy`. Le dernier contrôle compile jusqu'au daemon et s’arrête sur quatre erreurs dans le test. `9cf79230691748fcaf73f622c1cb09e08795e6b9` corrige ces diagnostics sur cinq lignes et garde les assertions. `git diff --check` vaut 0. Le cycle Docker reste à exécuter pour observer les oracles de révocation, de plafond et de profil interdit avant modification du code de production.
- **Génération managée M2.** ROOT reprend `task/g0003-m2/f012-managed-generation` à partir de l’arrêt de compilation de `b819af5`. `545c22c` retire la copie inutilisée de l’empreinte dans le port interne. Le permis et le fait natif restent comparés au marqueur durable avant engagement. Le delta passe `git diff --check`. Le filtre Store `t_f012_015` reste à exécuter dans Docker. [Journal M2](../g0003-m2/journal.md#26-novembre--reprise-de-la-génération-managée-f012)
- **Socle GUI M5.** `/root/m5_gui_fixture` (UI implementer, Terra 6.1 ultra pour l'adaptateur de test) a repris `task/g0006-m5/gui-socle@182d8e7` dans son worktree existant. Le rouge Docker historique est l'import `./fixtureTransport` absent. L’adaptateur est déjà committé par GLM dans `182d8e7` et la revue statique couvre les réponses, les erreurs, le journal et le flux de notifications. `useIpcRead.ts` est identique à la référence M3. Premier résultat restant, le test ciblé `fixtureTransport.test.tsx` sur `182d8e7` dans le banc `unleash-bench-m5gui-20261125`, puis la suite renderer.
- **Client M3.** Le rouge `m3f-rouge-001.log` sur `cb4b133` s’arrête sur `ValidationReportId`. Le raccord GLM parallèle l'avait déjà réexporté en `cf4536c`. ROOT a repris ce seul commit avec provenance sur `task/g0004-m3/client-workflows@568d08a`. Le blob du réexport est identique. Le test client reste à exécuter. Le socle `unleash-harness@0e656a4` conserve le test F006 à lancer avant le décodage.
- **Inventaire M4.** `/root/m3_run_path` (test engineer, Terra 6.1 ultra pour le raccord des fixtures) a corrigé les deux `E0308` observés sur `adeebef` dans `c5b-tests.log`. `e69dc6b` conserve les assertions de `T-F010-001` et corrige deux emprunts. `git diff --check` vaut 0. Compiler et exécuter le test DTO avant de poursuivre le parcours socket.
- **Banc et branches.** À 18:19 UTC, le moteur Docker `86bfe1d3` expose les 22 conteneurs étiquetés Unleash. Le banc des gates `ae290458` est au repos, les ExecIDs Unleash sont nuls et le verrou Cargo est libre. Le prévol d’exécution et d’écriture de RETEX-004 reste à faire avec Ops. Le F003 historique reste `UNKNOWN`. L’audit de cycle de vie a compté 23 entrées Git, racine comprise. Les deux premières branches candidates au retrait restent nécessaires jusqu’à la validation et l’adoption de la composition compatible.
- **Relecture ciblée rendue.** Les deux sessions indépendantes `/root/m2_v021_spec` et `/root/m2_v021_standards` (Sol 6.1 ultra, migrations et politiques durables) ont examiné `4558667...bd4df2897`. Spec accepte le delta sous réserve de la campagne composée et du parcours `AssignTask`. Standards relève zéro défaut de code. Les 93 tests de `0072f7d` couvrent les fichiers Store identiques et leurs oracles ciblés. La composition `bd4df2897` conserve sa propre validation ouverte.
- **Contributions.** La revue Standards a relevé que `CONTRIBUTING.md` exigeait encore `Signed-off-by` malgré la décision de Louis du 25 novembre consignée ci-dessus. Le guide rend désormais cette mention facultative.
- **RETEX du banc.** Les lectures d’archive Docker ont retrouvé les marqueurs `9e529ea` pour C0, `074ef2e` pour AssignTask et `cb4b133` pour le client Workflows. Le diff renderer `9e529ea..182d8e7` ajoute l’adaptateur attendu. Le journal C0 historique écrivait `commit=inconnu`, ce qui rendait nécessaire la réconciliation avec la source du banc. Les prochains essais renderer utiliseront le mode `run` du script existant pour journaliser le SHA à la racine. Le canal TUI de coordination expire avant connexion. ROOT a demandé le créneau Ops et a poursuivi les corrections de code et les revues indépendantes.

### 26 novembre — Raccords M3 et travaux préparatoires M5

- **M3 IPC.** `/root/m2_resumption`, Sol 6.1 ultra, corrige les 16 diagnostics Clippy de `cf4536c` dans les tests d’affectation. ROOT fige `f9d4cb6`. Le portage conserve quatre tests et 50 assertions. Clippy ciblé et preuve IPC restent à exécuter. [Journal M3](../g0004-m3/journal.md#26-novembre-2026--reprise-du-raccord-ipc-de-glm)
- **M5 TUI.** Le contrôle de `9843388` termine à 101 sur six erreurs d’import et de visibilité. `/root/m5_gui_fixture`, Terra 6.1 ultra pour ce raccord mécanique, corrige les trois fichiers du rendu. ROOT fige `660e435`, puis le test de double appui GLM déjà écrit en `57916c4`. Le test cible `t_f015_001_overview` sur le banc `m5tui`. Il utilise un rendu `TestBackend` et un canal en mémoire. Compilation et test restent `not_run`. Diagnostic Docker (`../../../evidence/g0006-m5/tui-overview/m5tui-test-1a-vert.log`)
- **M5 CLI.** `371eea0` fige le harnais de test déjà corrigé localement par GLM après les trois erreurs du contrôle `914f890`. Le brouillon `src/op.rs` conserve son empreinte Git `173105e051bab4d393942247d92259e761850223` et reste non suivi. Le test `t_f015_003_op_replays_same_command_id` utilise un socket de fixture privé et une commande `PauseMission` synthétique. Son premier résultat fonctionnel reste à observer dans le banc `m5cli`. Diagnostic Docker (`../../../evidence/g0006-m5/cli-op/m5cli-red-t_f015_003.log`)
- **M2.** Le suivi distingue maintenant la remise terminal `343d364` déjà prise dans `bd4df2897` et le candidat S2 `c790e83`, qui rend trois réussites et deux échecs sur délai. [Journal M2](../g0003-m2/journal.md#26-novembre--réconciliation-des-remises-terminal-de-glm)
- **Sauvegarde M2.** Les 331 tests du Store et des parcours de sauvegarde réussissent sur `0690ad7`. `92f51f2` reprend la fixture qui concentrait les 20 diagnostics Clippy. Les deux revues sont favorables sur le delta. La validation ciblée de la nouvelle pointe reste ouverte. [Journal M2](../g0003-m2/journal.md#26-novembre--fixture-de-migration-v022-des-sauvegardes)
- **Transport Ollama M2.** `bd24f95` reprend le délai de connexion du travail local de GLM. Le test d’expiration de l’autorisation était le seul échec de la suite à 93 tests sur `d0a7a31`. Le test ciblé Docker reste à exécuter. [Journal M2](../g0003-m2/journal.md#26-novembre--séparation-des-délais-du-transport-ollama)
- **Coordination Docker.** Le contexte Docker local de repli résout le même socket que Desktop. Le canal TUI configuré est toujours inaccessible et l’autre instance locale exige une session authentifiée. Le créneau partagé demandé à Louis reste à confirmer. Les candidats ci-dessus passent le contrôle de diff Git. Leurs validations Docker restent ouvertes.
- **Brouillon M3.** Les quatre succès du brouillon manuel de GLM sont retrouvés sur `f4465ad`. Spec et Standards relèvent le même écart de concordance au port Store. `ef51421` fige trois essais ciblés de refus, à exécuter avant de corriger le writer. Le prochain essai de composition doit couvrir les migrations V022 sauvegarde et V023 brouillons en séquence. [Journal M3](../g0004-m3/journal.md#26-novembre-2026--reprise-du-raccord-ipc-de-glm)
- **Rétro du contrôle.** Le créneau Ops reste le premier raccord à rétablir. La lecture des sorties TUI et M3 a localisé chaque arrêt par la révision de source, le premier diagnostic et le code terminal. La reprise cible une fois chaque filtre concerné via `bench.sh run`, puis les gates de l’arbre à intégrer. Le suivi du résultat conserve son SHA et les étapes réellement exécutées. [Skill `retro`](https://github.com/mattpocock/skills/blob/abeeaf95660ba9e8b7c753eb38f441ca707a8823/skills/engineering/retro/SKILL.md)

### 26 novembre — Provenance du banc et délais Ollama

- **Banc Docker.** Le terminal historique à 0 sans SHA exploitable a déclenché RETEX-009 et le contrôle automatisé de `154f8c4`. Les deux revues, les vérifications de syntaxe, ShellCheck et le dossier passent dans le worktree existant. Le premier essai Docker du candidat reste ouvert. [Journal M2](../g0003-m2/journal.md#26-novembre--qualification-du-sha-des-essais-docker) · [Skill `retro`](https://github.com/mattpocock/skills/blob/abeeaf95660ba9e8b7c753eb38f441ca707a8823/skills/engineering/retro/SKILL.md)
- **Ollama.** `bd65fef` ajoute un test en temps simulé pour vérifier que l’établissement du canal laisse intact le délai de génération. Les oracles existants et le brouillon local de GLM sont préservés. Le prochain transfert sert aux deux contrôles ciblés. [Journal M2](../g0003-m2/journal.md#26-novembre--séparation-des-délais-du-transport-ollama)
- **CI et Docker.** GitHub Actions est actif. Son API liste zéro workflow enregistré et zéro exécution sur `dev`. La qualification M1 attend le prochain push vert. La lecture fraîche du canal Hector Ops échoue encore au transport. Le créneau demandé à Louis reste ouvert.

### 26 novembre — Guide de contribution publié et qualification M1

ROOT isole la décision de Louis sur `Signed-off-by` dans un index temporaire, sur `b7c73bb`. `/root/m1_contributing_review` relève le maintien de la licence Apache-2.0 et l’absence de vérification DCO dans le workflow. Le vérificateur accepte le seul blob `688c2c9`. Le changement est hors du périmètre du validateur de dossier. Le comparatif depuis le M1 qualifié `8598866` contient uniquement le workflow déjà relu et ce guide. Les 369 tests Rust et 7 tests renderer restent rattachés à leurs entrées historiques.

Le commit `22c3272e2415456bb734c3007866dd43a3149408` contient une ligne remplacée dans `CONTRIBUTING.md`. `git diff --check` rend 0. Le push ordinaire rend 0 et `git ls-remote` confirme `dev@22c3272` à 18:51 UTC. Le relevé sur ce SHA liste encore zéro exécution. M1 conserve son critère CI ouvert. Le banc Docker M2 répond en lecture, avec le conteneur démarré et `ExecIDs=null`. Le prévol d’écriture reste lié à la coordination Hector Ops.

Le relevé de traçabilité compte 239 exigences. Les 37 reçus PASS enregistrés se rattachent à 37 exigences. Le relevé par identifiant de test trouve 52 mentions distinctes dans le code de `dev` et 81 sur l’union de onze refs de `dev` et des chantiers M2 à M5. Ces chiffres portent sur le rattachement des tests au dossier. Les résultats d’exécution restent attribués à leur SHA.

### 26 novembre — Décision de contribution et dossier open source

L'[ADR-20](https://github.com/Needdoliprane/unleash/blob/a7a041c1fdaf43c10ae3afacde465d397a321e4c/.claude/architecture/adr/ADR-20-contribution-signoff.md) consigne la décision du 25 novembre de rendre `Signed-off-by` facultatif. Il révise la règle de contribution d'ADR-14. Q-06, la spécification produit et EXT-OSS reprennent la décision. La revue Spec de `/root/m2_v021_spec` et la revue Standards de `/root/m1_contributing_review` acceptent le delta exact `22c3272...a7a041c`. Le candidat corrige aussi la mention devenue inexacte de l'absence de dépôt public.

ROOT compose le commit `a7a041c1fdaf43c10ae3afacde465d397a321e4c` (arbre `4b0f85256d779f457b15bb940e39dd199514639c`) dans un index séparé. Il exporte le dossier Git de la base et les cibles de liens dans le pack de preuve. `index.py`, `sync.py` et `regen.py` régénèrent les projections. `uv run --offline --no-project --with jsonschema python -B …/validate.py <paquet>` termine au code 0, avec 395 fichiers manifestés, 413 empreintes, 27 schémas, 31 documents validés et zéro erreur ou avertissement. Digest du dossier `91b87c69b3c271127d5a2b754acb537e4930de5428f3274608d870e0e4f7f97c`. Les dix blobs du delta correspondent au paquet validé, et `git diff --check` rend 0. Le diff des sources produit, dépendances, workflow et invariants est vide.

Le push ordinaire réussit. Git et l'activité GitHub `52018523567` confirment `dev@a7a041c` à 18:57:58 UTC. Les deux pushs de la journée sont reçus. L’API Actions donne zéro exécution pour leurs SHA. La revue M1 situe l’arrêt après réception du push et avant l’enregistrement d’un run. La lecture du canal Hector Ops échoue encore au transport. Le créneau du banc Docker M2 reste à coordonner. [Diagnostic M1](../g0002-m1/journal.md#26-novembre-2026--recherche-du-déclenchement-actions)

L'export de validation et l'index temporaire ont fini leur usage. ROOT vérifie l'inventaire de l'export (478 fichiers, 4 399 411 octets logiques), retire les seuls objets temporaires du lot et vérifie l'absence physique du répertoire. Le commit publié et cette entrée conservent les sources et la recette.

### 26 novembre — Canal de signalement privé

`SECURITY.md` oriente les signalements vers GitHub Security Advisories. À 19:00 UTC, l’API du dépôt public `Needdoliprane/unleash` renvoie `enabled: false` et GitHub CLI atteste le rôle `ADMIN`. ROOT active le canal avec `gh api --method PUT repos/Needdoliprane/unleash/private-vulnerability-reporting --silent`, code 0. Les relectures authentifiée et publique de la même ressource renvoient `enabled: true`, code 0. La preuve couvre le réglage. La raison sociale, l’adresse de sécurité et l’antériorité de marque restent ouvertes pour EXT-OSS. [Réglage et vérification GitHub](https://docs.github.com/en/rest/repos/repos#check-if-private-vulnerability-reporting-is-enabled-for-a-repository)

### 26 novembre — Candidat M2 raccordé à dev

La seule divergence lors de la fusion de `bd4df2897` et `a7a041c` concerne le manifest et les checksums. `task/g0003-m2/compose-dev@d8902657` résout ces conflits par régénération, conserve les deux parents et passe le contrôle exact du dossier ainsi qu'une revue de raccord. La reprise traite les deux suites qui regroupent les sept échecs historiques de V021 dans une commande après le prévol Docker. La coordination reste ouverte. [Recette M2](../g0003-m2/journal.md#26-novembre--raccord-de-la-composition-m2-à-dev)

### 26 novembre — Licences des skills dans les sources

`/root/oss_skill_license` applique le skill `research` et rapproche les 79 blobs des 27 skills du candidat avec le commit épinglé `abeeaf95660ba9e8b7c753eb38f441ca707a8823`. Les 27 liens et le crédit de Dex Horthy dans `pr/CREDITS.md` sont présents. L’archive de `d8902657` omet les deux avis MIT. La licence de `show-me` a été vérifiée au snapshot HumanLayer `4d69d20f6e9b57b4fcf0d501ccfb1be961f0f329`, qui contient deux blocs repris par le skill `pr`. Le crédit fourni par le skill ne fixe pas sa révision d’origine. [Licence Matt Pocock](https://github.com/mattpocock/skills/blob/abeeaf95660ba9e8b7c753eb38f441ca707a8823/LICENSE) · [Licence HumanLayer](https://github.com/humanlayer/skills/blob/4d69d20f6e9b57b4fcf0d501ccfb1be961f0f329/LICENSE)

ROOT joint les deux textes d’origine sous `.agents/licenses/` et les référence dans `NOTICE`. README, ADR-14 et Q-06 précisent la portée de chaque licence. `/root/m2_v021_standards` accepte indépendamment le delta documentaire et les empreintes des avis. Après `sync.py` et `regen.py`, `validate.py` retourne 0 avec 403 fichiers, 503 empreintes, 27 schémas, 35 documents validés et zéro erreur ou avertissement. Digest du dossier `21cf3c3d5509ece712723e01d383128d539662b4f5150fcf117e6ece05863a18`.

Le commit local `ee80caea90f50841b46afc0029df1a7091c6ddb2` (arbre `a311485020350b52eb67ca35fb01b09ac5d4798c`) avance `task/g0003-m2/compose-dev` depuis `d8902657`. `git diff --check` retourne 0. Un contrôle du flux complet de `git archive --format=tar` retrouve les dix fichiers du delta aux octets du paquet validé, les deux empreintes de licence amont, les 27 liens et le crédit conservé. Les sources produit, le workflow et les invariants sont identiques au parent. Le candidat est local. Ses essais produit restent à exécuter.

L’inventaire sur les extensions `.rs`, `.sql`, `.ts`, `.tsx`, `.js`, `.css`, `.html`, `.py` et `.sh` examine les dix premières lignes de 523 sources suivies d’OVPT. Un en-tête SPDX est présent dans 80 fichiers. Les 443 autres incluent sept scripts SQL historiques et 36 types TypeScript générés. ROOT porte leur traitement dans EXT-OSS. Les migrations déjà appliquées doivent conserver leur empreinte d’exécution et les types générés passent par leurs deux générateurs Rust.

Après acceptation, le paquet de validation (600 fichiers et liens, 5 950 139 octets logiques), l’archive et l’index temporaire sont retirés. Leur absence physique est vérifiée. ROOT conserve le relevé de provenance (`../../../evidence/g0000-v1/20261126-oss-licences/mattpocock-research.md`) jusqu’au contrôle EXT-OSS.

### 26 novembre — Mentions SPDX des migrations et des types générés

`/root/oss_skill_license` vérifie en parallèle avec ROOT les sept SQL V015 à V021 par leurs blobs et les contrôles de `migrations.rs`. L’empreinte porte sur chaque octet du SQL embarqué. Une base existante refuse une divergence avec l’empreinte enregistrée. ROOT associe les mentions SPDX aux sept fichiers `.sql.license` adjacents. ADR-21 révise le placement prévu au point 4 d’ADR-14 pour ces sept chemins. Q-06 et EXT-OSS reflètent cette disposition. `/root/m2_v021_spec` confirme indépendamment l’identité des SQL et la portée de la décision. [Convention REUSE 3.3](https://reuse.software/spec-3.3/#comment-headers)

Après `index.py`, `sync.py` et `regen.py`, le dossier de `a29f739a0eadabae22cf24abda4baddea011bbbd` rend zéro erreur et zéro avertissement sur 404 fichiers et 504 empreintes. Digest `93980721180a04f37a72c344888baf3e792154a242f4ed4c5eda6d9f3ee6338e`. Le contrôle du flux complet de `git archive` et `git diff --check` retournent 0. L’archive restitue le delta de seize fichiers aux octets du paquet contrôlé. Les sept SQL ont chacun les octets et le SHA-256 de `ee80caea`. Les sept avis adjacents portent le copyright d’OVPT et l’identifiant Apache-2.0. ROOT avance la branche locale du candidat M2 à ce commit. La validation produit reste ouverte.

La lecture Git de `ee80caea` trouve 26 fichiers de types protocole et 10 fichiers de types GUI sans SPDX, index compris. Sur `task/g0008-m7/generated-license-spdx@8c042bb4c97ddff98bc5d9cfbfca2d07db6d7773`, ROOT ajoute l’en-tête aux quatre modèles de sortie des générateurs Rust. `git diff --check` termine à 0. `/root/m3_composition_standards` confirme que le changement de générateurs préserve les corps, les API et les répertoires. Les 36 sorties suivies attendent leurs générateurs dans Docker. La branche est locale et sans worktree. Sa clôture suit la régénération, l’intégration validée et la fin de ses usages.

Sur une source de banc isolée, préparer le renderer si le build Tauri le demande, puis utiliser les deux tests maintenus avec leur option de génération.

```sh
UPDATE_TS_BINDINGS=1 cargo +1.94.1 test --locked --offline -p unleash-protocol --test test_ts_bindings test_typescript_bindings_in_sync_with_repository -- --exact
UPDATE_TS_BINDINGS=1 cargo +1.94.1 test --locked --offline -p unleash-gui --test gui_security_and_lifecycle t_gui_typescript_bindings_in_sync_with_repository -- --exact
```

Vérifier le diff attendu des 36 sorties, avec uniquement le préfixe SPDX. Rejouer les deux tests sans le mode de génération après adoption des sorties. Ces contrôles restent `not_run`. À 19 h 14 UTC, le moteur partagé `86bfe1d3` et le banc existant `ae290458` répondent en lecture. Le banc est démarré avec `ExecIDs=null`. Le créneau de reprise reste à coordonner.

Le paquet validé (615 fichiers et liens, 5 986 332 octets logiques), l’archive et les deux index privés temporaires sont retirés après les revues. Leur absence physique est vérifiée. Les deux commits conservent les modifications.

### 26 novembre — Liens de la vue des travaux

La revue `retro` retrouve deux renvois de reprise M2 résolus contre `.claude/state/journal.md`, fichier absent. Le générateur `current_state.py` recopiait les liens depuis la fiche du goal. ROOT adapte leur chemin lors de la copie des actions de clôture. L’outil régénère la vue et `python3 -B tools/design-package/current_state.py . --check` rend 0. Les 11 liens de fichier de la vue atteignent leur destination. Les deux renvois M2 atteignent le journal qui contient la section attendue.

`/root/m3_composition_standards` accepte le delta sur les liens actuels. Le traitement couvre les liens Markdown inline simples et conserve ancres, paramètres et URL absolues. Le commit local `f7c7a11e49da46c6942cfb72aada787efa56afb4` avance `task/g0003-m2/compose-dev`. `git diff --check` rend 0. Le dossier, les entrées produit et le workflow restent identiques à `a29f739a`. Les contrôles Docker de cette composition restent ouverts.

ROOT retire l’index temporaire de composition après la vérification du commit et des entrées partagées. Le retrait de 137 597 octets et l’absence physique du paquet sont vérifiés.

Le worktree existant M4 porte le test d’inventaire au candidat `fa49ea7`, revu indépendamment. Les suites Docker et l’arbitrage A1 après cascade restent ouverts. L’inventaire Git recense 23 checkouts, racine incluse. Les branches et worktrees des compositions en attente gardent leurs consommateurs. [Essais M4](../g0005-m4/journal.md#26-novembre--inventaire-git-et-reçus-synchrones)

### 26 novembre — Mentions SPDX des sources OVPT

ROOT applique Q-06 et ADR-14 sur la base `f7c7a11e` dans un index privé. Le candidat local `task/g0008-m7/source-license-spdx@ec1668492e5ae4cbf3313cf356a2bd6b56cf5010` ajoute le commentaire SPDX à 399 sources OVPT, dont le hook et la page d’entrée du dossier. Le manifeste et les sommes sont régénérés. Le validateur termine avec zéro erreur, zéro avertissement, 404 fichiers, 504 empreintes, 27 schémas, 35 documents et 3 871 liens. Digest du dossier `335e81e45b3f46781597bb20269b3e690c253a5f8ca82fb157932040b7faa615`. Sortie du contrôle (`../../../evidence/g0000-v1/20261126-source-spdx/validate.log`)

Le delta contient exactement ces 399 fichiers et les deux projections. Le contrôle d’archive confirme les modes et vérifie les octets d’origine après retrait de chaque commentaire. Il retrouve les octets des sept SQL et leurs avis adjacents, les deux scripts MIT couverts par `NOTICE` et les 36 fichiers ts-rs du parent à régénérer. SHA-256 de l’archive `4df97fba60b03837006d458d12d24e781dc2f3b164a146376811ff8ebeb6c66e`. Reçu du candidat (`../../../evidence/g0000-v1/20261126-source-spdx/candidate-ref.json`)

La composition locale de `ec166849` et `8c042bb` produit sans conflit l’arbre `a7ee56f95b70914e3d63e5354195d14614b52c1e`. Seuls les deux générateurs diffèrent du candidat des sources. ROOT garde les deux branches sans worktree jusqu’à la régénération Docker, à la vérification de leur composition et à la fin de leurs usages. Les tests produit restent `not_run`.

Le nouvel inventaire vérifie 480 en-têtes Apache-2.0 en tête de fichier et sept avis adjacents pour 523 sources OVPT, soit 487 couvertes. Les 36 chemins restants appartiennent aux deux répertoires des sorties ts-rs. Les deux scripts de Matt Pocock gardent leur provenance MIT et sont hors de ce décompte.

Les revues indépendantes acceptent le delta exact de `ec166849`. Spec `/root/oss_skill_license` confirme le décompte et contrôle 456 chemins de l’archive, y compris les deux avis MIT de `NOTICE`. Standards `/root/m3_composition_standards` vérifie le placement des 399 commentaires, les modes des 401 chemins et les deux dérivés du dossier. Le relevé Git confirme 23 checkouts et l’absence de checkout pour le candidat.

ROOT rapproche les 511 fichiers et liens du dossier temporaire de l’archive exacte, puis retire le dossier (5 393 263 octets logiques) et l’index privé (137 597 octets). Leur absence physique est vérifiée. Le journal de validation et le reçu de branche restent disponibles pour EXT-OSS.

ROOT scelle l’arbre `a7ee56f95b70914e3d63e5354195d14614b52c1e` dans `afd11a90688ce5f6a0881776739ff0bfda55a188` avec `ec166849` et `8c042bb` comme parents. `task/g0008-m7/source-license-spdx` avance par comparaison avec sa référence précédente. Par rapport à `ec166849`, le delta se limite aux deux générateurs et leurs blobs sont identiques à `8c042bb`. `git diff --check` rend 0. Les entrées de la preuve de dossier et les 36 sorties gardent les octets contrôlés sur le parent.

Utiliser ce seul transfert pour les deux filtres `UPDATE_TS_BINDINGS=1` déjà consignés. Comparer les 36 sorties à celles du parent, intégrer le résultat exact, puis rejouer les mêmes filtres en lecture seule. Les deux générations et leurs contrôles restent `not_run`.

### 26 novembre — Inventaire du SBOM de l’archive source

ROOT aligne la fiche V1 sur la décision reprise à 21 h 28 UTC. Le Mac Apple Silicon courant et l’archive constructible sont les cibles t0. La distribution binaire et les qualifications Linux et Windows relèvent de t1. Le SBOM CycloneDX et les notices de l’archive font partie d’EXT-OSS selon ADR-14.

L’inspection de `git archive --format=tar afd11a90688ce5f6a0881776739ff0bfda55a188` termine à 0. Le SHA-256 du flux tar est `20aa8eac29d8b821df8cda090db660cb39d39f11f4211760c2774ad323d1f081`. Le flux contient 1 169 entrées hors répertoires, dont 27 liens, et trois verrous. Les entrées verrouillées se vérifient par fichier pour détecter un catalogue incomplet. Le spike reste hors du workspace produit et son verrou est livré dans cette archive.

| Verrou de l’archive | Inventaire | SHA-256 |
| --- | --- | --- |
| `Cargo.lock` | v4, 656 entrées de registre et 16 locales | `226d472b16ac0ab57910e54ceb0b193293a8ba02dcbce94f0c7997d273ec1cc5` |
| `apps/gui-renderer/pnpm-lock.yaml` | v9, 442 packages, 442 snapshots, 1 importeur | `0fc8de3e8f7f4ed93479f6f230e4077cb6d82dd2a98b5339ba3fd44e5492fb11` |
| `spikes/m0-04-contracts-knowledge/Cargo.lock` | v4, 126 entrées de registre et 4 locales | `97f6a8779351af2519ca251ba08943e173ba67affac1e14b77f9385967935fbc` |

Le contrôle par chemin retrouve neuf fichiers suivis sous `.claude/state` et aucune entrée sous `.claude/evidence`, `.claude/worktrees` ou `.claude/cache`, ni fichier nommé `.env`. La revue de `/root/m3_composition_standards` rattache ces neuf fichiers au suivi prévu par le protocole. Elle porte sur les blobs de l’archive examinée.

`/root/oss_source_sbom_research` compare les parseurs et propose Syft `v1.57.2` avec les catalogeurs Cargo et JavaScript. Le JSON natif sert à rapprocher les composants et leurs empreintes par verrou. Le CycloneDX 1.6 est la base à enrichir. Le spike est le seul des deux verrous Cargo qui contient `uuid@1.29.3`. Le parseur pnpm couvre les composants de `packages` et omet les arêtes de l’importeur et les 59 occurrences de dépendances optionnelles. Les seules licences vérifiées à ce stade sur les registres concernent les déclarations de `serde` et de `react`. Produire les notices à partir des pièces amont vérifiées pour le périmètre distribué et des deux textes MIT embarqués. La recette avec `v1.57.2` reste `not_run`. Recette de génération et de rapprochement (`../../../evidence/g0000-v1/oss-source-sbom-20261126.md`) · [Parseur pnpm](https://github.com/anchore/syft/blob/v1.57.2/syft/pkg/cataloger/javascript/parse_pnpm_lock.go#L137-L174)

ROOT extrait les trois verrous depuis les blobs de `afd11a9`, recontrôle leurs empreintes et génère une base CycloneDX 1.6 avec Syft `1.46.0` déjà disponible. Le premier export ajoute trois composants de fichier portant le chemin absolu du dossier de préparation. Le second ajoute `--select-catalogers=-file` et termine à 0. Le chemin de préparation est absent du CycloneDX obtenu. Le JSON natif concorde exactement sur les 1 244 entrées, leur verrou d’origine et leurs empreintes. Le CycloneDX retrouve les 1 099 identités externes et 17 identités locales distinctes. Aucun champ licence de paquet n’est renseigné par ce scan de verrous. La qualification de schéma, le rapprochement des relations, l’enrichissement et les notices restent ouverts. Reçu du rapprochement (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/coverage.json`) · Base CycloneDX (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/sbom.base.portable.cdx.json`)

Après rapprochement des empreintes, ROOT retire les trois copies de préparation des verrous et les deux exports remplacés. L’absence des cinq fichiers est vérifiée, pour 3 800 838 octets logiques. Les résultats portables, les empreintes d’origine et les journaux restent disponibles. Reçu de retrait (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/retirement.json`)

### 26 novembre — Périmètre t0 et t1 dans le dossier R7

ROOT reprend la branche existante `task/g0008-m7/source-license-spdx` et lui associe `.claude/worktrees/g0008-m7-source-license-spdx` sur `afd11a9`. Le checkout termine à 0 et ROOT en est le seul écrivain. Le delta propage la décision du 24 novembre à ADR-14, Q-11, Q-16, M7, EXT-OS et EXT-DIST ainsi qu’aux deux résumés du dossier. Le candidat conserve les exigences fonctionnelles et les preuves de qualification attendues. La clôture du checkout suit l’adoption du lot et la fin de ses usages.

La revue Spec de `/root/m3_composition_spec` et la revue Standards de `/root/m2_v021_standards` relèvent la clause de clôture qui exigeait toute la matrice en t0. Spec relève aussi l’ancien résumé Windows et le rattachement ambigu des contrôles locaux. ROOT corrige ces trois points et précise la portée de la signature des binaires dans la page de présentation. Les deux revues acceptent le correctif ciblé. La validation du dossier est relancée avec le module `jsonschema` de la recette hors ligne.

Le validateur complet termine à 0, avec zéro erreur et zéro avertissement, 27 schémas, 35 documents validés, 3 871 liens et 504 empreintes pour 404 fichiers. Digest du dossier `0216bd66fc6361d4bd0bf7e134ef17942bac638fd745907768af58f0b189dd90`. ROOT fige `667cf8efb23ca5ffee56e51dde41167ae4febcb6`, parent `afd11a90688ce5f6a0881776739ff0bfda55a188`, arbre `b36bd38b60fce833702e5e09bec62f8722a88cc8`. Le delta commité correspond à l’empreinte revue `f534bb97d2f4f89cd003100ec7eaac74920ff38b72f8c53ed214ec8c08c2cc82`. Huit sources documentaires et trois projections changent. `git diff --check` termine à 0 et le checkout est propre. Le code, les trois verrous et les entrées de génération TypeScript conservent leurs octets. Les deux essais de génération restent `not_run`.

Le point RETEX et retro réutilise la recette `uv run --offline --no-project --with jsonschema` pour inclure les contrôles de schéma dans la validation du dossier. Le relevé Docker répond à `/_ping` et les deux contextes locaux désignent le même socket. Une connexion TCP ciblée au canal TUI de coordination rend `Connection refused`. Le relevé `lsof` attend sur un montage SMB et reçoit une demande d’arrêt ciblée. La première preuve M2 reste un prévol d’exécution et d’écriture du banc après coordination avec Hector Ops. Le résultat des deux suites SQLite sur `f7c7a11e` reste `not_run`. [RETEX-004](../../../dev/retours-experience.md#retex-004--vérifier-le-banc-avant-de-recompiler) · [Recette M2](../g0003-m2/journal.md#26-novembre--raccord-de-la-composition-m2-à-dev)

### 26 novembre — Licences vérifiées des dépendances et SBOM candidat

ROOT vérifie les 657 archives crates.io du cache par SHA-256 contre les deux verrous de `667cf8e`. Les 657 manifestes déclarent une licence. Le filtre des noms relève 1 096 occurrences et 377 textes UTF-8 distincts couvrant 608 archives. Les 49 autres n’ont pas de fichier candidat repéré. L’inventaire sort à 0 et le reçu porte SHA-256 `21f700b1a105a03379ac0599fe093df3ba6d73352e724fd0d0aec28f2f199f9d`. Relevé Rust (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/cargo-license-evidence.json`)

`/root/oss_source_sbom_research` vérifie les 442 archives du registre npm par SRI SHA-512 avant lecture du manifeste et des textes. Les 442 déclarations concordent avec le registre. 380 archives fournissent un fichier candidat et 62 restent à compléter selon le périmètre livré. La reprise de trois archives ayant un chemin JavaScript dupliqué est tracée. Le reçu final rend zéro erreur et porte SHA-256 `94dd8645bad54bf5149c17d39aaedfeecbd16ab766b9b2d9c11eefb946a55c44`. Relevé npm (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/npm-license-evidence.json`)

`/root/oss_skill_license` contrôle les 377 textes Rust. Les déclarations de `terminfo`, `finl_unicode` et `wezterm-bidi` passent dans le verrou par `termwiz`, dont la fonctionnalité reste désactivée dans le graphe évalué. Le texte Unicode de `finl_unicode` est à rapprocher de sa déclaration. Le reçu historique de `4558667` cite les deux versions de `r-efi`, sans répertorier de texte candidat ni fixer le choix parmi leurs licences déclarées. Les 23 entrées de dépendances comparées gardent les mêmes octets, et le reçu cargo-deny couvre le workspace produit. Le spike est hors de cette preuve.

Le générateur rapproche le CycloneDX et le JSON Syft des trois verrous et des reçus d’archives. Le candidat distingue références verrouillées, crates locales et deux contenus MIT présents dans les sources. Il contient 1 246 composants, 1 226 occurrences avec licence déclarée et 801 entrées de relation. Le graphe partiel est déclaré `incomplete`. Le validateur des schémas officiels CycloneDX 1.6.1 rend zéro erreur et aucune référence de dépendance inconnue. SHA-256 `37e6ecacdbbb5357e2e2e883055f3c47cd929542f4a9f6b5d979970b27dc20ce`. Le fichier de notices de travail garde les textes et les 111 références sans fichier candidat. SHA-256 `f839b16f3c5452abe6bad798bf8c8d573465805ce299d7d6018cc46b2536533f`. Résoudre les textes applicables au contenu livré et vérifier les relations et les pièces sur l’archive exacte de sortie avant EXT-OSS. SBOM candidat (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/sbom.source-licenses.candidate.cdx.json`) · Notices de travail (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/THIRD-PARTY-LICENSES.candidate`)

Standards `/root/m3_composition_standards` confirme la bijection des 1 099 identités, les deux licences MIT exactes et les 567 textes conservés à l’octet dans les notices. La revue ne relève pas de chemin privé et conserve la qualification candidate.

ROOT résout toutes les relations des trois verrous exacts. Il observe 2 205 relations Cargo racine et 267 du spike. Les 442 snapshots npm correspondent aux 442 packages. Les snapshots portent 807 relations ordinaires et 59 optionnelles. L’importeur fixe 8 dépendances ordinaires et 16 de développement. 31 identités sont atteignables depuis les premières, 414 depuis les secondes et 3 depuis les deux. Les quatre déclarations npm BlueOak, Python et CC-BY signalées sont atteignables par les seules entrées de développement. Le reçu permet de compléter le CycloneDX et garde le scope du verrou. Graphe résolu (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-lock-graph.json`)

Le candidat enrichi avec ce graphe porte SHA-256 `f12b026cfae77861c5feda137f5db7abef66e3c358e6ac7628ce445a1fa4eeae`. La construction rattache 1 244 occurrences de verrou aux mêmes composants et y ajoute l’importeur du renderer. Les 1 245 entrées de relation portent 3 362 liens directs. Le validateur rend zéro erreur de schéma et zéro référence non résolue sur 1 247 composants. Standards `/root/m3_composition_standards` recompare les liens aux verrous et confirme la conservation des 1 246 composants antérieurs et de leurs licences. Le graphe est qualifié au niveau des trois verrous. La couverture des dépendances de l’archive et des futurs binaires reste à vérifier sur les artefacts exacts. CycloneDX candidat avec graphe (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/sbom.source-candidate.cdx.json`)

Parmi les 62 archives npm sans fichier candidat de notice, une seule est atteignable depuis les entrées ordinaires, `client-only@0.0.1` via `react-aria-components`. Le contrôle de son archive exacte retrouve trois fichiers et la déclaration MIT. L’export par défaut vise le fichier vide `index.js`. `error.js` n’est ciblé que par la condition `react-server`. Le paquet ne donne ni auteur, ni dépôt source, ni texte MIT. Le contenu du bundle et l’attribution applicable restent à établir. Reçu du paquet (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/client-only-0.0.1-package.json`)

M2 avance la sauvegarde locale en `62b599e`, avec une mention SPDX revue sur V022. L’exécution de la migration et la composition restent dues. La recherche bornée de `/root/worktree_audit` n’identifie pas d’autre canal Ops utilisable ni de créneau qualifié. La connexion TCP au canal TUI répond toujours `Connection refused`. Aucun prévol d’écriture ni nouvel essai produit n’a été lancé sur ce moteur. [Reprise V022](../g0003-m2/journal.md#26-novembre--fixture-de-migration-v022-des-sauvegardes)

### 26 novembre — Archive source candidate et contrôle de son contenu

ROOT assemble deux fois l’archive de `667cf8efb23ca5ffee56e51dde41167ae4febcb6` avec le CycloneDX et les notices. Les deux assemblages sont identiques à l’octet. Le tar gzip mesure 4 278 428 octets, SHA-256 `503c1911ab0e16f66782b916b98fb1bb27e2cc6571fb1dd8dcf0b30fe7b40647`. Les 1 142 fichiers sources et 27 liens concordent avec le tar Git. Les deux pièces embarquées et les trois verrous gardent leurs empreintes. Les liens symboliques sont relatifs et leurs cibles sont dans l’archive. L’inventaire écarte les worktrees, caches et preuves locales et retrouve `.env.example`. Archive candidate (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/ovpt-unleash-667cf8e-source-candidate.tar.gz`) · Reçu (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-package-candidate.json`)

Le validateur du dossier tourne sur les fichiers extraits. Il rend zéro erreur et zéro avertissement pour 404 fichiers, 504 empreintes, 27 schémas et 3 871 liens. Le dossier temporaire de validation est retiré et son absence vérifiée. Le contrôle statique des 1 144 fichiers réguliers de l’archive ne relève ni extension d’état local du périmètre ni correspondance aux sept formats de clés et de jetons recherchés. Le rapport conserve les noms des signatures recherchées. Le build de l’archive et la validation de fonctionnement sur Apple Silicon restent `not_run`. Validation du dossier extrait (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-candidate-design-validation.log`) · Indicateurs recherchés (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-candidate-secret-indicators.json`)

`/root/oss_skill_license` retrouve l’avis amont de 18 archives Rust du groupe `objc2`. Les archives correspondent au verrou et les manifestes d’origine sont identiques aux blobs de leurs cinq commits amont. L’avis unique `LICENSE.md` porte SHA-256 `7f976f7e9cb2d87df7230606feb932c3f21ac0e664045a775b600046ff850c54`. Il confirme trois déclarations MIT et quinze alternatives Zlib, Apache-2.0 et MIT. Il renvoie aux trois textes intégraux et précise l’origine des déclarations liées au SDK Apple. Les textes intégraux et l’attribution applicable restent à rapprocher du périmètre réellement livré. Provenance des 18 archives (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/cargo-missing-licenses-apple.json`)

`/root/m3_composition_standards` recompare indépendamment les 1 142 fichiers sources, leurs modes et les liens au `git archive` de `667cf8e`. Le contrôle sort à 0 et relève 34 en-têtes PAX de chemin redondants, sans écart de contenu ni de mode. Les deux pièces ajoutées correspondent à leurs candidats. Les 1 379 entrées ne comprennent aucun doublon, chemin sortant, hardlink ou fichier spécial. La revue porte sur le contenu de l’archive. La qualification de sa construction reste ouverte.

### 26 novembre — Point de situation V1

Le registre contient 37 preuves `passed` sur les 239 exigences R7. Les identifiants des preuves, des tests et des exigences concordent pour F001 (10), F002 (10), F017 (11) et F018 (6). Le relevé de mentions `T-F…` et `t_f…` dans `crates/` et `apps/gui-renderer/src/` compte 55 identifiants R7 distincts sur `dev@a7a041c`, et 94 en réunissant ce SHA avec `f7c7a11e`, `62b599e`, `8db0871`, `37d4431`, `fa49ea7`, `57916c4`, `371eea0` et `182d8e7`. Le relevé recalculé retrouve 95 identifiants bruts sur l’union, dont un hors R7. Il inclut les préfixes de noms de tests et les commentaires. Le registre de preuves donne le nombre d’exigences avec un résultat accepté. [Traçabilité R7](../../../testing/traceability.json)

Git dénombre 24 checkouts, dépôt principal compris, 49 branches locales et zéro checkout marqué à élaguer. Aucune branche de tâche n’est ancêtre des têtes M2, M3 et M4 examinées. M1 est ancêtre de `dev` et sa clôture reste liée à la CI. Les candidats nécessaires à la qualification et les fichiers locaux de GLM restent identifiés dans les journaux de jalon.

### 26 novembre — Première recherche du nom OVPT Unleash

`/root/oss_source_sbom_research` remet la note Q-06 et EXT-OSS, SHA-256 `f50c919aaf81c2e2ff1c1d966471260873c49a1cbf10e558a5957640b64bd434`, revérifié par ROOT. EUIPO eSearch rend zéro résultat pour `OVPT Unleash` dans les classes 9 et 42 en recherche exacte et par inclusion. `Unleash` exact donne zéro résultat en classe 9 et deux enregistrements expirés en classe 42. La recherche par inclusion retrouve notamment `UNLEASH GENIUS` en examen en classe 42. Le BOPI atteste la demande française `UNLEASH COLLECTIVE TALENT` en classes 9, 35 et 42. Son statut actuel reste à établir. Deux usages homonymes dans le logiciel sont documentés. Les accès DATA INPI et OMPI laissent leurs résultats indéterminés. La reprise doit fixer les produits, services et territoires visés, compléter les recherches et apprécier les similarités. Note et résultats par registre (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/nom-ovpt-unleash.md`)

### 26 novembre — Construction source macOS et notices amont

Dans le worktree `g0008-m7-source-license-spdx`, ROOT ajoute au README l’installation verrouillée du renderer, la compilation de ses ressources et le lancement du client Tauri sous le même compte que le daemon. `0582ebeb` ajoute le parcours. Les revues Spec (`/root/m3_composition_spec`) et Standards (`/root/m3_composition_standards`) relèvent le minimum Node de Vite. Le verrou contient aussi `eslint-visitor-keys@5.0.1`, qui exige 22.13 dans la série 22. `6b7dfba` précise ce minimum et la revue Standards confirme le correctif sur ce SHA. [Prérequis Tauri sur macOS](https://v2.tauri.app/start/prerequisites/#macos)

ROOT rapproche les commandes du README de la CI, la sortie Vite `dist` de `frontendDist`, le binaire Cargo du point d’entrée Tauri et le rendez-vous du daemon. Les deux archives Rust Tauri de codegen et macro correspondent au verrou. Leur code confirme l’embarquement des ressources si `devUrl` est absent. Dix fichiers nécessaires au parcours, dont l’icône et les verrous, correspondent aux blobs Git dans l’archive `503c1911…40647` de `667cf8e`. Le delta `667cf8e...6b7dfba` porte uniquement sur README et conserve les entrées de construction. Le validateur complet rend zéro erreur et zéro avertissement pour 404 fichiers et 504 empreintes. La construction de l’archive et le lancement sur Apple Silicon restent `not_run`.

Avec le skill Matt Pocock `research`, `/root/oss_skill_license` relève les trois textes standards MIT, Apache-2.0 et Zlib des sources Git épinglées auxquelles renvoie l’avis commun des 18 archives `objc2`. ROOT recalcule les quatre empreintes du dossier de provenance. Le rattachement aux conditions Xcode et les attributions Apple correspondant à ce qui sera effectivement livré restent ouverts. Provenance des trois textes (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/objc2-license-texts/README.md`)

`/root/oss_source_sbom_research` vérifie les quatre archives `ts-rs`, `ts-rs-macros`, `uuid-simd` et `vsimd` contre les deux verrous Cargo. Les 138 fichiers comparables concordent avec les deux commits de publication. Les `LICENSE` amont correspondent aux blobs épinglés, SHA-256 `db7f7f8e7236a2d0b41b855b2501b7b913caebbcda6ce498637a304ad1706ce1` et `71674605ec4c087fe9eb534e3e4f9e26eb2e4aabcd76a29fd156c6a844d44b3d`, revérifiés par ROOT. Ces textes rejoignent les pièces de la prochaine génération des notices. Les artefacts déjà assemblés gardent leurs empreintes. Provenance des quatre archives (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/rust-ts-rs-and-simd-licenses/README.md`)

La lecture `/_ping` donne `OK` et `ae290458` reste `running` avec `ExecIDs=null`. La lecture du fil de coordination Hector retourne une erreur de transport sur `127.0.0.1:65154`. Aucun nouveau créneau n’est attesté. Le prévol de commande et d’écriture et les deux suites SQLite de `f7c7a11e` restent `not_run`.

### 26 novembre — Archive source avec licences amont

`/root/oss_source_sbom_research` rapproche `jsonschema-value@0.61.2` et `jsonschema-regex@0.61.2` des deux verrous et du commit amont `0e82636fde8b2afb5e712ede6c261166ea10fc17`. Deux manifestes d’origine et les 29 fichiers comparables concordent. Le texte MIT commun mesure 1 075 octets et porte SHA-256 `117829c3ca21efb132d81a44b55363d395ab8eea18526873bc828da4c0e5f038`. Provenance jsonschema (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/rust-jsonschema-licenses/README.md`)

ROOT génère les notices et le SBOM de `6b7dfba` avec les trois licences exactes qui couvrent six crates sur douze occurrences verrouillées. Les 18 crates `objc2` gardent leur déclaration et reçoivent le lien et l’empreinte de leur avis commun. Les trois textes standards auxquels l’avis renvoie sont inclus avec leur provenance. Les attributions Apple SDK et le périmètre effectivement livré restent à qualifier. Le générateur exige que les trois verrous et les entrées de référence correspondent à leurs empreintes et que le seul delta source soit le README relu. Les 3 362 relations restent identiques. La validation CycloneDX 1.6.1 rend zéro erreur pour 1 247 composants. SHA-256 SBOM `7f7f1c88591002d0d010313fce5b9e3384c2d39a7ab9cc8ad5642bb545ae4340`. SHA-256 notices `ce782627dbebc3de343eb51294e8392503ea840f65f33eb7f49d2dd4dc34a655`. Générateur (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/prepare-source-license-revision.py`) · Entrées amont (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/upstream-license-supplement.json`)

La recette d’assemblage conservée reproduit deux fois le tar gzip de `6b7dfba`, arbre `0d5fe75d2b8259d7b908e735de3840375be539d1`. Les deux résultats comptent 4 285 180 octets, SHA-256 `ddf209084900c16455af31c5a199b0f83a50c6b1e8051a94053fd835ee2cd8e5`, 1 142 fichiers source et 27 liens. Le validateur du dossier extrait rend zéro erreur et zéro avertissement pour 404 fichiers et 504 empreintes. `/root/m3_composition_standards` vérifie indépendamment le README Git, les trois verrous, les 3 362 relations et les rattachements des nouvelles notices. Les quatre anciens artefacts contrôlés concordent toujours avec leurs empreintes. La construction et le lancement de cette archive restent `not_run`. Archive candidate (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba/ovpt-unleash-6b7dfba-source-candidate.tar.gz`) · Reçu (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba/source-package-candidate.json`) · Validation du dossier extrait (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba/source-candidate-design-validation.log`)

Le contrôle de sept formats de secrets examine les 1 144 fichiers réguliers. Il renvoie un signal de format dans `live_guard.rs` et aucun chemin d’état local. La revue retrouve deux valeurs synthétiques dans le test de masquage, aux lignes 29 et 30 du blob identique au candidat précédent. Le rapport garde le résultat brut, les signatures exactes et la classification sans valeur de clé. Zéro signal non résolu dans ce périmètre statique. Résultat brut (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba/source-candidate-secret-indicators.json`) · Classification (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba/source-candidate-secret-classification.json`)

### 26 novembre — Coordination du banc M2

La lecture seule du registre des jobs pour Unleash termine à 2 avec `readonly_lock_missing`. Une lecture des métadonnées du fil Hector retrouve le dernier envoi direct correspondant au Goal le 24 novembre à 22 h 15 UTC. Elle n’atteste aucun créneau sur le moteur courant. ROOT conserve la demande de coordination déjà transmise. Le prévol de commande et d’écriture prévu par RETEX-004 précède le transfert de `f7c7a11e` et ses deux suites SQLite. Ces contrôles restent `not_run`. [RETEX-004](../../../dev/retours-experience.md#retex-004--vérifier-le-banc-avant-de-recompiler) · [Recette M2](../g0003-m2/journal.md#26-novembre--raccord-de-la-composition-m2-à-dev)

### 26 novembre — Attributions Cargo complémentaires

`/root/oss_skill_license` retrouve les avis `AUTHORS` livrés dans les deux archives `r-efi` et les licences des dépôts amont pour `alloc-stdlib` et `rsqlite-vfs`. Le filtre initial omettait `AUTHOR` et `AUTHORS`. ROOT ajoute ces noms et réexamine les 49 archives initialement classées sans pièce candidate, après contrôle de leurs empreintes et de l’égalité des deux verrous de `6b7dfba`. Le contrôle sort à 0 et retrouve les deux fichiers `r-efi` de 3 693 et 3 733 octets. Leurs contenus et empreintes concordent avec les copies amont. Ils contiennent le texte MIT et renvoient aux textes Apache-2.0 et LGPL. Les 47 autres archives ne donnent aucun nouveau fichier dans ce contrôle. La déclaration de licence des deux versions reste `MIT OR Apache-2.0 OR LGPL-2.1-or-later`. Provenance (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/rust-efi-vfs-licenses/README.md`) · Relevé corrigé (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/cargo-embedded-notice-rescan.json`)

`/root/oss_source_sbom_research` remet deux textes MIT pour trois crates terminal avec 11 fichiers comparables concordants. Le crédit DEC ANSI Parser de `vtparse` est documenté et l’étendue d’une éventuelle reprise de sa description reste ouverte. Le lot de `/root/m3_composition_standards` rattache le texte MIT à `dlopen2` et `dlopen2_derive`. La validation de remise donne 82 contrôles à 0. Les nouvelles pièces alimentent les prochaines notices. L’archive déjà relue conserve son empreinte `ddf20908…`. Son relevé de noms de fichiers reflète le filtre initial. Provenance terminal (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/rust-terminal-licenses/README.md`) · Provenance dlopen2 (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/rust-web-runtime-licenses/dlopen/README.md`)

### 26 novembre — Archive source avec notices Cargo corrigées

Le lot navigateur termine à 0. Il conserve les avis MPL des 42 fichiers publiés de `selectors` et `webdriver` et le texte intégral actuel référencé par leurs en-têtes. Les comparaisons de 19 et 18 fichiers `selectors` concordent avec les commits VCS déclarés. Les 13 fichiers `webdriver` comparés concordent avec le commit de release attesté. Le commit VCS inscrit dans l’archive demeure non résolu. Détail et reçu du lot navigateur (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/rust-web-runtime-licenses/README.md`)

`/root/oss_skill_license` relève dans l’archive figée deux fichiers Rust de `objc2-foundation@0.3.2` embarqués comme textes de licence. Le filtre initial interprétait `copying.rs` comme `COPYING`. L’inventaire des suffixes couvre 1 096 occurrences Cargo et 382 occurrences npm et retrouve ces deux fichiers comme seuls candidats portant une extension de code dans les familles recherchées. Le manifeste original de Foundation correspond au commit VCS `7b1abfd7…`, dont l’avis commun désigne la crate sous MIT. ROOT retire les deux blocs et leurs empreintes du CycloneDX puis rattache l’avis commun de SHA-256 `7f976f7e…` à cette 19ᵉ crate. Les deux avis `AUTHORS` de `r-efi` rejoignent l’inventaire avec leurs variantes exactes. Entrées vérifiées (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/cargo-notice-supplement.json`) · [Avis amont Foundation](https://github.com/madsmtm/objc2/blob/7b1abfd750a2cacaea71d6a56ecfb83cb7de560b/LICENSE.md)

ROOT assemble deux fois le nouveau candidat sur `6b7dfba`. Les octets sont identiques, 4 291 424 octets, SHA-256 `64da77ed313b3a912df0f6d3120e903157a1408357ddf7604814eb885eec3502`. La recette compare les 1 142 fichiers source et les 27 liens à l’export Git et vérifie les trois verrous. Les nouvelles notices apportent des rattachements à **13 identités Cargo sur 15 occurrences**, avec 10 textes ou avis collectés et l’avis commun déjà embarqué. Le CycloneDX rend zéro erreur à la validation, 1 247 composants et 1 245 entrées de dépendance. Les 3 362 relations du graphe sont conservées. La portée de l’attribution Apple SDK et de la description DEC ANSI Parser reste ouverte. La construction et le lancement restent `not_run`. Archive (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-notices/ovpt-unleash-6b7dfba-source-candidate.tar.gz`) · Reçu (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-notices/source-package-candidate.json`) · Validation CycloneDX (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-notices/sbom-validation.json`)

Les revues indépendantes Spec (`/root/source_notices_spec`, Sol 6.1 ultra pour les exigences de provenance) et Standards (`/root/source_notices_standards`, Terra 6.1 ultra pour l’intégrité et la recette) rendent leur accord sur ce delta. Spec compare 1 379 membres et confirme que les deux pièces générées sont les seuls membres modifiés. Les modes, fichiers source, liens et verrous concordent avec le candidat précédent. Les dix nouvelles pièces et l’avis partagé sont reliés à leurs identités et à leurs octets. Standards recalcule les empreintes des deux archives et des fichiers embarqués. Ces contrôles réutilisent les preuves du dossier extrait pour les mêmes membres source. Les résultats d’assemblage reproductible, de schéma et de revue restent rattachés à leurs exécutions respectives.

### 26 novembre — Capacité de qualification Darwin

À 20 h 34 UTC, `/root/m2_resumption` lit dans GitHub **zéro runner auto-hébergé**, zéro workflow enregistré et zéro exécution pour Unleash. Les deux candidats `6b7dfba` et `f7c7a11e` portent le même blob CI `1dbf70fa…` qui déclare `Rust (macos-latest)`. La seule suite Checks connue est celle de l’app `claude`, sans job associé. Les preuves macOS arm64 de M0 datent du 17 novembre au SHA `54a94288`. La validation native de la V1 demande un job Darwin identifiable ou un runner dédié adressable. La lecture du canal Hector reste en erreur de transport, avec les deux suites M2 en attente du créneau partagé. [Workflow](../../../../.github/workflows/ci.yml) · [Preuve historique M0](../../../../qualification/evidence/EV-F001-006.json) · [Diagnostic CI](../g0002-m1/journal.md#26-novembre-2026--recherche-du-déclenchement-actions)

Sur le poste, `xcode-select -p` sélectionne Xcode 27.2 build `27B52`. Son PDF de licence embarqué porte l’édition EA2002 du 06/08/2026, SHA-256 `7ae911252619606d16e3054e1d9b36bbdf8a55092780df9dee64ba54f01655cd`. Ce relevé identifie le prérequis installé. La recette Darwin et la provenance des éditions utilisées pour générer les bindings restent ouvertes.

Les 1 285 fichiers générés de la famille `objc2` concordent avec les deux sous-modules amont épinglés. Le relevé du premier tar vérifie les 18 références du lot et ne trouve aucun SDK, framework ou stub `.tbd`. Le delta relu de la nouvelle archive retire les deux fichiers Rust Foundation que les anciennes notices avaient pris pour des avis de licence. Le PDF Apple public EA2002 et celui du poste ont la même édition déclarée et des empreintes différentes. Les accords des SDK historiques, la portée sur les dérivés et le contenu produit par une construction Darwin restent ouverts. Relevé des sources et de l’archive (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/apple-sdk-attribution/README.md`)

### 26 novembre — Reprise des bancs et clôtures Git

À 20 h 40 UTC, le moteur `86bfe1d3` répond à `/_ping`. Les bancs `ae290458` et `44201685` sont `running`, avec `ExecIDs=null` pour chacun. Le port local du canal de coordination n’a aucun listener relevé. Le créneau partagé reste à confirmer. La reprise RETEX-004 commence par commande et écriture dans le banc M2, puis deux suites SQLite sur un transfert de `f7c7a11e`. En M4, les deux sondes Git et les deux cibles sont regroupées sur un transfert de `fa49ea7`. Les essais restent `not_run`. [Recette F010](../g0005-m4/journal.md#26-novembre--recette-f010-sur-un-seul-transfert)

`/root/worktree_audit` vérifie deux branches héritées de M2. `secfix-review@f033d3c` et `green-line-f012@38370df` ont respectivement 35 et 13 commits absents de la branche du jalon `a4b5ed0`. Les deux sont des ancêtres du candidat `f7c7a11e`. Le checkout `secfix-review` est propre et attend l’intégration ainsi que la vérification des consommateurs. La sonde `lsof` ciblée est restée en état `U` après le signal envoyé à son seul PID 931. Son handle 89421 est non terminal au relevé. La ref `green-line-f012` est sans checkout. Le répertoire homonyme est rattaché à `fix-m2-gates@cbf99d4`. Le relevé Git ne trouve aucune branche `task/*` intégrée à `dev` ou aux goals M1 à M4. M1 garde sa branche jusqu’à la qualification CI. [Conditions de retrait](../../../dev/worktrees.md#retrait-après-intégration)

ROOT sécurise le rattachement des prochains essais à leur source. `632fe2b` attend la fin de `git archive` avant la première mutation de la source invitée. Deux revues indépendantes, syntaxe, ShellCheck et contrôle du diff sont verts. L’échec de transfert maîtrisé et les chemins nominaux attendent leur vérification Docker. Le nouveau relevé Git confirme 24 worktrees, 49 branches locales et zéro worktree marqué à élaguer. [Journal M2](../g0003-m2/journal.md#26-novembre--statut-de-lexport-git-du-banc)

### 26 novembre — Raccord F010 et qualification des preuves

ROOT reprend le diagnostic GLM de `ListWorktrees` en `4722c4f`. Un échec de lancement garde sa catégorie au contrôle de version, et une commande Git lancée en échec garde son étape et son statut. Les 15 entrées du futur essai correspondent à l’archive du candidat. Deux revues et `git diff --check` sont terminés. La cause du refus historique et le résultat du candidat restent à observer. Le moteur répond en lecture et les bancs `ae290458` et `44201685` sont démarrés sans ExecID relevé. Le canal Hector Ops rend une erreur de transport. Prévol, transfert et essais restent `not_run`. [Recette F010](../g0005-m4/journal.md#26-novembre--recette-f010-sur-un-seul-transfert)

La revue F012 rattache les sous-cas déjà réussis à `4558667` et identifie le prochain test durable de T-F012-005. Le nombre d’EV acceptées reste à 37. [Couverture F012](../g0003-m2/journal.md#26-novembre--couverture-des-preuves-f012)

`/root/oss_source_sbom_research` confirme la déclaration MIT de `client-only@0.0.1` sur l’archive npm de 481 octets épinglée au verrou de `6b7dfba`. Les trois fichiers concordent avec la copie publiée ensuite dans Next.js. Le texte de permission et l’attribution propres à la publication npm restent indéterminés. ROOT revérifie le SHA-256 `2943a6dbcf04666341b8109495ceff2dd4514a575a5e89c1f9f0d5b704cd1d31` de la note. Provenance npm (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/npm-client-only-license/README.md`)

### 26 novembre — Transfert du paquet source dans le banc

`/root/oss_source_sbom_research` rapproche le reçu `64da77ed…`, le README du commit `6b7dfba` et le banc maintenu. Le transfert Git de `632fe2b` portait sur une sélection du dépôt. ROOT ajoute `source-package` dans `task/g0003-m2/bench-tools@85dac4063aafd798c2bfdbdafc816d014940d4df`. La commande vérifie le SHA-256 sur l’hôte et après transfert, extrait sous une nouvelle étiquette et journalise le SHA du paquet avec le commit d’origine. Elle conserve les notices et le SBOM. Le reçu fournit l’association du tar et du commit. Les deux revues, `git diff --check`, la syntaxe et ShellCheck passent pour le script hôte et les deux blocs invités modifiés. SHA-256 de `bench.sh` `bb7dfc90a3d1f7e8016da13e86fcf0660ee1c2aef45f71584880151000cd1e7f`. Reçu du paquet (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-notices/source-package-candidate.json`)

La lecture confirme l’archive de 4 291 424 octets et sa racine unique. Les verrous Cargo et pnpm, le SBOM et les notices sont présents. `package.json` et `pnpm-lock.yaml` concordent avec les entrées du contexte Vitest 4. Le moteur identifie les deux bancs démarrés sans réseau avec l’image historique `sha256:2d81ec8639f174e73eb4a62ff1e0575ae6507cd152b7c27016bf9660bd1a107d`. Le montage du registre Cargo est en lecture seule sur `44201685`. Le prévol, les refus sur empreinte divergente ou étiquette existante, le transfert du tar et les constructions restent `not_run`. Construction historique de l’image (`../../../evidence/g0000-v1/bench/20261124/logs/image-build-20261124b.log`)

Après coordination avec Hector Ops, utiliser le banc existant de l’image épinglée. La recette qualifie le renderer et la construction Linux depuis le même tar. Elle maintient les journaux sous l’étiquette du paquet.

```sh
set -eu
bench=.claude/worktrees/g0003-m2-bench-tools/tools/bench/bench.sh
evidence=.claude/evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-vtparse-attribution
container=unleash-bench-m4-20261125
label=source-6b7dfba-6e209a0f
commit=6b7dfba44949c2756f1bcc4beb1829e387e72086
archive_sha=6e209a0f90587bddd279f21e8aac952c7085c7700c12696dfe934db361c095ef
inventory_tool=6179303bd98e435a804d4eff3dd7c1083dee7881
inventory=$(git show "$inventory_tool:tools/bench/renderer-module-inventory.mjs")
script_sha=$(shasum -a 256 "$bench")
test "${script_sha%% *}" = bb7dfc90a3d1f7e8016da13e86fcf0660ee1c2aef45f71584880151000cd1e7f
for step in preflight transfer install renderer rust; do
    test ! -e "$evidence/$label-$step.log"
done
sh "$bench" preflight "$container" > "$evidence/$label-preflight.log" 2>&1
sh "$bench" source-package "$container" "$label" \
    "$evidence/ovpt-unleash-6b7dfba-source-candidate.tar.gz" "$commit" "$archive_sha" \
    > "$evidence/$label-transfer.log" 2>&1
export UNLEASH_BENCH_SOURCE_LABEL="$label"
sh "$bench" renderer "$container" "$label-install" "$evidence/$label-install.log" 1800 \
    install --frozen-lockfile --offline --store-dir /opt/pnpm-store
sh "$bench" renderer "$container" "$label-renderer" "$evidence/$label-renderer.log" 1800 \
    exec node --input-type=module --eval "$inventory"
test "$(rg -c '^__UNLEASH_RENDERER_MODULES__ ' "$evidence/$label-renderer.log")" = 1
sh "$bench" cargo "$container" "$label-rust" "$evidence/$label-rust.log" 3600 \
    build --locked --offline -p unleash-daemon -p unleash-gui
```

Les commandes Darwin restent celles du README du paquet. Le runner Apple Silicon doit être adressable avec une session graphique pour observer le daemon à `ready` et l’ouverture de la GUI. La construction Linux constitue une preuve pour sa plateforme. [Recette macOS](../../../../README.md#ouvrir-linterface-graphique-sur-macos) · [Capacité Darwin](#26-novembre--capacité-de-qualification-darwin)

### 26 novembre — Attribution DEC du paquet source

`/root/vtparse_dec_attribution` vérifie l’archive `vtparse@0.6.2` qui déclare MIT, ses cinq fichiers comparables au commit WezTerm épinglé et le crédit à Paul Flo Williams. ROOT vérifie l’empreinte du XHTML primaire `72db5905ebd81bb4f3da420db66db390bfa6693704bc5e24aec74290d2ce691d`. Le commentaire HTML référence CC BY 4.0 et les métadonnées du SVG intégré référencent CC BY-NC-SA 3.0. La portée de ces mentions pour la table Rust publiée reste ouverte au titre d’ADR-14. Note du lot (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/rust-terminal-licenses/vtparse-dec-attribution.md`) · [Description d’origine](https://vt100.net/emu/dec_ansi_parser)

Le candidat `6e209a0f90587bddd279f21e8aac952c7085c7700c12696dfe934db361c095ef` est assemblé deux fois à l’identique, en 4 291 707 octets. Sur 1 379 membres, seuls `THIRD-PARTY-LICENSES` et `sbom.cdx.json` diffèrent de `64da77ed…`. Les 1 142 sources, 27 liens et trois verrous du commit `6b7dfba` concordent. Le CycloneDX conserve les licences déclarées, 1 247 composants et 3 362 relations, ajoute la référence au document source pour `vtparse` et rend zéro erreur au contrôle de schéma. L’ancienne archive reste disponible avec ses revues. La recette de transfert ci-dessus cible le nouveau candidat. La construction Docker et le lancement macOS restent `not_run`. Reçu de l’archive (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-vtparse-attribution/source-package-candidate.json`) · Validation CycloneDX (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-vtparse-attribution/sbom-validation.json`)

### 26 novembre — État de connexion GUI et témoin Darwin

`/root/m3_composition_spec` relève que `App.tsx` initialise le badge IPC à `connected` avant toute réponse du daemon. ROOT confirme le même code dans le candidat GUI de GLM et ajoute un seul test de présentation sur `task/g0006-m5/gui-socle`, base `182d8e7`. Après le relevé Standards sur `05a472f`, `7eb13c97cf79e3739cfb5e264b8b9e5ef833e3e8` vérifie l’absence du badge positif à l’ouverture et pendant que le transport retient `GetDaemonStatus`, puis sa présence après le résultat `ready`. Le test prépare le statut initial de T-F014-008. Spec et Standards acceptent son oracle sur ce commit. Le delta avec la base se limite au fichier de test et `git diff --check` termine à zéro.

Après coordination et prévol Docker, transférer une fois `7eb13c9` vers `unleash-bench-m5gui-20261125`. Utiliser le lanceur renderer maintenu et deux journaux pour `pnpm test src/test/fixtureTransport.test.tsx`, puis `pnpm test src/__tests__/appConnection.test.tsx`. La première sélection qualifie le transport laissé par GLM. La seconde doit atteindre l’assertion sur le badge initial avant le raccord du statut. Les deux sélections restent `not_run`.

Dans la recette native issue de `6b7dfba`, `unleash-gui` joint seulement le socket du rendez-vous canonique du compte. Démarrer le daemon dans une racine locale de test, sur le compte graphique dédié et avec son rendez-vous canonique disponible. Laisser le daemon choisir ce rendez-vous et conserver la sortie `ready-json`, dont le chemin du socket. Créer un projet de preuve au nom unique dans cette autorité et relire son UUID par l’IPC. Dans la fenêtre Tauri, afficher **Settings → Profils de modèles → Portée** et relever exactement la paire nom et UUID offerte par `ListProjects`. Le transport navigateur de fixture donne une autre forme de résultat et le panneau affiche alors « Impossible de lire les projets ». Conserver la preuve de l’archive, des binaires, de la réponse daemon et de la fenêtre du runner. La recette Apple Silicon attend son runner. [Rendez-vous et autorité](../../../architecture/runtime-lifecycle.md#emplacements-et-identité)

### 26 novembre — Enregistrement français et recherche Madrid

`/root/oss_source_sbom_research` retrouve la publication d’enregistrement français de `UNLEASH COLLECTIVE TALENT` n° `17 4 347 662`, classes 9, 35 et 42, datée du 13 juillet 2017 et sans modification par rapport à la demande. ROOT recalcule le SHA-256 du bulletin `3b37fb71641bbad5cbe7884a31c5c89319a8394691235efb6cdf546b85815d19` et retrouve la ligne en page PDF 22. Le bulletin de demande 17/15 relie le même numéro au signe représenté, vérifié par le rendu de sa page PDF 170. DATA INPI et TMview laissent le statut actuel indéterminé. Les recherches Madrid en classes 9 et 42 sur les désignations France et UE attendent les pages de résultats d’un accès autorisé. [BOPI 17/28 volume II](https://www.inpi.fr/sites/default/files/import/bopis/2017-28v2.pdf#page=22) · Rendu du signe (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/nom-ovpt-unleash-fr-bopi-original-verify.png`) · Sources, empreintes et filtres (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/nom-ovpt-unleash-fr-madrid.md`)

### 26 novembre — Attribution des modules du renderer

`/root/oss_skill_license` lit deux fois le `dist` historique du banc `ae290458` par l’API d’archive. Les réponses HTTP 200 portent le même SHA-256 `fb963f92944665c300f7edb13b9d804cac9a4a35064b397f40d17fb5fb6a2cd7`. Le reçu `36f329f6…` rattache les trois noms et tailles brutes aux arrondis des journaux M2. La recompression locale du JavaScript donne 265,08 kB et les journaux affichent 266,01 kB. Le prévol historique donne `commit=inconnu` et les journaux ne portent pas le digest du bundle. Le paquet npm `client-only@0.0.1` figure dans le verrou et son point d’entrée par défaut est vide. Les octets JS lus ne contiennent aucun marqueur correspondant. L’inclusion du module demeure indéterminée sans inventaire de modules. Joindre cet inventaire au build exact du tar `6e209a0f…` pour qualifier l’attribution. L’archive t0 ne contient aucun `dist` et sa construction reste `not_run`. Reçu des deux lectures et comparaison Git (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/npm-client-only-license/m2-renderer-artifact.json`)

ROOT prépare `renderer-module-inventory.mjs` sur `task/g0003-m2/bench-tools@6179303`. Le helper appelle l’API `build()` de Vite avec la configuration du paquet et compare chaque chunk Rollup au fichier écrit sous `dist`. La ligne JSON du même journal conserve l’empreinte du fichier et le `renderedLength` de ses modules. Ce champ distingue les entrées sans code rendu et indique la longueur avant les transformations finales du chunk. L’outil reste dans le worktree du banc et le tar source garde son empreinte. Le lancement par `bench.sh renderer` suit l’installation gelée et garde le marqueur terminal du banc. Le transfert et le build instrumenté restent `not_run`. [Recette du paquet](#26-novembre--transfert-du-paquet-source-dans-le-banc) · [Vite 7](https://v7.vite.dev/guide/api-javascript#build) · [Rollup](https://rollupjs.org/javascript-api/#rolluprollup)

Les deux revues indépendantes Matt Pocock acceptent le delta `2052e5870f6f52bf95c1cbc1407fd72c98710262...6179303bd98e435a804d4eff3dd7c1083dee7881`. `/root/m2_v021_spec` vérifie Vite 7.3.8 et Rollup 4.68.5 du verrou ainsi que la correspondance avec `vite build`. `/root/m2_v021_standards` vérifie le passage de l’argument et le rattachement prévu au journal du paquet. `git diff --check` et `sh -n` sur la recette terminent à zéro. Le contrôle confirme un seul appel de construction du renderer et retrouve l’empreinte `6e209a0f…` du tar, ainsi que celle de `bench.sh` sur `85dac40`. L’observation des modules de `client-only` reste liée au journal Docker de ce build.

### 26 novembre — Relevé R7 reproductible

Le relevé historique interroge `git grep -E` avec `\b`. Sur ce poste, il retourne le code 1 et zéro résultat dans un fichier versionné qui contient `T-F018-010`. La recherche avec le motif portable retourne les mentions. ROOT reprend le worktree `g0003-m2-bench-tools` sur `85dac40`, état propre observé, et livre `trace_report.py` en `b1e974d`. Les deux revues Matt Pocock demandent un chemin de sortie sous `.claude/evidence` et le rejet contrôlé des formes JSON invalides. Les deux corrections et contre-revues sont acquises sur `2052e5870f6f52bf95c1cbc1407fd72c98710262`. Le delta contient le script et son exemple d’invocation.

Les deux exécutions de la commande de relevé sur `dev` et onze candidats terminent à zéro. La sortie texte et le JSON concordent à l’octet entre les révisions de l’outil. Le JSON conserve les SHA complets et compte 37 reçus `passed` sur 239 exigences, 55 mentions sur `dev` et 95 sur l’union. Les preuves acceptées proviennent du premier SHA. Les mentions incluent les commentaires et les préfixes de noms de tests. Rapport exact (`../../../evidence/g0000-v1/gap-map/20261126/trace-2052e58.json`) · Terminal du relevé (`../../../evidence/g0000-v1/gap-map/20261126/trace-2052e58.log`)

Le 26 novembre à 21 h 29 UTC, les résultats Docker R111 attestés par Hector concernent ses bacs. Le canal de coordination `127.0.0.1:65154` refuse encore la connexion directe et la lecture TUI échoue au transport. La sonde `lsof` ciblée s’est bloquée sur SMB et son PID `37940` reste en état `U` après une demande d’arrêt. Pour ce canal, la prochaine observation utilise la connexion TCP bornée. Le prévol d’exécution et d’écriture, puis les deux suites V021 sur `f7c7a11e`, restent liés au créneau partagé. [Relevé Hector](../../../../../ovpt-hector/docs/EXECUTION_STATE.md)

### 27 novembre — Reprise de l’assemblage source

`/root/source_notices_spec` retrouve la recette reproductible dans le pack EXT-OSS et confirme l’absence de lanceur maintenu à `6b7dfba`. ROOT prépare `tools/source-package.py` dans le checkout `g0008-m7-source-license-spdx`, sur `task/g0008-m7/source-license-spdx@6b7dfba44949c2756f1bcc4beb1829e387e72086`. Le fichier non suivi donne `8aa8c2eb42e0bcbcb48bba7b30e5dbfd8a740409ad0954eafeeca39bb7760cb2`. Finaliser la commande de contribution et reproduire le tar de `6b7dfba` avec les trois entrées exactes avant les revues. Cette reprise reste à exécuter. Recette et reçu historiques (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-vtparse-attribution/source-package-candidate.json`)

L’inventaire du tar `6e209a0f…` trouve neuf fichiers `.claude/state/`, dont plusieurs portent des chemins propres au poste ou renvoient aux preuves locales. Examiner le périmètre documentaire de l’archive publique avant de figer le paquet V1. La construction du paquet source et la qualification Apple Silicon restent `not_run`.

ROOT fige la recette et son usage dans `CONTRIBUTING.md` à `810137ed783edf1d62f89c231ae8ffe5374067bf`. La commande `python3 -B tools/source-package.py 6b7dfba44949c2756f1bcc4beb1829e387e72086 <sortie-neuve> --inputs <pack-de-métadonnées>` et `cmp -s` donnent 0. L’axe Spec `/root/oss_assembler_spec` (Sol 6.1 ultra pour la provenance de l’artefact) accepte le périmètre. L’axe Standards `/root/oss_assembler_standards` (Terra 6.1 ultra pour la revue bornée du CLI) relève la suppression possible d’un fichier concurrent et demande de préciser les trois entrées. Le rattachement du lanceur est EXT-OSS et ADR-14 selon le registre des exigences et la contre-revue.

`7c8bcb6aec942a4befc4130ed57b3bf7c98de4f7` essaie la publication exclusive du reçu par lien physique. L’assemblage réel rend 1 à `os.link`, avec `Errno 45` sur le stockage SMB. Le répertoire de sortie est absent après le rollback. `7c6feca80ee735c8580eefbae877d05c82059f05` conserve le répertoire neuf, les deux ouvertures exclusives et le nettoyage des seuls chemins créés. Après une interruption, le reçu peut être partiel et s’utilise après le terminal 0 et la comparaison d’empreinte. Les contre-revues sur ce delta acceptent le périmètre et notent la limite de nettoyage en cas d’interruption ou d’erreur de suppression.

Sur SMB, le lanceur `7c6feca` termine à 0, puis `cmp -s` rend 0 contre le tar historique. Le reçu de cette exécution désigne la source `6b7dfba`, SHA-256 `6e209a0f90587bddd279f21e8aac952c7085c7700c12696dfe934db361c095ef`, 4 291 707 octets, 1 142 fichiers, 27 liens, 3 verrous et 2 pièces embarquées. La préparation des métadonnées, la construction du produit dans Docker et la qualification Apple Silicon gardent leurs propres résultats. Le reçu porte `source_build=not_run`. Reçu du lanceur maintenu (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-vtparse-attribution/maintained-7c6feca8/source-package-receipt.json`) · Archive de référence (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-6b7dfba-vtparse-attribution/source-package-candidate.json`)

L’appui `/root/source_notices_spec` recense 14 liens entrants vers les neuf fichiers d’état du tar. Treize entrent dans le contrôle documentaire, dans `dev/retours-experience.md`, `research/local-model-sources.md` et `rules/testing.md`. Le dernier se trouve dans `qualification/m1/exit.md`. Le dossier de conception exclut déjà l’état de son manifest. Avant le paquet public, traiter ces renvois sur un candidat distinct et vérifier l’inventaire et la validation du dossier extrait.

Après la fin des deux revues, ROOT compare les deux copies générées à l’archive de référence et vérifie l’égalité des deux reçus avec le reçu historique. Les deux copies exactes sont retirées, soit 8 583 414 octets logiques. Leur absence physique est contrôlée. Les reçus, la recette et le tar de référence restent disponibles pour le build.

Sur `7c6feca`, `tools/design-package/validate.py` avec le cache de schémas existant vérifie 404 fichiers, 504 empreintes, 27 schémas, 35 documents et 3 871 liens. Terminal 0, zéro erreur et zéro avertissement. Dans `crates` et `apps`, la recherche des chemins littéraux `.claude/state` et `current-state.md` trouve seulement deux tests qui vérifient le refus ou l’exclusion du suivi. Dans `tools` et `.github`, elle retrouve `tools/design-package/current_state.py`. L’essai du paquet public extrait et sa construction gardent leurs propres preuves.

### 27 novembre — Candidat source public

`task/g0008-m7/source-license-spdx@44f4714bdcf7065cb2458347d7d5e1dca2a8acd3` ajoute une seule règle `export-ignore` pour `/.claude/state`. Dans les quatre documents concernés, les 14 liens vers le suivi deviennent des références aux titres historiques ou au RETEX public. Les neuf fichiers d’état restent versionnés et le diff de cet arbre est vide. `regen.py` rend 404 fichiers de manifest et 504 empreintes. `git diff --check` rend 0. `/root/oss_assembler_spec` et `/root/oss_assembler_standards` relisent le delta depuis `7c6feca`, sans écart confirmé. La navigation directe vers les journaux depuis ces documents est remplacée par leurs titres dans le checkout aussi.

Après rapprochement des entrées avec `/root/source_notices_spec`, le préparateur accepte uniquement les neuf chemins de delta depuis `6b7dfba`. Le nouveau SHA remplace l’identité dans les trois pièces et le SBOM passe en révision 7. Les empreintes des trois verrous concordent et `validate-source-sbom.py` rend zéro erreur pour 1 247 composants et 1 245 entrées de dépendance. Le lanceur compare deux assemblages identiques en mémoire, puis écrit le tar de 3 900 519 octets, SHA-256 `e55551ba5971d6a9402ae49944dd6dfd346311b9481809161dbba30bd04350f7`. Le reçu donne 1 134 fichiers, 27 liens, les deux pièces embarquées et `source_build=not_run`. Recette de dérivation (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/prepare-public-source-candidate.py`) · Dérivation (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-44f4714bdcf7-public-export/metadata-derivation.json`) · Reçu du tar (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-44f4714bdcf7-public-export/assembled/source-package-receipt.json`)

Après confirmation du créneau et prévol, reprendre la [recette de transfert](#26-novembre--transfert-du-paquet-source-dans-le-banc) avec l’étiquette `source-44f4714-e55551b`, le SHA et l’empreinte ci-dessus et le tar `assembled/ovpt-unleash-44f4714bdcf7-source.tar.gz` du nouveau pack. Conserver le transfert unique et les journaux renderer avec inventaire de modules et Rust dans ce pack. Le lancement Apple Silicon garde son contrôle natif dédié.

La comparaison du nouveau tar à `6e209a0f…` retrouve uniquement les neuf chemins Git attendus, les deux pièces embarquées et le retrait de neuf fichiers et six répertoires d’état. Le SBOM et le graphe concordent après normalisation des champs d’identité et de révision. Les 3 362 relations et le corps des notices sont identiques. La lecture de 412 fichiers Markdown et HTML du paquet ne retrouve aucun lien local vers l’état exclu. Le validateur exécuté depuis l’archive extraite rend 0 avec 404 fichiers, 504 empreintes, 27 schémas, 35 documents et 3 859 liens vérifiés. La copie extraite a été retirée et son absence physique est confirmée. Recette de vérification (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/verify-public-source-archive.py`) · Terminal et inventaire (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-44f4714bdcf7-public-export/archive-export-validation.json`)

Dans le relevé ciblé des signatures de chemins du poste, deux rapports historiques M0 conservent des sorties Cargo avec un chemin de checkout, `qualification/m0/dependencies.md` et `qualification/m0/spike-contracts-knowledge.md`. Consigner la disposition de ces extraits avant publication. Ce relevé couvre 1 134 membres réguliers d’au plus deux mégaoctets et porte uniquement sur les trois motifs recherchés.

### 27 novembre — Extraits M0 portables

ROOT avance `task/g0008-m7/source-license-spdx` à `4df61b4680cb256fb94f653b62c7089e43ff1aae` depuis `44f4714`. Les deux rapports M0 remplacent 46 chemins de checkout par `$WORKTREE_ROOT` et six chemins de compilation par `$CARGO_TARGET_DIR`. Chaque rapport explique les variables. La mention d’extrait exact d’`otool` devient un extrait. Les revues Spec et Standards comparent chaque fichier aux blobs du parent et confirment l’identité des autres octets, y compris commandes, versions, observations et conclusions historiques. `git diff --check` rend 0. Les projections R7, les sources produit et leurs verrous sont identiques.

Le préparateur réutilise les métadonnées vérifiées de `44f4714` pour ce seul delta. Son profil historique reproduit quatre fichiers à l’octet et le nouveau refuse une transition sans les deux rapports. Le CycloneDX révision 8 passe le contrôle de schéma avec 1 247 composants et 3 362 relations. L’assembleur produit deux flux identiques puis écrit le tar de 3 900 577 octets, SHA-256 `0040ca6a6546a035cdc20520f7b62e24d9b9c7a17a1b389454c7de36e889a1bb`. Les trois verrous et le corps des notices concordent avec le parent. Le contrôle de l’extraction rend zéro erreur et zéro avertissement sur 404 fichiers de dossier, 504 empreintes et 3 859 liens. Il retrouve zéro lien vers le suivi dans les 412 documents Markdown et HTML. La copie extraite est retirée. Dérivation (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-4df61b4680cb-portable-reports/metadata-derivation.json`) · Reçu du tar (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-4df61b4680cb-portable-reports/assembled/source-package-receipt.json`) · Contrôle de l'extraction (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-4df61b4680cb-portable-reports/archive-export-validation.json`)

Le contrôle ciblé lit les 1 136 fichiers réguliers, pièces embarquées comprises. Il retrouve les 52 substitutions et cinq valeurs de fixture macOS identiques. Les empreintes des pièces embarquées concordent avec leurs fichiers d’entrée et leur reçu. Le témoin rejette les métadonnées du parent associées au nouveau tar et le vérificateur refuse un Python lancé sans assertions. Le tar `44f4714` reste l’entrée de comparaison de cette recette. Correspondance des chemins et des pièces (`../../../evidence/g0000-v1/20261126-source-sbom-syft-v1.46.0/source-4df61b4680cb-portable-reports/host-path-and-metadata-comparison.json`)

L’appui `/root/source_notices_spec` confirme 26 sorties protocole et 10 sorties GUI sans SPDX au parent `44f4714`. Le delta des rapports laisse leurs blobs et les deux générateurs identiques. Reprendre les deux filtres en mode génération, contrôler le seul ajout SPDX, adopter les sorties et relancer les mêmes filtres en mode vérification. La recette de transfert peut qualifier le tar `4df61b4` sous l’étiquette `source-4df61b4-0040ca6`. La qualification t0 doit porter sur l’archive de sortie après adoption des types. La génération, le build du tar et le témoin Apple Silicon restent `not_run`. [Génération SPDX](#26-novembre--mentions-spdx-des-migrations-et-des-types-générés) · [Transfert](#26-novembre--transfert-du-paquet-source-dans-le-banc)

### 27 novembre — Raccord de la reprise IPC M3

ROOT réunit le contrat du brouillon dérivé et son témoin IPC dans `task/g0004-m3/ipc-raccords@ec923ff`. Les 17 chemins du contrat sont repris à l’octet. Les deux revues et le validateur documentaire sont verts. Les filtres F005, F006 et catalogue Rust utilisent un seul futur transfert. Le test nominal F006 exige un état de publication autorisant le projet et les octets lus par `ReadArtifact`. Le candidat n’a pas encore de résultat produit. [Composition et recette](../g0004-m3/journal.md#27-novembre--composition-du-contrat-et-du-témoin-f006)

À 00 h 30 UTC, le canal Ops renvoie `Connection refused`. Le moteur `86bfe1d3` répond en lecture et les bancs `ae290458` et `44201685` sont démarrés, réseau `none`, `ExecIDs=null`. R130 termine au résultat attendu sur le bac Hector, retiré. La priorité Docker reste le prévol Unleash puis les deux suites V021 sur `f7c7a11e` après confirmation du créneau.

### 27 novembre — Reprise du témoin de connexion GUI

ROOT a vérifié le banc GUI `ff53a5cf6fc2`, réseau `none`, puis transféré `7eb13c97cf79e3739cfb5e264b8b9e5ef833e3e8` et installé le lockfile pnpm avec `install --frozen-lockfile --offline --store-dir /opt/pnpm-store` (code 0). Sur ce SHA, `pnpm test src/__tests__/appConnection.test.tsx` atteint la ligne 24 et échoue car le badge IPC indique `connected` avant la réponse du daemon. `pnpm test src/test/fixtureTransport.test.tsx` rend 12 réussites et 1 échec à la ligne 347. Le snapshot initial délivré par le double contient `{ missions: 2 }` et l’oracle de coupure attend `null`.

`/root/m2_standards_c2` reprend la correction dans `.claude/worktrees/g0006-m5-gui-socle` sur `task/g0006-m5/gui-socle` à partir de ce SHA. Mandat Codex2, Sol 6.2 Max, parent `/root`. Mandat borné à la présentation du statut et à l’oracle de la fixture. ROOT conserve les deux témoins rouges, transfère le correctif au banc et accepte le lot après les deux verts et les contrôles renderer applicables. Ce témoin prépare l’état initial de T-F014-008. Le scénario complet de restauration du contrat reste ouvert. [Preuves acceptées](#27-novembre--renderer-de-connexion-et-adaptation-aux-petites-largeurs)

En parallèle, `/root/m2_spec_c2` traite le témoin V021 sur le candidat de composition M2. ROOT vérifie les cinq exemples JSON de F006 sur le banc M3. Chaque banc utilise le verrou du target Cargo partagé pour les campagnes.


Le correctif revu `548bddb49aa3bd7397990bcd23974ca600b9afbb` fait passer 17 tests ciblés et le typage. Le lint relève trois diagnostics dans les deux tests et leur transport de fixture. ROOT les corrige sur `8841fa9e4dc2ac779aa6c5961ba6cb45ae4ac663` sans changer les assertions. Sur ce SHA, `pnpm lint`, `pnpm typecheck`, `pnpm build` et `pnpm test --maxWorkers=2 src/test/fixtureTransport.test.tsx src/__tests__/appConnection.test.tsx src/__tests__/accessibility.test.tsx src/__tests__/load.test.tsx` rendent 0 dans le banc GUI Linux ARM64. Les quatre fichiers de test totalisent 17 succès. Vite signale un chunk au-dessus de son seuil indicatif. Le build livre un renderer, distinct de la validation Tauri native.

Dans Chromium Docker, la fixture n’émet `ready` qu’après l’observation du statut d’attente. Le badge confirmé est visible, `aria-live="polite"` et le premier focus clavier sont présents aux quatre largeurs demandées. La page occupe 762 px aux largeurs 320 et 390, puis 768 et 1440 aux largeurs correspondantes. La cause mesurée est l’affichage de 720 px de la vue xterm à gauche de laquelle se trouvent 42 px de marges. `/root/m2_standards_c2` reprend le seul CSS de la zone `.xterm-host` dans le checkout M5. ROOT vérifie que le contenu demeure défilable localement et que la page tient dans les quatre fenêtres. Le montage direct SMB échoue à la résolution par Docker. Le transport en archive vers un conteneur de test éphémère a exécuté le témoin sur le build exact.


### 27 novembre — Renderer de connexion et adaptation aux petites largeurs

Le commit `ebcd2d88880068f2666ee480dc786dcd92dfe887` confine le défilement horizontal à la vue `.xterm-host`. Sur ce SHA, ROOT accepte les terminaux 0 de `pnpm build`, `pnpm lint`, `pnpm typecheck` et `pnpm test --maxWorkers=2 src/test/fixtureTransport.test.tsx src/__tests__/appConnection.test.tsx src/__tests__/accessibility.test.tsx src/__tests__/load.test.tsx`. Les deux rouges de `7eb13c9` sont verts et les quatre fichiers totalisent 17 réussites sans échec. Vite conserve son avertissement de taille du bundle.

ROOT a transféré le renderer construit dans Chromium 1208 par archive, réseau `none`, avec un serveur statique sur la boucle locale du conteneur éphémère. Le double Tauri retient la réponse de `op_get_daemon_status`. Le témoin vérifie `connecting`, libère `{mode: "ready"}`, puis vérifie `connected` et son annonce ARIA. Après la touche Tab et deux images navigateur, le premier bouton rend un contour calculé de 2 px. Le test mesure les largeurs de page et le défilement de la zone en modifiant son `scrollLeft`. Il passe à 320, 390, 768 et 1440 px, sans débordement global. Le contenu de la vue défile dans sa zone lorsqu’il déborde. Le mode de mouvement réduit est actif à chaque mesure. Capture du header à 390 px (`../../../evidence/g0006-m5/20261127T084518Z-gui-connection-codex2/connexion-390.png`)

Le renderer actuel utilise le fond `#F5F6F8` et le focus `#4D46C8`. La référence OVPT documente `#FAFAF8` et `#5555FF`. L’harmonisation visuelle globale et le parcours complet de T-F014-008 restent à qualifier dans M5. Le témoin natif Darwin reste ouvert. ROOT conserve le candidat et son checkout jusqu’à l’intégration M5.


ROOT a vérifié le retrait du conteneur Chromium et de la copie temporaire du renderer. Cette dernière occupait 246 912 Kio selon `du -sk`. La recette est consignée ci-dessus. Les 35 fichiers temporaires du pack ont été retirés après revue (3 697 100 octets logiques). La capture à 390 px est le seul élément conservé pour la remise.

### 27 novembre — Décodage des workflows intégré à M3

`goal/g0004-m3@17ea3c3` intègre le décodeur des profils v1 à v1.2.
Docker Linux ARM64 confirme 21 réussites, Clippy strict, rustdoc et formatage.
ROOT a repris la crate et les seules entrées Cargo nécessaires sur la base M3
après les deux revues indépendantes. Les preuves portent sur le décodage pur.
La validation sémantique et le parcours durable de publication restent ouverts.
[Détail M3](../g0004-m3/journal.md#27-novembre--décodeur-de-workflows-intégré-à-m3)

### 27 novembre — Références locales des workflows

`goal/g0004-m3@0a64584` vérifie l’unicité des nœuds et l’existence
des références locales avant les passes de portée et de catalogue.
Le harness passe 27 tests, Clippy strict, rustdoc et le formatage
dans Docker. Le Goal reste en cours. [Reçu M3](../g0004-m3/journal.md#27-novembre--références-locales-intégrées)

### 27 novembre — Client ListRuns intégré à M3

`goal/g0004-m3@0929478` intègre le client Rust de pagination et d’ouverture
du run à la version engagée. Le contrat du protocole et le test client passent
dans Docker Linux ARM64. Deux régressions reproduites avant correction
couvrent les bornes et la forme des objets. Le producteur Store et daemon
et son raccord aux clients natifs conservent leurs essais propres. Le jalon M3
reste en cours. [Intégration et preuves](../g0004-m3/journal.md#27-novembre--client-et-contrat-listruns-intégrés)

Sur le candidat source `ec923ff`, le producteur passe le test SQLite de
pagination et le témoin de découverte sur socket après le build du renderer.
Les travaux suivants sont le port des sept chemins et le contrôle du
producteur avec le client déjà intégré. [Qualification](../g0004-m3/journal.md#27-novembre--qualification-du-producteur-listruns)

### 27 novembre — Qualification SQLite V022 puis V023

`task/g0004-m3/draft-migration-k1@6ca30d2` passe 7 cas de migration et
6 cas de brouillon dans Docker Linux ARM64. La base de départ V021
conserve son historique, la V022 de sauvegarde et la V023 de brouillon
enregistrent la même sauvegarde vérifiée, et les octets UTF-8 sont relus
après redémarrage. Clippy, formatage et contre-revue réussissent. La
composition cible reste liée à l’arrivée de la V022 dans M3.
[Journal K1](../g0004-m3/journal.md#27-novembre--composition-v022v023-du-brouillon)

### 27 novembre — Lecture paginée et renderer intégrés à M3

Le producteur `ListRuns` est intégré en `5dd7c54` après 11 cas vérifiés
en Docker Linux ARM64 et la contre-revue des limites wire. Le renderer
est intégré en `50bbfe7` après 37 tests et huit parcours Chromium avec
fixture IPC, clavier et quatre largeurs. ROOT garde la preuve composée
Tauri/TUI et l’exécution réelle sur le daemon ouvertes. Le verrou du
checkout canonique M2 est confirmé sur le NAS et son attribution exige
la vue des ouvertures administrateur. La CI `dev@a7a041c` ne liste
aucun run. [Journal M3](../g0004-m3/journal.md#27-novembre--renderer-workflows-intégré-à-m3)

### 27 novembre — Option de stockage MySQL distante

Louis demande un serveur MySQL centralisé configurable. SQLite reste
le moteur par défaut. ROOT retient comme hypothèse de réalisation
plusieurs bases possibles par serveur et un daemon actif par base.
La proposition `ADR-20` est intégrée comme telle sur la branche M3
en `122d4bc`, depuis `9cf88661bbb67f8a379d7e70a9b51e6ff9c7dcfb`.
`/root/m3_ast_c2`, Codex2 Sol 6.2 Max, parent `/root`, a relevé les
points de reprise et de portage depuis l’interface `UnleashStore`.
ROOT a précisé le verrou avant migration, les conditions de reprise du
writer, les artefacts, le format de restauration et le premier oracle IPC.

`sync.py` puis `regen.py` maintiennent le catalogue et les empreintes.
Le Python système manquait de `jsonschema`. La recette uv déjà éprouvée
rend 13 tests de dossier verts. La validation rend 0 erreur, 0 avertissement,
414 fichiers, 433 empreintes, 27 schémas, 46 documents et 3 836 liens.

```sh
uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py .
uv run --offline --no-project --with jsonschema python -B -m unittest discover -s tools/design-package
```

Le premier témoin à préparer reprend `CreateProject` avec la fixture
de réponse perdue après commit et vérifie reçu, révision et journal après
redémarrage. L’adaptateur et le choix de moteur sont `not_run`.

### 27 novembre — Témoins IPC intégrés et reprise de M2

M3 intègre en `2ddf938` la reprise du reçu de création de projet sur SQLite
et la lecture du même run par l’hôte GUI Rust et le worker TUI. Trois tests
ciblés passent dans Docker, ainsi que le lint et le formatage du candidat
exact. Les deux refs et les copies de qualification arrivées en fin
d’usage sont retirées. [Journal M3](../g0004-m3/journal.md#27-novembre--reprise-sqlite-et-lecture-commune-guitui)

M2 reste à 13 lots intégrés sur 16. Le port `9d0236e` de V021 donne
l’arbre qualifié dès fusion sur `a4b5ed0`. Le verrou SMB reste en place
avec propriétaire inconnu. Le contrôle F012 se poursuit dans le banc
Docker. Les six cas SQLite, Clippy strict et rustfmt passent sur
`dbfcd05`. Le port est ensuite intégré à la composition en `2e2730b`.
Les six cas SQLite et les six migrations passent sur ses sources, ainsi
que Clippy et le formatage. Le dossier composé valide avec zéro erreur
et zéro avertissement. Le raccord au daemon et le test IPC Darwin
restent ouverts. [Fusion V021](../g0003-m2/journal.md#27-novembre--fusion-v021-prête) · [Port Store F012](../g0003-m2/journal.md#27-novembre--port-store-f012-sur-la-composition)

### 27 novembre — Corrections Linux publiées et suites M2 et M3

Le candidat Linux M1 reprend les correctifs constatés sur M2. Après
les rouges reproductibles, 368 essais sur 114 suites passent à
l'arbre de `dev@299c680` en Docker ARM64, avec renderer, formatage,
Clippy et rustdoc. GitHub confirme le push `52121510105` et aucun
run sur ce SHA au dernier relevé. Les 369 essais macOS de `8598866`
restent la preuve native historique. [Journal M1](../g0002-m1/journal.md#27-novembre--contre-vérification-actions-et-darwin)

La composition M2 `c9bf7b3` lit les résultats de génération F012
après 42 tests de profil et six migrations SQLite. La branche M2
reste à `a4b5ed0`, 13 lots sur 16. L'intégration de V021 dépend de
la libération du verrou SMB. M3 intègre la visibilité statique
des résultats F006 en `029faf6` avec 30 tests. ROOT reprend les
raccords daemon et compilateur dans leurs chantiers respectifs.
Quatre branches temporaires sont retirées et les checkouts empruntés
sont rendus. [Journal M2](../g0003-m2/journal.md#27-novembre--projection-de-génération-f012) ·
[Journal M3](../g0004-m3/journal.md#27-novembre--validation-de-la-visibilité-des-résultats-f006)

### 27 novembre — Relève indépendante sur l’Overview TUI

Dans Docker Linux ARM64 `bce9c214417c`, réseau `none`, le filtre
`cargo +1.94.1 test --locked --offline -p unleash-tui --test t_f015_001_overview`
sur `57916c4239ae22bfddc65eb5717117c4dae32bcb` rend 1 réussite,
1 échec et 0 ignoré, terminal 101. Le premier appui sur pause porte
la révision attendue. Le second génère une nouvelle commande sur le
canal en mémoire avant que la première ait reçu sa réponse. Le test
échoue à la ligne 187. Le rendu de l’état lu et de la demande a déjà
passé ses assertions.

`/root/m2_spec_c2` a rendu le candidat F006, puis reprend Codex2 dans
`g0006-m5-tui-overview` sur la branche de tâche existante. Le critère
est un seul envoi avant le reçu et une indication d’attente dans
l’Overview. Le candidat M3 avance au banc et en revue pendant cette
relève. Les deux raccords M2 et la visite F009 continuent dans leurs
checkouts.

Le correctif `b7387f1` passe 14 essais TUI, dont les deux cas
Overview, dans le même banc. La revue indépendante confirme que la
garde préserve l’enveloppe suivie jusqu’au reçu. Clippy relève deux
écarts du socle Overview et Rustfmt quatre fichiers.
ROOT applique la sortie de `cargo +1.94.1 fmt -p unleash-tui`
venue du banc, puis résout les deux lints en `53305cc`. Le commit
conserve les assertions. Les contrôles du nouvel arbre restent
à terminer. Le transport TUI utilise une fixture en mémoire. La
reconnexion et l’inspection du reçu après issue inconnue restent
des critères distincts.

En parallèle, `/root/m2_standards_c2` transfère les témoins de
connexion GUI sur la base Workflows de M4. `c5e860e` passe
`pnpm install --frozen-lockfile --offline --store-dir /opt/pnpm-store`
dans le banc `ff53a5cf6fc2`, Linux ARM64 sans réseau. Les suites
`pnpm test --maxWorkers=2 src/test/fixtureTransport.test.tsx src/__tests__/appConnection.test.tsx`
donnent 12 réussites et 2 échecs. Le badge indique déjà
`connected` sans réponse. Le second échec retrouve l’ancien oracle
`null` alors que la fixture fournit `{ missions: 2 }`.
`/root/m2_spec_c2` reprend le correctif du renderer avec le
Workflows du jalon conservé. Les gates frontend et Chromium suivront.

Deux processus de vérification dans Docker ont attendu des
entrées-sorties noyau. `docker top` a localisé `rustfmt` et
`node` dans l’état D. Les commandes en cours ont fini sur le
même moteur. ROOT a conservé les preuves, séparé le contrôle
pnpm du cache Cargo et utilisé la sortie Rustfmt déjà obtenue
pour vérifier les chemins concernés pendant l’attente.

Les trois gates TUI passent sur `a86b83dc01fd0242aa8efaa59fcc35ecaeb9734d`
dans `bce9c214417c`. Rustfmt, 14 essais et Clippy strict sur tous
les targets et features rendent 0. Le dernier lint était un
argument de fixture passé par valeur. La branche M5 reste disponible
pour composer l’Overview avec les lectures Workflows de M3.

Sur `65fe32daf3504fd6f25c2d829bbe49072382d2ef`, le renderer composé
dans `ff53a5cf6fc2` passe ses 55 essais sur 8 fichiers,
`pnpm lint`, `pnpm typecheck` et `pnpm build`. Les témoins de
connexion, de fixture, de Workflows et de Settings passent.
Le build conserve l’avertissement Vite de taille de chunk. Le
test de l’hôte Tauri et les mesures sur les largeurs du nouveau
renderer restent à vérifier.

ROOT essaie le build exact `65fe32d` dans Chromium en clair et
sombre, préférence de mouvement réduit active. À 390, 768 et
1440 px, les largeurs utiles mesurées sont 375, 753 et 1425 px
et la page ne déborde pas. À 320 px, la largeur utile est 305 px
et le document s’étend à 319 px dans les deux thèmes. La ligne
de cache de l’activité dépasse son panneau. La zone terminal
défile localement et le focus clavier mesure 2 px. Le badge
porte `aria-live="polite"`. Le test navigateur utilise le build
statique sur la boucle locale. Tauri n’est pas lancé.

`/root/m2_spec_c2` reprend le correctif de mise en page à 320 px
dans le même checkout.
Le serveur local temporaire termine et son onglet de test est
fermé. Les cinq fichiers temporaires de formatage TUI,
152 210 octets logiques, sont retirés après acceptation de
`a86b83d`.

### 27 novembre — Renderer M5 sans débordement aux quatre largeurs

Le candidat `task/g0006-m5/gui-connection-port@9dc8bb3361627efb2ff2eccf0547cf0301739e8d`
fait revenir à la ligne le libellé du cache et les commandes
de l’activité. La colonne unique peut se réduire à sa largeur disponible.
Le banc Linux ARM64 sans réseau `ff53a5cf6fc2` rend 55 cas sur 8
fichiers et les trois autres gates à 0.

```sh
pnpm test --maxWorkers=2
pnpm lint
pnpm typecheck
pnpm build
```

Le build garde l’avertissement de taille du chunk Vite. Des tests
React signalent des mises à jour hors `act`. Chromium lit le build
statique de ce SHA sur la boucle locale. La requête de favicon
rend 404. Les ressources du renderer sont servies et aucun hôte
Tauri n’est démarré pour cette mesure.

En clair et en sombre, à 320, 390, 768 et 1440 px, les largeurs du
document égalent les largeurs utiles respectives 305, 375, 753 et
1425 px. Le focus clavier garde un contour de 2 à 3 px. Le badge
IPC hors connexion est annoncé avec `aria-live="polite"`, la
préférence de mouvement réduit est active et le terminal défile
dans sa zone. Le test de connexion sur fixture confirme aussi la
transition après réponse du daemon simulé. Tauri avec le daemon
reste à qualifier. Capture sombre 320 px (`../../../evidence/g0006-m5/gui-connection-port/9dc8bb3-dark-320.png`)

En parallèle, `/root/m2_spec_c2` reprend en lecture seule la
préparation du port de l’Overview TUI sur les lectures Workflows
du jalon M3. La vérification UI en mémoire et la qualification du
transport natif gardent leurs critères propres.

La capture précédente et les trois fichiers de l’aperçu local
ont été retirés après arrêt du serveur et fermeture de l’onglet.
Le retrait mesuré couvre 990 973 octets. La capture finale du
candidat testé est conservée pour la revue d’intégration.

ROOT ouvre `task/g0006-m5/tui-workflows-composition` sur
`bbf1213` dans le checkout M5 existant et préserve la branche
source `tui-overview@a86b83d`. Le mandataire reste
`/root/m2_spec_c2`, Codex2 Sol 6.2 Max, parent `/root`.
Le port conserve la navigation et les curseurs Workflows et
la commande de pause en attente, avec un seul client. La
lecture initiale de l’état nécessite un témoin distinct.
Les autres auteurs reprennent alors F003, F009 et F012 sur
leurs propres checkouts. ROOT exécute les gates Rust en série
sur le cache Cargo partagé.

Le port `d03ef04c0d6dca90030e000addbe54f95b51e7ec` conserve
le module Workflows et les deux témoins Overview. Les 18 cas
de `cargo +1.94.1 test --locked --offline -p unleash-tui` et
Rustfmt passent dans `bce9c214417c`, Docker Linux ARM64 sans
réseau. Clippy strict relève une continuation de liste de doc
dans `spaces/mod.rs`, ligne 11. Le même auteur corrige ce seul
paragraphe. Le témoin qui traverse les deux vues et la lecture
de `GetStateSnapshot` au démarrage restent à couvrir.

La correction de doc `e5b9fd3e8194991fc5199538445249837b47657d`
passe sur le même banc. Le filtre de crate rend 5 cas unitaires,
2 cas Overview et 11 cas d’intégration dont 4 Workflows, tous
réussis. Rustfmt et Clippy strict avec tous les targets et features
rendent 0. Le candidat de composition reste disponible sur sa branche
pour le témoin entre les vues et l’intégration M5.

Le contrôle `uv run --offline --no-project --with jsonschema python -B tools/design-package/validate.py .`
du dossier canonique se termine avec 0 erreur, 0 avertissement,
27 schémas et 35 documents validés.

### 28 novembre — Reprise du dépôt et des bancs

La perte de connexion du montage `/Volumes/personal_folder` interrompt
l’export F010, code 138 dans `git archive`. Côté NAS, le dépôt, le suivi et
les refs `9b50cba`, `8b361f2`, `8719b11` et `535d7f5` sont lisibles.
L’ouverture du même partage par Finder l’expose sous
`/Volumes/personal_folder-1`. L’origine SMB et les quatre SHA concordent.
ROOT réutilise les checkouts physiques existants. Les commandes Git des
worktrees spécifient le gitdir et le worktree correspondant à ce montage.

Le prévol de `3ddb8d3869d9` exécute Rust 1.94.1 dans Docker puis échoue à
écrire dans `/work`. Les écritures vers `/cargo-home` et `/cargo-target`
échouent également. Le banc a un `/tmp` en mémoire de 8 Gio. Une compilation
et un lien Rust minimaux y réussissent. Un Cargo home éphémère relié au
registre existant permet `cargo metadata --offline --locked` et est retiré
après le contrôle. `/root/m3_report_cas_standards` (Codex2, parent
`/root`) adapte le banc existant dans `task/g0003-m2/bench-tools` à
`6179303`. Il possède uniquement `tools/bench/bench.sh`. Aucun des trois
candidats n’a encore atteint ses tests finaux sur ce banc.

### 28 novembre — Banc en mémoire et travaux indépendants

`/root/m3_report_cas_standards` remet `a8339a30aa3485dfc4220354e57e74c0e8049946`
sur `task/g0003-m2/bench-tools`, limité à `tools/bench/bench.sh`.
`sh -n`, ShellCheck et `git diff --check` passent. ROOT vérifie le
prévol de `3ddb8d3869d9` avec `UNLEASH_BENCH_STORAGE=tmpfs` puis
transfère en parallèle F006 `8b361f2`, F010 `9b50cba` et F012/F003
`ea15d38`. Le mode conserve le registre Cargo et le verrou existants.
Les arbres des renderers concordent avec les bundles repris de
`1f3f7b6` (F006 et F010) et de `4a3bb0c` (F012). Les deux
archives de transfert des bundles ont été retirées à la fin de la copie.

Rustfmt passe sur `9b50cba` et `ea15d38`. Le témoin F006 s’arrête
avant assertions, code 101, à la compilation de `aws-lc-sys` sur
l’en-tête système `/usr/include/aarch64-linux-gnu` (erreur I/O).
Trois bancs reproduisent cette erreur sur le prétraitement de
`#include <stdio.h>`. Le démarrage d’un conteneur de diagnostic nommé
`unleash-bench-headers-nov28` termine à 125 sur `overlay2` en lecture
seule. Docker ne liste aucun conteneur de ce nom après l’essai.
La qualification des suites daemon attend le rétablissement du
stockage de l’environnement Docker. Les autres projets actifs n’ont
subi aucune intervention. La requête GitHub de lecture des runs de
`dev@299c680` rend toujours une liste vide.

En parallèle, ROOT reconduit `/root/m2_spec_c2` dans le worktree M5
TUI existant sur `e5b9fd3`, avec écriture du seul témoin entre Overview
et Workflows (REQ-CLI-001/003 et REQ-WF-001). L’agent remet
`caee6a78861fa585ba9588f269aa9797d4c91e67` et libère le checkout.
Le test utilise `TestBackend` et un canal en mémoire. Il vérifie le
même `command_id` au retour, l’absence de réémission et le même
`receipt_id` après le résultat injecté dans Workflows. ROOT transfère
ce SHA et lance le test ciblé dans Docker. `/root/m2_standards_c2`
relit le témoin. La lecture initiale `GetStateSnapshot` reste ouverte.

`/root/m3_ast_c2` prépare en lecture seule le prochain témoin F003.
`/root/m4_pagination_verify_c2` vérifie en parallèle le raccord
entre plan et lease F010. `/root/m3_report_cas_spec` reçoit
l’unique correction Rustfmt du témoin F006 sur son checkout.
Ces mandats restent sur Codex2, parent `/root`, dans les checkouts
existants. ROOT conserve l’intégration et les preuves des campagnes.

### 28 novembre — Livraison TUI pendant l’attente du SDK Docker

Le travail indépendant TUI livre le parcours Overview et Workflows.
Le témoin échoue d’abord sur le statut de pause, puis ROOT intègre
l’arbre qualifié `1206e69` dans M3 après 19 tests Linux ARM64 sans
échec ni ignoré, formatage et Clippy strict réussis. Le run de fixture
s’ouvre dans Workflows sans réémettre la commande de pause. Deux refs
de composition TUI et la ref F009 déjà intégrée ont été retirées et
leur absence vérifiée. Les writers et relecteurs ont été réutilisés
dans la session Codex2. La lecture initiale continue dans le même
checkout. Les essais daemon F006, F010 et F012/F003 attendent des
en-têtes C lisibles. M2 reste à 13 des 16 lots sur sa branche de jalon.
[Validation TUI](../g0004-m3/journal.md#28-novembre--parcours-overview-et-workflows-intégré-à-m3)

### 28 novembre — Types TypeScript du protocole régénérés

`/root/m3_report_cas_standards` relève les deux commandes
et distingue les 26 fichiers protocole des 10 fichiers GUI.
Dans Docker Linux ARM64, sur `4df61b4`, le filtre de
synchronisation protocole compile et échoue au premier fichier
`ClientKind.ts` sans en-tête (un échec, code 101).
Le mode `UPDATE_TS_BINDINGS=1` régénère les 26 fichiers. La
comparaison confirme un seul ajout de ligne SPDX par fichier,
zéro ajout de chemin et zéro changement du corps. Le mode
comparaison repasse ensuite avec un succès sur le même arbre
de sources générées.

```sh
UPDATE_TS_BINDINGS=1 cargo +1.94.1 test --locked --offline -p unleash-protocol --test test_ts_bindings test_typescript_bindings_in_sync_with_repository -- --exact
cargo +1.94.1 test --locked --offline -p unleash-protocol --test test_ts_bindings test_typescript_bindings_in_sync_with_repository -- --exact
```

Le commit `d184e1b2eb0d9c8c538d9409f0b31106c2492605`
sur `task/g0008-m7/source-license-spdx` porte ces 26 seuls
ajouts de ligne. ROOT lit les blobs du commit et vérifie leur
égalité octet par octet avec les sorties Docker. L’archive
de transfert n’est utile que jusqu’à cette comparaison.
Les 10 sorties GUI demandent encore le filtre
`cargo +1.94.1 test --locked --offline -p unleash-gui --test gui_security_and_lifecycle t_gui_typescript_bindings_in_sync_with_repository -- --exact`,
le bundle du renderer et les dépendances natives Tauri
du banc. La V1 et M7 gardent leurs critères de sortie.
Preuve de régénération (`../../../evidence/g0008-m7/source-license-spdx/4df61b4-generated-protocol-regenerate-tmpfs.log`)

La lecture initiale TUI est intégrée à M3 sur `0ee55b3`.
20 tests TUI, Rustfmt et Clippy passent dans Docker. La TUI affiche
désormais la projection lue dès la connexion. Le témoin sur le canal
mémoire vérifie cette projection. Le contrôle dédié du worker sur
socket de fixture reste ouvert. La branche de ce lot est retirée.
[Validation](../g0004-m3/journal.md#28-novembre--chargement-initial-de-laperçu-tui)

Après vérification des 26 blobs Git de `d184e1b` et libération
des lecteurs, ROOT retire l’archive de transfert et la source
Docker temporaire M7 (13 089 620 octets logiques pour cette
source). Le cache réutilisable du banc reste en service pour
la TUI. Le suivi conserve les preuves encore utiles à EXT-OSS.

Le témoin du worker sur le socket de fixture passe et entre dans
M3 sur `ff52ad9`, avec les 21 tests TUI, Rustfmt et Clippy.
Cinq refs intégrées sont retirées sur cette reprise. Le retrait
physique du checkout TUI reste ouvert au retour du montage SMB
enregistré. Le validateur R7 du dossier canonique rend zéro erreur
et zéro avertissement.
[Preuve TUI](../g0004-m3/journal.md#28-novembre--témoin-du-worker-tui-sur-socket-de-fixture)

### 28 novembre — Reprise locale des essais natifs dans Docker

Le banc Unleash `3ddb8d3869d9`, Linux ARM64 sans réseau, exécute
GCC `12.2.0-14+deb12u1` et glibc `2.36-9+deb12u13`. Son disque
persistant reste en lecture seule, avec erreurs d’E/S sur certaines
entrées. ROOT exploite le tmpfs existant pour le seul SDK de qualification.
ROOT vérifie les en-têtes et métadonnées des archives Debian ARM64
avec les empreintes de Debian Snapshot.

| Archive | Version | SHA-1 publié |
| --- | --- | --- |
| libc6-dev | `2.36-9+deb12u13` | `cb5cd5166963a703cab607945b057cd597e3192c` |
| libgcc-12-dev | `12.2.0-14+deb12u1` | `90351a16b0420f3cc1155052b40672d37e869acc` |
| linux-libc-dev | `6.1.190-1` (Bookworm, version d’origine inconnue) | `16c2a81a14ff171426c4e51f78a42a2a101e1dc4` |
| libgtk-3-dev | `3.24.38-2~deb12u3` | `28d23a6ab2632b6c1b88fd36bb638fdcd836eb94` |

Extraire uniquement les en-têtes réguliers et les deux métadonnées
`gdk-3.0.pc` et `gdk-x11-3.0.pc`. Le premier fichier est confirmé
octet pour octet par SHA-256 à côté de la bibliothèque présente.
`pkg-config --modversion gdk-x11-3.0` rend `3.24.38` et `--libs`
résout les bibliothèques installées. Le témoin C compile, lie et exécute
un binaire lisant `stdio.h`, `stdint.h`, `linux/limits.h` et
`sys/syscall.h`. La recette Cargo passe `-nostdinc` avec les
répertoires d’en-têtes GCC, glibc et Linux en `-isystem` dans
`CFLAGS`, et le répertoire du fichier GTK dans `PKG_CONFIG_PATH`.
Le SDK reste sous `/tmp/unleash-bench-tmpfs/tmp/glibc-headers-nov28`
pendant les campagnes F006, F002 et les reprises indépendantes.
ROOT retire les quatre archives Debian après le transfert vérifié
et constate la disparition du dossier de preuve dédié, soit
5 891 856 octets logiques. Le SDK temporaire reste utilisé dans Docker.

L’essai IPC `t_f006_validation_reports_unavailable_semantic_pass`
atteint son assertion sur `8fb8d51` et échoue sur le motif
`OperationNotAuthorized` au lieu de `CapabilityUnavailable`.
L’oracle SQLite de redémarrage sur `a2aca04` passe, ainsi que
Clippy strict ciblé. Les opérations se déroulent dans Docker, avec
le renderer construit à partir des mêmes entrées Git. Le problème
d’E/S du disque Docker et les contrôles Darwin restent ouverts.
[Reprise des validations](../g0004-m3/journal.md#28-novembre--compilation-depuis-un-catalogue-publié)

### 28 novembre — Trois lots M3 conduits en parallèle

ROOT réutilise trois checkouts pour les écrivains F005 et
F006. Trois agents distincts relisent les candidats et les
preuves pendant l’exécution des tests Docker. Le refus
d’activation d’une branche sans décision durable, la
publication concurrente avec conservation du run v1 et la
revalidation du catalogue figé rejoignent M3 en
`19f74b6dd16befae384f0994f6a03106776b1b1d`. L’arbre exact
passe 49 tests ciblés, Rustfmt, Clippy et Rustdoc strict
dans Docker Linux ARM64. Trois branches de travail sont
retirées. Deux checkouts intégrés restent à fermer sur SMB
et le checkout GUI est rendu à son mandat précédent.
[Résultats et limites M3](../g0004-m3/journal.md#28-novembre--catalogue-figé-f006-intégré)

### 28 novembre — Démarrage natif et lecture des reçus intégrés

M3 avance sur `fc86343` avec le démarrage durable d’un run
au skill v2. La campagne sur l’arbre exact passe 53 cas,
Rustfmt et Clippy ciblé. M4 avance sur `979c7c0` avec la
relecture par blocs d’un reçu après redémarrage. Dix-huit cas,
Rustfmt et Clippy ciblé passent. Les branches de tâche sont
retirées et les checkouts prêtés sont rendus à leur base.
[M3](../g0004-m3/journal.md#démarrage-natif-intégré-à-m3) ·
[M4](../g0005-m4/journal.md#lecture-par-blocs-intégrée-à-m4)

Le diagnostic Astra pendant l’attente SMB observe des
processus Git en état d’attente non interruptible sous les
deux daemons Codex. Le relevé ne relie pas ces processus au
verrou d’index M2. La fusion M4 et le transfert F005 aboutissent
sur leurs handles initiaux. Le verrou d’index de M2 garde son
inode et sa condition de reprise distincte.

Le prochain essai indépendant M5 est le rejeu CLI d’une
`PauseMission` sur le socket de fixture. Le test existant
sur `371eea0` vérifie le reçu d’origine et un seul effet.
La remise historique de GLM `src/op.rs` est toujours non
suivie et conserve l’empreinte Git
`173105e051bab4d393942247d92259e761850223`. ROOT fera le premier
essai fonctionnel sur l’archive du commit, avec le WIP préservé.
La persistance de l’intention et sa reprise gardent leur oracle
propre dans F015. Le jalon M5 reste en attente de composition.

Docker sur `371eea0` compile l’essai CLI puis échoue dans la
fixture avant la commande, sur les UUID de `SAMPLE_RECEIPT`.
Sol `/root/m2_standards_c2` remet `c64806e` avec les quatre
identifiants valides. Le retour Git et l’empreinte du WIP
préexistant sont vérifiés. La campagne du même filtre reprend
dans Docker, et le test doit encore atteindre la commande.

Sur `c64806e`, le filtre atteint le parseur du vrai binaire et
échoue au premier appel avec `unrecognized subcommand 'op'`.
Un test échoué, zéro ignoré. Le checkout ne contient que le
brouillon non suivi attendu en plus du commit testé. ROOT confie
à nouveau le raccord de l’entrée CLI à Sol `/root/m2_standards_c2`
sur `task/g0006-m5/cli-op`, avec le même témoin local en Docker
comme critère de reprise. Le brouillon GLM est la base à préserver.
Sortie Docker (`../../../evidence/g0006-m5/cli-op/docker-m5cli-op-after-receipt-fixture-20261128.log`)

Sur `9f93bb270f0f6eedb8555c0191a371a8b291a258`, le test exact
de rejeu de `unleash op` passe dans Docker. Une réussite, zéro
échec et zéro ignoré. Les revues indépendantes suspendent
l’intégration. `/root/m5_cli_op_spec` (Codex2 Sol 6.2 Max)
trouve l’emprunt possible de la lignée courante en cas de
rejeu sans lignée explicite et un témoin faible sur les octets
du payload. `/root/m5_cli_op_standards` (Codex2 Terra 6.1
Ultra) relève le plafond de chargement manquant, les écritures
synchrones dans la tâche async et le diagnostic sur pipe fermé.
Tous deux sont mandatés en lecture seule par ROOT. Sol
`/root/m2_standards_c2` reprend les témoins et les corrections
dans le même checkout. La persistance locale de l’intention
avant dispatch reste un critère de F015. Vert nominal (`../../../evidence/g0006-m5/cli-op/docker-m5cli-op-connected-9f93bb2.log`)

Docker exécute les trois tests sur `201e0bf31b7b3f3cb8d21f0583258d05301499bb`.
Le rejeu avec lignée explicite retrouve le reçu et le payload exacts.
Les deux nouvelles assertions échouent sur les chemins connus.
Le rejet local de la lignée manquante et le plafond avant transmission
restent à implémenter. Une réussite, deux échecs, zéro ignoré,
terminal 101. ROOT transmet les deux rouges au même écrivain.
Régressions (`../../../evidence/g0006-m5/cli-op/docker-m5cli-lineage-payload-201e0bf.log`)

`077a3868d5883b4326b646d02e4b2f045f0a1ec5` passe les trois
scénarios dans Docker (3/0/0). Il garde la lignée originale si
elle est fournie, refuse une clé seule avant envoi et lit au
plus `MAX_FRAME_BYTES + 1`. Le refus wire de restauration reste
visible. Rustfmt trouve des hunks et Clippy signale sept erreurs
sur l’entrée CLI. Standards confirme le retrait des écritures
synchrones de la tâche async, puis isole un arrêt de `watch`
resté non qualifié pendant une écriture sur un flux saturé.
Sol reprend les lints et un témoin dédié. La CLI garde son lot
ouvert et la persistance reste à raccorder.
Trois essais et lints (`../../../evidence/g0006-m5/cli-op/docker-m5cli-lineage-payload-077a386.log`)

Sol livre `097381fd09b5a6a3e77e1ae6790d6c6aee3d0b39`, témoin
seul de `watch` avec stdout saturée. Le banc doit mesurer la
sortie du seul enfant de fixture avant tout drainage et le
curseur du dernier enregistrement complet. Le commit distinct
`d621062fd9c9a64c7feaaddbc28ca4ff9a40148f` traite les sept lints
et les hunks de formatage connus. Le candidat, les lints et le
témoin d’arrêt attendent leur propre contrôle Docker.

Sur le témoin seul `097381f`, Docker confirme le blocage de
sortie de `watch`. Après une première ligne et le début de
la suivante, l’enfant ne quitte pas dans les cinq secondes
suivant l’interruption alors que le lecteur reste ouvert.
Un échec, zéro ignoré et terminal 101 après nettoyage du
processus de fixture. Sol reprend le traitement de sortie à
partir de `d621062`, avec le test et les trois oracles existants.
Sortie saturée (`../../../evidence/g0006-m5/cli-op/docker-m5cli-watch-backpressure-097381f.log`)

`6504bf87ac399f6e5e83120c920904a231f90a2d` rend le curseur de
la dernière ligne complète. Spec confirme ce point par lecture.
Standards maintient une réserve sur les flags partagés entre
le descripteur dupliqué et les autres écrivains du pipe.
`e4997bff597f16474d5c9ed8eaa4ca92b16f9cb8` ajoute l’assertion
sur les flags tout en conservant le témoin de sortie saturée.
Docker s’arrête à la compilation sur la dépréciation de
`AsyncFd::with_interest` dans la version Tokio du verrou.
Zéro essai exécuté sur ce SHA, terminal 101. Sol reprend
l’écriture dans le même checkout sur un travailleur propre à
`watch`, avec un seul enregistrement en vol et un accusé
d’écriture complète avant d’avancer le curseur.
Compilation du témoin (`../../../evidence/g0006-m5/cli-op/docker-m5cli-watch-flags-e4997bf.log`)

Sur `b852ed2708c5beccc1862c0b4a944e1b32fd0f36`, Docker passe
le témoin d’arrêt sous pression avec les flags inchangés et les
trois cas de rejeu (4/0/0). Rustfmt signale deux hunks. Clippy
strict signale des arguments et des indexations dans les deux
suites de test. La revue relève aussi un fil qui peut survivre
au retour de la future de bibliothèque, et le cas d’un pipe
hérité déjà non bloquant.

ROOT vérifie que seul le binaire appelle l’entrée de ce candidat
et que le module est absent de `dev`. Sol reprend l’entrée
privée du binaire et prépare le témoin du pipe non bloquant.
Le curseur de reprise n’inclut qu’une ligne dont l’accusé
d’écriture complète est observé. Si le signal arrive avant
l’accusé de la dernière ligne, cette ligne peut être rejouée.
Le contrat conserve les diagnostics NDJSON et l’absence de
perte par avancement prématuré du curseur.
Quatre résultats et contrôles (`../../../evidence/g0006-m5/cli-op/docker-m5cli-watch-thread-b852ed2.log`)

Sous Docker, le témoin seul `e67b489af56b6e5bdd99a38efa3115a53f9fc0c6`
prescrit de maintenir un pipe hérité déjà non bloquant et saturé
sans diagnostic, puis de lire le même enregistrement complet et son
curseur. `t_f015_002_op_watch_resumes_nonblocking_stdout -- --exact`
échoue sur l’assertion d’attente, un cas exécuté, zéro ignoré,
terminal 101. ROOT remet le résultat à Sol. Le commit séparé
`5382da4` contient les corrections de lint des deux fixtures.
Résultat du pipe non bloquant (`../../../evidence/g0006-m5/cli-op/docker-m5cli-watch-nonblocking-e67b489.log`)

`e5a067f` maintient le pipe non bloquant sous pression sans
modifier ses flags. Le binaire devient propriétaire du sous-parcours
`op`. Les deux cas `watch` et trois cas de rejeu passent.
Les deux revues sont favorables. Rustfmt et un lint de longueur
dans le témoin restent rouges. Sol les corrige sur
`d39d8fac731ee917a43fa5e2651e5de58216c38a`. Docker exécute
cinq essais (5/0/0), le formatage et Clippy strict, terminal 0.

La fusion complète du prototype avec `c6ff4f4` expose des
conflits hérités du moteur de workflow sur sa base M2.
ROOT reprend seulement les six fichiers de la crate CLI
et son arête vers `rustix` 1.1.6 dans
`task/g0006-m5/compose-dev@a80818e917a76439b3f7be44da10b358117bd809`,
parent direct `c6ff4f4`. Les octets de la crate sont identiques
à `d39d8fa`. ROOT vérifie les mêmes essais, les contrôles Rust
et l’entrée du binaire sur cette composition.
La preuve de reçu via le daemon durable reste ouverte.
Vérification ciblée (`../../../evidence/g0006-m5/cli-op/docker-m5cli-watch-candidate-d39d8fa.log`)

Sur la composition `a80818e`, Docker rejoue les deux tests
de sortie et les trois tests de lignée et rejeu (5/0/0).
Rustfmt et Clippy strict passent. Le binaire affiche les aides
de la commande standard `daemon` et du nouveau parcours `op`.
Terminal 0. La ref d’origine `cli-op` contient des travaux
hérités de M2 dont la composition M5 ne reprend que le code CLI.
ROOT la conserve pour réconciliation et réutilise le checkout.

Sol reprend l’écriture dans `g0006-m5-cli-op` sur
`task/g0006-m5/cli-daemon-replay` depuis `a80818e`. Il prépare
le témoin AC-F015-003 avec le vrai binaire, création de projet
SQLite, réponse perdue après commit, reçu relu après redémarrage
et événement unique. Le filtre de daemon utilise le binôme
CLI/daemon construit du même SHA dans Docker.
Composition M5 vérifiée (`../../../evidence/g0006-m5/cli-op/docker-m5cli-watch-composition-a80818e.log`)

Sol remet `a80ae1543d97b1ed40742e0337b2aff812717466`,
directement issu de `a80818e`. Le témoin
`t_f015_003_cli_replays_create_project_after_lost_reply` couvre le reçu
complet, la révision du projet et un unique événement corrélé derrière
le watermark. Le checkout est rendu propre et `git diff --check` passe.
ROOT prend la qualification Docker sur le binôme CLI/daemon du même SHA.

Le filtre exact passe sur `a80ae15` dans Docker (1/0/0, code 0).
Après redémarrage, le rejeu restitue le reçu engagé et le journal
porte un unique événement de création. Rustfmt relève des écarts
et la revue demande l’attente bornée de l’enfant et du daemon.
Sol remet `43326d7` pour ces corrections. Les contrôles de ce
nouveau SHA restent à exécuter.

Sur `43326d7`, Docker construit le CLI du même SHA que
le daemon. Le filtre exact de rejeu F015 passe (1/0/0). Après
perte de la réponse et redémarrage, le reçu engagé est relu et
le journal contient un seul événement de création. Le témoin
borne maintenant le démarrage, l’arrêt et la vie de l’enfant.
ROOT reporte le seul hunk Rustfmt en `0d1c47b`. Rustfmt CLI et
daemon ainsi que Clippy strict du témoin passent sur ce SHA,
terminal 0. ROOT avance `task/g0006-m5/compose-dev@a80818e`
à `0d1c47b` par fast-forward. Le delta n’affecte que le
témoin. La branche intégrée est supprimée sans force et le
checkout prêté rendu propre sur `task/g0006-m5/cli-op@d39d8fa`.
La composition M5 reste locale.
Témoin réel (`../../../evidence/g0006-m5/cli-op/docker-m5cli-daemon-replay-43326d7.log`)
· Formatage et lint (`../../../evidence/g0006-m5/cli-op/docker-m5cli-daemon-replay-gates-0d1c47b.log`)

### Schéma courant et bases jetables avant la V1

Le 28 novembre 2026, Louis retire les migrations et la
rétrocompatibilité de la réalisation avant la V1 publiable.
Une révision SQLite ou MySQL crée le schéma complet à vide.
Pour une évolution, la base de développement désignée est
recréée et initialisée avec le nouveau schéma. Les vérifications
de migration, dont le port V021 en attente de M2, sortent du
chemin de livraison. Leurs résultats antérieurs restent datés.
Les témoins de reprise ou de rejeu utilisent une seule révision
créée à vide puis réouverte telle quelle.

ROOT propage la décision dans le contrat F002 et les exigences
liées. Les initialisations SQLite et MySQL sont réconciliées
avec leurs schémas courants. Pour chacun, le premier effet
attendu est la création sur une base vide, un démarrage normal
et un refus explicite d’une ancienne forme sans écriture.

Le chantier documentaire porte l’ADR-23, REQ-PERSIST-005 et
T-F002-005 dans le protocole et les plans de vérification. Le
suivi M2 remplace les critères V021/V022 par la création à vide
et les contrôles du schéma courant. Les travaux SQLite et MySQL
ont des branches distinctes. [Suivi F002](../g0004-m3/journal.md#création-directe-des-schémas-pré-v1)

Le 29 novembre, Louis confirme que l’abandon de la
rétrocompatibilité avant la V1 couvre aussi le code et les
interfaces. ROOT propage la règle au découpage des lots et au
mandat du port SQLite M2. Les tests d’ouverture vérifient la création,
la réouverture sur le format courant et le refus d’un autre catalogue.
Ils échouent sur l’ancien Store aux deux points attendus.
La composition `8b48fdb` réussit ensuite les 86 essais ciblés sur
F002, F003 et F012, avec Rustfmt et Clippy strict du Store.
La revue vérifie les consommateurs et le raccord de la décision
dans le dossier M2 avant intégration.
[Témoin M2](../g0003-m2/journal.md#premier-témoin-du-schéma-courant-f002)

### 28 novembre — Alertes d’intervention et reprise M2

Louis demande une alerte immédiate lorsqu’un serveur, le réseau, Docker,
le matériel ou une décision réservée exigent son intervention. ROOT annonce
le périmètre bloqué, l’action exacte attendue et le résultat qui permet la
reprise. La règle et le retour d’expérience sont intégrés au dossier de
conception. Le compte actif de la session poursuit le Goal existant.

`regen.py` recalcule 402 entrées manifestées et 500 checksums. `validate.py`
avec Python 3.12 et `jsonschema` hors ligne retourne 0 erreur et 0 avertissement,
27 schémas et 35 documents validés. [Alerte d’intervention](../../../dev/goal-protocol.md#alerte-lorsquune-intervention-de-louis-est-nécessaire)

Après la levée du verrou SMB, le port de génération Ollama est intégré à M2
sur `e9266ff`, avec l’arbre des 98 essais verts et les contrôles Rust acquis.
Le suivi Git hors périmètre reste identique. Les trois lots de sortie gardent
leurs critères ouverts. [Intégration M2](../g0003-m2/journal.md#28-novembre--port-du-transport-ollama-intégré)

### 29 novembre — Reprise des contrôles par jalon

Clippy strict du daemon M2 et quatre tests d’affectation passent dans le banc commun sur l’arbre intégré en `23621b4`. ROOT conserve et vérifie le hunk local de 113 lignes. La branche temporaire est retirée, le checkout est rendu et le renderer compatible est repris par F012 sur la même copie Docker. La campagne du workspace et les trois lots de sortie restent ouverts. [Preuve M2](../g0003-m2/journal.md#intégration-du-contrôle-clippy-m2)

La recette hors ligne SQLx est committée en `0048cce` pour le banc et le kit du rédacteur. Les propriétaires M3 et M4 reçoivent le répertoire Cargo inscriptible et la configuration du registre verrouillé. Même image `unleash-bench:1.94.1-bookworm-20261124`, même volume de compilation. Le réemploi du renderer entre `d6b4e50` et les candidats M4 est vérifié par comparaison de `apps/gui-renderer`. `regen.py` et `validate.py` dans Docker confirment le dossier local à zéro erreur et zéro avertissement, 402 fichiers, 500 checksums, 27 schémas et 3 861 liens. Digest `c06539d9759952a38dd590cfb4866945d2a665d09161a286806253510a9a2725`. [Recette du banc](../../../../tools/bench/README.md#registre-hors-ligne-pour-les-arbres-avec-sqlx)

Les autres propriétaires avancent avec les témoins réels du même banc. F012 reproduit la génération préparée sans résultat, puis le résultat nominal sur `0618ef6`. La reprise de placement et la disposition du refus doivent encore être qualifiées. F008 reproduit la séquence qui reste `running` après le verdict du worker et Astra poursuit sa clôture. F010 assemble un CAS réel de fixture et l’observation du refus. Le programme garde 1 jalon clos sur 8 et M2 garde 13 lots intégrés sur 16.

M4 intègre le refus durable `TARGET_MOVED` sur `85bc805` après six
tests ciblés, Rustfmt et Clippy pour la bibliothèque daemon. M3 reprend
la même copie source Docker pour le nominal F008 sur `16de306`,
vérifié avec le worker du même SHA. La revue M3 réserve l’intégration
au traitement de la portée des gardes et du nettoyage après refus.
[Qualification M4](../g0005-m4/journal.md#qualification-et-intégration-du-refus-target_moved) ·
[Réserves M3](../g0004-m3/journal.md#nominal-et-réserves-sur-le-candidat-de-clôture)

#### Retrait qualifié du banc arrêté m3k0

ROOT contrôle `unleash-bench-m3k0-20261125`, ID `01210d7ecdec`.
Le diff Docker répond et montre une seule source. La comparaison dans
l’image commune de ses 999 fichiers avec l’archive Git `4ae2e9c`
identifie `Cargo.lock` comme seul écart. Son blob
`700e43c410bb19002d7e8d32948094fdcd2c5361` est conservé à l’identique
sur `task/g0004-m3/harness-socle@598cd55`. Les deux sources exactes
permettent de recréer cet arbre. Aucun consommateur actif ne désigne ce
banc arrêté. Son seul volume privé contient les métadonnées du cache
Cargo et le lien du registre.

ROOT retire le conteneur sans force, puis le volume privé
`unleash-bench-unleash-bench-m3k0-20261125-cargo-home`. Couche en
écriture de 13 071 413 octets et volume privé mesuré à 156 Kio. Les
deux absences sont vérifiées ainsi que le montage du volume de
compilation commun par le banc toujours actif. Les archives temporaires
de comparaison sont retirées. L’inventaire d’images `unleash-bench`
confirme l’unique image `2d81ec8639f1`.

#### Retrait du banc M3 historique

ROOT retire `unleash-bench-m3-20261125`, ID `a5ad94d1b963`, arrêté,
après examen de ses écritures. `src-m3dev` porte le commit
`4aa75ed2e03894f5225b511ac102ca94a2fd9951`. La comparaison SHA-256
du contenu confirme 1 000 fichiers source identiques à `git archive`.
Les 207 ajouts sont générés par Tauri (quatre schémas et 203 fichiers
de permissions). Le renderer, le cache Node et les métadonnées pnpm
sont reconstructibles. Le répertoire applicatif du banc est vide.
Les résultats de validation utiles sont dans le journal et les packs M3.

ROOT retire sans force ce conteneur et son seul volume Cargo privé
`unleash-bench-unleash-bench-m3-20261125-cargo-home`, dont la taille
est de 132 Kio. La couche en écriture compte 176 479 138 octets. Les
deux absences sont vérifiées. `df -k /cargo-target` mesure 21 355 860
Kio disponibles avant et 21 612 832 après dans la VM. Les montages
`/cargo-home` et `/cargo-target` du banc partagé sont toujours actifs.
Les manifestes de comparaison temporaires sont retirés après lecture.

Les deux worktrees M3 déjà intégrés restent propres, y compris le
contrôle des fichiers non suivis et ignorés. Le contrôle des chemins
ouverts signale le montage Time Machine inaccessible et ne fournit
pas de résultat exploitable. ROOT demande l’arrêt de sa collecte
locale et garde le retrait SMB ouvert jusqu’à un contrôle fiable.

F012 passe 48 essais, Rustfmt et Clippy au SHA `204b3ff`. Le banc
conserve son registre par défaut pour ce `Cargo.lock` et le même
volume cible pour les révisions SQLx de M3 et M4. F008 passe ses
trois témoins ciblés sur `b90623b` et `1ea5780`, dont `DONE_NOT_MET`
après réouverture, avec les workers du SHA correspondant.
[F012](../g0003-m2/journal.md#29-novembre--contrôle-des-affectations-et-continuation-f012) ·
[F008](../g0004-m3/journal.md#nominal-et-réserves-sur-le-candidat-de-clôture)

#### Retrait ciblé du cache incrémental

ROOT retire sous le verrou du banc 12 répertoires incrémentaux dans
`/cargo-target/debug/incremental`. Chaque répertoire a été créé et
modifié il y a plus de 48 heures. Aucun compilateur ni autre conteneur
en marche n’utilise le volume. L’incrémental est désactivé pour le
profil courant. Les 12 absences sont vérifiées, 585 632 Kio alloués
retirés. La VM passe de 21 611 584 à 22 192 640 Kio disponibles au
moment de l’opération. Le contrôle F010 sur `e77da71` réutilise le
banc, le registre SQLx et le volume cible. Neuf tests, Rustfmt et
Clippy passent après le retrait. La qualification est intégrée sur
`e57b748` avec un arbre identique. [Preuve M4](../g0005-m4/journal.md#intégration-du-candidat-durable-f010)

#### Ouvertures SMB des deux worktrees intégrés

Le NAS répond à une session SSH non interactive avec la clé d’hôte
connue. Le compte de travail exécute `smbstatus --locks` et reçoit
`smbstatus only works as root!`, terminal 1. ROOT demande à Louis
la lecture privilégiée des deux chemins exacts. La sortie attendue
comporte l’en-tête de la liste et les entrées éventuelles sous
`g0003-m2-green-line` et `g0003-m2-green-line-f012`. ROOT revérifie
le registre et l’état Git, puis enlève les seuls checkouts dont les
consommateurs sont libérés. Les tâches produit restent actives.

#### Qualification du retrait du banc arrêté assign

ROOT examine `unleash-bench-assign-20261125`, ID `9771a0bab066`.
Ce banc est arrêté. Le volume privé `cargo-home` mesure 132 Kio
et contient seulement les métadonnées Cargo et le lien du registre.
Le volume cible est commun au banc actif.

Deux copies source sont lues et comparées à leurs archives Git
dans l’image commune. `src-assign` rend 999 fichiers attendus
sur `76204bda68b767382e4cb9e7eb50e0518ac16434`, aucun manquant
ou différent. Les ajouts sont la marque du SHA, le renderer
généré, les dépendances pnpm et les sorties Tauri. `src-gen-complete`
rend 993 fichiers identiques sur
`e82d5e86746cbe26f0c8e9e698c2f776f502623c` et sa seule marque de SHA.
Les changements hors source sont ceux des montages, de Docker
et du magasin pnpm. Les essais utiles sont déjà reportés au
journal M2. ROOT peut retirer ce conteneur et son volume privé
après une dernière vérification de leurs consommateurs.

ROOT confirme que le volume privé n’est monté que par ce
conteneur arrêté. Il retire le conteneur et son volume sans force.
Les deux absences sont vérifiées. La couche en écriture compte
188 109 035 octets. `df -k /cargo-target` relève 22 123 576 Kio
disponibles avant le retrait et 22 393 316 Kio après. Le conteneur
`3ddb8d3869d9` reste en marche avec les deux volumes communs.
Les manifestes temporaires de comparaison sont retirés après
examen. Douze bancs arrêtés restent à qualifier par petits lots.

#### Suite des travaux M2, M3 et M4

F008 intègre en M3 la clôture causale du worker natif sur
`2d372f9`. Quatre essais sous Docker `shared`, Rustfmt et Clippy
passent sur l’arbre intégré. Ils couvrent le conflit de révision,
la continuité d’un autre worker, le nominal et `DONE_NOT_MET`.
[Preuves M3](../g0004-m3/journal.md#intégration-de-la-clôture-native-f008)

F012 valide trois essais sur `16d5e1c` avec le même banc, en gardant
le lancement attesté à travers `Wait`. Le premier témoin du raccord
au service reproduit l’absence d’adaptateur sur `8f4dfe1`.
Le témoin F010 compile sur `9dbd4c0` puis s’arrête sur
`PrepareIntegration` absent. Les deux writers poursuivent.
[F012](../g0003-m2/journal.md#reprise-f012-sur-le-même-lancement-après-attente) ·
[F010](../g0005-m4/journal.md#raccord-de-préparation-f010-sur-ipc)

#### Qualification du retrait du banc arrêté m5tui

Le 29 novembre, ROOT examine `unleash-bench-m5tui-20261125`
(`bce9c214417c`), arrêté. L’image commune compare les 1 001
fichiers source de `src-m5tui` à l’archive de
`e5b9fd3e8194991fc5199538445249837b47657d`. Aucun fichier ne
manque ni diffère. Le commit reste atteignable depuis les
branches M3, M4 et la composition M5. Les ajouts se limitent à
la marque du SHA, au renderer généré et à ses dépendances
pnpm. Les autres écritures sont celles de Docker, des montages
et du magasin pnpm. Le conteneur arrêté est le seul détenteur
des 96 Kio privés de métadonnées Cargo. Les preuves utiles
du TUI sont déjà reportées dans ce journal.

ROOT retire le conteneur et son volume privé sans force et
vérifie leur absence. Couche en écriture de 173 682 132 octets.
`df -k /cargo-target` relève 22 394 916 Kio disponibles avant
le retrait et 22 647 596 après. Les deux retraits de ce cycle
représentent 522 420 Kio de libre supplémentaire observé aux
points de mesure. Les manifestes de comparaison sont retirés.
`sh tools/bench/bench.sh preflight shared` vérifie de nouveau
les commandes et les écritures dans l’image commune. Rust 1.94.1,
Git 2.39.5, Node 22.23.5, pnpm 10.34.9, GTK3 et WebKitGTK sont
disponibles. Onze anciens conteneurs arrêtés restent à qualifier.

#### Qualification du retrait du banc arrêté m3f

Le 29 novembre, ROOT compare les 958 fichiers source de
`unleash-bench-m3f-20261125` (`6ab5752eb664`) à l’archive de
`cb4b133c53a3f3fb962b98668f420f7082040cfd`, conservé sur
`task/g0004-m3/client-workflows`. Aucun fichier ne manque
ni diffère. La seule entrée supplémentaire de la source
est la marque du SHA. Hors de la source, Docker rapporte
les montages, son init et des métadonnées du magasin pnpm.
Le conteneur arrêté est le seul détenteur des 132 Kio
privés de métadonnées Cargo et d’un lien de registre.

ROOT retire le conteneur et le volume privé sans force.
Leur absence est vérifiée. `df -k /cargo-target` passe de
22 612 060 à 22 848 540 Kio disponibles, soit 236 480 Kio
de libre observé. Le prévol du banc commun réussit, y compris
les écritures dans les volumes communs. Dix anciens bancs
arrêtés restent à qualifier.

Les deux manifestes de comparaison sont retirés après contrôle.
La branche du candidat F010 est également supprimée après
intégration sur `goal/g0005-m4@94f1eae`. Le checkout prêté
est rendu à M3. [Qualification F010](../g0005-m4/journal.md#intégration-de-la-préparation-f010)

### 29 novembre — Réconciliation Git et bancs de reprise

ROOT a relevé 17 worktrees enregistrés et 67 branches locales, dont 61
branches de tâche. Le checkout principal contient le WIP M2.
`du -sk` relève 2 598 513 Kio sous la racine SMB, dont
295 552 Kio dans `.claude/worktrees`. Cette mesure couvre le
dépôt et ses dossiers locaux. Le relevé Docker donne 142,2 Go
pour le seul volume de compilation partagé et neuf conteneurs
rattachés, dont un en marche. Le seuil de 25 Go interdit
une nouvelle création de checkout. Le prochain relevé cible
les sorties de compilation reconstructibles après libération
du banc. Les anciens caches externes restent à inventorier.
Les travaux réutilisent les checkouts existants.

L’appui `/root/fermetures`
(`01a226a5-946c-7781-ba4d-c371abc22306`, Terra 6.1 ultra,
session du parent ROOT) confirme l’ascendance de
`task/g0004-m3/worker-entry-skill-delivery@e92ab9a` et de
`task/g0004-m3/mysql-writer-exclusivity@f563e87` dans
`goal/g0004-m3@2d372f91`. Leurs checkouts sont respectivement
`g0003-m2-green-line` et `g0003-m2-green-line-f012`. Le statut Git
ne signale aucun fichier suivi ou non suivi à préserver. Deux lectures
locales bornées des ouvertures expirent après huit secondes et
le contrôle des ouvertures SMB côté serveur reste à obtenir.
ROOT conserve les deux chemins jusqu’à ce contrôle, puis vérifiera
aussi le contenu ignoré et le registre Git avant clôture.

Les références sans checkout reprises dans `compose-dev@abee156`
gardent cette composition comme consommateur. La branche
`task/g0004-m3/workflow-derived-source-contract@5a883a8e` est
engagée dans le candidat IPC, encore ouvert sur M3. Aucune ref
de chantier n’est retirée lors de ce contrôle.

La copie `src-ddev` de `unleash-bench-d-20261125` (`84feedb140f0`)
contient les 973 entrées Git exactes de `0072f7d`. Aucun écart
sur les sources. Les entrées supplémentaires sous la source
sont générées. Le diff du conteneur révèle aussi des bases WAL,
artefacts et journaux F011 dans `/tmp`. ROOT conserve ce banc
arrêté, le temps de réconcilier ces pièces avec les essais
encore ouverts. Son volume privé de 132 Kio ne contient que
les métadonnées Cargo et le lien vers le registre.

ROOT qualifie aussi deux bancs arrêtés sans consommateur actif.
`unleash-bench-a-20261125` (`65fcab23ca0a`) restitue les 976
entrées de `b819af5200e998075e2aa9fd295ed3c4b4e5adcf`, conservé
sur `task/g0003-m2/f012-managed-generation`.
`unleash-bench-f012b-20261125` (`c3468e455326`) restitue les 975
entrées de `d0a7a319d813558acec1ae33db3f803e3adbd59f`, conservé
sur `task/g0003-m2/f012-transport` et sa composition. Aucune entrée
Git absente ni différente. Les ajouts contiennent les sorties
reconstructibles du renderer et de Tauri, des métadonnées du banc
et un cache Node. Les volumes privés contiennent 132 Kio et
92 Kio de métadonnées Cargo et un lien vers le registre.
Les résultats historiques sont résumés dans le [journal M2](../g0003-m2/journal.md).
Les nouveaux essais utilisent le banc commun.

ROOT retire les deux conteneurs et leurs volumes privés avec
`docker rm` et `docker volume rm`, sans force. Les quatre absences
sont vérifiées. La somme des couches en écriture relevées avant
retrait est de 348 720 913 octets. L’espace disponible observé dans
la VM passe de 22 241 560 à 22 748 664 Kio. Le volume de compilation
est toujours monté dans le banc commun. Huit anciens bancs restent
arrêtés. Les relevés Git restent à 17 worktrees et 67 branches.

Le relevé dans le banc commun attribue 48 987 844 Kio à
`debug/incremental` et 88 890 380 Kio à `debug/deps`. Seul
le banc commun tourne avec ce volume. Sous son verrou, ROOT retire
six répertoires incrémentaux générés avant le 26 novembre, sans
compilation en cours ni répertoire `*-working`. Chacun est vérifié
absent après le retrait. `df -k /cargo-target` passe de 22 445 428
à 22 604 116 Kio disponibles, soit 158 688 Kio gagnés. Le banc
recompile ensuite le témoin de verrouillage d’autorité sur
`5f05c59` avec `cargo +1.94.1 test --locked --offline --no-run
-p unleash-daemon --test t_f001_001_authority_lock`. Terminal 0.
Le témoin est compilé. Son exécution n’est pas requise pour cette
vérification du banc. Le journal brut est retiré après transcription.

`gh repo view` confirme `main` comme branche par défaut.
`gh api …/actions/permissions` confirme Actions actif et
`gh api …/actions/workflows` renvoie zéro workflow.
`gh run list --branch dev --commit
299c680efa99e3411404440b2122f542c856fa54` renvoie `[]`.
Le verdict hébergé de M1 et la qualification de ce SHA sur
Darwin restent ouverts.

#### Vérification du banc M5 CLI arrêté

`/root/fermetures` (`01a226a5-946c-7781-ba4d-c371abc22306`,
session du parent ROOT) a comparé la source exportée du conteneur
`unleash-bench-m5cli-20261125` (`84d0dd0f0d9e`) à l’archive
produite selon `tools/bench/bench.sh` pour
`914f8902085fb6ef837198b96c85c072460450c3`. Les 979 entrées
attendues correspondent. La révision est ancêtre du chantier CLI
`d39d8fa`. Les ajouts sont la marque du SHA et les sorties
reconstructibles du renderer. L’ancien brouillon `src/op.rs`
est absent de la copie Docker. Les résultats historiques restent
consultables dans les preuves M5.

Le volume Cargo privé contient 94 208 octets de métadonnées,
deux fichiers vides et un lien vers le registre. Seul le
conteneur arrêté le monte. Le target commun et le registre hôte
gardent leurs consommateurs. Aucun consommateur du banc arrêté
ni de son volume privé n’a été établi après comparaison des entrées.

ROOT revérifie l’arrêt et le montage exclusif, puis retire le banc
et son volume avec `docker rm` et `docker volume rm`, sans force.
Les deux absences et le maintien du volume commun sont vérifiés.
La couche en écriture occupait 173 624 882 octets. `df -k` dans
la VM passe de 22 510 228 à 22 777 512 Kio disponibles, soit
267 284 Kio de plus. Sept bancs arrêtés restent à qualifier.

#### Nettoyage ciblé du cache de compilation partagé

Sous le verrou du banc commun, le prévol repère un répertoire
`*-working` côté Store. ROOT exclut cette entrée et qualifie six
autres répertoires incrémentaux du 25 novembre, totalisant
1 158 096 Kio selon `du -sk`. Les six chemins supprimés sont
vérifiés absents. `df -k /cargo-target` passe de 22 777 544 à
23 927 768 Kio disponibles, soit 1 150 224 Kio de plus.
`cargo +1.94.1 test --locked --offline --no-run -p
unleash-model-router --lib` réussit ensuite sur le banc.
Ce contrôle compile l’exécutable sans lancer ses tests. Le cache
Store exclu reste à réconcilier.

#### Retrait du banc M5 GUI arrêté

`/root/fermetures` puis ROOT comparent la source du banc
`unleash-bench-m5gui-20261125` à l’archive du commit `9dc8bb3`,
conservé par `task/g0006-m5/gui-connection-port`. Les 1 027 fichiers
ou liens attendus correspondent. Hors marque du SHA, les 25 152
entrées supplémentaires appartiennent aux dépendances Node ou au
build du renderer. Le diff du conteneur hors source contient les
caches Node, les métadonnées pnpm, Docker init et les montages.
Le journal du renderer (55 tests) et la capture restent dans le pack
`.claude/evidence/g0006-m5/gui-connection-port/`.

À 10:56:05 UTC, ROOT vérifie l’identifiant complet `ff53a5cf6fc2…`,
l’arrêt et le seul montage du volume Cargo privé, dont le contenu
se limite au lien vers le registre partagé. ROOT retire le conteneur
et le volume Cargo privé avec `docker rm` et `docker volume rm`,
sans forçage. Les deux absences et le maintien du target commun
sont vérifiés. Sa couche en écriture comptait 207 461 983 octets.
`df -k /cargo-target` dans la VM passe de 23 146 380 à 23 444 364 Kio
disponibles, soit 297 984 Kio de plus. Six anciens bancs arrêtés
restent à qualifier.

#### Banc de contrôle des dépendances conservé

`/root/fermetures` compare aussi les 479 entrées de source de
`unleash-deny-20261125` à `4558667` et retrouve le résultat vert de
`cargo deny check`. Le banc est arrêté, avec une couche en écriture
de 8 671 087 octets. Le volume privé porte les avis RustSec au commit
`b9b8a3c2cb1f2a3c76ab17a551193568c9f8b7a4`. ROOT le conserve parce
que la recette de dépendances existante cible ce banc et que son
remplacement n’est pas qualifié. ROOT vérifiera le contrôle sur cet
environnement ou sur son remplaçant avant retrait.

#### Retrait du banc de composition M2 arrêté

La copie `/work/src-m2-f7c7a11-c2` de `4ac696c` servait à vérifier
l’ancienne chaîne de migrations. ROOT clôt cet usage après le port
du catalogue courant `d128dbc`, conformément à l’ADR-23. Les
quatre SHA du banc restent accessibles par la branche
`task/g0003-m2/compose-dev`. Les résultats de l’ancienne campagne
et leurs limites restent dans le suivi M2.

`/root/fermetures` compare les entrées de chacune des quatre
copies conservées à `4558667` (977), `b41b5df` (974), `9f8605a`
(974) et `4ac696c` (988). Aucun fichier source présent ne diverge.
`.editorconfig` est absent des copies. Les autres entrées sont les
sorties générées, les dépendances renderer ou la marque de source.
Le volume Cargo privé contient 126 976 octets de cache, deux
fichiers vides et un lien vers le registre. L’ancien résultat de
composition reste présent, avec 912 réussites, 7 échecs et
31 ignorés.

À 11:32:14 UTC, ROOT vérifie le conteneur `ae2904585bc9…`,
arrêté sans PID, et le seul montage de son volume privé. ROOT retire
les deux par `docker rm` et `docker volume rm`, vérifie leurs
absences et retrouve le target Cargo partagé. Sa couche en écriture
comptait 217 615 335 octets. La mesure `df -k /cargo-target` dans
la VM passe de 23 171 464 à 23 506 176 Kio disponibles, soit
334 712 Kio de plus. Cinq anciens bancs de compilation restent
arrêtés.

#### Réconciliation du banc F012a arrêté

`/root/fermetures` (`01a226a5-946c-7781-ba4d-c371abc22306`,
parent ROOT, même compte) compare en lecture seule les 999 entrées
Git de `4a3bb0ce7f582bf7971cf8bfe0c29cf0dc5c981b` et la source de
`unleash-bench-f012a-20261125`. Les entrées sont identiques et
les extras de cette source sont générés. Le commit reste dans
`task/g0003-m2/compose-dev` et dans le lot de classement F012. La
qualité du renderer et le résultat du témoin historique sont
consignés au [journal M2](../g0003-m2/journal.md#28-novembre--témoin-indépendant-de-la-preuve-deffets-f003)
et repris dans le banc commun.

ROOT rapproche la dernière base temporaire de son seul blob, sans
écriture dans le conteneur. Le contrôle SQLite en mémoire confirme
un seul profil de fixture, deux événements de configuration et zéro
sonde, action, réservation, appel, invocation ou preuve. Le digest du
seul blob de configuration correspond à son nom adressé par contenu.
Cette base ne porte aucun résultat d’exécution. L’identifiant du
conteneur, son arrêt, l’absence d’exécution et le seul consommateur
de son volume Cargo privé sont vérifiés. Le banc `d` conserve des
pièces F011 encore en réconciliation et reste à disposition de leur
responsable.

À 12:24:36 UTC, ROOT retire sans force le conteneur
`5064d9fcad9a…` et
`unleash-bench-unleash-bench-f012a-20261125-cargo-home`.
Les deux absences et la présence du volume de compilation partagé
sont vérifiées. La couche en écriture comptait 183 374 566 octets.
`df -k /work` dans la VM donne 22 078 568 puis 22 342 700 Kio
disponibles, soit 264 132 Kio de plus. Quatre anciens bancs de
compilation restent arrêtés.

#### Derniers consommateurs des branches sans checkout

ROOT reconduit `/root/fermetures` (`01a226a5-946c-7781-ba4d-c371abc22306`,
parent ROOT, même compte) pour confronter en lecture seule les
branches locales sans checkout aux jalons actifs et à leurs
consommateurs. Sur `dev@299c680e`, M1 `c9954db3`, M2 `149dec6`,
M3 `2d372f91` et M4 `94f1eae`, la seule ref de tâche sans
checkout dont le tip est ancêtre d’un jalon est
`workflow-derived-source-contract@5a883a8`.
Son tip est ancêtre de M4 et du candidat IPC M3 `ec923ffc` encore
dans son checkout. La consigne de conservation de cette ref reste
active jusqu’à la remise du candidat M3. Les deux autres branches
de tâche intégrées qui ressortent de ce contrôle restent dans leurs
checkouts sous verrou SMB. Aucun autre retrait n’est qualifié par
ce contrôle.

#### Retrait de deux copies dans le banc Docker partagé

ROOT reconduit `/root/fermetures` (`01a226a5-946c-7781-ba4d-c371abc22306`,
parent ROOT, même compte) pour deux copies du banc
`3ddb8d3869d9…`. La comparaison des archives Docker aux arbres Git
rend 946 entrées de source identiques sur `ab16ac6` et 1 065 sur
`3f551dc`. La première copie contient aussi des sorties renderer
et Tauri et leurs dépendances réinstallables. Les sources et
preuves utiles sont intégrées respectivement en `c2d1107` sur M2
et `d3b14e4` sur M4. Les consommations de la copie M2 relevées
au journal F012 sont terminées.

ROOT attend la fin du Cargo du test F012, vérifiée au terminal 101
du témoin volontairement rouge. Sous le verrou du banc, Docker
confirme l’absence d’exécution et ne montre que son init et
`sleep`. Les marques Git et l’absence de montages sous les
deux chemins sont revérifiées. ROOT retire les seules copies
`/work/src-m2-assignment-lints` et
`/work/src-m4-f002-sqlite-current-schema-1128`. Git conserve leurs
commits. Les deux chemins sont absents et le volume de compilation
ainsi que la source de travail F012 restent disponibles.

`du -sk` mesure respectivement 249 176 et 16 836 Kio. La mesure
de la VM, effectuée avant et après le retrait sous le même verrou,
passe de 21 999 912 à 22 049 932 Kio disponibles, soit 50 020 Kio
de plus. Ces mesures portent sur l’espace du banc Docker.

## 29 novembre — Reprise de gouvernance par ROOT (session ZCode)

- **Fait** : le 26 novembre à 02:25 UTC, tous les sous-agents de cette session sont tombés sur le plafond hebdomadaire du compte ; une autre session a conduit le programme du 26 au 29 novembre ; Louis en redonne la gouvernance à cette session le 29 (« reprendre la gouvernance, l'état des branches »). L'autre session est à l'arrêt depuis 13:16 UTC (dernier commit `f4c307e9`, dernière écriture 13:16 UTC).
- **État relevé** : `dev@299c680e`, `goal/g0003-m2@c2d1107`, `goal/g0004-m3@2d372f91`, `goal/g0005-m4@94f1eae`, 17 worktrees, 67 branches, 1 entrée de stash. Règles en vigueur relues : révision courante seule avant la V1 publiable (schéma créé directement, sans migrations ; décision des 28 et 29 novembre), alerte dédiée quand Louis est nécessaire. Les sections du 25 novembre de la feuille de reprise sont historiques.
- **Mise à l'abri** : instantanés `refs/wip/<nom>-20261129T13Z` du travail non commité de six checkouts ; instantané `refs/wip/Unleash-state-20261129T14Z` de tout l'état de gouvernance (fiches, journaux, vue : environ 20 000 lignes qui n'étaient versionnées nulle part depuis le 22 novembre) ; balayage des 1 672 commits non publiés : aucun motif de secret, aucun `.env`. Poussée atomique de 75 références sur `origin` (`evidence/g0000-v1/backup/20261129/push-20261129.log`) : 67 pointes identiques, `main` inchangé ; la branche `task/g0003-m2/secfix`, divergente, est conservée à part sous `wip/secfix-local-20261129c790e83`.
- **CI GitHub Actions** : cause établie par trois sondes sur une branche temporaire `ci-probe` — le dépôt, le compte, `ci.yml` et les runners Linux et macOS fonctionnent ; les poussées de `dev` de la session précédente ne créaient pas d'événement de workflow. Aucun commit sur `main` n'est nécessaire. (`evidence/g0000-v1/ci-20261129/`)
- **M1 clos** : `dev@34474e3a` (`dev@299c680e` plus le correctif des dépendances revu le 25 novembre), gates Linux vertes dans le banc, CI verte sur ses cinq jobs (exécution `46270479352`). [Journal M1](../g0002-m1/journal.md#29-novembre--ci-de-dev-verte-jalon-clos)
- **Vague lancée** (quatre rédacteurs, `evidence/g0000-v1/plans/20261129/lancement-commun.md`) : M2 « identité du profil de sonde, budgets et plafond » (reprise de `probe-profile-id`), M2 « réveil automatique du worker F003 », M3 « verdict de clôture F008 » (travail non commité), M4 « producteur de discovery F009 » (vingt chemins non commités à trier) ; un agent du cycle de vie retire les worktrees et branches intégrés.
- **À faire** : composition M2 puis intégration sur `dev` ; réconciliation M2 → M3 → M4 (M3 et M4 sont partis de l'ancienne M2 `a4b5ed0`) ; retirer la branche de sonde `ci-probe`.

- **Incident du disque de la machine virtuelle Docker** (14:45–15:08
  UTC) : cause établie, c'est ROOT. Les gates de M1 puis de la pointe M2
  ont tourné dans un banc nommé (`unleash-bench-root-20261129`) qui
  partage le volume de compilation sans le sélecteur `shared` ; sans
  `CARGO_INCREMENTAL=0` ni debuginfo de campagne, une campagne y compile
  une seconde famille d'artefacts de plus de 100 Go. Le disque de 218
  Go, partagé avec AIFM et Hector, a été saturé : tout contrôle refusé
  pendant vingt minutes (« No space left on device »), conteneurs des
  deux autres projets incapables de démarrer. Retrait sous le verrou des
  bancs, après listage lu : `debug/incremental` et `debug/doc` (54 Go),
  593 binaires de test de plus de six heures (71 Go), puis la famille
  hors `shared` par unités entières, sorties et empreintes (résultat
  consigné plus bas). Règle : plus aucun banc nommé pour cargo ; ROOT
  passe par le sélecteur `shared`.
  (`evidence/g0000-v1/lifecycle/20261129/`)
- **Banc commun bloqué par un démon orphelin** (15:23–15:44 UTC) : le
  contrôle de suites du rédacteur M3 a laissé le `unleashd` de la
  fixture `e2e_m0_surfaces` après l'échec de ce test sur son délai de 10
  s ; `require_idle` refusait tout contrôle aux quatre rédacteurs. ROOT
  a vérifié l'orphelin (parent docker-init, plus aucun binaire de test,
  verrou libre) et l'a arrêté par SIGTERM : terminé en moins de cinq
  secondes. Défaut préexistant noté sur `goal/g0004-m3` : le harnais ne
  récolte pas son démon quand le délai est atteint.
- **Gates de la pointe M2** `c2d11076` (banc nommé) : première passe
- 14:24 UTC, arrêtée par la saturation du disque (« No space left on
- device » pendant la campagne) ; seconde passe 15:09 UTC, terminée :
- formatage, Clippy, doc et porte des dépendances verts ; campagne en
- échec, code 101, trois tests :
- `t_f011_005_c5_fixture_uses_real_configured_scope_and_native_pty` et `
- t_f011_005_acquisition_result_does_not_release_expired_lease_assertion
- s` (`e2e_m2_terminal_recovery`),
- `stale_restore_is_rejected_before_backup_lookup_or_new_effect`
- (`repro_f018_007`). Journal :
- `.claude/evidence/g0000-v1/bench/20261124/logs/m2tip-test.log` (en-
- tête `commit=c2d11076`, un marqueur). Les trois passent sur la lignée
- intégrée dans le banc commun (`d33bff09` : 936 réussites, 0 échec, 28
- ignorés) ; le troisième est corrigé par `f7babfc9`. Première rédaction
- de cette entrée, le 29 novembre, corrigée sur la remarque de la revue
- Standards : elle attribuait à tort la seconde passe à deux « No space
- left on device ».

- **Qualification de `bench.sh`** : le pilote `qualify-bench.sh` a rendu
- `code 4` après ses trois chemins. Son dernier contrôle cherchait la
- chaîne `ne-doit-pas-tourner` dans le journal du refus ; `bench.sh` y
- écrit toujours la ligne de commande de l'invité (`run <étiquette> :
- /bin/sh -c echo ne-doit-pas-tourner`) avant la garde. Le journal fait
- 54 octets, sans marqueur ni sortie d'invité : la garde a refusé (code
- 3, « Espace insuffisant »). Le pilote reste à corriger pour chercher
- une ligne isolée. Un refus de garde laisse un journal sans marqueur
- terminal : ce n'est jamais le résultat d'un contrôle.

- **Ligne de jalon ouverte** : « F012 · Placement distant approuvé »

- **Lignée M2 publiée sur `dev`** (18:08 UTC) : `dev@2363320a` →
  `dev@433df539` par fast-forward, poussée sans force, SHA relu sur
  `origin`. Apporte les 539 commits du jalon M2 (13 lots sur 16), les
  cinq correctifs de ROOT, la montée vitest 4.1.12, l'état de
  gouvernance et trois corrections de revue (liens de la vue, outil de
  réconciliation suivi, fiche M2 annotée). Le jalon M2 n'est pas clos.
- **Gates sur le SHA publié** (`433df539`, banc commun, sélecteur
  `shared`, un invité) : renderer ×5 = 0 ; formatage = 0 ; Clippy du
  workspace = 0 ; campagne 936 réussites, 0 échec, 28 ignorés sur 158
  sorties de suite ; rustdoc = 0 ; `cargo deny check` = 0. En-tête
  `commit=433df539…`, un marqueur terminal par journal.
  `.claude/evidence/g0000-v1/integration-20261129/gates-m2dev3/`.
- **CI hébergée** : exécution `46293566011` sur `dev@433df539`, succès ;
  cinq jobs en succès — Dépendances (cargo-deny) `141442381743`, Dossier
  de conception `141442382024`, Rust (ubuntu-latest) `141442382029`,
  Rust (macos-latest) `141442382049`, GUI Renderer `141442382091`.
  Première exécution macOS de la lignée M2. `.claude/evidence/g0000-
  v1/integration-20261129/publish/ci-46293566011.txt`.
- **Revues indépendantes de la publication**
  (`integration-20261129/reviews/`) : Spécification « intégrer sous
  conditions » (cinq conditions traitées : gates de la tête, liens de la
  vue rebasés, fiche M2 annotée, chapeau de l'extrait corrigé, outil
  suivi) ; Standards « intégrer sous conditions » (gates sur le SHA
  exact : fait ; dossier aligné : fait en `d7b79498` ; journal corrigé :
  fait ; décision consignée sur les deux formes de message : tranche de
  retrait ouverte) ; avocat du diable « publier sous conditions » (gates
  : fait). Deux points signalés à Louis, non bloquants : l'annexe A du
  design (`ovpt-aifm-historical-guide.md`, commité par Louis le 19
  novembre, déjà public par les branches poussées en sauvegarde) entre
  dans l'arbre d'intégration ; publier un jalon non clos n'est pas prévu
  littéralement par `AGENTS.md` §7 — décision de ROOT sous la consigne «
  plus agressif vers une V1 ».
- **Dossier aligné sur le régime du schéma courant** (`d7b79498`, fusion
  de `task/g0000-v1/dossier-schema@f5489e74`) : ADR-23 porté en entier
  depuis M3 (`cherry-pick -x` de `776e0e00` et `d821da44`) avec le
  paragraphe du protocole de goal ; `REQ-PERSIST-005`, `T-F002-005`,
  `AC-F002-005` et le technical-design de F002 réécrits sur ce que font
  `schema.rs` et `t_f002_005_schema_open.rs` ; `EV-F002-005.json` ne
  cite plus le test supprimé. Vérifié : `ADR-23-current-database-
  schema.md` suivi ; la ligne `REQ-PERSIST-005` ne parle plus de
  migrations ; `validate.py` 0 erreur. Seuls `.claude/`,
  `qualification/` et `CHECKSUMS.sha256` changent depuis `433df539` : le
  code est identique. Reste ouvert (remise du gardien) : aucun témoin ne
  construit de catalogue « partiel » qu'`AC-F002-005` exige de refuser ;
  `INDEX.md` édité à la main alors que `index.py` existe ; 23 repères
  `Vnnn` historiques dans `sqlite-design.md`.
- **Sauvegarde GitHub** (18:09 UTC) : treize références poussées sans
  force et atomiquement (jalons M2, M3, M4 ; branches de travail et
  d'archivage) ; `main` distant inchangé (`a8a4379a`).
  `.claude/evidence/g0000-v1/backup/20261129/push-20261129b.log`.

- **Décision de Louis (29 novembre 2026, 19 h UTC) — héritage,
  rétrocompatibilité, migrations** : « le legacy, la rétrocompatibilité,
  les migrations complexes de base de données sont interdites tant que
  la V1 n'est pas disponible ; cela deviendra un sujet lorsque la V1
  sera disponible. Les données de la base sont perdables : au lieu de
  faire des migrations de migration, autant prévoir un script qui seed
  les données de dev et maintenir ce script à jour. » Inscrite dans
  `AGENTS.md` §7, le protocole de goal (cadrage) et l'ADR-23 (précision
  du 29 novembre 2026). Conséquences : la tranche « retrait des chemins
  de compatibilité » (champs `legacy` de l'hôte de processus, lecture «
  reference-only » des profils) est en cours ; une tranche « outil
  d'amorçage des données de développement » est ouverte : un jeu de
  données reproductible reposé par les opérations du daemon, maintenu
  avec les contrats, en lieu et place de toute migration.

- **Deux tranches M2 intégrées au jalon** (`goal/g0003-m2@ee35080c`) :
  `task/g0003-m2/probe-budgets@175af549` (25 commits ; identité du
  profil de sonde, budgets et plafond ; deux revues « intégrer sous
  conditions », conditions de branche levées et vérifiées par les deux
  relecteurs ; garde « profil du probe changé » conservée) et
  `task/g0003-m2/rendezvous-linux-port@5c22abe7` (REQ-CORE-001 :
  candidat unique `/run/user/<uid>/unleash`, `failed_start` avec
  remédiation avant toute création ; deux revues « intégrer sous
  conditions » sans différer l'intégration). Gates complètes de la
  composition sur le SHA exact, dans le banc commun : renderer ×5,
  formatage, Clippy, campagne 954 réussites, 0 échec, 28 ignorés sur 160
  sorties, rustdoc, cargo-deny, tous à 0
  (`.claude/evidence/g0003-m2/compose-20261129/gates-m2comp/`).
- **Conditions encore ouvertes avant de publier ces deux tranches sur
  `dev`** : rendezvous — précision de dossier de la source (`68e99fbf`)
  et cas `T-F001-001` décrits ; témoins indépendants de l'état réel de
  `/run/user` et `/tmp` ; points ouverts au journal (fait ci-dessous
  dans le journal M2) ; démarrage réel par défaut sur macOS ;
  intermittence de `t_f011_005_real_daemon_commits_native_receipt_before
  _causal_sequence_one` (un échec sur quatre au même SHA : préexistence
  à établir). Le rédacteur a repris ces retours.
- **Marqueur de conflit suivi dans l'index du dossier** (`896d64a0`) :
  un `<<<<<<< HEAD` subsistait à la ligne 69 de `.claude/INDEX.md`
  depuis la résolution du cherry-pick de l'ADR-23 (`fdbe343d`),
  invisible pour `validate.py` ; trouvé par la revue indépendante du
  dossier avant publication. La liste est régénérée par `index.py` ; la
  publication sur `dev` et la fusion dans la lignée intégrée refusent
  désormais un arbre qui contient un marqueur suivi (`no-conflict-
  markers.sh`). RETEX-014.
- **Deuxième plafond d'utilisation des sous-agents** (19:10 UTC) : huit
  sous-agents arrêtés (réveil F003, port SEC-007-P/TERM-003-P, retours
  rendezvous, réconciliation M3, retrait des chemins `legacy`, `unleash
  dev seed`, revue M2-G, revue du dossier) ; tous repris dans leur
  conversation à 19:20 UTC, travaux et worktrees conservés.

- **Deuxième publication sur `dev`** (21:04 UTC) : `dev@433df539` →
  `dev@425142c1` par fast-forward, poussée sans force, SHA relu sur
  `origin` ; la garde « marqueur de conflit suivi » a passé. Apporte :
  le dossier aligné sur le régime du schéma courant (ADR-23 et sa
  précision du 29 novembre, `REQ-PERSIST-005`, `T-F002-005`,
  `AC-F002-005`, protocole de goal), la décision de Louis dans
  `AGENTS.md` §7, le RETEX-014 et un `validate.py` qui voit les
  marqueurs de conflit.
- **Gates sur le SHA publié** (`425142c1`, banc commun, un invité) :
  renderer ×5 = 0 ; formatage = 0 ; Clippy du workspace = 0 ; campagne
  936 réussites, 0 échec, 28 ignorés sur 158 sorties ; rustdoc = 0 ;
  `cargo deny check` = 0.
  `.claude/evidence/g0000-v1/integration-20261129/gates-m2dev8/`.
- **CI hébergée** : exécution `46310157003` sur `dev@425142c1` ; jobs en
  succès : 5 sur 5 — . `.claude/evidence/g0000-v1/integration-
  20261129/publish/ci-46310157003.txt`.
- **Revue indépendante du dossier** (`dossier-
  schema-20261129/reviews/review-spec-devil.md`) : « intégrer sous
  conditions ». Conditions traitées avant publication (`8806915c`,
  `425142c1`) : écart « sans témoin » d'`AC-F002-005` rendu ; clause «
  versions de payload explicites » rétablie ; outil d'amorçage à
  l'obligatif, rattaché à la tranche `unleash dev seed` ; portée unique
  (aucune migration de base avant la V1) et limite des contrats
  versionnés dans les trois textes ; « doivent couvrir » ; décision
  consignée sur le guide de migration retiré ; marqueur de conflit de
  l'index retiré et validateur corrigé. Recommandations ouvertes : R1
  (porter la précision de l'ADR-23 sur M3 à la fusion), R3 (renommer
  `t_f002_005_settings_metadata_does_not_grant_model_authority`), R5
  (compléter `EV-F002-005`), R7 (définir « base vide »).
- **Tâches ouvertes par la revue** : témoins `AC-F002-005` (catalogue
  partiel, base versionnée autrement, refus observé depuis le daemon, le
  CLI et le client) ; outil d'amorçage `unleash dev seed` (tranche en
  cours).

- **Troisième publication sur `dev`** (00:29 UTC, 30 novembre) :
  `dev@425142c1` → `dev@f1bff3f5` par fast-forward, poussée sans force,
  SHA relu sur `origin`. Apporte la fusion de `goal/g0003-m2@f9910a44` :
  identité du profil de sonde, budgets et plafond ; répertoire de
  rendez-vous Linux à candidat unique (`REQ-CORE-001`) avec dossier
  décrit et témoins indépendants de l'hôte ; tests à binaires de fixture
  dans les gates et la CI (`RETEX-005`), test du worker vivant renommé,
  règle de test.
- **Gates sur le SHA publié** (`f1bff3f5`, banc commun, un invité) :
  renderer ×5 = 0 ; formatage = 0 ; Clippy du workspace = 0 ; campagne
  954 réussites, 0 échec, 28 ignorés sur 161 sorties ; rustdoc = 0 ;
  étape « fixture » : 17 tests exécutés, 17 réussites ; `cargo deny
  check` = 0. `actionlint` 1.7.12 : code 0.
  `.claude/evidence/g0000-v1/integration-20261129/gates-m2dev9/`.
- **CI hébergée** : exécution `46329224785` sur `dev@f1bff3f5` ;
  statut=completed conclusion=success créé=2026-11-30T00:29:45Z
  terminé=2026-11-30T00:43:49Z ; jobs en succès : 5 sur 5 — . Première
  exécution de l'étape « tests à binaires de fixture » sur macOS et
  Linux. `.claude/evidence/g0000-v1/integration-20261129/publish/ci-
  46329224785.txt`.
- **Sauvegarde GitHub** (00:30 UTC) : huit références avancées ou
  nouvelles poussées sans force et atomiquement (jalon M2, lignée
  intégrée, branches de travail) ; `main` distant inchangé.
  `.claude/evidence/g0000-v1/backup/20261129/push-20261130.log`.
- (REQ-MODEL-015, REQ-MODEL-006). Le dossier exige un placement
- `approved_remote` ; `PlacementMethod` ne connaît que
- `ManagedProcessNoEgress` : une sonde distante tarifiée se prépare mais
- n'est jamais placée. Lacune de développement, pas question de contrat
- (revues de la tranche « identité du profil de sonde, budgets et
- plafond »).

- **Décision de ROOT sur les deux formes de message** (revue Standards,
- constat 5) : les champs optionnels de l'hôte de processus dont
- l'absence signifie l'ancien comportement (`crates/unleash-process-
- host/src/manifest.rs`, `a465410d`) et la lecture « reference-only »
- des profils sans identité configurée (`crates/unleash-
- store/src/provider_profiles.rs`) sont des chemins de compatibilité que
- le régime de la V1 publiable n'admet pas : tranche de suppression
- ouverte, test d'abord ; jusqu'à sa remise, ces occurrences ne sont pas
- justifiées au dossier.
- **Intégration `dev` ← M2** : fusion de `goal/g0003-m2@c2d11076`
  résolue sur `task/g0000-v1/integrate-m2@d6d897a0`. Douze conflits :
  état de gouvernance, rapport M1 et `anchor.rs` côté `dev` (les deux
  lignées portent le même témoin de sortie avant récolte, `dev` garde
  son attribut Linux) ; `Cargo.lock` côté M2 ; journal M2 côté `dev`
  plus cinq lignes de la branche ; manifeste, sommes et vue régénérés,
  `validate.py` 0 erreur. Gates complètes lancées dans le banc commun
  (étiquette `m2dev`, un seul invité Rust sous une prise de verrou) ;
  revues indépendantes puis publication sur `dev` après leur résultat.
- **Cycle de vie** : quatre worktrees retirés et trois branches fermées
  sans force (`evidence/g0000-v1/lifecycle/20261129/closure.md`) ; 17
  worktrees et 70 branches à 15:45 UTC. Cinq questions de contenu
  restent ouvertes avant d'archiver les branches latérales : montée
  `vitest ^4.1.12` absente des cibles, intégration non établie de
  `secfix-review`, résidu `SocketAccess` de `native-worker-wire`, deux
  tests Python du contrat IPC et trois exemples de disposition F011
  présents seulement sur des branches latérales.
- **Matrice de réconciliation** (fusions à blanc par `git merge-tree`) :
  `dev` + M2 : 12 fichiers en conflit ; M2 + M3 : 31 ; M2 + M4 : 24 ; M3
  + M4 : 12 ; `dev` + M3 : 15 ; `dev` + M4 : 13. Ordre retenu : M2 sur
  `dev`, puis M3, puis M4.
- **Tranche M4** : périmètre arrêté au résidu de contrat (raison
  `DISCOVERY_CURSOR_EXPIRED`, ligne des événements, section sqlite-
  design réécrite sur le schéma courant), plus la lecture
  `GetDiscoveryReceipt` en `ResyncRequired/CURSOR_EXPIRED`. La
  validation générale de décision FINAL-02 reste une question ouverte
  pour Louis ; ADR-23 est absent de `goal/g0005-m4` et remonte à la
  réconciliation.

- **Correctifs de ROOT sur la lignée M2** (`goal/g0003-m2@26943e7f`,
  cinq commits) : `execute_restore_backup` refuse la lignée périmée
  avant toute recherche de sauvegarde (`f7babfc9`, REQ-REC-005/007 ;
  témoin `repro_f018_007`, seul échec de la campagne sur `d6d897a0`,
  vert sur `d484d4e8`) ; `unleash_testkit::OwnedChild` garde le démon
  des tests e2e (`046b434f`, témoin
  `e2e_m0_panicking_test_never_leaves_its_daemon_behind`, rouge sur
  `d484d4e8` puis vert ; le premier rouge, pour une mauvaise raison, est
  conservé en `wrong-red-a6fcf68.*`) ; `bench.sh` applique le profil de
  campagne à tout banc qui monte le volume commun et refuse un contrôle
  sous 20 Go libres (`533e5997`) ; retex 012 et 013, règles de test
  (`26943e7f`). Banc commun sur `26943e7f` (`evidence/g0000-v1/root-
  fixes-20261129/green.log`) : formatage, garde, deux fichiers e2e,
  suite du Store (340 réussites) et Clippy du workspace à 0. Fusions
  dans la lignée intégrée : `d4aaceae`.
- **Banc** : `bench.sh` qualifié par exécution réelle, empreinte
  `ae5ec431754a1c8d` (`bench-qualify.sh` sur le conteneur commun désigné
  par son nom ; profil de campagne visible chez l'invité ; refus code 3
  sous un seuil artificiellement haut, commande invitée non exécutée),
  puis déployé dans la copie stable du kit par remplacement atomique
  (`evidence/g0000-v1/root-fixes-20261129/qualify/`). Quatre `unleashd`
  orphelins réconciliés le 29 novembre (15:44, 16:16, 16:21, 16:26 UTC)
  ; `bench-reconcile-orphan.sh` (alors dans `.claude/evidence/g0000-v1/bench/20261129/`, depuis promu en `tools/bench/reconcile-orphan.sh`) réconcilie sous conditions vérifiées
  dans le conteneur. Redémarrage de la machine virtuelle Docker par
  Louis : conteneurs, volumes et sources du banc commun intacts, 137 Go
  libres, prévol réussi à 17:05 UTC.
- **Montée vitest 4.1.12** (`goal/g0003-m2@bfea33da`, fusion `d5033c19`)
  : port daté de `c49f1a45`, resté sur la seule branche `npm-
  advisories`. Le verrou portait vitest 3.2.7 et tinypool 1.1.1,
  couverts par des avis publiés. Renderer ×5 à 0 dans le banc commun
  (`evidence/g0003-m2/vitest-advisories-20261129/`).
- **M4 · résidu F009 intégré** : `goal/g0005-m4` : `94f1eae2` →
  `54513bde` (quatre commits : refus `DISCOVERY_CURSOR_EXPIRED` avant
  engagement, `ResyncRequired/CURSOR_EXPIRED` à la lecture du reçu,
  dossier, `validator_for_dossier`). Rouges puis verts au socket,
  marqueurs uniques (`evidence/g0005-m4/ipc-raccords-wip/`). Rouges
  préexistants de M4 rendus tels quels : Clippy du workspace (28
  erreurs), rustdoc (`unleash-tui/src/spaces/mod.rs:5`),
  `e2e_m0_surfaces` (délai).
- **M3 · verdict de clôture F008** : remise `task/g0004-m3/completion-
  verdict-revision@42b39952` (sept commits). Revue Spécification et
  avocat du diable : « intégrer sous conditions » (tracer au journal les
  commandes de la définition de terminé non vertes sur la composition et
  leur responsable ; rattacher la tranche à l'exigence ; tracer
  l'emprunt du worktree `g0006-m5-tui-overview`). Revue Standards
  interrompue par le plafond d'utilisation, reprise. Integration sur
  `goal/g0004-m3` après cette revue.
- **Inventaire du résiduel M2**
  (`evidence/g0000-v1/plans/20261129/m2-residual-inventory.md`) : trois
  exigences dites corrigées ne le sont pas sur la lignée courante — REQ-
  SEC-007 (`backup_service.rs:263`, `terminal_input.rs:244`,
  `terminal_service.rs:430` : courtier sans politique engagée), REQ-
  TERM-003 (`terminal_service.rs:593-596` : secret de contrôle dérivé du
  générateur d'identifiants), REQ-CORE-001 (`paths.rs:395-401` : repli
  `/tmp` sous Linux). `qualification/m2/exit.md` n'existe pas ; aucun
  EV-F003/F011/F012 ; 24 tests ignorés par construction (binaires de
  fixture non fournis) ; huit interventions de Louis listées. Tranches
  de report SEC-007-P, TERM-003-P, CORE-001-P et F011-B à lancer depuis
  la pointe du jalon.
- **Résidus des branches latérales**
  (`evidence/g0000-v1/lifecycle/20261129/side-branch-residues.md`) :
  décisions — porter `c49f1a45` (fait) ; porter par sélection depuis
  `secfix-review` et `secfix` (tranches SEC-007-P et TERM-003-P) ; ne
  pas porter `native-worker-wire`, les deux branches de disposition F011
  (tranche non réalisée) ni les deux tests Python du contrat IPC M3 (ils
  viennent avec la réconciliation M3) ; archivage sous
  `refs/archive/20261129/`.
- **Plafond d'utilisation des sous-agents** (16:47 UTC) : tous les sous-
  agents actifs arrêtés par la limite de cinq heures (rédacteurs M2 en
  cours, trois relecteurs de la fusion, un relecteur Standards de la
  tranche M3). Louis a réinitialisé la fenêtre ; reprise dans les
  conversations existantes, travaux et worktrees conservés.

- **Port REQ-SEC-007 / REQ-TERM-003 intégré au jalon** (30 novembre,
  01:25 UTC) : `goal/g0003-m2` avancé de `f9910a44` à `3dae4291` par
  fast-forward (46 commits du port `task/g0003-m2/secfix-port`, deux
  revues « intégrer sous conditions », conditions traitées), puis
  fusionné dans la lignée intégrée (`eaeb05fb`) : courtiers de
  sauvegarde, de lancement et de saisie de terminal liés à la politique
  engagée (REQ-SEC-007) ; secret de contrôle de l'hôte tiré de l'aléa du
  système (`getrandom`, déclaré dans le workspace) et
  `RandomSourceUnavailable` sans repli ; refus certain déclaré seulement
  avant la consommation du permis, projeté comme un échec observé sans
  sa cause (REQ-TERM-003) ; exception de preuve OS consignée aux
  dossiers F011 et F017.
- **Gates de ROOT sur le SHA exact** (`3dae4291`, banc commun) :
  renderer ×5 = 0 ; formatage, Clippy, rustdoc = 0 ; campagne 973
  réussites, 0 échec, 28 ignorés sur 161 sorties ; étape « fixture » 17
  exécutés, 0 échec ; `cargo deny check` = 0 (`evidence/g0003-m2/secfix-
  port-20261129/gates-root/`). La fusion ne touche aucun fichier de code
  du port ; son écart avec le SHA contrôlé porte sur des fichiers déjà
  publiés (outillage `tools/design-package/`, `AGENTS.md`,
  `CONTRIBUTING.md`).
- **Limite de preuve (consignée)** : les retraits des gardes « politique
  stricte » et « changement de politique » ne rougissent aucun témoin —
  l'arrêt du démon ferme l'admission avant que le terminal ne produise
  son refus. Ces deux gardes sont couvertes par leurs témoins nommés
  (T-F017-013), pas par mutation.
- **Incident d'intégration, sans perte** : le script de fusion a reçu un
  chemin relatif pour le message de commit (commit refusé, fusion
  laissée en cours, reprise par commit manuel) ; puis le manifeste et
  `CHECKSUMS.sha256` commités étaient périmés : sur le partage SMB, le
  manifeste régénéré garde la même taille et `git add` l'a cru inchangé.
  Corrigé par `fb14d9da`. Le script résout désormais le chemin absolu,
  rafraîchit l'index par contenu, régénère les projections de
  traçabilité et refuse un worktree non propre ou un manifeste différent
  après le commit.

## 29 novembre 2026 — Réconciliation du 29 novembre : M3 fusionné sur la lignée intégrée

La lignée M3 (`goal/g0004-m3@42b39952`) est fusionnée dans le tronc `task/g0000-v1/integrate-m2@70d38d62` sur la branche `task/g0000-v1/reconcile-m3`, par l'intégrateur-expert `r3` (fusion `d7bf88ee`, corrections jusqu'à `96cb5ba6`). Le schéma courant, seul (ADR-23), est l'union des objets des deux lignées dans `schema.sql` (catalogue de M3, version 30) ; aucune migration, aucun chemin de compatibilité. M1 (`g0002-m1`) est porté par les deux lignées depuis leur base commune `a4b5ed0c` et n'est pas touché. Les statuts des jalons ne changent pas avec la réconciliation ; l'intégration de la branche sur `dev` reste la décision de ROOT. Détail par fichier, gates de la tête, tests réécrits et questions `Q-R3-n` : `.claude/evidence/g0000-v1/reconcile-m3/REMISE.md`.

### 30 novembre 2026 (suite `integrate-m2`) — Publication n° 4, CI n° 5 et Publication n° 6 sur `dev`

- **Quatrième publication sur `dev`** (01:37 UTC, 30 novembre) :
  `dev@f1bff3f5` → `dev@a9521428` par fast-forward, poussée sans force,
  SHA relu sur `origin`. Apporte `goal/g0003-m2@3dae4291` (port REQ-
  SEC-007 / REQ-TERM-003, fusion `eaeb05fb`), le manifeste et les sommes
  de contrôle régénérés (`fb14d9da`) et le journal.
- **Gates sur le SHA de code publié** (`3dae4291`, banc commun, un
  invité) : renderer ×5 = 0 ; formatage = 0 ; Clippy du workspace = 0 ;
  campagne 973 réussites, 0 échec, 28 ignorés sur 161 sorties ; rustdoc
  = 0 ; étape « fixture » : 17 tests exécutés, 0 échec ; `cargo deny
  check` = 0. L'écart entre ce SHA et le SHA publié ne porte que sur des
  fichiers déjà publiés au n° 3 (outillage `tools/design-package/`,
  `AGENTS.md`, `CONTRIBUTING.md`, un attribut `cfg` Linux, une
  description de crate, un commentaire).
  `.claude/evidence/g0003-m2/secfix-port-20261129/gates-root/`.
- **CI hébergée — rouge en deux tentatives** : exécution `46336024513`
  sur `dev@a9521428` ; statut=completed conclusion=failure
  créé=2026-11-30T01:37:53Z terminé=2026-11-30T01:58:07Z ; jobs en
  succès : 4 sur 5 — . Étapes en échec : étape en échec : Run cargo test
  --workspace --all-features (failure). Tentative 1 (01:44 UTC) et
  tentative 2 (01:56 UTC, `gh run rerun --failed`, autre machine, même
  image `macos-26-arm64`) : même échec — `inventory_transport_tests::t_f
  012_015_owned_inventory_gets_only_from_verified_peer`,
  `crates/unleash-model-router/src/inventory_transport_tests.rs:1332:5`,
  `assertion failed: execution.observation.is_some()`, `104 passed; 1
  failed`. `.claude/evidence/g0000-v1/integration-20261129/publish/ci-
  46336024513.txt` ; journaux macOS des deux tentatives :
  `ci-46336024513-macos-attempt{1,2}.log`. `dev` porte donc un SHA dont
  la CI n'est pas verte : la publication n° 5 a pour premier objet de la
  rétablir.
- **Lecture de l'échec** (constats, cause non établie) : le test est
  sous `cfg(target_os = "macos")` — il ne tourne jamais dans le banc
  Docker (Linux), seulement sur le runner macOS de la CI. Il est `ok`
  aux exécutions n° 1, 2 et 3 sur la même image. Le binaire de test ne
  dépend, côté workspace, que d'`unleash-action-broker`, `unleash-
  domain`, `unleash-platform` et `unleash-protocol` : aucune de ces
  crates n'a changé entre `f1bff3f5` et `a9521428`. La cause est donc
  environnementale ou temporelle, pas une régression du port. Tranche de
  diagnostic ouverte : `task/g0003-m2/f012-015-macos-intermittence`
  (diagnostic écrit, messages d'échec explicites, correctif par
  construction ; un défaut produit de `unleash-platform` dans la
  vérification du pair propriétaire est une piste). Preuve finale
  attendue : une série d'exécutions vertes du job macOS.
- **Sauvegarde GitHub** : sept références nouvelles ou avancées poussées
  sans force et atomiquement à 01:58 UTC (jalon M2, réveil F003,
  placement distant, F012-C, intermittence macOS, réconciliation M3, no-
  legacy, preuves M2) ; deux branches restructurées par leur auteur,
  donc non fast-forwardables, sauvegardées sous `wip/dev-seed-
  local-20261130` et `wip/no-legacy-store-local-20261130` ; sept
  branches de sauvegarde intégralement contenues dans `origin/dev`
  supprimées de `origin` (poussée atomique, journal
  `lifecycle/20261130/delete-remote-integrated.log`) ; `main` distant
  inchangé.
  `.claude/evidence/g0000-v1/backup/20261129/push-20261130b.log`.
- **Délégations depuis 01:10 UTC** (rôle, niveau visé par le routage ;
  l'outil de sous-agents n'expose pas le choix du modèle, voir plus
  haut) : reprise de l'auteur du réveil F003 (`strong`) : douze
  conditions de revue ; `unleash dev seed` : deux revues indépendantes,
  Standards et Spécification avec avocat du diable (`strong`) — «
  intégrer sous conditions » toutes deux, huit conditions renvoyées à
  l'auteur dont `--reset` sous un daemon en cours et daemon orphelin sur
  `SIGTERM` ; retrait de l'héritage : remise des deux lots, deux revues
  indépendantes lancées (`strong`) ; intermittence macOS `t_f012_015` :
  tranche de diagnostic (`strong`) ; inventaire des sept branches
  latérales à checkout face à `dev` (`fast`) ; preuves `EV-F003`,
  `EV-F011`, `EV-F012` et ébauche du rapport de sortie M2 (`strong`) ;
  chemin produit des deux dialectes cloud F012-C (`strong`). Rédacteurs
  déjà en vol : réconciliation M3, placement distant approuvé.
- **Décisions de ROOT** (01:10 – 02:25 UTC) : réveil F003 : les
  conditions que les revues réservaient à la sortie du jalon sont
  demandées dans la tranche (l'auteur disparaît après intégration) ;
  `dev seed` : un jeu sans workflow ni run est accepté tant qu'aucune
  opération publique ne publie de version de workflow (ligne ouverte :
  premier lot qui touchera aux runs, après la réconciliation M3), jamais
  d'écriture directe au Store ; ordre des prochaines tranches M2 :
  F012-C (ouverte), F011-B, F012-S, F003-C, F003-O, F011-D, F003-B ; au
  plus six rédacteurs simultanés sur le banc commun.

### 30 novembre 2026 (20:35 UTC) — Reprise Antigravity, banc Docker reconstruit et publication n° 5 (CI macOS F012-015)

- **Reprise et banc Docker.** ROOT (session Antigravity `27ede085-916c-4400-b5f6-28fd378f4bba`) reprend le programme `g0000-v1` après la réinitialisation de Docker Desktop (VM 16 CPU / 64 Gio RAM / 424 Gio SSD). Banc partagé reconstruit à neuf : image `unleash-bench:1.94.1-bookworm-20261124` (verrous Vitest 3 et Vitest 4 préchargés), conteneur `unleash-bench-m4b-20261125` (`--cpus 8 --memory 24g`, `--network none`), image `unleash-deny:0.22.1`, et registre Cargo hors ligne SQLx (`/cargo-home/unleash-f002-mysql-locked/cargo-home`) approvisionné depuis `task/g0000-v1/reconcile-m3@acb66846`. Prévol vert.
- **Publication n° 5 sur `dev` — correctif d'intermittence macOS `t_f012_015` (`REQ-MODEL-015`).** Intégration de `task/g0003-m2/f012-015-macos-intermittence@a25cb589` dans `task/g0000-v1/integrate-m2` puis `dev`. La première revue 2 axes (`code-review`, Standards `ca2de491` + Spec `67e17744`, niveau `strong`) sur `75df043f` a isolé une perte du socket sur retour non qualifié dans `owned_loopback_socket.rs:108`, des erreurs de compilation `scripted()`, un `dead_code` hors macOS et des écarts `rustfmt`. L'auteur (`d790df51`, niveau `strong`) a corrigé l'ensemble en `d5203f22` (`Read<T>`, conservation du socket, témoin `OwnedHandle` sur les 12 refus, `#[cfg(target_os = "macos")]`), complété par le formatage `a25cb589`. Revues finales : Spec `APPROUVER`, Standards `APPROUVER` (après `a25cb589`). Banc Docker (`gates-final-a25cb58967f81ae87f3ce729d2ea9f9ac61126f9.log`) : `cargo fmt --check` code 0, `unleash-model-router` 102 réussis / 0 échec, `cargo clippy --workspace --all-targets --all-features -- -D warnings` code 0, `cargo doc --workspace --no-deps` (`-D warnings`) code 0, `validate.py` avec `jsonschema` 0 erreur / 0 avertissement, `docker top` propre. La qualification réelle sous Darwin suit sur le job `macos-latest` de la CI GitHub Actions de `dev`.
- **Cycle de vie.** Worktrees et branches retirés après contrôle d'absence de contenu unique : `g0003-m2-secfix-review`, `g0003-m2-secfix` et `goal/g0002-m1`. Retrait de `g0003-m2-f012-015-macos-intermittence` et de `/work/src-m2macos` prévu immédiatement après poussée de `dev`.
- **Pipeline parallèle actif (plafond 4 écrivains).** Banc Docker en cours sur `f003-wakeup@fdc4a4db` et `dev-seed@a5b570e5` ; revues 2 axes en cours sur `remote-placement@1ef3982e` (`daf4ad9f`, `abc30968`, `strong`) ; 3 écrivains actifs hors Docker sur `no-legacy-store` (`19b38d02`, `strong`), `f012-cloud-path` (`f0a9929e`, `strong`) et `reconcile-m3` (`c1bf685c`, `strong` — 1 138 tests verts / 1 échec restant + 2 lints Clippy). Simplification opérationnelle : les scripts de banc continuent après `fmt --check` pour collecter tests/Clippy/rustdoc dans un seul passage tout en gardant un code de sortie strict non nul en cas d'écart.

### 30 novembre 2026 (21:30 UTC) — CI #5 verte (5/5) et Publication n° 6 sur `dev` (`c7213412`)

- **CI de la publication n° 5 (`dev@3f821942`) — VERTE 5/5.** Exécution GitHub Actions `46507656945` terminée `success` sur les 5 jobs (`Rust (macos-latest)`, `Rust (ubuntu-latest)`, `GUI Renderer (React/TypeScript)`, `Dépendances (cargo-deny)`, `Dossier de conception`), confirmant la résolution sur Darwin réel de l'intermittence `t_f012_015_owned_inventory_gets_only_from_verified_peer`. Worktree `g0003-m2-f012-015-macos-intermittence`, branche et `/work/src-m2macos` retirés.
- **Publication n° 6 (`integrate-m2@c7213412` → `dev`)** — cinq tranches revues et qualifiées fusionnées ensemble :
  1. **`f003-wakeup@fdc4a4db` (`e22ee923`, `REQ-AGENT-005 REQ-AGENT-011`)** : réveil automatique du worker à l'attestation, au passage `ready` et à toute libération de place, sélection stricte du worker voisin, 240 `REQ` validées ; Docker `12/12` `t_f003_scheduler_sqlite --include-ignored`, `2/2` `t_f003_worker_wakeup_unleashd`, `10/10` lib `--ignored`.
  2. **Skills Matt Pocock (`68e38177`)** : portées dans `.agents/skills/` + `skills-lock.json` (sans liens symboliques sous `.claude/`, 502 empreintes `CHECKSUMS.sha256` valides à 0 erreur).
  3. **`f012-cloud-path@28e32939` (`858b15f2`, `REQ-MODEL-003/005/007/012/017`)** : flux SSE, `ModelDivergence` encapsulé, bornes `MAX_MODEL_NAME`, corpus versionné et témoins négatifs TLS ; contre-revues 2 axes unanimes (`fd459e86`, `3ed490b0`), Docker `107 passed / 0 failed`.
  4. **`dev-seed@311176ae` (`e6deabe5`, `ADR-23 REQ-CLI-001 REQ-CORE-001 REQ-MODEL-001`)** : outil déterministe `unleash dev seed` (avec correction du bogue `settled()` sur le dernier segment absent et témoin alias symbolique). **Décision datée (30 novembre 2026) sur l'écart « sans workflow ni run »** : accepté tant qu'aucune opération publique ne publie de version de workflow ; le détecteur non ignoré `dev_seed_carries_no_workflow_nor_run_until_their_operations_become_public` impose à la tranche qui exposera la publication de workflow (réconciliation M3) de mettre à jour `crates/unleash-cli/src/dev_seed/`. **`not_run` nominatifs conservés** : exécution native Darwin de la recette `README.md`, mode `resumed` (reprise au pas n), rendez-vous canonique par défaut sans `--rendezvous-dir`, `--daemon-bin` omis (`sibling_daemon`), refus explicite de `--socket`, reprise manuelle après interruption en cours de `remove_dir_all` sous `--reset`.
  5. **`no-legacy-store@d47ce7e7` (`c7213412`, `ADR-23 REQ-TERM-002 REQ-TERM-003 REQ-PERSIST-005 REQ-MODEL-012`)** : retrait complet des chemins `legacy`, `CURRENT_SCHEMA_VERSION = 23`, contrat hôte unifié (`decode_contract` → `ProtocolIncompatible`/`Never` sans fuite de contenu), `host-stderr.log` `0600` + sortie précoce `try_wait` préservant `OutcomeUnknown`, corrections statiques macOS ; contre-revues 2 axes unanimes (`568ca668`, `5643342e`), Docker `40/40` `e2e_m2_terminal_recovery`, `12/12` `contract_required --include-ignored`.
- **Gates complètes de composition `tools/bench/gates.sh shared intm2 all` sur `c7213412`** (`.claude/evidence/g0000-v1/integration-20261130/pub6/`) : **11/11 contrôles code 0** — renderer ×5 (`install`, `typecheck`, `lint`, `test`, `build`), `fmt`, `clippy --workspace --all-targets --all-features -- -D warnings`, `test` (**165 suites, 1 025 réussis, 0 échec, 41 ignorés**), `doc` (`-D warnings`), `fixture-build`, `fixture-test` (**30 réussis, 0 échec**, dont `t_dev_seed_fixture` sur schéma 23 et `t_f003_worker_wakeup_unleashd`), `validate.py` avec `jsonschema` **0 erreur / 0 avertissement** (502 empreintes, 240 REQ), `docker top` propre. La qualification native Darwin des blocs `#[cfg(target_os = "macos")]` de `no-legacy` suit sur la CI `macos-latest` de cette publication.
- **Réconciliation M3 prête (`reconcile-m3@27b65cdc`) et M4 lancée (`reconcile-m4`)** : `reconcile-m3@27b65cdc` a passé les contre-revues 2 axes (`4f60a5d1`, `8c4653ce`), Prettier + renderer ×5, **364 suites Rust + fixture `--skip t_f002_mysql_` (0 échec)**, `clippy`/`rustdoc`/`validate.py` à 0 et `cargo deny` SQLx (`bans/licenses/sources ok`). Le worktree `g0000-v1-reconcile-m4` (`c2b3b423`, `strong`) réconcilie en parallèle les 125 commits de `goal/g0005-m4` au-dessus de `27b65cdc`.
- **Cycle de vie** : 10 branches locales déjà archivées dans `archive/side-branches-20261129` supprimées ; worktrees `g0003-m2-backup-terminal` et `g0006-m5-cli-op` retirés ; retrait des 4 worktrees intégrés (`f003-wakeup`, `f012-cloud-path`, `dev-seed`, `no-legacy`) et assainissement du checkout racine exécutés immédiatement après poussée de `dev`.

### 1er décembre 2026 — Consolidation M3–M7 sur `dev@f4122395`, preuves `EV-*.json` et passage `blocked` sur portes externes

- **CI `dev@f4122395e4fc45180173c4296d53972e8767bb90` verte `5/5`** (exécution GitHub Actions [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009) : `Rust (ubuntu-latest)` `1 526` campagne + `43` fixture, `Rust (macos-latest)` `1 558` campagne + `47` fixture, `GUI Renderer` `73/73` Vitest + zéro dérive `ts-rs`, `Dépendances (cargo-deny)`, `Dossier de conception` `33` unittest + `validate.py` `0 errors, 0 warnings`), `204/204` opérations IPC et `58/58` groupes `PAR-*`.
- **Qualification M3–M7 et honnêteté des preuves (`INV-048` / `INV-026`)** : génération de `181` fichiers `qualification/evidence/EV-*.json` M3–M7 depuis les journaux CI `46656756009` (`82 passed, 99 not_run, 0 failed`), portant le programme complet à **`136 passed, 104 not_run, 0 failed`** sur `240` exigences ; rapports [`qualification/m3/exit.md`](../../../../qualification/m3/exit.md) .. [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md) et [`RETEX-016`](../../../dev/retours-experience.md#retex-016--portabilité-xnu-macos-drivers---ignored-et-motifs-de-revue-wave-3b) rédigés.
- **Transitions de statut** : M0–M2 restent `done` (`3/8` jalons clos) ; M3–M7 (`g0004-m3` .. `g0008-m7`) passent à `blocked` dans l'attente des `9` portes externes (`EXT-GUARD`, `EXT-DOC`, `EXT-OS` incl. câblage UDS↔TCP / `--seccomp <fd>` Linux et backend trousseau OS, `EXT-DIST`, `EXT-OSS`, `EXT-BROWSER`, `EXT-MODEL`, `EXT-MODEL-LOCAL`, UX humaine `Q-20`) et des témoins `EV-*` restés `not_run`.
